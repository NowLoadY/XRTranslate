//! Persistent remembered-server registry and auto-connect selection policy.

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use xrtranslate_protocol::HealthCapabilities;

const SAVED_SERVERS_FILE: &str = "saved_servers.json";

/// Discovered or verified backend instance candidate on the LAN.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredServer {
    pub instance_id: String,
    pub display_name: String,
    pub host: String,
    pub port: u16,
    pub rtt_ms: u64,
    pub protocol_version: u16,
    pub platform: String,
    pub version: String,
    pub capabilities: HealthCapabilities,
}

impl DiscoveredServer {
    /// WebSocket URL for connecting to this backend.
    pub fn ws_url(&self) -> String {
        format!("ws://{}:{}/ws", format_host_for_url(&self.host), self.port)
    }

    /// HTTP base URL for probing this backend.
    pub fn http_url(&self) -> String {
        format!("http://{}:{}", format_host_for_url(&self.host), self.port)
    }
}

/// Persisted remote PC server remembered by a client (desktop, PICO, or mobile).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberedServer {
    pub instance_id: String,
    pub display_name: String,
    pub last_known_host: String,
    pub port: u16,
    pub auto_connect: bool,
    pub last_connected_ms: u64,
}

impl RememberedServer {
    pub fn ws_url(&self) -> String {
        format!(
            "ws://{}:{}/ws",
            format_host_for_url(&self.last_known_host),
            self.port
        )
    }
}

/// Persistent client-side registry of remembered servers and user connection intent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedServersRegistry {
    #[serde(default)]
    pub preferred_instance_id: Option<String>,
    /// True when the user explicitly clicked Disconnect or received host close code 4001.
    /// Suppresses automatic reconnect until the user connects again.
    #[serde(default)]
    pub user_disconnected: bool,
    #[serde(default)]
    pub servers: Vec<RememberedServer>,
}

impl SavedServersRegistry {
    pub fn load(runtime_dir: &Path) -> Self {
        let path = runtime_dir.join(SAVED_SERVERS_FILE);
        fs::read_to_string(path)
            .ok()
            .and_then(|contents| serde_json::from_str::<Self>(&contents).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, runtime_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(runtime_dir)?;
        let path = runtime_dir.join(SAVED_SERVERS_FILE);
        let mut payload = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        payload.push('\n');
        let mut temp = tempfile::NamedTempFile::new_in(runtime_dir)?;
        temp.write_all(payload.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map(|_| ()).map_err(|e| e.error)
    }

    /// Records a successful connection, clearing any manual-disconnect guard.
    pub fn upsert_connected(
        &mut self,
        instance_id: &str,
        display_name: &str,
        host: &str,
        port: u16,
        now_ms: u64,
    ) {
        let id = instance_id.trim();
        if id.is_empty() {
            return;
        }
        self.user_disconnected = false;
        self.preferred_instance_id = Some(id.to_owned());
        if let Some(existing) = self.servers.iter_mut().find(|s| s.instance_id == id) {
            existing.display_name = display_name.to_owned();
            existing.last_known_host = host.to_owned();
            existing.port = port;
            existing.last_connected_ms = now_ms;
        } else {
            self.servers.push(RememberedServer {
                instance_id: id.to_owned(),
                display_name: display_name.to_owned(),
                last_known_host: host.to_owned(),
                port,
                auto_connect: true,
                last_connected_ms: now_ms,
            });
        }
        self.servers
            .sort_by(|a, b| b.last_connected_ms.cmp(&a.last_connected_ms));
    }

    pub fn set_auto_connect(&mut self, instance_id: &str, enabled: bool) -> bool {
        if let Some(server) = self
            .servers
            .iter_mut()
            .find(|s| s.instance_id == instance_id)
        {
            server.auto_connect = enabled;
            true
        } else {
            false
        }
    }

    pub fn mark_user_disconnected(&mut self, disconnected: bool) {
        self.user_disconnected = disconnected;
    }

    pub fn forget(&mut self, instance_id: &str) -> bool {
        let before = self.servers.len();
        self.servers.retain(|s| s.instance_id != instance_id);
        if self.preferred_instance_id.as_deref() == Some(instance_id) {
            self.preferred_instance_id = self
                .servers
                .iter()
                .find(|s| s.auto_connect)
                .map(|s| s.instance_id.clone());
        }
        self.servers.len() != before
    }

    /// Selects the target server and resolved WebSocket URL for auto-connect.
    ///
    /// Matches by `instance_id` against `discovered` first so DHCP IP changes
    /// are followed seamlessly without user intervention.
    pub fn select_auto_connect_target(
        &self,
        discovered: &[DiscoveredServer],
    ) -> Option<(&RememberedServer, String)> {
        if self.user_disconnected {
            return None;
        }
        let candidate = self
            .preferred_instance_id
            .as_deref()
            .and_then(|id| {
                self.servers
                    .iter()
                    .find(|s| s.instance_id == id && s.auto_connect)
            })
            .or_else(|| self.servers.iter().find(|s| s.auto_connect))?;

        if let Some(live) = discovered
            .iter()
            .find(|d| d.instance_id == candidate.instance_id)
        {
            return Some((candidate, live.ws_url()));
        }
        Some((candidate, candidate.ws_url()))
    }
}

fn format_host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_discovered(id: &str, host: &str, rtt_ms: u64) -> DiscoveredServer {
        DiscoveredServer {
            instance_id: id.into(),
            display_name: "Study-PC".into(),
            host: host.into(),
            port: 7654,
            rtt_ms,
            protocol_version: 4,
            platform: "windows".into(),
            version: "0.4.9".into(),
            capabilities: HealthCapabilities {
                asr: true,
                translation: true,
                tts: false,
                vision_vlm: false,
            },
        }
    }

    #[test]
    fn follows_same_instance_id_when_lan_ip_changes() {
        let mut reg = SavedServersRegistry::default();
        reg.upsert_connected("pc-1", "Study-PC", "192.168.1.20", 7654, 100);
        let live = vec![sample_discovered("pc-1", "192.168.1.99", 4)];
        let (server, url) = reg.select_auto_connect_target(&live).unwrap();
        assert_eq!(server.instance_id, "pc-1");
        assert_eq!(url, "ws://192.168.1.99:7654/ws");
    }

    #[test]
    fn user_disconnect_blocks_auto_reconnect_until_reconnected() {
        let mut reg = SavedServersRegistry::default();
        reg.upsert_connected("pc-1", "Study-PC", "192.168.1.20", 7654, 100);
        reg.mark_user_disconnected(true);
        assert!(reg.select_auto_connect_target(&[]).is_none());

        reg.upsert_connected("pc-2", "LivingRoom-PC", "192.168.1.30", 7654, 200);
        let (server, url) = reg.select_auto_connect_target(&[]).unwrap();
        assert_eq!(server.instance_id, "pc-2");
        assert_eq!(url, "ws://192.168.1.30:7654/ws");
    }

    #[test]
    fn forget_clears_preferred_and_persists_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = SavedServersRegistry::default();
        reg.upsert_connected("pc-1", "Study-PC", "192.168.1.20", 7654, 100);
        reg.upsert_connected("pc-2", "LivingRoom-PC", "192.168.1.30", 7654, 200);
        assert!(reg.forget("pc-2"));
        assert_eq!(reg.preferred_instance_id.as_deref(), Some("pc-1"));
        reg.save(dir.path()).unwrap();

        let reloaded = SavedServersRegistry::load(dir.path());
        assert_eq!(reloaded, reg);
    }
}
