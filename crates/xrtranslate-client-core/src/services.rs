//! Shared host capabilities used by native plugin controllers.
use crate::i18n::UiLanguage;
use crate::session_coordinator::{TranslationEvent, TranslationSessionOwner, TranslationTask};
use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use xrtranslate_plugin::{Client, Request};
use xrtranslate_protocol::AudioPreprocessingModels;
use xrtranslate_protocol::{AskError, AskRequest};

/// A live task can contain both microphone and system-audio streams.
#[derive(Default)]
pub struct ActiveTasks(Vec<(TranslationSessionOwner, usize)>);
impl ActiveTasks {
    pub fn begin(&mut self, task: &TranslationTask) {
        let owner = task.owner();
        self.remove(&owner);
        self.0.push((
            owner,
            task.input
                .live_source()
                .map_or(1, |source| source.routes().len()),
        ));
    }
    pub fn observe(&mut self, owner: &TranslationSessionOwner, event: &TranslationEvent) {
        if matches!(event, TranslationEvent::Finished { .. }) {
            if let Some((_, remaining)) = self.0.iter_mut().find(|(current, _)| current == owner) {
                *remaining = remaining.saturating_sub(1);
            }
            self.0.retain(|(_, remaining)| *remaining > 0);
        }
    }
    pub fn remove(&mut self, owner: &TranslationSessionOwner) {
        self.0.retain(|(current, _)| current != owner);
    }
    pub fn take(&mut self) -> impl Iterator<Item = TranslationSessionOwner> {
        std::mem::take(&mut self.0)
            .into_iter()
            .map(|(owner, _)| owner)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub source_language: String,
    pub target_language: String,
    pub capture: crate::recognition::CaptureSource,
    pub profiles: Vec<(
        crate::recognition::CaptureSource,
        crate::recognition::RecognitionSettings,
    )>,
    pub microphone_enabled: bool,
    pub system_audio_enabled: bool,
    pub language: UiLanguage,
    pub languages: xrtranslate_engine::language::LanguageCapabilities,
    pub preprocessing: AudioPreprocessingModels,
    pub default_preprocessing: xrtranslate_protocol::AudioPreprocessing,
    pub download_proxy: String,
    pub ask: bool,
    pub agent: bool,
    pub tts: bool,
    #[serde(default)]
    pub tts_reference_audio: bool,
    pub text: TextState,
}

impl Capabilities {
    /// Whether the Translation Hub enables speaker separation for a capture route.
    pub fn speaker_separation_enabled_for(&self, source: crate::recognition::CaptureSource) -> bool {
        self.profiles
            .iter()
            .find(|(route, _)| *route == source)
            .map_or(true, |(_, settings)| {
                settings.speaker_separation != xrtranslate_protocol::SpeakerSeparation::Off
            })
    }

