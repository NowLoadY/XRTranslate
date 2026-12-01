//! Non-blocking dynamic model-list discovery and credential-free caching for
//! Online API providers. Painting never performs network I/O and API keys are
//! never written to cache files or error messages.
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
use xrtranslate_assets::{
    ModelCapability,
    remote::{self, ModelDiscoveryFilter, ModelDiscoveryFormat},
};
use xrtranslate_connections::{
    AccountModel,
    api_models::{DiscoveryError, ModelDiscoveryQuery},
};

const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;
const AUTO_FETCH_DEBOUNCE: Duration = Duration::from_millis(650);
const MIN_AUTO_FETCH_KEY_LEN: usize = 12;

fn valid_workspace(id: &str) -> bool {
    !id.is_empty() && id.len() <= 63 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn derive_gateway_models_url(configured_url: &str) -> Option<String> {
    let trimmed = configured_url.trim().trim_end_matches('/');
    let base = trimmed
        .strip_suffix("/chat/completions")
        .or_else(|| trimmed.strip_suffix("/responses"))?;
    let candidate = format!("{base}/models");
    let parsed = reqwest::Url::parse(&candidate).ok()?;
    matches!(parsed.scheme(), "https" | "http")
        .then(|| parsed.host_str().is_some())
        .filter(|&has_host| has_host)
        .map(|_| candidate)
}

fn matches_official_service_url(
    provider: &str,
    capability: ModelCapability,
    configured_url: &str,
) -> bool {
    let trimmed = configured_url.trim().trim_end_matches('/');
    remote::services(provider, capability).any(|service| {
        if service
            .defaults
            .get("url")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|default| default.trim_end_matches('/') == trimmed)
        {
            return true;
        }
        // Accept DeepSeek `/v1/chat/completions` variant alongside `/chat/completions`.
        if let Some(default) = service
            .defaults
            .get("url")
            .and_then(serde_json::Value::as_str)
            && let Some(base) = default.trim_end_matches('/').strip_suffix("/chat/completions")
            && trimmed == format!("{base}/v1/chat/completions")
        {
            return true;
        }
        if let Some(template) = service
            .agent
            .as_ref()
            .and_then(|agent| agent.workspace_url.as_deref())
            && let Some(chat_template) = template.strip_suffix("/responses")
            && let Some((prefix, suffix)) =
                format!("{chat_template}/chat/completions").split_once("{workspace_id}")
        {
            return trimmed
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(suffix))
                .is_some_and(valid_workspace);
        }
        false
    })
}

/// Resolves the live `/models` discovery query for an API-key provider.
/// Official presets use their declared discovery metadata when targeting official
/// hosts; customized private gateways derive `<base>/models` on the configured host
/// so private keys are never sent to third-party endpoints.
pub(crate) fn resolve_query(
    provider: &str,
    capability: ModelCapability,
    configured_url: &str,
    api_key: &str,
    workspace_id: Option<&str>,
) -> Option<ModelDiscoveryQuery> {
    if capability != ModelCapability::Translation {
        return None;
    }
    let trimmed_url = configured_url.trim();
    if let Some((_, discovery)) = remote::model_discovery(provider, capability) {
        if trimmed_url.is_empty() || matches_official_service_url(provider, capability, trimmed_url)
        {
            let workspace = workspace_id.map(str::trim).unwrap_or_default();
            let (url, fallback_url) = match discovery
                .workspace_url
                .as_deref()
                .filter(|_| valid_workspace(workspace))
            {
                Some(template) => (
                    template.replace("{workspace_id}", workspace),
                    Some(discovery.url.clone()),
                ),
                None => (discovery.url.clone(), discovery.fallback_url.clone()),
            };
            return Some(ModelDiscoveryQuery {
                url,
                fallback_url,
                format: discovery.format,
                filter: discovery.filter,
                api_key: api_key.trim().to_owned(),
            });
        }
    }
    let gateway_url = derive_gateway_models_url(trimmed_url)?;
    Some(ModelDiscoveryQuery {
        url: gateway_url,
        fallback_url: None,
        format: ModelDiscoveryFormat::OpenaiModels,
        filter: ModelDiscoveryFilter::AllTextChat,
        api_key: api_key.trim().to_owned(),
    })
}

fn fingerprint(query: &ModelDiscoveryQuery) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(query.url.as_bytes());
    hasher.update([0]);
    hasher.update(query.api_key.as_bytes());
    hasher.finalize().into()
}

