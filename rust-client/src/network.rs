use crossbeam_channel::{Receiver, Sender};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{self, Message},
};
use xrtranslate_engine::audio::f32_to_pcm16le;
use xrtranslate_prompt::{PromptExecutionTrace, TaskContext};
use xrtranslate_protocol::{
    CorpusTermMatch, DrainReason, ErrorEvent, ErrorScope, InferenceWorkload, PromptGraphSet,
    SegmentBoundary, SegmentTiming, ServerEvent as ProtocolServerEvent,
};

use crate::client_settings::CaptureSource;

static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

/// A host-provided gate that can suppress outbound audio without coupling the
/// translation session to the plugin that owns the external state.
#[derive(Clone, Debug)]
pub struct ExternalAudioGate {
    pub active: Arc<AtomicBool>,
    pub enabled: Arc<AtomicBool>,
}

impl ExternalAudioGate {
    pub fn new(active: Arc<AtomicBool>, enabled: Arc<AtomicBool>) -> Self {
        Self { active, enabled }
    }

    fn blocks_audio(&self) -> bool {
        self.enabled.load(Ordering::Acquire) && self.active.load(Ordering::Acquire)
    }
}

impl Default for ExternalAudioGate {
    fn default() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            enabled: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SessionEvent {
    Connected,
    SeparatedAudio(xrtranslate_protocol::SeparatedAudio),
    Disconnected(String),
    Status(String),
    PromptTrace(PromptExecutionTrace),
    VadActivity {
        source: CaptureSource,
        active: bool,
    },
    TranslationActivity {
        stream_id: u64,
        request_id: u64,
        active: bool,
    },
    Asr {
        stream_id: u64,
        audio_source: CaptureSource,
        continuous: bool,
        publish_to_host_outputs: bool,
        kind: String,
        text: String,
        turn_id: String,
    },
    SourceSegment {
        stream_id: u64,
        audio_source: CaptureSource,
        continuous: bool,
        publish_to_host_outputs: bool,
        text: String,
        prompt_trace: Option<PromptExecutionTrace>,
        activation_matches: Vec<CorpusTermMatch>,
        context_matches: Vec<CorpusTermMatch>,
        turn_id: String,
        speaker_id: String,
        source_start_ms: f64,
        source_end_ms: f64,
        timing: SegmentTiming,
        boundary: SegmentBoundary,
        segment_index: u32,
        segment_count: u32,
        revisable: bool,
        overlap_ratio: f32,
        authoritative_snapshot: bool,
        revision: u64,
    },
    Translation {
        stream_id: u64,
        audio_source: CaptureSource,
        continuous: bool,
        publish_to_host_outputs: bool,
        source: String,
        translated: String,
        source_lang: String,
        target_lang: String,
        additional_translations: Vec<xrtranslate_protocol::AdditionalTranslation>,
        asr_only: bool,
        turn_id: String,
        segment_index: u32,
        #[allow(dead_code)]
        segment_count: u32,
        speaker_id: String,
        source_start_ms: f64,
        source_end_ms: f64,
        timing: SegmentTiming,
        boundary: SegmentBoundary,
        term_matches: Vec<CorpusTermMatch>,
        revisable: bool,
        overlap_ratio: f32,
        authoritative_snapshot: bool,
        revision: u64,
    },
    TranslationPreview {
        stream_id: u64,
        audio_source: CaptureSource,
        publish_to_host_outputs: bool,
        preview: xrtranslate_protocol::TranslationPreview,
    },
    StreamEnded {
        stream_id: u64,
        publish_to_host_outputs: bool,
    },
    RouteChanged {
        source_lang: String,
        target_lang: String,
    },
    TtsRuntime {
        backend: String,
        cuda_version: Option<String>,
    },
    TtsAudio(Vec<u8>),
    VoiceCloneState {
        source: CaptureSource,
        status: xrtranslate_protocol::VoiceCloneState,
    },
    BackendError(ErrorEvent),
    TransportLost(String),
    Error(String),
}

pub struct SessionHandle {
    stream_id: u64,
    stop_requested: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    tts: Option<crate::audio::TtsPlayerHandle>,
    command_tx: mpsc::Sender<SessionCommand>,
}

struct SessionWorkerExit(Arc<AtomicBool>);

impl Drop for SessionWorkerExit {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

enum SessionCommand {
    UpdateLanguageRoute {
        source_lang: String,
        target_lang: String,
        translation_options: xrtranslate_protocol::TranslationOptions,
    },
    #[allow(dead_code)]
    ResetAudioPipeline {
        preprocessing: Option<xrtranslate_protocol::AudioPreprocessing>,
        source_lang: String,
        target_lang: String,
        audio_source: CaptureSource,
        vad_threshold: f32,
        vad_silence_ms: u32,
        continuous_recognition: bool,
        speaker_separation: xrtranslate_protocol::SpeakerSeparation,
    },
    UpdateAudioSegmentation {
        preprocessing: Option<xrtranslate_protocol::AudioPreprocessing>,
        vad_threshold: f32,
        vad_silence_ms: u32,
        continuous_recognition: bool,
        speaker_separation: xrtranslate_protocol::SpeakerSeparation,
        source_lang: String,
        target_lang: String,
    },
    SetTtsEnabled(bool),
    BeginVoiceClone,
    UpdatePromptTemplates {
        graphs: PromptGraphSet,
    },
    TranslateText {
        text: String,
        source_lang: Option<String>,
        target_lang: Option<String>,
        context: TaskContext,
        workload: Option<InferenceWorkload>,
    },
    Pause,
    Resume,
    Cancel,
}

impl SessionCommand {
    fn continuous_recognition(&self) -> Option<bool> {
        match self {
            Self::UpdateAudioSegmentation {
                continuous_recognition,
                ..
            }
            | Self::ResetAudioPipeline {
                continuous_recognition,
                ..
            } => Some(*continuous_recognition),
            _ => None,
        }
    }

