use serde_json::{Value, json};
use std::{ops::ControlFlow, time::Duration};

pub(crate) mod stream;

const LOCAL_LOADING_MAX_RETRIES: usize = 6;
#[cfg(not(test))]
const LOCAL_LOADING_RETRY_DELAY: Duration = Duration::from_millis(350);
#[cfg(test)]
const LOCAL_LOADING_RETRY_DELAY: Duration = Duration::from_millis(1);

use crate::{
    AsrTranscript, AsyncHttpClient, HttpRequest, InferenceError, MultipartBody, error::preview,
};
use xrtranslate_engine::language::SupportedLanguage;

/// Text extracted from the first OpenAI chat-completions choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatCompletion {
    pub text: String,
    /// Provider-reported usage; absent means unavailable, never zero usage.
    pub usage: Option<TokenUsage>,
}

/// Common counters only; provider-specific attribution can be much larger than the answer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

impl TokenUsage {
    pub(crate) fn from_json(value: Option<&Value>) -> Option<Self> {
        let value = value.filter(|value| value.is_object())?;
        Some(Self {
            input_tokens: value
                .get("input_tokens")
                .or_else(|| value.get("prompt_tokens"))
                .and_then(Value::as_u64),
            output_tokens: value
                .get("output_tokens")
                .or_else(|| value.get("completion_tokens"))
                .and_then(Value::as_u64),
            cached_input_tokens: value
                .pointer("/input_tokens_details/cached_tokens")
                .or_else(|| value.pointer("/prompt_tokens_details/cached_tokens"))
                .and_then(Value::as_u64),
            reasoning_tokens: value
                .pointer("/output_tokens_details/reasoning_tokens")
                .or_else(|| value.pointer("/completion_tokens_details/reasoning_tokens"))
                .and_then(Value::as_u64),
            total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        })
    }
}

/// Shared authenticated OpenAI HTTP adapter.
///
/// `endpoint` is the complete configured URL. The caller selects the wire
/// operation, so gateways may expose it under a custom path.
#[derive(Debug, Clone)]
pub struct OpenAiCompatibleClient<C> {
    http: C,
    endpoint: String,
    headers: Vec<(String, String)>,
}

impl<C> OpenAiCompatibleClient<C> {
    pub fn new(http: C, endpoint: impl Into<String>) -> Result<Self, InferenceError> {
        Self::with_headers(http, endpoint, Vec::new())
    }

    /// Creates a client with additional headers, for example a remote
    /// provider's `authorization: Bearer …` credential. Local llama-server
    /// callers should use [`Self::new`] and therefore send no credential.
    pub fn with_headers(
        http: C,
        endpoint: impl Into<String>,
        headers: Vec<(String, String)>,
    ) -> Result<Self, InferenceError> {
        let endpoint = endpoint.into().trim().to_owned();
        let url = reqwest::Url::parse(&endpoint).map_err(|error| {
            InferenceError::InvalidConfiguration {
                field: "endpoint",
                message: error.to_string(),
            }
        })?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(InferenceError::InvalidConfiguration {
                field: "endpoint",
                message: "must be a complete http:// or https:// URL".into(),
            });
        }
        Ok(Self {
            http,
            endpoint,
            headers,
        })
    }

    /// Adds an OpenAI-style bearer token without exposing it in payload JSON.
    pub fn with_bearer_token(
        http: C,
        endpoint: impl Into<String>,
        token: impl Into<String>,
    ) -> Result<Self, InferenceError> {
        let token = token.into().trim().to_owned();
        if token.is_empty() {
            return Err(InferenceError::InvalidConfiguration {
                field: "api_key",
                message: "must not be empty when bearer authentication is configured".into(),
            });
        }
        Self::with_headers(
            http,
            endpoint,
            vec![("authorization".into(), format!("Bearer {token}"))],
        )
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn into_inner(self) -> C {
        self.http
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpenAiCachePolicy {
    /// GPT-5.6+ / GPT-6+ models supporting `prompt_cache_options` (implicit breakpoints & TTL).
    CacheOptions,
    /// Pre-5.6 OpenAI models supporting `prompt_cache_key` routing for shared prefixes.
    LegacyCacheKey,
    /// Unknown or third-party models: rely on stable prefix alone without extra parameters.
    AutomaticOnly,
}

pub(crate) fn openai_cache_policy(model: &str) -> OpenAiCachePolicy {
    let id = model.trim().to_ascii_lowercase();
    if let Some(rest) = id.strip_prefix("gpt-") {
        let version_part = rest.split('-').next().unwrap_or("");
        let mut nums = version_part.split('.');
        if let Some(Ok(major)) = nums.next().map(str::parse::<u32>) {
            let minor = nums
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            if major > 5 || (major == 5 && minor >= 6) {
                return OpenAiCachePolicy::CacheOptions;
            }
            if major == 5 || (major == 4 && matches!(minor, 1 | 5)) {
                return OpenAiCachePolicy::LegacyCacheKey;
            }
        }
        if rest.starts_with("4o") {
            return OpenAiCachePolicy::LegacyCacheKey;
        }
    } else if id.starts_with("chatgpt-4o")
        || id.starts_with("o1")
        || id.starts_with("o3")
        || id.starts_with("o4")
    {
        return OpenAiCachePolicy::LegacyCacheKey;
    }
    OpenAiCachePolicy::AutomaticOnly
}

pub(crate) fn is_official_openai_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.eq_ignore_ascii_case("api.openai.com"))
        })
        .unwrap_or(false)
}

