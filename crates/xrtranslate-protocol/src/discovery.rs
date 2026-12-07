//! Shared LAN service discovery, health, and connected-device contracts.

use serde::{Deserialize, Serialize};

/// mDNS service type advertised by LAN-enabled `xrtranslate-backend` instances.
pub const DISCOVERY_SERVICE_TYPE: &str = "_xrtranslate._tcp.local.";

/// Custom WebSocket close code sent when the PC host explicitly disconnects a client.
///
/// Clients receiving this close code enter a manual-disconnect idle state instead
/// of automatically reconnecting.
pub const WS_CLOSE_DISCONNECTED_BY_HOST: u16 = 4001;

/// Close reason paired with [`WS_CLOSE_DISCONNECTED_BY_HOST`].
pub const WS_CLOSE_REASON_DISCONNECTED_BY_HOST: &str = "disconnected_by_host";

/// Capabilities advertised by an `xrtranslate-backend` instance on `/healthz`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCapabilities {
    #[serde(default)]
    pub asr: bool,
    #[serde(default)]
    pub translation: bool,
    #[serde(default)]
    pub tts: bool,
    #[serde(default)]
    pub vision_vlm: bool,
}

/// Extended response returned by `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub runtime: String,
    pub protocol_version: u16,
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub capabilities: HealthCapabilities,
}

/// Summary of an active WebSocket session connected to `xrtranslate-backend`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedDeviceSummary {
    pub session_id: u64,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_name: String,
    #[serde(default)]
    pub client_platform: String,
    #[serde(default)]
    pub peer_ip: String,
    #[serde(default)]
    pub source_lang: String,
    #[serde(default)]
    pub target_lang: String,
    #[serde(default)]
    pub active_capture: bool,
    #[serde(default)]
    pub connected_ms: u64,
}

/// Request payload for `PUT /server/identity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerIdentityUpdate {
    pub display_name: String,
}

/// Host-controlled live VAD threshold and pause timings pushed via `PUT /audio/segmentation-defaults`
/// so LAN / XR headset sessions inherit PC slider changes in real time even when PC local mic is off.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HostVadDefaultsUpdate {
    pub microphone_vad_threshold: f32,
    pub microphone_vad_silence_ms: u32,
    pub system_audio_vad_threshold: f32,
    pub system_audio_vad_silence_ms: u32,
}

/// One PC-side audio capture device (microphone or system output loopback) selectable by XR clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAudioDeviceWire {
    pub id: String,
    pub name: String,
    /// `"pc_microphone"` or `"pc_loopback"`.
    pub kind: String,
    #[serde(default)]
    pub is_default: bool,
}

/// Response payload for `GET /audio/devices`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAudioDevicesResponse {
    #[serde(default)]
    pub devices: Vec<RemoteAudioDeviceWire>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_response_deserializes_legacy_payload_with_defaults() {
        let legacy = r#"{"status":"ok","runtime":"native-gguf","protocol_version":4}"#;
        let parsed: HealthResponse = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.status, "ok");
        assert_eq!(parsed.protocol_version, 4);
        assert!(parsed.instance_id.is_empty());
        assert!(!parsed.capabilities.asr);
    }

    #[test]
    fn health_response_round_trips_full_payload() {
        let full = HealthResponse {
            status: "ok".into(),
            runtime: "native-gguf".into(),
            protocol_version: 4,
            instance_id: "f47ac10b-58cc-4372-a567-0e02b2c3d479".into(),
            display_name: "Study-PC".into(),
            platform: "windows".into(),
            version: "0.4.9".into(),
            capabilities: HealthCapabilities {
                asr: true,
                translation: true,
                tts: false,
                vision_vlm: true,
            },
        };
        let encoded = serde_json::to_string(&full).unwrap();
        let decoded: HealthResponse = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, full);
    }
}
