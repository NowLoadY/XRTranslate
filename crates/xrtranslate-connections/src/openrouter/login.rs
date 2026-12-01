use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const USER_SUBJECT_PREFIX: &str = "openrouter-user:";
const KEY_SUBJECT_PREFIX: &str = "openrouter-key:";

struct Attempt {
    state: String,
    verifier: String,
    redirect: String,
}

impl Attempt {
    fn url(&self) -> String {
        let mut url = url::Url::parse(AUTH_URL).expect("valid OpenRouter auth URL");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        {
            let mut query = url.query_pairs_mut();
            query.extend_pairs([
                ("callback_url", self.redirect.as_str()),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ]);
        }
        url.into()
    }

    fn callback(&self, target: &str) -> Result<String> {
        let url = url::Url::parse(&format!("http://127.0.0.1{target}"))
            .map_err(|_| Error::InvalidAuthorization)?;
        if url.path() != format!("/auth/callback/{}", self.state) {
            return Err(Error::InvalidAuthorization);
        }
        let pairs: Vec<_> = url.query_pairs().collect();
        if ["code", "error"]
            .iter()
            .any(|name| pairs.iter().filter(|(key, _)| key == name).count() > 1)
        {
            return Err(Error::InvalidAuthorization);
        }
        let field = |name: &str| {
            let values: Vec<_> = pairs
                .iter()
                .filter(|(key, _)| key == name)
                .map(|(_, value)| value.as_ref())
                .collect();
            (values.len() == 1).then(|| values[0])
        };
        if field("error").is_some() {
            return Err(Error::Cancelled);
        }
        let code = field("code")
            .filter(|code| !code.is_empty() && code.len() <= 4096)
            .ok_or(Error::InvalidAuthorization)?;
        Ok(code.to_owned())
    }
}

