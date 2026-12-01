//! OpenRouter account-authenticated Chat Completions transport.
//! Credentials are fetched from [`AccountStore`] per request and pinned to the
//! official OpenRouter endpoint so keys can never be redirected elsewhere.
use std::{ops::ControlFlow, time::Duration};

use serde_json::Value;
use xrtranslate_connections::{
    AccountStore, ConnectionError,
    openrouter::{self, APP_REFERER, APP_TITLE, CHAT_COMPLETIONS_ENDPOINT},
};

use crate::{
    AsyncHttpClient, ChatCompletion, HttpRequest, InferenceError, ReqwestClient,
    openai::{parse_chat_completion, stream::ChatStream},
};

const OPENROUTER_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub(crate) struct OpenRouterClient<C = ReqwestClient> {
    accounts: AccountStore,
    http: C,
}

impl OpenRouterClient<ReqwestClient> {
    pub fn new(accounts: AccountStore, endpoint: &str) -> Result<Self, InferenceError> {
        validate_endpoint(endpoint)?;
        let http = ReqwestClient::for_account_with_timeout(OPENROUTER_REQUEST_TIMEOUT).map_err(
            |source| InferenceError::Transport {
                endpoint: CHAT_COMPLETIONS_ENDPOINT.into(),
                source,
            },
        )?;
        Ok(Self { accounts, http })
    }
}

impl<C> OpenRouterClient<C> {
    #[cfg(test)]
    pub(crate) fn with_http(
        accounts: AccountStore,
        endpoint: &str,
        http: C,
    ) -> Result<Self, InferenceError> {
        validate_endpoint(endpoint)?;
        Ok(Self { accounts, http })
    }
}

impl<C: AsyncHttpClient> OpenRouterClient<C> {
    pub async fn complete(&self, payload: Value) -> Result<ChatCompletion, InferenceError> {
        let grant = openrouter::access(&self.accounts, payload["model"].as_str())
            .await
            .map_err(account_error)?;
        let request = build_request(grant.authorization(), payload, false);
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|source| InferenceError::Transport {
                endpoint: CHAT_COMPLETIONS_ENDPOINT.into(),
                source,
            })?;
        if response.status == 401 {
            let _ = openrouter::invalidate(&self.accounts, &grant).await;
            return Err(InferenceError::AccountLoginRequired {
                provider: "OpenRouter",
            });
        }
        if !(200..300).contains(&response.status) {
            return Err(http_status_error(response.status, response.retry_after));
        }
        parse_chat_completion(CHAT_COMPLETIONS_ENDPOINT, &response.body)
    }

    pub async fn stream<F, Fut>(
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
        let grant = openrouter::access(&self.accounts, payload["model"].as_str())
            .await
            .map_err(account_error)?;
        let request = build_request(grant.authorization(), payload, true);
        let mut stream = ChatStream::new(cumulative);
        let response = self
            .http
            .execute_streaming(request, |chunk| {
                let update = stream.push(&chunk);
                let completed = stream.is_completed();
                let callback = update
                    .as_ref()
                    .ok()
                    .and_then(Clone::clone)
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
                endpoint: CHAT_COMPLETIONS_ENDPOINT.into(),
                source,
            })?;
        if response.status == 401 {
            let _ = openrouter::invalidate(&self.accounts, &grant).await;
            return Err(InferenceError::AccountLoginRequired {
                provider: "OpenRouter",
            });
        }
        if !(200..300).contains(&response.status) {
            return Err(http_status_error(response.status, response.retry_after));
        }
        let completion = stream.finish(CHAT_COMPLETIONS_ENDPOINT)?;
        on_update(completion.text.clone()).await;
        Ok(completion)
    }
}

fn validate_endpoint(endpoint: &str) -> Result<(), InferenceError> {
    if endpoint != CHAT_COMPLETIONS_ENDPOINT {
        return Err(InferenceError::InvalidConfiguration {
            field: "translation.url",
            message: "OpenRouter login requires its official Chat Completions endpoint".into(),
        });
    }
    Ok(())
}

