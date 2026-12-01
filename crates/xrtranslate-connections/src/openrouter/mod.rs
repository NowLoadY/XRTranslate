//! Official OpenRouter OAuth PKCE account login and LLM catalogue discovery.
//! Credentials stay in private per-provider storage and never cross into UI state.
mod login;
mod store;

use crate::{AccountModel, AccountStore, ConnectionError as Error};
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};
use store::{Credentials, State};

pub use login::sign_in;
pub use store::{select_profile, snapshot};

pub const CHAT_COMPLETIONS_ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";
pub const APP_REFERER: &str = "https://github.com/NowLoadY/XRTranslate";
pub const APP_TITLE: &str = "XRTranslate";

const AUTH_URL: &str = "https://openrouter.ai/auth";
const KEY_EXCHANGE_ENDPOINT: &str = "https://openrouter.ai/api/v1/auth/keys";
const KEY_INFO_ENDPOINT: &str = "https://openrouter.ai/api/v1/key";
const USER_MODELS_ENDPOINT: &str = "https://openrouter.ai/api/v1/models/user";
const PUBLIC_MODELS_ENDPOINT: &str = "https://openrouter.ai/api/v1/models?output_modalities=text";
const MAX_JSON_BYTES: usize = 1024 * 1024;
const MAX_MODELS_JSON_BYTES: usize = 8 * 1024 * 1024;

type Result<T> = std::result::Result<T, Error>;

fn client() -> Result<Client> {
    xrtranslate_http::client_builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("XRTranslate/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| network_error("client", error))
}

fn network_error(stage: &str, error: reqwest::Error) -> Error {
    log::warn!("OpenRouter {stage} failed: {:?}", error.without_url());
    Error::Network
}

async fn read_json<T: serde::de::DeserializeOwned>(
    mut response: Response,
    max_bytes: usize,
) -> Result<T> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| network_error("response body", error))?
    {
        if bytes.len() + chunk.len() > max_bytes {
            return Err(Error::InvalidAuthorization);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidAuthorization)
}

#[derive(Deserialize)]
struct ExchangeResponse {
    key: String,
    #[serde(default)]
    user_id: Option<String>,
}

async fn exchange(client: &Client, code: &str, verifier: &str) -> Result<ExchangeResponse> {
    let response = client
        .post(KEY_EXCHANGE_ENDPOINT)
        .header("http-referer", APP_REFERER)
        .header("x-title", APP_TITLE)
        .json(&serde_json::json!({
            "code": code,
            "code_verifier": verifier,
            "code_challenge_method": "S256",
        }))
        .send()
        .await
        .map_err(|error| network_error("key exchange", error))?;
    let status = response.status();
    if status.is_success() {
        let payload: ExchangeResponse = read_json(response, MAX_JSON_BYTES).await?;
        if valid_api_key(&payload.key) {
            return Ok(payload);
        }
        return Err(Error::InvalidAuthorization);
    }
    log::warn!("OpenRouter key exchange returned HTTP {status}");
    if status.is_server_error() || status.as_u16() == 429 {
        return Err(Error::Network);
    }
    Err(Error::InvalidAuthorization)
}

fn valid_api_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 4096
        && key.bytes().all(|b| b > 0x20 && b < 0x7f)
}

#[derive(Default, Deserialize)]
struct KeyInfoEnvelope {
    #[serde(default)]
    data: KeyInfo,
}

#[derive(Default, Deserialize)]
struct KeyInfo {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    is_free_tier: Option<bool>,
    #[serde(default)]
    limit_remaining: Option<f64>,
}

impl KeyInfo {
    fn prefer_free(&self) -> bool {
        self.is_free_tier == Some(true)
            || self.limit_remaining.is_some_and(|remaining| remaining <= 0.0)
    }
}

async fn fetch_key_info(client: &Client, api_key: &str) -> Result<KeyInfo> {
    let response = client
        .get(KEY_INFO_ENDPOINT)
        .bearer_auth(api_key)
        .header("http-referer", APP_REFERER)
        .header("x-title", APP_TITLE)
        .send()
        .await
        .map_err(|error| network_error("key metadata", error))?;
    if response.status().as_u16() == 401 {
        return Err(Error::LoginRequired);
    }
    if !response.status().is_success() {
        log::warn!("OpenRouter key metadata returned HTTP {}", response.status());
        return Ok(KeyInfo::default());
    }
    Ok(read_json::<KeyInfoEnvelope>(response, MAX_JSON_BYTES)
        .await
        .map(|envelope| envelope.data)
        .unwrap_or_default())
}