    fn resets_recognition_stream(&self) -> bool {
        matches!(
            self,
            Self::UpdateLanguageRoute { .. }
                | Self::ResetAudioPipeline { .. }
                | Self::UpdateAudioSegmentation { .. }
        )
    }

    fn audio_source(&self) -> Option<CaptureSource> {
        match self {
            Self::ResetAudioPipeline { audio_source, .. } => Some(*audio_source),
            _ => None,
        }
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl SessionHandle {
    pub(crate) fn stream_id(&self) -> u64 {
        self.stream_id
    }

    /// True only after the network runtime has exited, including startup failure.
    pub(crate) fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub(crate) fn uses_host_tts(&self) -> bool {
        self.tts.is_some()
    }

    /// Flushes the current VAD turn while retaining the live WebSocket,
    /// timeline, and backend speaker state.
    pub fn pause(&self) {
        if self.stop_requested.load(Ordering::Acquire) {
            return;
        }
        self.paused.store(true, Ordering::Release);
        if self.command_tx.try_send(SessionCommand::Pause).is_err() {
            self.paused.store(false, Ordering::Release);
        }
    }

    pub fn resume(&self) {
        if self.stop_requested.load(Ordering::Acquire) {
            return;
        }
        let _ = self.command_tx.try_send(SessionCommand::Resume);
    }

    /// After the caller closes audio input, drain queued audio and wait for
    /// the backend's acknowledgement before closing the WebSocket.
    pub fn finish(&self) {
        self.stop_requested.store(true, Ordering::Release);
    }

    pub fn cancel(&self) {
        if let Some(tts) = &self.tts {
            tts.cancel();
        }
        self.disconnect();
    }

    /// Close transport after normal completion without recalling completed audio.
    pub(crate) fn disconnect(&self) {
        if self.cancel_requested.swap(true, Ordering::AcqRel) {
            return;
        }
        // Explicit cancellation also overrides an earlier graceful finish request.
        self.stop_requested.store(true, Ordering::Release);
        self.paused.store(true, Ordering::Release);
        let _ = self.command_tx.try_send(SessionCommand::Cancel);
    }

    pub fn update_language_route(
        &self,
        languages: xrtranslate_engine::language::LanguageSelection,
    ) {
        let (source_lang, target_lang) = languages.wire();
        let _ = self
            .command_tx
            .try_send(SessionCommand::UpdateLanguageRoute {
                source_lang,
                target_lang,
                translation_options: translation_options(languages),
            });
    }

    pub fn set_tts_enabled(&self, enabled: bool) {
        let _ = self
            .command_tx
            .try_send(SessionCommand::SetTtsEnabled(enabled));
    }

    pub fn begin_voice_clone(&self) {
        let _ = self.command_tx.try_send(SessionCommand::BeginVoiceClone);
    }

    pub fn update_prompt_templates(&self, graphs: PromptGraphSet) {
        let _ = self
            .command_tx
            .try_send(SessionCommand::UpdatePromptTemplates { graphs });
    }

    /// Submits a direct text turn to the standard translation pipeline.
    pub fn translate_text(
        &self,
        text: impl Into<String>,
        source_lang: Option<String>,
        target_lang: Option<String>,
        context: TaskContext,
        workload: Option<InferenceWorkload>,
    ) -> Result<(), String> {
        if self.stop_requested.load(Ordering::Acquire) {
            return Err("Translation session has stopped".into());
        }
        self.command_tx
            .try_send(SessionCommand::TranslateText {
                text: text.into(),
                source_lang,
                target_lang,
                context,
                workload,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    "Translation queue is full. Please try again.".into()
                }
                mpsc::error::TrySendError::Closed(_) => "Translation session has stopped".into(),
            })
    }

    /// Reconfigure the backend audio stream after replacing the local capture
    /// source. This clears any partially accumulated VAD utterance.
    #[allow(dead_code)]
    pub fn reset_audio_pipeline(
        &self,
        preprocessing: Option<xrtranslate_protocol::AudioPreprocessing>,
        source_lang: String,
        target_lang: String,
        audio_source: CaptureSource,
        vad_threshold: f32,
        vad_silence_ms: u32,
        continuous_recognition: bool,
        speaker_separation: xrtranslate_protocol::SpeakerSeparation,
    ) {
        let _ = self
            .command_tx
            .try_send(SessionCommand::ResetAudioPipeline {
                preprocessing,
                source_lang,
                target_lang,
                audio_source,
                vad_threshold,
                vad_silence_ms,
                continuous_recognition,
                speaker_separation,
            });
    }

    pub fn update_audio_segmentation(
        &self,
        preprocessing: Option<xrtranslate_protocol::AudioPreprocessing>,
        vad_threshold: f32,
        vad_silence_ms: u32,
        continuous_recognition: bool,
        speaker_separation: xrtranslate_protocol::SpeakerSeparation,
        source_lang: String,
        target_lang: String,
    ) {
        let _ = self
            .command_tx
            .try_send(SessionCommand::UpdateAudioSegmentation {
                preprocessing,
                vad_threshold,
                vad_silence_ms,
                continuous_recognition,
                speaker_separation,
                source_lang,
                target_lang,
            });
    }
}

pub struct SessionConfig {
    pub input_sample_rate: u32,
    pub input_channels: u16,
    pub save_separated_audio: bool,
    pub preprocessing: Option<xrtranslate_protocol::AudioPreprocessing>,
    pub context: TaskContext,
    pub server_url: String,
    pub languages: xrtranslate_engine::language::LanguageSelection,
    pub external_audio_gate: ExternalAudioGate,
    /// Controls presentation in the host translation UI and external caption
    /// plugins. Domain plugins still receive the typed segment stream.
    pub publish_to_host_outputs: bool,
    pub tts: Option<crate::audio::TtsPlayerHandle>,
    pub egui_ctx: Option<eframe::egui::Context>,
    pub vad_threshold: f32,
    pub vad_silence_ms: u32,
    pub continuous_recognition: bool,
    pub speaker_separation: xrtranslate_protocol::SpeakerSeparation,
    pub audio_source: CaptureSource,
    /// Finish only after every locally queued audio frame has reached the
    /// websocket writer. This is required for file import and graceful live
    /// capture shutdown, where a producer disconnect marks end-of-input.
    pub finish_when_audio_ends: bool,
    pub workload: InferenceWorkload,
    pub prompt_graphs: Option<PromptGraphSet>,
}

pub fn start_session(
    audio_rx: Receiver<Vec<f32>>,
    event_tx: Sender<SessionEvent>,
    config: SessionConfig,
) -> SessionHandle {
    spawn_session(Some(audio_rx), event_tx, config)
}

pub(crate) fn start_text_session(
    event_tx: Sender<SessionEvent>,
    config: SessionConfig,
) -> SessionHandle {
    spawn_session(None, event_tx, config)
}

fn spawn_session(
    audio_rx: Option<Receiver<Vec<f32>>>,
    event_tx: Sender<SessionEvent>,
    config: SessionConfig,
) -> SessionHandle {
    let stream_id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
    let stop_requested = Arc::new(AtomicBool::new(false));
    let runtime_stop = Arc::clone(&stop_requested);
    let cancel_requested = Arc::new(AtomicBool::new(false));
    let runtime_cancel = Arc::clone(&cancel_requested);
    let paused = Arc::new(AtomicBool::new(false));
    let runtime_paused = Arc::clone(&paused);
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    let tts = config.tts.clone();
    // Bound pending configuration updates.
    let (command_tx, command_rx) = mpsc::channel(16);
    thread::Builder::new()
        .name("translation-session".into())
        .spawn(move || {
            let _exit = SessionWorkerExit(worker_finished);
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = event_tx.send(SessionEvent::Error(format!(
                        "Failed to start network runtime: {error}"
                    )));
                    return;
                }
            };
            runtime.block_on(async {
                tokio::select! {
                    _ = run_session(
                        audio_rx,
                        event_tx,
                        config,
                        runtime_stop,
                        runtime_cancel.clone(),
                        runtime_paused,
                        command_rx,
                        stream_id,
                    ) => {},
                    _ = async {
                        while !runtime_cancel.load(Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    } => {},
                }
            });
        })
        .expect("failed to start translation session thread");

