// Use the Windows GUI subsystem in release builds so double-clicking the
// executable never creates a transient console. Keep the console subsystem in
// debug builds for direct terminal logs and developer visibility.

use crossbeam_channel::{Receiver, Sender, bounded};
use eframe::egui;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};

mod account_connections;
mod api_models;
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod android_text_actions;
#[cfg(target_os = "android")]
mod android_translation_history;
mod app_update;
mod ask;
mod audio;
#[cfg(target_os = "linux")]
mod audio_linux;
pub use xrtranslate_client_core::audio_playback;
mod audio_preprocessing_host;
pub use xrtranslate_client_core::audio_processing;
mod audio_studio;
mod backend;
mod child_process;
mod client_settings;
pub(crate) mod contributors;
#[cfg(windows)]
mod desktop_lifecycle;
mod desktop_shortcut;
mod diagnostics;
mod director_audio;
#[cfg(test)]
mod director_feedback_tests;
mod director_host;
#[cfg(test)]
mod director_tools_tests;
mod live_sessions;
pub use xrtranslate_client_core::export;
pub use xrtranslate_client_core::feature_access;
pub use xrtranslate_client_core::file_dialog;
mod history;
mod inference_mode;
pub use xrtranslate_client_core::i18n;
mod logging;
pub(crate) mod media_import;
mod model_install;
mod network;
#[cfg(any(windows, target_os = "linux"))]
mod ocr_capture;
#[cfg(any(windows, target_os = "linux"))]
mod ocr_runtime;
mod onboarding;
mod overlay_ipc;
mod overlay_manager;
#[cfg(any(windows, target_os = "linux"))]
mod overlay_native;
mod plugin_host;
mod plugins;
mod presentation;
#[cfg(any(windows, target_os = "linux"))]
mod quick_translate;
mod runtime_install;
mod runtime_lifecycle;
#[cfg(any(windows, target_os = "linux"))]
mod screen_capture;
#[cfg(any(windows, target_os = "linux"))]
mod screen_text_host;
mod service_config;
pub mod session_coordinator;
#[cfg(any(windows, target_os = "linux"))]
mod storage_migration;
pub use xrtranslate_client_core::streaming;
mod text_collection;
mod text_input;
mod text_translation;
mod translation_service;
mod ui;
pub use xrtranslate_client_core::usage_guidelines;
pub mod version;
use xrtranslate_client_core::voice_interaction;
mod voice_interaction_host;
mod voicemeeter;
mod window_backdrop;

use audio::{
    AudioApplication, AudioRouteConfig, AudioRouteLoopbackConfig, AudioRouteLoopbackTarget,
    AudioRouteMediaConfig, AudioRouteSourceConfig, AudioSystem, InputConfigInfo, InputDevice,
    OutputDevice,
};
use audio_studio::{
    ApplicationSelection, AudioDeviceRole, AudioGraph, AudioNodeKind, AudioStudioController,
    AudioStudioHostAction, AudioStudioHostEvent, AudioStudioUiAction, HostAudioApplication,
    HostAudioCapabilities, HostAudioDevice, HostAudioSnapshot, SystemAudioCapture,
    VoiceMeeterBus as StudioVoiceMeeterBus, VoiceMeeterEdition as StudioVoiceMeeterEdition,
    VoiceMeeterInputSnapshot, VoiceMeeterSnapshot, VoiceMeeterStripIndex,
};
use client_settings::{CaptureSource, ClientSettings, RecognitionSettings};
use history::{
    PendingAuthoritativeRecognition, PendingAuthoritativeTranslation, PendingFinalAsr,
    PendingRecognitionWindow, RecognitionHistoryEntry, TranslationHistoryEntry,
    collect_authoritative_recognition_snapshot, collect_authoritative_translation_snapshot,
    collect_recognition_window, merge_authoritative_recognition_snapshot,
    merge_authoritative_translation_snapshot, merge_stream_recognition, merge_stream_translation,
    upsert_completed_translation,
};
use i18n::UiLanguage;
use network::{ExternalAudioGate, SessionConfig, SessionEvent, start_session};
use xrtranslate_client_core::services::LiveState;
mod osc_transport;
mod system_metrics;
use osc_transport::TransportOwner;
use plugins::{PluginId, PluginPages};
pub(crate) use presentation::speaker::compact_speaker_label;
use session_coordinator::{
    CaptionUpdate, HostOutputEvent, HostOutputSubscriber, PluginSessionBinding,
    SessionEventSubscriber, TranslationEvent, TranslationOutcome, TranslationSessionOwner,
};
use ui::{NavigationState, Page};
use xrtranslate_prompt::{PromptTemplateLibrary, TaskContext};
use xrtranslate_protocol::PromptGraphSet;

use session_coordinator::{TranslationInput, TranslationTask};
pub use xrtranslate_engine::language::LANGUAGE_OPTIONS;
use xrtranslate_engine::language::{LanguageCapabilities, LanguageSelection, LanguageSet};

/// Capture callbacks never block. A bounded handoff prevents an overloaded
/// network/model path from turning old audio into ever-growing live latency.
const LIVE_AUDIO_QUEUE_CAPACITY: usize = 64;
const MAX_PENDING_COMPANION_ERRORS: usize = 32;

pub use xrtranslate_client_core::{language_label, languages_conflict};

#[derive(Clone, Debug, PartialEq)]
struct AudioStudioAsrPlan {
    capture_source: CaptureSource,
    microphone_device_id: Option<String>,
    system_audio_input: Option<SystemAudioInputSelection>,
    microphone_effects: Vec<audio_processing::SourceEffect>,
    system_audio_effects: Vec<audio_processing::SourceEffect>,
}

impl AudioStudioAsrPlan {
    fn matches_current_settings(
        &self,
        capture_source: CaptureSource,
        microphone_device_id: &str,
        system_audio_input: &SystemAudioInputSelection,
    ) -> bool {
        self.capture_source == capture_source
            && self
                .microphone_device_id
                .as_ref()
                .is_none_or(|device_id| device_id == microphone_device_id)
            && self
                .system_audio_input
                .as_ref()
                .is_none_or(|input| input == system_audio_input)
    }
}

/// The one authoritative system-audio input used by the Translation pipeline.
/// Endpoint IDs and stable application identities belong here; a process ID is
/// resolved only when capture starts, because it changes whenever an app restarts.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SystemAudioInputSelection {
    Endpoint { device_id: String },
    Application { application: ApplicationSelection },
}

#[derive(Clone, Debug)]
struct CompiledAudioStudioGraph {
    routes: Vec<AudioRouteConfig>,
    asr: Option<AudioStudioAsrPlan>,
}

/// Resolve a source's processing in wire order, independently of node storage
/// order. Gains after a mixer distribute over its inputs; a gate must precede
/// mixing so unrelated sources cannot open one another's gate.
fn audio_source_effects(
    graph: &audio_studio::AudioGraph,
    source: &audio_studio::NodeId,
    sink: &audio_studio::NodeId,
) -> Result<Vec<audio_processing::SourceEffect>, String> {
    use audio_processing::SourceEffect;
    use audio_studio::{AudioNodeKind, AudioProcessor, NodeId};
    fn paths(
        graph: &audio_studio::AudioGraph,
        current: &NodeId,
        sink: &NodeId,
        path: &mut Vec<NodeId>,
        found: &mut Vec<Vec<NodeId>>,
    ) {
        if path.contains(current) || found.len() > 1 {
            return;
        }
        let Some(node) = graph.node(current).filter(|node| !node.bypassed) else {
            return;
        };
        path.push(node.id.clone());
        if current == sink {
            found.push(path.clone());
        } else {
            for link in graph
                .links
                .iter()
                .filter(|link| link.enabled && link.from.node_id == *current)
            {
                paths(graph, &link.to.node_id, sink, path, found);
            }
        }
        path.pop();
    }
    let mut found = Vec::new();
    paths(graph, source, sink, &mut Vec::new(), &mut found);
    if found.len() > 1 {
        return Err(
            "A source reaches the same output more than once; keep one path per source and output"
                .into(),
        );
    }
    let mut effects = Vec::new();
    for id in found.first().into_iter().flatten() {
        match &graph.node(id).unwrap().kind {
            AudioNodeKind::Processing {
                processor: AudioProcessor::Gain { gain_db },
            } => {
                if !gain_db.is_finite() {
                    return Err("Gain must be finite".into());
                }
                effects.push(SourceEffect::Gain(
                    10.0_f32.powf(gain_db / 20.0).clamp(0.0, 8.0),
                ));
            }
            AudioNodeKind::Processing {
                processor: AudioProcessor::NoiseGate { threshold_db },
            } => {
                if !threshold_db.is_finite() || !(-80.0..=0.0).contains(threshold_db) {
                    return Err("Noise gate threshold must be between -80 and 0 dBFS".into());
                }
                let other_sources = graph
                    .nodes
                    .iter()
                    .filter(|node| node.kind.is_source() && node.id != *source)
                    .any(|node| {
                        let mut upstream_paths = Vec::new();
                        paths(graph, &node.id, id, &mut Vec::new(), &mut upstream_paths);
                        !upstream_paths.is_empty()
                    });
                if other_sources {
                    return Err(
                        "Place each noise gate before the mixer, directly after its source".into(),
                    );
                }
                effects.push(SourceEffect::NoiseGate(*threshold_db));
            }
            _ => {}
        }
    }
    Ok(effects)
}

/// Compiles plugin-owned graph semantics into the host's existing neutral
/// capabilities. Render branches become independent real-time audio routes;
/// one ASR branch becomes the ordinary translation capture lifecycle.
fn compile_audio_studio_route(
    graph: &audio_studio::AudioGraph,
) -> Result<CompiledAudioStudioGraph, String> {
    use audio_studio::{AudioNodeKind, AudioProcessor, NodeId};

    let validation = graph.validate();
    if !validation.is_valid() {
        let summary = validation
            .issues
            .iter()
            .take(3)
            .map(|issue| issue.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!("Audio graph is invalid: {summary}"));
    }

    let upstream_of = |sink: &NodeId| {
        let mut reverse = std::collections::HashMap::<NodeId, Vec<NodeId>>::new();
        for link in graph.links.iter().filter(|link| link.enabled) {
            reverse
                .entry(link.to.node_id.clone())
                .or_default()
                .push(link.from.node_id.clone());
        }
        let mut upstream = std::collections::HashSet::new();
        let mut pending = vec![sink.clone()];
        while let Some(node_id) = pending.pop() {
            if !upstream.insert(node_id.clone()) {
                continue;
            }
            if graph.node(&node_id).is_some_and(|node| node.bypassed) {
                upstream.remove(&node_id);
                continue;
            }
            if let Some(inputs) = reverse.get(&node_id) {
                pending.extend(inputs.iter().cloned());
            }
        }
        upstream
    };

    let render_sinks = graph
        .nodes
        .iter()
        .filter(|node| {
            !node.bypassed
                && matches!(
                    node.kind,
                    AudioNodeKind::MonitorOutput { .. }
                        | AudioNodeKind::GameMicrophoneOutput {
                            device_id: Some(_),
                            ..
                        }
                )
                && graph.has_enabled_source_path(&node.id)
        })
        .collect::<Vec<_>>();
    let routes =
        render_sinks
            .into_iter()
            .map(|render_sink| -> Result<AudioRouteConfig, String> {
                let upstream = upstream_of(&render_sink.id);
                let mut route = AudioRouteConfig {
                    follow_tts: matches!(render_sink.kind, AudioNodeKind::GameMicrophoneOutput { follow_tts: true, .. }),
                    output_device_id: render_sink
                        .kind
                        .selected_device()
                        .map(|device| device.0.clone())
                        .unwrap_or_default(),
                    tts_gain: None,
                    ..AudioRouteConfig::default()
                };
                for node in graph
                    .nodes
                    .iter()
                    .filter(|node| upstream.contains(&node.id) && !node.bypassed)
                {
                    match &node.kind {
                        AudioNodeKind::Microphone { device_id } => {
                            if route.microphone.is_some() {
                                return Err(
                                    "The current executor supports one microphone source".into()
                                );
                            }
                            route.microphone = Some(AudioRouteSourceConfig {
                                device_id: device_id
                                    .as_ref()
                                    .map(|device| device.0.clone())
                                    .unwrap_or_default(),
                                gain: 1.0,
                                effects: audio_source_effects(graph, &node.id, &render_sink.id)?,
                            });
                        }
                        AudioNodeKind::SystemAudio { capture } => {
                            if route.system_loopback.is_some() {
                                return Err(
                                    "The current executor supports one system-audio source".into(),
                                );
                            }
                            let target = match capture {
                                SystemAudioCapture::Endpoint { device_id, .. } => {
                                    AudioRouteLoopbackTarget::Endpoint {
                                        device_id: device_id
                                            .as_ref()
                                            .map(|device| device.0.clone())
                                            .unwrap_or_default(),
                                    }
                                }
                                SystemAudioCapture::Application {
                                    application,
                                    resolved_process_id,
                                } => AudioRouteLoopbackTarget::Application {
                                    process_id: resolved_process_id.ok_or_else(|| {
                                        "The selected application's audio session is unavailable"
                                            .to_owned()
                                    })?,
                                    application_name: application
                                        .as_ref()
                                        .map(|application| application.display_name.clone())
                                        .unwrap_or_else(|| "selected application".into()),
                                },
                            };
                            route.system_loopback = Some(AudioRouteLoopbackConfig {
                                target,
                                gain: 1.0,
                                effects: audio_source_effects(graph, &node.id, &render_sink.id)?,
                            });
                        }
                        AudioNodeKind::TextToSpeech => {
                            route.tts_gain = Some(1.0);
                            route.tts_effects =
                                audio_source_effects(graph, &node.id, &render_sink.id)?;
                        }
                        AudioNodeKind::Media {
                            source,
                            loop_playback,
                        } => {
                            route.media.push(AudioRouteMediaConfig {
                                path: source
                                    .clone()
                                    .filter(|source| !source.trim().is_empty())
                                    .ok_or("Select a media file")?,
                                loop_playback: *loop_playback,
                                effects: audio_source_effects(graph, &node.id, &render_sink.id)?,
                            });
                        }
                        AudioNodeKind::Processing {
                            processor:
                                AudioProcessor::Gain { .. } | AudioProcessor::NoiseGate { .. },
                        } => {}
                        AudioNodeKind::Processing {
                            processor:
                                AudioProcessor::Compressor { .. } | AudioProcessor::Ducker { .. },
                        } => {
                            return Err(
                                "This processor is not available in the real-time executor".into(),
                            );
                        }
                        AudioNodeKind::Processing {
                            processor: AudioProcessor::Limiter { ceiling_db },
                        } => {
                            route.output_ceiling = route
                                .output_ceiling
                                .min(10.0_f32.powf(ceiling_db / 20.0).clamp(0.01, 1.0));
                        }
                        AudioNodeKind::Mixer
                        | AudioNodeKind::AsrTap
                        | AudioNodeKind::MonitorOutput { .. }
                        | AudioNodeKind::GameMicrophoneOutput { .. } => {}
                    }
                }
                if route.microphone.is_none()
                    && route.system_loopback.is_none()
                    && route.tts_gain.is_none()
                    && route.media.is_empty()
                {
                    return Err("The selected output has no executable audio source".into());
                }
                if route.follow_tts && (route.microphone.is_none() || route.tts_gain.is_none() || route.system_loopback.is_some() || !route.media.is_empty()) {
                    return Err("Automatic translator microphone requires only microphone and TTS sources. Use the Translator microphone preset or edit the graph.".into());
                }
                Ok(route)
            })
            .collect::<Result<Vec<_>, _>>()?;

    let asr_sinks = graph
        .nodes
        .iter()
        .filter(|node| !node.bypassed && matches!(node.kind, AudioNodeKind::AsrTap))
        .filter(|node| graph.has_enabled_source_path(&node.id))
        .collect::<Vec<_>>();
    if asr_sinks.len() > 1 {
        return Err("The current translation host supports one ASR sink per graph".into());
    }
    let asr = asr_sinks
        .first()
        .map(|sink| -> Result<AudioStudioAsrPlan, String> {
            let upstream = upstream_of(&sink.id);
            let mut microphone_device_id = None;
            let mut system_audio_input = None;
            let mut microphone_effects = Vec::new();
            let mut system_audio_effects = Vec::new();
            for node in graph
                .nodes
                .iter()
                .filter(|node| upstream.contains(&node.id) && !node.bypassed)
            {
                match &node.kind {
                    AudioNodeKind::Microphone { device_id } => {
                        if microphone_device_id.is_some() {
                            return Err("The ASR branch supports one microphone source".into());
                        }
                        microphone_effects = audio_source_effects(graph, &node.id, &sink.id)?;
                        microphone_device_id = Some(
                            device_id
                                .as_ref()
                                .map(|device| device.0.clone())
                                .unwrap_or_default(),
                        );
                    }
                    AudioNodeKind::SystemAudio { capture } => {
                        if system_audio_input.is_some() {
                            return Err("The ASR branch supports one system-audio source".into());
                        }
                        system_audio_effects = audio_source_effects(graph, &node.id, &sink.id)?;
                        system_audio_input = Some(match capture {
                            SystemAudioCapture::Endpoint { device_id, .. } => {
                                SystemAudioInputSelection::Endpoint {
                                    device_id: device_id
                                        .as_ref()
                                        .map(|device| device.0.clone())
                                        .unwrap_or_default(),
                                }
                            }
                            SystemAudioCapture::Application { application, .. } => {
                                SystemAudioInputSelection::Application {
                                    application: application.clone().ok_or_else(|| {
                                        "Select an application for the ASR input".to_owned()
                                    })?,
                                }
                            }
                        });
                    }
                    AudioNodeKind::TextToSpeech => {
                        return Err("TTS cannot be connected to ASR; route it to a monitor or game-microphone output".into());
                    }
                    AudioNodeKind::Media { .. } => {
                        return Err("Direct media-file ASR is not available in Audio Studio yet".into());
                    }
                    AudioNodeKind::Processing {
                        processor: AudioProcessor::Gain { .. } | AudioProcessor::NoiseGate { .. },
                    } => {}
                    AudioNodeKind::Processing { .. } => {
                        return Err("DSP nodes on the ASR branch are not executable yet".into());
                    }
                    AudioNodeKind::Mixer
                    | AudioNodeKind::AsrTap
                    | AudioNodeKind::MonitorOutput { .. }
                    | AudioNodeKind::GameMicrophoneOutput { .. } => {}
                }
            }
            let capture_source = match (
                microphone_device_id.is_some(),
                system_audio_input.is_some(),
            ) {
                (true, true) => CaptureSource::Both,
                (true, false) => CaptureSource::Microphone,
                (false, true) => CaptureSource::SystemAudio,
                (false, false) => return Err("The ASR sink has no executable source".into()),
            };
            Ok(AudioStudioAsrPlan {
                capture_source,
                microphone_device_id,
                system_audio_input,
                microphone_effects,
                system_audio_effects,
            })
        })
        .transpose()?;

    if routes.is_empty() && asr.is_none() {
        return Err("This graph has no executable ASR, monitor, or game-microphone output".into());
    }
    Ok(CompiledAudioStudioGraph { routes, asr })
}