pub(crate) fn stable_prefix_cache_key(
    model: &str,
    static_prefix: &str,
    schema_or_tools: Option<&Value>,
) -> String {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
    };
    feed(model.trim().as_bytes());
    feed(static_prefix.as_bytes());
    if let Some(extra) = schema_or_tools
        && !extra.is_null()
        && let Ok(encoded) = serde_json::to_vec(extra)
    {
        feed(&encoded);
    }
    format!("xrt-p-{hash:016x}")
}

impl<C: AsyncHttpClient> OpenAiCompatibleClient<C> {
    /// Posts a complete, non-streaming chat-completions JSON payload.
    pub async fn chat_completion(&self, payload: Value) -> Result<ChatCompletion, InferenceError> {
        let body = self
            .execute(HttpRequest {
                headers: self
                    .headers
                    .iter()
                    .cloned()
                    .chain(std::iter::once((
                        "content-type".into(),
                        "application/json".into(),
                    )))
                    .collect(),
                ..HttpRequest::post_json(self.endpoint.clone(), payload)
            })
            .await?;
        parse_chat_completion(&self.endpoint, &body)
    }

    pub(crate) async fn chat_completion_streaming<F, Fut>(
        &self,
        mut payload: Value,
        cumulative: bool,
        mut on_update: F,
    ) -> Result<ChatCompletion, InferenceError>
    where
        F: FnMut(String) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
        payload["stream"] = Value::Bool(true);
        let mut request = HttpRequest::post_json(self.endpoint.clone(), payload);
        request.headers.extend(self.headers.iter().cloned());
        request
            .headers
            .push(("accept".into(), "text/event-stream".into()));
        let max_attempts = if is_loopback_endpoint(&self.endpoint) {
            1 + LOCAL_LOADING_MAX_RETRIES
        } else {
            1
        };
        let mut request = Some(request);
        for attempt in 0..max_attempts {
            let mut stream = stream::ChatStream::new(cumulative);
            let outgoing = if attempt + 1 == max_attempts {
                request.take().unwrap()
            } else {
                request.as_ref().unwrap().clone()
            };
            let response = self
                .http
                .execute_streaming(outgoing, |chunk| {
                    let update = stream.push(&chunk);
                    let completed = stream.is_completed();
                    let callback = update
                        .as_ref()
                        .ok()
                        .and_then(|value| value.clone())
                        .map(&mut on_update);
                    async move {
                        update?;
                        if let Some(callback) = callback {
                            callback.await;
                        }
                        Ok(if completed {
                            ControlFlow::Break(())
                        } else {
                            ControlFlow::Continue(())
                        })
                    }
                })
                .await
                .map_err(|source| InferenceError::Transport {
                    endpoint: self.endpoint.clone(),
                    source,
                })?;
            if (200..300).contains(&response.status) {
                let completion = stream.finish(&self.endpoint)?;
                on_update(completion.text.clone()).await;
                return Ok(completion);
            }
            if attempt + 1 < max_attempts
                && is_local_loading_model(&self.endpoint, response.status, &response.body)
            {
                tracing::warn!(
                    attempt = attempt + 1,
                    endpoint = %self.endpoint,
                    "Local llama-server is loading model; retrying streaming request"
                );
                tokio::time::sleep(LOCAL_LOADING_RETRY_DELAY).await;
                continue;
            }
            return Err(InferenceError::HttpStatus {
                endpoint: self.endpoint.clone(),
                status: response.status,
                body_preview: preview(&response.body),
                retry_after: response.retry_after,
            });
        }
        unreachable!("max_attempts is always at least 1")
    }

    pub async fn audio_transcription(
        &self,
        fields: Vec<(String, String)>,
        wav: Vec<u8>,
    ) -> Result<AsrTranscript, InferenceError> {
        let body = self
            .execute(HttpRequest {
                method: "POST".into(),
                url: self.endpoint.clone(),
                headers: self.headers.clone(),
                body: Value::Null,
                multipart: Some(MultipartBody {
                    fields,
                    file_name: "speech.wav".into(),
                    file: wav,
                    mime_type: "audio/wav".into(),
                }),
            })
            .await?;
        let value: Value =
            serde_json::from_str(&body).map_err(|error| InferenceError::InvalidResponse {
                endpoint: self.endpoint.clone(),
                message: error.to_string(),
                body_preview: preview(&body),
            })?;
        let text = value["text"]
            .as_str()
            .ok_or_else(|| InferenceError::InvalidResponse {
                endpoint: self.endpoint.clone(),
                message: "missing transcription text".into(),
                body_preview: preview(&body),
            })?;
        Ok(AsrTranscript {
            text: text.trim().to_owned(),
            language: value["language"]
                .as_str()
                .and_then(SupportedLanguage::parse)
                .map(|language| language.code().to_owned()),
        })
    }

    async fn execute(&self, request: HttpRequest) -> Result<String, InferenceError> {
        let max_attempts = if is_loopback_endpoint(&self.endpoint) {
            1 + LOCAL_LOADING_MAX_RETRIES
        } else {
            1
        };
        let mut request = Some(request);
        for attempt in 0..max_attempts {
            let outgoing = if attempt + 1 == max_attempts {
                request.take().unwrap()
            } else {
                request.as_ref().unwrap().clone()
            };
            let response =
                self.http
                    .execute(outgoing)
                    .await
                    .map_err(|source| InferenceError::Transport {
                        endpoint: self.endpoint.clone(),
                        source,
                    })?;
            if (200..300).contains(&response.status) {
                return Ok(response.body);
            }
            if attempt + 1 < max_attempts
                && is_local_loading_model(&self.endpoint, response.status, &response.body)
            {
                tracing::warn!(
                    attempt = attempt + 1,
                    endpoint = %self.endpoint,
                    "Local llama-server is loading model; retrying request"
                );
                tokio::time::sleep(LOCAL_LOADING_RETRY_DELAY).await;
                continue;
            }
            return Err(InferenceError::HttpStatus {
                endpoint: self.endpoint.clone(),
                status: response.status,
                body_preview: preview(&response.body),
                retry_after: response.retry_after,
            });
        }
        unreachable!("max_attempts is always at least 1")
    }
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]"))
}

