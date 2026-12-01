//! Dynamic LLM catalogue discovery for API-key providers.
//! Responses are size-bounded, redirects are disabled so API keys cannot leave
//! the configured host, and errors never contain keys or raw response bodies.
use crate::{AccountModel, openrouter};
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, fmt, time::Duration};

const MAX_MODELS_JSON_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelDiscoveryFormat {
    OpenaiModels,
    OpenrouterModels,
    GeminiModels,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelDiscoveryFilter {
    AllTextChat,
    OpenrouterTextLlm,
    OpenaiChatLlm,
    GroqChatLlm,
    GeminiTextLlm,
    DashscopeTextLlm,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryError {
    MissingApiKey,
    InvalidEndpoint,
    Unauthorized,
    Network,
    InvalidResponse,
    NoModels,
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingApiKey => "Enter an API key to fetch available models.",
            Self::InvalidEndpoint => "Invalid model list URL.",
            Self::Unauthorized => "API key was rejected while fetching models.",
            Self::Network => "Could not fetch models. Check your connection and try again.",
            Self::InvalidResponse => "Provider returned an unexpected model list.",
            Self::NoModels => "No compatible text models were returned by this provider.",
        })
    }
}

impl std::error::Error for DiscoveryError {}

#[derive(Clone)]
pub struct ModelDiscoveryQuery {
    pub url: String,
    pub fallback_url: Option<String>,
    pub format: ModelDiscoveryFormat,
    pub filter: ModelDiscoveryFilter,
    pub api_key: String,
}

impl fmt::Debug for ModelDiscoveryQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelDiscoveryQuery")
            .field("url", &self.url)
            .field("format", &self.format)
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

pub fn is_valid_model_id(id: &str) -> bool {
    openrouter::is_valid_model_id(id)
}

fn validate_url(raw: &str) -> Result<url::Url, DiscoveryError> {
    let parsed = url::Url::parse(raw.trim()).map_err(|_| DiscoveryError::InvalidEndpoint)?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err(DiscoveryError::InvalidEndpoint);
    }
    Ok(parsed)
}

fn build_client() -> Result<Client, DiscoveryError> {
    xrtranslate_http::client_builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("XRTranslate/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| DiscoveryError::Network)
}

async fn read_json(mut response: Response) -> Result<Value, DiscoveryError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DiscoveryError::Network)? {
        if bytes.len() + chunk.len() > MAX_MODELS_JSON_BYTES {
            return Err(DiscoveryError::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| DiscoveryError::InvalidResponse)
}

async fn fetch_once(
    client: &Client,
    url: &str,
    format: ModelDiscoveryFormat,
    api_key: &str,
) -> Result<Value, DiscoveryError> {
    let parsed = validate_url(url)?;
    let mut request = client
        .get(parsed)
        .header("accept", "application/json");
    match format {
        ModelDiscoveryFormat::GeminiModels => {
            // Send the Gemini key in a header so it never appears in URLs or proxy logs.
            request = request.header("x-goog-api-key", api_key);
        }
        ModelDiscoveryFormat::OpenrouterModels => {
            request = request
                .bearer_auth(api_key)
                .header("http-referer", openrouter::APP_REFERER)
                .header("x-title", openrouter::APP_TITLE);
        }
        ModelDiscoveryFormat::OpenaiModels => {
            request = request.bearer_auth(api_key);
        }
    }
    let response = request.send().await.map_err(|error| {
        log::warn!("API model discovery failed: {:?}", error.without_url());
        DiscoveryError::Network
    })?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403) {
        return Err(DiscoveryError::Unauthorized);
    }
    if !status.is_success() {
        log::warn!("API model discovery returned HTTP {status}");
        return Err(DiscoveryError::NoModels);
    }
    read_json(response).await
}

pub async fn discover_models(
    query: &ModelDiscoveryQuery,
) -> Result<Vec<AccountModel>, DiscoveryError> {
    let api_key = query.api_key.trim();
    if api_key.is_empty() || api_key.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
        return Err(DiscoveryError::MissingApiKey);
    }
    let client = build_client()?;
    let primary = fetch_once(&client, &query.url, query.format, api_key).await;
    match primary {
        Ok(body) => match parse_models(&body, query.format, query.filter) {
            Ok(models) => return Ok(models),
            Err(DiscoveryError::NoModels) if query.fallback_url.is_some() => {}
            Err(error) => return Err(error),
        },
        Err(DiscoveryError::Unauthorized | DiscoveryError::InvalidEndpoint) => {
            return Err(primary.unwrap_err());
        }
        Err(_) if query.fallback_url.is_some() => {}
        Err(error) => return Err(error),
    }
    let fallback = query.fallback_url.as_deref().ok_or(DiscoveryError::NoModels)?;
    let fallback_format = match query.format {
        ModelDiscoveryFormat::GeminiModels => ModelDiscoveryFormat::OpenaiModels,
        other => other,
    };
    let body = fetch_once(&client, fallback, fallback_format, api_key).await?;
    parse_models(&body, fallback_format, query.filter)
}