fn safe_display_candidate(candidate: &str, api_key: &str) -> Option<String> {
    let cleaned: String = candidate
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.contains(api_key) {
        return None;
    }
    // Reject unmasked raw OpenRouter secret keys if an upstream field ever echoed one.
    if cleaned.starts_with("sk-or-") && !cleaned.contains("...") && cleaned.len() > 24 {
        return None;
    }
    Some(cleaned)
}

fn profile_display_name(info: &KeyInfo, api_key: &str) -> String {
    if let Some(name) = info
        .name
        .as_deref()
        .and_then(|value| safe_display_candidate(value, api_key))
    {
        return name;
    }
    if let Some(label) = info
        .label
        .as_deref()
        .and_then(|value| safe_display_candidate(value, api_key))
    {
        return label;
    }
    if info.is_free_tier == Some(true) {
        "OpenRouter (Free)".into()
    } else {
        "OpenRouter".into()
    }
}

/// Credential tied to one saved login generation. Debug is redacted.
pub struct AccessGrant {
    pub(crate) api_key: String,
    profile_id: String,
    generation: String,
}

impl fmt::Debug for AccessGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OpenRouterAccessGrant { .. }")
    }
}

impl AccessGrant {
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.api_key)
    }
}

/// Called on each request so sign-out, account switches, and model refreshes take
/// effect without keeping a stale credential in a long-lived inference adapter.
pub async fn access(store: &AccountStore, model: Option<&str>) -> Result<AccessGrant> {
    let _lock = store::lock(store).await?;
    let state = State::load(store)?;
    let profile = state.selected().ok_or(Error::LoginRequired)?;
    let credentials = profile.credentials.as_ref().ok_or(Error::LoginRequired)?;
    if model.is_some_and(|model| !profile.models.iter().any(|m| m.id == model)) {
        return Err(Error::ModelUnavailable);
    }
    Ok(AccessGrant {
        api_key: credentials.api_key.clone(),
        profile_id: profile.id.clone(),
        generation: profile.generation.clone(),
    })
}

pub async fn invalidate(store: &AccountStore, grant: &AccessGrant) -> Result<()> {
    let _lock = store::lock(store).await?;
    let mut state = State::load(store)?;
    if state
        .selected()
        .is_some_and(|p| p.id == grant.profile_id && p.generation == grant.generation)
    {
        store::expire(&mut state);
        state.save(store)?;
    }
    Ok(())
}

async fn fetch_models_body(
    client: &Client,
    endpoint: &str,
    api_key: &str,
) -> Result<serde_json::Value> {
    let response = client
        .get(endpoint)
        .bearer_auth(api_key)
        .header("http-referer", APP_REFERER)
        .header("x-title", APP_TITLE)
        .send()
        .await
        .map_err(|error| network_error("model discovery", error))?;
    if response.status().as_u16() == 401 {
        return Err(Error::LoginRequired);
    }
    if !response.status().is_success() {
        log::warn!(
            "OpenRouter model discovery ({endpoint}) returned HTTP {}",
            response.status()
        );
        return Err(Error::NoModels);
    }
    read_json(response, MAX_MODELS_JSON_BYTES).await
}

async fn discover_models(
    client: &Client,
    api_key: &str,
    prefer_free: bool,
) -> Result<Vec<AccountModel>> {
    match fetch_models_body(client, USER_MODELS_ENDPOINT, api_key).await {
        Ok(body) => match parse_models(&body, prefer_free) {
            Ok(models) => return Ok(models),
            Err(Error::NoModels) => {}
            Err(error) => return Err(error),
        },
        Err(Error::LoginRequired) => return Err(Error::LoginRequired),
        Err(_) => {}
    }
    let body = fetch_models_body(client, PUBLIC_MODELS_ENDPOINT, api_key).await?;
    parse_models(&body, prefer_free)
}

pub(crate) fn is_valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() < 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._/:".contains(&b))
}