fn is_local_loading_model(endpoint: &str, status: u16, body: &str) -> bool {
    status == 503 && is_loopback_endpoint(endpoint) && body.contains("Loading model")
}

pub(crate) fn parse_chat_completion(
    endpoint: &str,
    body: &str,
) -> Result<ChatCompletion, InferenceError> {
    let json: Value =
        serde_json::from_str(body).map_err(|error| InferenceError::InvalidResponse {
            endpoint: endpoint.to_owned(),
            message: format!("body is not JSON: {error}"),
            body_preview: preview(body),
        })?;
    let Some(choice) = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return invalid_response(endpoint, body, "choices[0] is missing");
    };
    validate_finish_reason(
        endpoint,
        choice.get("finish_reason").and_then(Value::as_str),
    )?;
    let Some(content) = choice.pointer("/message/content") else {
        return invalid_response(endpoint, body, "choices[0].message.content is missing");
    };
    let text = content_to_text(content).ok_or_else(|| InferenceError::InvalidResponse {
        endpoint: endpoint.to_owned(),
        message: "choices[0].message.content must be text or text content parts".into(),
        body_preview: preview(body),
    })?;
    Ok(ChatCompletion {
        text,
        usage: TokenUsage::from_json(json.get("usage")),
    })
}

fn validate_finish_reason(endpoint: &str, reason: Option<&str>) -> Result<(), InferenceError> {
    if reason.is_some_and(|reason| reason.ends_with("MALFORMED_FUNCTION_CALL")) {
        return Err(InferenceError::RejectedOutput { operation: "completion", reason: "Provider could not produce a valid function call; return the requested text response instead".into() });
    }
    if let Some(reason) = reason.filter(|reason| *reason != "stop") {
        return Err(InferenceError::IncompleteCompletion {
            endpoint: endpoint.into(),
            finish_reason: reason.into(),
        });
    }
    Ok(())
}