/// Compile only the branch that feeds recognition. A partially configured
/// render branch must not prevent Audio Studio from synchronizing ASR input.
fn compile_audio_studio_asr(
    graph: &audio_studio::AudioGraph,
) -> Result<Option<AudioStudioAsrPlan>, String> {
    use audio_studio::{AudioNodeKind, NodeId};

    let asr_sinks = graph
        .nodes
        .iter()
        .filter(|node| !node.bypassed && matches!(node.kind, AudioNodeKind::AsrTap))
        .filter(|node| graph.has_enabled_source_path(&node.id))
        .collect::<Vec<_>>();
    if asr_sinks.is_empty() {
        return Ok(None);
    }
    if asr_sinks.len() > 1 {
        return Err("The current translation host supports one ASR sink per graph".into());
    }

    let mut reverse = std::collections::HashMap::<NodeId, Vec<NodeId>>::new();
    for link in graph.links.iter().filter(|link| link.enabled) {
        reverse
            .entry(link.to.node_id.clone())
            .or_default()
            .push(link.from.node_id.clone());
    }
    let mut retained = std::collections::HashSet::new();
    let mut pending = vec![asr_sinks[0].id.clone()];
    while let Some(node_id) = pending.pop() {
        if !retained.insert(node_id.clone()) {
            continue;
        }
        if let Some(inputs) = reverse.get(&node_id) {
            pending.extend(inputs.iter().cloned());
        }
    }

    let mut asr_graph = graph.clone();
    asr_graph.nodes.retain(|node| retained.contains(&node.id));
    asr_graph.links.retain(|link| {
        link.enabled && retained.contains(&link.from.node_id) && retained.contains(&link.to.node_id)
    });
    compile_audio_studio_route(&asr_graph).map(|execution| execution.asr)
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PendingResourceDeletion {
    Model(model_install::ResourceId),
    Runtime,
}

#[cfg(not(target_os = "android"))]
enum RestartRequest {
    Application,
    MoveData(std::path::PathBuf),
}

struct XRTranslateApp {
    #[cfg(not(target_os = "android"))]
    restart_requested: Arc<Mutex<Option<RestartRequest>>>,
    #[cfg(any(windows, target_os = "linux"))]
    pending_data_move: Option<std::path::PathBuf>,
    #[cfg(not(target_os = "android"))]
    pending_model_restart: Option<egui::Id>,
    #[cfg(windows)]
    tray: Option<desktop_lifecycle::Tray>,
    pending_file_dialogs: Vec<(
        file_dialog::FileRequest,
        Box<dyn FnOnce(&mut XRTranslateApp, std::path::PathBuf)>,
    )>,
    audio_system: AudioSystem,
    devices: Vec<InputDevice>,
    device_refresh_rx: Option<Receiver<AudioDeviceSnapshot>>,
    application_refresh_rx: Option<Receiver<Result<Vec<AudioApplication>, String>>>,
    last_device_refresh_request: Option<std::time::Instant>,
    last_application_refresh_request: Option<std::time::Instant>,
    last_audio_discovery_page: Option<Page>,
    selected_device_id: String,
    loopback_devices: Vec<InputDevice>,
    audio_applications: Vec<AudioApplication>,
    selected_loopback_device_id: String,
    system_audio_input: SystemAudioInputSelection,
    tts_output_devices: Vec<OutputDevice>,
    capture_source: CaptureSource,
    microphone_recognition: RecognitionSettings,
    loopback_recognition: RecognitionSettings,
    selected_input_config: Option<InputConfigInfo>,
    translation_enabled: bool,
    microphone_enabled: bool,
    system_audio_enabled: bool,
    audio_tasks: Vec<translation_service::AudioTask>,
    exclusive_live_inputs: Vec<(TranslationSessionOwner, CaptureSource)>,
    live_sessions: Vec<live_sessions::LiveSession>,
    voice_interaction: voice_interaction_host::VoiceHost,
    input_level: Arc<AtomicU32>,
    loopback_level: Arc<AtomicU32>,
    microphone_vad_active: Arc<AtomicBool>,
    loopback_vad_active: Arc<AtomicBool>,
    microphone_silence: ui::pages::translation::MicrophoneSilenceMonitor,
    event_tx: Sender<translation_service::TaskEvent>,
    session_event_subscribers: Arc<Vec<Box<dyn SessionEventSubscriber>>>,
    host_output_subscribers: Arc<Vec<Box<dyn HostOutputSubscriber>>>,
    connection_status: String,
    inference_mode_request: Option<Receiver<Result<(), String>>>,
    partial_text: String,
    recognition_history: Vec<RecognitionHistoryEntry>,
    translations: Vec<TranslationHistoryEntry>,
    fullscreen_history: bool,
    history_presentation: ui::pages::translation::presentation::Presentation,
    history_selection: ui::components::selectable_text::SelectionState,
    history_timeline: history::FeedTimeline,
    history_display: ui::pages::translation::history::HistoryDisplay,
    last_error: Option<String>,
    companion_inbox: ui::companion::Inbox,
    text_translation: text_translation::TextTranslation,
    ask: ask::Ask,
    ui_tools: ui_director::egui::tools::UiTools,
    director_audio: director_audio::AudioInput,
    text_composer: ui::components::text_composer::TextComposer,
    text_result: Option<String>,
    text_result_dismissed: bool,
    server_url: String,
    download_proxy_url: String,
    download_use_mirror: Option<bool>,
    update_channel: client_settings::UpdateChannel,
    source_lang: String,
    target_lang: String,
    asr_only: bool,
    additional_target_lang: Option<String>,
    denoise_enabled: bool,
    tts_enabled: bool,
    microphone_clone_state: Option<xrtranslate_protocol::VoiceCloneState>,
    loopback_clone_state: Option<xrtranslate_protocol::VoiceCloneState>,
    tts_runtime_backend: Option<String>,
    tts_runtime_cuda_version: Option<String>,
    osc_transport: TransportOwner,
    system_metrics: system_metrics::SystemMonitor,
    audio_studio: AudioStudioController,
    voicemeeter_remote: Option<voicemeeter::VoiceMeeterRemote>,
    voicemeeter_route: Option<voicemeeter::VoiceMeeterStripRouteGuard>,
    audio_studio_started_voicemeeter: bool,
    plugin_host: plugin_host::Host,
    #[cfg(any(windows, target_os = "linux"))]
    screen_text: screen_text_host::ScreenTextHost,
    pending_translations: Vec<TranslationTask>,
    active_languages: Option<LanguageSelection>,
    plugin_pages: PluginPages,
    service_config: service_config::ServiceConfigEditor,
    account_connections: account_connections::AccountConnections,
    api_models: api_models::ApiModelCatalog,
    pub preferred_gpu: Option<String>,
    backend_manager: backend::BackendManager,
    model_task_manager: model_install::NativeModelTaskManager,
    runtime_installer: runtime_install::RuntimeInstaller,
    app_update_manager: app_update::AppUpdateManager,
    update_dialog_open: bool,
    notified_update_version: Option<String>,
    notified_ready_update_version: Option<String>,
    backend_start_deadline: Option<std::time::Instant>,
    runtime_lifecycle: runtime_lifecycle::RuntimeLifecycle,
    settings_persistence: client_settings::SettingsPersistence,
    vad_defaults_sync: client_settings::VadDefaultsSync,
    pub settings_section: ui::pages::settings::SettingsSection,
    pub prompt_library: PromptTemplateLibrary,
    pub prompt_studio: ui::pages::prompt_studio::PromptStudioController,
    corpus_studio: ui::pages::corpus_studio::CorpusStudioController,
    tts_center: ui::pages::tts_center::TtsCenterController,
    pub modal_dialog: ui::modal::ModalDialog,
    notifications: ui::notifications::Notifications,
    history_archive: history::archive::Archive,
    #[cfg(any(windows, target_os = "linux"))]
    quick_translate: quick_translate::QuickTranslate,
    #[cfg(not(any(windows, target_os = "linux")))]
    quick_translation_settings: desktop_shortcut::Settings,
    pending_resource_deletion: Option<PendingResourceDeletion>,
    pub first_run: bool,
    checked_runtime_update_on_startup: bool,
    pub model_defaults_initialized: bool,
    pub onboarding_languages: Vec<String>,
    pub onboarding_target_lang: Option<String>,
    pub usage_guidelines_accepted: bool,
    pub onboarding_page: usize,
    companion_narration: ui::companion::Narration,
    companion_presenter: ui::companion::Presenter,
    pub ui_language: UiLanguage,
    pub ui_theme: ui::theme::UiTheme,
    pub background_settings: ui::background::BackgroundSettings,
    pub avatar_appearance: ui::components::avatar::Appearance,
    background_image: ui::background::BackgroundImage,
    navigation: NavigationState,
    window_backdrop: window_backdrop::WindowBackdrop,
    window_transparency: bool,
    microphone_sync_enabled: bool,
    pub floating_subtitles_enabled: bool,
    floating_opacity: overlay_ipc::OverlayOpacity,
    pub floating_subtitles_max_count: usize,
    pub floating_subtitles_font_size: f64,
    pub overlay_manager: Arc<Mutex<overlay_manager::OverlayManager>>,
    shared_session_state: Arc<Mutex<SharedSessionState>>,
    overlay_enabled_atomic: Arc<AtomicBool>,
    overlay_max_count_atomic: Arc<AtomicUsize>,
    overlay_font_size_atomic: Arc<AtomicU32>,
}

struct AudioDeviceSnapshot {
    devices: Vec<InputDevice>,
    loopback_devices: Vec<InputDevice>,
    output_devices: Vec<OutputDevice>,
}

#[derive(Default)]
struct SharedSessionState {
    text_collection: text_collection::TextCollection,
    connection_status: String,
    history_timeline: history::FeedTimeline,
    partial_text: String,
    pending_final_asr: Vec<PendingFinalAsr>,
    pending_recognition_windows: Vec<PendingRecognitionWindow>,
    recognition_history: Vec<RecognitionHistoryEntry>,
    translations: Vec<TranslationHistoryEntry>,
    translation_previews: Vec<TranslationHistoryEntry>,
    last_error: Option<String>,
    deferred_transport_error: Option<String>,
    pending_companion_errors: VecDeque<Option<String>>,
    companion_reader: ui::companion::Reader,
    companion_work: ui::companion::TranslationWork,
    translation_enabled: bool,
    pending_route_change: Option<(String, String)>,
    retired_streams: Vec<u64>,
    microphone_clone_state: Option<xrtranslate_protocol::VoiceCloneState>,
    loopback_clone_state: Option<xrtranslate_protocol::VoiceCloneState>,
    tts_runtime_backend: Option<String>,
    tts_runtime_cuda_version: Option<String>,
}

impl SharedSessionState {
    fn handle_backend_error(
        &mut self,
        channel: &translation_service::ChannelScope,
        error: xrtranslate_protocol::ErrorEvent,
    ) {
        let stream = channel.id();
        self.translation_previews
            .retain(|entry| entry.stream_id != Some(stream));
        self.history_timeline.bump();

        // A missed utterance is already logged. Keep startup and explicit task
        // failures visible even when the backend can accept another request.
        let live = channel.is_live() && channel.ready.load(Ordering::Acquire);
        if !live || error.scope == xrtranslate_protocol::ErrorScope::Session || error.requires_action
        {
            self.record_error(error.message);
        }
    }

    fn record_error(&mut self, error: String) {
        // More than one session can fail between UI ticks. Preserve distinct
        // failures for the inbox while keeping the existing latest-error view.
        let detail = error.trim();
        if !detail.is_empty()
            && !self
                .pending_companion_errors
                .iter()
                .rev()
                .take_while(|notice| notice.is_some())
                .flatten()
                .any(|pending| pending == detail)
        {
            self.push_companion_notice(Some(detail.to_owned()));
        }
        self.last_error = Some(error);
    }

    fn record_recovery(&mut self) {
        // Reconnecting alone is not recovery; this is called only after a
        // successful translation, allowing a later failure to be reported anew.
        if self.pending_companion_errors.back() != Some(&None) {
            self.push_companion_notice(None);
        }
    }

    fn push_companion_notice(&mut self, notice: Option<String>) {
        if self.pending_companion_errors.len() == MAX_PENDING_COMPANION_ERRORS {
            self.pending_companion_errors.pop_front();
        }
        self.pending_companion_errors.push_back(notice);
    }

    fn retire_stream(&mut self, stream: u64) {
        self.companion_reader.retire_stream(stream);
        self.companion_work.retire_stream(stream);
        self.retired_streams.push(stream);
        self.translation_previews
            .retain(|entry| entry.stream_id != Some(stream));
        for entry in &mut self.translations {
            if entry.stream_id == Some(stream) {
                entry.live = false;
            }
        }
        for entry in &mut self.recognition_history {
            if entry.stream_id == Some(stream) {
                entry.live = false;
            }
        }
        self.pending_final_asr
            .retain(|entry| entry.stream_id != stream);
        self.pending_recognition_windows
            .retain(|entry| entry.stream_id != stream);
        self.history_timeline.bump();
        self.reconcile_history();
    }

    fn reconcile_history(&mut self) {
        history::trim_completed_entries(
            &mut self.recognition_history,
            history::MAX_LIVE_HISTORY_ENTRIES,
            |entry| entry.live,
        );
        history::trim_completed_entries(
            &mut self.translations,
            history::MAX_LIVE_HISTORY_ENTRIES,
            |entry| entry.live,
        );
        self.history_timeline.retain(
            &self.recognition_history,
            &self.translations,
            &self.translation_previews,
        );
    }

    fn overlay_state(
        &self,
        max_items: usize,
        font_size: u32,
        microphone_active: bool,
        system_active: bool,
    ) -> overlay_ipc::OverlayState {
        let visible_entries = self
            .translations
            .iter()
            .chain(&self.translation_previews)
            .skip(
                (self.translations.len() + self.translation_previews.len())
                    .saturating_sub(max_items),
            )
            .map(|translation| overlay_ipc::OverlayEntry {
                source: if translation.asr_only {
                    String::new()
                } else {
                    translation.source.clone()
                },
                translated: translation.output_text(),
                live: translation.live,
                vad_active: match translation.audio_source {
                    CaptureSource::Microphone => microphone_active,
                    CaptureSource::SystemAudio => system_active,
                    CaptureSource::Both => false,
                },
            })
            .collect();
        overlay_ipc::OverlayState {
            font_size,
            max_items,
            visible_entries,
            partial_text: (!self.partial_text.is_empty()).then(|| self.partial_text.clone()),
            vad_active: microphone_active || system_active,
        }
    }
}

fn publish_host_output(subscribers: &[Box<dyn HostOutputSubscriber>], event: HostOutputEvent<'_>) {
    for subscriber in subscribers {
        subscriber.on_host_output(event.clone());
    }
}

fn publish_committed_translations(
    subscribers: &[Box<dyn HostOutputSubscriber>],
    events: &[TranslationEvent],
    is_typing: bool,
) -> bool {
    let mut committed = false;
    for event in events {
        let segments = match event {
            TranslationEvent::Segment(segment) => std::slice::from_ref(segment),
            TranslationEvent::ReplaceSegments(segments) => segments.as_slice(),
            _ => continue,
        };
        for segment in segments {
            if !segment.revisable
                && let Some(translated) = segment.translated.as_deref()
                && !translated.trim().is_empty()
            {
                committed = true;
                publish_host_output(
                    subscribers,
                    HostOutputEvent::CommittedTranslation {
                        stream_id: segment.stream_id,
                        turn_id: (&segment.turn_id).into(),
                        segment_index: segment.segment_index,
                        audio_source: segment.audio_source,
                        is_typing,
                        source: (&segment.source).into(),
                        translated: translated.into(),
                        additional_translations: (&segment.additional_translations[..]).into(),
                        speaker: (&segment.speaker_id).into(),
                        asr_only: segment.asr_only,
                    },
                );
            }
        }
    }
    committed
}

/// Initializes output-side session dependencies before activating live input.
///
/// On Windows the session configuration can create the default-output TTS
/// stream. WASAPI loopback must be opened after that output stream is ready;
/// otherwise the first loopback client can remain silent until it is rebuilt
/// by a device selection change.
fn initialize_live_audio<Host, Dependencies>(
    host: &mut Host,
    initialize_dependencies: impl FnOnce(&mut Host) -> Dependencies,
    activate_capture: impl FnOnce(&mut Host, &mut Dependencies) -> Result<(), String>,
) -> Result<Dependencies, String> {
    let mut dependencies = initialize_dependencies(host);
    activate_capture(host, &mut dependencies)?;
    Ok(dependencies)
}

impl Default for XRTranslateApp {
    fn default() -> Self {
        let audio_system = AudioSystem::new();
        let tts_output_devices = audio_system.available_output_devices();
        let devices = audio_system.available_devices();
        let loopback_devices = audio_system.available_loopback_devices();
        let audio_applications = audio_system.available_audio_applications();
        let (event_tx, event_rx) = bounded(256);
        let backend_manager = backend::BackendManager::load();
        let service_config = service_config::ServiceConfigEditor::load();
        let mut settings = ClientSettings::load(&backend_manager.project_root());
        settings.sanitize_devices(&devices, &loopback_devices);
        let initial_system_audio_input = SystemAudioInputSelection::Endpoint {
            device_id: settings.selected_loopback_device_id.clone(),
        };
        let system_metrics = system_metrics::SystemMonitor::new();
        let osc_transport = TransportOwner::new(&Default::default());
        let audio_studio = AudioStudioController::open(&backend_manager.project_root());
        let voicemeeter_remote = match voicemeeter::VoiceMeeterRemote::discover() {
            Ok(remote) => remote,
            Err(error) => {
                log::warn!("VoiceMeeter integration is unavailable: {error}");
                None
            }
        };
        let plugin_host = plugin_host::Host::load(backend_manager.project_root());
        let history_archive = history::archive::Archive::new(
            &backend_manager.project_root(),
            settings.save_translation_history,
        );
        #[cfg(any(windows, target_os = "linux"))]
        let quick_translate =
            quick_translate::QuickTranslate::new(settings.quick_translation.clone());
        #[cfg(any(windows, target_os = "linux"))]
        let mut screen_text = screen_text_host::ScreenTextHost::default();
        #[cfg(any(windows, target_os = "linux"))]
        {
            screen_text.always_show = settings.ocr_always_show;
        }
        let mirror_region = ClientSettings::mirror_region_for(settings.ui_language);
        let initial_use_mirror = settings.effective_download_use_mirror();
        let mut model_task_manager = model_install::NativeModelTaskManager::default();
        model_task_manager.set_proxy_url(&settings.download_proxy_url);
        model_task_manager.set_mirror_region(mirror_region);
        let _ = model_task_manager
            .switch_download_source(backend_manager.project_root(), initial_use_mirror);
        let mut runtime_installer = runtime_install::RuntimeInstaller::default();
        runtime_installer.set_proxy_url(&settings.download_proxy_url);
        runtime_installer.set_mirror_region(mirror_region);
        let _ = runtime_installer
            .switch_download_source(backend_manager.project_root(), initial_use_mirror);
        let mut app_update_manager = app_update::AppUpdateManager::default();
        app_update_manager.set_proxy_url(&settings.download_proxy_url);
        app_update_manager.set_channel(settings.update_channel);

        let selected_input_config = match settings.capture_source {
            CaptureSource::Microphone => {
                audio_system.input_config(&settings.selected_device_id).ok()
            }
            CaptureSource::SystemAudio => audio_system
                .loopback_config(&settings.selected_loopback_device_id)
                .ok(),
            CaptureSource::Both => audio_system.input_config(&settings.selected_device_id).ok(),
        };

        let shared_session_state = Arc::new(Mutex::new(SharedSessionState {
            connection_status: "Ready".into(),
            microphone_clone_state: settings.microphone_clone_state.clone(),
            loopback_clone_state: settings.loopback_clone_state.clone(),
            ..Default::default()
        }));
        let overlay_manager = Arc::new(Mutex::new(overlay_manager::OverlayManager::new()));
        let overlay_enabled_atomic = Arc::new(AtomicBool::new(settings.floating_subtitles_enabled));
        let overlay_max_count_atomic =
            Arc::new(AtomicUsize::new(settings.floating_subtitles_max_count));
        let overlay_font_size_atomic =
            Arc::new(AtomicU32::new(settings.floating_subtitles_font_size as u32));
        let microphone_vad_active = Arc::new(AtomicBool::new(false));
        let loopback_vad_active = Arc::new(AtomicBool::new(false));
        let input_level = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let loopback_level = Arc::new(AtomicU32::new(0.0_f32.to_bits()));

        // Background session event pump thread
        let shared_state_clone = Arc::clone(&shared_session_state);
        let overlay_mgr_clone = Arc::clone(&overlay_manager);
        let overlay_enabled_clone = Arc::clone(&overlay_enabled_atomic);
        let overlay_max_count_clone = Arc::clone(&overlay_max_count_atomic);
        let overlay_font_size_clone = Arc::clone(&overlay_font_size_atomic);
        let microphone_vad_active_clone = Arc::clone(&microphone_vad_active);
        let loopback_vad_active_clone = Arc::clone(&loopback_vad_active);
        let rx = event_rx.clone();
        let voice_interaction = voice_interaction_host::VoiceHost::default();
        let voice_inbox = voice_interaction.inbox.clone();
        let session_event_subscribers: Arc<Vec<Box<dyn SessionEventSubscriber>>> = Arc::new(vec![
            Box::new(history_archive.subscriber()),
            Box::new(plugin_host.sessions.clone()),
            #[cfg(target_os = "android")]
            Box::new(android_translation_history::ResultSubscriber::default()),
            #[cfg(any(windows, target_os = "linux"))]
            Box::new(quick_translate.sink.clone()),
        ]);
        let host_output_subscribers: Arc<Vec<Box<dyn HostOutputSubscriber>>> =
            Arc::new(vec![Box::new(plugin_host.output.clone())]);
        let result_subscribers = Arc::clone(&session_event_subscribers);
        let output_subscribers = Arc::clone(&host_output_subscribers);

        std::thread::Builder::new()
            .name("session-event-pump".into())
            .spawn(move || {
                let mut host_previews = session_coordinator::LivePreviews::default();
                let mut pending_authoritative_sources =
                    Vec::<PendingAuthoritativeRecognition>::new();
                let mut pending_authoritative_translations =
                    Vec::<PendingAuthoritativeTranslation>::new();
                while let Ok(translation_service::TaskEvent { scope, event }) = rx.recv() {
                    // Cancellation and dispatch share this lock. Events already
                    // queued before Stop cannot revive a task or its outputs.
                    let Ok(mut state) = shared_state_clone.lock() else {
                        continue;
                    };
                    for retired in state.retired_streams.drain(..) {
                        host_previews
                            .observe(&TranslationEvent::StreamEnded { stream_id: retired });
                        pending_authoritative_sources
                            .retain(|snapshot| snapshot.stream_id != retired);
                        pending_authoritative_translations
                            .retain(|snapshot| snapshot.stream_id != retired);
                    }
                    if !state.translation_enabled || !scope.accepts_events() {
                        continue;
                    }
                    let scoped_stream = scope.stream_id.load(Ordering::Acquire);
                    match &event {
                        SessionEvent::SourceSegment {
                            prompt_trace: Some(trace),
                            ..
                        } => {
                            ui::pages::prompt_studio::record_runtime_trace(&scope.owner, trace);
                        }
                        SessionEvent::PromptTrace(trace) => {
                            ui::pages::prompt_studio::record_runtime_trace(&scope.owner, trace);
                        }
                        _ => {}
                    }
                    let host_translation = matches!(
                        &event,
                        SessionEvent::Translation {
                            publish_to_host_outputs: true,
                            ..
                        }
                    );
                    let results = scope.publish(&event, &result_subscribers);
                    if scope.owner.is_host() && !scope.is_text() && scope.publish_to_host_outputs {
                        for result in &results {
                            state.text_collection.observe(result);
                        }
                    }
                    if !scope.is_text()
                        && matches!(
                            &event,
                            SessionEvent::SourceSegment {
                                publish_to_host_outputs: true,
                                ..
                            } | SessionEvent::Translation {
                                publish_to_host_outputs: true,
                                ..
                            }
                        )
                    {
                        voice_inbox.observe(&results);
                    }
                    if scope.publish_to_host_outputs && !results.is_empty() {
                        for result in &results {
                            host_previews.observe(result);
                            state.history_timeline.observe(result);
                        }
                        let previews = host_previews
                            .entries()
                            .iter()
                            .filter(|preview| preview.stream_id == scoped_stream)
                            .cloned()
                            .collect::<Vec<_>>();
                        publish_host_output(
                            &output_subscribers,
                            HostOutputEvent::Previews {
                                stream_id: scoped_stream,
                                is_typing: scope.is_typing(),
                                entries: (&previews[..]).into(),
                            },
                        );
                    }
                    for result in &results {
                        state
                            .companion_reader
                            .observe(&scope.owner, scope.is_typing(), result);
                        if let TranslationEvent::StreamEnded { stream_id }
                        | TranslationEvent::Finished { stream_id, .. } = result
                        {
                            state.companion_work.retire_stream(*stream_id);
                        }
                    }
                    match event {
                        SessionEvent::PromptTrace(_) | SessionEvent::SeparatedAudio(_) => {}
                        SessionEvent::TranslationActivity {
                            stream_id,
                            request_id,
                            active,
                        } => {
                            state.companion_work.observe(stream_id, request_id, active);
                        }
                        SessionEvent::Connected => {
                            state.connection_status = "Connected - listening".into();
                            scope.ready.store(true, Ordering::Release);
                            state.tts_runtime_backend = None;
                            state.tts_runtime_cuda_version = None;
                        }
                        SessionEvent::Disconnected(_) => {
                            state
                                .translation_previews
                                .retain(|entry| entry.stream_id != Some(scoped_stream));
                            for entry in &mut state.translations {
                                if entry.stream_id == Some(scoped_stream) {
                                    entry.live = false;
                                }
                            }
                            for entry in &mut state.recognition_history {
                                if entry.stream_id == Some(scoped_stream) {
                                    entry.live = false;
                                }
                            }
                            state
                                .pending_recognition_windows
                                .retain(|entry| entry.stream_id != scoped_stream);
                            pending_authoritative_sources
                                .retain(|entry| entry.stream_id != scoped_stream);
                            pending_authoritative_translations
                                .retain(|entry| entry.stream_id != scoped_stream);
                            state.history_timeline.bump();
                            state.reconcile_history();
                        }
                        SessionEvent::Status(status) => state.connection_status = status,
                        SessionEvent::VadActivity { source, active } => match source {
                            CaptureSource::Microphone => {
                                microphone_vad_active_clone.store(active, Ordering::Relaxed)
                            }
                            CaptureSource::SystemAudio => {
                                loopback_vad_active_clone.store(active, Ordering::Relaxed)
                            }
                            CaptureSource::Both => {}
                        },
                        SessionEvent::Asr {
                            stream_id,
                            audio_source,
                            continuous,
                            publish_to_host_outputs,
                            kind,
                            text,
                            turn_id,
                        } => {
                            if !publish_to_host_outputs {
                                continue;
                            }
                            if kind == "partial" && !continuous && !text.is_empty() {
                                publish_host_output(
                                    &output_subscribers,
                                    HostOutputEvent::Caption {
                                        stream_id,
                                        turn_id: (&turn_id).into(),
                                        segment_index: 0,
                                        audio_source,
                                        is_typing: false,
                                        source: (&text).into(),
                                        translated: ("").into(),
                                        additional_translations: (&[][..]).into(),
                                        asr_only: scope.asr_only.load(Ordering::Acquire),
                                        speaker: ("").into(),
                                        update: CaptionUpdate::Replace,
                                    },
                                );
                            }
                            if kind == "final" && !text.is_empty() {
                                state.pending_final_asr.push(PendingFinalAsr {
                                    stream_id,
                                    text: text.clone(),
                                    turn_id: turn_id.clone(),
                                });
                                if state.pending_final_asr.len() > 100 {
                                    state.pending_final_asr.remove(0);
                                }
                                let is_duplicate =
                                    state.recognition_history.last().is_some_and(|entry| {
                                        entry.stream_id == Some(stream_id)
                                            && entry.text == text
                                            && entry.turn_id == turn_id
                                            && entry.speaker_id.is_empty()
                                    });
                                if !is_duplicate {
                                    state.recognition_history.push(RecognitionHistoryEntry {
                                        stream_id: Some(stream_id),
                                        live: false,
                                        text: text.clone(),
                                        turn_id,
                                        segment_index: 0,
                                        speaker_id: String::new(),
                                        source_start_ms: 0.0,
                                        source_end_ms: 0.0,
                                        timing: xrtranslate_protocol::SegmentTiming::Unknown,
                                        boundary: xrtranslate_protocol::SegmentBoundary::Unknown,
                                        activation_matches: Vec::new(),
                                        context_matches: Vec::new(),
                                        revisable: false,
                                        overlap_ratio: 0.0,
                                        authoritative_snapshot: false,
                                        revision_id: 0,
                                        revision: None,
                                    });
                                    state.history_timeline.bump();
                                    state.reconcile_history();
                                }
                            }
                            state.partial_text = if kind == "partial" || kind == "blank" {
                                text
                            } else {
                                String::new()
                            };
                        }
                        SessionEvent::SourceSegment {
                            stream_id,
                            audio_source: _,
                            continuous,
                            publish_to_host_outputs,
                            text,
                            prompt_trace: _,
                            activation_matches,
                            context_matches,
                            turn_id,
                            speaker_id,
                            source_start_ms,
                            source_end_ms,
                            timing,
                            boundary,
                            segment_index,
                            segment_count,
                            revisable,
                            overlap_ratio,
                            authoritative_snapshot,
                            revision,
                        } => {
                            if text.is_empty() {
                                continue;
                            }
                            if !publish_to_host_outputs {
                                continue;
                            }
                            state.translation_previews.retain(|entry| {
                                entry.stream_id != Some(stream_id)
                                    || entry.turn_id != turn_id
                                    || entry.revision_id > revision
                                    || (entry.segment_index <= segment_count
                                        && (entry.segment_index != segment_index
                                            || entry.source == text))
                            });
                            if segment_index == 1 {
                                let pending_index = state
                                    .pending_final_asr
                                    .iter()
                                    .position(|pending| {
                                        pending.stream_id == stream_id
                                            && ((!turn_id.is_empty() && pending.turn_id == turn_id)
                                                || (turn_id.is_empty()
                                                    && pending.turn_id.is_empty()))
                                    })
                                    .or_else(|| {
                                        state.pending_final_asr.iter().position(|pending| {
                                            pending.stream_id == stream_id
                                                && pending.turn_id.is_empty()
                                        })
                                    });
                                if let Some(pending_index) = pending_index {
                                    let pending = state.pending_final_asr.remove(pending_index);
                                    let temporary_index =
                                        state.recognition_history.iter().rposition(|entry| {
                                            entry.stream_id == Some(stream_id)
                                                && entry.speaker_id.is_empty()
                                                && if pending.turn_id.is_empty() {
                                                    entry.turn_id.is_empty()
                                                        && entry.text == pending.text
                                                } else {
                                                    entry.turn_id == pending.turn_id
                                                }
                                        });
                                    if let Some(temporary_index) = temporary_index {
                                        state.recognition_history.remove(temporary_index);
                                    }
                                }
                            }
                            let entry = RecognitionHistoryEntry {
                                stream_id: Some(stream_id),
                                live: continuous,
                                text,
                                turn_id,
                                segment_index,
                                speaker_id,
                                source_start_ms,
                                source_end_ms,
                                timing,
                                boundary,
                                activation_matches,
                                context_matches,
                                revisable,
                                overlap_ratio,
                                authoritative_snapshot,
                                revision_id: revision,
                                revision: None,
                            };
                            if authoritative_snapshot {
                                let complete = collect_authoritative_recognition_snapshot(
                                    &mut pending_authoritative_sources,
                                    stream_id,
                                    revision,
                                    segment_index,
                                    segment_count,
                                    entry,
                                );
                                if let Some(entries) = complete {
                                    let snapshot_turn = entries[0].turn_id.clone();
                                    let sources: Vec<_> =
                                        entries.iter().map(|entry| entry.text.clone()).collect();
                                    if merge_authoritative_recognition_snapshot(
                                        &mut state.recognition_history,
                                        stream_id,
                                        entries,
                                    ) {
                                        let still_matches = |entry: &TranslationHistoryEntry| {
                                            entry.stream_id != Some(stream_id)
                                                || entry.turn_id != snapshot_turn
                                                || entry.revision_id > revision
                                                || entry.segment_index.checked_sub(1).is_some_and(
                                                    |index| {
                                                        sources.get(index as usize)
                                                            == Some(&entry.source)
                                                    },
                                                )
                                        };
                                        state.translations.retain(still_matches);
                                        state.translation_previews.retain(still_matches);
                                    }
                                }
                            } else {
                                let complete = collect_recognition_window(
                                    &mut state.pending_recognition_windows,
                                    stream_id,
                                    continuous,
                                    segment_index,
                                    segment_count,
                                    entry,
                                );
                                if let Some(entry) = complete {
                                    if continuous {
                                        merge_stream_recognition(
                                            &mut state.recognition_history,
                                            stream_id,
                                            entry,
                                        );
                                    } else if state.recognition_history.last() != Some(&entry) {
                                        state.recognition_history.push(entry);
                                    }
                                }
                            }
                            state.history_timeline.bump();
                            state.reconcile_history();
                        }
                        SessionEvent::TranslationPreview {
                            stream_id,
                            audio_source,
                            publish_to_host_outputs,
                            preview,
                        } => {
                            if !publish_to_host_outputs {
                                continue;
                            }
                            let matches = |entry: &TranslationHistoryEntry| {
                                entry.stream_id == Some(stream_id)
                                    && entry.turn_id == preview.turn_id
                                    && entry.segment_index == preview.segment_index
                            };
                            if state
                                .translations
                                .iter()
                                .chain(&state.translation_previews)
                                .any(|entry| matches(entry) && entry.revision_id > preview.revision)
                            {
                                continue;
                            }
                            if preview.translated_text.is_empty() {
                                state.translation_previews.retain(|entry| !matches(entry));
                            } else {
                                if state.translation_previews.len() >= 32
                                    && !state.translation_previews.iter().any(matches)
                                {
                                    state.translation_previews.remove(0);
                                }
                                upsert_completed_translation(
                                    &mut state.translation_previews,
                                    TranslationHistoryEntry::preview(
                                        stream_id,
                                        audio_source,
                                        preview,
                                    ),
                                );
                            }
                            state.history_timeline.bump();
                        }
                        SessionEvent::Translation {
                            stream_id,
                            audio_source,
                            continuous,
                            publish_to_host_outputs,
                            source,
                            translated,
                            source_lang: _,
                            target_lang: _,
                            additional_translations,
                            asr_only,
                            turn_id,
                            segment_index,
                            segment_count,
                            speaker_id,
                            source_start_ms,
                            source_end_ms,
                            timing,
                            boundary,
                            term_matches,
                            revisable,
                            overlap_ratio,
                            authoritative_snapshot,
                            revision,
                        } => {
                            if !publish_to_host_outputs {
                                continue;
                            }
                            state.translation_previews.retain(|entry| {
                                !(entry.stream_id == Some(stream_id)
                                    && entry.turn_id == turn_id
                                    && entry.segment_index == segment_index
                                    && entry.revision_id <= revision)
                            });
                            let fragment = TranslationHistoryEntry {
                                turn_id: turn_id.clone(),
                                segment_index,
                                stream_id: Some(stream_id),
                                audio_source,
                                live: continuous && (revisable || authoritative_snapshot),
                                source,
                                translated,
                                additional_translations,
                                asr_only,
                                speaker_id,
                                source_start_ms,
                                source_end_ms,
                                timing,
                                boundary,
                                term_matches,
                                revisable,
                                overlap_ratio,
                                authoritative_snapshot,
                                revision_id: revision,
                                source_revision: None,
                                translated_revision: None,
                                additional_revisions: Default::default(),
                            };
                            if authoritative_snapshot {
                                let complete = collect_authoritative_translation_snapshot(
                                    &mut pending_authoritative_translations,
                                    stream_id,
                                    revision,
                                    segment_index,
                                    segment_count,
                                    fragment,
                                );
                                if let Some(entries) = complete {
                                    let merged = merge_authoritative_translation_snapshot(
                                        &mut state.translations,
                                        stream_id,
                                        entries,
                                    );
                                    if merged.accepted {
                                        for entry in &merged.stabilized {
                                            publish_host_output(
                                                &output_subscribers,
                                                HostOutputEvent::Caption {
                                                    stream_id,
                                                    turn_id: (&entry.turn_id).into(),
                                                    segment_index: entry.segment_index,
                                                    audio_source,
                                                    is_typing: scope.is_typing(),
                                                    source: (&entry.source).into(),
                                                    translated: (&entry.translated).into(),
                                                    additional_translations: (&entry
                                                        .additional_translations[..])
                                                        .into(),
                                                    asr_only: entry.asr_only,
                                                    speaker: (&entry.speaker_id).into(),
                                                    update: CaptionUpdate::RollOver,
                                                },
                                            );
                                        }
                                        if merged.changed
                                            && let Some(entry) = merged.live.as_ref()
                                        {
                                            publish_host_output(
                                                &output_subscribers,
                                                HostOutputEvent::Caption {
                                                    stream_id,
                                                    turn_id: (&entry.turn_id).into(),
                                                    segment_index: entry.segment_index,
                                                    audio_source,
                                                    is_typing: scope.is_typing(),
                                                    source: (&entry.source).into(),
                                                    translated: (&entry.translated).into(),
                                                    additional_translations: (&entry
                                                        .additional_translations[..])
                                                        .into(),
                                                    asr_only: entry.asr_only,
                                                    speaker: (&entry.speaker_id).into(),
                                                    update: CaptionUpdate::Replace,
                                                },
                                            );
                                        }
                                    }
                                }
                            } else if continuous && revisable {
                                let merged = merge_stream_translation(
                                    &mut state.translations,
                                    stream_id,
                                    fragment,
                                );
                                if merged.rolled_over {
                                    if let Some(previous) =
                                        state.translations.iter().rev().find(|entry| {
                                            entry.stream_id == Some(stream_id) && !entry.live
                                        })
                                    {
                                        publish_host_output(
                                            &output_subscribers,
                                            HostOutputEvent::Caption {
                                                stream_id,
                                                turn_id: (&previous.turn_id).into(),
                                                segment_index: previous.segment_index,
                                                audio_source,
                                                is_typing: scope.is_typing(),
                                                source: (&previous.source).into(),
                                                translated: (&previous.translated).into(),
                                                additional_translations: (&previous
                                                    .additional_translations[..])
                                                    .into(),
                                                asr_only: previous.asr_only,
                                                speaker: (&previous.speaker_id).into(),
                                                update: CaptionUpdate::RollOver,
                                            },
                                        );
                                    }
                                    publish_host_output(
                                        &output_subscribers,
                                        HostOutputEvent::Caption {
                                            stream_id,
                                            turn_id: (&merged.entry.turn_id).into(),
                                            segment_index: merged.entry.segment_index,
                                            audio_source,
                                            is_typing: scope.is_typing(),
                                            source: (&merged.entry.source).into(),
                                            translated: (&merged.entry.translated).into(),
                                            additional_translations: (&merged
                                                .entry
                                                .additional_translations[..])
                                                .into(),
                                            asr_only: merged.entry.asr_only,
                                            speaker: (&merged.entry.speaker_id).into(),
                                            update: CaptionUpdate::Replace,
                                        },
                                    );
                                } else if merged.changed {
                                    publish_host_output(
                                        &output_subscribers,
                                        HostOutputEvent::Caption {
                                            stream_id,
                                            turn_id: (&merged.entry.turn_id).into(),
                                            segment_index: merged.entry.segment_index,
                                            audio_source,
                                            is_typing: scope.is_typing(),
                                            source: (&merged.entry.source).into(),
                                            translated: (&merged.entry.translated).into(),
                                            additional_translations: (&merged
                                                .entry
                                                .additional_translations[..])
                                                .into(),
                                            asr_only: merged.entry.asr_only,
                                            speaker: (&merged.entry.speaker_id).into(),
                                            update: CaptionUpdate::Replace,
                                        },
                                    );
                                }
                            } else {
                                publish_host_output(
                                    &output_subscribers,
                                    HostOutputEvent::Caption {
                                        stream_id,
                                        turn_id: (&fragment.turn_id).into(),
                                        segment_index: fragment.segment_index,
                                        audio_source,
                                        is_typing: scope.is_typing(),
                                        source: (&fragment.source).into(),
                                        translated: (&fragment.translated).into(),
                                        additional_translations: (&fragment
                                            .additional_translations[..])
                                            .into(),
                                        asr_only: fragment.asr_only,
                                        speaker: (&fragment.speaker_id).into(),
                                        update: CaptionUpdate::Append,
                                    },
                                );
                                upsert_completed_translation(&mut state.translations, fragment);
                            }
                            state.history_timeline.bump();
                            state.reconcile_history();
                        }
                        SessionEvent::StreamEnded {
                            stream_id,
                            publish_to_host_outputs,
                        } => {
                            if !publish_to_host_outputs {
                                continue;
                            }
                            state
                                .translation_previews
                                .retain(|entry| entry.stream_id != Some(stream_id));
                            for entry in &mut state.translations {
                                if entry.stream_id == Some(stream_id) {
                                    entry.live = false;
                                }
                            }
                            for entry in &mut state.recognition_history {
                                if entry.stream_id == Some(stream_id) {
                                    entry.live = false;
                                }
                            }
                            state
                                .pending_recognition_windows
                                .retain(|window| window.stream_id != stream_id);
                            pending_authoritative_sources
                                .retain(|snapshot| snapshot.stream_id != stream_id);
                            pending_authoritative_translations
                                .retain(|snapshot| snapshot.stream_id != stream_id);
                            state.history_timeline.bump();
                            state.reconcile_history();
                            publish_host_output(
                                &output_subscribers,
                                HostOutputEvent::StreamEnded(stream_id),
                            );
                        }
                        SessionEvent::RouteChanged {
                            source_lang,
                            target_lang,
                        } => {
                            if scope.owner.is_host() {
                                state.pending_route_change = Some((source_lang, target_lang));
                            }
                        }
                        SessionEvent::TtsRuntime {
                            backend,
                            cuda_version,
                        } => {
                            state.tts_runtime_backend = Some(backend);
                            state.tts_runtime_cuda_version = cuda_version;
                        }
                        SessionEvent::TtsAudio(_audio) => {}
                        SessionEvent::VoiceCloneState { source, status } => match source {
                            CaptureSource::Microphone => {
                                state.microphone_clone_state = Some(status)
                            }
                            CaptureSource::SystemAudio | CaptureSource::Both => {}
                        },
                        SessionEvent::BackendError(error) => {
                            if !scope.publish_to_host_outputs {
                                continue;
                            }
                            state.handle_backend_error(&scope, error);
                        }
                        SessionEvent::TransportLost(error) => {
                            if !scope.publish_to_host_outputs {
                                continue;
                            }
                            state
                                .translation_previews
                                .retain(|entry| entry.stream_id != Some(scoped_stream));
                            state.history_timeline.bump();
                            if host_translation
                                && state.translation_enabled
                                && scope.ready.load(Ordering::Acquire)
                            {
                                state.deferred_transport_error = Some(error);
                                state.connection_status = "Connecting…".into();
                            } else {
                                state.record_error(error);
                                state.connection_status = "Connection error".into();
                            }
                        }
                        SessionEvent::Error(error) => {
                            if !scope.publish_to_host_outputs {
                                continue;
                            }
                            state
                                .translation_previews
                                .retain(|entry| entry.stream_id != Some(scoped_stream));
                            state.history_timeline.bump();
                            state.record_error(error);
                            state.connection_status = "Connection error".into();
                        }
                    }

                    if !results.is_empty() {
                        state.reconcile_history();
                    }

                    if host_translation
                        && publish_committed_translations(
                            &output_subscribers,
                            &results,
                            scope.is_typing(),
                        )
                    {
                        state.record_recovery();
                    }

                    // Send state to overlay process immediately (unblocked by main window minimization)
                    if overlay_enabled_clone.load(Ordering::Relaxed) {
                        let max_items = overlay_max_count_clone.load(Ordering::Relaxed);
                        let font_size = overlay_font_size_clone.load(Ordering::Relaxed);
                        let overlay_state = state.overlay_state(
                            max_items,
                            font_size,
                            microphone_vad_active_clone.load(Ordering::Relaxed),
                            loopback_vad_active_clone.load(Ordering::Relaxed),
                        );

                        if let Ok(mut mgr) = overlay_mgr_clone.lock() {
                            mgr.send_state(&overlay_state);
                        }
                    }
                }
            })
            .expect("failed to spawn session-event-pump thread");

        let prompt_provider = service_config.translation_prompt_profile().target();
        let mut app = Self {
            #[cfg(not(target_os = "android"))]
            restart_requested: Arc::default(),
            #[cfg(any(windows, target_os = "linux"))]
            pending_data_move: None,
            #[cfg(not(target_os = "android"))]
            pending_model_restart: None,
            #[cfg(windows)]
            tray: None,
            pending_file_dialogs: Vec::new(),
            audio_system,
            devices,
            device_refresh_rx: None,
            application_refresh_rx: None,
            last_device_refresh_request: None,
            last_application_refresh_request: None,
            last_audio_discovery_page: None,
            selected_device_id: settings.selected_device_id,
            loopback_devices,
            audio_applications,
            selected_loopback_device_id: settings.selected_loopback_device_id,
            system_audio_input: initial_system_audio_input,
            tts_output_devices,
            capture_source: settings.capture_source,
            microphone_recognition: settings.microphone_recognition,
            loopback_recognition: settings.loopback_recognition,
            selected_input_config,
            translation_enabled: false,
            microphone_enabled: false,
            system_audio_enabled: false,
            audio_tasks: Vec::new(),
            exclusive_live_inputs: Vec::new(),
            live_sessions: Vec::new(),
            voice_interaction,
            input_level,
            loopback_level,
            microphone_vad_active,
            loopback_vad_active,
            microphone_silence: Default::default(),
            event_tx,
            session_event_subscribers,
            host_output_subscribers,
            connection_status: "Ready".into(),
            inference_mode_request: None,
            partial_text: String::new(),
            recognition_history: Vec::new(),
            translations: Vec::new(),
            fullscreen_history: false,
            history_presentation: Default::default(),
            history_selection: Default::default(),
            history_timeline: Default::default(),
            history_display: settings.history_display,
            last_error: None,
            companion_inbox: ui::companion::Inbox::default(),
            text_translation: text_translation::TextTranslation::default(),
            ask: ask::Ask::default(),
            ui_tools: Default::default(),
            director_audio: Default::default(),
            text_composer: ui::components::text_composer::TextComposer::default(),
            text_result: None,
            text_result_dismissed: false,
            server_url: settings.server_url,
            download_proxy_url: settings.download_proxy_url,
            download_use_mirror: settings.download_use_mirror,
            update_channel: settings.update_channel,
            source_lang: settings.source_lang,
            target_lang: settings.target_lang,
            asr_only: settings.asr_only,
            additional_target_lang: settings.additional_target_lang,
            denoise_enabled: settings.denoise_enabled,
            tts_enabled: settings.tts_enabled && service_config.tts_is_configured(),
            microphone_clone_state: settings.microphone_clone_state,
            loopback_clone_state: settings.loopback_clone_state,
            tts_runtime_backend: None,
            tts_runtime_cuda_version: None,
            osc_transport,
            system_metrics,
            audio_studio,
            voicemeeter_remote,
            voicemeeter_route: None,
            audio_studio_started_voicemeeter: false,
            plugin_host,
            #[cfg(any(windows, target_os = "linux"))]
            screen_text,
            pending_translations: Vec::new(),
            active_languages: None,
            plugin_pages: PluginPages::default(),
            preferred_gpu: settings
                .preferred_gpu
                .clone()
                .or_else(|| service_config.preferred_gpu()),
            service_config,
            account_connections: Default::default(),
            api_models: Default::default(),
            backend_manager,
            model_task_manager,
            runtime_installer,
            app_update_manager,
            update_dialog_open: false,
            notified_update_version: None,
            notified_ready_update_version: None,
            backend_start_deadline: None,
            runtime_lifecycle: runtime_lifecycle::RuntimeLifecycle::new(),
            settings_persistence: client_settings::SettingsPersistence::default(),
            vad_defaults_sync: client_settings::VadDefaultsSync::default(),
            settings_section: ui::pages::settings::SettingsSection::default(),
            prompt_library: settings.prompt_library,
            prompt_studio: ui::pages::prompt_studio::PromptStudioController::for_target(
                prompt_provider,
            ),
            corpus_studio: ui::pages::corpus_studio::CorpusStudioController::default(),
            tts_center: Default::default(),
            modal_dialog: ui::modal::ModalDialog::default(),
            notifications: ui::notifications::Notifications::default(),
            history_archive,
            #[cfg(any(windows, target_os = "linux"))]
            quick_translate,
            #[cfg(not(any(windows, target_os = "linux")))]
            quick_translation_settings: settings.quick_translation.clone(),
            pending_resource_deletion: None,
            // Completed setup stays complete. Each task checks its own resources
            // when started, so missing audio models do not block independent inputs.
            first_run: settings.first_run,
            checked_runtime_update_on_startup: settings.first_run,
            model_defaults_initialized: settings.model_defaults_initialized || !settings.first_run,
            onboarding_languages: settings.onboarding_languages,
            onboarding_target_lang: settings.onboarding_target_lang,
            usage_guidelines_accepted: settings.usage_guidelines_accepted,
            onboarding_page: 0,
            companion_narration: ui::companion::Narration::default(),
            companion_presenter: Default::default(),
            ui_language: settings.ui_language,
            ui_theme: settings.ui_theme,
            background_settings: settings.background_settings,
            avatar_appearance: settings.avatar_appearance,
            background_image: ui::background::BackgroundImage::default(),
            navigation: NavigationState::new(settings.active_page, settings.sidebar_collapsed),
            window_backdrop: window_backdrop::WindowBackdrop::default(),
            window_transparency: settings.window_transparency,
            microphone_sync_enabled: settings.microphone_sync_enabled,
            floating_subtitles_enabled: settings.floating_subtitles_enabled,
            floating_opacity: settings.floating_opacity,
            floating_subtitles_max_count: settings.floating_subtitles_max_count,
            floating_subtitles_font_size: settings.floating_subtitles_font_size,
            overlay_manager,
            shared_session_state,
            overlay_enabled_atomic,
            overlay_max_count_atomic,
            overlay_font_size_atomic,
        };
        let _ = app.sync_translation_input_to_audio_studio();
        app.app_update_manager.cleanup_completed(app.project_root());
        app.check_for_updates();
        app.warm_lan_backend_if_enabled();
        app
    }
}

impl XRTranslateApp {
    /// Automatically starts the local native backend (`0.0.0.0:7654` + `_xrtranslate._tcp.local.`)
    /// when LAN sharing is enabled, so Quest / PICO headsets on the same LAN can discover and
    /// connect as soon as the desktop app is opened without requiring a manual PC translation click.
    fn warm_lan_backend_if_enabled(&mut self) {
        if self.first_run || self.backend_start_deadline.is_some() {
            return;
        }
        let project_root = self.project_root();
        let lan_enabled = xrtranslate_config::is_server_lan_sharing_enabled(
            &project_root.join("config.json"),
            &project_root,
        )
        .map(|(enabled, _, _)| enabled)
        .unwrap_or(true);
        if !lan_enabled {
            return;
        }
        match self.backend_manager.prepare(&self.server_url) {
            Ok(backend::BackendStart::Ready) => {}
            Ok(backend::BackendStart::Starting(stage)) => {
                self.backend_start_deadline =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(180));
                self.set_connection_status(stage.message());
            }
            Err(error) => {
                log::warn!("Skipping automatic LAN backend warm-up on startup: {error}");
            }
        }
    }

    fn poll_runtime_lifecycle(&mut self, ctx: &egui::Context) {
        if self.runtime_lifecycle.poll_system_resume() {
            self.warm_lan_backend_if_enabled();
        }
        match self.runtime_lifecycle.poll_recovery(
            self.translation_enabled,
            &self.server_url,
            ctx,
        ) {
            runtime_lifecycle::RecoveryAction::None => {}
            runtime_lifecycle::RecoveryAction::Reconnect(sources) => {
                log::info!("Automatically recovering live host translation inputs: {sources:?}");
                for source in sources {
                    match source {
                        CaptureSource::Microphone => {
                            self.set_microphone_enabled(true, Some(ctx.clone()));
                        }
                        CaptureSource::SystemAudio if AudioSystem::supports_system_audio() => {
                            self.set_system_audio_enabled(true, Some(ctx.clone()));
                        }
                        _ => {}
                    }
                }
            }
            runtime_lifecycle::RecoveryAction::Fail(message) => {
                if let Ok(mut state) = self.shared_session_state.lock() {
                    state.record_error(message.clone());
                }
                self.last_error = Some(message.clone());
                self.notifications.error("", message);
                self.stop_translation();
            }
        }
        let corpus_studio_open = !self.first_run && self.navigation.page == Page::CorpusStudio;
        if self.runtime_lifecycle.poll_idle_release(
            self.has_active_inference_demand(),
            backend::is_local_server(&self.server_url),
            self.backend_manager.has_managed_services(corpus_studio_open),
            ctx,
        ) {
            self.text_translation.close_idle_connections();
            let project_root = self.project_root();
            let lan_enabled = xrtranslate_config::is_server_lan_sharing_enabled(
                &project_root.join("config.json"),
                &project_root,
            )
            .map(|(enabled, _, _)| enabled)
            .unwrap_or(false);
            if !lan_enabled && self.backend_manager.stop_idle_services(corpus_studio_open) {
                log::info!("Stopped idle local backend services to release memory");
            }
        }
    }

    fn has_active_inference_demand(&self) -> bool {
        #[cfg(any(windows, target_os = "linux"))]
        let ocr_active = self.screen_text.enabled && !self.screen_text.paused;
        #[cfg(not(any(windows, target_os = "linux")))]
        let ocr_active = false;

        ocr_active
            || !self.audio_tasks.is_empty()
            || !self.pending_translations.is_empty()
            || self.backend_start_deadline.is_some()
            || self.runtime_lifecycle.has_pending_recovery()
            || self.text_translation.busy()
            || self.ask.busy()
            || self.tts_center.busy()
            || self.tts_center.catalog.busy()
            || self.plugin_host.has_pending_inference()
    }

    pub fn project_root(&self) -> std::path::PathBuf {
        self.backend_manager.project_root()
    }

    fn request_model_resource_deletion(&mut self, asset_id: xrtranslate_assets::ModelAssetId) {
        let label = xrtranslate_assets::manifest_for(asset_id).label;
        self.request_resource_deletion(asset_id.into(), label);
    }

    fn request_resource_deletion(&mut self, id: model_install::ResourceId, label: &str) {
        self.pending_resource_deletion = Some(PendingResourceDeletion::Model(id));
        self.modal_dialog =
            ui::modal::ModalDialog::confirm_resource_deletion(label, self.ui_language);
    }

    fn request_runtime_resource_deletion(&mut self) {
        self.pending_resource_deletion = Some(PendingResourceDeletion::Runtime);
        self.modal_dialog = ui::modal::ModalDialog::confirm_resource_deletion(
            i18n::tr(self.ui_language, "Runtime"),
            self.ui_language,
        );
    }

    fn confirm_pending_resource_deletion(&mut self) {
        let Some(resource) = self.pending_resource_deletion.take() else {
            return;
        };
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.stop_ocr();
            if self.screen_text.is_stopping() {
                self.screen_text.resource_deletion = Some(resource);
                return;
            }
        }
        self.delete_resource(resource);
    }

    fn delete_resource(&mut self, resource: PendingResourceDeletion) {
        let busy = match resource {
            PendingResourceDeletion::Model(_) => self.model_task_manager.is_busy(),
            PendingResourceDeletion::Runtime => self.runtime_installer.is_busy(),
        };
        if busy {
            self.last_error =
                Some("Wait for the current resource task before deleting a resource.".into());
            return;
        }
        let project_root = self.project_root();
        self.cancel_text_tasks(None);
        self.backend_manager.invalidate_runtime();
        let result = match &resource {
            PendingResourceDeletion::Model(asset_id) => {
                self.plugin_host.model_resource_changed(asset_id);
                self.model_task_manager.delete(&project_root, asset_id)
            }
            PendingResourceDeletion::Runtime => self
                .runtime_installer
                .delete_managed_resources(&project_root),
        };
        match result {
            Ok(()) => {
                if let PendingResourceDeletion::Model(model_install::ResourceId::BuiltIn(id)) =
                    resource
                {
                    self.forget_audio_preprocessing_resource(id);
                }
                self.last_error = None;
            }
            Err(error) => self.last_error = Some(error),
        }
    }

    fn render_modal_layer(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        if let Some(tray) = &mut self.tray
            && tray.render_close_prompt(ctx, self.ui_language)
        {
            return;
        }
        #[cfg(not(target_os = "android"))]
        if let Some(id) = self.pending_model_restart
            && !ctx.memory(|memory| memory.has_focus(id))
            && !ctx.is_being_dragged(id)
            && !self.modal_dialog.open
            && self.last_error.is_none()
        {
            self.pending_model_restart = None;
            self.modal_dialog = ui::modal::ModalDialog::restart_required(self.ui_language);
        }
        if !self.modal_dialog.open
            && let Some(error) = self.last_error.as_deref()
            && ui::components::error_dialog(
                ctx,
                egui::Id::unique("app_error"),
                self.ui_language,
                error,
            )
        {
            self.last_error = None;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if std::mem::take(&mut self.screen_text.pending_focus_main) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.modal_dialog.render(ctx, self.ui_language);
        let modal_action = self.modal_dialog.take_action();
        match modal_action {
            Some(ui::modal::ModalAction::RestartApplication) => {
                #[cfg(not(target_os = "android"))]
                self.restart(ctx);
            }
            Some(ui::modal::ModalAction::MoveUserData) => {
                #[cfg(any(windows, target_os = "linux"))]
                if let Some(target) = self.pending_data_move.take() {
                    self.restart(ctx);
                    *self.restart_requested.lock().unwrap() =
                        Some(RestartRequest::MoveData(target));
                }
            }
            Some(ui::modal::ModalAction::ConfirmResourceDeletion) => {
                self.confirm_pending_resource_deletion()
            }
            Some(ui::modal::ModalAction::ConfigureOcr) => {
                #[cfg(any(windows, target_os = "linux"))]
                {
                    self.screen_text.focus_onboarding_ocr = true;
                }
                self.onboarding_page = crate::onboarding::STEP_OPTIONAL;
                self.first_run = true;
            }
            None => {}
        }
        if !self.modal_dialog.open && modal_action.is_none() {
            self.pending_resource_deletion = None;
            #[cfg(any(windows, target_os = "linux"))]
            {
                self.pending_data_move = None;
            }
        }
        self.render_update_dialog(ctx);
    }

    fn render_update_dialog(&mut self, ctx: &egui::Context) {
        if !self.update_dialog_open || self.modal_dialog.open {
            return;
        }
        let state = self.app_update_manager.state().clone();
        if matches!(
            state,
            app_update::AppUpdateState::Idle
                | app_update::AppUpdateState::Checking
                | app_update::AppUpdateState::Current
        ) {
            self.update_dialog_open = false;
            return;
        }
        let language = self.ui_language;
        let title = match &state {
            app_update::AppUpdateState::Available(_) => {
                crate::i18n::tr(language, "A new version is here")
            }
            app_update::AppUpdateState::Downloading { .. } => {
                crate::i18n::tr(language, "Downloading")
            }
            app_update::AppUpdateState::Ready(_) | app_update::AppUpdateState::Installing => {
                crate::i18n::tr(language, "Update ready")
            }
            app_update::AppUpdateState::Failed(_) => crate::i18n::tr(language, "Update"),
            _ => "",
        };

        let mut start_download = false;
        let mut start_install = false;
        let mut retry_download = false;

        let closed = ui::modal::dialog_with_width(
            ctx,
            egui::Id::unique("app_update_dialog"),
            language,
            title,
            360.0,
            |ui| match &state {
                app_update::AppUpdateState::Available(info) => {
                    ui.label(
                        egui::RichText::new(format!("v{}", info.version))
                            .size(13.0)
                            .strong()
                            .color(ui::theme::primary_dark()),
                    );
                }
                app_update::AppUpdateState::Downloading {
                    info,
                    downloaded,
                    total,
                } => {
                    ui.label(
                        egui::RichText::new(format!("v{}", info.version))
                            .size(13.0)
                            .strong()
                            .color(ui::theme::primary_dark()),
                    );
                    ui.add_space(10.0);
                    let fraction = if *total > 0 {
                        (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_width(ui.available_width())
                            .desired_height(8.0),
                    );
                    ui.add_space(6.0);
                    let pct = (fraction * 100.0).round() as u32;
                    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
                    let text = if *total > 0 {
                        format!("{pct}% · {:.1} / {:.1} MB", mb(*downloaded), mb(*total))
                    } else {
                        format!("{:.1} MB", mb(*downloaded))
                    };
                    ui.weak(text);
                }
                app_update::AppUpdateState::Ready(info) => {
                    ui.label(
                        egui::RichText::new(format!("v{}", info.version))
                            .size(13.0)
                            .strong()
                            .color(ui::theme::primary_dark()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(crate::i18n::tr(language, "Install the update now?"))
                            .size(13.5)
                            .color(ui::theme::text_normal()),
                    );
                }
                app_update::AppUpdateState::Installing => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(crate::i18n::tr(language, "Installing..."));
                    });
                }
                app_update::AppUpdateState::Failed(error) => {
                    ui.label(
                        egui::RichText::new(crate::i18n::tr(
                            language,
                            "Could not complete the update. Please try again.",
                        ))
                        .size(13.5)
                        .color(ui::theme::text_normal()),
                    );
                    if !error.trim().is_empty() {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(error)
                                    .size(12.0)
                                    .color(ui::theme::text_weak()),
                            )
                            .wrap(),
                        );
                    }
                }
                _ => {}
            },
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match &state {
                        app_update::AppUpdateState::Available(_) => {
                            if ui::components::icon_button(
                                ui,
                                crate::i18n::tr(language, "Update"),
                                egui::include_image!(
                                    "../../crates/xrtranslate-client-core/resources/icons/import.svg"
                                ),
                            )
                            .clicked()
                            {
                                start_download = true;
                            }
                        }
                        app_update::AppUpdateState::Ready(_) => {
                            let label = crate::i18n::tr(
                                language,
                                if cfg!(target_os = "android") {
                                    "Install"
                                } else {
                                    "Install and restart"
                                },
                            );
                            if ui::components::icon_button(
                                ui,
                                label,
                                egui::include_image!(
                                    "../../crates/xrtranslate-client-core/resources/icons/reset.svg"
                                ),
                            )
                            .clicked()
                            {
                                start_install = true;
                            }
                        }
                        app_update::AppUpdateState::Failed(_) => {
                            if ui::components::icon_button(
                                ui,
                                crate::i18n::tr(language, "Retry"),
                                egui::include_image!(
                                    "../../crates/xrtranslate-client-core/resources/icons/reset.svg"
                                ),
                            )
                            .clicked()
                            {
                                retry_download = true;
                            }
                        }
                        _ => {}
                    }
                });
            },
        );

        if closed {
            self.update_dialog_open = false;
        }
        if start_download || retry_download {
            self.download_update();
            self.update_dialog_open = true;
        } else if start_install {
            self.install_update_and_restart();
        }
    }

    fn render_bottom_update_progress_bar(&mut self, ctx: &egui::Context, content_rect: egui::Rect) {
        if self.update_dialog_open {
            return;
        }
        let app_update::AppUpdateState::Downloading {
            info,
            downloaded,
            total,
        } = self.app_update_manager.state().clone()
        else {
            return;
        };
        let bar_height = 12.0_f32;
        let amplitude = 2.0_f32;
        let wavelength = 44.0_f32;
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(content_rect.left(), content_rect.bottom() - bar_height),
            egui::pos2(content_rect.right(), content_rect.bottom()),
        );
        let fraction = if total > 0 {
            (downloaded as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pct = (fraction * 100.0).round() as u32;
        let phase_offset = (ctx.input(|i| i.time) as f32) * 3.2;
        ctx.request_repaint();

        egui::Area::new(egui::Id::unique("bottom_update_progress_bar"))
            .order(egui::Order::Foreground)
            .fixed_pos(bar_rect.min)
            .movable(false)
            .constrain(false)
            .show(ctx, |ui| {
                let (rect, response) =
                    ui.allocate_exact_size(bar_rect.size(), egui::Sense::click());
                let painter = ui.painter();
                let y_wave = |x: f32| {
                    let phase = ((x - rect.left()) / wavelength) * std::f32::consts::TAU
                        - phase_offset;
                    rect.top() + amplitude + phase.sin() * amplitude
                };
                let paint_wavy_band = |width: f32, round_right: bool, color: egui::Color32| {
                    if width <= 0.5 {
                        return;
                    }
                    let right_x = rect.left() + width;
                    let y_bot = rect.bottom();
                    let cap_r = if round_right {
                        let y_end = y_wave(right_x);
                        ((y_bot - y_end) * 0.5).min(width * 0.5).max(0.0)
                    } else {
                        0.0
                    };
                    let body_end = (right_x - cap_r).max(rect.left());
                    let body_w = (body_end - rect.left()).max(0.0);
                    let steps = (body_w / 2.0).ceil().max(1.0) as usize;

                    let mut mesh = egui::Mesh::default();
                    let mut edge = Vec::with_capacity(steps + 16);
                    if body_w > 0.0 {
                        for i in 0..=steps {
                            let x = rect.left() + body_w * (i as f32 / steps as f32);
                            let y = y_wave(x);
                            edge.push(egui::pos2(x, y));
                            let base = mesh.vertices.len() as u32;
                            mesh.colored_vertex(egui::pos2(x, y), color);
                            mesh.colored_vertex(egui::pos2(x, y_bot), color);
                            if i > 0 {
                                let prev = base - 2;
                                mesh.add_triangle(prev, prev + 1, base);
                                mesh.add_triangle(prev + 1, base + 1, base);
                            }
                        }
                    }
                    if round_right && cap_r > 0.25 {
                        let y_top_end = y_wave(body_end);
                        let mid_y = 0.5 * (y_top_end + y_bot);
                        let ry = 0.5 * (y_bot - y_top_end);
                        let center = egui::pos2(body_end, mid_y);
                        let center_idx = mesh.vertices.len() as u32;
                        mesh.colored_vertex(center, color);
                        let arc_steps = 12usize;
                        for j in 0..=arc_steps {
                            let angle = -std::f32::consts::FRAC_PI_2
                                + std::f32::consts::PI * (j as f32 / arc_steps as f32);
                            let pt = egui::pos2(
                                body_end + angle.cos() * cap_r,
                                mid_y + angle.sin() * ry,
                            );
                            edge.push(pt);
                            let idx = mesh.vertices.len() as u32;
                            mesh.colored_vertex(pt, color);
                            if j > 0 {
                                mesh.add_triangle(center_idx, idx - 1, idx);
                            }
                        }
                    }
                    painter.add(egui::Shape::mesh(mesh));
                    if edge.len() >= 2 {
                        painter.add(egui::Shape::line(edge, egui::Stroke::new(1.0, color)));
                    }
                };

                paint_wavy_band(
                    rect.width(),
                    false,
                    ui::theme::border().gamma_multiply(0.32),
                );
                paint_wavy_band(
                    rect.width() * fraction,
                    fraction < 0.999,
                    ui::theme::primary(),
                );
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("v{} · {pct}%", info.version))
                    .clicked()
                {
                    self.update_dialog_open = true;
                }
            });
    }

    pub(crate) fn plugin_enabled(&self, id: PluginId) -> bool {
        self.plugin_host.enabled(id)
    }

    /// Selects the first plugin currently requesting the exclusive translation
    /// capability. Concrete plugins implement the same neutral contract; the
    /// session infrastructure consumes only the returned binding.
    fn session_config(
        &mut self,
        languages: LanguageSelection,
        plugin: Option<&PluginSessionBinding>,
        context: TaskContext,
        recognition: &RecognitionSettings,
        audio_source: CaptureSource,
        vad_threshold: f32,
        ctx: Option<eframe::egui::Context>,
    ) -> SessionConfig {
        let publish_to_host_outputs =
            plugin.is_none_or(PluginSessionBinding::publish_to_host_outputs);
        let host_tts = plugin.is_none_or(|binding| binding.host_tts);
        let external_audio_gate = plugin.is_none_or(|binding| binding.external_audio_gate);
        let finish_when_audio_ends = plugin.is_some_and(|binding| binding.finish_when_audio_ends);
        let tts = if host_tts
            && crate::feature_access::is_available(crate::feature_access::Feature::TtsPlayback)
        {
            Some(
                self.audio_system
                    .tts_handle(self.service_config.tts_sample_rate()),
            )
        } else {
            None
        };

        SessionConfig {
            input_sample_rate: 16_000,
            input_channels: 1,
            save_separated_audio: false,
            preprocessing: self.effective_audio_preprocessing(recognition.preprocessing),
            context,
            server_url: self.server_url.clone(),
            languages,
            external_audio_gate: if external_audio_gate && audio_source == CaptureSource::Microphone
            {
                ExternalAudioGate::new(
                    self.osc_transport.mute_state(),
                    Arc::clone(&self.voice_interaction.microphone_sync_active),
                )
            } else {
                ExternalAudioGate::default()
            },
            publish_to_host_outputs,
            tts,
            egui_ctx: ctx,
            vad_threshold,
            vad_silence_ms: pause_tolerance_to_ms(recognition.pause_tolerance),
            continuous_recognition: recognition.continuous_recognition,
            speaker_separation: recognition.speaker_separation,
            audio_source,
            finish_when_audio_ends,
            workload: if finish_when_audio_ends {
                xrtranslate_protocol::InferenceWorkload::Offline
            } else {
                xrtranslate_protocol::InferenceWorkload::Realtime
            },
            prompt_graphs: Some(PromptGraphSet {
                graph: self.prompt_library.active_graph(),
            }),
        }
    }

    pub(crate) fn activate_prompt_template(&mut self, id: String) {
        let Some(graph) = self
            .prompt_library
            .profiles
            .iter()
            .find(|profile| profile.id == id)
            .map(|profile| profile.graph.clone())
        else {
            return;
        };
        if let Err(error) = graph.validate_for_activation() {
            log::error!("Cannot activate invalid prompt graph: {error}");
            return;
        }
        self.prompt_library.active_id = id;
        self.prompt_studio.set_runtime_trace(None);
        ui::pages::prompt_studio::clear_runtime_traces();
        let graphs = PromptGraphSet {
            graph: self.prompt_library.active_graph(),
        };
        for session in self.host_channels().map(|channel| &channel.session) {
            session.update_prompt_templates(graphs.clone());
        }
        self.text_translation.update_prompts(graphs);
        self.save_settings();
    }

    fn apply_prompt_studio_actions(
        &mut self,
        actions: Vec<ui::pages::prompt_studio::PromptStudioAction>,
    ) {
        use ui::pages::prompt_studio::PromptStudioAction;

        for action in actions {
            // Recheck at the mutation boundary, including shortcuts and queued UI actions.
            if !matches!(action, PromptStudioAction::SelectStyle(_))
                && !ui::pages::prompt_studio::editor_enabled(
                    self.update_channel == client_settings::UpdateChannel::Beta,
                    &self.project_root(),
                )
            {
                continue;
            }
            match action {
                PromptStudioAction::SelectStyle(selection) => {
                    match ui::pages::prompt_studio::selected_style_profile(
                        &self.prompt_library,
                        &selection,
                        self.service_config.translation_prompt_profile(),
                    ) {
                        Ok(profile) => {
                            let id = profile.id.clone();
                            self.commit_prompt_profile(profile);
                            self.activate_prompt_template(id.clone());
                            self.prompt_studio
                                .accept_style_selection(id, &self.prompt_library);
                        }
                        Err(error) => self.last_error = Some(error),
                    }
                }
                PromptStudioAction::SwitchDomain(next_domain) => {
                    self.prompt_studio.switch_domain(next_domain);
                }
                PromptStudioAction::SelectProfile(id) => {
                    self.prompt_studio.select_profile(id, &self.prompt_library);
                }
                PromptStudioAction::CreateProfile(profile) => {
                    let id = profile.id.clone();
                    self.commit_prompt_profile(profile);
                    self.prompt_studio.select_profile(id, &self.prompt_library);
                }
                PromptStudioAction::CloneProfile(profile) => {
                    let id = profile.id.clone();
                    self.commit_prompt_profile(profile);
                    self.prompt_studio.select_profile(id, &self.prompt_library);
                }
                PromptStudioAction::DeleteProfile(id) => {
                    if self.prompt_library.profiles.len() > 1
                        && !self
                            .prompt_library
                            .profiles
                            .iter()
                            .any(|profile| profile.id == id && profile.read_only)
                    {
                        let deleted_selected = self.prompt_studio.selected_id() == id;
                        self.prompt_library
                            .profiles
                            .retain(|profile| profile.id != id);
                        self.prompt_library.normalize();
                        if deleted_selected {
                            self.prompt_studio.accept_style_selection(
                                self.prompt_library.active_id.clone(),
                                &self.prompt_library,
                            );
                        }
                        self.save_settings();
                    }
                }
                PromptStudioAction::ActivateProfile(profile) => {
                    self.commit_prompt_profile(profile.clone());
                    self.activate_prompt_template(profile.id);
                }
                PromptStudioAction::SaveProfile(profile) => {
                    self.commit_prompt_profile(profile);
                }
                PromptStudioAction::ExportProfile(profile) => {
                    if let Ok(json) = profile.export_project_json() {
                        if let Err(error) = export::save(&profile.name, export::Format::Json, json)
                        {
                            self.notify_error(
                                "Could not export the prompt. Please try again.",
                                error,
                            );
                        }
                    }
                }
                PromptStudioAction::ImportProfile => {
                    self.choose_file(
                        file_dialog::FileDialog::new()
                            .add_filter("Prompt Graph (*.json)", &["json"]),
                        |app, path| {
                            if let Ok(content) = std::fs::read_to_string(&path) {
                                let new_id = format!("custom-import-{}", uuid::Uuid::new_v4());
                                if let Ok(mut imported) =
                                    xrtranslate_prompt::PromptTemplateProfile::import_project_json(
                                        &content, new_id,
                                    )
                                {
                                    if imported.name == "Imported Graph"
                                        || imported.name.trim().is_empty()
                                    {
                                        if let Some(stem) =
                                            path.file_stem().and_then(|s| s.to_str())
                                        {
                                            let clean_stem = stem.trim();
                                            if !clean_stem.is_empty() {
                                                imported.name = clean_stem.to_string();
                                            }
                                        }
                                    }
                                    let id = imported.id.clone();
                                    app.commit_prompt_profile(imported);
                                    app.prompt_studio.select_profile(id, &app.prompt_library);
                                    app.save_settings();
                                }
                            }
                        },
                    );
                }
            }
        }
    }

    fn commit_prompt_profile(&mut self, profile: xrtranslate_prompt::PromptTemplateProfile) {
        if self
            .prompt_library
            .profiles
            .iter()
            .any(|existing| existing.id == profile.id && existing.read_only)
        {
            return;
        }
        if let Some(existing) = self
            .prompt_library
            .profiles
            .iter_mut()
            .find(|existing| existing.id == profile.id)
        {
            *existing = profile;
        } else {
            self.prompt_library.profiles.push(profile);
        }
        self.prompt_library.normalize();
        self.save_settings();
    }

    pub(crate) fn open_audio_studio(&mut self) {
        self.navigation.open(Page::AudioStudio);
        self.save_settings();
    }

    fn audio_studio_host_snapshot(&self) -> HostAudioSnapshot {
        fn add_default(devices: &mut Vec<HostAudioDevice>, role: AudioDeviceRole, name: &str) {
            devices.push(HostAudioDevice {
                id: audio_studio::DeviceId::new(""),
                name: name.into(),
                role,
                is_default: true,
                voicemeeter_strip_index: None,
            });
        }

        fn shape(edition: StudioVoiceMeeterEdition) -> (u8, u8) {
            match edition {
                StudioVoiceMeeterEdition::Standard => (2, 1),
                StudioVoiceMeeterEdition::Banana => (3, 2),
                StudioVoiceMeeterEdition::Potato => (5, 3),
            }
        }

        fn strip_for(name: &str, edition: StudioVoiceMeeterEdition) -> Option<u8> {
            let name = name.to_ascii_lowercase();
            if !name.contains("voicemeeter") {
                return None;
            }
            let (physical, virtuals) = shape(edition);
            for number in 1..=5u8 {
                if name.contains(&format!("voicemeeter in {number}")) {
                    return (number <= physical).then_some(number - 1);
                }
            }
            if name.contains("aux input") {
                return (virtuals >= 2).then_some(physical + 1);
            }
            if name.contains("vaio3 input") {
                return (virtuals >= 3).then_some(physical + 2);
            }
            name.contains("voicemeeter input").then_some(physical)
        }

        let remote_status = self
            .voicemeeter_remote
            .as_ref()
            .and_then(|remote| remote.status().ok());
        let inferred = if self.devices.iter().any(|device| {
            let name = device.name.to_ascii_lowercase();
            name.contains("out b3") || name.contains("vaio3 output")
        }) {
            StudioVoiceMeeterEdition::Potato
        } else if self.devices.iter().any(|device| {
            let name = device.name.to_ascii_lowercase();
            name.contains("out b2") || name.contains("aux output")
        }) {
            StudioVoiceMeeterEdition::Banana
        } else {
            StudioVoiceMeeterEdition::Standard
        };
        let edition = remote_status
            .as_ref()
            .and_then(|status| status.edition)
            .and_then(|edition| match edition {
                voicemeeter::VoiceMeeterEdition::Standard => {
                    Some(StudioVoiceMeeterEdition::Standard)
                }
                voicemeeter::VoiceMeeterEdition::Banana => Some(StudioVoiceMeeterEdition::Banana),
                voicemeeter::VoiceMeeterEdition::Potato => Some(StudioVoiceMeeterEdition::Potato),
                #[cfg(windows)]
                voicemeeter::VoiceMeeterEdition::Unknown(_) => None,
            })
            .unwrap_or(inferred);

        let mut devices = Vec::new();
        if !self.devices.is_empty() {
            add_default(
                &mut devices,
                AudioDeviceRole::MicrophoneCapture,
                "Default microphone",
            );
        }
        devices.extend(self.devices.iter().map(|device| HostAudioDevice {
            id: audio_studio::DeviceId::new(device.id.clone()),
            name: device.name.clone(),
            role: AudioDeviceRole::MicrophoneCapture,
            is_default: false,
            voicemeeter_strip_index: None,
        }));
        if !self.loopback_devices.is_empty() {
            add_default(
                &mut devices,
                AudioDeviceRole::SystemAudioCapture,
                "Default system playback (loopback)",
            );
        }
        devices.extend(self.loopback_devices.iter().map(|device| HostAudioDevice {
            id: audio_studio::DeviceId::new(device.id.clone()),
            name: device.name.clone(),
            role: AudioDeviceRole::SystemAudioCapture,
            is_default: false,
            voicemeeter_strip_index: None,
        }));
        if !self.tts_output_devices.is_empty() {
            add_default(
                &mut devices,
                AudioDeviceRole::MonitorRender,
                "Default speaker",
            );
        }
        for device in &self.tts_output_devices {
            devices.push(HostAudioDevice {
                id: audio_studio::DeviceId::new(device.id.clone()),
                name: device.name.clone(),
                role: AudioDeviceRole::MonitorRender,
                is_default: false,
                voicemeeter_strip_index: None,
            });
            if device.is_virtual {
                let strip = cfg!(windows)
                    .then(|| strip_for(&device.name, edition))
                    .flatten();
                devices.push(HostAudioDevice {
                    id: audio_studio::DeviceId::new(device.id.clone()),
                    name: device.name.clone(),
                    role: AudioDeviceRole::GameMicrophoneSink,
                    is_default: {
                        #[cfg(target_os = "linux")]
                        {
                            device.id == crate::audio_linux::VIRTUAL_SINK_NAME
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            false
                        }
                    },
                    voicemeeter_strip_index: strip.map(VoiceMeeterStripIndex),
                });
            }
        }
        let game_microphone_output = devices
            .iter()
            .any(|device| device.role == AudioDeviceRole::GameMicrophoneSink);
        let voicemeeter = self.voicemeeter_remote.as_ref().map(|_| {
            let (_, bus_count) = shape(edition);
            VoiceMeeterSnapshot {
                edition,
                running: remote_status.as_ref().is_some_and(|status| status.running),
                version: remote_status
                    .as_ref()
                    .and_then(|status| status.version)
                    .map(|version| version.to_string()),
                inputs: devices
                    .iter()
                    .filter_map(|device| {
                        device
                            .voicemeeter_strip_index
                            .map(|strip_index| VoiceMeeterInputSnapshot {
                                strip_index,
                                name: device.name.clone(),
                                device_id: Some(device.id.clone()),
                            })
                    })
                    .collect(),
                buses: [
                    StudioVoiceMeeterBus::B1,
                    StudioVoiceMeeterBus::B2,
                    StudioVoiceMeeterBus::B3,
                ]
                .into_iter()
                .take(bus_count as usize)
                .collect(),
            }
        });
        HostAudioSnapshot {
            // Startup performs an initial synchronous discovery. Periodic
            // background refreshes preserve that last-good snapshot and must
            // not temporarily invalidate every graph while a scan is running.
            discovery_complete: true,
            translation_workflow_running: self.translation_enabled
                || self.backend_start_deadline.is_some(),
            translation_workflow_locked_by: None,
            capabilities: HostAudioCapabilities {
                microphone_capture: !self.devices.is_empty(),
                system_audio_capture: !self.loopback_devices.is_empty(),
                application_audio_capture: cfg!(any(windows, target_os = "linux"))
                    && !self.loopback_devices.is_empty(),
                exclude_own_process_audio: false,
                tts_feedback_suppression: !self.loopback_devices.is_empty(),
                // The TTS audio queue is always available. An unconfigured
                // speech provider leaves it silent; it must not block BGM or mic routes.
                tts_source: true,
                media_source: true,
                monitor_output: !self.tts_output_devices.is_empty(),
                game_microphone_output,
                game_microphone_without_external_driver: false,
                multiple_render_sinks: true,
            },
            devices,
            applications: self
                .audio_applications
                .iter()
                .map(|application| HostAudioApplication {
                    id: audio_studio::ApplicationId::new(application.id.clone()),
                    display_name: application.name.clone(),
                    process_id: application.process_id,
                    active: application.active,
                })
                .collect(),
            voicemeeter,
        }
    }

    fn apply_audio_studio_ui_actions(&mut self, actions: Vec<AudioStudioUiAction>) {
        for action in actions {
            let snapshot = self.audio_studio_host_snapshot();
            match self.audio_studio.handle_ui_action(action, &snapshot) {
                Ok(host_actions) => self.apply_audio_studio_host_actions(host_actions),
                Err(error) => self.last_error = Some(error.to_string()),
            }
        }
    }

    fn poll_audio_route_errors(&mut self) {
        if self.audio_system.take_audio_route_disconnect() {
            if let Some(route) = self.voicemeeter_route.take() {
                let _ = route.clear();
            }
            let _ = self.stop_audio_studio_managed_voicemeeter();
            self.audio_studio
                .handle_host_event(AudioStudioHostEvent::EndpointDisconnected);
            self.request_audio_device_refresh();
            self.request_audio_application_refresh();
        }
        if let Some(message) = self.audio_system.take_audio_route_error() {
            if let Some(route) = self.voicemeeter_route.take() {
                let _ = route.clear();
            }
            let _ = self.stop_audio_studio_managed_voicemeeter();
            self.last_error = Some(message.clone());
            self.audio_studio
                .handle_host_event(AudioStudioHostEvent::RoutingFailed { message });
        }
    }

    fn poll_microphone_silence(&mut self, ctx: &egui::Context) {
        let mic_active = self.translation_enabled
            && self.microphone_enabled
            && self
                .capture_source
                .routes()
                .contains(&CaptureSource::Microphone)
            && (self.input_capturing(CaptureSource::Microphone)
                || self.pending_translations.is_empty());
        let level = f32::from_bits(self.input_level.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let vad_active = self.microphone_vad_active.load(Ordering::Relaxed);
        if let Some(delay) = self
            .microphone_silence
            .update(std::time::Instant::now(), mic_active, level, vad_active)
        {
            ctx.request_repaint_after(delay);
        }
    }

    fn reconcile_audio_studio_live_routing(&mut self) {
        self.audio_system.set_tts_enabled(self.tts_enabled);
        let _ = self
            .audio_studio
            .sync_translation_workflow_running(self.translation_enabled);
        let snapshot = self.audio_studio_host_snapshot();
        match self.audio_studio.reconcile_live_routing(&snapshot) {
            Ok(actions) => self.apply_audio_studio_host_actions(actions),
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    fn configure_voicemeeter_for_graph(&mut self, graph: &AudioGraph) -> Result<(), String> {
        let snapshot = self.audio_studio_host_snapshot();
        let requested = graph.nodes.iter().find_map(|node| match &node.kind {
            AudioNodeKind::GameMicrophoneOutput {
                device_id: Some(device_id),
                voicemeeter_bus: Some(bus),
                ..
            } => Some((device_id.clone(), *bus)),
            _ => None,
        });
        let requires_voicemeeter = requested.is_some()
            || graph.nodes.iter().any(|node| {
                node.kind.selected_device().is_some_and(|selected| {
                    snapshot
                        .devices
                        .iter()
                        .any(|device| &device.id == selected && device.requires_voicemeeter())
                })
            });
        if let Some(route) = self.voicemeeter_route.take() {
            route.clear().map_err(|error| error.to_string())?;
        }
        if !requires_voicemeeter {
            self.stop_audio_studio_managed_voicemeeter()?;
            return Ok(());
        }
        let remote = self
            .voicemeeter_remote
            .as_ref()
            .ok_or_else(|| "VoiceMeeter is not installed".to_string())?;
        let status = remote.status().map_err(|error| error.to_string())?;
        if !status.running {
            let edition = match self
                .audio_studio_host_snapshot()
                .voicemeeter
                .map(|snapshot| snapshot.edition)
                .unwrap_or(StudioVoiceMeeterEdition::Standard)
            {
                StudioVoiceMeeterEdition::Standard => voicemeeter::VoiceMeeterEdition::Standard,
                StudioVoiceMeeterEdition::Banana => voicemeeter::VoiceMeeterEdition::Banana,
                StudioVoiceMeeterEdition::Potato => voicemeeter::VoiceMeeterEdition::Potato,
            };
            remote.start(edition).map_err(|error| error.to_string())?;
            self.audio_studio_started_voicemeeter = true;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if remote.status().is_ok_and(|status| status.running) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if !remote.status().is_ok_and(|status| status.running) {
                let _ = remote.shutdown();
                self.audio_studio_started_voicemeeter = false;
                return Err("VoiceMeeter did not become ready after automatic startup".into());
            }
        }
        let Some((device_id, bus)) = requested else {
            return Ok(());
        };
        let Some(strip) = snapshot
            .devices
            .iter()
            .find(|device| device.id == device_id)
            .and_then(|device| device.voicemeeter_strip_index)
        else {
            return Ok(());
        };
        let bus = match bus {
            StudioVoiceMeeterBus::B1 => voicemeeter::VoiceMeeterBus::B1,
            StudioVoiceMeeterBus::B2 => voicemeeter::VoiceMeeterBus::B2,
            StudioVoiceMeeterBus::B3 => voicemeeter::VoiceMeeterBus::B3,
        };
        self.voicemeeter_route = Some(
            remote
                .configure(strip.0, bus, true)
                .map_err(|error| error.to_string())?,
        );
        Ok(())
    }

    fn stop_audio_studio_managed_voicemeeter(&mut self) -> Result<(), String> {
        if !self.audio_studio_started_voicemeeter {
            return Ok(());
        }
        if let Some(remote) = &self.voicemeeter_remote {
            remote.shutdown().map_err(|error| error.to_string())?;
        }
        self.audio_studio_started_voicemeeter = false;
        Ok(())
    }

    fn configure_translation_input_from_audio_studio(
        &mut self,
        plan: &AudioStudioAsrPlan,
    ) -> Result<(), String> {
        self.audio_system.set_capture_effects(
            plan.microphone_effects.clone(),
            plan.system_audio_effects.clone(),
        );
        if plan.matches_current_settings(
            self.capture_source,
            &self.selected_device_id,
            &self.system_audio_input,
        ) {
            return Ok(());
        }
        self.capture_source = plan.capture_source;
        if let Some(device_id) = &plan.microphone_device_id {
            self.selected_device_id.clone_from(device_id);
        }
        if let Some(input) = &plan.system_audio_input {
            if let SystemAudioInputSelection::Endpoint { device_id } = input {
                self.selected_loopback_device_id.clone_from(device_id);
            }
            self.system_audio_input = input.clone();
        } else {
            self.system_audio_input = SystemAudioInputSelection::Endpoint {
                device_id: self.selected_loopback_device_id.clone(),
            };
        }
        self.refresh_selected_input_config();
        self.save_settings();
        self.restart_host_captures(None);
        Ok(())
    }

    fn sync_translation_input_to_audio_studio(&mut self) -> Result<(), String> {
        let input_mode = match self.capture_source {
            CaptureSource::Microphone => audio_studio::graph::AsrInputMode::Microphone,
            CaptureSource::SystemAudio => audio_studio::graph::AsrInputMode::SystemAudio,
            CaptureSource::Both => audio_studio::graph::AsrInputMode::Both,
        };
        let microphone_device_id = (!self.selected_device_id.trim().is_empty())
            .then(|| audio_studio::DeviceId::new(self.selected_device_id.clone()));
        let system_capture = match &self.system_audio_input {
            SystemAudioInputSelection::Endpoint { device_id } => SystemAudioCapture::Endpoint {
                device_id: (!device_id.trim().is_empty())
                    .then(|| audio_studio::DeviceId::new(device_id.clone())),
                capture_policy: audio_studio::SystemCapturePolicy::SuppressDuringOwnTts,
            },
            SystemAudioInputSelection::Application { application } => {
                SystemAudioCapture::Application {
                    application: Some(application.clone()),
                    resolved_process_id: None,
                }
            }
        };
        self.audio_studio
            .sync_translation_input(input_mode, microphone_device_id, system_capture)
            .map_err(|error| error.to_string())?;
        self.audio_studio
            .sync_translation_workflow_running(self.translation_enabled)
            .map_err(|error| error.to_string())
    }

    fn apply_audio_studio_host_actions(&mut self, actions: Vec<AudioStudioHostAction>) {
        for action in actions {
            match action {
                AudioStudioHostAction::DiscoverApplications => {
                    self.request_audio_application_refresh();
                }
                AudioStudioHostAction::ConfigureAsrInput { graph } => {
                    let result = compile_audio_studio_asr(&graph).and_then(|asr| {
                        let plan =
                            asr.ok_or_else(|| "The selected graph has no ASR input".to_owned())?;
                        self.configure_translation_input_from_audio_studio(&plan)
                    });
                    match result {
                        Ok(()) => self.last_error = None,
                        Err(error) => self.last_error = Some(error),
                    }
                }
                AudioStudioHostAction::ChooseMedia { graph_id, node_id } => {
                    self.choose_file(
                        file_dialog::FileDialog::new()
                            .add_filter("Audio", &["wav", "flac", "mp3", "ogg", "m4a"]),
                        move |app, path| {
                            app.audio_studio.handle_host_event(
                                AudioStudioHostEvent::MediaSelected {
                                    graph_id,
                                    node_id,
                                    source: path.to_string_lossy().into_owned(),
                                },
                            );
                        },
                    );
                }

                AudioStudioHostAction::ActivateGraph { request_id, graph } => {
                    let result = self
                        .configure_voicemeeter_for_graph(&graph)
                        .and_then(|_| compile_audio_studio_route(&graph))
                        .and_then(|execution| {
                            self.audio_system
                                .replace_audio_routes(execution.routes)
                                .map(|_| ())
                                .map_err(|error| error.to_string())?;

                            Ok(())
                        });
                    match result {
                        Ok(()) => {
                            self.last_error = None;
                            self.audio_studio
                                .handle_host_event(AudioStudioHostEvent::Activated { request_id });
                        }
                        Err(message) => {
                            if let Some(route) = self.voicemeeter_route.take() {
                                let _ = route.clear();
                            }
                            let _ = self.stop_audio_studio_managed_voicemeeter();
                            self.last_error = Some(message.clone());
                            self.audio_studio.handle_host_event(
                                AudioStudioHostEvent::ActivationFailed {
                                    request_id,
                                    message,
                                },
                            );
                        }
                    }
                }
                AudioStudioHostAction::DeactivateGraph { request_id } => {
                    let stop_result = self
                        .audio_system
                        .replace_audio_routes(Vec::new())
                        .map(|_| ())
                        .map_err(|error| error.to_string());
                    if let Some(route) = self.voicemeeter_route.take() {
                        let _ = route.clear();
                    }
                    let voicemeeter_result = self.stop_audio_studio_managed_voicemeeter();
                    match stop_result.and(voicemeeter_result) {
                        Ok(()) => self.last_error = None,
                        Err(error) => self.last_error = Some(error),
                    }
                    self.audio_studio
                        .handle_host_event(AudioStudioHostEvent::Deactivated { request_id });
                }
                AudioStudioHostAction::EnqueueTts { text, .. } => {
                    if !self.tts_enabled {
                        self.set_tts_enabled(true);
                    }
                    self.translate_text(&text, None, None);
                }
                AudioStudioHostAction::SetTranslationWorkflowEnabled(enabled) => {
                    if enabled {
                        self.start(None);
                    } else {
                        self.stop_translation();
                    }
                }
            }
        }
    }

    fn render_text_composer(&mut self, ui: &mut egui::Ui) {
        use ui::components::text_composer::{ComposerContext, TextAction};
        let capabilities = self.language_capabilities().for_text();
        let state = self.text_input_state();
        let action = self.text_composer.render(
            ui,
            "host_text_composer",
            (&mut self.source_lang, &mut self.target_lang),
            ComposerContext {
                language: self.ui_language,
                capabilities,
                preparing: state.preparing,
                input_budget: state.input_budget,
                can_copy: state.can_copy,
                recognition: state.recognition.as_ref(),
                translation_enabled: true,
                allow_direct: false,
                direct_enabled: false,
                show_languages: false,
            },
        );
        match action {
            Some(TextAction::Translate {
                text,
                source_lang,
                target_lang,
            }) => {
                self.submit_text_translation(&text, Some(source_lang), Some(target_lang), None);
            }
            Some(TextAction::ContextSettings) => self.open_context_settings(ui.ctx()),
            Some(TextAction::Copy) => self.copy_text_translation(ui.ctx()),
            Some(TextAction::DismissCopy) => self.dismiss_text_result(),
            Some(TextAction::CopyRecognition) => self.copy_recognized_text(ui.ctx()),
            Some(TextAction::CollectRecognition { enabled, text }) => {
                self.collect_recognition(enabled, text);
            }
            _ => {}
        }
    }

    fn render_audio_studio_page(&mut self, ui: &mut egui::Ui) {
        let host_audio = self.audio_studio_host_snapshot();
        let mut snapshot = self.audio_studio.snapshot(&host_audio);
        let route_levels = self.audio_system.active_audio_route_levels();
        let routed_input = |select: fn(&audio::AudioRouteLevels) -> Option<f32>| {
            route_levels.iter().filter_map(select).reduce(f32::max)
        };
        let (capture_mic_input, capture_system_input) = self.audio_system.capture_input_levels();
        let routed = route_levels.iter().copied().fold(
            audio::AudioRouteLevels::default(),
            |mut aggregate, levels| {
                aggregate.microphone = aggregate.microphone.max(levels.microphone);
                aggregate.system_loopback = aggregate.system_loopback.max(levels.system_loopback);
                aggregate.tts = aggregate.tts.max(levels.tts);
                aggregate.media = aggregate.media.max(levels.media);
                aggregate.output = aggregate.output.max(levels.output);
                aggregate
            },
        );
        snapshot.signal_levels = audio_studio::AudioStudioSignalLevels {
            microphone: routed.microphone.max(if self.translation_enabled {
                f32::from_bits(self.input_level.load(Ordering::Relaxed))
            } else {
                0.0
            }),
            system_audio: routed.system_loopback.max(if self.translation_enabled {
                f32::from_bits(self.loopback_level.load(Ordering::Relaxed))
            } else {
                0.0
            }),
            tts: routed.tts,
            media: routed.media,
            output: routed.output,
            microphone_input: routed_input(|level| level.microphone_input)
                .into_iter()
                .chain(
                    (self.translation_enabled
                        && self
                            .capture_source
                            .routes()
                            .contains(&CaptureSource::Microphone))
                    .then_some(capture_mic_input),
                )
                .reduce(f32::max),
            system_audio_input: routed_input(|level| level.system_loopback_input)
                .into_iter()
                .chain(
                    (self.translation_enabled
                        && self
                            .capture_source
                            .routes()
                            .contains(&CaptureSource::SystemAudio))
                    .then_some(capture_system_input),
                )
                .reduce(f32::max),
            tts_input: routed_input(|level| level.tts_input),
            media_input: routed_input(|level| level.media_input),
        };
        let actions = ui::pages::audio_studio::render(&snapshot, ui, self.ui_language);
        self.apply_audio_studio_ui_actions(actions);

        if self.service_config.tts_is_configured() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let mut enabled = self.tts_enabled;
                if ui
                    .add_enabled(
                        self.service_config.tts_is_configured(),
                        egui::Checkbox::new(&mut enabled, i18n::tr(self.ui_language, "TTS")),
                    )
                    .changed()
                {
                    self.set_tts_enabled(enabled);
                }
                self.render_speech_output_status(ui);
                if snapshot.selected_graph.nodes.iter().any(|node| {
                    !node.bypassed
                        && matches!(
                            node.kind,
                            AudioNodeKind::GameMicrophoneOutput {
                                follow_tts: true,
                                ..
                            }
                        )
                }) {
                    ui.weak(i18n::tr(
                        self.ui_language,
                        if self.tts_enabled {
                            "Automatic microphone: translated speech"
                        } else {
                            "Automatic microphone: original voice"
                        },
                    ));
                }
            });
        }
    }

    fn language_capabilities(&self) -> LanguageCapabilities {
        self.service_config
            .language_capabilities()
            .unwrap_or(LanguageCapabilities {
                recognition: Some(LanguageSet::EMPTY),
                translation: Some(LanguageSet::EMPTY),
            })
    }

    fn select_host_languages(&mut self) -> Option<LanguageSelection> {
        self.select_language_options(
            &self.source_lang.clone(),
            &self.target_lang.clone(),
            self.additional_target_lang.clone().as_deref(),
            self.asr_only,
        )
    }

    fn select_language_options(
        &mut self,
        source: &str,
        target: &str,
        additional_target: Option<&str>,
        asr_only: bool,
    ) -> Option<LanguageSelection> {
        match self
            .service_config
            .language_capabilities()
            .and_then(|caps| caps.select_with_options(source, target, additional_target, asr_only))
        {
            Ok(selection) => Some(selection),
            Err(error) => {
                self.last_error = Some(error.clone());
                None
            }
        }
    }

    fn start_audio_import_session(&mut self, task: TranslationTask, ctx: Option<egui::Context>) {
        use translation_service::{AudioTask, ChannelScope, TaskChannel, scoped_events};
        let owner = task.owner();
        let (path, url, recognition, options) = match task.input {
            TranslationInput::File {
                path,
                recognition,
                options,
            } => (Some(path), None, recognition, options),
            TranslationInput::OnlineAudio {
                url,
                recognition,
                options,
            } => (None, Some(url), recognition, options),
            _ => return,
        };
        let Some(plugin) = task.plugin else { return };

        let (audio_tx, audio_rx) = bounded(64);
        let mut config = self.session_config(
            task.languages,
            Some(&plugin),
            task.context,
            &recognition,
            CaptureSource::SystemAudio,
            vad_threshold_for_background_noise(recognition.background_noise),
            ctx,
        );
        config.input_sample_rate = options.output_sample_rate;
        config.input_channels = options.output_channels as u16;
        config.finish_when_audio_ends = true;
        config.workload = match options.pacing {
            media_import::AudioImportPacing::Realtime => {
                xrtranslate_protocol::InferenceWorkload::Realtime
            }
            media_import::AudioImportPacing::AsFastAsPossible => {
                xrtranslate_protocol::InferenceWorkload::Offline
            }
        };
        config.save_separated_audio = options.save_separated_audio
            && options.range_ms.is_none()
            && config.preprocessing
                == Some(xrtranslate_protocol::AudioPreprocessing::VocalSeparation);
        let scope = ChannelScope::imported_audio(owner.clone(), plugin.publish_to_host_outputs());
        scope
            .asr_only
            .store(task.languages.asr_only(), Ordering::Release);
        let session = start_session(
            audio_rx,
            scoped_events(scope.clone(), self.event_tx.clone()),
            config,
        );
        scope
            .stream_id
            .store(session.stream_id(), Ordering::Release);
        let import = if let Some(url) = url {
            media_import::import_audio_url(url, self.download_proxy_url.clone(), audio_tx, options)
        } else {
            media_import::import_audio_file(path.expect("file input has a path"), audio_tx, options)
        };
        match import {
            Ok(import) => {
                self.audio_tasks.push(AudioTask {
                    recording: None,
                    import: Some(import),
                    owner,
                    languages: task.languages,
                    paused: false,
                    routers: Vec::new(),
                    channels: vec![TaskChannel {
                        source: CaptureSource::SystemAudio,
                        scope,
                        session,
                        audio_tx: None,
                        recognition,
                        microphone_device_id: String::new(),
                        system_audio_input: self.system_audio_input.clone(),
                        capturing: false,
                    }],
                });
            }
            Err(error) => {
                scope.active.store(false, Ordering::Release);
                session.cancel();
                self.fail_task_startup(&owner, &error.to_string());
                self.last_error = Some(error.to_string());
            }
        }
    }

    fn render_plugin_page(&mut self, id: PluginId, ui: &mut egui::Ui) {
        if self.plugin_host.contains(id) {
            self.render_installed_page(ui, id);
            return;
        }
        self.navigation.open(Page::Translation);
    }

    pub fn save_settings(&self) {
        let settings = ClientSettings {
            capture_source: self.capture_source,
            selected_device_id: self.selected_device_id.clone(),
            selected_loopback_device_id: self.selected_loopback_device_id.clone(),
            background_noise: self.microphone_recognition.background_noise,
            pause_tolerance: self.microphone_recognition.pause_tolerance,
            continuous_recognition: self.microphone_recognition.continuous_recognition,
            microphone_recognition: self.microphone_recognition.clone(),
            loopback_recognition: self.loopback_recognition.clone(),
            source_lang: self.source_lang.clone(),
            target_lang: self.target_lang.clone(),
            asr_only: self.asr_only,
            history_display: self.history_display,
            save_translation_history: self.history_archive.enabled(),
            #[cfg(any(windows, target_os = "linux"))]
            quick_translation: self.quick_translate.settings.clone(),
            #[cfg(not(any(windows, target_os = "linux")))]
            quick_translation: self.quick_translation_settings.clone(),
            additional_target_lang: self.additional_target_lang.clone(),
            denoise_enabled: self.denoise_enabled,
            tts_enabled: self.tts_enabled,
            microphone_clone_state: self.microphone_clone_state.clone(),
            loopback_clone_state: self.loopback_clone_state.clone(),
            microphone_sync_enabled: self.microphone_sync_enabled,
            ui_language: self.ui_language,
            ui_theme: self.ui_theme,
            window_transparency: self.window_transparency,
            background_settings: self.background_settings.clone(),
            avatar_appearance: self.avatar_appearance.clone(),
            first_run: self.first_run,
            model_defaults_initialized: self.model_defaults_initialized,
            onboarding_languages: self.onboarding_languages.clone(),
            onboarding_target_lang: self.onboarding_target_lang.clone(),
            server_url: self.server_url.clone(),
            download_proxy_url: self.download_proxy_url.clone(),
            download_use_mirror: self.download_use_mirror,
            update_channel: self.update_channel,
            active_page: self.navigation.page,
            sidebar_collapsed: self.navigation.collapsed,
            usage_guidelines_accepted: self.usage_guidelines_accepted,
            floating_subtitles_enabled: self.floating_subtitles_enabled,
            floating_opacity: self.floating_opacity,
            floating_subtitles_max_count: self.floating_subtitles_max_count,
            floating_subtitles_font_size: self.floating_subtitles_font_size,
            #[cfg(any(windows, target_os = "linux"))]
            ocr_always_show: self.screen_text.always_show,
            #[cfg(not(any(windows, target_os = "linux")))]
            ocr_always_show: false,
            preferred_gpu: self.preferred_gpu.clone(),
            prompt_library: self.prompt_library.clone(),
        };
        self.settings_persistence
            .schedule(self.project_root(), settings);
    }

    pub fn set_preferred_gpu(&mut self, gpu_name: &str) {
        #[cfg(any(windows, target_os = "linux"))]
        self.stop_ocr();
        let name = gpu_name.trim();
        let value = if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        };
        self.preferred_gpu = value.clone();
        self.service_config.set_preferred_gpu(value.as_deref());
        let _ = self.service_config.save_onboarding_configuration();
        self.save_settings();
        let project_root = self.project_root();
        let requirements = self.runtime_requirements();
        let _ = self
            .runtime_installer
            .prepare_for(project_root, requirements);
        #[cfg(any(windows, target_os = "linux"))]
        self.refresh_ocr();
    }

    pub fn finish_onboarding(&mut self) {
        if self.service_config.has_unsaved_changes() {
            use service_config::OnboardingSaveOutcome;

            match self.service_config.save_onboarding_configuration() {
                Ok(OnboardingSaveOutcome::Saved { resolved_error }) => {
                    if resolved_error.as_ref() == self.last_error.as_ref() {
                        self.last_error = None;
                    }
                }
                Ok(OnboardingSaveOutcome::IncompleteRemoteProvider) => {
                    self.onboarding_page = onboarding::STEP_ASR;
                    return;
                }
                Err(error) => {
                    self.last_error = Some(error);
                    self.onboarding_page = onboarding::STEP_ASR;
                    return;
                }
            }
        }
        if onboarding::has_unmet_prerequisites(
            &self.project_root(),
            &self.service_config,
            &self.backend_manager,
            &self.model_task_manager,
            &self.runtime_installer,
        ) {
            return;
        }
        if self.service_config.tts_is_configured() && !self.usage_guidelines_accepted {
            return;
        }
        // Setup can replace providers and the process-wide ONNX core. Retire
        // existing consumers so the next lazy backend start reads the new plan.
        self.stop();
        self.backend_manager.invalidate_runtime();
        self.first_run = false;
        self.save_settings();
        #[cfg(any(windows, target_os = "linux"))]
        self.refresh_ocr();
    }

    pub fn set_ui_language(&mut self, language: UiLanguage) {
        self.ui_language = language;
        let region = ClientSettings::mirror_region_for(language);
        self.model_task_manager.set_mirror_region(region);
        self.runtime_installer.set_mirror_region(region);
        if self.download_use_mirror.is_none() {
            let effective = ClientSettings::effective_download_use_mirror_for(None, language);
            let root = self.project_root();
            let _ = self
                .model_task_manager
                .switch_download_source(root.clone(), effective);
            let _ = self
                .runtime_installer
                .switch_download_source(root, effective);
        }
        self.save_settings();
    }

    pub fn set_download_use_mirror(&mut self, use_mirror: bool) {
        self.download_use_mirror = Some(use_mirror);
        let region = ClientSettings::mirror_region_for(self.ui_language);
        self.model_task_manager.set_mirror_region(region);
        self.runtime_installer.set_mirror_region(region);
        let root = self.project_root();
        if let Err(error) = self
            .model_task_manager
            .switch_download_source(root.clone(), use_mirror)
        {
            self.last_error = Some(error);
        }
        if let Err(error) = self
            .runtime_installer
            .switch_download_source(root, use_mirror)
        {
            self.last_error = Some(error);
        }
        self.save_settings();
    }

    pub fn set_ui_theme(&mut self, theme: ui::theme::UiTheme) {
        #[cfg(target_os = "android")]
        if theme.variant == ui::theme::ThemeVariant::HandDrawn
            && let Err(error) = ui::pages::prompt_studio::unlock_editor(&self.project_root())
        {
            log::warn!("Could not unlock prompt editor: {error}");
        }
        self.ui_theme = theme;
        self.save_settings();
    }

    fn choose_background_image(&mut self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        self.choose_file(
            file_dialog::FileDialog::new()
                .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"]),
            move |app, path| {
                let root = app.project_root();
                app.background_image.request_import(path, root, &ctx);
            },
        );
    }

    fn set_background_opacity(&mut self, opacity: f32) {
        let previous = self.background_settings.opacity;
        self.background_settings.opacity = opacity;
        self.background_settings.normalize();
        if self.background_settings.opacity != previous {
            self.save_settings();
        }
    }

    fn reset_background(&mut self) {
        self.background_image.reset();
        self.background_settings = ui::background::BackgroundSettings::default();
        self.save_settings();
    }

    fn poll_background_image(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.background_image.poll(ctx) {
            match result {
                Ok(path) => {
                    if self.background_settings.image_path.as_ref() != Some(&path) {
                        self.background_settings.image_path = Some(path);
                        self.save_settings();
                    }
                }
                Err(error) => self.notify_error("Could not load the background image.", error),
            }
        }
        self.background_image
            .ensure_loaded(&self.background_settings, ctx);
    }

    pub fn app_update_state(&self) -> &app_update::AppUpdateState {
        self.app_update_manager.state()
    }

    pub fn check_for_updates(&mut self) {
        if let Err(error) = self.app_update_manager.check() {
            self.notify_error("Could not check for updates. Try again later.", error);
        }
    }

    fn notify_error(&self, message: &'static str, details: impl Into<String>) {
        self.notifications
            .error(crate::i18n::tr(self.ui_language, message), details);
    }

    fn poll_app_update(&mut self) {
        let was_checking = matches!(
            self.app_update_manager.state(),
            app_update::AppUpdateState::Checking
        );
        let was_downloading = matches!(
            self.app_update_manager.state(),
            app_update::AppUpdateState::Downloading { .. }
        );
        let was_failed = matches!(
            self.app_update_manager.state(),
            app_update::AppUpdateState::Failed(_)
        );
        self.app_update_manager.poll();
        if !was_failed
            && let app_update::AppUpdateState::Failed(error) = self.app_update_manager.state()
        {
            if was_downloading {
                // Report download failure inside the same update dialog.
                self.update_dialog_open = true;
            } else if was_checking {
                self.notify_error(
                    "Could not check for updates. Try again later.",
                    error.clone(),
                );
            } else {
                self.update_dialog_open = true;
            }
        }
    }

    pub fn set_download_proxy_url(&mut self, proxy_url: String) {
        self.download_proxy_url = proxy_url.trim().to_owned();
        self.model_task_manager
            .set_proxy_url(&self.download_proxy_url);
        self.runtime_installer
            .set_proxy_url(&self.download_proxy_url);
        self.app_update_manager
            .set_proxy_url(&self.download_proxy_url);
        self.save_settings();
    }

    pub fn set_update_channel(&mut self, channel: client_settings::UpdateChannel) {
        self.update_channel = channel;
        self.app_update_manager.set_channel(channel);
        self.save_settings();
        self.check_for_updates();
    }

    fn show_available_update(&mut self) {
        if self.modal_dialog.open {
            return;
        }
        let app_update::AppUpdateState::Available(info) = self.app_update_manager.state() else {
            return;
        };
        if self.notified_update_version.as_deref() == Some(&info.version) {
            return;
        }
        self.notified_update_version = Some(info.version.clone());
        self.update_dialog_open = true;
    }

    fn show_ready_update(&mut self) {
        if self.modal_dialog.open {
            return;
        }
        let app_update::AppUpdateState::Ready(info) = self.app_update_manager.state() else {
            return;
        };
        if self.notified_ready_update_version.as_deref() == Some(&info.version) {
            return;
        }
        self.notified_ready_update_version = Some(info.version.clone());
        self.update_dialog_open = true;
    }

    pub fn download_update(&mut self) {
        if let Err(error) = self.app_update_manager.download(self.project_root()) {
            self.notify_error("Could not complete the update. Please try again.", error);
        }
    }

    #[cfg(not(target_os = "android"))]
    fn restart(&mut self, ctx: &egui::Context) {
        self.save_settings();
        self.settings_persistence.flush();
        *self.restart_requested.lock().unwrap() = Some(RestartRequest::Application);
        #[cfg(windows)]
        if let Some(tray) = &mut self.tray {
            tray.exit(ctx);
            return;
        }
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    #[cfg(target_os = "android")]
    pub fn install_update_and_restart(&mut self) {
        if let Err(error) = self.app_update_manager.begin_install() {
            self.notify_error("Could not complete the update. Please try again.", error);
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn install_update_and_restart(&mut self) {
        let install = match self.app_update_manager.begin_install() {
            Ok(install) => install,
            Err(error) => {
                self.notify_error("Could not complete the update. Please try again.", error);
                return;
            }
        };
        let _ = self.save_settings();
        self.stop();
        self.backend_start_deadline = None;
        self.cancel_text_tasks(None);
        self.backend_manager.invalidate_runtime();
        if let Ok(mut overlay) = self.overlay_manager.lock() {
            overlay.stop();
        }
        match app_update::spawn_updater(install) {
            Ok(()) => std::process::exit(0),
            Err(error) => self.last_error = Some(error),
        }
    }

    fn set_connection_status(&mut self, status: impl Into<String>) {
        let status = status.into();
        self.connection_status.clone_from(&status);
        if let Ok(mut state) = self.shared_session_state.lock() {
            state.connection_status = status;
        }
    }

    fn set_startup_error(&mut self, status: &str, error: String) {
        self.notifications.error("", &error);
        self.companion_inbox
            .observe_error("application", Some(&error));
        let pending = std::mem::take(&mut self.pending_translations);
        for task in pending {
            self.fail_task_startup(&task.owner(), &error);
        }
        self.backend_start_deadline = None;
        self.set_connection_status(status);
        self.last_error = Some(error);
        self.release_unused_inputs();
    }

    pub fn start(&mut self, ctx: Option<egui::Context>) {
        if self.translation_enabled {
            return;
        }
        self.enable_translation_service();
        self.microphone_silence.reset();
        let sources = self.capture_source.routes();
        if sources.contains(&CaptureSource::Microphone) {
            self.set_microphone_enabled(true, ctx.clone());
        }
        if sources.contains(&CaptureSource::SystemAudio) && AudioSystem::supports_system_audio() {
            self.set_system_audio_enabled(true, ctx);
        }
    }

    fn enable_translation_service(&mut self) {
        if !self.enable_translation_processing() {
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if self.screen_text.enabled {
            self.refresh_ocr();
        }
    }

    /// Enable shared result delivery without activating unrelated inputs.
    fn enable_translation_processing(&mut self) -> bool {
        if self.translation_enabled {
            return false;
        }
        self.translation_enabled = true;
        if let Ok(mut state) = self.shared_session_state.lock() {
            state.translation_enabled = true;
        }
        self.set_connection_status("Ready");
        true
    }

    fn host_channels(&self) -> impl Iterator<Item = &translation_service::TaskChannel> {
        self.audio_tasks
            .iter()
            .filter(|task| task.owner.is_host())
            .flat_map(|task| &task.channels)
    }

    fn host_input_active(&self, source: CaptureSource) -> bool {
        self.host_channels().any(|channel| {
            channel.source == source && channel.audio_tx.is_some() && channel.scope.accepts_events()
        }) || self.pending_translations.iter().any(|task| {
            task.plugin.is_none()
                && task
                    .input
                    .live_source()
                    .is_some_and(|input| input.routes().contains(&source))
        })
    }

    fn live_input_requested(&self, source: CaptureSource, include_paused: bool) -> bool {
        self.audio_tasks.iter().any(|task| {
            (include_paused || !task.paused)
                && task.channels.iter().any(|channel| {
                    channel.source == source
                        && channel.audio_tx.is_some()
                        && channel.scope.accepts_events()
                })
        }) || self.pending_translations.iter().any(|task| {
            task.input
                .live_source()
                .is_some_and(|input| input.routes().contains(&source))
        })
    }

    fn input_control_visible(&self, source: CaptureSource, show_selected: bool) -> bool {
        if source == CaptureSource::SystemAudio && !AudioSystem::supports_system_audio() {
            return false;
        }
        #[cfg(any(windows, target_os = "linux"))]
        let ocr_enabled = self.screen_text.enabled;
        #[cfg(not(any(windows, target_os = "linux")))]
        let ocr_enabled = false;
        let has_work = ocr_enabled
            || !self.audio_tasks.is_empty()
            || !self.pending_translations.is_empty()
            || self.text_translation.busy();
        self.live_input_requested(source, true)
            || ((show_selected || !has_work) && self.capture_source.routes().contains(&source))
    }

    fn input_enabled(&self, source: CaptureSource) -> bool {
        match source {
            CaptureSource::Microphone => self.microphone_enabled,
            CaptureSource::SystemAudio => self.system_audio_enabled,
            CaptureSource::Both => unreachable!("Input controls use individual sources"),
        }
    }

    fn input_enabled_mut(&mut self, source: CaptureSource) -> &mut bool {
        match source {
            CaptureSource::Microphone => &mut self.microphone_enabled,
            CaptureSource::SystemAudio => &mut self.system_audio_enabled,
            CaptureSource::Both => unreachable!("Input controls use individual sources"),
        }
    }

    fn input_capturing(&self, source: CaptureSource) -> bool {
        self.audio_tasks
            .iter()
            .flat_map(|task| &task.channels)
            .any(|channel| channel.source == source && channel.capturing)
    }

    fn start_host_input(&mut self, source: CaptureSource, ctx: Option<egui::Context>) {
        if self.host_input_active(source) {
            return;
        }
        let Some(languages) = self.select_host_languages() else {
            return;
        };
        self.active_languages = Some(languages);
        self.start_translation_task(
            TranslationTask {
                languages,
                plugin: None,
                context: TaskContext::conversation(translation_service::host_conversation_id()),
                text_workload: None,
                input: TranslationInput::Live(source),
                profiles: Vec::new(),
            },
            ctx,
        );
    }

    fn set_microphone_enabled(&mut self, enabled: bool, ctx: Option<egui::Context>) {
        #[cfg(target_os = "android")]
        {
            if !enabled {
                android::cancel_microphone_request();
            }
            if enabled && !android::microphone_allowed() {
                if let Err(error) = android::request_microphone(true) {
                    self.last_error = Some(error);
                }
                return;
            }
        }
        self.set_microphone_input(enabled, ctx, true, Self::start_task_capture);
        self.sync_game_microphone(enabled);
    }

    fn set_microphone_input(
        &mut self,
        enabled: bool,
        ctx: Option<egui::Context>,
        start_host_if_idle: bool,
        capture: impl FnMut(&mut Self, &translation_service::TaskChannel) -> Result<(), String>,
    ) {
        self.set_live_input(
            CaptureSource::Microphone,
            enabled,
            ctx,
            start_host_if_idle,
            capture,
        );
    }

    fn set_live_input(
        &mut self,
        source: CaptureSource,
        enabled: bool,
        ctx: Option<egui::Context>,
        start_host_if_idle: bool,
        mut capture: impl FnMut(&mut Self, &translation_service::TaskChannel) -> Result<(), String>,
    ) {
        self.runtime_lifecycle.cancel_source(source);
        if self.input_enabled(source) == enabled {
            return;
        }
        *self.input_enabled_mut(source) = enabled;
        if enabled {
            self.enable_translation_service();
        }
        let demand = self.live_input_requested(source, true);
        let active_demand = self.live_input_requested(source, false);
        let mut tasks = std::mem::take(&mut self.audio_tasks);
        for task in &mut tasks {
            if !task.is_live() {
                continue;
            }
            for channel in &mut task.channels {
                if channel.source != source {
                    continue;
                }
                if !enabled {
                    self.audio_system.stop_capture_group(channel.scope.id());
                    channel.capturing = false;
                    channel.session.pause();
                } else if !task.paused && !channel.capturing {
                    match capture(self, channel) {
                        Ok(()) => {
                            channel.capturing = true;
                            channel.session.resume();
                        }
                        Err(error) => self.last_error = Some(error),
                    }
                }
            }
        }
        self.audio_tasks = tasks;
        if enabled && !demand && start_host_if_idle {
            self.start_host_input(source, ctx);
        }
        if enabled
            && active_demand
            && !self.input_capturing(source)
            && !self.pending_translations.iter().any(|task| {
                task.input
                    .live_source()
                    .is_some_and(|input| input.routes().contains(&source))
            })
        {
            *self.input_enabled_mut(source) = false;
        }
        if !enabled {
            self.reset_input_level(source);
        }
        let next_source = match (self.microphone_enabled, self.system_audio_enabled) {
            (true, true) => Some(CaptureSource::Both),
            (true, false) => Some(CaptureSource::Microphone),
            (false, true) => Some(CaptureSource::SystemAudio),
            (false, false) => None,
        };
        if let Some(next_source) = next_source
            && next_source != self.capture_source
        {
            let previous = self.capture_source;
            self.capture_source = next_source;
            self.switch_capture_source(previous);
        }
    }

    fn set_system_audio_enabled(&mut self, enabled: bool, ctx: Option<egui::Context>) {
        self.set_live_input(
            CaptureSource::SystemAudio,
            enabled,
            ctx,
            true,
            Self::start_task_capture,
        );
    }

    fn cancel_text_tasks(&mut self, owner: Option<&TranslationSessionOwner>) {
        if let Ok(mut state) = self.shared_session_state.lock() {
            for scope in self
                .text_translation
                .scopes()
                .filter(|scope| owner.is_none_or(|owner| &scope.owner == owner))
            {
                scope.cancel(&self.session_event_subscribers);
                state.retire_stream(scope.id());
                publish_host_output(
                    &self.host_output_subscribers,
                    HostOutputEvent::StreamCancelled(scope.id()),
                );
            }
        }
        if let Some(owner) = owner {
            self.text_translation.cancel_owner(owner);
        } else {
            self.text_translation.reset();
        }
    }

    fn cancel_pending_tasks(&mut self, owner: Option<&TranslationSessionOwner>) {
        self.pending_translations.retain(|task| {
            let task_owner = task.owner();
            if owner.is_some_and(|owner| *owner != task_owner) {
                return true;
            }
            translation_service::publish_result(
                &task_owner,
                &TranslationEvent::Finished {
                    stream_id: 0,
                    outcome: TranslationOutcome::Cancelled,
                },
                &self.session_event_subscribers,
            );
            false
        });
    }

    fn stop_task_owner(&mut self, owner: &TranslationSessionOwner) {
        self.mark_live_terminal(owner, LiveState::Stopped);
        self.cancel_text_tasks(Some(owner));
        self.cancel_pending_tasks(Some(owner));
        let mut kept = Vec::new();
        let mut stopped = Vec::new();
        for task in self.audio_tasks.drain(..) {
            if task.owner == *owner {
                stopped.push(task);
            } else {
                kept.push(task);
            }
        }
        self.audio_tasks = kept;
        if let Ok(mut state) = self.shared_session_state.lock() {
            for task in &stopped {
                for channel in &task.channels {
                    channel.scope.cancel(&self.session_event_subscribers);
                    publish_host_output(
                        &self.host_output_subscribers,
                        HostOutputEvent::StreamCancelled(channel.scope.id()),
                    );
                    state.retire_stream(channel.session.stream_id());
                }
            }
        }
        for task in stopped {
            for channel in &task.channels {
                self.finish_caption_stream(channel.session.stream_id());
                self.audio_system.stop_capture_group(channel.scope.id());
            }
            self.retire_audio_task(task);
        }
        if !self
            .live_sessions
            .iter()
            .any(|session| &session.owner == owner)
        {
            self.exclusive_live_inputs
                .retain(|(lease_owner, _)| lease_owner != owner);
        }
        self.release_unused_inputs();
    }

    fn finish_caption_stream(&self, stream: u64) {
        let event = HostOutputEvent::StreamEnded(stream);
        publish_host_output(&self.host_output_subscribers, event);
    }

    fn release_unused_inputs(&mut self) {
        for source in CaptureSource::Both.routes() {
            if !self.live_input_requested(*source, false) {
                *self.input_enabled_mut(*source) = false;
                self.reset_input_level(*source);
            }
        }
    }

    fn poll_translation_tasks(&mut self) {
        let mut capture_failures = Vec::new();
        let mut disconnected_channels = Vec::new();
        for task in &self.audio_tasks {
            for channel in &task.channels {
                if !channel.capturing || !channel.scope.accepts_events() {
                    continue;
                }
                match self.audio_system.capture_group_issue(channel.scope.id()) {
                    Some(audio::CaptureIssue::Failed(error)) => {
                        capture_failures.push((Arc::clone(&channel.scope), error));
                    }
                    Some(audio::CaptureIssue::Disconnected) => {
                        disconnected_channels.push((channel.scope.id(), channel.source));
                    }
                    None => {}
                }
            }
        }
        if !disconnected_channels.is_empty() {
            for (group_id, source) in &disconnected_channels {
                self.audio_system.stop_capture_group(*group_id);
                self.reset_input_level(*source);
            }
            let mut host_input_disconnected = false;
            for task in &mut self.audio_tasks {
                for channel in &mut task.channels {
                    if disconnected_channels
                        .iter()
                        .any(|(id, _)| *id == channel.scope.id())
                    {
                        channel.capturing = false;
                        if task.owner.is_host() {
                            host_input_disconnected = true;
                            channel.session.pause();
                        } else {
                            channel.audio_tx.take();
                            channel.session.disconnect();
                        }
                    }
                }
            }
            for (_, source) in &disconnected_channels {
                if !self.input_capturing(*source) {
                    *self.input_enabled_mut(*source) = false;
                    if *source == CaptureSource::Microphone {
                        self.sync_game_microphone(false);
                    }
                }
            }
            self.request_audio_device_refresh();
            self.request_audio_application_refresh();
            #[cfg(any(windows, target_os = "linux"))]
            let ocr_active = self.screen_text.enabled;
            #[cfg(not(any(windows, target_os = "linux")))]
            let ocr_active = false;
            let other_work = ocr_active
                || self.text_translation.busy()
                || !self.pending_translations.is_empty()
                || self.audio_tasks.iter().any(|task| {
                    !task.owner.is_host()
                        || !task.is_live()
                        || task.channels.iter().any(|channel| channel.capturing)
                });
            if host_input_disconnected && self.runtime_lifecycle.in_resume_grace() {
                let mut sources = Vec::new();
                for (_, source) in &disconnected_channels {
                    if !sources.contains(source) {
                        sources.push(*source);
                    }
                }
                let _ = self.runtime_lifecycle.schedule_recovery(sources, true, None);
            } else if host_input_disconnected && !other_work {
                self.stop_translation();
                return;
            }
        }
        if !capture_failures.is_empty() {
            // Serialize failure with the event pump so late backend results
            // cannot revive a channel after its physical input has failed.
            if let Ok(mut state) = self.shared_session_state.lock() {
                for (scope, error) in capture_failures {
                    if scope.accepts_events() {
                        scope.publish(
                            &SessionEvent::Error(error.clone()),
                            &self.session_event_subscribers,
                        );
                        if scope.publish_to_host_outputs {
                            state.record_error(error);
                        }
                    }
                }
            }
        }
        let mut kept = Vec::new();
        let mut ended = Vec::new();
        for task in self.audio_tasks.drain(..) {
            if task.done()
                || task
                    .channels
                    .iter()
                    .any(|channel| channel.scope.failed.load(Ordering::Acquire))
            {
                ended.push(task);
            } else {
                kept.push(task);
            }
        }
        self.audio_tasks = kept;
        let mut recovered_host_sources = Vec::new();
        let in_resume_grace = self.runtime_lifecycle.in_resume_grace();
        let local_backend_down = !ended.is_empty()
            && self.translation_enabled
            && backend::is_local_server(&self.server_url)
            && !self.backend_manager.is_inference_running(&self.server_url);
        for task in ended {
            let failed = task
                .channels
                .iter()
                .any(|channel| channel.scope.failed.load(Ordering::Acquire));
            let was_connected = task
                .channels
                .iter()
                .any(|channel| channel.scope.ready.load(Ordering::Acquire));
            let recoverable_host_live = self.translation_enabled
                && task.is_live()
                && task.owner.is_host()
                && task.recording.is_none()
                && (in_resume_grace || local_backend_down || was_connected);
            if recoverable_host_live {
                for channel in &task.channels {
                    if (channel.capturing || self.input_enabled(channel.source))
                        && !recovered_host_sources.contains(&channel.source)
                    {
                        recovered_host_sources.push(channel.source);
                    }
                }
            }
            let exclusive = self.live_task_ended(&task.owner, failed);

            if let Ok(mut state) = self.shared_session_state.lock() {
                task.invalidate();
                for channel in &task.channels {
                    if failed || exclusive {
                        publish_host_output(
                            &self.host_output_subscribers,
                            HostOutputEvent::StreamCancelled(channel.scope.id()),
                        );
                    }
                    state.retire_stream(channel.session.stream_id());
                }
            }
            for channel in &task.channels {
                self.audio_system.stop_capture_group(channel.scope.id());
            }
            if failed || exclusive {
                self.retire_audio_task(task);
            } else {
                self.exclusive_live_inputs
                    .retain(|(owner, _)| owner != &task.owner);
                task.retire();
            }
        }
        self.release_unused_inputs();
        self.poll_live_sessions();
        let deferred_error = self
            .shared_session_state
            .lock()
            .ok()
            .and_then(|mut state| state.deferred_transport_error.take());
        let scheduled_recovery = !recovered_host_sources.is_empty()
            && self.runtime_lifecycle.schedule_recovery(
                recovered_host_sources,
                in_resume_grace,
                deferred_error.clone(),
            );
        if !scheduled_recovery && let Some(error) = deferred_error {
            if let Ok(mut state) = self.shared_session_state.lock() {
                state.record_error(error.clone());
                state.connection_status = "Connection error".into();
            }
            self.last_error = Some(error.clone());
            self.notifications.error("", error);
            if self.translation_enabled && self.audio_tasks.is_empty() {
                self.stop_translation();
            }
        }
        if !self.translation_enabled {
            self.set_connection_status("Stopped");
        } else if self.runtime_lifecycle.has_pending_recovery() {
            self.set_connection_status("Connecting…");
        } else if self.backend_start_deadline.is_none()
            && !(self.audio_tasks.is_empty()
                && (self.connection_status.contains("failed")
                    || self.connection_status.contains("timed out")))
        {
            let status = if self.input_capturing(CaptureSource::Microphone)
                || self.input_capturing(CaptureSource::SystemAudio)
            {
                if self
                    .audio_tasks
                    .iter()
                    .flat_map(|task| &task.channels)
                    .any(|channel| channel.capturing && channel.scope.ready.load(Ordering::Acquire))
                {
                    "Connected - listening"
                } else {
                    "Connecting…"
                }
            } else if self.audio_tasks.iter().any(|task| !task.is_live()) {
                "Processing imported audio"
            } else if self.text_translation.busy() {
                "Translating…"
            } else if self
                .audio_tasks
                .iter()
                .any(|task| !task.paused && task.is_live())
            {
                if self.live_input_requested(CaptureSource::Microphone, false) {
                    "Waiting for microphone"
                } else {
                    "Waiting for audio"
                }
            } else {
                "Ready"
            };
            self.set_connection_status(status);
        }
    }

    fn start_translation_task(
        &mut self,
        mut task: TranslationTask,
        ctx: Option<egui::Context>,
    ) -> bool {
        let owner = task.owner();
        if matches!(task.input, TranslationInput::Text(_)) {
            self.enable_translation_service();
            return match self.text_translation.submit(task) {
                Ok(()) => true,
                Err(error) => {
                    self.fail_task_startup(&owner, &error);
                    self.last_error = Some(error);
                    false
                }
            };
        }
        if self.audio_tasks.iter().any(|active| active.owner == owner)
            || self
                .pending_translations
                .iter()
                .any(|pending| pending.owner() == owner)
        {
            return false;
        }
        if let Some(source) = task.input.live_source()
            && source.routes().contains(&CaptureSource::SystemAudio)
            && !AudioSystem::supports_system_audio()
        {
            let error = "System audio capture is unavailable on this platform. Choose microphone input or import an audio file.";
            self.fail_task_startup(&owner, error);
            self.last_error = Some(error.into());
            return false;
        }
        let exclusive = matches!(task.input, TranslationInput::ExclusiveLive(_));
        if let Some(source) = task.input.live_source() {
            let overlaps_lease = self
                .exclusive_live_inputs
                .iter()
                .any(|(lease_owner, input)| {
                    lease_owner != &owner
                        && input
                            .routes()
                            .iter()
                            .any(|route| source.routes().contains(route))
                });
            let overlaps_task = exclusive
                && (self.audio_tasks.iter().any(|active| {
                    active.owner != owner
                        && active.channels.iter().any(|channel| {
                            channel.audio_tx.is_some() && source.routes().contains(&channel.source)
                        })
                }) || self.pending_translations.iter().any(|pending| {
                    pending.owner() != owner
                        && pending.input.live_source().is_some_and(|input| {
                            input
                                .routes()
                                .iter()
                                .any(|route| source.routes().contains(route))
                        })
                }));
            if overlaps_lease || overlaps_task {
                let error = "This audio input is already owned by another live translation task. Stop that task before starting this one.";
                self.fail_task_startup(&owner, error);
                self.last_error = Some(error.into());
                return false;
            }
            if exclusive {
                self.exclusive_live_inputs.push((owner.clone(), source));
                self.enable_translation_processing();
                for source in source.routes() {
                    *self.input_enabled_mut(*source) = true;
                }
            } else {
                self.enable_translation_service();
                for source in source.routes() {
                    self.set_live_input(
                        *source,
                        true,
                        ctx.clone(),
                        false,
                        Self::start_task_capture,
                    );
                }
            }
            if task.profiles.is_empty() {
                task.profiles = source
                    .routes()
                    .iter()
                    .map(|source| (*source, self.recognition_settings(*source).clone()))
                    .collect();
            }
        } else {
            self.enable_translation_service();
        }
        if self.backend_start_deadline.is_some() {
            self.pending_translations.push(task);
            return true;
        }
        match self.backend_manager.prepare(&self.server_url) {
            Ok(backend::BackendStart::Ready) => self.start_prepared_task(task, ctx),
            Ok(backend::BackendStart::Starting(stage)) => {
                self.pending_translations.push(task);
                self.backend_start_deadline =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(180));
                self.set_connection_status(stage.message());
            }
            Err(error) => {
                self.fail_task_startup(&owner, &error);
                self.last_error = Some(error);
                self.release_unused_inputs();
                return false;
            }
        }
        true
    }

    fn fail_task_startup(&mut self, owner: &TranslationSessionOwner, error: &str) {
        self.mark_live_terminal(owner, LiveState::Failed(error.to_owned()));
        self.notifications.error("", error);
        self.companion_inbox
            .observe_error("application", Some(error));
        translation_service::publish_result(
            owner,
            &TranslationEvent::Finished {
                stream_id: 0,
                outcome: TranslationOutcome::Failed(error.to_owned()),
            },
            &self.session_event_subscribers,
        );
    }

    fn start_prepared_task(&mut self, task: TranslationTask, ctx: Option<egui::Context>) {
        if !self.translation_enabled {
            return;
        }
        let (source, target) = task.languages.wire();
        if self
            .select_language_options(
                &source,
                &target,
                task.languages
                    .additional_target()
                    .map(|language| language.code()),
                task.languages.asr_only(),
            )
            .is_none()
        {
            self.fail_task_startup(&task.owner(), &self.last_error.clone().unwrap_or_default());
            return;
        }
        match task.input {
            TranslationInput::Text(_) => {
                self.start_translation_task(task, ctx);
            }
            TranslationInput::Live(_) | TranslationInput::ExclusiveLive(_) => {
                self.start_session(task, ctx)
            }
            TranslationInput::File { .. } | TranslationInput::OnlineAudio { .. } => {
                self.start_audio_import_session(task, ctx)
            }
        }
    }

    fn start_session(&mut self, task: TranslationTask, ctx: Option<egui::Context>) {
        use translation_service::{AudioTask, ChannelScope, TaskChannel, scoped_events};
        let Some(source) = task.input.live_source() else {
            return;
        };
        let owner = task.owner();
        let recording = match task
            .plugin
            .as_ref()
            .and_then(|binding| binding.recording_directory.clone())
        {
            Some(directory) => match xrtranslate_client_core::recording::Recording::start(
                xrtranslate_client_core::recording::RecordingConfig::new(directory),
            ) {
                Ok(recording) => Some(recording),
                Err(error) => {
                    self.fail_task_startup(&owner, &error.to_string());
                    return;
                }
            },
            None => None,
        };
        let recording_sink = recording.as_ref().map(|recording| recording.sink());
        let mut active = AudioTask {
            recording,
            import: None,
            owner: owner.clone(),
            languages: task.languages,
            channels: Vec::new(),
            paused: false,
            routers: Vec::new(),
        };
        for source in source.routes() {
            let recognition = task
                .profiles
                .iter()
                .find(|(profile, _)| profile == source)
                .map(|(_, settings)| settings.clone())
                .unwrap_or_else(|| self.recognition_settings(*source).clone());
            let config = self.session_config(
                task.languages,
                task.plugin.as_ref(),
                task.context.clone(),
                &recognition,
                *source,
                vad_threshold_for_background_noise(recognition.background_noise),
                ctx.clone(),
            );
            let (tx, rx) = bounded(LIVE_AUDIO_QUEUE_CAPACITY);
            let capture_tx = if let Some(sink) = recording_sink.clone() {
                let (capture, worker) = spawn_recording_audio_router(tx, sink, *source);
                active.routers.push(worker);
                capture
            } else {
                tx
            };
            let scope = ChannelScope::live(owner.clone(), config.publish_to_host_outputs);
            scope
                .asr_only
                .store(task.languages.asr_only(), Ordering::Release);
            let session = start_session(
                rx,
                scoped_events(scope.clone(), self.event_tx.clone()),
                config,
            );
            scope
                .stream_id
                .store(session.stream_id(), Ordering::Release);
            if task.plugin.as_ref().is_none_or(|binding| binding.host_tts) {
                session.set_tts_enabled(self.tts_enabled);
            }
            active.channels.push(TaskChannel {
                source: *source,
                scope,
                session,
                audio_tx: Some(capture_tx),
                recognition,
                microphone_device_id: self.selected_device_id.clone(),
                system_audio_input: self.system_audio_input.clone(),
                capturing: false,
            });
        }

        for channel in &mut active.channels {
            if !self.input_enabled(channel.source) {
                channel.session.pause();
                continue;
            }
            if let Err(error) = self.start_task_capture(channel) {
                self.fail_task_startup(&owner, &error);
                self.last_error = Some(error);
                for channel in &active.channels {
                    self.audio_system.stop_capture_group(channel.scope.id());
                }
                if let Ok(mut state) = self.shared_session_state.lock() {
                    active.invalidate();
                    for channel in &active.channels {
                        publish_host_output(
                            &self.host_output_subscribers,
                            HostOutputEvent::StreamCancelled(channel.scope.id()),
                        );
                        state.retire_stream(channel.scope.id());
                    }
                }
                self.retire_audio_task(active);

                self.release_unused_inputs();
                return;
            }
            channel.capturing = true;
        }
        self.audio_tasks.push(active);
    }

    fn poll_backend_startup(&mut self, ctx: Option<eframe::egui::Context>) {
        let Some(deadline) = self.backend_start_deadline else {
            return;
        };
        match self.backend_manager.status(&self.server_url) {
            backend::BackendStatus::Ready => {
                self.backend_start_deadline = None;
                for task in std::mem::take(&mut self.pending_translations) {
                    self.start_prepared_task(task, ctx.clone());
                }
            }
            backend::BackendStatus::Starting(stage) if std::time::Instant::now() < deadline => {
                self.set_connection_status(stage.message());
            }
            backend::BackendStatus::Starting(_) => {
                self.backend_start_deadline = None;
                self.cancel_text_tasks(None);
                self.backend_manager.shutdown();
                self.set_startup_error(
                    "Startup timed out",
                    "Local services did not become ready within 180 seconds".into(),
                );
            }
            backend::BackendStatus::Failed(error) => {
                self.backend_start_deadline = None;
                self.set_startup_error("Startup failed", error.clone());
            }
        }
    }

    fn refresh_selected_input_config(&mut self) {
        let result = match self.capture_source {
            CaptureSource::Microphone => self.audio_system.input_config(&self.selected_device_id),
            CaptureSource::SystemAudio => match &self.system_audio_input {
                SystemAudioInputSelection::Application { application } => {
                    if self
                        .audio_applications
                        .iter()
                        .any(|candidate| candidate.id == application.id.0)
                    {
                        Ok(InputConfigInfo {
                            sample_rate: audio::AUDIO_ROUTE_SAMPLE_RATE,
                            channels: 2,
                            sample_format: "F32 application loopback".into(),
                        })
                    } else {
                        Err(format!(
                            "{} is not running or has no Windows audio session",
                            application.display_name
                        ))
                    }
                }
                SystemAudioInputSelection::Endpoint { device_id } => {
                    self.audio_system.loopback_config(device_id)
                }
            },
            CaptureSource::Both => self.audio_system.input_config(&self.selected_device_id),
        };
        match result {
            Ok(config) => {
                self.selected_input_config = Some(config);
            }
            Err(_) => {
                // Offline endpoints or exited target applications are normal when
                // idle; startup validation reports missing inputs on explicit start.
                self.selected_input_config = None;
            }
        }
    }

    fn request_audio_device_refresh(&mut self) {
        if self.device_refresh_rx.is_some() {
            return;
        }
        let now = std::time::Instant::now();
        if self
            .last_device_refresh_request
            .is_some_and(|last| now.duration_since(last) < std::time::Duration::from_millis(500))
        {
            return;
        }
        self.last_device_refresh_request = Some(now);

        let (tx, rx) = bounded(1);
        self.device_refresh_rx = Some(rx);
        let spawn_result = std::thread::Builder::new()
            .name("audio-device-refresh".into())
            .spawn(move || {
                let audio_system = AudioSystem::new();
                let output_devices = audio_system.available_output_devices();
                let snapshot = AudioDeviceSnapshot {
                    devices: audio_system.available_devices(),
                    loopback_devices: audio_system.available_loopback_devices(),
                    output_devices,
                };
                let _ = tx.send(snapshot);
            });
        if let Err(error) = spawn_result {
            self.device_refresh_rx = None;
            self.notify_error("Could not refresh audio devices.", error.to_string());
        }
    }

    fn poll_audio_device_refresh(&mut self) {
        let Some(rx) = &self.device_refresh_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(snapshot) => {
                self.device_refresh_rx = None;
                self.devices = snapshot.devices;
                self.loopback_devices = snapshot.loopback_devices;
                self.tts_output_devices = snapshot.output_devices;
                self.audio_studio
                    .handle_host_event(AudioStudioHostEvent::DevicesRefreshed);
                let refreshed_device_id = (!self.selected_device_id.is_empty())
                    .then(|| {
                        audio::matching_available_input_id(&self.selected_device_id, &self.devices)
                            .map(str::to_owned)
                    })
                    .flatten();
                if let Some(refreshed_device_id) = refreshed_device_id
                    && refreshed_device_id != self.selected_device_id
                {
                    log::info!(
                        "Selected microphone '{}' remapped to '{}'.",
                        self.selected_device_id,
                        refreshed_device_id
                    );
                    self.selected_device_id = refreshed_device_id;
                    if let Err(error) = self.sync_translation_input_to_audio_studio() {
                        log::warn!("Could not update Audio Studio after device refresh: {error}");
                    }
                    self.save_settings();
                }
                self.refresh_selected_input_config();
            }
            Err(crossbeam_channel::TryRecvError::Empty) => {}
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                self.device_refresh_rx = None;
                self.notify_error(
                    "Could not refresh audio devices.",
                    "Audio device refresh stopped unexpectedly",
                );
            }
        }
    }

    fn request_audio_application_refresh(&mut self) {
        if self.application_refresh_rx.is_some() {
            return;
        }
        let now = std::time::Instant::now();
        if self
            .last_application_refresh_request
            .is_some_and(|last| now.duration_since(last) < std::time::Duration::from_millis(500))
        {
            return;
        }
        self.last_application_refresh_request = Some(now);
        let (tx, rx) = bounded(1);
        self.application_refresh_rx = Some(rx);
        let spawn_result = std::thread::Builder::new()
            .name("audio-application-refresh".into())
            .spawn(move || {
                let audio_system = AudioSystem::new();
                let result = audio_system.try_available_audio_applications();
                let _ = tx.send(result);
            });
        if let Err(error) = spawn_result {
            self.application_refresh_rx = None;
            log::warn!("Could not refresh audio applications: {error}");
        }
    }

    fn poll_audio_application_refresh(&mut self) {
        let Some(rx) = &self.application_refresh_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(applications)) => {
                self.application_refresh_rx = None;
                if self.audio_applications != applications {
                    self.audio_applications = applications;
                }
            }
            Ok(Err(error)) => {
                self.application_refresh_rx = None;
                // A transient COM/session-enumeration failure must not erase
                // the last-good application list or unrelated host errors.
                log::warn!("Could not refresh audio applications: {error}");
            }
            Err(crossbeam_channel::TryRecvError::Empty) => {}
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                self.application_refresh_rx = None;
                log::warn!("Audio application refresh stopped unexpectedly");
            }
        }
    }

    fn discover_audio_sources_on_page_entry(&mut self) {
        let page = self.navigation.page;
        if self.last_audio_discovery_page == Some(page) {
            return;
        }
        self.last_audio_discovery_page = Some(page);
        if matches!(page, Page::Translation | Page::AudioStudio) {
            self.request_audio_device_refresh();
            self.request_audio_application_refresh();
        }
    }

    fn poll_audio_import(&mut self) {
        let host_events = self
            .audio_tasks
            .iter()
            .flat_map(|task| {
                task.import
                    .as_ref()
                    .into_iter()
                    .flat_map(|import| import.events().try_iter())
                    .map(|event| (task.owner.clone(), event))
            })
            .collect::<Vec<_>>();
        for (owner, event) in host_events {
            if matches!(
                event,
                media_import::AudioImportEvent::Completed { .. }
                    | media_import::AudioImportEvent::Stopped { .. }
                    | media_import::AudioImportEvent::OutputClosed
                    | media_import::AudioImportEvent::Error(_)
            ) {
                if let Some(task) = self.audio_tasks.iter_mut().find(|task| task.owner == owner) {
                    task.import = None;
                }
            }
            if let Some(plugin) = owner.plugin() {
                self.plugin_host.send_event(
                    plugin.plugin_id(),
                    "translation.import",
                    serde_json::json!({"owner":owner,"event":event}),
                );
            }
        }
    }

    fn start_task_capture(
        &mut self,
        channel: &translation_service::TaskChannel,
    ) -> Result<(), String> {
        if channel.audio_tx.is_none() {
            return Ok(());
        }
        self.audio_system.stop_capture_group(channel.scope.id());
        if let Some(result) = director_audio::attach(channel) {
            return result;
        }
        self.audio_system.set_capture_group(channel.scope.id());
        initialize_live_audio(
            self,
            |app| app.audio_system.set_tts_enabled(app.tts_enabled),
            |app, _| app.open_task_capture(channel),
        )
    }

    fn open_task_capture(
        &mut self,
        channel: &translation_service::TaskChannel,
    ) -> Result<(), String> {
        let Some(tx) = &channel.audio_tx else {
            return Ok(());
        };
        let result = match channel.source {
            CaptureSource::Microphone => self.audio_system.start_capture(
                &channel.microphone_device_id,
                tx.clone(),
                self.input_level.clone(),
            ),
            CaptureSource::SystemAudio => match &channel.system_audio_input {
                SystemAudioInputSelection::Endpoint { device_id } => self
                    .audio_system
                    .start_loopback_capture(device_id, tx.clone(), self.loopback_level.clone()),
                SystemAudioInputSelection::Application { application } => self
                    .audio_system
                    .try_available_audio_applications()
                    .and_then(|applications| {
                        applications
                            .iter()
                            .find(|candidate| candidate.id == application.id.0)
                            .ok_or_else(|| {
                                format!(
                                    "{} is not running or has no audio session",
                                    application.display_name
                                )
                            })
                            .and_then(|candidate| {
                                self.audio_system.start_application_loopback_capture(
                                    candidate.process_id,
                                    &application.display_name,
                                    tx.clone(),
                                    self.loopback_level.clone(),
                                )
                            })
                    }),
            },
            CaptureSource::Both => unreachable!("Capture uses individual sources"),
        };
        self.audio_system.set_capture_group(0);
        if result.is_err() {
            self.audio_system.stop_capture_group(channel.scope.id());
        }
        result
    }

    fn reset_audio_levels(&self) {
        for source in CaptureSource::Both.routes() {
            self.reset_input_level(*source);
        }
    }

    fn reset_input_level(&self, source: CaptureSource) {
        let (level, vad) = match source {
            CaptureSource::Microphone => (&self.input_level, &self.microphone_vad_active),
            CaptureSource::SystemAudio => (&self.loopback_level, &self.loopback_vad_active),
            CaptureSource::Both => unreachable!("Input controls use individual sources"),
        };
        level.store(0f32.to_bits(), Ordering::Relaxed);
        vad.store(false, Ordering::Relaxed);
    }

    fn switch_capture_device(&mut self, source: CaptureSource, previous_device_id: String) {
        let previous_system = self.system_audio_input.clone();
        if source == CaptureSource::SystemAudio {
            self.system_audio_input = SystemAudioInputSelection::Endpoint {
                device_id: self.selected_loopback_device_id.clone(),
            };
        }
        if let Err(error) = self.sync_translation_input_to_audio_studio() {
            match source {
                CaptureSource::Microphone => self.selected_device_id = previous_device_id,
                CaptureSource::SystemAudio => {
                    self.selected_loopback_device_id = previous_device_id;
                    self.system_audio_input = previous_system;
                }
                _ => {}
            }
            self.last_error = Some(error);
            return;
        }
        self.refresh_selected_input_config();
        self.save_settings();
        if source == CaptureSource::Microphone {
            self.microphone_silence.on_device_changed();
        }
        self.restart_host_captures(Some(source));
    }

    fn restart_host_captures(&mut self, source: Option<CaptureSource>) {
        let mut tasks = std::mem::take(&mut self.audio_tasks);
        for task in tasks
            .iter_mut()
            .filter(|task| task.owner.is_host() && task.is_live())
        {
            for channel in &mut task.channels {
                if source.is_some_and(|source| source != channel.source) {
                    continue;
                }
                let old_mic = channel.microphone_device_id.clone();
                let old_system = channel.system_audio_input.clone();
                channel.microphone_device_id = self.selected_device_id.clone();
                channel.system_audio_input = self.system_audio_input.clone();
                if !channel.capturing {
                    continue;
                }
                if let Err(error) = self.start_task_capture(channel) {
                    channel.microphone_device_id = old_mic;
                    channel.system_audio_input = old_system;
                    channel.capturing = self.start_task_capture(channel).is_ok();
                    self.last_error = Some(error);
                }
            }
        }
        self.audio_tasks = tasks;
    }

    fn switch_capture_source(&mut self, previous_source: CaptureSource) {
        if let Err(error) = self.sync_translation_input_to_audio_studio() {
            self.capture_source = previous_source;
            self.last_error = Some(error);
        }
        self.refresh_selected_input_config();
        self.save_settings();
    }

    pub(crate) fn sync_onboarding_language_preferences(&mut self) {
        use xrtranslate_engine::language::SupportedLanguage;

        let default_target = match self.ui_language {
            UiLanguage::Chinese => "zh",
            UiLanguage::English => "en",
            UiLanguage::Japanese => "ja",
            UiLanguage::Korean => "ko",
            UiLanguage::Russian => "ru",
        };
        let target = self
            .onboarding_target_lang
            .as_deref()
            .filter(|code| SupportedLanguage::parse(code).is_some())
            .unwrap_or(default_target)
            .to_owned();
        let target_base = SupportedLanguage::parse(&target)
            .map(SupportedLanguage::base_code)
            .unwrap_or(target.as_str());

        let foreign: Vec<&str> = self
            .onboarding_languages
            .iter()
            .map(String::as_str)
            .filter(|code| {
                SupportedLanguage::parse(code)
                    .map(SupportedLanguage::base_code)
                    .is_some_and(|base| base != target_base)
            })
            .collect();

        if foreign.len() == 1 {
            self.source_lang = "auto".into();
            self.target_lang = format!("{target},{}", foreign[0]);
            self.asr_only = false;
        } else if !self.onboarding_languages.is_empty() {
            self.source_lang = "auto".into();
            self.target_lang = target;
            self.asr_only = false;
        } else if self.onboarding_target_lang.is_some() {
            self.source_lang = "auto".into();
            self.target_lang = target;
        }

        if self.select_host_languages().is_some() {
            self.apply_language_route();
        } else {
            self.save_settings();
        }
    }

    fn adapt_model_languages(&mut self) {
        if !self.service_config.take_language_change() {
            return;
        }
        let result = LanguageSelection::parse_with_options(
            &self.source_lang,
            &self.target_lang,
            self.additional_target_lang.as_deref(),
            self.asr_only,
        )
        .and_then(|current| {
            let caps = self.service_config.language_capabilities()?;
            let previous_error = caps
                .select_with_options(
                    &self.source_lang,
                    &self.target_lang,
                    self.additional_target_lang.as_deref(),
                    self.asr_only,
                )
                .err();
            caps.adapt_selection(current)
                .map(|next| (current, next, previous_error))
        });
        match result {
            Ok((current, next, previous_error)) => {
                if previous_error.is_some() && self.last_error == previous_error {
                    self.last_error = None;
                }
                if current != next {
                    (self.source_lang, self.target_lang) = next.wire();
                    self.additional_target_lang = next
                        .additional_target()
                        .map(|language| language.code().to_owned());
                    self.notifications.info(format!(
                        "{}: {} → {}",
                        i18n::tr(self.ui_language, "Languages adjusted to selected models"),
                        if self.source_lang == "auto" {
                            i18n::tr(self.ui_language, "Auto")
                        } else {
                            language_label(self.ui_language, &self.source_lang)
                        },
                        self.target_lang
                            .split(',')
                            .map(|code| language_label(self.ui_language, code))
                            .collect::<Vec<_>>()
                            .join(" ↔ "),
                    ));
                }
                self.apply_language_route();
            }
            Err(error) => self.last_error = Some(error),
        }
    }

    fn apply_language_route(&mut self) {
        self.save_settings();
        let Some(selection) = self.select_host_languages() else {
            return;
        };
        self.dismiss_text_result();
        self.active_languages = Some(selection);
        for task in self
            .audio_tasks
            .iter_mut()
            .filter(|task| task.owner.is_host())
        {
            task.languages = selection;
            for channel in &task.channels {
                channel
                    .scope
                    .asr_only
                    .store(selection.asr_only(), Ordering::Release);
                channel.session.update_language_route(selection);
            }
        }
    }

    fn set_tts_enabled(&mut self, enabled: bool) {
        if enabled && !self.service_config.tts_is_configured() {
            self.tts_enabled = false;
            self.audio_system.set_tts_enabled(false);
            self.last_error =
                Some("Configure a TTS provider on the Welcome page before enabling TTS.".into());
            return;
        }
        self.tts_enabled = enabled
            && crate::feature_access::is_available(crate::feature_access::Feature::TtsPlayback);
        self.audio_system.set_tts_enabled(self.tts_enabled);
        self.save_settings();
        self.text_translation.set_tts_enabled(self.tts_enabled);
        if !self.tts_enabled {
            self.audio_system.clear_tts_playback();
        }
        for session in self
            .audio_tasks
            .iter()
            .flat_map(|task| &task.channels)
            .map(|channel| &channel.session)
            .filter(|session| session.uses_host_tts())
        {
            session.set_tts_enabled(self.tts_enabled);
        }
    }

    fn render_speech_output_status(&mut self, ui: &mut egui::Ui) {
        if self.tts_enabled && !self.audio_system.speech_output_ready() {
            let response = ui::components::status_icon(
                ui,
                ui::components::StatusIcon::Paused,
                i18n::tr(
                    self.ui_language,
                    "Speech playback is waiting for an output. Open Audio Studio to connect one.",
                ),
            );
            if response.interact(egui::Sense::click()).clicked() {
                self.open_audio_studio();
            }
        }
    }

    fn begin_voice_clone(&mut self) {
        if !self.service_config.tts_supports_cloning() {
            return;
        }
        if let Some(channel) = self
            .host_channels()
            .find(|channel| channel.source == CaptureSource::Microphone && channel.capturing)
        {
            channel.session.begin_voice_clone();
        } else {
            self.companion_inbox
                .post("Start microphone translation to clone your voice.");
        }
    }

    fn voice_clone_state(&self) -> Option<&xrtranslate_protocol::VoiceCloneState> {
        self.microphone_clone_state.as_ref()
    }

    fn set_microphone_sync_enabled(&mut self, enabled: bool) {
        let enabled = enabled
            && crate::feature_access::is_available(crate::feature_access::Feature::MuteSync);
        self.microphone_sync_enabled = enabled;
        self.refresh_microphone_sync();
        self.save_settings();
    }

    fn set_auto_input_enabled(&mut self, enabled: bool) {
        if self.plugin_host.available(PluginId::AUTO_INPUT.as_str())
            && let Err(error) = self.plugin_host.ui_action(
                PluginId::AUTO_INPUT,
                serde_json::json!({"id":"active", "value":enabled}),
            )
        {
            self.last_error = Some(error);
        }
    }
    fn set_floating_subtitles_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.set_auto_input_enabled(false);
        }
        #[cfg(any(windows, target_os = "linux"))]
        if !enabled {
            self.stop_ocr();
            self.screen_text.reset_window();
        }
        self.floating_subtitles_enabled = enabled
            && crate::feature_access::is_available(
                crate::feature_access::Feature::FloatingSubtitles,
            );
        self.save_settings();
    }

    fn recognition_settings(&self, source: CaptureSource) -> &RecognitionSettings {
        match source {
            CaptureSource::Microphone => &self.microphone_recognition,
            CaptureSource::SystemAudio => &self.loopback_recognition,
            CaptureSource::Both => unreachable!("Both has one profile per route"),
        }
    }

    fn recognition_settings_mut(&mut self, source: CaptureSource) -> &mut RecognitionSettings {
        match source {
            CaptureSource::Microphone => &mut self.microphone_recognition,
            CaptureSource::SystemAudio => &mut self.loopback_recognition,
            CaptureSource::Both => unreachable!("Both has one profile per route"),
        }
    }

    fn set_audio_adaptation(&mut self, source: CaptureSource) {
        let recognition = self.recognition_settings_mut(source);
        recognition.background_noise = recognition.background_noise.clamp(0.2, 0.8);
        recognition.pause_tolerance = recognition.pause_tolerance.clamp(0.0, 1.0);
        let recognition = recognition.clone();
        let preprocessing = self.effective_audio_preprocessing(recognition.preprocessing);
        self.save_settings();
        if backend::is_local_server(&self.server_url) {
            let port = reqwest::Url::parse(&self.server_url)
                .ok()
                .and_then(|u| u.port())
                .unwrap_or(7654);
            let payload = xrtranslate_protocol::HostVadDefaultsUpdate {
                microphone_vad_threshold: vad_threshold_for_background_noise(
                    self.microphone_recognition.background_noise,
                ),
                microphone_vad_silence_ms: pause_tolerance_to_ms(
                    self.microphone_recognition.pause_tolerance,
                ),
                system_audio_vad_threshold: vad_threshold_for_background_noise(
                    self.loopback_recognition.background_noise,
                ),
                system_audio_vad_silence_ms: pause_tolerance_to_ms(
                    self.loopback_recognition.pause_tolerance,
                ),
            };
            self.vad_defaults_sync.schedule(port, payload);
        }
        for task in self
            .audio_tasks
            .iter_mut()
            .filter(|task| task.owner.is_host())
        {
            let (source_language, target_language) = task.languages.wire();
            for channel in task
                .channels
                .iter_mut()
                .filter(|channel| channel.source == source)
            {
                channel.recognition = recognition.clone();
                channel.session.update_audio_segmentation(
                    preprocessing,
                    vad_threshold_for_background_noise(recognition.background_noise),
                    pause_tolerance_to_ms(recognition.pause_tolerance),
                    recognition.continuous_recognition,
                    recognition.speaker_separation,
                    source_language.clone(),
                    target_language.clone(),
                );
            }
        }
    }

    pub(crate) fn clear_history(&mut self) {
        self.dismiss_text_result();
        self.history_timeline = Default::default();
        self.translations.clear();
        self.recognition_history.clear();
        self.partial_text.clear();
        if let Ok(mut state) = self.shared_session_state.lock() {
            state.translations.clear();
            state.history_timeline = Default::default();
            state.translation_previews.clear();
            state.recognition_history.clear();
            state.partial_text.clear();
            state.pending_final_asr.clear();
            state.pending_recognition_windows.clear();
            state.companion_reader.clear_history();
        }
        self.plugin_host
            .publish("translation.clear", serde_json::Value::Null);
    }

    pub(crate) fn translate_text(
        &mut self,
        text: &str,
        source_lang: Option<String>,
        target_lang: Option<String>,
    ) -> bool {
        self.submit_text_translation(text, source_lang, target_lang, None)
    }

    fn submit_text_translation(
        &mut self,
        text: &str,
        source_lang: Option<String>,
        target_lang: Option<String>,
        plugin: Option<PluginSessionBinding>,
    ) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        let source = source_lang.unwrap_or_else(|| self.source_lang.clone());
        let target = target_lang.unwrap_or_else(|| self.target_lang.clone());
        match self
            .service_config
            .language_capabilities()
            .and_then(|capabilities| {
                text_translation::select_languages_with_options(
                    trimmed,
                    &source,
                    &target,
                    capabilities,
                    self.additional_target_lang.as_deref(),
                    self.asr_only,
                )
            }) {
            Ok(languages) => {
                let context = if plugin.is_none() {
                    TaskContext::conversation(translation_service::host_conversation_id())
                } else {
                    TaskContext::default()
                };
                let host = plugin.is_none();
                let accepted = self.start_translation_task(
                    TranslationTask::text(trimmed.to_owned(), languages, plugin)
                        .with_context(context),
                    None,
                );
                if accepted && host {
                    self.text_result = None;
                    self.text_result_dismissed = false;
                }
                accepted
            }
            Err(error) => {
                self.last_error = Some(error);
                false
            }
        }
    }

    pub(crate) fn stop_translation(&mut self) {
        self.sync_game_microphone(false);
        self.stop();
    }

    fn stop(&mut self) {
        self.stop_agent("Application stopped");
        for owner in self
            .live_sessions
            .iter()
            .map(|s| s.owner.clone())
            .collect::<Vec<_>>()
        {
            self.mark_live_terminal(&owner, LiveState::Stopped);
        }
        self.set_auto_input_enabled(false);
        director_audio::detach();
        #[cfg(target_os = "android")]
        android::cancel_microphone_request();
        #[cfg(any(windows, target_os = "linux"))]
        self.stop_ocr();
        self.translation_enabled = false;
        self.microphone_enabled = false;
        self.system_audio_enabled = false;
        self.microphone_silence.reset();
        self.backend_start_deadline = None;
        self.runtime_lifecycle.reset_recovery();
        self.cancel_pending_tasks(None);
        self.cancel_text_tasks(None);
        if let Ok(mut state) = self.shared_session_state.lock() {
            state.translation_enabled = false;
            state.deferred_transport_error = None;
            state.text_collection.stop();
            for task in &self.audio_tasks {
                for channel in &task.channels {
                    channel.scope.cancel(&self.session_event_subscribers);
                    publish_host_output(
                        &self.host_output_subscribers,
                        HostOutputEvent::StreamCancelled(channel.scope.id()),
                    );
                    state.retire_stream(channel.session.stream_id());
                }
            }
            for entry in &mut state.translations {
                entry.live = false;
            }
            for entry in &mut state.recognition_history {
                entry.live = false;
            }
            state.partial_text.clear();
            state.translation_previews.clear();
            state.pending_final_asr.clear();
            state.pending_recognition_windows.clear();
            state.pending_route_change = None;
        }
        self.audio_system.stop();
        let tasks = std::mem::take(&mut self.audio_tasks);
        for task in tasks {
            for channel in &task.channels {
                self.finish_caption_stream(channel.session.stream_id());
            }
            self.retire_audio_task(task);
        }
        self.active_languages = None;
        self.partial_text.clear();
        self.reset_audio_levels();
        self.set_connection_status("Stopped");
        self.poll_live_sessions();
    }

    fn poll_text_translation(&mut self, ctx: &egui::Context) {
        if !self.translation_enabled {
            return;
        }
        self.text_translation.set_tts_enabled(self.tts_enabled);
        let output = self.text_translation.poll(
            &mut self.backend_manager,
            &self.server_url,
            PromptGraphSet {
                graph: self.prompt_library.active_graph(),
            },
            || {
                crate::feature_access::is_available(crate::feature_access::Feature::TtsPlayback)
                    .then(|| {
                        self.audio_system
                            .tts_handle(self.service_config.tts_sample_rate())
                    })
            },
            Some(ctx.clone()),
            &self.event_tx,
        );
        for error in output.errors {
            self.notifications.error("", &error);
            self.companion_inbox.observe_error("text", Some(&error));
            self.last_error = Some(error);
        }
        for result in output.completed {
            self.companion_inbox.observe_error("text", None);
            if result.owner.is_host() && !self.text_result_dismissed {
                self.text_result = Some(result.translated);
            }
        }
    }

    fn poll_session_events(&mut self, ctx: &egui::Context) {
        for error in [self.osc_transport.take_error()].into_iter().flatten() {
            self.last_error = Some(error);
        }

        // Sync atomic settings to background pump thread
        self.overlay_enabled_atomic
            .store(self.floating_subtitles_enabled, Ordering::Relaxed);
        self.overlay_max_count_atomic
            .store(self.floating_subtitles_max_count, Ordering::Relaxed);
        self.overlay_font_size_atomic
            .store(self.floating_subtitles_font_size as u32, Ordering::Relaxed);

        let overlay_controls = overlay_ipc::OverlayControls {
            auto_input_available: self.plugin_host.available(PluginId::AUTO_INPUT.as_str()),
            auto_input_enabled: self.plugin_host.available(PluginId::AUTO_INPUT.as_str())
                && self
                    .plugin_host
                    .configuration(PluginId::AUTO_INPUT)
                    .is_some_and(|value| value["active"] == true),
            translation_enabled: self.translation_enabled,
            microphone_enabled: self
                .input_control_visible(CaptureSource::Microphone, false)
                .then_some(self.microphone_enabled),
            system_audio_enabled: self
                .input_control_visible(CaptureSource::SystemAudio, false)
                .then_some(self.system_audio_enabled),
            #[cfg(any(windows, target_os = "linux"))]
            ocr_enabled: Some(self.screen_text.enabled),
            #[cfg(not(any(windows, target_os = "linux")))]
            ocr_enabled: None,
            #[cfg(any(windows, target_os = "linux"))]
            ocr_paused: self.screen_text.paused,
            #[cfg(not(any(windows, target_os = "linux")))]
            ocr_paused: false,
            #[cfg(any(windows, target_os = "linux"))]
            ocr_always_show: self.screen_text.always_show,
            #[cfg(not(any(windows, target_os = "linux")))]
            ocr_always_show: false,
        };
        let overlay_state = self
            .floating_subtitles_enabled
            .then(|| {
                self.shared_session_state.lock().ok().map(|state| {
                    state.overlay_state(
                        self.floating_subtitles_max_count,
                        self.floating_subtitles_font_size as u32,
                        self.microphone_vad_active.load(Ordering::Relaxed),
                        self.loopback_vad_active.load(Ordering::Relaxed),
                    )
                })
            })
            .flatten();
        let composer = self
            .floating_subtitles_enabled
            .then(|| overlay_ipc::ComposerState {
                text: self.text_input_state(),
                source_language: self.source_lang.clone(),
                target_language: self.target_lang.clone(),
                languages: self.language_capabilities().for_text(),
            });
        let overlay_events = if let Ok(mut manager) = self.overlay_manager.lock() {
            if self.floating_subtitles_enabled {
                manager.set_language(self.ui_language);
                manager.set_controls(overlay_controls);
                if let Some(composer) = composer {
                    manager.set_composer(composer);
                }
                // Consume close/failure events before considering another launch.
                let events = manager.poll_events();
                if events.iter().any(|event| {
                    matches!(
                        event,
                        overlay_ipc::OverlayEvent::CloseRequested
                            | overlay_ipc::OverlayEvent::Failed(_)
                    )
                }) {
                    manager.stop();
                } else {
                    if let Some(state) = overlay_state {
                        manager.send_state(&state);
                    }
                    manager.start(self.floating_opacity);
                }
                events
            } else {
                manager.stop();
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let previous_opacity = self.floating_opacity;
        for event in overlay_events {
            match event {
                overlay_ipc::OverlayEvent::CloseRequested
                | overlay_ipc::OverlayEvent::Failed(_) => {
                    self.overlay_enabled_atomic.store(false, Ordering::Relaxed);
                    self.set_floating_subtitles_enabled(false);
                    if let overlay_ipc::OverlayEvent::Failed(error) = event {
                        self.last_error = Some(error);
                    }
                    break;
                }
                overlay_ipc::OverlayEvent::Opacity(opacity) => self.floating_opacity = opacity,
                overlay_ipc::OverlayEvent::TranslationEnabled(enabled) => {
                    if enabled {
                        self.start(None);
                    } else {
                        self.stop_translation();
                    }
                }
                overlay_ipc::OverlayEvent::MicrophoneEnabled(enabled) => {
                    self.set_microphone_enabled(enabled, None);
                }
                overlay_ipc::OverlayEvent::SystemAudioEnabled(enabled) => {
                    self.set_system_audio_enabled(enabled, None);
                }
                overlay_ipc::OverlayEvent::AutoInputEnabled(enabled) => {
                    self.set_auto_input_enabled(enabled);
                }
                overlay_ipc::OverlayEvent::Text(action) => {
                    if let Err(error) = self.handle_text_action(action, ctx) {
                        self.notifications.error("", &error);
                    }
                }
                overlay_ipc::OverlayEvent::CopyText(text) => {
                    let _ = self.quick_translate.copy_text(&text);
                    ctx.copy_text(text);
                }
                event => {
                    #[cfg(any(windows, target_os = "linux"))]
                    self.handle_ocr_event(event);
                    #[cfg(not(any(windows, target_os = "linux")))]
                    let _ = event;
                }
            }
        }

        if self.floating_opacity != previous_opacity {
            self.save_settings();
        }

        // Apply window invalidation before accepting recognition from its old area.
        #[cfg(any(windows, target_os = "linux"))]
        self.poll_ocr();

        // Copy latest shared state into self for local rendering when main UI is visible
        if let Ok(mut state) = self.shared_session_state.lock() {
            if self.connection_status != state.connection_status {
                self.connection_status.clone_from(&state.connection_status);
            }
            if self.partial_text != state.partial_text {
                self.partial_text.clone_from(&state.partial_text);
            }
            if self.history_timeline.revision != state.history_timeline.revision {
                self.history_timeline = state.history_timeline.clone();
                self.recognition_history = state.recognition_history.clone();
                self.translations = state.translations.clone();
                self.translations
                    .extend(state.translation_previews.iter().cloned());
            }
            let prev_microphone_clone_state = self.microphone_clone_state.clone();
            let prev_loopback_clone_state = self.loopback_clone_state.clone();
            self.microphone_clone_state = state.microphone_clone_state.clone();
            self.loopback_clone_state = state.loopback_clone_state.clone();
            if self.microphone_clone_state != prev_microphone_clone_state
                || self.loopback_clone_state != prev_loopback_clone_state
            {
                self.save_settings();
            }
            self.tts_runtime_backend = state.tts_runtime_backend.clone();
            self.tts_runtime_cuda_version = state.tts_runtime_cuda_version.clone();
            let prompt_trace =
                ui::pages::prompt_studio::runtime_trace(self.prompt_studio.active_target());
            self.prompt_studio.set_runtime_trace(prompt_trace);
            if let Some((source_lang, target_lang)) = state.pending_route_change.take() {
                let configurable =
                    self.service_config
                        .language_capabilities()
                        .ok()
                        .and_then(|caps| {
                            caps.select_with_options(
                                &source_lang,
                                &target_lang,
                                self.additional_target_lang.as_deref(),
                                self.asr_only,
                            )
                            .ok()
                        });
                // An effective adaptive pair can include the fixed extra target.
                // Keep that live fact without turning it into a conflicting user
                // configuration or erasing the independently captured target.
                self.active_languages = LanguageSelection::parse_with_options(
                    &source_lang,
                    &target_lang,
                    None,
                    self.asr_only,
                )
                .ok()
                .map(|mut selection| {
                    if !self.asr_only {
                        selection.additional_target = self
                            .additional_target_lang
                            .as_deref()
                            .and_then(xrtranslate_engine::language::SupportedLanguage::parse);
                    }
                    selection
                });
                if !self.asr_only
                    && configurable.is_some()
                    && self.audio_tasks.iter().any(|task| task.owner.is_host())
                {
                    self.source_lang = source_lang;
                    self.target_lang = target_lang;
                }
                // Dynamic runtime route changes update live session state without
                // permanently overwriting the user's base configuration in config.json.
            }
            if let Some(err) = &state.last_error {
                self.last_error = Some(err.clone());
            }
            for error in state.pending_companion_errors.drain(..) {
                if let Some(error) = &error {
                    self.notifications.error("", error);
                }
                self.companion_inbox
                    .observe_error("session", error.as_deref());
            }
        }
        // Drain final commands before completed tasks retire their streams.
        // Failed and cancelled turns have already been discarded by the reader.
        ui::companion::process_commands(self);
        self.poll_translation_tasks();
    }

    fn observe_companion_errors(&mut self) {
        // Session errors are already delivered with their recovery events. The
        // sticky UI copy must not replace a newer application error in its cache.
        let session_error = self
            .shared_session_state
            .lock()
            .is_ok_and(|state| state.last_error.is_some() && state.last_error == self.last_error);
        if !session_error {
            self.companion_inbox
                .observe_error("application", self.last_error.as_deref());
        }
        #[cfg(any(windows, target_os = "linux"))]
        self.companion_inbox
            .observe_error("ocr", self.screen_text.state.status.as_deref());
    }
}

pub use xrtranslate_client_core::recognition::pause_tolerance_to_ms;

fn vad_threshold_for_background_noise(value: f32) -> f32 {
    value.clamp(0.2, 0.8)
}

fn spawn_recording_audio_router(
    session_tx: Sender<Vec<f32>>,
    recording: xrtranslate_client_core::recording::RecordingSink,
    source: CaptureSource,
) -> (Sender<Vec<f32>>, std::thread::JoinHandle<()>) {
    let (capture_tx, capture_rx) = bounded::<Vec<f32>>(LIVE_AUDIO_QUEUE_CAPACITY);
    let track = match source {
        CaptureSource::Microphone => xrtranslate_client_core::recording::RecordingTrack::Microphone,
        CaptureSource::SystemAudio => {
            xrtranslate_client_core::recording::RecordingTrack::SystemAudio
        }
        CaptureSource::Both => unreachable!("Both is expanded into concrete capture routes"),
    };
    let worker = std::thread::Builder::new()
        .name(format!("recording-audio-router-{track:?}"))
        .spawn(move || {
            while let Ok(samples) = capture_rx.recv() {
                if let Err(error) = recording.try_append(track, samples.clone()) {
                    log::error!("Audio recording could not keep up: {error}");
                }
                if session_tx.send(samples).is_err() {
                    break;
                }
            }
        })
        .expect("failed to start recording audio router");
    (capture_tx, worker)
}

impl XRTranslateApp {
    fn current_page_route(&self) -> String {
        if self.first_run {
            format!("onboarding:{}", self.onboarding_page)
        } else {
            serde_json::to_value(self.navigation.page)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        }
    }
}

impl Drop for XRTranslateApp {
    fn drop(&mut self) {
        self.settings_persistence.flush();
        self.audio_studio.flush_pending_save();
        self.system_metrics.shutdown();
        self.stop();
        if let Some(route) = self.voicemeeter_route.take() {
            let _ = route.clear();
        }
        let _ = self.stop_audio_studio_managed_voicemeeter();
    }
}

impl eframe::App for XRTranslateApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        #[cfg(target_os = "android")]
        android::ime::apply_input(ctx, input);
        ui_director::egui::raw_input(ctx, input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        if let Some(tray) = &mut self.tray {
            tray.update(ctx, self.ui_language);
        }
        if let Some(provider) = self.account_connections.poll(&self.project_root(), ctx) {
            self.backend_manager.invalidate_runtime();
            // Return from this app's explicit login flow, including a minimized
            // main window. Compositors that reject focus still get an attention hint.
            #[cfg(not(target_os = "android"))]
            for command in [
                egui::ViewportCommand::Visible(true),
                egui::ViewportCommand::Minimized(false),
                egui::ViewportCommand::Focus,
                egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational),
            ] {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, command);
            }
            self.notifications.info(format!(
                "{} · {}",
                i18n::tr_dynamic(self.ui_language, provider.label()),
                i18n::tr(self.ui_language, "Signed in. Account connected."),
            ));
        }
        if let Some(error) = self.account_connections.error.take() {
            self.notifications.error("", error);
        }
        self.api_models.poll(&self.project_root(), ctx);

        // Device failures must also release routes while the window is hidden
        // or minimized, when the UI/reconciliation pass may not run.
        let viewport_background = ctx.input(|input| {
            let viewport = input.viewport();
            !viewport.visible().unwrap_or(true) || viewport.minimized.unwrap_or(false)
        });
        self.poll_audio_route_errors();
        if self.audio_studio.poll_pending_save() {
            ctx.request_repaint_after(std::time::Duration::from_millis(260));
        }
        if matches!(
            self.audio_studio.lifecycle(),
            audio_studio::AudioStudioLifecycle::Active { .. }
        ) {
            let route_poll = if viewport_background {
                std::time::Duration::from_secs(1)
            } else {
                std::time::Duration::from_millis(250)
            };
            ctx.request_repaint_after(route_poll);
        }
        self.adapt_model_languages();
        self.poll_microphone_sync(ctx);
        self.poll_microphone_silence(ctx);
        self.poll_voice_interaction(ctx);
        if !self.live_sessions.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        self.ask
            .poll(&mut self.backend_manager, &self.server_url, ctx);
        #[cfg(any(windows, target_os = "linux"))]
        if !self.first_run {
            self.poll_quick_translation(ctx);
        }
        #[cfg(target_os = "android")]
        self.poll_android_text_actions(ctx);
        // Task progress belongs to logic: occluded/minimized windows may receive
        // logic-only passes while their viewport still reports visible=true.
        self.poll_installed_plugins(ctx);
        self.poll_audio_import();
        if !self.first_run {
            self.poll_backend_startup(Some(ctx.clone()));
            self.poll_text_translation(ctx);
            self.poll_session_events(ctx);
            self.poll_runtime_lifecycle(ctx);
        }
        let companion_detached = ui::companion::detached(self);
        if viewport_background || companion_detached {
            // Keep an existing companion alive across hidden, minimized, or occluded passes.
            self.observe_companion_errors();
            ui::companion::tick_background(ctx, self);
            if viewport_background {
                let background_interval = if self.translation_enabled
                    || !self.audio_tasks.is_empty()
                    || !self.pending_translations.is_empty()
                    || companion_detached
                {
                    std::time::Duration::from_millis(120)
                } else {
                    std::time::Duration::from_secs(5)
                };
                ctx.request_repaint_after(background_interval);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        let was_transparent = self.window_transparency;
        ui::theme::install_context(ui.ctx(), self.ui_theme);
        self.notifications.install(ui.ctx());
        diagnostics::install(ui.ctx(), self.project_root(), &self.server_url);
        self.history_archive.poll(ui.ctx());
        if let Some(error) = self.history_archive.error.take() {
            self.notify_error("Could not access translation history.", error);
        }
        ui::layout::begin_frame(ui.ctx());
        #[cfg(target_os = "android")]
        self.handle_android_back(ui.ctx());
        self.poll_file_dialogs();
        self.poll_background_image(ui.ctx());
        #[cfg(target_os = "android")]
        self.poll_android_text_actions(ui.ctx());
        #[cfg(any(windows, target_os = "linux"))]
        self.poll_ocr_cleanup();
        #[cfg(target_os = "android")]
        if let Some(result) = android::take_resources_result() {
            match result {
                Ok(()) => {
                    let _ = self
                        .runtime_installer
                        .prepare_for(self.project_root(), self.runtime_requirements());
                }
                Err(error) => self.last_error = Some(error),
            }
        }
        #[cfg(target_os = "android")]
        if android::take_capture_stop_request() {
            self.set_microphone_enabled(false, Some(ui.ctx().clone()));
            self.last_error =
                Some("Microphone recording stopped. Start it again to continue.".into());
        }
        #[cfg(target_os = "android")]
        if let Some(granted) = android::take_microphone_result() {
            if granted {
                self.set_microphone_enabled(true, Some(ui.ctx().clone()));
            } else {
                self.last_error = Some("Allow microphone access before recording.".into());
            }
        }

        let page_name = self.current_page_route();
        ui_director::egui::begin_frame(
            ui.ctx(),
            &page_name,
            ui::navigation_pages(
                &self.plugin_pages,
                self.service_config.tts_is_configured(),
                self.ui_language,
            ),
        );
        self.poll_director();
        if let Some(route) = ui_director::egui::take_pending_page() {
            if let Some(step) = route
                .strip_prefix("onboarding:")
                .and_then(|s| s.parse().ok())
            {
                self.onboarding_page = step;
                self.first_run = true;
            } else if let Ok(page) = serde_json::from_value(serde_json::json!(route)) {
                self.navigation.open(page);
                self.first_run = false;
            }
        }
        if let Page::Plugin(id) = self.navigation.page
            && !self.plugin_enabled(id)
        {
            self.navigation.open(Page::Translation);
        }
        if self.navigation.page == Page::TtsCenter && !self.service_config.tts_is_configured() {
            self.navigation.open(Page::Translation);
        }
        if self.navigation.page != Page::PromptStudio || self.first_run {
            let actions = ui::pages::prompt_studio::leave_page(
                ui.ctx(),
                &mut self.prompt_studio,
                &self.prompt_library,
            );
            self.apply_prompt_studio_actions(actions);
        }

        let gtcrn_ready = self
            .model_task_manager
            .is_model_ready(xrtranslate_assets::ModelAssetId::GtcrnOnnx);
        self.model_task_manager.set_plugin_models(
            self.plugin_host
                .model_resources(self.ui_language)
                .into_iter()
                .map(|model| (model.id, model.resource))
                .collect(),
        );
        self.model_task_manager.poll();
        for change in self.model_task_manager.take_changed_resources() {
            self.plugin_host.model_resource_changed(&change.id);
            if change.imported && let model_install::ResourceId::BuiltIn(id) = change.id {
                ui::pages::onboarding::select_imported_model(self, id);
            }
        }
        if self.model_task_manager.needs_discovery()
            && let Err(error) = self
                .model_task_manager
                .discover_existing(self.project_root())
        {
            self.last_error = Some(error);
        }
        if gtcrn_ready
            != self
                .model_task_manager
                .is_model_ready(xrtranslate_assets::ModelAssetId::GtcrnOnnx)
        {
            for source in [CaptureSource::Microphone, CaptureSource::SystemAudio] {
                if self
                    .recognition_settings(source)
                    .preprocessing
                    .unwrap_or(self.service_config.default_audio_preprocessing())
                    == xrtranslate_protocol::AudioPreprocessing::Gtcrn
                {
                    self.set_audio_adaptation(source);
                }
            }
        }
        if let Some(path) = self.runtime_installer.poll() {
            self.backend_manager.use_installed_llama_server(&path);
        }
        let runtime_requirements = self.runtime_requirements();
        let model_assets = self.service_config.selected_model_asset_ids();
        let failed_without_plan = matches!(
            self.runtime_installer.state(),
            runtime_install::RuntimeInstallState::Failed(_)
        ) && !self.runtime_installer.has_plan();
        if !self.runtime_installer.is_busy()
            && !self
                .runtime_installer
                .plan_matches(runtime_requirements, &model_assets)
            && !failed_without_plan
            && let Err(error) = self
                .runtime_installer
                .prepare_for(self.project_root(), runtime_requirements)
        {
            self.last_error = Some(error);
        }
        if !self.checked_runtime_update_on_startup
            && !self.runtime_installer.is_busy()
            && self
                .runtime_installer
                .plan_matches(runtime_requirements, &model_assets)
        {
            self.checked_runtime_update_on_startup = true;
            let requires_runtime = runtime_requirements.llama_cpp
                || runtime_requirements.onnx_cuda
                || runtime_requirements.onnx_cpu;
            if !self.first_run
                && requires_runtime
                && matches!(
                    self.runtime_installer.state(),
                    runtime_install::RuntimeInstallState::Ready
                )
                && !self.runtime_installer.planned_downloads().is_empty()
                && self
                    .runtime_installer
                    .managed_resources_are_present(&self.project_root())
            {
                self.first_run = true;
                self.onboarding_page = onboarding::STEP_DOWNLOAD;
            }
        }
        self.poll_app_update();
        self.poll_inference_mode();
        self.poll_audio_device_refresh();
        self.poll_audio_application_refresh();
        self.discover_audio_sources_on_page_entry();
        self.reconcile_audio_studio_live_routing();
        let viewport_focused = ui.input(|input| input.viewport().focused.unwrap_or(true));
        let live_metering = !self.first_run
            && (self.input_capturing(CaptureSource::Microphone)
                || self.input_capturing(CaptureSource::SystemAudio)
                || self.navigation.page == Page::AudioStudio
                || self.audio_system.voice_preview_playing());
        let background_work = self.translation_enabled
            || !self.audio_tasks.is_empty()
            || !self.pending_translations.is_empty()
            || self.device_refresh_rx.is_some()
            || self.application_refresh_rx.is_some()
            || !self.pending_file_dialogs.is_empty()
            || self.model_task_manager.is_busy()
            || self.model_task_manager.is_importing()
            || self.runtime_installer.is_busy()
            || self.app_update_manager.is_busy()
            || self.text_translation.busy()
            || self.ask.busy()
            || self.tts_center.busy()
            || self.tts_center.catalog.busy();
        let idle_repaint_interval = if viewport_focused && live_metering {
            std::time::Duration::from_millis(33)
        } else if background_work {
            std::time::Duration::from_millis(180)
        } else if viewport_focused {
            std::time::Duration::from_secs(1)
        } else {
            std::time::Duration::from_millis(2500)
        };
        ui.ctx().request_repaint_after(idle_repaint_interval);
        self.tts_center.poll(
            &mut self.backend_manager,
            &self.server_url,
            ui.ctx(),
            !self.first_run && self.navigation.page == Page::TtsCenter,
        );
        let preview = self.tts_center.generated_preview.take().or_else(|| {
            self.tts_center
                .catalog
                .preview
                .take()
                .map(|(id, pcm)| (id, pcm, xrtranslate_assets::voices::SAMPLE_RATE))
        });
        if let Some((id, pcm, sample_rate)) = preview
            && !self.first_run
            && self.navigation.page == Page::TtsCenter
        {
            match self.audio_system.preview_voice(&pcm, sample_rate) {
                Ok(()) => self.tts_center.previewing = Some(id),
                Err(error) => self.notify_error("Could not play the voice preview.", error),
            }
        }
        if self.first_run || self.navigation.page != Page::TtsCenter {
            self.audio_system.stop_voice_preview();
            self.tts_center.previewing = None;
            if !self.tts_center.busy() {
                self.tts_center.loaded = false;
            }
        } else if !self.audio_system.voice_preview_playing() {
            self.tts_center.previewing = None;
        }
        let is_player_fullscreen = !self.first_run
            && matches!(self.navigation.page,Page::Plugin(id) if self.plugin_host.state(id.as_str())["fullscreen"].as_bool()==Some(true));
        if !self.fullscreen_history
            || self.navigation.page != Page::Translation
            || self.history_archive.open
        {
            self.history_selection.clear();
        }
        let is_history_presentation = !self.first_run
            && self.navigation.page == Page::Translation
            && self.fullscreen_history
            && !self.history_archive.open
            && self.history_display.mode == ui::pages::translation::history::DisplayMode::Bubbles;
        let immersive_content = is_player_fullscreen || is_history_presentation;
        let custom_background = !immersive_content
            && self.background_image.paint(
                ui.painter(),
                ui.max_rect(),
                self.background_settings.opacity,
            );
        ui::theme::set_custom_background(ui.ctx(), custom_background);
        self.show_available_update();
        self.show_ready_update();
        if self.first_run {
            ui::tutorial::cancel(ui.ctx(), self);
            self.audio_system.set_audio_studio_metering(false);
            let companion_layout = ui::render_onboarding_fullscreen(self, ui);
            self.render_modal_layer(ui.ctx());
            self.render_bottom_update_progress_bar(ui.ctx(), ui.ctx().content_rect());
            self.observe_companion_errors();
            ui::companion::show(
                ui.ctx(),
                self,
                ui::companion::Layout::Onboarding(companion_layout),
            );
            ui::layout::finish_frame(ui.ctx());
            self.notifications.show(ui.ctx(), self.ui_language);
            ui_director::egui::finish_frame(&self.current_page_route());
            return;
        }

        let viewport_focused = ui.input(|input| input.viewport().focused.unwrap_or(true));

        if !immersive_content {
            let expand_target = if self.navigation.collapsed { 0.0 } else { 1.0 };
            let expand_factor = ui::animation::AnimationSystem::animate_value(
                ui.ctx(),
                egui::Id::unique("sidebar_expand_anim"),
                expand_target,
                ui::theme::animation_timings(ui.ctx()).sidebar,
            );
            let eased_expand = ui::animation::AnimationSystem::ease_out_cubic(expand_factor);
            let compact_height = ui.available_height() < 500.0;
            let (min_w, max_w) = if compact_height {
                (44.0, 160.0)
            } else {
                (54.0, 200.0)
            };
            let sidebar_width = egui::lerp(min_w..=max_w, eased_expand);
            let (min_mx, max_mx) = if compact_height {
                (4.0, 8.0)
            } else {
                (8.0, 12.0)
            };
            let margin_x = egui::lerp(min_mx..=max_mx, eased_expand);

            let prev_collapsed = self.navigation.collapsed;
            let prev_page = self.navigation.page;

            // 1. Native Sidebar Panel (Animated width, full height)
            let update_state = app_update::AppUpdateManager::is_supported()
                .then(|| self.app_update_state().clone());
            let mut nav_update_action = None;
            if ui.available_width() < 680.0 {
                egui::Panel::top("navigation_panel")
                    .frame(
                        egui::Frame::new()
                            .fill(if custom_background {
                                ui::theme::surface_panel()
                            } else {
                                ui::theme::sidebar(viewport_focused)
                            })
                            .inner_margin(8),
                    )
                    .show(ui, |ui| {
                        nav_update_action = ui::render_top_navigation(
                            ui,
                            &mut self.navigation,
                            &self.plugin_pages,
                            self.service_config.tts_is_configured(),
                            &mut self.first_run,
                            &mut self.onboarding_page,
                            self.ui_language,
                            update_state.as_ref(),
                        );
                    });
            } else {
                egui::Panel::left("sidebar_panel")
                    .resizable(false)
                    .exact_size(sidebar_width)
                    .frame(
                        egui::Frame::new()
                            .fill(if custom_background {
                                ui::theme::surface_panel()
                            } else {
                                ui::theme::sidebar(viewport_focused)
                            })
                            .stroke(egui::Stroke::new(1.0, ui::theme::border()))
                            .inner_margin(egui::Margin::symmetric(
                                margin_x.round() as i8,
                                0,
                            )),
                    )
                    .show(ui, |ui| {
                        nav_update_action = ui::render_sidebar(
                            ui,
                            &mut self.navigation,
                            &self.plugin_pages,
                            self.service_config.tts_is_configured(),
                            &mut self.first_run,
                            &mut self.onboarding_page,
                            self.ui_language,
                            eased_expand,
                            update_state.as_ref(),
                        );
                    });
            }
            match nav_update_action {
                Some(ui::NavigationUpdateAction::Download) => self.download_update(),
                Some(ui::NavigationUpdateAction::Install) => self.install_update_and_restart(),
                Some(ui::NavigationUpdateAction::OpenSettings) => {
                    self.navigation.open(Page::Settings);
                }
                None => {}
            }
            if self.navigation.collapsed != prev_collapsed || self.navigation.page != prev_page {
                self.save_settings();
            }
        }

        ui::tutorial::before_page(ui.ctx(), self);
        self.audio_system.set_audio_studio_metering(
            !self.first_run && self.navigation.page == Page::AudioStudio,
        );

        // 2. Native Central Content Panel (Takes 100% of remaining width and height)
        let central_frame = if is_history_presentation {
            egui::Frame::new().fill(ui::pages::translation::presentation::background(
                self.history_display.presentation_dark,
            ))
        } else if is_player_fullscreen {
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(10, 15, 26))
                .inner_margin(egui::Margin::ZERO)
        } else {
            let is_compact_screen = ui.available_width() < 550.0 || ui.available_height() < 500.0;
            egui::Frame::new()
                .fill(if custom_background {
                    egui::Color32::TRANSPARENT
                } else {
                    ui::theme::content_backdrop(viewport_focused)
                })
                .shadow(egui::Shadow {
                    offset: [0, 0],
                    blur: 14,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(24),
                })
                .inner_margin(egui::Margin {
                    left: if is_compact_screen { 12 } else { 24 },
                    right: if is_compact_screen { 12 } else { 24 },
                    top: 8,
                    bottom: 0,
                })
        };

        let content = egui::CentralPanel::default()
            .frame(central_frame)
            .show(ui, |ui| {
                // Navigation can open onboarding without changing the selected page.
                // Do not render the previous page before onboarding's next frame.
                if self.first_run {
                    ui.ctx().request_repaint();
                    return;
                }
                if is_history_presentation {
                    ui::pages::translation::presentation::render(self, ui);
                    return;
                }
                if self.navigation.page == Page::Translation {
                    ui::animation::AnimationSystem::render_animated_page(
                        ui,
                        Page::Translation,
                        |ui| ui::pages::translation::render(self, ui),
                    );
                    return;
                }
                if let Page::Plugin(id) = self.navigation.page {
                    ui::animation::AnimationSystem::render_animated_page(
                        ui,
                        Page::Plugin(id),
                        |ui| self.render_plugin_page(id, ui),
                    );
                    return;
                }
                if self.navigation.page == Page::AudioStudio {
                    ui::animation::AnimationSystem::render_animated_page(
                        ui,
                        Page::AudioStudio,
                        |ui| self.render_audio_studio_page(ui),
                    );
                    return;
                }
                if self.navigation.page == Page::PromptStudio {
                    ui::animation::AnimationSystem::render_animated_page(
                        ui,
                        Page::PromptStudio,
                        |ui| {
                            let project_root = self.project_root();
                            let actions = ui::pages::prompt_studio::render(
                                &self.prompt_library,
                                &mut self.prompt_studio,
                                ui,
                                self.ui_language,
                                self.service_config.translation_prompt_profile(),
                                self.update_channel == client_settings::UpdateChannel::Beta,
                                &project_root,
                            );
                            self.apply_prompt_studio_actions(actions);
                        },
                    );
                    return;
                }
                if self.navigation.page == Page::TtsCenter {
                    ui::animation::AnimationSystem::render_animated_page(
                        ui,
                        Page::TtsCenter,
                        |ui| {
                            use ui::pages::tts_center::{self, Action};
                            let asr_languages = self
                                .language_capabilities()
                                .recognition
                                .unwrap_or(LanguageSet::ALL);
                            match tts_center::render(
                                &mut self.tts_center,
                                ui,
                                self.ui_language,
                                self.service_config.tts_is_configured(),
                                asr_languages,
                            ) {
                                Some(Action::Configure) => {
                                    self.stop();
                                    self.first_run = true;
                                    self.onboarding_page = onboarding::STEP_OPTIONAL;
                                }
                                Some(Action::Preview(id)) => {
                                    if self.tts_center.previewing.as_deref() == Some(&id) {
                                        self.audio_system.stop_voice_preview();
                                        self.tts_center.previewing = None;
                                    } else {
                                        self.tts_center.catalog.preview(id, ui.ctx());
                                    }
                                }
                                Some(Action::PreviewPreset(voice)) => {
                                    let playing = self.tts_center.previewing.as_deref()
                                        == Some(format!("preset:{voice}").as_str());
                                    self.audio_system.stop_voice_preview();
                                    self.tts_center.previewing = None;
                                    if !playing {
                                        self.tts_center.preview_preset(voice);
                                    }
                                }
                                None => {}
                            }
                        },
                    );
                    return;
                }
                if self.navigation.page == Page::CorpusStudio {
                    ui::animation::AnimationSystem::render_animated_page(
                        ui,
                        Page::CorpusStudio,
                        |ui| {
                            ui::pages::corpus_studio::render(
                                &mut self.corpus_studio,
                                &mut self.backend_manager,
                                self.history_archive.vocabulary_revision(),
                                ui,
                                self.ui_language,
                            )
                        },
                    );
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("main_scroll_area")
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.navigation.page {
                        Page::Translation => unreachable!(),
                        Page::Plugin(id) => {
                            ui::animation::AnimationSystem::render_animated_page(
                                ui,
                                Page::Plugin(id),
                                |ui| self.render_plugin_page(id, ui),
                            );
                        }
                        Page::Settings => {
                            ui::animation::AnimationSystem::render_animated_page(
                                ui,
                                Page::Settings,
                                |ui| ui::pages::settings::render(self, ui),
                            );
                        }
                        Page::AudioStudio => unreachable!(),
                        Page::PromptStudio => unreachable!(),
                        Page::CorpusStudio => unreachable!(),
                        Page::TtsCenter => unreachable!(),
                    });
            });

        #[cfg(windows)]
        if was_transparent != self.window_transparency && let Some(window) = _frame.winit_window() {
            let backdrop = self.window_backdrop.with_transparency(self.window_transparency);
            window_backdrop::set_material(window, backdrop);
        }
        self.render_modal_layer(ui.ctx());
        self.render_bottom_update_progress_bar(ui.ctx(), content.response.rect);
        self.observe_companion_errors();
        ui::tutorial::controls(ui.ctx(), content.response.rect, self.ui_language);
        if !is_history_presentation || ui::tutorial::active(ui.ctx()) {
            ui::companion::show(
                ui.ctx(),
                self,
                ui::companion::Layout::Page {
                    bounds: content.response.rect,
                },
            );
        }
        ui::layout::finish_frame(ui.ctx());
        self.notifications.show(ui.ctx(), self.ui_language);
        ui_director::egui::finish_frame(&self.current_page_route());
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.window_backdrop
            .with_transparency(self.window_transparency)
            .clear_color()
    }
}