struct DiscoveryResult {
    provider: String,
    fingerprint: [u8; 32],
    result: Result<Vec<AccountModel>, DiscoveryError>,
}

struct PendingDebounce {
    fingerprint: [u8; 32],
    ready_at: Instant,
}

#[derive(Default)]
pub(crate) struct ApiModelCatalog {
    loaded_root: Option<PathBuf>,
    cached: BTreeMap<String, Vec<AccountModel>>,
    in_flight: BTreeSet<String>,
    attempted: BTreeMap<String, [u8; 32]>,
    pending: BTreeMap<String, PendingDebounce>,
    errors: BTreeMap<String, String>,
    sender: Option<mpsc::Sender<DiscoveryResult>>,
    receiver: Option<mpsc::Receiver<DiscoveryResult>>,
}

impl ApiModelCatalog {
    fn ensure_loaded(&mut self, root: &Path) {
        if self.loaded_root.as_deref() == Some(root) {
            return;
        }
        self.loaded_root = Some(root.to_path_buf());
        let path = cache_path(root);
        if let Ok(bytes) = fs::read(&path)
            && bytes.len() <= MAX_CACHE_BYTES
            && let Ok(parsed) = serde_json::from_slice::<BTreeMap<String, Vec<AccountModel>>>(&bytes)
        {
            self.cached = parsed;
        }
    }

    pub fn models(&self, provider: &str) -> Option<&[AccountModel]> {
        self.cached.get(provider).map(Vec::as_slice)
    }

    pub fn is_busy_for(&self, provider: &str) -> bool {
        self.in_flight.contains(provider)
    }

    pub fn error_for(&self, provider: &str) -> Option<&str> {
        self.errors.get(provider).map(String::as_str)
    }

    /// Auto-fetches models once per unique `(provider, url, api_key)` without
    /// spamming requests while the user is actively typing a key.
    pub fn maybe_auto_refresh(
        &mut self,
        provider: &str,
        query: ModelDiscoveryQuery,
        root: &Path,
    ) {
        self.ensure_loaded(root);
        if query.api_key.len() < MIN_AUTO_FETCH_KEY_LEN || self.in_flight.contains(provider) {
            return;
        }
        let fp = fingerprint(&query);
        if self.attempted.get(provider) == Some(&fp) {
            self.pending.remove(provider);
            return;
        }
        let now = Instant::now();
        match self.pending.get(provider) {
            Some(debounce) if debounce.fingerprint == fp && now >= debounce.ready_at => {
                self.pending.remove(provider);
                self.refresh(provider.to_owned(), query, root);
            }
            Some(debounce) if debounce.fingerprint == fp => {}
            Some(_) => {
                self.pending.insert(
                    provider.to_owned(),
                    PendingDebounce {
                        fingerprint: fp,
                        ready_at: now + AUTO_FETCH_DEBOUNCE,
                    },
                );
            }
            None => {
                // On first sight of a pre-filled saved key (no prior attempt yet),
                // fetch immediately once; subsequent key edits debounce.
                if !self.attempted.contains_key(provider) {
                    self.refresh(provider.to_owned(), query, root);
                } else {
                    self.pending.insert(
                        provider.to_owned(),
                        PendingDebounce {
                            fingerprint: fp,
                            ready_at: now + AUTO_FETCH_DEBOUNCE,
                        },
                    );
                }
            }
        }
    }