pub fn parse_models(
    body: &Value,
    format: ModelDiscoveryFormat,
    filter: ModelDiscoveryFilter,
) -> Result<Vec<AccountModel>, DiscoveryError> {
    if format == ModelDiscoveryFormat::OpenrouterModels
        && filter == ModelDiscoveryFilter::OpenrouterTextLlm
    {
        return openrouter::parse_models(body, false).map_err(|_| DiscoveryError::NoModels);
    }
    let items = match format {
        ModelDiscoveryFormat::GeminiModels => body
            .get("models")
            .and_then(Value::as_array)
            .or_else(|| body.get("data").and_then(Value::as_array)),
        ModelDiscoveryFormat::OpenaiModels | ModelDiscoveryFormat::OpenrouterModels => body
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| body.get("models").and_then(Value::as_array)),
    }
    .ok_or(DiscoveryError::InvalidResponse)?;

    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for item in items {
        if item.get("active").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        if format == ModelDiscoveryFormat::GeminiModels
            && let Some(methods) = item
                .get("supportedGenerationMethods")
                .and_then(Value::as_array)
            && !methods
                .iter()
                .any(|method| method.as_str() == Some("generateContent"))
        {
            continue;
        }
        let raw_id = item
            .get("id")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let id = if matches!(
            filter,
            ModelDiscoveryFilter::GeminiTextLlm
        ) || format == ModelDiscoveryFormat::GeminiModels
        {
            raw_id.strip_prefix("models/").unwrap_or(raw_id)
        } else {
            raw_id
        };
        if !is_valid_model_id(id) || !accepts_model(filter, id, item) || !seen.insert(id.to_owned())
        {
            continue;
        }
        let label = item
            .get("displayName")
            .or_else(|| item.get("name").filter(|v| v.as_str() != Some(raw_id)))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.starts_with("models/"))
            .unwrap_or(id)
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect();
        result.push(AccountModel {
            id: id.to_owned(),
            label,
        });
    }
    if result.is_empty() {
        return Err(DiscoveryError::NoModels);
    }
    if filter != ModelDiscoveryFilter::OpenrouterTextLlm {
        result.sort_by(|a, b| a.id.cmp(&b.id));
    }
    Ok(result)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn accepts_model(filter: ModelDiscoveryFilter, id: &str, item: &Value) -> bool {
    let lower = id.to_ascii_lowercase();
    match filter {
        ModelDiscoveryFilter::OpenrouterTextLlm => {
            openrouter::parse_models(&serde_json::json!({ "data": [item] }), false).is_ok()
        }
        ModelDiscoveryFilter::AllTextChat => !contains_any(
            &lower,
            &[
                "embedding",
                "rerank",
                "moderation",
                "whisper",
                "tts",
                "speech",
                "dall-e",
                "flux",
                "stable-diffusion",
                "kolors",
                "text-to-image",
                "image-to-image",
                "wan2",
            ],
        ),
        ModelDiscoveryFilter::OpenaiChatLlm => {
            let excluded = contains_any(
                &lower,
                &[
                    "whisper",
                    "tts",
                    "dall-e",
                    "image",
                    "sora",
                    "embedding",
                    "moderation",
                    "babbage",
                    "davinci",
                    "curie",
                    "ada",
                    "realtime",
                    "transcribe",
                    "audio",
                    "diarize",
                    "computer-use",
                    "search-preview",
                    "search-api",
                ],
            ) || lower.ends_with("-instruct");
            !excluded
        }
        ModelDiscoveryFilter::GroqChatLlm => !contains_any(
            &lower,
            &[
                "whisper",
                "orpheus",
                "playai",
                "tts",
                "speech",
                "guard",
                "embedding",
                "rerank",
                "moderation",
            ],
        ),
        ModelDiscoveryFilter::GeminiTextLlm => !contains_any(
            &lower,
            &[
                "embedding",
                "imagen",
                "veo",
                "lyria",
                "aqa",
                "-tts",
                "tts-",
                "-image",
                "image-",
                "native-audio",
                "robotics",
                "deep-research",
                "computer-use",
            ],
        ),
        ModelDiscoveryFilter::DashscopeTextLlm => !contains_any(
            &lower,
            &[
                "embedding",
                "rerank",
                "audio",
                "asr",
                "tts",
                "speech",
                "cosyvoice",
                "sambert",
                "paraformer",
                "sensevoice",
                "fun-asr",
                "gummy",
                "wanx",
                "wan2",
                "wan-",
                "flux",
                "stable-diffusion",
                "wordart",
                "emoji",
                "face",
                "video",
                "image",
                "ocr",
                "livetalk",
                "animate",
                "outfit",
                "virtualmodel",
                "sketch",
                "qwen-mt",
            ],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_openai_non_chat_models_while_keeping_future_llms() {
        let body = json!({
            "data": [
                {"id": "gpt-4.1-mini"},
                {"id": "gpt-6.5-pro"},
                {"id": "o4-mini"},
                {"id": "gpt-4o-transcribe"},
                {"id": "gpt-4o-realtime-preview"},
                {"id": "gpt-4o-audio-preview"},
                {"id": "gpt-image-1"},
                {"id": "text-embedding-3-large"},
                {"id": "omni-moderation-latest"},
                {"id": "tts-1-hd"},
                {"id": "whisper-1"},
                {"id": "gpt-3.5-turbo-instruct"}
            ]
        });
        let models = parse_models(
            &body,
            ModelDiscoveryFormat::OpenaiModels,
            ModelDiscoveryFilter::OpenaiChatLlm,
        )
        .unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-4.1-mini", "gpt-6.5-pro", "o4-mini"]);
    }

    #[test]
    fn filters_gemini_models_and_strips_prefix() {
        let body = json!({
            "models": [
                {
                    "name": "models/gemini-2.5-flash",
                    "displayName": "Gemini 2.5 Flash",
                    "supportedGenerationMethods": ["generateContent", "countTokens"]
                },
                {
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-flash-preview-tts",
                    "displayName": "Gemini 2.5 Flash TTS",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/text-embedding-004",
                    "displayName": "Text Embedding 004",
                    "supportedGenerationMethods": ["embedContent"]
                },
                {
                    "name": "models/imagen-3.0-generate-002",
                    "displayName": "Imagen 3",
                    "supportedGenerationMethods": ["predict"]
                }
            ]
        });
        let models = parse_models(
            &body,
            ModelDiscoveryFormat::GeminiModels,
            ModelDiscoveryFilter::GeminiTextLlm,
        )
        .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-2.5-flash");
        assert_eq!(models[0].label, "Gemini 2.5 Flash");
        assert_eq!(models[1].id, "gemini-2.5-pro");
    }

    #[test]
    fn filters_groq_inactive_and_non_llm_models() {
        let body = json!({
            "data": [
                {"id": "llama-3.3-70b-versatile", "active": true},
                {"id": "qwen/qwen3-32b", "active": true},
                {"id": "retired-model", "active": false},
                {"id": "whisper-large-v3-turbo", "active": true},
                {"id": "canopylabs/orpheus-v1-english", "active": true},
                {"id": "meta-llama/llama-prompt-guard-2-86m", "active": true}
            ]
        });
        let models = parse_models(
            &body,
            ModelDiscoveryFormat::OpenaiModels,
            ModelDiscoveryFilter::GroqChatLlm,
        )
        .unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["llama-3.3-70b-versatile", "qwen/qwen3-32b"]);
    }

    #[test]
    fn filters_dashscope_non_chat_and_dedicated_mt_models() {
        let body = json!({
            "data": [
                {"id": "qwen-plus"},
                {"id": "qwen5-max"},
                {"id": "qwen-mt-plus"},
                {"id": "qwen-audio-3.1-asr-flash"},
                {"id": "cosyvoice-v2"},
                {"id": "text-embedding-v4"},
                {"id": "wanx2.1-t2i-turbo"}
            ]
        });
        let models = parse_models(
            &body,
            ModelDiscoveryFormat::OpenaiModels,
            ModelDiscoveryFilter::DashscopeTextLlm,
        )
        .unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["qwen-plus", "qwen5-max"]);
    }

    #[test]
    fn debug_redacts_api_key() {
        let query = ModelDiscoveryQuery {
            url: "https://api.openai.com/v1/models".into(),
            fallback_url: None,
            format: ModelDiscoveryFormat::OpenaiModels,
            filter: ModelDiscoveryFilter::OpenaiChatLlm,
            api_key: "sk-super-secret-value".into(),
        };
        assert!(!format!("{query:?}").contains("sk-super-secret-value"));
    }
}