#[cfg(windows)]
fn cleanup_runtime_cache() {
    let cache_dir = xrtranslate_config::data_root(&backend::project_root()).join("runtime/cache");
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with("mpv_decode_") && name.ends_with(".wav") {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
    }
}

pub fn run() -> eframe::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if let Some(index) = args.iter().position(|arg| arg == "--control") {
        std::process::exit(ui_director::cli::run(args[index + 1..].to_vec()));
    }
    #[cfg(any(windows, target_os = "linux"))]
    let data_move = storage_migration::startup_request(&args)?;
    #[cfg(windows)]
    let _instance = if args
        .iter()
        .any(|arg| arg == "--overlay" || arg == "--avatar-render")
    {
        None
    } else {
        match desktop_lifecycle::Instance::acquire()
            .map_err(|error| eframe::Error::AppCreation(error.into()))?
        {
            Some(instance) => Some(instance),
            None => return Ok(()),
        }
    };
    #[cfg(windows)]
    {
        let root = backend::project_root();
        xrtranslate_config::Distribution::read(&root)
            .map_err(|error| eframe::Error::AppCreation(error.into()))?;
        if root.join("release-manifest.json").is_file() {
            std::env::set_current_dir(&root)
                .map_err(|error| eframe::Error::AppCreation(error.into()))?;
        }
    }
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(target) = data_move {
        let result = storage_migration::run(&backend::project_root(), &target);
        #[cfg(windows)]
        drop(_instance);
        if result.is_ok() {
            let executable = std::env::current_exe()
                .map_err(|error| eframe::Error::AppCreation(error.into()))?;
            let mut command = std::process::Command::new(executable);
            child_process::hide_console(&mut command)
                .spawn()
                .map_err(|error| eframe::Error::AppCreation(error.into()))?;
        }
        return result;
    }
    #[cfg(not(target_os = "android"))]
    logging::init();

    #[cfg(debug_assertions)]
    {
        let mut render_args = std::env::args().skip_while(|arg| arg != "--avatar-render");
        if render_args.next().is_some() {
            let path = render_args.next().ok_or_else(|| {
                eframe::Error::AppCreation("--avatar-render requires an output directory".into())
            })?;
            return ui::components::avatar::render_views(std::path::Path::new(&path))
                .map_err(eframe::Error::AppCreation);
        }
    }

    #[cfg(all(windows, feature = "mpv"))]
    if let Err(error) = xrtranslate_client_core::playback::installer::prepare_bundled_runtime() {
        log::warn!("Cannot prepare bundled player runtime: {error}");
    }

    #[cfg(windows)]
    xrtranslate_client_core::playback::configure_dll_search_paths();

    #[cfg(windows)]
    cleanup_runtime_cache();

    if std::env::args().any(|a| a == "--overlay") {
        #[cfg(any(windows, target_os = "linux"))]
        return overlay_native::run_native_overlay();
        #[cfg(not(any(windows, target_os = "linux")))]
        return Ok(());
    }

    let window_backdrop = window_backdrop::WindowBackdrop::from_environment();
    let app_icon = eframe::icon_data::from_png_bytes(include_bytes!(
        "../resources/branding/xrtranslate-logo.png"
    ))
    .expect("embedded application icon must be valid PNG");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size(ui::layout::BASE_MIN_INNER_SIZE)
            // Keep the native non-client frame stable from CreateWindowExW
            // onward. Toggling decorations after the first transparent frame
            // can leave a stale DWM frame behind on Windows.
            .with_decorations(true)
            .with_transparent(window_backdrop.uses_transparent_surface())
            .with_icon(app_icon.clone()),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    #[cfg(target_os = "android")]
    let options = android::native_options(options);
    #[cfg(windows)]
    let options = {
        let mut options = configure_transparent_wgpu(options, window_backdrop);
        // winit registers with the taskbar before assigning icons. Wait until
        // both icons are ready so Explorer cannot cache the default icon.
        options.viewport = options.viewport.with_taskbar(false);
        options
    };
    #[cfg(target_os = "linux")]
    let options = {
        let mut options = options;
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup
        {
            // Keep UI rendering and presentation on the native Vulkan backend.
            setup.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN;
        }
        #[cfg(feature = "mpv")]
        {
            options.wgpu_options.wgpu_setup =
                xrtranslate_client_core::playback::graphics_setup(&options.wgpu_options.wgpu_setup)
                    .map_err(|error| eframe::Error::AppCreation(error.into()))?;
        }
        options
    };
    #[cfg(not(target_os = "android"))]
    let restart_requested = Arc::new(Mutex::new(None));
    #[cfg(not(target_os = "android"))]
    let restart_signal = restart_requested.clone();
    let result = eframe::run_native(
        "XRTranslate",
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            if let Some(window) = cc.winit_window() {
                use winit::platform::windows::WindowExtWindows;
                // egui sets ICON_SMALL; Windows uses ICON_BIG for the taskbar and Alt+Tab.
                window.set_taskbar_icon(Some(
                    winit::window::Icon::from_rgba(
                        app_icon.rgba.clone(),
                        app_icon.width,
                        app_icon.height,
                    )
                    .expect("embedded application icon must be valid RGBA"),
                ));
                window.set_skip_taskbar(false);
            }
            egui_extras::install_image_loaders(&cc.egui_ctx);
            #[cfg(target_os = "android")]
            android::install_clipboard(&cc.egui_ctx);
            #[cfg(target_os = "android")]
            android::ime::install(&cc.egui_ctx);
            #[cfg(target_os = "android")]
            android::install_back_handler(&cc.egui_ctx);
            ui::fonts::configure_multilingual_fonts(&cc.egui_ctx);
            ui::theme::apply_theme(&cc.egui_ctx);
            file_dialog::set_context(cc.egui_ctx.clone());
            #[cfg(target_os = "android")]
            cc.egui_ctx.all_styles_mut(|style| {
                style.spacing.interact_size.y = 40.0;
                style.spacing.button_padding = egui::vec2(8.0, 5.0);
            });
            if let Some(state) = cc.wgpu_render_state.as_ref() {
                log::info!("wgpu adapter: {:?}", state.adapter.get_info());
                ui::organic_border::install(
                    &state.device,
                    state.target_format,
                    &mut state.renderer.write(),
                );
                ui::components::avatar::install_for_adapter(
                    &state.device,
                    &state.adapter.get_info(),
                    state.target_format,
                    &mut state.renderer.write(),
                );
            } else {
                log::warn!("wgpu render state is unavailable during app creation");
            }
            let args: Vec<String> = std::env::args().collect();
            let director_port = if let Some(idx) = args.iter().position(|a| a == "--director-port")
            {
                args.get(idx + 1).and_then(|p| p.parse::<u16>().ok())
            } else if let Some(idx) = args.iter().position(|a| a == "--director") {
                args.get(idx + 1)
                    .and_then(|p| p.parse::<u16>().ok())
                    .or(Some(ui_director::DEFAULT_PORT))
            } else {
                None
            };
            ui_director::egui::init(cc.egui_ctx.clone(), director_port);

            let mut app = XRTranslateApp::default();
            let backdrop = window_backdrop.with_transparency(app.window_transparency);
            if let Err(error) = window_backdrop::apply(cc, backdrop) {
                log::warn!("Unable to configure {window_backdrop:?} window backdrop: {error}");
            }
            #[cfg(not(target_os = "android"))]
            {
                app.restart_requested = restart_signal;
            }
            #[cfg(windows)]
            match desktop_lifecycle::Tray::new(cc, &app_icon, app.ui_language) {
                Ok(tray) => app.tray = Some(tray),
                Err(error) => log::warn!("Cannot create system tray icon: {error}"),
            }
            #[cfg(not(all(target_os = "linux", feature = "mpv")))]
            let video_display = None;
            #[cfg(all(target_os = "linux", feature = "mpv"))]
            let video_display = {
                use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
                use xrtranslate_client_core::playback::VideoDisplay;
                cc.display_handle()
                    .ok()
                    .and_then(|handle| match handle.as_raw() {
                        RawDisplayHandle::Xlib(display) => display
                            .display
                            .map(|ptr| VideoDisplay::X11(ptr.as_ptr() as usize)),
                        RawDisplayHandle::Wayland(display) => {
                            Some(VideoDisplay::Wayland(display.display.as_ptr() as usize))
                        }
                        _ => None,
                    })
            };
            if let Some(state) = cc.wgpu_render_state.clone() {
                app.plugin_host.playback.graphics =
                    Some((state, cc.egui_ctx.clone(), video_display));
            }
            #[cfg(target_os = "android")]
            android::prepare_resources(cc.egui_ctx.clone());
            app.window_backdrop = window_backdrop;
            Ok(Box::new(app))
        }),
    );
    #[cfg(not(target_os = "android"))]
    if result.is_ok()
        && let Some(restart) = restart_requested.lock().unwrap().take()
    {
        // Release the old window, application and single-instance lock first.
        #[cfg(windows)]
        drop(_instance);
        let executable =
            std::env::current_exe().map_err(|error| eframe::Error::AppCreation(error.into()))?;
        let mut command = std::process::Command::new(executable);
        match restart {
            RestartRequest::Application => {
                command.args(std::env::args_os().skip(1));
            }
            RestartRequest::MoveData(target) => {
                command
                    .arg("--move-user-data")
                    .arg(target)
                    .arg("--previous-pid")
                    .arg(std::process::id().to_string());
            }
        }
        child_process::hide_console(&mut command)
            .spawn()
            .map_err(|error| eframe::Error::AppCreation(error.into()))?;
    }
    result
}