/// Only expose text-input, text-output LLMs that conform to Chat Completions
/// (and therefore work cleanly for both translation and Agent turns).
fn is_text_llm(model: &serde_json::Value) -> bool {
    let id_lower = model["id"].as_str().unwrap_or_default().to_ascii_lowercase();
    if id_lower.contains("embedding") || id_lower.contains("moderation") || id_lower.contains("rerank")
    {
        return false;
    }
    let arch = &model["architecture"];
    let input_list = arch.get("input_modalities").and_then(serde_json::Value::as_array);
    let output_list = arch.get("output_modalities").and_then(serde_json::Value::as_array);
    if input_list.is_some() || output_list.is_some() {
        let has_text_in = input_list
            .is_none_or(|list| list.iter().any(|v| v.as_str() == Some("text")));
        let has_text_out = output_list
            .is_some_and(|list| list.iter().any(|v| v.as_str() == Some("text")));
        return has_text_in && has_text_out;
    }
    if let Some(modality) = arch.get("modality").and_then(serde_json::Value::as_str) {
        let Some((input, output)) = modality.split_once("->") else {
            return false;
        };
        return input.contains("text") && output.contains("text");
    }
    true
}

pub(crate) fn parse_models(body: &serde_json::Value, prefer_free: bool) -> Result<Vec<AccountModel>> {
    let models = body
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or(Error::NoModels)?;
    let mut result = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for model in models {
        let Some(id) = model["id"].as_str().filter(|id| is_valid_model_id(id)) else {
            continue;
        };
        if !is_text_llm(model) || !seen.insert(id.to_owned()) {
            continue;
        }
        let label = model["name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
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
        return Err(Error::NoModels);
    }
    result.sort_by_key(|model| {
        if prefer_free {
            if model.id == "openrouter/free" {
                0
            } else if model.id.ends_with(":free") {
                1
            } else if model.id == "openrouter/auto" {
                2
            } else {
                3
            }
        } else if model.id == "openrouter/auto" {
            0
        } else if model.id == "openrouter/free" {
            1
        } else {
            2
        }
    });
    Ok(result)
}

pub async fn refresh_models(store: &AccountStore) -> Result<()> {
    let grant = access(store, None).await?;
    let client = client()?;
    let info = match fetch_key_info(&client, &grant.api_key).await {
        Err(Error::LoginRequired) => {
            invalidate(store, &grant).await?;
            return Err(Error::LoginRequired);
        }
        result => result?,
    };
    let models = match discover_models(&client, &grant.api_key, info.prefer_free()).await {
        Err(Error::LoginRequired) => {
            invalidate(store, &grant).await?;
            return Err(Error::LoginRequired);
        }
        result => result?,
    };
    let _lock = store::lock(store).await?;
    let mut state = State::load(store)?;
    let profile = state.selected_mut().ok_or(Error::LoginRequired)?;
    if profile.id != grant.profile_id || profile.generation != grant.generation {
        return Err(Error::Cancelled);
    }
    profile.models = models;
    let display_name = profile_display_name(&info, &grant.api_key);
    if !display_name.is_empty() {
        profile.display_name = display_name;
    }
    state.save(store)
}

pub async fn sign_out(store: &AccountStore, profile_id: &str) -> Result<()> {
    let _lock = store::lock(store).await?;
    let mut state = State::load(store)?;
    if state.profile(profile_id).is_none() {
        return Ok(());
    }
    state.disconnect(profile_id, false);
    state.save(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_models_filters_non_llms_and_orders_free_tier_safely() {
        let body = json!({
            "data": [
                {
                    "id": "openai/gpt-4.1-mini",
                    "name": "OpenAI: GPT-4.1 Mini",
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"]
                    }
                },
                {
                    "id": "black-forest-labs/flux.2",
                    "name": "FLUX.2",
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["image"]
                    }
                },
                {
                    "id": "openai/text-embedding-3-large",
                    "name": "Text Embedding 3 Large",
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["embeddings"]
                    }
                },
                {
                    "id": "meta-llama/llama-3.3-70b-instruct:free",
                    "name": "Meta: Llama 3.3 70B Instruct (free)",
                    "architecture": { "modality": "text->text" }
                },
                {
                    "id": "openrouter/free",
                    "name": "Free Models Router",
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"]
                    }
                },
                {
                    "id": "openrouter/auto",
                    "name": "Auto Router",
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["text"]
                    }
                },
                {
                    "id": "bad model with spaces",
                    "name": "Invalid",
                    "architecture": { "modality": "text->text" }
                }
            ]
        });

        let free_order = parse_models(&body, true).unwrap();
        let ids: Vec<&str> = free_order.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "openrouter/free",
                "meta-llama/llama-3.3-70b-instruct:free",
                "openrouter/auto",
                "openai/gpt-4.1-mini",
            ]
        );

        let paid_order = parse_models(&body, false).unwrap();
        let paid_ids: Vec<&str> = paid_order.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            paid_ids,
            vec![
                "openrouter/auto",
                "openrouter/free",
                "openai/gpt-4.1-mini",
                "meta-llama/llama-3.3-70b-instruct:free",
            ]
        );
    }

    #[test]
    fn profile_display_name_never_leaks_secret_key() {
        let secret = "sk-or-v1-1234567890abcdef1234567890abcdef";
        let echoed = KeyInfo {
            name: Some(secret.into()),
            label: Some(secret.into()),
            is_free_tier: Some(true),
            limit_remaining: Some(0.0),
        };
        let label = profile_display_name(&echoed, secret);
        assert!(!label.contains(secret));
        assert_eq!(label, "OpenRouter (Free)");

        let masked = KeyInfo {
            name: None,
            label: Some("sk-or-v1-123...def".into()),
            is_free_tier: Some(false),
            limit_remaining: Some(12.5),
        };
        assert_eq!(profile_display_name(&masked, secret), "sk-or-v1-123...def");

        let named = KeyInfo {
            name: Some("XRTranslate".into()),
            label: Some("sk-or-v1-123...def".into()),
            is_free_tier: Some(false),
            limit_remaining: None,
        };
        assert_eq!(profile_display_name(&named, secret), "XRTranslate");
    }

    #[tokio::test]
    async fn stale_requests_cannot_expire_a_new_login_or_another_account() {
        let directory = tempfile::tempdir().unwrap();
        let store = AccountStore::for_project_root(directory.path());
        let mut state = State {
            active: Some("first".into()),
            ..Default::default()
        };
        for id in ["first", "second"] {
            state.profiles.push(store::Profile {
                id: id.into(),
                subject: format!("openrouter-user:{id}"),
                email: String::new(),
                display_name: "OpenRouter".into(),
                generation: "original".into(),
                expired: false,
                models: vec![AccountModel {
                    id: "openrouter/free".into(),
                    label: "Free Models Router".into(),
                }],
                credentials: Some(Credentials {
                    api_key: "sk-or-v1-private-test-key".into(),
                }),
            });
        }
        {
            let _lock = store.lock(crate::AccountProvider::Openrouter).unwrap();
            state.save(&store).unwrap();
        }
        let old = access(&store, Some("openrouter/free")).await.unwrap();
        assert!(!format!("{old:?}").contains("sk-or-v1-private-test-key"));
        assert_eq!(
            access(&store, Some("unknown/model")).await.unwrap_err(),
            Error::ModelUnavailable
        );
        {
            let _lock = store.lock(crate::AccountProvider::Openrouter).unwrap();
            state.profiles[0].generation = "new-login".into();
            state.save(&store).unwrap();
        }
        invalidate(&store, &old).await.unwrap();
        assert_eq!(
            snapshot(&store).unwrap().status,
            crate::AccountStatus::Connected
        );
        select_profile(&store, "second").unwrap();
        invalidate(&store, &old).await.unwrap();
        assert_eq!(
            snapshot(&store).unwrap().active_profile.as_deref(),
            Some("second")
        );
        assert_eq!(
            snapshot(&store).unwrap().status,
            crate::AccountStatus::Connected
        );

        let grant = access(&store, None).await.unwrap();
        invalidate(&store, &grant).await.unwrap();
        let view = snapshot(&store).unwrap();
        assert_eq!(view.status, crate::AccountStatus::Expired);
        assert_eq!(view.profiles.len(), 2);
        assert!(view.models.unwrap().is_empty());

        select_profile(&store, "first").unwrap();
        sign_out(&store, "first").await.unwrap();
        let after_sign_out = snapshot(&store).unwrap();
        assert_eq!(after_sign_out.status, crate::AccountStatus::SignedOut);
        assert!(after_sign_out.models.unwrap().is_empty());
    }
}