fn build_request(authorization: String, payload: Value, streaming: bool) -> HttpRequest {
    let mut request = HttpRequest::post_json(CHAT_COMPLETIONS_ENDPOINT, payload);
    request.headers.extend([
        ("authorization".into(), authorization),
        ("http-referer".into(), APP_REFERER.into()),
        ("x-title".into(), APP_TITLE.into()),
    ]);
    if streaming {
        request
            .headers
            .push(("accept".into(), "text/event-stream".into()));
    }
    request
}

fn account_error(error: ConnectionError) -> InferenceError {
    if error == ConnectionError::LoginRequired {
        InferenceError::AccountLoginRequired {
            provider: "OpenRouter",
        }
    } else {
        InferenceError::InvalidConfiguration {
            field: "translation.account",
            message: error.to_string(),
        }
    }
}

fn http_status_error(status: u16, retry_after: Option<Duration>) -> InferenceError {
    InferenceError::HttpStatus {
        endpoint: CHAT_COMPLETIONS_ENDPOINT.into(),
        status,
        retry_after,
        body_preview: match status {
            400 => "OpenRouter rejected this model or request. Refresh the account's model list.",
            402 => "OpenRouter credits are insufficient for this model. Add credits or choose a free model.",
            403 => "OpenRouter denied access to this model or key. Check your OpenRouter account settings.",
            404 => "This OpenRouter model is currently unavailable. Refresh models or choose another model.",
            429 => "OpenRouter rate limit reached. Try again later or choose another model.",
            _ => "OpenRouter could not complete the request. Please try again later.",
        }
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpResponse, TransportError};
    use serde_json::json;
    use std::{
        collections::VecDeque,
        path::PathBuf,
        sync::{Arc, Mutex},
    };
    use xrtranslate_connections::{AccountProvider, AccountStatus};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "xrtranslate-openrouter-test-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(path.join("runtime/accounts")).unwrap();
            Self(path)
        }

        fn store_with_key(&self, api_key: &str, models: &[&str]) -> AccountStore {
            let store = AccountStore::for_project_root(&self.0);
            let models: Vec<_> = models
                .iter()
                .map(|id| json!({"id": id, "label": id}))
                .collect();
            let doc = json!({
                "active": "profile-1",
                "profiles": [{
                    "id": "profile-1",
                    "subject": "openrouter-user:test",
                    "email": "",
                    "display_name": "OpenRouter",
                    "generation": "gen-1",
                    "credentials": { "api_key": api_key },
                    "expired": false,
                    "models": models
                }]
            });
            std::fs::write(
                self.0.join("runtime/accounts/openrouter.accounts.json"),
                serde_json::to_vec(&doc).unwrap(),
            )
            .unwrap();
            store
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone, Debug, Default)]
    struct MockHttp {
        requests: Arc<Mutex<Vec<HttpRequest>>>,
        responses: Arc<Mutex<VecDeque<HttpResponse>>>,
    }

    impl MockHttp {
        fn with_responses(responses: impl IntoIterator<Item = HttpResponse>) -> Self {
            Self {
                requests: Default::default(),
                responses: Arc::new(Mutex::new(responses.into_iter().collect())),
            }
        }
    }

    impl AsyncHttpClient for MockHttp {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.requests.lock().unwrap().push(request);
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| TransportError::new("mock", "no scripted response"))
        }

        async fn execute_streaming<F, Fut>(
            &self,
            request: HttpRequest,
            mut on_chunk: F,
        ) -> Result<HttpResponse, TransportError>
        where
            F: FnMut(Vec<u8>) -> Fut + Send,
            Fut: Future<Output = Result<ControlFlow<()>, TransportError>> + Send,
        {
            let mut response = self.execute(request).await?;
            if (200..300).contains(&response.status) {
                let body = std::mem::take(&mut response.body);
                for event in body.split_inclusive("\n\n") {
                    if on_chunk(event.as_bytes().to_vec()).await?.is_break() {
                        break;
                    }
                }
            }
            Ok(response)
        }
    }

    #[test]
    fn rejects_non_official_endpoint() {
        let root = TempRoot::new();
        let store = root.store_with_key("sk-or-v1-test", &["openrouter/free"]);
        let error = OpenRouterClient::with_http(
            store,
            "https://evil.example/api/v1/chat/completions",
            MockHttp::default(),
        )
        .unwrap_err();
        assert!(matches!(
            error,
            InferenceError::InvalidConfiguration {
                field: "translation.url",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn complete_attaches_headers_and_invalidates_on_401() {
        let root = TempRoot::new();
        let store = root.store_with_key("sk-or-v1-secret-token", &["anthropic/claude-sonnet-4"]);
        let http = MockHttp::with_responses([
            HttpResponse {
                status: 200,
                body: json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "role": "assistant", "content": "{\"action\":{\"done\":\"ok\"},\"memory\":\"done\"}" }
                    }],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20 }
                })
                .to_string(),
                retry_after: None,
            },
            HttpResponse {
                status: 401,
                body: "unauthorized".into(),
                retry_after: None,
            },
        ]);
        let client = OpenRouterClient::with_http(
            store.clone(),
            CHAT_COMPLETIONS_ENDPOINT,
            http.clone(),
        )
        .unwrap();

        let completion = client
            .complete(json!({
                "model": "anthropic/claude-sonnet-4",
                "messages": [{"role": "user", "content": "Hello"}]
            }))
            .await
            .unwrap();
        assert_eq!(
            completion.text,
            "{\"action\":{\"done\":\"ok\"},\"memory\":\"done\"}"
        );
        assert_eq!(
            completion.usage.as_ref().and_then(|u| u.total_tokens),
            Some(20)
        );
        {
            let requests = http.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert!(
                requests[0]
                    .headers
                    .contains(&("authorization".into(), "Bearer sk-or-v1-secret-token".into()))
            );
            assert!(
                requests[0]
                    .headers
                    .contains(&("http-referer".into(), APP_REFERER.into()))
            );
            assert!(
                requests[0]
                    .headers
                    .contains(&("x-title".into(), APP_TITLE.into()))
            );
        }

        let err = client
            .complete(json!({
                "model": "anthropic/claude-sonnet-4",
                "messages": [{"role": "user", "content": "Again"}]
            }))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            InferenceError::AccountLoginRequired {
                provider: "OpenRouter"
            }
        );
        assert_eq!(
            store.status(AccountProvider::Openrouter),
            AccountStatus::Expired
        );
    }

    #[tokio::test]
    async fn stream_handles_openrouter_processing_comments_and_empty_finish_reason() {
        let root = TempRoot::new();
        let store = root.store_with_key("sk-or-v1-secret-token", &["openrouter/free"]);
        let sse_body = concat!(
            ": OPENROUTER PROCESSING\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"},\"finish_reason\":\"\"}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
            "data: [DONE]\n\n"
        );
        let http = MockHttp::with_responses([HttpResponse {
            status: 200,
            body: sse_body.into(),
            retry_after: None,
        }]);
        let client =
            OpenRouterClient::with_http(store, CHAT_COMPLETIONS_ENDPOINT, http).unwrap();

        let mut updates = Vec::new();
        let completion = client
            .stream(
                json!({
                    "model": "openrouter/free",
                    "messages": [{"role": "user", "content": "Hi"}]
                }),
                false,
                |text| {
                    updates.push(text);
                    std::future::ready(())
                },
            )
            .await
            .unwrap();
        assert_eq!(completion.text, "Hello world");
        assert_eq!(
            completion.usage.as_ref().and_then(|u| u.total_tokens),
            Some(7)
        );
        assert!(updates.contains(&"Hello ".to_owned()));
        assert_eq!(updates.last().map(String::as_str), Some("Hello world"));
    }

    #[tokio::test]
    async fn maps_credit_errors_without_leaking_credentials() {
        let root = TempRoot::new();
        let secret = "sk-or-v1-do-not-leak-me";
        let store = root.store_with_key(secret, &["openai/gpt-4.1"]);
        let http = MockHttp::with_responses([HttpResponse {
            status: 402,
            body: format!("insufficient credits for {secret}"),
            retry_after: None,
        }]);
        let client =
            OpenRouterClient::with_http(store, CHAT_COMPLETIONS_ENDPOINT, http).unwrap();

        let err = client
            .complete(json!({
                "model": "openai/gpt-4.1",
                "messages": [{"role": "user", "content": "Translate"}]
            }))
            .await
            .unwrap_err();
        let rendered = err.to_string();
        assert!(rendered.contains("credits are insufficient"));
        assert!(!rendered.contains(secret));
    }
}