    pub fn refresh(&mut self, provider: String, query: ModelDiscoveryQuery, root: &Path) {
        self.ensure_loaded(root);
        if self.in_flight.contains(&provider) {
            return;
        }
        let fp = fingerprint(&query);
        self.pending.remove(&provider);
        self.errors.remove(&provider);
        self.attempted.insert(provider.clone(), fp);
        let sender = self.ensure_channel();
        let provider_key = provider.clone();
        self.in_flight.insert(provider_key.clone());
        let spawn = std::thread::Builder::new()
            .name("api-model-discovery".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| DiscoveryError::Network)
                    .and_then(|runtime| {
                        runtime.block_on(xrtranslate_connections::api_models::discover_models(
                            &query,
                        ))
                    });
                let _ = sender.send(DiscoveryResult {
                    provider,
                    fingerprint: fp,
                    result,
                });
            });
        if spawn.is_err() {
            self.in_flight.remove(&provider_key);
        }
    }

    pub fn poll(&mut self, root: &Path, ctx: &eframe::egui::Context) {
        self.ensure_loaded(root);
        let mut updated_cache = false;
        if let Some(receiver) = &self.receiver {
            while let Ok(message) = receiver.try_recv() {
                self.in_flight.remove(&message.provider);
                if self.attempted.get(&message.provider) != Some(&message.fingerprint) {
                    continue;
                }
                match message.result {
                    Ok(models) => {
                        self.errors.remove(&message.provider);
                        self.cached.insert(message.provider, models);
                        updated_cache = true;
                    }
                    Err(error) => {
                        self.errors.insert(message.provider, error.to_string());
                    }
                }
            }
        }
        if updated_cache {
            let _ = save_cache(root, &self.cached);
        }
        if !self.in_flight.is_empty() || !self.pending.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }

    fn ensure_channel(&mut self) -> mpsc::Sender<DiscoveryResult> {
        if let Some(sender) = &self.sender {
            return sender.clone();
        }
        let (sender, receiver) = mpsc::channel();
        self.sender = Some(sender.clone());
        self.receiver = Some(receiver);
        sender
    }
}

fn cache_path(root: &Path) -> PathBuf {
    xrtranslate_config::data_root(root)
        .join("runtime/cache")
        .join("api-models.json")
}

fn save_cache(root: &Path, cached: &BTreeMap<String, Vec<AccountModel>>) -> std::io::Result<()> {
    let path = cache_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(root))?;
    serde_json::to_writer(&mut file, cached)
        .map_err(|_| std::io::Error::other("Cannot serialize API model cache"))?;
    file.flush()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_providers_use_declared_discovery_and_private_gateways_stay_on_own_host() {
        let openrouter = resolve_query(
            "openrouter",
            ModelCapability::Translation,
            "https://openrouter.ai/api/v1/chat/completions",
            "sk-or-v1-test",
            None,
        )
        .unwrap();
        assert_eq!(openrouter.url, "https://openrouter.ai/api/v1/models/user");
        assert_eq!(
            openrouter.fallback_url.as_deref(),
            Some("https://openrouter.ai/api/v1/models?output_modalities=text")
        );
        assert_eq!(openrouter.format, ModelDiscoveryFormat::OpenrouterModels);

        let qwen_ws = resolve_query(
            "qwen",
            ModelCapability::Translation,
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions",
            "sk-test",
            Some("ws-123"),
        )
        .unwrap();
        assert_eq!(
            qwen_ws.url,
            "https://ws-123.cn-beijing.maas.aliyuncs.com/compatible-mode/v1/models"
        );
        assert_eq!(
            qwen_ws.fallback_url.as_deref(),
            Some("https://dashscope.aliyuncs.com/compatible-mode/v1/models")
        );

        let private_gateway = resolve_query(
            "openai",
            ModelCapability::Translation,
            "https://proxy.internal/v1/chat/completions",
            "sk-private-gateway-key",
            None,
        )
        .unwrap();
        assert_eq!(private_gateway.url, "https://proxy.internal/v1/models");
        assert_eq!(private_gateway.format, ModelDiscoveryFormat::OpenaiModels);
        assert_eq!(private_gateway.filter, ModelDiscoveryFilter::AllTextChat);

        let gemini = resolve_query(
            "google",
            ModelCapability::Translation,
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
            "AIza-test",
            None,
        )
        .unwrap();
        assert_eq!(
            gemini.url,
            "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000"
        );
        assert_eq!(gemini.format, ModelDiscoveryFormat::GeminiModels);
    }

    #[test]
    fn cache_round_trips_without_storing_api_keys() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = ApiModelCatalog::default();
        catalog.cached.insert(
            "openrouter".into(),
            vec![AccountModel {
                id: "anthropic/claude-sonnet-4.5".into(),
                label: "Anthropic: Claude Sonnet 4.5".into(),
            }],
        );
        save_cache(dir.path(), &catalog.cached).unwrap();
        let raw = fs::read_to_string(cache_path(dir.path())).unwrap();
        assert!(!raw.contains("api_key"));

        let mut restored = ApiModelCatalog::default();
        restored.ensure_loaded(dir.path());
        assert_eq!(
            restored.models("openrouter").unwrap()[0].id,
            "anthropic/claude-sonnet-4.5"
        );
    }
}