fn invalid_response<T>(endpoint: &str, body: &str, message: &str) -> Result<T, InferenceError> {
    Err(InferenceError::InvalidResponse {
        endpoint: endpoint.to_owned(),
        message: message.into(),
        body_preview: preview(body),
    })
}

fn content_to_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    let parts = content.as_array()?;
    let mut text = String::new();
    for part in parts {
        match part {
            Value::String(value) => text.push_str(value),
            Value::Object(_) => {
                let value = part.get("text").and_then(Value::as_str)?;
                text.push_str(value);
            }
            _ => return None,
        }
    }
    Some(text)
}

pub(crate) fn non_streaming_chat_payload(
    model: &str,
    messages: Value,
    temperature: f64,
    max_tokens: u32,
) -> Value {
    json!({
        "model": model,
        "messages": messages,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "stream": false,
    })
}

/// Removes explicit completion markers that llama.cpp may surface as text.
pub(crate) fn remove_completion_markers(text: &str) -> String {
    text.trim()
        .replace("<|endoftext|>", "")
        .replace("<|im_end|>", "")
        .replace("</s>", "")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpResponse, TransportError};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct ScriptedHttp {
        responses: Arc<Mutex<VecDeque<HttpResponse>>>,
        attempts: Arc<Mutex<usize>>,
    }

    impl AsyncHttpClient for ScriptedHttp {
        async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, TransportError> {
            *self.attempts.lock().unwrap() += 1;
            Ok(self.responses.lock().unwrap().pop_front().unwrap())
        }
    }

    #[tokio::test]
    async fn retries_local_loading_model_503_until_ready() {
        let http = ScriptedHttp::default();
        http.responses.lock().unwrap().extend([
            HttpResponse {
                status: 503,
                body: r#"{"error":{"message":"Loading model","type":"unavailable_error","code":503}}"#
                    .into(),
                retry_after: None,
            },
            HttpResponse {
                status: 503,
                body: r#"{"error":{"message":"Loading model","type":"unavailable_error","code":503}}"#
                    .into(),
                retry_after: None,
            },
            HttpResponse {
                status: 200,
                body: json!({"choices":[{"message":{"content":"hello"},"finish_reason":"stop"}]})
                    .to_string(),
                retry_after: None,
            },
        ]);
        let client =
            OpenAiCompatibleClient::new(http.clone(), "http://127.0.0.1:8001/v1/chat/completions")
                .unwrap();
        let completion = client
            .chat_completion(json!({"model": "qwen3-asr"}))
            .await
            .unwrap();
        assert_eq!(completion.text, "hello");
        assert_eq!(*http.attempts.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn does_not_retry_remote_503_or_non_loading_local_503() {
        let remote_http = ScriptedHttp::default();
        remote_http.responses.lock().unwrap().push_back(HttpResponse {
            status: 503,
            body: r#"{"error":{"message":"Loading model"}}"#.into(),
            retry_after: None,
        });
        let remote = OpenAiCompatibleClient::new(
            remote_http.clone(),
            "https://api.example.com/v1/chat/completions",
        )
        .unwrap();
        assert!(remote.chat_completion(json!({})).await.is_err());
        assert_eq!(*remote_http.attempts.lock().unwrap(), 1);

        let local_http = ScriptedHttp::default();
        local_http.responses.lock().unwrap().push_back(HttpResponse {
            status: 503,
            body: r#"{"error":{"message":"Server overloaded"}}"#.into(),
            retry_after: None,
        });
        let local = OpenAiCompatibleClient::new(
            local_http.clone(),
            "http://127.0.0.1:8001/v1/chat/completions",
        )
        .unwrap();
        assert!(local.chat_completion(json!({})).await.is_err());
        assert_eq!(*local_http.attempts.lock().unwrap(), 1);
    }
}