#[cfg(windows)]
fn configure_transparent_wgpu(
    mut options: eframe::NativeOptions,
    backdrop: window_backdrop::WindowBackdrop,
) -> eframe::NativeOptions {
    #[cfg(feature = "mpv")]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }
    if backdrop.uses_transparent_surface()
        && let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup
    {
        // A HWND swapchain is composited through the opaque GDI redirection
        // bitmap. DirectComposition owns the visual instead, which lets the
        // premultiplied alpha surface reach the desktop directly.
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        setup
            .instance_descriptor
            .backend_options
            .dx12
            .presentation_system = eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual;
        log::info!(
            "transparent WGPU configuration: backends={:?}, dx12_presentation=DxgiFromVisual",
            setup.instance_descriptor.backends
        );
    }
    options
}

impl XRTranslateApp {
    fn choose_file(
        &mut self,
        dialog: file_dialog::FileDialog,
        complete: impl FnOnce(&mut Self, std::path::PathBuf) + 'static,
    ) {
        let request = dialog.start_pick();
        if let Some(result) = request.poll() {
            match result {
                Ok(Some(path)) => complete(self, path),
                Ok(None) => {}
                Err(error) => self.notify_error("Could not open the file picker.", error),
            }
        } else {
            self.pending_file_dialogs
                .push((request, Box::new(complete)));
        }
    }
    fn poll_file_dialogs(&mut self) {
        for (request, complete) in std::mem::take(&mut self.pending_file_dialogs) {
            match request.poll() {
                Some(Ok(Some(path))) => complete(self, path),
                Some(Ok(None)) => {}
                Some(Err(error)) => self.notify_error("Could not open the file picker.", error),
                None => self.pending_file_dialogs.push((request, complete)),
            }
        }
        for error in file_dialog::take_errors() {
            self.notify_error("Could not complete the file operation.", error);
        }
    }
}
