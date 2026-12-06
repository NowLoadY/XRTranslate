//! Persistent local backend identity and LAN sharing configuration helpers.

use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::RwLock,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

static IDENTITY_IO_LOCK: RwLock<()> = RwLock::new(());

const SERVER_IDENTITY_FILE: &str = "server_identity.json";

/// Stable identity for an `xrtranslate-backend` host across DHCP IP changes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ServerIdentity {
    pub instance_id: String,
    pub display_name: String,
}

impl ServerIdentity {
    /// Loads `runtime_root/server_identity.json`, or creates and persists a new identity.
    pub fn load_or_create(runtime_root: &Path) -> io::Result<Self> {
        let path = runtime_root.join(SERVER_IDENTITY_FILE);
        {
            let _read_guard = IDENTITY_IO_LOCK
                .read()
                .unwrap_or_else(|error| error.into_inner());
            if let Ok(contents) = fs::read_to_string(&path)
                && let Ok(parsed) = serde_json::from_str::<Self>(&contents)
                && !parsed.instance_id.trim().is_empty()
            {
                let display_name = if parsed.display_name.trim().is_empty() {
                    default_display_name()
                } else {
                    parsed.display_name
                };
                return Ok(Self {
                    instance_id: parsed.instance_id,
                    display_name,
                });
            }
        }

        let created = Self {
            instance_id: uuid::Uuid::new_v4().to_string(),
            display_name: default_display_name(),
        };
        created.save(runtime_root)?;
        Ok(created)
    }

    /// Atomically persists this identity into `runtime_root/server_identity.json`.
    pub fn save(&self, runtime_root: &Path) -> io::Result<()> {
        let _write_guard = IDENTITY_IO_LOCK
            .write()
            .unwrap_or_else(|error| error.into_inner());
        fs::create_dir_all(runtime_root)?;
        let path = runtime_root.join(SERVER_IDENTITY_FILE);
        let mut payload = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        payload.push('\n');
        let mut temp = tempfile::NamedTempFile::new_in(runtime_root)?;
        temp.write_all(payload.as_bytes())?;
        temp.as_file().sync_all()?;
        crate::persist_temp_file_with_retry(temp, &path).map_err(io::Error::other)
    }
}

/// Returns the default human-friendly display name for this host.
pub fn default_display_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "XRTranslate-PC".to_owned()
}

/// Returns true if the configured `server.host` accepts non-loopback LAN clients.
pub fn is_lan_host(host: &str) -> bool {
    let trimmed = host.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
}

/// Reads the current LAN sharing state (`server.host` non-loopback) from user config.
pub fn is_server_lan_sharing_enabled(
    config_path: &Path,
    project_root: &Path,
) -> Result<(bool, String, u16), String> {
    let doc = crate::load_user_config_document(config_path, project_root)
        .map_err(|error| format!("Cannot read {}: {error}", config_path.display()))?;
    let server = doc.get("server").and_then(Value::as_object);
    let host = server
        .and_then(|s| s.get("host"))
        .and_then(Value::as_str)
        .unwrap_or("0.0.0.0")
        .to_owned();
    let port = server
        .and_then(|s| s.get("port"))
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(7654);
    Ok((is_lan_host(&host), host, port))
}

/// Toggles `server.host` in user configuration between `"0.0.0.0"` and `"127.0.0.1"`.
pub fn set_server_lan_sharing(
    config_path: &Path,
    project_root: &Path,
    allow_lan: bool,
) -> Result<(), String> {
    let mut doc = crate::load_user_config_document(config_path, project_root)
        .map_err(|error| format!("Cannot read {}: {error}", config_path.display()))?;
    let root = doc
        .as_object_mut()
        .ok_or("config.json root must be an object")?;
    let server = root
        .entry("server")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or("config.json server must be an object")?;
    let desired_host = if allow_lan { "0.0.0.0" } else { "127.0.0.1" };
    server.insert("host".into(), Value::String(desired_host.into()));
    crate::save_user_config_document(config_path, project_root, &doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_persists_and_reloads_stable_instance_id() {
        let dir = tempfile::tempdir().unwrap();
        let first = ServerIdentity::load_or_create(dir.path()).unwrap();
        assert!(!first.instance_id.is_empty());
        assert!(!first.display_name.is_empty());

        let second = ServerIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(first, second);

        let renamed = ServerIdentity {
            instance_id: first.instance_id.clone(),
            display_name: "LivingRoom-PC".into(),
        };
        renamed.save(dir.path()).unwrap();
        let reloaded = ServerIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(reloaded.display_name, "LivingRoom-PC");
        assert_eq!(reloaded.instance_id, first.instance_id);
    }

    #[test]
    fn lan_host_classification_matches_loopback_and_all_interfaces() {
        assert!(is_lan_host("0.0.0.0"));
        assert!(is_lan_host("192.168.1.10"));
        assert!(!is_lan_host("127.0.0.1"));
        assert!(!is_lan_host("localhost"));
        assert!(!is_lan_host("::1"));
    }
}