/// Hosts open the supplied URL with the system browser. No browser profile or
/// credential is imported. Cancellation drops the listener and pending I/O.
pub async fn sign_in(
    store: &AccountStore,
    profile_id: Option<&str>,
    cancelled: Arc<AtomicBool>,
    open_browser: impl FnOnce(String) -> Result<()>,
) -> Result<()> {
    let returning = if let Some(id) = profile_id {
        let _lock = store::lock(store).await?;
        let state = State::load(store)?;
        Some(state.profile(id).cloned().ok_or(Error::LoginRequired)?)
    } else {
        None
    };
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| Error::Network)?;
    let state = uuid::Uuid::new_v4().simple().to_string();
    let port = listener.local_addr().map_err(|_| Error::Network)?.port();
    let attempt = Attempt {
        redirect: format!("http://127.0.0.1:{port}/auth/callback/{state}"),
        state,
        verifier: format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
    };
    if cancelled.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    open_browser(attempt.url())?;
    let operation = async {
        loop {
            let (mut socket, peer) = listener.accept().await.map_err(|_| Error::Network)?;
            if !peer.ip().is_loopback() {
                continue;
            }
            let request =
                tokio::time::timeout(Duration::from_secs(3), read_target(&mut socket)).await;
            let Ok(Ok(target)) = request else {
                continue;
            };
            let code = match attempt.callback(&target) {
                Ok(code) => code,
                Err(Error::Cancelled) => {
                    reply(&mut socket, false).await;
                    return Err(Error::Cancelled);
                }
                Err(_) => {
                    reply(&mut socket, false).await;
                    continue;
                }
            };
            let result = complete(store, &attempt, &code, returning.as_ref(), &cancelled).await;
            reply(&mut socket, result.is_ok()).await;
            return result;
        }
    };
    tokio::select! {
        result = operation => result,
        _ = async {
            loop {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => Err(Error::Cancelled),
        _ = tokio::time::sleep(Duration::from_secs(15 * 60)) => Err(Error::Cancelled),
    }
}

async fn complete(
    store: &AccountStore,
    attempt: &Attempt,
    code: &str,
    returning: Option<&store::Profile>,
    cancelled: &AtomicBool,
) -> Result<()> {
    let client = client()?;
    let exchanged = exchange(&client, code, &attempt.verifier).await?;
    let info = fetch_key_info(&client, &exchanged.key).await?;
    let models = discover_models(&client, &exchanged.key, info.prefer_free()).await?;

    let _lock = store::lock(store).await?;
    if cancelled.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    let mut state = State::load(store)?;
    if let Some(original) = returning
        && !state
            .profiles
            .iter()
            .any(|p| p.id == original.id && p.generation == original.generation)
    {
        return Err(Error::Cancelled);
    }

    let user_subject = exchanged
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .map(|id| format!("{USER_SUBJECT_PREFIX}{id}"));

    if let Some(original) = returning
        && original.subject.starts_with(USER_SUBJECT_PREFIX)
        && let Some(subject) = &user_subject
        && original.subject != *subject
    {
        return Err(Error::InvalidAuthorization);
    }

    let id = if let Some(original) = returning {
        original.id.clone()
    } else if let Some(subject) = &user_subject
        && let Some(existing) = state.profiles.iter().find(|p| p.subject == *subject)
    {
        existing.id.clone()
    } else {
        uuid::Uuid::new_v4().to_string()
    };

    let subject = user_subject.unwrap_or_else(|| {
        returning
            .map(|original| original.subject.clone())
            .unwrap_or_else(|| format!("{KEY_SUBJECT_PREFIX}{id}"))
    });

    let display_name = profile_display_name(&info, &exchanged.key);
    let profile = store::Profile {
        id,
        subject,
        email: String::new(),
        display_name,
        generation: uuid::Uuid::new_v4().to_string(),
        credentials: Some(Credentials {
            api_key: exchanged.key,
        }),
        expired: false,
        models,
    };
    state.connect(profile);
    state.save(store)
}

async fn read_target(socket: &mut TcpStream) -> Result<String> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    while !bytes.windows(4).any(|s| s == b"\r\n\r\n") {
        let count = socket.read(&mut chunk).await.map_err(|_| Error::Network)?;
        if count == 0 || bytes.len() + count > 16384 {
            return Err(Error::InvalidAuthorization);
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let request = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidAuthorization)?;
    let mut parts = request
        .lines()
        .next()
        .ok_or(Error::InvalidAuthorization)?
        .split_whitespace();
    if parts.next() != Some("GET") {
        return Err(Error::InvalidAuthorization);
    }
    let target = parts
        .next()
        .filter(|s| s.starts_with("/auth/callback/"))
        .ok_or(Error::InvalidAuthorization)?;
    Ok(target.into())
}

async fn reply(socket: &mut TcpStream, success: bool) {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let body = include_str!("../chatgpt/callback.html")
        .replace("{{success}}", if success { "true" } else { "false" })
        .replace(
            "{{title}}",
            if success {
                "You're connected"
            } else {
                "Sign-in wasn't completed"
            },
        )
        .replace(
            "{{detail}}",
            if success {
                "Return to XRTranslate. You can close this tab."
            } else {
                "Return to XRTranslate to try again."
            },
        )
        .replace("{{nonce}}", &nonce);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; base-uri 'none'; form-action 'none'\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_is_bound_to_attempt_path_and_rejects_duplicates() {
        let attempt = Attempt {
            state: "attemptnonce".into(),
            verifier: "verifier-secret-value".into(),
            redirect: "http://127.0.0.1:43210/auth/callback/attemptnonce".into(),
        };
        assert_eq!(
            attempt.callback("/auth/callback/attemptnonce?code=auth123"),
            Ok("auth123".into())
        );
        assert_eq!(
            attempt.callback("/auth/callback/attemptnonce?error=access_denied"),
            Err(Error::Cancelled)
        );
        assert!(attempt.callback("/auth/callback/other?code=auth123").is_err());
        assert!(attempt.callback("/auth/callback/attemptnonce").is_err());
        assert!(attempt.callback("/auth/callback/attemptnonce?code=").is_err());
        assert!(
            attempt
                .callback("/auth/callback/attemptnonce?code=a&code=b")
                .is_err()
        );

        let url = url::Url::parse(&attempt.url()).unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("openrouter.ai"));
        assert_eq!(url.path(), "/auth");
        let params: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(params.get("callback_url"), Some(&attempt.redirect));
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        let expected_challenge =
            URL_SAFE_NO_PAD.encode(Sha256::digest(attempt.verifier.as_bytes()));
        assert_eq!(params.get("code_challenge"), Some(&expected_challenge));
    }
}