    SessionHandle {
        stream_id,
        stop_requested,
        cancel_requested,
        paused,
        finished,
        tts,
        command_tx,
    }
}

async fn run_session(
    audio_rx: Option<Receiver<Vec<f32>>>,
    event_tx: Sender<SessionEvent>,
    config: SessionConfig,
    stop_requested: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    mut command_rx: mpsc::Receiver<SessionCommand>,
    stream_id: u64,
) {
    let SessionConfig {
        input_sample_rate,
        input_channels,
        save_separated_audio,
        preprocessing,
        context,
        server_url,
        languages,
        external_audio_gate,
        publish_to_host_outputs,
        tts: tts_handle,
        egui_ctx,
        vad_threshold,
        vad_silence_ms,
        mut continuous_recognition,
        speaker_separation,
        mut audio_source,
        finish_when_audio_ends,
        workload,
        prompt_graphs,
    } = config;
    let (source_lang, target_lang) = languages.wire();
    let mut translation_options = translation_options(languages);
    let _ = event_tx.send(SessionEvent::Status("Connecting to backend…".into()));
    let mut playback_error = None;
    let text_only = audio_rx.is_none();
    let mut url = match reqwest::Url::parse(&server_url) {
        Ok(url) => url,
        Err(error) => {
            let _ = event_tx.send(SessionEvent::Error(format!("Invalid backend URL: {error}")));
            return;
        }
    };
    let query: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| {
            !matches!(
                key.as_ref(),
                "text_only" | "tts" | "conversation_id" | "input_source"
            )
        })
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.query_pairs_mut().clear().extend_pairs(query);
    if text_only {
        url.query_pairs_mut().append_pair("text_only", "true");
    }
    if tts_handle.is_some() {
        url.query_pairs_mut().append_pair("tts", "true");
    }
    log::info!(
        "Connecting translation session: text_only={text_only}, speech_capable={}",
        tts_handle.is_some()
    );
    let input_source = if text_only {
        "text"
    } else {
        match audio_source {
            CaptureSource::Microphone => "microphone",
            CaptureSource::SystemAudio => "system-audio",
            CaptureSource::Both => "audio",
        }
    };
    url.query_pairs_mut()
        .append_pair("input_source", input_source);
    let server_url = url.to_string();
    let (stream, _) = match connect_async(&server_url).await {
        Ok(connection) => connection,
        Err(error) => {
            let _ = event_tx.send(SessionEvent::Error(format!(
                "Cannot connect to {server_url}: {error}"
            )));
            return;
        }
    };
    let (mut write, mut read) = stream.split();
    if let Err(error) = send_json(
        &mut write,
        json!({
            "action": "session_config",
            "source_lang": source_lang,
            "target_lang": target_lang,
            "translation_options": translation_options,
            "sample_rate": 16_000,
            "prompt_graphs": prompt_graphs,
            "context": context,
            "vad_threshold": vad_threshold,
            "vad_silence_ms": vad_silence_ms,
            "continuous_recognition": continuous_recognition,
        }),
    )
    .await
    {
        let _ = event_tx.send(SessionEvent::Error(format!(
            "Cannot configure session: {error}"
        )));
        return;
    }
    if !text_only {
        if speaker_separation != xrtranslate_protocol::SpeakerSeparation::Off
            && let Err(error) = send_json(
                &mut write,
                json!({
                    "action": "toggle_feature",
                    "feature": "speaker_recognition",
                    "enabled": true,
                }),
            )
            .await
        {
            let _ = event_tx.send(SessionEvent::Error(format!(
                "Cannot configure speaker recognition: {error}"
            )));
            return;
        }
        if let Err(error) = send_json(
            &mut write,
            json!({
                "event": "config_audio",
                "sample_rate": input_sample_rate,
                "channels": input_channels,
                "save_separated_audio": save_separated_audio,
                "preprocessing": preprocessing,
                "source_lang": source_lang,
                "target_lang": target_lang,
                "translation_options": translation_options,
                "vad_threshold": vad_threshold,
                "vad_silence_ms": vad_silence_ms,
                "continuous_recognition": continuous_recognition,
                "speaker_separation": speaker_separation,
                "audio_source": audio_source_name(audio_source),
                "workload": workload,
            }),
        )
        .await
        {
            let _ = event_tx.send(SessionEvent::Error(format!(
                "Cannot configure audio: {error}"
            )));
            return;
        }
    }
    let (pcm_tx, mut pcm_rx) = mpsc::channel::<Vec<u8>>(32);
    let producer_cancel = Arc::clone(&cancel_requested);
    let producer_paused = Arc::clone(&paused);
    if let Some(audio_rx) = audio_rx {
        thread::spawn(move || {
            while !producer_cancel.load(Ordering::Acquire) {
                match audio_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(samples) => {
                        if producer_paused.load(Ordering::Acquire) {
                            continue;
                        }
                        let pcm = f32_to_pcm16le(samples);
                        if pcm_tx.blocking_send(pcm).is_err() {
                            break;
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    } else {
        drop(pcm_tx);
    }
    let mut turn_started = false;
    let mut finish_sent = false;
    let mut pcm_input_closed = false;
    let mut session_ready = false;
    let mut tts_requested = false;
    let mut active_tts = None;
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    loop {
        if cancel_requested.load(Ordering::Acquire) {
            let _ = write.close().await;
            return;
        }
        // The user switch expresses intent; synthesis also requires a live destination.
        // Keep the connection so speech resumes when the selected route is restored.
        let output_ready = tts_handle.as_ref().is_some_and(|tts| tts.output_ready());
        let enabled = tts_requested && output_ready;
        if active_tts != Some(enabled) {
            if let Err(error) = send_session_command(
                &mut write,
                SessionCommand::SetTtsEnabled(enabled),
                audio_source,
                &mut translation_options,
                &context,
            )
            .await
            {
                let _ = event_tx.send(SessionEvent::Error(format!(
                    "Cannot configure speech playback: {error}"
                )));
                break;
            }
            active_tts = Some(enabled);
        }
        tokio::select! {
            // Receive diagnostics before sending more buffered file audio.
            biased;
            message = read.next() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if cancel_requested.load(Ordering::Acquire){continue;}
                        let payload = serde_json::from_str::<Value>(&text).ok();
                        if payload.as_ref().is_some_and(|payload| payload["action"] == "session_ready") {
                            session_ready = true;
                            let _ = event_tx.send(SessionEvent::Connected);
                        }
                        let drained = pipeline_drain_reason(&text);
                        forward_server_event(
                            &event_tx,
                            &text,
                            stream_id,
                            continuous_recognition,
                            publish_to_host_outputs,
                            audio_source,
                        );
                        if !session_ready && payload.as_ref().is_some_and(|payload| payload["action"] == "error") {
                            // Keep the initialization error instead of replacing it with a socket reset.
                            let _ = event_tx.send(SessionEvent::Disconnected("Session initialization failed".into()));
                            if let Some(ctx) = &egui_ctx { ctx.request_repaint(); }
                            let _ = write.close().await;
                            return;
                        }
                        if let Some(reason) = drained {
                            if reason == DrainReason::Paused {
                                if paused.load(Ordering::Acquire) {
                                    let _ = event_tx.send(SessionEvent::Status("Paused".into()));
                                }
                            } else {
                                let _ = write.close().await;
                                let _ = event_tx.send(SessionEvent::Disconnected("Finished".into()));
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Binary(audio))) => {
                        if cancel_requested.load(Ordering::Acquire){continue;}
                        log::debug!("Received TTS audio: bytes={}", audio.len());
                        if let Some(tts) = &tts_handle
                            && tts_requested && tts.output_ready()
                        {
                            match tts.play_pcm(&audio) {
                                Err(error) if playback_error.as_ref() != Some(&error) => {
                                    log::error!("TTS playback failed: {error}");
                                    let _ = event_tx.send(SessionEvent::BackendError(
                                        ErrorEvent::actionable(format!("TTS playback failed: {error}")),
                                    ));
                                    playback_error = Some(error);
                                }
                                Ok(()) => playback_error = None,
                                Err(_) => {}
                            }
                        }
                        let _ = event_tx.send(SessionEvent::TtsAudio(audio.to_vec()));
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        let _ = event_tx.send(SessionEvent::Disconnected("Backend closed the connection".into()));
                        if let Some(ctx) = &egui_ctx { ctx.request_repaint(); }
                        break;
                    }
                    Some(Err(error)) => {
                        let _ = event_tx.send(session_transport_failure(
                            session_ready,
                            format!("Backend connection failed: {error}"),
                        ));
                        if let Some(ctx) = &egui_ctx { ctx.request_repaint(); }
                        break;
                    }
                    _ => {}
                }
                if let Some(ctx) = &egui_ctx {
                    ctx.request_repaint();
                }
            }

            _ = ticker.tick() => {
                if cancel_requested.load(Ordering::Acquire) {
                    let _ = write.close().await;
                    let _ = event_tx.send(SessionEvent::StreamEnded {
                        stream_id,
                        publish_to_host_outputs,
                    });
                    let _ = event_tx.send(SessionEvent::Disconnected("Cancelled".into()));
                    return;
                }
                if stop_requested.load(Ordering::Acquire) && pcm_input_closed && !finish_sent {
                    if let Err(error) = send_json(&mut write, json!({"event": "input_ended"})).await {
                        let _ = event_tx.send(session_transport_failure(
                            session_ready,
                            format!("Failed to finish audio input: {error}"),
                        ));
                        break;
                    }
                    finish_sent = true;
                }
            }
            Some(command) = command_rx.recv() => {
                if let SessionCommand::SetTtsEnabled(enabled) = command {
                    tts_requested = enabled;
                    continue;
                }
                if matches!(command, SessionCommand::Cancel) {
                    let _ = write.close().await;
                    let _ = event_tx.send(SessionEvent::StreamEnded {
                        stream_id,
                        publish_to_host_outputs,
                    });
                    let _ = event_tx.send(SessionEvent::Disconnected("Cancelled".into()));
                    return;
                }
                let is_resume = matches!(&command, SessionCommand::Resume);
                if command.resets_recognition_stream() {
                    let _ = event_tx.send(SessionEvent::StreamEnded {
                        stream_id,
                        publish_to_host_outputs,
                    });
                }
                if let Some(updated) = command.continuous_recognition() {
                    continuous_recognition = updated;
                }
                if let Some(updated) = command.audio_source() {
                    audio_source = updated;
                }
                if let Err(error) = send_session_command(&mut write, command, audio_source, &mut translation_options, &context).await {
                    let _ = event_tx.send(session_transport_failure(
                        session_ready,
                        format!("Failed to update session: {error}"),
                    ));
                    return;
                }
                if is_resume {
                    paused.store(false, Ordering::Release);
                    let _ = event_tx.send(SessionEvent::Status("Connected — listening".into()));
                }
            }
            pcm = pcm_rx.recv(), if session_ready && !pcm_input_closed => {
                let Some(pcm) = pcm else {
                    pcm_input_closed = true;
                    if (finish_when_audio_ends || stop_requested.load(Ordering::Acquire)) && !finish_sent {
                        if let Err(error) = send_json(&mut write, json!({"event": "input_ended"})).await {
                            let _ = event_tx.send(session_transport_failure(
                                session_ready,
                                format!("Failed to finish audio input: {error}"),
                            ));
                            break;
                        }
                        finish_sent = true;
                    }
                    continue;
                };
                if paused.load(Ordering::Acquire) || finish_sent {
                    continue;
                }
                // System loopback would otherwise feed synthesized speech
                // straight back into ASR. Microphone capture remains live so
                // headphones and virtual-microphone routing still work.
                if audio_source == CaptureSource::SystemAudio
                    && tts_handle.as_ref().is_some_and(|tts| tts.is_playing())
                {
                    continue;
                }
                if external_audio_gate.blocks_audio() {
                    continue;
                }
                if !turn_started {
                    turn_started = true;
                    if let Err(error) = send_json(&mut write, json!({"event": "turn_started", "turn_id": "native-1"})).await {
                        let _ = event_tx.send(session_transport_failure(
                            session_ready,
                            format!("Failed to begin audio turn: {error}"),
                        ));
                        break;
                    }
                }
                if let Err(error) = write.send(Message::Binary(pcm.into())).await {
                    let _ = event_tx.send(session_transport_failure(
                        session_ready,
                        format!("Failed to send audio to the translation service: {error}"),
                    ));
                    break;
                }
            }

        }
    }
}

fn session_transport_failure(session_ready: bool, message: String) -> SessionEvent {
    if session_ready {
        SessionEvent::TransportLost(message)
    } else {
        SessionEvent::Error(message)
    }
}

async fn send_session_command<S>(
    write: &mut S,
    command: SessionCommand,
    audio_source: CaptureSource,
    translation_options: &mut xrtranslate_protocol::TranslationOptions,
    context: &TaskContext,
) -> Result<(), tungstenite::Error>
where
    S: futures::Sink<Message, Error = tungstenite::Error> + Unpin,
{
    match command {
        SessionCommand::UpdateLanguageRoute {
            source_lang,
            target_lang,
            translation_options: options,
        } => {
            *translation_options = options;
            send_json(
                write,
                json!({
                    "action": "session_config",
                    "source_lang": source_lang,
                    "target_lang": target_lang,
                    "translation_options": translation_options,
                    "context": context,
                }),
            )
            .await
        }
        SessionCommand::SetTtsEnabled(enabled) => {
            send_json(
                write,
                json!({
                    "action": "toggle_feature",
                    "feature": "tts",
                    "enabled": enabled,
                }),
            )
            .await
        }
        SessionCommand::BeginVoiceClone => {
            send_json(write, json!({"action": "begin_voice_clone"})).await
        }
        SessionCommand::UpdatePromptTemplates { graphs } => {
            send_json(
                write,
                json!({
                    "action": "set_prompt_graphs",
                    "prompt_graphs": graphs,
                }),
            )
            .await
        }
        SessionCommand::TranslateText {
            text,
            source_lang,
            target_lang,
            context,
            workload,
        } => {
            send_json(
                write,
                json!({
                    "action": "translate_text",
                    "text": text,
                    "source_lang": source_lang,
                    "target_lang": target_lang,
                    "translation_options": translation_options,
                    "context": context,
                    "workload": workload,
                }),
            )
            .await
        }
        SessionCommand::ResetAudioPipeline {
            preprocessing,
            source_lang,
            target_lang,
            audio_source,
            vad_threshold,
            vad_silence_ms,
            continuous_recognition,
            speaker_separation,
        } => {
            log::info!("Resetting backend audio pipeline after capture-source switch");
            send_json(
                write,
                json!({
                    "event": "config_audio",
                    "sample_rate": 16_000,
                    "preprocessing": preprocessing,
                    "source_lang": source_lang,
                    "target_lang": target_lang,
                    "translation_options": translation_options,
                    "audio_source": audio_source_name(audio_source),
                    "vad_threshold": vad_threshold,
                    "vad_silence_ms": vad_silence_ms,
                    "continuous_recognition": continuous_recognition,
                    "speaker_separation": speaker_separation,
                }),
            )
            .await
        }
        SessionCommand::UpdateAudioSegmentation {
            preprocessing,
            vad_threshold,
            vad_silence_ms,
            continuous_recognition,
            speaker_separation,
            source_lang,
            target_lang,
        } => {
            send_json(
                write,
                json!({
                    "event": "config_audio", "sample_rate": 16_000,
                    "preprocessing": preprocessing,
                    "source_lang": source_lang, "target_lang": target_lang,
                    "translation_options": translation_options,
                    "vad_threshold": vad_threshold, "vad_silence_ms": vad_silence_ms,
                    "continuous_recognition": continuous_recognition,
                    "speaker_separation": speaker_separation,
                    "audio_source": audio_source_name(audio_source),
                }),
            )
            .await
        }
        SessionCommand::Pause => send_json(write, json!({"event": "pause"})).await,
        SessionCommand::Resume => send_json(write, json!({"event": "resume"})).await,
        SessionCommand::Cancel => unreachable!("cancel closes the WebSocket before dispatch"),
    }
}

fn translation_options(
    languages: xrtranslate_engine::language::LanguageSelection,
) -> xrtranslate_protocol::TranslationOptions {
    xrtranslate_protocol::TranslationOptions {
        additional_target_lang: languages
            .additional_target()
            .map(|language| language.code().to_owned()),
        asr_only: languages.asr_only(),
    }
}

fn audio_source_name(source: CaptureSource) -> &'static str {
    match source {
        CaptureSource::Microphone => "microphone",
        CaptureSource::SystemAudio => "system_audio",
        CaptureSource::Both => unreachable!("Both expands into individual audio sessions"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xrtranslate_protocol::{ActionControl, ClientControl};

    #[test]
    fn request_failure_keeps_audio_session_open_for_the_next_translation() {
        use crate::{
            session_coordinator::{TranslationEvent, TranslationSessionOwner},
            translation_service::ChannelScope,
        };
        for (error, notify) in [
            (ErrorEvent::request("inference request timed out"), false),
            (ErrorEvent::actionable("Sign in again"), true),
            (ErrorEvent::session("Session ended"), true),
        ] {
            let error_scope = error.scope;
            let scope = ChannelScope::live(
                TranslationSessionOwner::Host {
                    capture_source: CaptureSource::Microphone,
                },
                true,
            );
            scope.stream_id.store(1, Ordering::Release);
            let (sender, receiver) = crossbeam_channel::bounded(2);
            scope.ready.store(true, Ordering::Release);
            let error = ProtocolServerEvent::Error(error);
            forward_server_event(
                &sender,
                &serde_json::to_string(&error).unwrap(),
                1,
                true,
                true,
                CaptureSource::Microphone,
            );
            let event = receiver.try_recv().unwrap();
            let result = scope.publish(&event, &[]);
            let SessionEvent::BackendError(error) = event else {
                panic!("expected backend error")
            };
            let mut state = crate::SharedSessionState::default();
            state.handle_backend_error(&scope, error);
            assert_eq!(state.last_error.is_some(), notify);
            assert_eq!(state.pending_companion_errors.len(), usize::from(notify));
            assert_eq!(scope.accepts_events(), error_scope == ErrorScope::Request);
            assert_eq!(result.is_empty(), error_scope == ErrorScope::Request);

            let next = json!({"action":"translation_ready", "data":{
                "source_text":"Next sentence.", "translated_text":"下一句。",
                "turn_id":"next", "segment_index":1, "segment_count":1,
                "revisable":false, "overlap_ratio":0.0
            }});
            forward_server_event(
                &sender,
                &next.to_string(),
                1,
                true,
                true,
                CaptureSource::Microphone,
            );
            let result = scope.publish(&receiver.try_recv().unwrap(), &[]);
            if error_scope == ErrorScope::Request {
                assert!(
                    matches!(result.as_slice(), [TranslationEvent::Segment(segment)] if segment.translated.as_deref() == Some("下一句。"))
                );
                assert!(!scope.failed.load(Ordering::Acquire));
            } else {
                assert!(result.is_empty());
                assert!(scope.failed.load(Ordering::Acquire));
            }
        }
    }

    #[test]
    fn startup_and_finite_task_failures_still_reach_notifications() {
        use crate::{session_coordinator::TranslationSessionOwner, translation_service::ChannelScope};

        let owner = TranslationSessionOwner::Host {
            capture_source: CaptureSource::Microphone,
        };
        let startup = ChannelScope::live(owner.clone(), true);
        let file = ChannelScope::imported_audio(owner.clone(), true);
        file.ready.store(true, Ordering::Release);
        let text = ChannelScope::text(owner, true);
        text.ready.store(true, Ordering::Release);
        for channel in [startup, file, text] {
            let mut state = crate::SharedSessionState::default();
            state.handle_backend_error(&channel, ErrorEvent::request("timeout"));
            assert_eq!(state.last_error.as_deref(), Some("timeout"));
            assert_eq!(state.pending_companion_errors.len(), 1);
        }
    }

    #[test]
    fn legacy_audio_controls_keep_mono_and_configured_preprocessing() {
        let message =
            r#"{"event":"config_audio","sample_rate":16000,"source_lang":"ja","target_lang":"zh"}"#;
        let ClientControl::Event(xrtranslate_protocol::EventControl::ConfigAudio {
            channels,
            preprocessing,
            workload,
            ..
        }) = serde_json::from_str(message).unwrap()
        else {
            panic!("audio control required")
        };
        assert_eq!(channels, 1);
        assert_eq!(preprocessing, None);
        assert_eq!(workload, InferenceWorkload::Realtime);
    }

    #[tokio::test]
    async fn live_reconfiguration_preserves_explicit_preprocessing() {
        use xrtranslate_protocol::{AudioPreprocessing, EventControl};
        for selected in [AudioPreprocessing::None, AudioPreprocessing::Gtcrn] {
            let messages = Arc::new(std::sync::Mutex::new(Vec::<Message>::new()));
            let mut sink = Box::pin(futures::sink::unfold(
                messages.clone(),
                |messages, message| async move {
                    messages.lock().unwrap().push(message);
                    Ok::<_, tungstenite::Error>(messages)
                },
            ));
            let commands = [
                SessionCommand::UpdateAudioSegmentation {
                    preprocessing: Some(selected),
                    vad_threshold: 0.5,
                    vad_silence_ms: 600,
                    continuous_recognition: false,
                    speaker_separation: xrtranslate_protocol::SpeakerSeparation::Conservative,
                    source_lang: "ja".into(),
                    target_lang: "zh".into(),
                },
                SessionCommand::ResetAudioPipeline {
                    preprocessing: Some(selected),
                    vad_threshold: 0.5,
                    vad_silence_ms: 600,
                    continuous_recognition: false,
                    speaker_separation: xrtranslate_protocol::SpeakerSeparation::Off,
                    source_lang: "ja".into(),
                    target_lang: "zh".into(),
                    audio_source: CaptureSource::Microphone,
                },
            ];
            for command in commands {
                send_session_command(
                    &mut sink,
                    command,
                    CaptureSource::Microphone,
                    &mut xrtranslate_protocol::TranslationOptions::default(),
                    &TaskContext::default(),
                )
                .await
                .unwrap();
            }
            let expected_speaker_modes = [
                Some(xrtranslate_protocol::SpeakerSeparation::Conservative),
                Some(xrtranslate_protocol::SpeakerSeparation::Off),
            ];
            for (message, expected_speaker) in
                messages.lock().unwrap().iter().zip(expected_speaker_modes)
            {
                let ClientControl::Event(EventControl::ConfigAudio {
                    preprocessing,
                    channels,
                    sample_rate,
                    speaker_separation,
                    workload,
                    ..
                }) = serde_json::from_str(message.to_text().unwrap()).unwrap()
                else {
                    panic!("audio control required")
                };
                assert_eq!(preprocessing, Some(selected));
                assert_eq!((sample_rate, channels), (16_000, 1));
                assert_eq!(speaker_separation, expected_speaker);
                assert_eq!(workload, InferenceWorkload::Realtime);
            }
        }
    }

    #[test]
    fn text_workload_is_optional_and_request_local() {
        for (extra, expected) in [
            ("", None),
            (
                ",\"workload\":\"offline\"",
                Some(InferenceWorkload::Offline),
            ),
        ] {
            let request = format!("{{\"action\":\"translate_text\",\"text\":\"Hello\"{extra}}}");
            let ClientControl::Action(ActionControl::TranslateText {
                workload, context, ..
            }) = serde_json::from_str(&request).unwrap()
            else {
                panic!("text request required")
            };
            assert_eq!(workload, expected);
            assert!(matches!(context, TaskContext::Snapshot { .. }));
        }
    }
}

async fn send_json<S>(write: &mut S, value: Value) -> Result<(), tungstenite::Error>
where
    S: futures::Sink<Message, Error = tungstenite::Error> + Unpin,
{
    write.send(Message::Text(value.to_string().into())).await
}

fn pipeline_drain_reason(text: &str) -> Option<DrainReason> {
    match serde_json::from_str::<ProtocolServerEvent>(text).ok()? {
        ProtocolServerEvent::PipelineDrained(drained) => Some(drained.reason),
        _ => None,
    }
}

fn event_metadata<T>(data: Option<&serde_json::Map<String, Value>>, key: &str) -> T
where
    T: serde::de::DeserializeOwned + Default,
{
    data.and_then(|data| data.get(key))
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

fn forward_server_event(
    event_tx: &Sender<SessionEvent>,
    text: &str,
    stream_id: u64,
    continuous_recognition: bool,
    publish_to_host_outputs: bool,
    audio_source: CaptureSource,
) {
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let data = payload.get("data").and_then(Value::as_object);
    match payload.get("action").and_then(Value::as_str) {
        Some("separated_audio") => {
            if let Some(stems) = payload
                .get("data")
                .and_then(|data| serde_json::from_value(data.clone()).ok())
            {
                let _ = event_tx.send(SessionEvent::SeparatedAudio(stems));
            }
        }
        Some("prompt_trace") => {
            if let Some(trace) = payload
                .get("data")
                .and_then(|data| serde_json::from_value(data.clone()).ok())
            {
                let _ = event_tx.send(SessionEvent::PromptTrace(trace));
            }
        }
        Some("session_ready") => {
            let _ = event_tx.send(SessionEvent::Status("Connected — listening".into()));
            if let Some(backend) = data
                .and_then(|data| data.get("tts_backend"))
                .and_then(Value::as_str)
            {
                let _ = event_tx.send(SessionEvent::TtsRuntime {
                    backend: backend.to_owned(),
                    cuda_version: data
                        .and_then(|data| data.get("tts_cuda_version"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                });
            }
        }
        Some("vad_activity") => {
            let active = data
                .and_then(|data| data.get("active"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let _ = event_tx.send(SessionEvent::VadActivity {
                source: audio_source,
                active,
            });
        }
        Some("asr_result") => {
            let kind: String = data
                .and_then(|d| d.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("partial")
                .into();
            let text_val: String = data
                .and_then(|d| d.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();

            let _ = event_tx.send(SessionEvent::Asr {
                stream_id,
                audio_source,
                continuous: continuous_recognition,
                publish_to_host_outputs,
                kind,
                text: text_val,
                turn_id: data
                    .and_then(|d| d.get("turn_id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
            });
        }
        Some("source_segment_ready") => {
            let Some(revisable) = data
                .and_then(|d| d.get("revisable"))
                .and_then(Value::as_bool)
            else {
                return;
            };
            let Some(overlap_ratio) = data
                .and_then(|d| d.get("overlap_ratio"))
                .and_then(Value::as_f64)
            else {
                return;
            };
            let _ = event_tx.send(SessionEvent::SourceSegment {
                stream_id,
                audio_source,
                continuous: continuous_recognition,
                publish_to_host_outputs,
                text: data
                    .and_then(|d| d.get("source_text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                prompt_trace: event_metadata(data, "prompt_trace"),
                activation_matches: data
                    .and_then(|d| d.get("activation_matches"))
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default(),
                context_matches: data
                    .and_then(|d| d.get("context_matches"))
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default(),
                turn_id: data
                    .and_then(|d| d.get("turn_id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                speaker_id: data
                    .and_then(|d| d.get("speaker_id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                source_start_ms: data
                    .and_then(|d| d.get("source_start_ms"))
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
                source_end_ms: data
                    .and_then(|d| d.get("source_end_ms"))
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
                timing: event_metadata(data, "timing"),
                boundary: event_metadata(data, "boundary"),
                segment_index: data
                    .and_then(|d| d.get("segment_index"))
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(1),
                segment_count: data
                    .and_then(|d| d.get("segment_count"))
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(1),
                revisable,
                overlap_ratio: overlap_ratio as f32,
                authoritative_snapshot: data
                    .and_then(|d| d.get("authoritative_snapshot"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                revision: data
                    .and_then(|d| d.get("revision"))
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
            });
        }
        Some("translation_activity") => {
            if let Some(activity) = data.and_then(|data| {
                serde_json::from_value::<xrtranslate_protocol::TranslationActivity>(Value::Object(
                    data.clone(),
                ))
                .ok()
            }) {
                let _ = event_tx.send(SessionEvent::TranslationActivity {
                    stream_id,
                    request_id: activity.request_id,
                    active: activity.active,
                });
            }
        }
        Some("translation_preview") => {
            if let Some(preview) =
                data.and_then(|data| serde_json::from_value(Value::Object(data.clone())).ok())
            {
                let _ = event_tx.send(SessionEvent::TranslationPreview {
                    stream_id,
                    audio_source,
                    publish_to_host_outputs,
                    preview,
                });
            }
        }
        Some("translation_ready") => {
            let source: String = data
                .and_then(|d| d.get("source_text"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();
            let translated: String = data
                .and_then(|d| d.get("translated_text"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();
            let speaker_id: String = data
                .and_then(|d| d.get("speaker_id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();
            let Some(revisable) = data
                .and_then(|d| d.get("revisable"))
                .and_then(Value::as_bool)
            else {
                return;
            };
            let Some(overlap_ratio) = data
                .and_then(|d| d.get("overlap_ratio"))
                .and_then(Value::as_f64)
            else {
                return;
            };

            let _ = event_tx.send(SessionEvent::Translation {
                stream_id,
                audio_source,
                continuous: continuous_recognition,
                publish_to_host_outputs,
                source,
                translated,
                source_lang: event_metadata(data, "source_lang"),
                target_lang: event_metadata(data, "target_lang"),
                additional_translations: event_metadata(data, "additional_translations"),
                asr_only: event_metadata(data, "asr_only"),
                turn_id: data
                    .and_then(|d| d.get("turn_id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                segment_index: data
                    .and_then(|d| d.get("segment_index"))
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(1),
                segment_count: data
                    .and_then(|d| d.get("segment_count"))
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(1),
                speaker_id,
                source_start_ms: data
                    .and_then(|d| d.get("source_start_ms"))
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
                source_end_ms: data
                    .and_then(|d| d.get("source_end_ms"))
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
                timing: event_metadata(data, "timing"),
                boundary: event_metadata(data, "boundary"),
                term_matches: data
                    .and_then(|d| d.get("term_matches"))
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default(),
                revisable,
                overlap_ratio: overlap_ratio as f32,
                authoritative_snapshot: data
                    .and_then(|d| d.get("authoritative_snapshot"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                revision: data
                    .and_then(|d| d.get("revision"))
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
            });
        }
        Some("recognition_stream_ended") => {
            let _ = event_tx.send(SessionEvent::StreamEnded {
                stream_id,
                publish_to_host_outputs,
            });
        }
        Some("route_changed") => {
            if let Some(data) = data {
                let source_lang = data
                    .get("source_lang")
                    .and_then(Value::as_str)
                    .unwrap_or("auto")
                    .to_string();
                let target_lang = data
                    .get("target_lang")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !target_lang.is_empty() {
                    let _ = event_tx.send(SessionEvent::RouteChanged {
                        source_lang,
                        target_lang,
                    });
                }
            }
        }
        Some("voice_clone_state") => {
            if let Some(data) = data
                && let Ok(status) = serde_json::from_value(Value::Object(data.clone()))
            {
                let _ = event_tx.send(SessionEvent::VoiceCloneState {
                    source: audio_source,
                    status,
                });
            }
        }
        Some("error") => {
            let message = data
                .and_then(|d| d.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Unknown backend error");
            let error = ErrorEvent {
                message: message.into(),
                scope: event_metadata(data, "scope"),
                requires_action: event_metadata(data, "requires_action"),
            };
            if error.scope == ErrorScope::Session {
                log::error!("Translation session {stream_id}: {message}");
            } else {
                log::warn!("Translation request on stream {stream_id}: {message}");
            }
            let _ = event_tx.send(SessionEvent::BackendError(error));
        }
        _ => {}
    }
}