    /// Whether the Translation Hub produces speaker identities for any route
    /// listened to by `filter` (falling back to checking all routes when both
    /// filter switches are off).
    pub fn speaker_separation_active_for(
        &self,
        filter: xrtranslate_plugin::translation::AudioSourceFilter,
    ) -> bool {
        let check_mic = filter.microphone || !filter.system_audio;
        let check_sys = filter.system_audio || !filter.microphone;
        (check_mic
            && self.speaker_separation_enabled_for(crate::recognition::CaptureSource::Microphone))
            || (check_sys
                && self.speaker_separation_enabled_for(
                    crate::recognition::CaptureSource::SystemAudio,
                ))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextState {
    pub preparing: bool,
    pub asr_only: bool,
    pub additional_target: Option<String>,
    pub microphone_sync: bool,
    #[serde(default)]
    pub input_budget: Option<usize>,
    #[serde(default)]
    pub can_copy: bool,
    #[serde(default)]
    pub recognition: Option<RecognitionInput>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecognitionInput {
    pub active: bool,
    pub revision: u64,
    pub text: String,
    pub can_copy: bool,
}

/// The same application actions used by the translation page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TextAction {
    ContextSettings,
    Clear,
    Copy,
    DismissCopy,
    CopyRecognition,
    CollectRecognition {
        enabled: bool,
        text: String,
    },
    Submit {
        text: String,
    },
    Language {
        source: String,
        target: String,
        asr_only: bool,
    },
    MicrophoneSync {
        enabled: bool,
    },
}

pub type Reply = Receiver<Result<String, AskError>>;
#[derive(Default)]
pub struct Inference {
    pending: Vec<(Request, Sender<Result<String, AskError>>)>,
}
impl Inference {
    pub fn request(&mut self, client: &Client, prompt: String) -> Reply {
        let (send, reply) = crossbeam_channel::bounded(1);
        self.pending.push((
            client.request(
                "inference.request",
                serde_json::to_value(AskRequest::Prompt { prompt }).unwrap(),
            ),
            send,
        ));
        reply
    }
    pub fn poll(&mut self) {
        self.pending.retain(|(request, send)| {
            if let Some(result) = request.poll() {
                let result = result.map_err(AskError::from).and_then(|value| {
                    match value.get("text").and_then(|v| v.as_str()) {
                        Some(text) => Ok(text.to_owned()),
                        None => Err(
                            serde_json::from_value(value["error"].clone()).unwrap_or_else(|_| {
                                AskError::from("Invalid inference response".to_owned())
                            }),
                        ),
                    }
                });
                let _ = send.send(result);
                false
            } else {
                true
            }
        });
    }
}

/// Running means every input is capturing and its inference session is ready.
/// Terminal states are published only after the task has released its inputs.
#[derive(Clone, Serialize, Deserialize)]
pub enum LiveState {
    Running,
    Stopped,
    Failed(String),
}

pub fn select_text_languages(
    text: &str,
    source: &str,
    target: &str,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    additional_target: Option<&str>,
    asr_only: bool,
) -> Result<xrtranslate_engine::language::LanguageSelection, String> {
    let capabilities = capabilities.for_text();
    if asr_only {
        return capabilities.select_with_options(source, target, None, true);
    }
    if let Some((source, target)) =
        xrtranslate_engine::auto_route_language_pair(text, source, target)
        && let Ok(selection) =
            capabilities.select_with_options(source, target, additional_target, false)
    {
        return Ok(selection);
    }
    capabilities.select_with_options(source, target, additional_target, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognition::{CaptureSource, RecognitionSettings};
    use xrtranslate_plugin::translation::AudioSourceFilter;
    use xrtranslate_protocol::SpeakerSeparation;

    fn capabilities_with_speaker(
        mic: SpeakerSeparation,
        sys: SpeakerSeparation,
    ) -> Capabilities {
        Capabilities {
            source_language: "auto".into(),
            target_language: "zh".into(),
            capture: CaptureSource::Both,
            profiles: vec![
                (
                    CaptureSource::Microphone,
                    RecognitionSettings {
                        speaker_separation: mic,
                        ..RecognitionSettings::default()
                    },
                ),
                (
                    CaptureSource::SystemAudio,
                    RecognitionSettings {
                        speaker_separation: sys,
                        ..RecognitionSettings::default()
                    },
                ),
            ],
            microphone_enabled: true,
            system_audio_enabled: true,
            language: UiLanguage::English,
            languages: xrtranslate_engine::language::LanguageCapabilities::default(),
            preprocessing: AudioPreprocessingModels::default(),
            default_preprocessing: xrtranslate_protocol::AudioPreprocessing::None,
            download_proxy: String::new(),
            ask: false,
            agent: false,
            tts: false,
            tts_reference_audio: false,
            text: TextState::default(),
        }
    }

    #[test]
    fn speaker_separation_active_tracks_listened_routes() {
        let both_off = capabilities_with_speaker(SpeakerSeparation::Off, SpeakerSeparation::Off);
        assert!(!both_off.speaker_separation_active_for(AudioSourceFilter {
            microphone: true,
            system_audio: true,
        }));

        let sys_only =
            capabilities_with_speaker(SpeakerSeparation::Off, SpeakerSeparation::Balanced);
        assert!(!sys_only.speaker_separation_active_for(AudioSourceFilter {
            microphone: true,
            system_audio: false,
        }));
        assert!(sys_only.speaker_separation_active_for(AudioSourceFilter {
            microphone: false,
            system_audio: true,
        }));
        assert!(sys_only.speaker_separation_active_for(AudioSourceFilter {
            microphone: true,
            system_audio: true,
        }));
        assert!(sys_only.speaker_separation_active_for(AudioSourceFilter {
            microphone: false,
            system_audio: false,
        }));
    }

    #[test]
    fn language_capabilities_wire_format_is_backward_compatible() {
        use xrtranslate_engine::language::{LanguageCapabilities, LanguageSet, SupportedLanguage};

        let all = LanguageCapabilities {
            recognition: Some(LanguageSet::ALL),
            translation: Some(LanguageSet::from_codes(&["en", "zh", "ht"], false)),
        };
        let encoded = serde_json::to_value(all).expect("serialize LanguageCapabilities");
        assert!(encoded["recognition"].is_u64());
        assert!(encoded["translation"].is_u64());
        assert!(encoded["recognition_high"].is_u64());
        assert!(encoded["translation_high"].is_u64());

        // Legacy v0.4.8 plugins expect u64 masks and ignore unknown *_high fields.
        #[derive(serde::Deserialize)]
        struct LegacyLanguageCapabilities {
            recognition: Option<u64>,
            translation: Option<u64>,
        }
        let legacy: LegacyLanguageCapabilities =
            serde_json::from_value(encoded.clone()).expect("legacy plugin deserialization");
        assert!(legacy.recognition.is_some());
        assert!(legacy.translation.is_some());

        // Current plugins recover the full 128-bit set, including languages at index >= 64.
        let decoded: LanguageCapabilities =
            serde_json::from_value(encoded).expect("round-trip LanguageCapabilities");
        assert_eq!(decoded, all);
        assert!(
            decoded
                .targets()
                .contains(SupportedLanguage::parse("ht").unwrap())
        );

        // Current plugins also accept legacy u64-only payloads and [u64; 2] array payloads.
        let from_legacy: LanguageCapabilities = serde_json::from_value(serde_json::json!({
            "recognition": 3u64,
            "translation": null
        }))
        .expect("deserialize legacy u64 payload");
        assert!(from_legacy.recognition.is_some());
        assert!(from_legacy.translation.is_none());

        let from_words: LanguageCapabilities = serde_json::from_value(serde_json::json!({
            "recognition": [1u64, 2u64],
            "translation": [3u64, 0u64]
        }))
        .expect("deserialize [u64; 2] payload");
        assert!(from_words.recognition.is_some());
        assert!(from_words.translation.is_some());
    }
}
