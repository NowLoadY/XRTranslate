//! Axum entrypoint for the native XRTranslate backend.
//!
//! Session transport, bounded inference scheduling and shared result delivery.
//! Live ASR and completed audio windows feed the same recognition/translation path.

use std::{
    collections::{HashMap, VecDeque},
    net::{Ipv4Addr, SocketAddr, TcpListener as StdTcpListener},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::IntoResponse,
    routing::get,
};
use clap::Parser;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde::Deserialize;
use tokio::time::{Instant, sleep};
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
};
use tracing::{Instrument, info, warn};
use xrtranslate_config::{AppConfig, RuntimeLayout};
use xrtranslate_engine::{RevisableTranscript, RouteEpoch};
use xrtranslate_inference::{AsyncHttpClient, HttpRequest, ReqwestClient, pcm16_mono_16khz_to_wav};
use xrtranslate_prompt::{AsrPromptContext, PromptExecutionTrace, PromptMode, PromptNodeGraph};
use xrtranslate_protocol::{
    ActionControl, AudioSource, ClientControl, DrainReason, ErrorEvent, ErrorScope, EventControl,
    Feature, InferenceWorkload, LatencyMetrics, PcmFormat, PcmFrame, PipelineDrained,
    PromptGraphSet, RecognitionStreamEnded, RouteChanged, SegmentBoundary, SegmentTiming,
    ServerEvent, SessionReady, SpeakerSeparation, VadActivity, VoiceClonePhase, VoiceCloneState,
};
use xrtranslate_supervisor::{
    LlamaServerLauncher, LlamaServerProcess, LlamaServerProcessHandle, StdLlamaServerLauncher,
};
use xrtranslate_vad::{FRAME_SAMPLES, SAMPLE_RATE_HZ, Utterance, UtteranceEndReason};

use crate::{
    conversation_context::{
        ContextBinding, ContextRegistry, RecognitionEvidence, completed_turn, context_evidence,
    },
    language::AdaptiveLanguageRoute,
    pipeline::{
        InferenceFailure, LiveUtterance, NativeInference, NativePipeline, PipelineEvent,
        RecognizedOutput, TimedUtterance, TranslationOutput, validate_input_chunk_size,
        validate_input_sample_rate,
    },
    prompt_context::prompt_context_for_segment,
    session::{SegmentContext, SessionAdapter, WireOutput},
    terminology::{rewrite_recognition_terms, rewrite_translation_terms},
};

mod asr_bias;
mod capabilities;
mod conversation_context;
mod diagnostics;
mod host_audio;
mod lan_advertiser;
mod language;
mod model_runtime;
mod model_service;
mod pipeline;
mod prompt_context;
mod scheduler;
mod sentence_assembly;
mod sentence_gate;
mod session;
mod terminology;
mod translation_outputs;
mod tts_session;
mod vision_translate;
use model_runtime::{
    NativeProviderPlan, OnnxRuntimeDiagnostic, TtsAdapter, initialize_managed_onnx_runtime,
    runtime_diagnostic,
};
use scheduler::InferenceScheduler;
use tts_session::{
    MICROPHONE_VOICE_NAME, TtsSynthesisJob, VoiceCloneCapture, VoiceLibrary,
    max_input_chars as tts_max_input_chars, run_tts_worker, split_text as split_tts_text,
};
use xr_corpus_client::CorpusClient;
use xr_corpus_protocol::{
    ContextBudgets, PrepareAsrRequest, PrepareTranslationRequest,
    SegmentContext as CorpusSegmentContext,
};

/// Complete turns awaiting the per-session worker. Awaited sends retain media
/// throughput, so a deep queue only hides overload and increases cancellation
/// cost without improving model utilization.
const INFERENCE_QUEUE_CAPACITY: usize = 4;
/// Results awaiting the only WebSocket writer. This protects backend memory
/// when a client socket stops consuming messages.
const INFERENCE_RESULT_CAPACITY: usize = 32;
/// The socket writer owns this bounded queue. Keeping it separate from model
/// results makes the WebSocket write path explicit and preserves event order.
const OUTBOUND_MESSAGE_CAPACITY: usize = 64;
/// Per-turn fan-out is additionally bounded by the global scheduler, whose
/// capacity comes from the configured model runtime.
const TRANSLATION_CONCURRENCY_PER_SESSION: usize = 2;
/// TTS is intentionally independent from the ASR/translation event pump. A
/// small queue preserves speech order while applying backpressure instead of
/// allowing long translated sessions to accumulate unbounded audio work.
const TTS_QUEUE_CAPACITY: usize = 4;

#[derive(Clone, Copy)]
struct StreamWindowContext {
    start_ms: f64,
    end_ms: f64,
    revisable: bool,
    overlap_ratio: f32,
    boundary: SegmentBoundary,
    authoritative_snapshot: bool,
    revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AudioEpoch(u64);

impl AudioEpoch {
    const INITIAL: Self = Self(0);

    fn advance(&mut self) {
        self.0 = self.0.checked_add(1).expect("audio epoch overflow");
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PipelineGeneration {
    route_epoch: RouteEpoch,
    audio_epoch: AudioEpoch,
}

#[derive(Clone)]
struct UtteranceJob {
    utterance: Utterance,
    source_start_ms: f64,
    source_end_ms: f64,
    revisable: bool,
    generation: PipelineGeneration,
    turn_id: String,
    topic_turn_id: String,
    source_language: String,
    target_language: String,
    translation_options: xrtranslate_protocol::TranslationOptions,
    speaker_id: Option<String>,
    workload: InferenceWorkload,
    enqueued_at: Instant,
    revision: u64,
}

struct TextJob {
    text: String,
    context: ContextBinding,
    generation: PipelineGeneration,
    turn_id: String,
    topic_turn_id: String,
    source_language: String,
    target_language: String,
    translation_options: xrtranslate_protocol::TranslationOptions,
    speaker_id: Option<String>,
    workload: InferenceWorkload,
    enqueued_at: Instant,
    revision: u64,
}

#[derive(Hash, PartialEq, Eq)]
struct SentenceTranslationKey {
    additional_target: Option<String>,
    asr_only: bool,
    turn_id: String,
    segment_index: u32,
    source_language: String,
    target_language: String,
    prompt_graph: String,
}

struct RevisableRecognition {
    generation: PipelineGeneration,
    audio_turn_id: String,
    logical_turn_id: String,
    source_language: String,
    target_language: String,
    speaker_id: String,
    start_ms: f64,
    transcript: RevisableTranscript,
}

struct CachedSentenceTranslation {
    source_text: String,
    result: Arc<tokio::sync::Mutex<Option<TranslationOutput>>>,
}

async fn wait_for_translations(
    pending: &mut futures_util::stream::FuturesUnordered<tokio::task::JoinHandle<()>>,
    remaining: usize,
) -> bool {
    while pending.len() > remaining {
        if pending.next().await.is_some_and(|result| result.is_err()) {
            return false;
        }
    }
    true
}

fn validate_prompt_graph_set(
    graphs: &PromptGraphSet,
) -> Result<(), xrtranslate_prompt::PromptGraphError> {
    graphs.graph.validate_for_activation()
}

enum InferenceJob {
    Utterance(UtteranceJob),
    LiveUtterance {
        job: UtteranceJob,
        input: LiveUtterance,
    },
    Text(TextJob),
    StreamEnded {
        generation: PipelineGeneration,
        turn_id: String,
    },
    /// An ordered fence. The worker emits the matching event only after every
    /// inference job queued before it has completed.
    Drain {
        generation: PipelineGeneration,
        reason: DrainReason,
    },
}

/// Prepared sentences reuse the normal corpus/translation path without
/// sending already recognized audio to ASR a second time.
enum InferenceWork {
    Queued(InferenceJob),
    Prepared(sentence_assembly::PreparedRecognition),
    Unfinished(sentence_assembly::PreparedRecognition),
    AssemblyLimit(sentence_assembly::PreparedRecognition),
    /// A terminal error follows all source/translation output already accepted
    /// from this input. Consumers may retire the session when it arrives.
    ErrorFence {
        generation: PipelineGeneration,
        message: String,
    },
}

enum InferenceEvent {
    RecognitionPreview {
        generation: PipelineGeneration,
        turn_id: String,
        text: String,
    },
    WindowObserved {
        generation: PipelineGeneration,
        text_units: usize,
    },
    /// Original ASR text and PCM, captured once before sentence assembly.
    /// This internal event never produces an extra user-visible transcript.
    RecognitionReference {
        generation: PipelineGeneration,
        source_text: String,
        samples: Vec<i16>,
    },
    Recognized {
        generation: PipelineGeneration,
        recognized: RecognizedOutput,
        segments: Vec<SegmentContext>,
        reference_samples: Option<Vec<i16>>,
    },
    TranslationActivity {
        generation: PipelineGeneration,
        activity: xrtranslate_protocol::TranslationActivity,
    },
    TranslationPreview {
        generation: PipelineGeneration,
        source_text: String,
        translated_text: String,
        context: SegmentContext,
    },
    Translation {
        generation: PipelineGeneration,
        target_language: String,
        queue_elapsed: Duration,
        asr_elapsed: Duration,
        total_elapsed: Duration,
        context: SegmentContext,
        output: Result<TranslationOutput, InferenceFailure>,
    },
    StreamEnded {
        generation: PipelineGeneration,
        turn_id: String,
    },
    Drained {
        generation: PipelineGeneration,
        reason: DrainReason,
    },
    Error {
        generation: PipelineGeneration,
        message: String,
        scope: ErrorScope,
    },
}

impl InferenceEvent {
    const fn generation(&self) -> PipelineGeneration {
        match self {
            Self::RecognitionPreview { generation, .. }
            | Self::WindowObserved { generation, .. }
            | Self::RecognitionReference { generation, .. }
            | Self::Recognized { generation, .. }
            | Self::TranslationActivity { generation, .. }
            | Self::TranslationPreview { generation, .. }
            | Self::Translation { generation, .. }
            | Self::StreamEnded { generation, .. }
            | Self::Drained { generation, .. }
            | Self::Error { generation, .. } => *generation,
        }
    }

    fn clone_reference(&self) -> Option<(&str, &[i16])> {
        match self {
            Self::RecognitionReference {
                source_text,
                samples,
                ..
            } => Some((source_text, samples)),
            Self::Recognized {
                recognized,
                reference_samples: Some(samples),
                ..
            } => Some((&recognized.source_text, samples)),
            _ => None,
        }
    }
}

/// Reserve completion before announcing work, so cancellation can always clear it
/// without blocking or spawning a task from Drop.
struct TranslationActivityGuard {
    completion: Option<mpsc::OwnedPermit<InferenceEvent>>,
    generation: PipelineGeneration,
    request_id: u64,
}

impl TranslationActivityGuard {
    async fn begin(
        events: &mpsc::Sender<InferenceEvent>,
        generation: PipelineGeneration,
    ) -> Option<Self> {
        static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
        let completion = events.clone().reserve_owned().await.ok()?;
        let request_id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        events
            .send(InferenceEvent::TranslationActivity {
                generation,
                activity: xrtranslate_protocol::TranslationActivity {
                    request_id,
                    active: true,
                },
            })
            .await
            .ok()?;
        Some(Self {
            completion: Some(completion),
            generation,
            request_id,
        })
    }
}

impl Drop for TranslationActivityGuard {
    fn drop(&mut self) {
        if let Some(completion) = self.completion.take() {
            completion.send(InferenceEvent::TranslationActivity {
                generation: self.generation,
                activity: xrtranslate_protocol::TranslationActivity {
                    request_id: self.request_id,
                    active: false,
                },
            });
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionInputState {
    Running,
    Paused,
    Draining,
}

impl SessionInputState {
    const fn accepts_audio(self) -> bool {
        matches!(self, Self::Running)
    }

    const fn accepts_controls(self) -> bool {
        !matches!(self, Self::Draining)
    }
}

struct OutboundMessage {
    generation: Option<PipelineGeneration>,
    message: Message,
}

impl OutboundMessage {
    fn current(generation: PipelineGeneration, message: Message) -> Self {
        Self {
            generation: Some(generation),
            message,
        }
    }

    fn independent(message: Message) -> Self {
        Self {
            generation: None,
            message,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "xrtranslate-backend",
    version,
    about = "Native XRTranslate backend"
)]
struct Arguments {
    #[command(subcommand)]
    command: Option<diagnostics::Command>,
    /// Path to the compatibility config.json file.
    #[arg(long, default_value = "config.json")]
    config: std::path::PathBuf,
    /// Start and own the two local llama.cpp model servers for this backend.
    ///
    /// Leave this off when local model endpoints are managed by another process.
    #[arg(long)]
    manage_llama_servers: bool,
    /// Maximum time to wait for managed llama-server instances to report ready.
    #[arg(long, default_value_t = 120)]
    model_start_timeout_seconds: u64,
    #[arg(long, default_value = "http://127.0.0.1:7766")]
    corpus_url: String,
}

struct ActiveDeviceEntry {
    summary: xrtranslate_protocol::ConnectedDeviceSummary,
    disconnect_tx: watch::Sender<bool>,
}

#[derive(Clone)]
struct BackendState {
    config: AppConfig,
    model_plan: Arc<NativeProviderPlan>,
    corpus_client: CorpusClient,
    contexts: ContextRegistry,
    project_root: PathBuf,
    runtime_root: PathBuf,
    identity: Arc<tokio::sync::RwLock<xrtranslate_config::ServerIdentity>>,
    lan_advertiser: Option<Arc<lan_advertiser::LanAdvertiser>>,
    connected_devices: Arc<tokio::sync::RwLock<HashMap<u64, ActiveDeviceEntry>>>,
    live_vad_defaults: Arc<watch::Sender<xrtranslate_protocol::HostVadDefaultsUpdate>>,
    onnx_runtime: Arc<tokio::sync::OnceCell<()>>,
    translation_service: model_service::ModelService,
    audio_runtime: Arc<tokio::sync::OnceCell<model_service::ModelService>>,
    text_inference: Arc<tokio::sync::OnceCell<NativeInference>>,
    agent_runtime: Arc<tokio::sync::OnceCell<Option<capabilities::TextResources>>>,
    speech_runtime: Arc<tokio::sync::OnceCell<capabilities::SpeechResources>>,
    manage_models: bool,
    model_start_timeout: u64,
    next_session_id: Arc<AtomicU64>,
    inference_scheduler: InferenceScheduler,
}

#[tokio::main]
async fn main() {
    if let Err(error) = run_backend().await {
        eprintln!("[XRTRANSLATE_STARTUP_ERROR] {error}");
        std::process::exit(1);
    }
}

async fn run_backend() -> Result<(), Box<dyn std::error::Error>> {
    let args = Arguments::parse();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(format!(
            "warn,xrtranslate_backend=info,xrtranslate_inference::http=info,{}",
            std::env::var("RUST_LOG").unwrap_or_default(),
        )))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .init();

    if let Some(command) = &args.command {
        return diagnostics::run(&args, command).await;
    }
    #[cfg(windows)]
    if let Err(error) = xrtranslate_supervisor::configure_inference_performance() {
        warn!(%error, "Could not set inference process performance policy");
    }
    info!("XRTranslate backend started");
    let configured_root = args
        .config
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let project_root = std::path::absolute(&configured_root).unwrap_or(configured_root);
    let config = AppConfig::from_path_with_user_config(&args.config, &project_root)?;
    let mut model_plan = NativeProviderPlan::resolve(&config, &project_root)?;
    model_plan.check_capability_assets(xrtranslate_assets::ModelCapability::Translation)?;
    let corpus_client = CorpusClient::new(&args.corpus_url)?;
    let corpus_health = corpus_client.ensure_compatible().await?;
    info!(
        count = corpus_health.corpus_count,
        api_version = corpus_health.api_version,
        "connected to XR Corpus"
    );
    if args.manage_llama_servers {
        assign_managed_ports(&mut model_plan)?;
    }
    let model_plan = Arc::new(model_plan);
    let translation_service = model_service::ModelService::new(
        Arc::clone(&model_plan),
        xrtranslate_assets::ModelCapability::Translation,
        args.model_start_timeout_seconds,
        args.manage_llama_servers,
    );
    if args.manage_llama_servers {
        drop(translation_service.acquire().await?);
    }
    let address = format!("{}:{}", config.server.host, config.server.port);
    let inference_scheduler = InferenceScheduler::new(
        usize::from(model_plan.asr_runtime().parallel_slots),
        usize::from(model_plan.translation_runtime().parallel_slots),
    );
    configure_inference_parallelism(
        &inference_scheduler,
        &model_plan,
        config.model_manager.parallel_inference,
    );
    let contexts =
        ContextRegistry::new(model_plan.translation_runtime().context_window_tokens as usize);
    let runtime_root = config.runtime_layout(&project_root).runtime_root().to_path_buf();
    let server_identity = xrtranslate_config::ServerIdentity::load_or_create(&runtime_root)?;
    let lan_advertiser = if xrtranslate_config::is_lan_host(&config.server.host) {
        match lan_advertiser::LanAdvertiser::start(&server_identity, config.server.port) {
            Ok(advertiser) => Some(Arc::new(advertiser)),
            Err(error) => {
                warn!(%error, "Continuing without LAN mDNS advertisement");
                None
            }
        }
    } else {
        None
    };
    let initial_vad_defaults = load_initial_host_vad_defaults(&runtime_root, &config);
    let (live_vad_tx, _) = watch::channel(initial_vad_defaults);
    let state = BackendState {
        config,
        model_plan,
        corpus_client,
        contexts,
        project_root,
        runtime_root,
        identity: Arc::new(tokio::sync::RwLock::new(server_identity)),
        lan_advertiser,
        connected_devices: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        live_vad_defaults: Arc::new(live_vad_tx),
        onnx_runtime: Arc::new(tokio::sync::OnceCell::new()),
        translation_service,
        audio_runtime: Arc::new(tokio::sync::OnceCell::new()),
        text_inference: Arc::new(tokio::sync::OnceCell::new()),
        agent_runtime: Arc::new(tokio::sync::OnceCell::new()),
        speech_runtime: Arc::new(tokio::sync::OnceCell::new()),
        manage_models: args.manage_llama_servers,
        model_start_timeout: args.model_start_timeout_seconds,
        next_session_id: Arc::new(AtomicU64::new(1)),
        inference_scheduler,
    };
    let app = Router::new()
        .route("/healthz", get(health))
        .route("/audio/devices", get(list_audio_devices))
        .route(
            "/audio/segmentation-defaults",
            axum::routing::put(update_segmentation_defaults),
        )
        .route("/devices", get(list_connected_devices))
        .route(
            "/devices/{session_id}",
            axum::routing::delete(disconnect_device),
        )
        .route("/server/identity", axum::routing::put(update_server_identity))
        .route(
            "/inference/parallel",
            axum::routing::put(set_inference_parallelism),
        )
        .route(
            "/diagnostics/requests",
            get(model_request_history).delete(model_request_history),
        )
        .route(
            "/ask",
            axum::routing::post(ask).layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/agent/image",
            axum::routing::post(agent_image)
                .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/vision/translate",
            axum::routing::post(vision_translate::handle)
                .layer(axum::extract::DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/tts/synthesize",
            axum::routing::post(tts_session::synthesize),
        )
        .route(
            "/tts/voice",
            get(tts_session::voice_status).post(tts_session::select_voice),
        )
        .route("/ws", get(websocket))
        .route(
            "/tts/reference/transcribe",
            axum::routing::post(tts_session::transcribe_reference),
        )
        .route(
            "/tts/reference/session/{session}",
            axum::routing::delete(tts_session::release_reference_session),
        )
        .route("/integrations/vrcx/status", get(vrcx_status))
        .with_state(state.clone());

    let listener = TcpListener::bind(&address).await?;
    info!(%address, "native backend transport is listening");
    let serve_result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    state.shutdown_models().await;
    serve_result?;
    Ok(())
}

async fn list_audio_devices() -> Json<xrtranslate_protocol::RemoteAudioDevicesResponse> {
    let payload = tokio::task::spawn_blocking(host_audio::list_host_audio_devices)
        .await
        .unwrap_or_default();
    Json(payload)
}

async fn health(State(state): State<BackendState>) -> Json<xrtranslate_protocol::HealthResponse> {
    let identity = state.identity.read().await;
    let asr = state
        .model_plan
        .check_capability_assets(xrtranslate_assets::ModelCapability::Asr)
        .is_ok();
    let translation = state
        .model_plan
        .check_capability_assets(xrtranslate_assets::ModelCapability::Translation)
        .is_ok();
    let tts_provider = state.config.tts.provider.trim();
    let tts = !tts_provider.is_empty() && tts_provider != "none";
    let vision_vlm = state.config.for_agent().ok().flatten().is_some()
        || state.model_plan.translation_supports_ask().unwrap_or(false);
    Json(xrtranslate_protocol::HealthResponse {
        status: "ok".to_owned(),
        runtime: "native-gguf".to_owned(),
        protocol_version: xrtranslate_protocol::PROTOCOL_VERSION,
        instance_id: identity.instance_id.clone(),
        display_name: identity.display_name.clone(),
        platform: std::env::consts::OS.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: xrtranslate_protocol::HealthCapabilities {
            asr,
            translation,
            tts,
            vision_vlm,
        },
    })
}

async fn list_connected_devices(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    State(state): State<BackendState>,
) -> impl IntoResponse {
    if !peer.ip().is_loopback() {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    let devices = state.connected_devices.read().await;
    let mut summaries: Vec<_> = devices.values().map(|entry| entry.summary.clone()).collect();
    summaries.sort_by_key(|entry| entry.session_id);
    Json(summaries).into_response()
}

async fn disconnect_device(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    State(state): State<BackendState>,
    axum::extract::Path(target_session_id): axum::extract::Path<u64>,
) -> axum::http::StatusCode {
    if !peer.ip().is_loopback() {
        return axum::http::StatusCode::FORBIDDEN;
    }
    let devices = state.connected_devices.read().await;
    if let Some(entry) = devices.get(&target_session_id) {
        entry.disconnect_tx.send_replace(true);
        axum::http::StatusCode::NO_CONTENT
    } else {
        axum::http::StatusCode::NOT_FOUND
    }
}

async fn update_server_identity(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    State(state): State<BackendState>,
    Json(update): Json<xrtranslate_protocol::ServerIdentityUpdate>,
) -> impl IntoResponse {
    if !peer.ip().is_loopback() {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    let trimmed = update.display_name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Display name must be 1..=64 characters"})),
        )
            .into_response();
    }
    let updated = {
        let mut identity = state.identity.write().await;
        identity.display_name = trimmed.to_owned();
        if let Err(error) = identity.save(&state.runtime_root) {
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": error.to_string()})),
            )
                .into_response();
        }
        identity.clone()
    };
    if let Some(advertiser) = &state.lan_advertiser
        && let Err(error) = advertiser.update_identity(&updated)
    {
        warn!(%error, "Failed to update LAN mDNS advertisement name");
    }
    axum::http::StatusCode::NO_CONTENT.into_response()
}

fn load_initial_host_vad_defaults(
    runtime_root: &std::path::Path,
    config: &AppConfig,
) -> xrtranslate_protocol::HostVadDefaultsUpdate {
    let fallback_threshold = (config.asr.vad_threshold as f32).clamp(0.05, 0.95);
    let fallback_silence = config.asr.vad_silence_ms.clamp(96, 2_000);
    let mut defaults = xrtranslate_protocol::HostVadDefaultsUpdate {
        microphone_vad_threshold: fallback_threshold,
        microphone_vad_silence_ms: fallback_silence,
        system_audio_vad_threshold: fallback_threshold,
        system_audio_vad_silence_ms: fallback_silence,
    };
    let settings_path = runtime_root.join("rust-client-settings.json");
    if let Ok(bytes) = std::fs::read(&settings_path)
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        let map_profile = |entry: &serde_json::Value| -> Option<(f32, u32)> {
            let noise = entry.get("background_noise")?.as_f64()? as f32;
            let pause = entry.get("pause_tolerance")?.as_f64()? as f32;
            let threshold = noise.clamp(0.2, 0.8);
            let silence_ms = (140.0 + pause.clamp(0.0, 1.0) * 800.0).round() as u32;
            Some((threshold, silence_ms))
        };
        if let Some((t, s)) = value.get("microphone_recognition").and_then(map_profile) {
            defaults.microphone_vad_threshold = t;
            defaults.microphone_vad_silence_ms = s;
        }
        if let Some((t, s)) = value.get("loopback_recognition").and_then(map_profile) {
            defaults.system_audio_vad_threshold = t;
            defaults.system_audio_vad_silence_ms = s;
        }
    }
    defaults
}

async fn update_segmentation_defaults(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    State(state): State<BackendState>,
    Json(update): Json<xrtranslate_protocol::HostVadDefaultsUpdate>,
) -> impl IntoResponse {
    if !peer.ip().is_loopback() {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    let valid_thresh = |v: f32| v.is_finite() && (0.05..=0.95).contains(&v);
    let valid_ms = |ms: u32| (96..=2_000).contains(&ms);
    if !valid_thresh(update.microphone_vad_threshold)
        || !valid_thresh(update.system_audio_vad_threshold)
        || !valid_ms(update.microphone_vad_silence_ms)
        || !valid_ms(update.system_audio_vad_silence_ms)
    {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid VAD threshold or silence range"})),
        )
            .into_response();
    }
    state.live_vad_defaults.send_replace(update);
    axum::http::StatusCode::NO_CONTENT.into_response()
}

fn configure_inference_parallelism(
    scheduler: &InferenceScheduler,
    plan: &NativeProviderPlan,
    enabled: bool,
) {
    let local_pair = plan.asr_uses_llama_server() && plan.translation_uses_llama_server();
    scheduler.set_parallel(enabled || !local_pair);
}

async fn set_inference_parallelism(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    State(state): State<BackendState>,
    Json(enabled): Json<bool>,
) -> axum::http::StatusCode {
    if !peer.ip().is_loopback() {
        return axum::http::StatusCode::FORBIDDEN;
    }
    configure_inference_parallelism(&state.inference_scheduler, &state.model_plan, enabled);
    info!(parallel = enabled, "Local inference scheduling updated");
    axum::http::StatusCode::NO_CONTENT
}

async fn model_request_history(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    method: axum::http::Method,
) -> impl IntoResponse {
    // Full prompts belong to the local user, not other devices on the network.
    if !peer.ip().is_loopback() {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    if method == axum::http::Method::DELETE {
        xrtranslate_inference::diagnostics::clear_requests();
    }
    Json(xrtranslate_inference::diagnostics::requests()).into_response()
}

async fn agent_image(
    State(state): State<BackendState>,
    Json(request): Json<xrtranslate_protocol::image::AgentImageRequest>,
) -> impl IntoResponse {
    use axum::http::StatusCode;
    if let Err(error) = request.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(xrtranslate_protocol::AskError::from(error)),
        )
            .into_response();
    }
    let result = async {
        let inference = state
            .prepare_text(xrtranslate_protocol::AskTarget::Agent)
            .await?;
        inference
            .agent_image(&request)
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    match result {
        Ok(png) => Json(serde_json::json!({"png":png})).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(xrtranslate_protocol::AskError::from(error)),
        )
            .into_response(),
    }
}

async fn ask(
    State(state): State<BackendState>,
    Json(request): Json<xrtranslate_protocol::AskRequest>,
) -> impl IntoResponse {
    let target = request.target();
    let response_schema = request.response_schema().cloned();
    let (messages, agent_turn) = match request {
        xrtranslate_protocol::AskRequest::AgentTurn {
            messages,
            agent_turn,
        } => (messages, Some(agent_turn)),
        other => (other.into_messages(), None),
    };
    if messages.is_empty()
        || messages
            .iter()
            .any(|message| message.content.trim().is_empty())
    {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Ask requires nonempty messages"})),
        )
            .into_response();
    }
    let result = async {
        let started = Instant::now();
        let inference = state.prepare_text(target).await?;
        let prepare_ms = started.elapsed().as_millis();
        let queued = Instant::now();
        let _permit = state
            .inference_scheduler
            .acquire_translation(InferenceWorkload::Offline)
            .await;
        tracing::info!(
            ?target,
            prepare_ms,
            queue_ms = queued.elapsed().as_millis(),
            "Instruction request ready"
        );
        inference
            .ask(&messages, response_schema.as_ref(), agent_turn.as_ref())
            .await
            .map_err(|error| xrtranslate_protocol::AskError {
                invalid_output: error.is_rejected_output(),
                retryable: error.is_retryable(),
                error: format!("Ask failed: {error}"),
            })
    }
    .await;
    match result {
        Ok(text) => Json(xrtranslate_protocol::AskResponse { text }).into_response(),
        Err(error) => (axum::http::StatusCode::BAD_GATEWAY, Json(error)).into_response(),
    }
}

async fn vrcx_status(State(state): State<BackendState>) -> impl IntoResponse {
    match state.corpus_client.vrcx_status().await {
        Ok(status) => (axum::http::StatusCode::OK, Json(status)).into_response(),
        Err(error) => (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Default, Deserialize)]
struct SessionOptions {
    #[serde(default)]
    text_only: bool,
    /// Speech output is independent of the input mode. Text-only plugin jobs
    /// leave this off so they do not load a speech model or require a voice.
    #[serde(default)]
    tts: bool,
    #[serde(default)]
    input_source: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    client_platform: String,
}

async fn websocket(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    State(state): State<BackendState>,
    upgrade: WebSocketUpgrade,
    Query(options): Query<SessionOptions>,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| serve_session(socket, state, options, peer))
}

struct ConnectedDeviceGuard {
    devices: Arc<tokio::sync::RwLock<HashMap<u64, ActiveDeviceEntry>>>,
    session_id: u64,
    registered: bool,
}

impl Drop for ConnectedDeviceGuard {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        if let Ok(mut devices) = self.devices.try_write() {
            devices.remove(&self.session_id);
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let devices = Arc::clone(&self.devices);
            let session_id = self.session_id;
            handle.spawn(async move {
                devices.write().await.remove(&session_id);
            });
        }
    }
}

async fn serve_session(
    socket: WebSocket,
    state: BackendState,
    options: SessionOptions,
    peer: SocketAddr,
) {
    let text_only = options.text_only;
    let speech_requested = !text_only || options.tts;
    let input_source = if options.input_source.is_empty() {
        if text_only { "text" } else { "microphone" }.to_owned()
    } else {
        options.input_source
    };
    let (task_context_sender, task_context_receiver) = watch::channel(ContextBinding::default());
    let session_id = state.next_session_id.fetch_add(1, Ordering::Relaxed);
    let (disconnect_tx, mut host_disconnect_rx) = watch::channel(false);
    let track_device = !options.client_platform.trim().is_empty() || !peer.ip().is_loopback();
    let _device_guard = ConnectedDeviceGuard {
        devices: Arc::clone(&state.connected_devices),
        session_id,
        registered: track_device,
    };
    let mut session = match SessionAdapter::new(
        &state.config.translation.source_lang,
        &state.config.translation.target_lang,
    ) {
        Ok(session) => session,
        Err(error) => {
            warn!(%session_id, %error, "invalid session route");
            return;
        }
    };
    let mut generation = PipelineGeneration {
        route_epoch: session.route_epoch(),
        audio_epoch: AudioEpoch::INITIAL,
    };
    let (generation_sender, generation_receiver) = watch::channel(generation);
    let (socket_writer, mut reader) = socket.split();
    let (outbound_sender, outbound_receiver) = mpsc::channel(OUTBOUND_MESSAGE_CAPACITY);
    let writer_task = tokio::spawn(run_websocket_writer(
        socket_writer,
        outbound_receiver,
        generation_receiver.clone(),
    ));
    let mut _audio_model_lease = None;
    let mut _translation_model_lease = None;
    let mut pipeline = if text_only {
        None
    } else {
        let audio_lease = match state.prepare_audio().await {
            Ok(lease) => lease,
            Err(error) => {
                reject_session(error, outbound_sender, reader, writer_task).await;
                return;
            }
        };
        let translation_lease = match state.translation_service.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                reject_session(error, outbound_sender, reader, writer_task).await;
                return;
            }
        };
        _audio_model_lease = Some(audio_lease);
        _translation_model_lease = Some(translation_lease);
        match NativePipeline::new(&state.config, &state.project_root, &state.model_plan) {
            Ok(mut pipeline) => {
                let defaults = *state.live_vad_defaults.borrow();
                pipeline.update_live_vad_defaults(
                    defaults.microphone_vad_threshold,
                    defaults.microphone_vad_silence_ms,
                    InferenceWorkload::Realtime,
                );
                Some(pipeline)
            }
            Err(error) => {
                reject_session(error, outbound_sender, reader, writer_task).await;
                return;
            }
        }
    };
    let inference = match &pipeline {
        Some(pipeline) => Ok(pipeline.inference()),
        None => NativeInference::for_text(&state.model_plan),
    };
    let inference = match inference {
        Ok(inference) => inference,
        Err(error) => {
            reject_session(error, outbound_sender, reader, writer_task).await;
            return;
        }
    };
    let mut audio_route_valid = !text_only
        && state
            .model_plan
            .language_capabilities
            .select(session.source_lang(), session.target_lang())
            .is_ok();
    let mut input_format = PcmFormat::mono_s16le(state.config.audio.sample_rate);
    let speaker_available = inference.speaker_is_available();
    let speaker_recognition_enabled = Arc::new(AtomicBool::new(false));
    let speaker_separation_mode = Arc::new(AtomicU8::new(encode_speaker_separation(
        SpeakerSeparation::Balanced,
    )));
    let speaker_state_revision = Arc::new(AtomicU64::new(0));

    let (job_sender, job_receiver) = mpsc::channel(INFERENCE_QUEUE_CAPACITY);
    let (result_sender, mut result_receiver) = mpsc::channel(INFERENCE_RESULT_CAPACITY);
    let prompt_graphs = Arc::new(tokio::sync::RwLock::new(PromptGraphSet {
        graph: PromptNodeGraph::builtin_default(),
    }));
    let speech = if !speech_requested {
        None
    } else {
        match state.prepare_speech().await {
            Ok(resources) => Some(resources),
            Err(error) => {
                reject_session(error, outbound_sender, reader, writer_task).await;
                return;
            }
        }
    };
    let (prompt_trace_sender, mut prompt_trace_receiver) = watch::channel(None);
    let on_demand_translation = text_only.then(|| state.translation_service.clone());
    let worker = tokio::spawn(run_inference_worker(
        inference,
        on_demand_translation,
        job_receiver,
        result_sender,
        generation_receiver.clone(),
        state.corpus_client.clone(),
        task_context_receiver,
        format!("session-{session_id}"),
        input_source,
        state.inference_scheduler.clone(),
        Arc::clone(&speaker_recognition_enabled),
        Arc::clone(&speaker_separation_mode),
        Arc::clone(&speaker_state_revision),
        Arc::clone(&prompt_graphs),
        prompt_trace_sender,
    ));
    let mut job_sender = Some(job_sender);
    let mut queued_inference_jobs = VecDeque::new();
    let mut input_state = SessionInputState::Running;
    let mut result_open = true;
    let mut prompt_trace_open = true;
    let mut graceful_shutdown = false;
    let mut next_utterance_sequence = 1_u64;
    let mut workload = InferenceWorkload::Realtime;
    let voices = speech.map(|resources| &resources.voices);
    let tts = speech.and_then(|resources| resources.tts.clone());
    info!(
        session_id, text_only, speech_requested, tts_available = tts.is_some(),
        provider = %state.config.tts.provider, "session initialized"
    );
    let (tts_job_sender, tts_job_receiver) = mpsc::channel(TTS_QUEUE_CAPACITY);
    let (tts_result_sender, mut tts_result_receiver) = mpsc::channel(TTS_QUEUE_CAPACITY);
    let (tts_epoch_sender, tts_epoch_receiver) = watch::channel(session.tts_epoch());
    let mut tts_worker = tts.clone().map(|adapter| {
        tokio::spawn(run_tts_worker(
            adapter,
            tts_job_receiver,
            tts_result_sender,
            generation_receiver,
            tts_epoch_receiver,
        ))
    });
    let tts_job_sender = tts.as_ref().map(|_| tts_job_sender);
    let mut tts_result_open = tts_worker.is_some();
    let mut pending_tts_jobs = 0_usize;
    let mut queued_tts_jobs = VecDeque::new();
    let mut pending_drain = None;
    let mut clone_capture = VoiceCloneCapture::from_config(&state.config);
    let (clone_sender, mut clone_results) = mpsc::channel::<Result<(), String>>(1);
    let mut clone_registering = false;
    let tts_max_input_chars = tts_max_input_chars(&state.config);
    let mut audio_source = xrtranslate_protocol::AudioSource::Microphone;

    if send_event(
        &outbound_sender,
        None,
        ServerEvent::SessionReady(SessionReady {
            session_id: format!("native-{session_id}"),
            source_lang: session.source_lang().into(),
            target_lang: session.target_lang().into(),
            tts_backend: speech.and_then(|resources| resources.diagnostic.backend.clone()),
            tts_cuda_version: speech
                .and_then(|resources| resources.diagnostic.cuda_version.clone()),
        }),
    )
    .await
    .is_err()
    {
        return;
    }

    if track_device {
        let connected_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
        let client_name = if options.client_name.trim().is_empty() {
            peer.ip().to_string()
        } else {
            options.client_name.trim().to_owned()
        };
        let client_platform = if options.client_platform.trim().is_empty() {
            "remote".to_owned()
        } else {
            options.client_platform.trim().to_owned()
        };
        state.connected_devices.write().await.insert(
            session_id,
            ActiveDeviceEntry {
                summary: xrtranslate_protocol::ConnectedDeviceSummary {
                    session_id,
                    client_id: options.client_id.trim().to_owned(),
                    client_name,
                    client_platform,
                    peer_ip: peer.ip().to_string(),
                    source_lang: session.source_lang().to_owned(),
                    target_lang: session.target_lang().to_owned(),
                    active_capture: !text_only,
                    connected_ms,
                },
                disconnect_tx,
            },
        );
    }

    let (host_pcm_tx, mut host_pcm_rx) = mpsc::channel::<Vec<u8>>(64);
    let mut active_host_audio: Option<host_audio::HostAudioStreamHandle> = None;
    let mut live_vad_rx = state.live_vad_defaults.subscribe();
    let mut session_explicit_vad_threshold: Option<f32> = None;
    let mut session_explicit_vad_silence_ms: Option<u32> = None;

    'session: loop {
        if input_state == SessionInputState::Draining && queued_inference_jobs.is_empty() {
            job_sender.take();
        }
        tokio::select! {
            Ok(()) = live_vad_rx.changed() => {
                let defaults = *live_vad_rx.borrow_and_update();
                if let Some(pipeline) = &mut pipeline
                    && (session_explicit_vad_threshold.is_none()
                        || session_explicit_vad_silence_ms.is_none())
                {
                    let (def_thresh, def_silence) =
                        if audio_source == xrtranslate_protocol::AudioSource::SystemAudio {
                            (
                                defaults.system_audio_vad_threshold,
                                defaults.system_audio_vad_silence_ms,
                            )
                        } else {
                            (
                                defaults.microphone_vad_threshold,
                                defaults.microphone_vad_silence_ms,
                            )
                        };
                    pipeline.update_live_vad_defaults(
                        session_explicit_vad_threshold.unwrap_or(def_thresh),
                        session_explicit_vad_silence_ms.unwrap_or(def_silence),
                        workload,
                    );
                }
            }
            Some(host_pcm) = host_pcm_rx.recv(), if active_host_audio.is_some() => {
                let Some(pipeline) = &mut pipeline else { continue; };
                if !audio_route_valid || !input_state.accepts_audio() {
                    continue;
                }
                if let Ok(frame) = PcmFrame::new(host_pcm, PcmFormat::mono_s16le(16_000)) {
                    match audio_processing_work(pipeline.is_vocal(), || pipeline.push_pcm(frame.as_bytes())) {
                        Ok(utterances) => {
                            let mut vad_send_failed = false;
                            for active in pipeline.take_vad_transitions() {
                                if send_event(
                                    &outbound_sender,
                                    Some(generation),
                                    ServerEvent::VadActivity(VadActivity { active }),
                                )
                                .await
                                .is_err()
                                {
                                    vad_send_failed = true;
                                    break;
                                }
                            }
                            if vad_send_failed {
                                break;
                            }
                            if let Err(error) = enqueue_utterances(
                                &mut queued_inference_jobs,
                                &session,
                                generation,
                                workload,
                                utterances,
                                &mut next_utterance_sequence,
                            ) && send_error(&outbound_sender, error).await.is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            if send_error(&outbound_sender, error).await.is_err() || pipeline.is_vocal() {
                                break;
                            }
                        }
                    }
                }
            }
            changed = host_disconnect_rx.changed() => {
                if changed.is_ok() && *host_disconnect_rx.borrow_and_update() {
                    info!(%session_id, "session disconnected by host");
                    let _ = outbound_sender
                        .send(OutboundMessage::independent(Message::Close(Some(
                            axum::extract::ws::CloseFrame {
                                code: xrtranslate_protocol::WS_CLOSE_DISCONNECTED_BY_HOST,
                                reason: xrtranslate_protocol::WS_CLOSE_REASON_DISCONNECTED_BY_HOST
                                    .into(),
                            },
                        ))))
                        .await;
                    graceful_shutdown = false;
                    break 'session;
                }
            }
            Some(registration) = clone_results.recv(), if clone_registering => {
                clone_registering = false;
                clone_capture.ready = voices.is_some_and(|voices| voices.status().personal_available);
                let (phase, message) = match registration {
                    Ok(()) => {
                        info!(%session_id, voice = MICROPHONE_VOICE_NAME, "TTS voice clone registered");
                        (VoiceClonePhase::Ready, None)
                    }
                    Err(message) => (VoiceClonePhase::Failed, Some(message)),
                };
                if send_event(&outbound_sender, Some(generation), ServerEvent::VoiceCloneState(VoiceCloneState {
                    state: phase, collected_seconds: 0.0,
                    required_seconds: clone_capture.minimum_samples as f32 / SAMPLE_RATE_HZ as f32,
                    message,
                })).await.is_err() { break; }
            }
            changed = prompt_trace_receiver.changed(), if prompt_trace_open => {
                if changed.is_err() {
                    prompt_trace_open = false;
                    continue;
                }
                let current = prompt_trace_receiver.borrow_and_update().clone();
                if send_prompt_trace(&outbound_sender, generation, current).await.is_err() {
                    break;
                }
            }
            permit = async { job_sender.as_ref().unwrap().reserve().await },
                if job_sender.is_some() && !queued_inference_jobs.is_empty() => {
                let Ok(permit) = permit else {
                    // A worker can close its input after queuing a final source
                    // preview and diagnostic. Drain those results before closing
                    // the socket; a full input queue must not hide the error.
                    queued_inference_jobs.clear();
                    input_state = SessionInputState::Draining;
                    continue;
                };
                permit.send(queued_inference_jobs.pop_front().unwrap());
            }
            result = result_receiver.recv(), if result_open && queued_tts_jobs.len() < TTS_QUEUE_CAPACITY => {
                // A finite task can finish before the watch branch is polled.
                // Its request must reach the client before the final result.
                if prompt_trace_receiver.borrow().has_changed() {
                    let current = prompt_trace_receiver.borrow_and_update().clone();
                    if send_prompt_trace(&outbound_sender, generation, current).await.is_err() {
                        break;
                    }
                }
                let Some(result) = result else {
                    result_open = false;
                    queued_inference_jobs.clear();
                    input_state = SessionInputState::Draining;
                    if pending_tts_jobs == 0 {
                        graceful_shutdown = true;
                        break;
                    }
                    continue;
                };
                let drained = match &result {
                    InferenceEvent::Drained { reason, .. } => Some(*reason),
                    _ => None,
                };
                if let InferenceEvent::WindowObserved { text_units, .. } = &result {
                    if let Some(pipeline) = &mut pipeline { pipeline.observe_text_density(*text_units); }
                }
                if result.generation() == generation
                    && let Some((source_text, samples)) = result.clone_reference()
                    && clone_capture.armed
                    && audio_source == AudioSource::Microphone
                {
                    let remaining = clone_capture.maximum_samples.saturating_sub(clone_capture.samples.len());
                    clone_capture.samples.extend_from_slice(&samples[..samples.len().min(remaining)]);
                    if !source_text.trim().is_empty() {
                        clone_capture.transcript.push(source_text.trim().to_owned());
                    }
                    let collected = clone_capture.collected_seconds();
                    if send_event(&outbound_sender, Some(generation), ServerEvent::VoiceCloneState(VoiceCloneState {
                        state: VoiceClonePhase::Collecting,
                        collected_seconds: collected,
                        required_seconds: clone_capture.minimum_samples as f32 / SAMPLE_RATE_HZ as f32,
                        message: None,
                    })).await.is_err() { break; }
                    if clone_capture.samples.len() >= clone_capture.minimum_samples {
                        let samples = std::mem::take(&mut clone_capture.samples);
                        let transcript = std::mem::take(&mut clone_capture.transcript).join(" ");
                        clone_capture.armed = false;
                        let registering = VoiceCloneState { state: VoiceClonePhase::Registering, collected_seconds: collected, required_seconds: clone_capture.minimum_samples as f32 / SAMPLE_RATE_HZ as f32, message: None };
                        if send_event(&outbound_sender, Some(generation), ServerEvent::VoiceCloneState(registering)).await.is_err() { break; }
                        let pcm = samples.into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>();
                        clone_registering = true;
                        clone_capture.clear_capture();
                        let voices = voices.cloned();
                        let clone_sender = clone_sender.clone();
                        // Enrollment may take seconds; keep live recognition and translation running.
                        tokio::spawn(async move {
                            let registration = match pcm16_mono_16khz_to_wav(&pcm) {
                                Ok(wav) => match voices {
                                    Some(voices) => voices.register_personal(wav, &transcript).await,
                                    None => Err("Voice cloning requires an audio session".into()),
                                },
                                Err(error) => Err(error.to_string()),
                            };
                            let _ = clone_sender.send(registration).await;
                        });
                    }
                }
                let (active_voice, voice_ready) = voices.map_or((String::new(), false), |voices| voices.active_voice());
                match handle_inference_event(
                    &outbound_sender,
                    &mut session,
                    generation,
                    result,
                    tts.as_ref(),
                    tts_job_sender.as_ref().map(|_| &mut queued_tts_jobs),
                    &active_voice,
                    voice_ready,
                    tts_max_input_chars,
                ).await {
                    Ok(true) => pending_tts_jobs += 1,
                    Ok(false) => {}
                    Err(_) => break,
                }
                if let Some(reason) = drained {
                    if pending_tts_jobs == 0 {
                        if send_event(
                            &outbound_sender,
                            Some(generation),
                            ServerEvent::PipelineDrained(PipelineDrained { reason }),
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                        if reason != DrainReason::Paused {
                            graceful_shutdown = true;
                            break;
                        }
                    } else {
                        pending_drain = Some(reason);
                    }
                }
            }
            // Reserving in the event pump keeps TTS results flowing even when
            // synthesis is slower than translation and its input queue is full.
            permit = async { tts_job_sender.as_ref().unwrap().reserve().await },
                if tts_job_sender.is_some() && !queued_tts_jobs.is_empty() => {
                let Ok(permit) = permit else { break };
                permit.send(queued_tts_jobs.pop_front().unwrap());
            }
            tts_result = tts_result_receiver.recv(), if tts_result_open => {
                let Some(tts_result) = tts_result else {
                    tts_result_open = false;
                    continue;
                };
                if tts_result.finished {
                    pending_tts_jobs = pending_tts_jobs.saturating_sub(1);
                }
                if tts_result.generation == generation
                    && tts_result.tts_epoch == session.tts_epoch()
                {
                    match tts_result.output {
                        Ok(Some(audio)) => {
                            if session
                                .submit_tts_audio(
                                    tts_result.generation.route_epoch,
                                    tts_result.tts_epoch,
                                    audio.bytes,
                                )
                                .unwrap_or(false)
                            {
                                if send_session_output(&outbound_sender, &mut session, generation)
                                    .await
                                    .is_err()
                                {
                                    break 'session;
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            if send_scoped_error(
                                &outbound_sender,
                                generation,
                                format!("TTS failed: {error}"),
                                ErrorScope::Request,
                            )
                            .await
                            .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                if pending_tts_jobs == 0
                    && let Some(reason) = pending_drain.take()
                {
                    if send_event(
                        &outbound_sender,
                        Some(generation),
                        ServerEvent::PipelineDrained(PipelineDrained { reason }),
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                    if reason != DrainReason::Paused {
                        graceful_shutdown = true;
                        break;
                    }
                }
                if !result_open && pending_tts_jobs == 0 {
                    graceful_shutdown = true;
                    break;
                }
            }
            // One validated audio frame can produce a small batch; consume it
            // atomically, then stop reading until bounded worker capacity returns.
            frame = reader.next(), if input_state.accepts_controls()
                && queued_inference_jobs.len() < INFERENCE_QUEUE_CAPACITY => {
                let Some(frame) = frame else {
                    break;
                };
                let Ok(frame) = frame else {
                    break;
                };
                match frame {
                    Message::Text(text) => match serde_json::from_str::<ClientControl>(&text) {
                        Ok(ClientControl::Action(ActionControl::SessionConfig {
                            source_lang: source,
                            target_lang: target,
                            sample_rate,
                            prompt_graphs: graphs,
                            translation_options,
                            context,
                        })) => {
                            if let Some(graphs) = graphs {
                                if let Err(error) = validate_prompt_graph_set(&graphs) {
                                    if send_error(
                                        &outbound_sender,
                                        format!("Invalid prompt graph: {error}"),
                                    )
                                    .await
                                    .is_err()
                                    {
                                        break;
                                    }
                                    continue;
                                }
                                *prompt_graphs.write().await = graphs;
                            }
                            if let Some(sample_rate) = sample_rate {
                                if let Err(error) = validate_input_sample_rate(sample_rate) {
                                    if send_error(&outbound_sender, error).await.is_err() {
                                        break;
                                    }
                                    continue;
                                }
                                input_format = PcmFormat::mono_s16le(sample_rate);
                            }
                            if let Err(error) = state.model_plan.language_capabilities.for_text()
                                .select_with_options(&source, &target, translation_options.additional_target_lang.as_deref(), translation_options.asr_only)
                                .and_then(|selection| {
                                    let (source, target) = selection.wire();
                                    session.set_route(&source, &target)
                                }) {
                                audio_route_valid = false;
                                if let Some(pipeline) = &mut pipeline { pipeline.reset(); }
                                generation.audio_epoch.advance();
                                queued_inference_jobs.clear();
                            generation_sender.send_replace(generation);
                                if send_error(&outbound_sender, error).await.is_err() { break; }
                                continue;
                            }
                            task_context_sender.send_replace(state.contexts.bind(context));
                            session.set_translation_options(translation_options);
                            audio_route_valid = true;
                            if let Some(pipeline) = &mut pipeline { pipeline.reset(); }
                            generation.route_epoch = session.route_epoch();
                            generation.audio_epoch.advance();
                            queued_inference_jobs.clear();
                            generation_sender.send_replace(generation);
                            if track_device
                                && let Some(entry) = state.connected_devices.write().await.get_mut(&session_id)
                            {
                                entry.summary.source_lang = session.source_lang().to_owned();
                                entry.summary.target_lang = session.target_lang().to_owned();
                            }
                            info!(%session_id, source_lang = session.source_lang(), target_lang = session.target_lang(), "session route configured");
                        }
                        Ok(ClientControl::Action(ActionControl::SetPromptGraphs {
                            prompt_graphs: graphs,
                        })) => {
                            if let Err(error) = validate_prompt_graph_set(&graphs) {
                                if send_error(
                                    &outbound_sender,
                                    format!("Invalid prompt graph: {error}"),
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                                continue;
                            }
                            *prompt_graphs.write().await = graphs;
                        }
                        Ok(ClientControl::Event(EventControl::ConfigAudio {
                            sample_rate,
                            channels,
                            preprocessing,
                            save_separated_audio,
                            source_lang: source,
                            target_lang: target,
                            audio_source: configured_audio_source,
                            vad_threshold,
                            vad_silence_ms,
                            continuous_recognition: configured_continuous_recognition,
                            speaker_separation: configured_speaker_separation,
                            workload: configured_workload,
                            translation_options,
                        })) => {
                            let Some(pipeline) = &mut pipeline else {
                                let _ = send_error(&outbound_sender, "Audio input is unavailable in a text session".into()).await;
                                continue;
                            };
                            if let Err(error) = audio_processing_work(preprocessing.is_some(), || pipeline.configure_preprocessing(
                                preprocessing, sample_rate, channels, configured_workload,
                                &state.config, &state.project_root, &state.model_plan,
                            )) {
                                pipeline.reset();
                                let _ = send_error(&outbound_sender, error).await;
                                break;
                            }
                            input_format = PcmFormat { channels: channels as u8, ..PcmFormat::mono_s16le(sample_rate) };
                            session_explicit_vad_threshold = vad_threshold;
                            session_explicit_vad_silence_ms = vad_silence_ms;
                            if peer.ip().is_loopback()
                                && configured_workload == InferenceWorkload::Realtime
                                && (vad_threshold.is_some() || vad_silence_ms.is_some())
                            {
                                state.live_vad_defaults.send_modify(|defaults| {
                                    if configured_audio_source
                                        == xrtranslate_protocol::AudioSource::SystemAudio
                                    {
                                        if let Some(t) = vad_threshold {
                                            defaults.system_audio_vad_threshold = t;
                                        }
                                        if let Some(ms) = vad_silence_ms {
                                            defaults.system_audio_vad_silence_ms = ms;
                                        }
                                    } else {
                                        if let Some(t) = vad_threshold {
                                            defaults.microphone_vad_threshold = t;
                                        }
                                        if let Some(ms) = vad_silence_ms {
                                            defaults.microphone_vad_silence_ms = ms;
                                        }
                                    }
                                });
                            }
                            let defaults = *state.live_vad_defaults.borrow();
                            let (def_thresh, def_silence) = if configured_audio_source
                                == xrtranslate_protocol::AudioSource::SystemAudio
                            {
                                (
                                    defaults.system_audio_vad_threshold,
                                    defaults.system_audio_vad_silence_ms,
                                )
                            } else {
                                (
                                    defaults.microphone_vad_threshold,
                                    defaults.microphone_vad_silence_ms,
                                )
                            };
                            if let Err(error) = pipeline.configure_segmentation(
                                Some(vad_threshold.unwrap_or(def_thresh)),
                                Some(vad_silence_ms.unwrap_or(def_silence)),
                                configured_continuous_recognition,
                                configured_audio_source,
                                configured_workload,
                            ) {
                                if send_error(&outbound_sender, error).await.is_err() {
                                    break;
                                }
                                continue;
                            }
                            audio_source = configured_audio_source;
                            workload = configured_workload;
                            if let Some(mode) = configured_speaker_separation {
                                let previous_mode = decode_speaker_separation(
                                    speaker_separation_mode.swap(
                                        encode_speaker_separation(mode),
                                        Ordering::AcqRel,
                                    ),
                                );
                                let enabled = mode != SpeakerSeparation::Off && speaker_available;
                                let previous_enabled =
                                    speaker_recognition_enabled.swap(enabled, Ordering::AcqRel);
                                if previous_mode != mode || previous_enabled != enabled {
                                    speaker_state_revision.fetch_add(1, Ordering::AcqRel);
                                }
                                if let Err(error) = pipeline.configure_speaker_separation(mode) {
                                    if send_error(&outbound_sender, error).await.is_err() {
                                        break;
                                    }
                                    continue;
                                }
                            }
                            if let Err(error) = state.model_plan.language_capabilities
                                .select_with_options(&source, &target, translation_options.additional_target_lang.as_deref(), translation_options.asr_only)
                                .and_then(|selection| {
                                    let (source, target) = selection.wire();
                                    session.set_route(&source, &target)
                                }) {
                                audio_route_valid = false;
                                pipeline.reset();
                                generation.audio_epoch.advance();
                                queued_inference_jobs.clear();
                            generation_sender.send_replace(generation);
                                if send_error(&outbound_sender, error).await.is_err() { break; }
                                continue;
                            }
                            session.set_translation_options(translation_options);
                            audio_route_valid = true;
                            pipeline.reset();
                            if save_separated_audio {
                                let result = if configured_workload == InferenceWorkload::Offline {
                                    pipeline.save_separated_audio(&xrtranslate_config::data_root(&state.project_root).join("runtime/media-audio"))
                                } else {
                                    Err("Audio stems require a finite recording".into())
                                };
                                if let Err(error) = result {
                                    let _ = send_error(&outbound_sender, error).await;
                                    break;
                                }
                            }
                            workload = configured_workload;
                            audio_source = configured_audio_source;
                            clone_capture.ready = voices.is_some_and(|voices| voices.status().personal_available);
                            generation.route_epoch = session.route_epoch();
                            generation.audio_epoch.advance();
                            queued_inference_jobs.clear();
                            generation_sender.send_replace(generation);
                            if track_device
                                && let Some(entry) = state.connected_devices.write().await.get_mut(&session_id)
                            {
                                entry.summary.source_lang = session.source_lang().to_owned();
                                entry.summary.target_lang = session.target_lang().to_owned();
                                entry.summary.active_capture = true;
                            }
                            info!(
                                %session_id,
                                source_lang = session.source_lang(),
                                target_lang = session.target_lang(),
                                sample_rate,
                                voice = %voices.map_or((String::new(), false), |voices| voices.active_voice()).0,
                                voice_ready = clone_capture.ready,
                                "audio configured"
                            );
                            if clone_capture.ready
                                && send_event(&outbound_sender, Some(generation), ServerEvent::VoiceCloneState(VoiceCloneState {
                                    state: VoiceClonePhase::Ready,
                                    collected_seconds: 0.0,
                                    required_seconds: clone_capture.minimum_samples as f32 / SAMPLE_RATE_HZ as f32,
                                    message: None,
                                })).await.is_err()
                            {
                                break;
                            }
                        }
                        Ok(ClientControl::Event(EventControl::Pause)) => {
                            if input_state == SessionInputState::Running {
                                if let Err(error) = queue_pipeline_drain(
                                    &mut pipeline,
                                    &mut queued_inference_jobs,
                                    &session,
                                    generation,
                                    workload,
                                    DrainReason::Paused,
                                    &mut next_utterance_sequence,
                                ) {
                                    if send_error(&outbound_sender, error).await.is_err()
                                        || pipeline.as_ref().is_some_and(NativePipeline::is_vocal) {
                                        break;
                                    }
                                }
                                let mut send_failed = false;
                                for active in pipeline.as_mut().map(NativePipeline::take_vad_transitions).unwrap_or_default() {
                                    if send_event(
                                        &outbound_sender,
                                        Some(generation),
                                        ServerEvent::VadActivity(VadActivity { active }),
                                    )
                                    .await
                                    .is_err()
                                    {
                                        send_failed = true;
                                        break;
                                    }
                                }
                                if send_failed {
                                    break;
                                }
                                input_state = SessionInputState::Paused;
                                if track_device
                                    && let Some(entry) = state.connected_devices.write().await.get_mut(&session_id)
                                {
                                    entry.summary.active_capture = false;
                                }
                            }
                        }
                        Ok(ClientControl::Event(EventControl::Resume)) => {
                            if input_state == SessionInputState::Paused {
                                input_state = SessionInputState::Running;
                                if track_device
                                    && let Some(entry) = state.connected_devices.write().await.get_mut(&session_id)
                                {
                                    entry.summary.active_capture = true;
                                }
                            }
                        }
                        Ok(ClientControl::Event(control @ (EventControl::Finish | EventControl::InputEnded | EventControl::Stop))) => {
                            let reason = match control {
                                EventControl::Finish => DrainReason::Finished,
                                EventControl::InputEnded => DrainReason::InputEnded,
                                EventControl::Stop => DrainReason::Stopped,
                                _ => unreachable!(),
                            };
                            if let Err(error) = queue_pipeline_drain(
                                &mut pipeline,
                                &mut queued_inference_jobs,
                                &session,
                                generation,
                                workload,
                                reason,
                                &mut next_utterance_sequence,
                            ) {
                                if send_error(&outbound_sender, error).await.is_err()
                                    || pipeline.as_ref().is_some_and(NativePipeline::is_vocal) {
                                    break;
                                }
                            }
                            let mut send_failed = false;
                            for active in pipeline.as_mut().map(NativePipeline::take_vad_transitions).unwrap_or_default() {
                                if send_event(
                                    &outbound_sender,
                                    Some(generation),
                                    ServerEvent::VadActivity(VadActivity { active }),
                                )
                                .await
                                .is_err()
                                {
                                    send_failed = true;
                                    break;
                                }
                            }
                            if send_failed {
                                break;
                            }
                            if matches!(reason, DrainReason::Finished | DrainReason::InputEnded)
                                && let Some(pipeline) = &mut pipeline
                            {
                                match pipeline.finish_separated_audio() {
                                    Ok(Some(stems)) => {
                                        if send_event(&outbound_sender, Some(generation), ServerEvent::SeparatedAudio(stems)).await.is_err() {
                                            break;
                                        }
                                    }
                                    Err(error) => {
                                        let _ = send_error(&outbound_sender, error).await;
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                            input_state = SessionInputState::Draining;
                        }
                        Ok(ClientControl::Action(ActionControl::ToggleFeature { feature, enabled })) => {
                            match feature {
                                Feature::Tts => {
                                    if enabled && tts.is_none() {
                                        if send_error(
                                            &outbound_sender,
                                            "Speech synthesis is unavailable. Check the speech model settings.".into(),
                                        ).await.is_err() {
                                            break;
                                        }
                                        continue;
                                    }
                                    session.set_tts_enabled(enabled);
                                    if *tts_epoch_sender.borrow() != session.tts_epoch() {
                                        tts_epoch_sender.send_replace(session.tts_epoch());
                                    }
                                },
                                Feature::SpeakerRecognition if enabled && !speaker_available => {
                                    if send_error(
                                        &outbound_sender,
                                        "speaker recognition is unavailable; enable speaker.enabled and install its model".into(),
                                    )
                                    .await
                                    .is_err()
                                    {
                                        break;
                                    }
                                    continue;
                                }
                                Feature::SpeakerRecognition => {
                                    if speaker_recognition_enabled.swap(enabled, Ordering::AcqRel)
                                        != enabled
                                    {
                                        speaker_state_revision.fetch_add(1, Ordering::AcqRel);
                                    }
                                    if let Some(pipeline) = &mut pipeline { pipeline.set_speaker_recognition_enabled(enabled); }
                                }
                            }
                            info!(%session_id, ?feature, enabled, "session feature configured");
                        }
                        Ok(ClientControl::Action(ActionControl::SelectHostAudio { device_id })) => {
                            active_host_audio = None;
                            while host_pcm_rx.try_recv().is_ok() {}
                            if let Some(pipeline) = &mut pipeline {
                                pipeline.reset();
                            }
                            if let Some(id) = device_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                                let tx = host_pcm_tx.clone();
                                let id_owned = id.to_owned();
                                let runtime_root = state.runtime_root.clone();
                                match tokio::task::spawn_blocking(move || {
                                    host_audio::HostAudioStreamHandle::start(
                                        &id_owned,
                                        &runtime_root,
                                        tx,
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(handle)) => {
                                        info!(%session_id, device_id = %handle.device_id(), "switched session to PC host audio");
                                        active_host_audio = Some(handle);
                                    }
                                    Ok(Err(error)) => {
                                        if send_error(&outbound_sender, error).await.is_err() {
                                            break;
                                        }
                                    }
                                    Err(error) => {
                                        if send_error(&outbound_sender, format!("PC audio join error: {error}")).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            } else {
                                info!(%session_id, "switched session back to XR client binary PCM");
                            }
                        }
                        Ok(ClientControl::Action(ActionControl::BeginVoiceClone)) => {
                            if !tts.as_ref().is_some_and(TtsAdapter::supports_cloning) {
                                if send_error(&outbound_sender, "The selected TTS connector supports preset voices only.".into()).await.is_err() { break; }
                                continue;
                            }
                            if audio_source == AudioSource::Microphone && !clone_registering {
                                clone_capture.arm();
                                info!(
                                    %session_id,
                                    voice = MICROPHONE_VOICE_NAME,
                                    required_seconds = clone_capture.minimum_samples as f32 / SAMPLE_RATE_HZ as f32,
                                    "TTS voice clone capture armed"
                                );
                                if send_event(&outbound_sender, Some(generation), ServerEvent::VoiceCloneState(VoiceCloneState {
                                    state: VoiceClonePhase::Collecting,
                                    collected_seconds: 0.0,
                                    required_seconds: clone_capture.minimum_samples as f32 / SAMPLE_RATE_HZ as f32,
                                    message: None,
                                })).await.is_err() { break; }
                            }
                        }
                        Ok(ClientControl::Action(ActionControl::TranslateText {
                            text,
                            workload: text_workload,
                            source_lang,
                            target_lang,
                            stream_id: _,
                            translation_options,
                            context,
                        })) => {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() && input_state != SessionInputState::Draining {
                                let source_language = source_lang
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| session.source_lang().to_string());
                                let target_language = target_lang
                                    .filter(|t| !t.trim().is_empty())
                                    .unwrap_or_else(|| session.target_lang().to_string());
                                let selection = match state.model_plan.language_capabilities.for_text().select_with_options(
                                    &source_language, &target_language,
                                    translation_options.additional_target_lang.as_deref(), translation_options.asr_only,
                                ) {
                                    Ok(selection) => selection,
                                    Err(error) => {
                                        if send_error(&outbound_sender, error).await.is_err() { break; }
                                        continue;
                                    }
                                };
                                let (source_language, target_language) = selection.wire();
                                let translation_options = xrtranslate_protocol::TranslationOptions {
                                    asr_only: selection.asr_only(),
                                    additional_target_lang: selection.additional_target().map(|language| language.code().to_owned()),
                                };
                                let revision = next_utterance_sequence;
                                let turn_id = format!("text-{revision}");
                                next_utterance_sequence = next_utterance_sequence.wrapping_add(1);
                                let topic_turn_id = turn_id.clone();
                                let context = state.contexts.bind(context);
                                task_context_sender.send_replace(context.clone());
                                let job = TextJob {
                                    text: trimmed.to_string(),
                                    context,
                                    generation,
                                    turn_id,
                                    topic_turn_id,
                                    source_language,
                                    target_language,
                                    translation_options,
                                    speaker_id: None,
                                    workload: text_workload.unwrap_or(workload),
                                    enqueued_at: Instant::now(),
                                    revision,
                                };
                                queued_inference_jobs.push_back(InferenceJob::Text(job));
                            }
                        }
                        Ok(ClientControl::Event(EventControl::TurnStarted { turn_id })) => {
                            session.set_turn_id(turn_id);
                        }
                        Err(error) => {
                            if send_error(&outbound_sender, format!("Invalid client control: {error}"))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    },
                    Message::Binary(audio) => {
                        if active_host_audio.is_some() {
                            continue;
                        }
                        let Some(pipeline) = &mut pipeline else { continue; };
                        if !audio_route_valid || !input_state.accepts_audio() {
                            continue;
                        }
                        if let Err(error) = validate_input_chunk_size(audio.len()) {
                            if send_error(&outbound_sender, error).await.is_err() {
                                break;
                            }
                            continue;
                        }
                        match PcmFrame::new(audio.to_vec(), input_format) {
                            Ok(frame) => match audio_processing_work(pipeline.is_vocal(), || pipeline.push_pcm(frame.as_bytes())) {
                                Ok(utterances) => {
                                    let mut vad_send_failed = false;
                                    for active in pipeline.take_vad_transitions() {
                                        if send_event(
                                            &outbound_sender,
                                            Some(generation),
                                            ServerEvent::VadActivity(VadActivity { active }),
                                        )
                                        .await
                                        .is_err()
                                        {
                                            vad_send_failed = true;
                                            break;
                                        }
                                    }
                                    if vad_send_failed {
                                        break;
                                    }
                                    if let Err(error) = enqueue_utterances(
                                        &mut queued_inference_jobs,
                                        &session,
                                        generation,
                                        workload,
                                        utterances,
                                        &mut next_utterance_sequence,
                                    ) && send_error(&outbound_sender, error).await.is_err() {
                                        break;
                                    }
                                }
                                Err(error) => {
                                    if send_error(&outbound_sender, error).await.is_err() || pipeline.is_vocal() {
                                        break;
                                    }
                                }
                            },
                            Err(error) => {
                                if send_error(&outbound_sender, error.to_string()).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        if outbound_sender
                            .send(OutboundMessage::independent(Message::Pong(payload)))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Message::Pong(_) => {}
                }
            }
        }
    }

    queued_inference_jobs.clear();
    job_sender.take();
    if !graceful_shutdown {
        generation.audio_epoch.advance();
        generation_sender.send_replace(generation);
        worker.abort();
    }
    let _ = worker.await;
    drop(tts_job_sender);
    if let Some(tts_worker) = tts_worker.as_mut() {
        if !graceful_shutdown {
            tts_worker.abort();
        }
        let _ = tts_worker.await;
    }
    drop(outbound_sender);
    finish_websocket(reader, writer_task).await;
}

fn start_llama_servers(
    model_plan: &NativeProviderPlan,
    capability: xrtranslate_assets::ModelCapability,
) -> Result<Vec<LlamaServerProcess>, String> {
    model_plan.check_capability_assets(capability)?;
    let Some(spec) = model_plan.managed_server_for(capability)? else {
        return Ok(Vec::new());
    };
    let alias = spec.model_alias.clone();
    StdLlamaServerLauncher
        .launch(&spec)
        .map(|process| vec![process])
        .map_err(|error| format!("cannot start {alias} llama-server: {error}"))
}

fn assign_managed_ports(model_plan: &mut NativeProviderPlan) -> Result<(), String> {
    let asr = model_plan
        .asr_uses_llama_server()
        .then(|| reserve_model_port(model_plan.asr_url()))
        .transpose()?;
    let translation = model_plan
        .translation_uses_llama_server()
        .then(|| reserve_model_port(model_plan.translation_url()))
        .transpose()?;
    model_plan.set_managed_ports(
        asr.as_ref().map(|(_, port)| *port),
        translation.as_ref().map(|(_, port)| *port),
    )?;
    Ok(())
}

// Keep both reservations alive while choosing ports, so ASR and translation
// cannot be assigned the same socket. llama-server takes over after this returns.
fn reserve_model_port(url: &str) -> Result<(StdTcpListener, u16), String> {
    let preferred = local_endpoint_port(url)?;
    let address = (Ipv4Addr::LOCALHOST, preferred);
    let listener = match StdTcpListener::bind(address) {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            let listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .map_err(|error| format!("cannot reserve a free model port: {error}"))?;
            let replacement = listener
                .local_addr()
                .map_err(|error| format!("cannot read reserved model port: {error}"))?
                .port();
            warn!(
                preferred,
                replacement, "managed model port is occupied; using a free port"
            );
            listener
        }
        Err(error) => return Err(format!("cannot reserve model port {preferred}: {error}")),
    };
    let port = listener
        .local_addr()
        .map_err(|error| format!("cannot read reserved model port: {error}"))?
        .port();
    Ok((listener, port))
}

async fn probe_managed_model_ready(
    model_plan: &NativeProviderPlan,
    capability: xrtranslate_assets::ModelCapability,
) -> bool {
    let Ok(client) = ReqwestClient::new_direct(Duration::from_secs(3)) else {
        return false;
    };
    match capability {
        xrtranslate_assets::ModelCapability::Asr if model_plan.asr_uses_llama_server() => {
            let (Ok(health), Ok(models)) = (
                health_url(model_plan.asr_url()),
                models_url(model_plan.asr_url()),
            ) else {
                return false;
            };
            check_model_ready(&client, &health, &models, model_plan.asr_model_alias())
                .await
                .is_ok()
        }
        xrtranslate_assets::ModelCapability::Translation
            if model_plan.translation_uses_llama_server() =>
        {
            let (Ok(health), Ok(models)) = (
                health_url(model_plan.translation_url()),
                models_url(model_plan.translation_url()),
            ) else {
                return false;
            };
            check_model_ready(
                &client,
                &health,
                &models,
                model_plan.translation_model_alias(),
            )
            .await
            .is_ok()
        }
        _ => true,
    }
}

async fn wait_for_model_servers(
    model_plan: &NativeProviderPlan,
    timeout_seconds: u64,
    processes: &mut [LlamaServerProcess],
    capability: xrtranslate_assets::ModelCapability,
) -> Result<(), String> {
    let asr_health = (model_plan.asr_uses_llama_server()
        && capability == xrtranslate_assets::ModelCapability::Asr)
        .then(|| health_url(model_plan.asr_url()))
        .transpose()?;
    let translation_health = (model_plan.translation_uses_llama_server()
        && capability == xrtranslate_assets::ModelCapability::Translation)
        .then(|| health_url(model_plan.translation_url()))
        .transpose()?;
    let asr_models = (model_plan.asr_uses_llama_server()
        && capability == xrtranslate_assets::ModelCapability::Asr)
        .then(|| models_url(model_plan.asr_url()))
        .transpose()?;
    let translation_models = (model_plan.translation_uses_llama_server()
        && capability == xrtranslate_assets::ModelCapability::Translation)
        .then(|| models_url(model_plan.translation_url()))
        .transpose()?;
    let client =
        ReqwestClient::new_direct(Duration::from_secs(2)).map_err(|error| error.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);

    loop {
        for process in processes.iter_mut() {
            let role = process.model_alias().to_owned();
            if let Some(status) = process
                .try_wait()
                .map_err(|error| format!("cannot inspect managed {role} process: {error}"))?
            {
                return Err(process.startup_error(status));
            }
        }
        let asr = match (&asr_health, &asr_models) {
            (Some(health), Some(models)) => {
                check_model_ready(&client, health, models, model_plan.asr_model_alias()).await
            }
            _ => Ok(()),
        };
        let translation = match (&translation_health, &translation_models) {
            (Some(health), Some(models)) => {
                check_model_ready(
                    &client,
                    health,
                    models,
                    model_plan.translation_model_alias(),
                )
                .await
            }
            _ => Ok(()),
        };
        if asr.is_ok() && translation.is_ok() {
            return Ok(());
        }
        let last_status = format!(
            "{}: {}; {}: {}",
            model_plan.asr_model_alias(),
            health_status(&asr),
            model_plan.translation_model_alias(),
            health_status(&translation)
        );
        if Instant::now() >= deadline {
            return Err(format!(
                "managed llama.cpp model servers did not become ready within {timeout_seconds} seconds ({last_status})"
            ));
        }
        sleep(Duration::from_millis(300)).await;
    }
}

/// Confirms both llama.cpp readiness and the OpenAI model alias advertised by
/// the actual inference endpoint.  A bare `/health` response can be true for
/// a server that loaded the wrong model or failed to expose the requested API.
async fn check_model_ready(
    client: &ReqwestClient,
    health_url: &str,
    models_url: &str,
    expected_model_alias: &str,
) -> Result<(), String> {
    let response = client
        .execute(HttpRequest {
            method: "GET".into(),
            url: health_url.into(),
            headers: Vec::new(),
            body: serde_json::Value::Null,
            multipart: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    if !(200..300).contains(&response.status) {
        return Err(format!("health endpoint returned HTTP {}", response.status));
    }

    let response = client
        .execute(HttpRequest {
            method: "GET".into(),
            url: models_url.into(),
            headers: Vec::new(),
            body: serde_json::Value::Null,
            multipart: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    if !(200..300).contains(&response.status) {
        return Err(format!("models endpoint returned HTTP {}", response.status));
    }
    model_alias_is_advertised(&response.body, expected_model_alias)
}

fn model_alias_is_advertised(
    response_body: &str,
    expected_model_alias: &str,
) -> Result<(), String> {
    let document: serde_json::Value = serde_json::from_str(response_body)
        .map_err(|error| format!("models endpoint returned invalid JSON: {error}"))?;
    let Some(models) = document.get("data").and_then(serde_json::Value::as_array) else {
        return Err("models endpoint response is missing its data array".into());
    };
    let found = models.iter().any(|model| {
        model
            .get("id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| id == expected_model_alias)
    });
    if found {
        Ok(())
    } else {
        Err(format!(
            "models endpoint does not advertise expected model alias {expected_model_alias:?}"
        ))
    }
}

fn health_status(status: &Result<(), String>) -> String {
    match status {
        Ok(()) => "ready".into(),
        Err(error) => error.clone(),
    }
}

fn local_endpoint_port(url: &str) -> Result<u16, String> {
    let parsed =
        url::Url::parse(url).map_err(|error| format!("invalid model URL {url:?}: {error}"))?;
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "0.0.0.0") {
        return Err(format!(
            "--manage-llama-servers requires a local model URL, not {url:?}"
        ));
    }
    parsed
        .port()
        .ok_or_else(|| format!("managed local model URL must include an explicit port: {url:?}"))
}

fn health_url(chat_url: &str) -> Result<String, String> {
    local_model_url(chat_url, "/health")
}

fn models_url(chat_url: &str) -> Result<String, String> {
    local_model_url(chat_url, "/v1/models")
}

fn local_model_url(chat_url: &str, path: &str) -> Result<String, String> {
    let mut parsed = url::Url::parse(chat_url)
        .map_err(|error| format!("invalid model URL {chat_url:?}: {error}"))?;
    let _ = local_endpoint_port(chat_url)?;
    if parsed.host_str() == Some("0.0.0.0") {
        parsed
            .set_host(Some("127.0.0.1"))
            .map_err(|_| "cannot construct local llama-server health URL".to_owned())?;
    }
    parsed.set_path(path);
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.into())
}

fn enqueue_utterances(
    pending: &mut VecDeque<InferenceJob>,
    session: &SessionAdapter,
    generation: PipelineGeneration,
    workload: InferenceWorkload,
    utterances: Vec<PipelineEvent>,
    next_utterance_sequence: &mut u64,
) -> Result<(), String> {
    debug_assert_eq!(generation.route_epoch, session.route_epoch());
    pending.extend(inference_jobs(
        session,
        generation,
        workload,
        utterances,
        next_utterance_sequence,
    )?);
    Ok(())
}

fn inference_jobs(
    session: &SessionAdapter,
    generation: PipelineGeneration,
    workload: InferenceWorkload,
    utterances: Vec<PipelineEvent>,
    next_utterance_sequence: &mut u64,
) -> Result<Vec<InferenceJob>, String> {
    let turn_id_prefix = session.turn_id();
    let source_language = session.source_lang().to_owned();
    let target_language = session.target_lang().to_owned();
    let mut jobs = Vec::with_capacity(utterances.len());
    for event in utterances {
        if matches!(event, PipelineEvent::StreamEnded) {
            jobs.push(InferenceJob::StreamEnded {
                generation,
                turn_id: turn_id_prefix.clone(),
            });
            continue;
        }
        let (timed, live_input) = match event {
            PipelineEvent::Utterance(timed) => (timed, None),
            PipelineEvent::Streaming(input) => (
                TimedUtterance {
                    utterance: Utterance {
                        samples: Vec::new(),
                        pre_roll_frames: 0,
                        overlap_frames: 0,
                        trailing_silence_frames: 0,
                        end_reason: UtteranceEndReason::Flushed,
                    },
                    source_start_ms: input.source_start_ms,
                    source_end_ms: input.source_start_ms,
                    revisable: false,
                    topic_turn_sequence: None,
                    speaker_id: None,
                },
                Some(input),
            ),
            PipelineEvent::StreamEnded => unreachable!(),
        };
        let TimedUtterance {
            utterance,
            source_start_ms,
            source_end_ms,
            revisable,
            topic_turn_sequence,
            speaker_id,
        } = timed;
        let revision = *next_utterance_sequence;
        let turn_id = format!("{turn_id_prefix}:utterance-{revision}");
        *next_utterance_sequence = (*next_utterance_sequence)
            .checked_add(1)
            .ok_or_else(|| "utterance identity counter exhausted".to_owned())?;
        let topic_turn_id = topic_turn_sequence.map_or_else(
            || turn_id.clone(),
            |sequence| format!("{turn_id_prefix}:generation-{generation:?}:speech-{sequence}"),
        );
        let duration_ms = utterance.samples.len().saturating_mul(1_000) / SAMPLE_RATE_HZ as usize;
        info!(
            %turn_id,
            source_start_ms,
            source_end_ms,
            duration_ms,
            overlap_frames = utterance.overlap_frames,
            end_reason = ?utterance.end_reason,
            live = live_input.is_some(),
            "queuing audio for ASR"
        );
        let job = UtteranceJob {
            utterance,
            source_start_ms,
            source_end_ms,
            revisable,
            generation,
            turn_id,
            topic_turn_id,
            source_language: source_language.clone(),
            target_language: target_language.clone(),
            translation_options: session.translation_options().clone(),
            speaker_id,
            workload,
            enqueued_at: Instant::now(),
            revision,
        };
        jobs.push(match live_input {
            Some(input) => InferenceJob::LiveUtterance { job, input },
            None => InferenceJob::Utterance(job),
        });
    }
    Ok(jobs)
}

/// Long file preprocessing must not occupy an asynchronous runtime worker
/// needed by live sessions. Outside a multithread runtime (unit tests), run inline.
fn audio_processing_work<T>(heavy: bool, work: impl FnOnce() -> T) -> T {
    if heavy
        && tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        })
    {
        tokio::task::block_in_place(work)
    } else {
        work()
    }
}

/// Flushes the current VAD turn and places an ordered fence behind all queued
/// model work. The event pump sends this batch without blocking result delivery.
fn queue_pipeline_drain(
    pipeline: &mut Option<NativePipeline>,
    pending: &mut VecDeque<InferenceJob>,
    session: &SessionAdapter,
    generation: PipelineGeneration,
    workload: InferenceWorkload,
    reason: DrainReason,
    next_utterance_sequence: &mut u64,
) -> Result<(), String> {
    let flush_error = match pipeline
        .as_mut()
        .map(|pipeline| audio_processing_work(pipeline.is_vocal(), || pipeline.flush()))
        .transpose()
    {
        Ok(Some(utterances)) => {
            enqueue_utterances(
                pending,
                session,
                generation,
                workload,
                utterances,
                next_utterance_sequence,
            )?;
            None
        }
        Ok(None) => None,
        Err(error) => {
            if let Some(pipeline) = pipeline.as_mut() {
                pipeline.reset();
            }
            Some(error)
        }
    };
    pending.push_back(InferenceJob::Drain { generation, reason });
    flush_error.map_or(Ok(()), Err)
}

/// Keep an input-end fence behind the source tail and its translation work.
fn flush_sentence_before_boundary(
    work: InferenceWork,
    assembler: &mut sentence_assembly::SentenceAssembler,
    prepared: &mut VecDeque<InferenceWork>,
    current_generation: PipelineGeneration,
) -> InferenceWork {
    let boundary_generation = match &work {
        InferenceWork::Queued(InferenceJob::Text(job)) => Some(job.generation),
        InferenceWork::Queued(
            InferenceJob::StreamEnded { generation, .. } | InferenceJob::Drain { generation, .. },
        )
        | InferenceWork::ErrorFence { generation, .. } => Some(*generation),
        _ => None,
    };
    if boundary_generation == Some(current_generation)
        && let Some(tail) = assembler.take_pending()
    {
        prepared.push_front(work);
        InferenceWork::Prepared(tail)
    } else {
        work
    }
}

fn encode_speaker_separation(mode: SpeakerSeparation) -> u8 {
    match mode {
        SpeakerSeparation::Off => 0,
        SpeakerSeparation::Conservative => 1,
        SpeakerSeparation::Balanced => 2,
        SpeakerSeparation::Sensitive => 3,
    }
}

fn decode_speaker_separation(value: u8) -> SpeakerSeparation {
    match value {
        0 => SpeakerSeparation::Off,
        1 => SpeakerSeparation::Conservative,
        3 => SpeakerSeparation::Sensitive,
        _ => SpeakerSeparation::Balanced,
    }
}

fn resolve_speaker(
    inference: &NativeInference,
    job: &UtteranceJob,
    speaker_enabled: bool,
    speaker_mode: SpeakerSeparation,
    diarizer: &mut Option<xrtranslate_speaker::OnlineSpeakerDiarizer>,
    speaker_load_failed: &mut bool,
) -> String {
    let duration_ms = job.source_end_ms - job.source_start_ms;
    if let Some(assigned) = job.speaker_id.clone() {
        assigned
    } else if speaker_enabled
        && speaker_mode != SpeakerSeparation::Off
        && duration_ms >= f64::from(inference.speaker_min_utterance_ms().unwrap_or(0))
    {
        if diarizer.is_none() && !*speaker_load_failed {
            match tokio::task::block_in_place(|| inference.speaker_diarizer(speaker_mode)) {
                Ok(loaded) => *diarizer = loaded,
                Err(error) => {
                    *speaker_load_failed = true;
                    warn!(%error, "speaker model failed to initialize; preserving ASR");
                }
            }
        }
        match diarizer {
            Some(diarizer) => {
                match tokio::task::block_in_place(|| diarizer.identify(&job.utterance.samples)) {
                    Ok(assignment) => {
                        info!(
                            speaker_id = assignment.speaker_id,
                            similarity = assignment.similarity,
                            is_new = assignment.is_new,
                            "speaker voiceprint assigned"
                        );
                        assignment.speaker_id
                    }
                    Err(error) => {
                        warn!(%error, "speaker embedding failed; preserving ASR with unknown speaker");
                        "speaker-unknown".into()
                    }
                }
            }
            None => "speaker-unknown".into(),
        }
    } else if speaker_enabled {
        "speaker-unknown".into()
    } else {
        String::new()
    }
}

async fn run_inference_worker(
    inference: NativeInference,
    on_demand_translation: Option<model_service::ModelService>,
    mut jobs: mpsc::Receiver<InferenceJob>,
    events: mpsc::Sender<InferenceEvent>,
    mut generation: watch::Receiver<PipelineGeneration>,
    corpus_client: CorpusClient,
    task_context: watch::Receiver<ContextBinding>,
    namespace: String,
    input_source: String,
    scheduler: InferenceScheduler,
    speaker_recognition_enabled: Arc<AtomicBool>,
    speaker_separation_mode: Arc<AtomicU8>,
    speaker_state_revision: Arc<AtomicU64>,
    prompt_graphs: Arc<tokio::sync::RwLock<PromptGraphSet>>,
    prompt_traces: watch::Sender<Option<(PipelineGeneration, PromptExecutionTrace)>>,
) {
    let mut active_translation_lease: Option<model_service::ModelLease> = None;
    let mut previous_transcript: Option<(PipelineGeneration, String)> = None;
    let mut recognition_bias = asr_bias::RecognitionBias::default();
    let mut recognition_evidence = RecognitionEvidence::default();
    let mut sentence_assembler = sentence_assembly::SentenceAssembler::default();
    let mut prepared_work = VecDeque::new();
    let mut active_revisable_transcript: Option<RevisableRecognition> = None;
    let mut adaptive_route = AdaptiveLanguageRoute::default();
    let mut diarizer: Option<xrtranslate_speaker::OnlineSpeakerDiarizer> = None;
    let mut diarizer_generation: Option<PipelineGeneration> = Some(*generation.borrow());
    let mut speaker_revision_seen = 0;
    let mut speaker_load_failed = false;
    let mut corpus_session = match corpus_client.create_session().await {
        Ok(session) => session,
        Err(message) => {
            let current_generation = *generation.borrow();
            let _ = events
                .send(InferenceEvent::Error {
                    generation: current_generation,
                    scope: ErrorScope::Session,
                    message: message.to_string(),
                })
                .await;
            return;
        }
    };
    let mut additional_scope = translation_outputs::AdditionalOutputScope::default();
    let mut pending_translations =
        futures_util::stream::FuturesUnordered::<tokio::task::JoinHandle<()>>::new();
    let mut publication_tail: Option<tokio::sync::oneshot::Receiver<()>> = None;
    let mut active_sentence_gate: Option<(
        PipelineGeneration,
        String,
        sentence_gate::SentenceGate,
    )> = None;
    // Keep one completed translation per sentence position for the current
    // logical stream. Revisions reuse it without translating or speaking again;
    // the stream boundary releases the whole cache.
    let stable_translation_cache = Arc::new(tokio::sync::Mutex::new(HashMap::<
        SentenceTranslationKey,
        CachedSentenceTranslation,
    >::new()));
    loop {
        let work = if let Some(work) = prepared_work.pop_front() {
            Some(work)
        } else if !pending_translations.is_empty() {
            tokio::select! {
                job = jobs.recv() => job.map(InferenceWork::Queued),
                completed = pending_translations.next() => {
                    if completed.is_some_and(|result| result.is_err()) {
                        break;
                    }
                    continue;
                }
            }
        } else {
            // Release any on-demand model lease once all queued and in-flight
            // translations have completed, so idle text sockets do not pin VRAM.
            active_translation_lease = None;
            jobs.recv().await.map(InferenceWork::Queued)
        };
        sentence_assembler.reset_unless_generation(*generation.borrow());
        let work = work.or_else(|| {
            sentence_assembler
                .take_pending()
                .map(InferenceWork::Prepared)
        });
        let Some(work) = work else {
            recognition_bias.clear();
            if let Some((_, _, gate)) = &active_sentence_gate {
                gate.finish();
            }
            let _ = wait_for_translations(&mut pending_translations, 0).await;
            break;
        };
        let work = flush_sentence_before_boundary(
            work,
            &mut sentence_assembler,
            &mut prepared_work,
            *generation.borrow(),
        );
        let (mut job, prepared_recognition, live_input) = match work {
            InferenceWork::Queued(InferenceJob::Utterance(job)) => (job, None, None),
            InferenceWork::Queued(InferenceJob::LiveUtterance { job, input }) => {
                (job, None, Some(input))
            }
            InferenceWork::Prepared(mut prepared) => {
                prepared.recognized.coalesce_final_segments();
                (
                    prepared.job,
                    Some((
                        prepared.recognized,
                        prepared.asr_context,
                        prepared.prompt_graph,
                        prepared.queue_elapsed,
                    )),
                    None,
                )
            }
            InferenceWork::Unfinished(pending) => {
                if pending.job.generation == *generation.borrow()
                    && !emit_unfinished_recognition(&events, &pending).await
                {
                    break;
                }
                continue;
            }
            InferenceWork::ErrorFence {
                generation: event_generation,
                message,
            } => {
                if event_generation != *generation.borrow() {
                    continue;
                }
                recognition_bias.clear();
                previous_transcript = None;
                active_revisable_transcript = None;
                sentence_assembler = sentence_assembly::SentenceAssembler::default();
                if let Some((_, _, gate)) = active_sentence_gate.take() {
                    gate.finish();
                }
                if !wait_for_translations(&mut pending_translations, 0).await {
                    break;
                }
                if event_generation != *generation.borrow() {
                    continue;
                }
                if events
                    .send(InferenceEvent::Error {
                        generation: event_generation,
                        scope: ErrorScope::Request,
                        message,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
            InferenceWork::AssemblyLimit(visible) => {
                if visible.job.generation != *generation.borrow() {
                    continue;
                }
                let _ = emit_unfinished_recognition(&events, &visible).await;
                recognition_bias.clear();
                if let Some((_, _, gate)) = &active_sentence_gate {
                    gate.finish();
                }
                let _ = wait_for_translations(&mut pending_translations, 0).await;
                let _ = events.send(InferenceEvent::Error {
                    generation: visible.job.generation,
                    scope: ErrorScope::Session,
                    message: format!(
                        "Recognition paused: an unfinished sentence exceeded {} characters. The source text is preserved; restart the session or choose a model that restores sentence punctuation.",
                        sentence_assembly::MAX_PENDING_CHARACTERS,
                    ),
                }).await;
                break;
            }
            InferenceWork::Queued(InferenceJob::Text(job)) => {
                recognition_bias.clear();
                if let Some((_, _, gate)) = &active_sentence_gate {
                    gate.finish();
                }
                if !wait_for_translations(&mut pending_translations, 0).await {
                    break;
                }
                if *generation.borrow() != job.generation {
                    continue;
                }
                if !job.translation_options.asr_only
                    && active_translation_lease.is_none()
                    && let Some(service) = &on_demand_translation
                {
                    match service.acquire().await {
                        Ok(lease) => active_translation_lease = Some(lease),
                        Err(message) => {
                            let _ = events
                                .send(InferenceEvent::Error {
                                    generation: job.generation,
                                    scope: ErrorScope::Request,
                                    message,
                                })
                                .await;
                            continue;
                        }
                    }
                }
                if job.context.is_snapshot() {
                    let fresh = match corpus_client.create_session().await {
                        Ok(session) => session,
                        Err(error) => {
                            let _ = events
                                .send(InferenceEvent::Error {
                                    generation: job.generation,
                                    scope: ErrorScope::Request,
                                    message: error.to_string(),
                                })
                                .await;
                            continue;
                        }
                    };
                    let previous = std::mem::replace(&mut corpus_session, fresh);
                    let _ = previous.close().await;
                    additional_scope.close().await;
                }
                let job_queue_elapsed = job.enqueued_at.elapsed();
                let (routed_source, routed_target) = if job.translation_options.asr_only {
                    let source = if job.source_language == "auto" {
                        xrtranslate_engine::language::detect_text_language(&job.text)
                            .unwrap_or("auto")
                            .to_owned()
                    } else {
                        job.source_language.clone()
                    };
                    (source.clone(), source)
                } else if let Some((new_src, new_tgt)) =
                    xrtranslate_engine::auto_route_language_pair(
                        &job.text,
                        &job.source_language,
                        &job.target_language,
                    )
                {
                    (new_src.to_string(), new_tgt.to_string())
                } else {
                    (job.source_language.clone(), job.target_language.clone())
                };
                let prompt_graph_for_turn = prompt_graphs.read().await.graph.clone();
                let (inference, input_tokens) = match inference.for_text_request(
                    &prompt_graph_for_turn,
                    &routed_source,
                    &routed_target,
                    &job.text,
                ) {
                    Ok((request, budget)) if budget > 0 => (request, budget),
                    budget => {
                        let message = budget.err().map_or_else(
                            || "The translation prompt leaves no room for input text".to_owned(),
                            |error| error.to_string(),
                        );
                        let _ = events
                            .send(InferenceEvent::Error {
                                generation: job.generation,
                                scope: ErrorScope::Request,
                                message,
                            })
                            .await;
                        continue;
                    }
                };
                // Chunk capacity reserves room for a long translation. References
                // share the actual request window, including unused output space.
                let (asr_tokens, translation_tokens) = inference.prompt_context_token_budgets();
                let context_budgets = ContextBudgets {
                    asr_tokens,
                    translation_tokens,
                };
                // Do not reconfigure adaptive_route here: routed_source is already resolved
                // to a concrete language and passing it to configure() would clear adaptive state.
                let active_target_language = adaptive_route.active_targets(&routed_target);
                let asr_context = match corpus_session
                    .prepare_asr(&PrepareAsrRequest {
                        source_language: routed_source.clone(),
                        target_language: active_target_language,
                        budgets: context_budgets,
                    })
                    .await
                {
                    Ok(prompt) => prompt,
                    Err(message) => {
                        if events
                            .send(InferenceEvent::Error {
                                generation: job.generation,
                                scope: ErrorScope::Request,
                                message: message.to_string(),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                let segments = xrtranslate_engine::text_processing::text_chunks(
                    &job.text,
                    input_tokens.saturating_mul(3),
                    xrtranslate_prompt::token_weight,
                )
                .into_iter()
                .map(|text| xrtranslate_engine::TranslationSegmentPair {
                    source_text: text.to_owned(),
                    translation_text: text.to_owned(),
                })
                .collect();
                let mut recognized = RecognizedOutput {
                    source_text: job.text.clone(),
                    segments,
                    source_language: routed_source,
                    target_language: routed_target,
                    asr_elapsed: Duration::ZERO,
                    route_switched: None,
                    prompt_trace: None,
                };
                let context_binding = job.context.clone();
                let memory_turn_id = format!("{namespace}/{}", job.topic_turn_id);
                context_binding.observe(&memory_turn_id);
                let history_speaker = format!(
                    "{input_source}/{}",
                    job.speaker_id.as_deref().unwrap_or_default()
                );
                let task_reference = context_binding.snapshot(
                    &memory_turn_id,
                    &history_speaker,
                    &recognized.source_language,
                    &recognized.target_language,
                );
                let translation_context = match corpus_session
                    .prepare_translation(&PrepareTranslationRequest {
                        asr_context_id: asr_context.context_id,
                        turn_id: Some(job.topic_turn_id.clone()),
                        context_evidence: context_evidence(&task_reference),
                        source_language: recognized.source_language.clone(),
                        target_language: recognized.target_language.clone(),
                        recognized_text: recognized.source_text.clone(),
                        segments: recognized
                            .segments
                            .iter()
                            .map(|segment| segment.translation_text.clone())
                            .collect(),
                        budgets: context_budgets,
                    })
                    .await
                {
                    Ok(context) => context,
                    Err(message) => {
                        if events
                            .send(InferenceEvent::Error {
                                generation: job.generation,
                                scope: ErrorScope::Request,
                                message: message.to_string(),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                let additional_source = recognized.clone();
                let translation_context_segments =
                    align_translation_contexts(&recognized.segments, &translation_context.segments);
                recognized.apply_terminology(
                    &translation_context.source_corrections,
                    &translation_context_segments,
                );
                let asr_elapsed = Duration::ZERO;
                let source_language = recognized.source_language.clone();
                let target_language = recognized.target_language.clone();
                let segments = recognized.segments.clone();
                let segment_contexts = segment_contexts(
                    &segments,
                    &translation_context_segments,
                    job.turn_id.clone(),
                    job.speaker_id.clone().unwrap_or_default(),
                    StreamWindowContext {
                        start_ms: 0.0,
                        end_ms: 0.0,
                        revisable: false,
                        overlap_ratio: 0.0,
                        boundary: SegmentBoundary::InputBoundary,
                        authoritative_snapshot: false,
                        revision: job.revision,
                    },
                );
                let additional_turn = match additional_scope
                    .prepare(
                        &corpus_client,
                        job.generation,
                        job.translation_options
                            .additional_target_lang
                            .as_deref()
                            .filter(|_| !job.translation_options.asr_only),
                        &additional_source,
                        context_budgets,
                        &job.topic_turn_id,
                        &history_speaker,
                        &context_binding,
                        &memory_turn_id,
                        job.revision,
                    )
                    .await
                {
                    Ok(context) => context,
                    Err(message) => {
                        let _ = events
                            .send(InferenceEvent::Error {
                                generation: job.generation,
                                scope: ErrorScope::Request,
                                message,
                            })
                            .await;
                        continue;
                    }
                };
                let asr_only = job.translation_options.asr_only;
                if events
                    .send(InferenceEvent::Recognized {
                        generation: job.generation,
                        recognized,
                        segments: segment_contexts.clone(),
                        reference_samples: None,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                let translation_generation = generation.clone();
                let event_generation = job.generation;
                let workload = job.workload;
                let turn_started_at = job.enqueued_at;
                let queue_elapsed = job_queue_elapsed;
                let prompt_contexts = segments
                    .iter()
                    .enumerate()
                    .map(|(index, _)| {
                        prompt_context_for_segment(
                            &source_language,
                            &target_language,
                            &translation_context_segments[index],
                            &task_reference,
                            &segments,
                            index,
                            translation_tokens,
                        )
                    })
                    .collect::<Vec<_>>();
                let inference = inference.clone();
                let scheduler = scheduler.clone();
                let logical_turn_id = memory_turn_id;
                let history_speaker_id = history_speaker;
                let history_source_language = source_language.clone();
                let history_target_language = target_language.clone();
                let turn_id_for_end = job.turn_id.clone();
                let asr_revision = job.revision;
                let translation_events = events.clone();
                let prompt_traces = prompt_traces.clone();
                pending_translations.push(tokio::spawn(async move {
                    let translations = futures_util::stream::iter(
                        segments
                            .into_iter()
                            .zip(segment_contexts)
                            .zip(translation_context_segments)
                            .zip(prompt_contexts),
                    )
                    .map(|(((segment, segment_context), corpus_context), prompt_context)| {
                        let inference = inference.clone();
                        let scheduler = scheduler.clone();
                        let source_language = source_language.clone();
                        let target_language = target_language.clone();
                        let source_for_terms = segment.translation_text.clone();
                        let prompt_terms = corpus_context.prompt_terms.clone();
                        let prompt_graph = prompt_graph_for_turn.clone();
                        let preview_events = translation_events.clone();
                        let prompt_traces = prompt_traces.clone();
                        let trace_generation = translation_generation.clone();
                        let preview_generation = translation_generation.clone();
                        let mut request_generation = translation_generation.clone();
                        let preview_context = segment_context.clone();
                        let preview_source = segment.source_text.clone();
                        let additional_segment = additional_turn.as_ref().and_then(|turn| turn.segment(segment_context.segment_index.saturating_sub(1) as usize));
                        async move {
                            if *request_generation.borrow_and_update() != event_generation { return None; }
                            let activity = if asr_only { None } else { TranslationActivityGuard::begin(&preview_events, event_generation).await };
                            let output = tokio::select! {
                                output = translation_outputs::translate(&inference, &scheduler, workload,
                                    &segment,
                                    &source_language,
                                    &target_language,
                                    prompt_graph,
                                    prompt_context,
                                    additional_segment, asr_only,
                                    move |translated_text| {
                                        let events = preview_events.clone();
                                        let generation = preview_generation.clone();
                                        let context = preview_context.clone();
                                        let source_text = preview_source.clone();
                                        async move {
                                            if *generation.borrow() == event_generation {
                                                let _ = events
                                                    .send(InferenceEvent::TranslationPreview {
                                                        generation: event_generation,
                                                        source_text,
                                                        translated_text,
                                                        context,
                                                    })
                                                    .await;
                                            }
                                        }
                                    },
                                    move |trace| {
                                        let current = trace_generation.borrow();
                                        if *current == event_generation {
                                            prompt_traces.send_replace(Some((event_generation, trace.clone())));
                                        }
                                    },
                                ) => output,
                                _ = request_generation.changed() => return None,
                            };
                            drop(activity);
                            Some((segment_context, source_for_terms, prompt_terms, output))
                        }
                    })
                    .buffered(TRANSLATION_CONCURRENCY_PER_SESSION);
                    tokio::pin!(translations);
                    let mut completed_pairs = Vec::new();
                    let mut additional_pairs = Vec::new();
                    let mut cancelled = false;
                    while let Some(result) = translations.next().await {
                        let Some((segment_context, source_for_terms, prompt_terms, mut output)) =
                            result
                        else {
                            continue;
                        };
                        if *translation_generation.borrow() != event_generation {
                            cancelled = true;
                            break;
                        }
                        if let Ok(translated) = &mut output {
                            let rewrite = rewrite_translation_terms(
                                &source_for_terms,
                                &translated.translated_text,
                                &translated.target_language,
                                &prompt_terms,
                            );
                            translated.translated_text = rewrite.translated_text;
                            translated.term_matches = rewrite.term_matches;
                            additional_pairs.extend(
                                translated
                                    .additional_translations
                                    .iter()
                                    .filter_map(|extra| {
                                        translated.additional_source_text.as_ref().map(|source| {
                                            (source.clone(), extra.translated_text.clone())
                                        })
                                    }),
                            );
                            completed_pairs.push((
                                translated.source_text.clone(),
                                translated.translated_text.clone(),
                            ));
                        }
                        if translation_events
                            .send(InferenceEvent::Translation {
                                generation: event_generation,
                                target_language: target_language.clone(),
                                queue_elapsed,
                                asr_elapsed,
                                total_elapsed: turn_started_at.elapsed(),
                                context: segment_context,
                                output,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    if !cancelled
                        && *translation_generation.borrow() == event_generation
                        && let Some(additional) = &additional_turn
                    {
                        additional.record(
                            history_speaker_id.clone(),
                            &history_source_language,
                            &additional_pairs,
                        );
                    }
                    if !cancelled
                        && *translation_generation.borrow() == event_generation
                        && let Some(turn) = completed_turn(
                            logical_turn_id,
                            history_speaker_id,
                            &history_source_language,
                            &history_target_language,
                            &completed_pairs,
                        )
                    {
                        context_binding.record(turn, asr_revision);
                    }
                    let _ = translation_events
                        .send(InferenceEvent::StreamEnded {
                            generation: event_generation,
                            turn_id: turn_id_for_end,
                        })
                        .await;
                }));
                continue;
            }
            InferenceWork::Queued(InferenceJob::StreamEnded {
                generation: event_generation,
                turn_id,
            }) => {
                if *generation.borrow() != event_generation {
                    continue;
                }
                recognition_bias.clear();
                if let Some((_, _, gate)) = &active_sentence_gate {
                    gate.finish();
                }
                if !wait_for_translations(&mut pending_translations, 0).await {
                    break;
                }
                if *generation.borrow() == event_generation
                    && events
                        .send(InferenceEvent::StreamEnded {
                            generation: event_generation,
                            turn_id,
                        })
                        .await
                        .is_err()
                {
                    break;
                }
                active_revisable_transcript = None;
                active_sentence_gate = None;
                stable_translation_cache.lock().await.clear();
                continue;
            }
            InferenceWork::Queued(InferenceJob::Drain {
                generation: event_generation,
                reason,
            }) => {
                if *generation.borrow() != event_generation {
                    continue;
                }
                recognition_bias.clear();
                if let Some((_, _, gate)) = &active_sentence_gate {
                    gate.finish();
                }
                if !wait_for_translations(&mut pending_translations, 0).await {
                    break;
                }
                if *generation.borrow() == event_generation
                    && events
                        .send(InferenceEvent::Drained {
                            generation: event_generation,
                            reason,
                        })
                        .await
                        .is_err()
                {
                    break;
                }
                continue;
            }
        };
        if *generation.borrow() != job.generation {
            continue;
        }
        // Prepared sentences may span several chunks. Their source age includes
        // ASR and sentence assembly, not time spent waiting for this worker.
        let job_queue_elapsed = prepared_recognition
            .as_ref()
            .map_or_else(|| job.enqueued_at.elapsed(), |(_, _, _, queued)| *queued);
        if prepared_recognition.is_none() && job_queue_elapsed >= Duration::from_millis(100) {
            warn!(
                queue_ms = job_queue_elapsed.as_millis(),
                workload = ?job.workload,
                "utterance waited for inference worker"
            );
        }
        if previous_transcript
            .as_ref()
            .is_some_and(|(previous_generation, _)| *previous_generation != job.generation)
        {
            previous_transcript = None;
        }
        if diarizer_generation != Some(job.generation) {
            adaptive_route = AdaptiveLanguageRoute::default();
            recognition_evidence = RecognitionEvidence::default();
            if let Some(diarizer) = &mut diarizer {
                diarizer.reset();
            }
            match corpus_client.create_session().await {
                Ok(session) => {
                    let old_session = std::mem::replace(&mut corpus_session, session);
                    tokio::spawn(async move {
                        let _ = old_session.close().await;
                    });
                }
                Err(message) => {
                    let _ = events
                        .send(InferenceEvent::Error {
                            generation: job.generation,
                            scope: ErrorScope::Request,
                            message: message.to_string(),
                        })
                        .await;
                    continue;
                }
            }
            diarizer_generation = Some(job.generation);
        }
        let (asr_tokens, translation_tokens) = inference.prompt_context_token_budgets();
        let context_budgets = ContextBudgets {
            asr_tokens,
            translation_tokens,
        };
        adaptive_route.configure(&job.source_language, &job.target_language);
        let active_target_language = adaptive_route.active_targets(&job.target_language);
        let (prepared_recognition, prepared_context, prepared_graph) = match prepared_recognition {
            Some((recognized, context, graph, _)) => (Some(recognized), Some(context), Some(graph)),
            None => (None, None, None),
        };
        let asr_context = if let Some(context) = prepared_context {
            context
        } else {
            match corpus_session
                .prepare_asr(&PrepareAsrRequest {
                    source_language: job.source_language.clone(),
                    target_language: active_target_language,
                    budgets: context_budgets,
                })
                .await
            {
                Ok(prompt) => prompt,
                Err(message) => {
                    prepared_work.push_back(InferenceWork::ErrorFence {
                        generation: job.generation,
                        message: message.to_string(),
                    });
                    continue;
                }
            }
        };
        let prompt_graph_for_revision = match prepared_graph {
            Some(graph) => graph,
            None => prompt_graphs.read().await.graph.clone(),
        };
        let is_prepared = prepared_recognition.is_some();
        let was_live = live_input.is_some();
        let audio_turn_id = job.topic_turn_id.clone();
        if job.revisable
            && let Some(active) = &active_revisable_transcript
            && active.generation == job.generation
            && active.audio_turn_id == audio_turn_id
        {
            job.topic_turn_id = active.logical_turn_id.clone();
        }
        let speaker_enabled = speaker_recognition_enabled.load(Ordering::Acquire);
        let speaker_mode = decode_speaker_separation(speaker_separation_mode.load(Ordering::Acquire));
        let speaker_revision = speaker_state_revision.load(Ordering::Acquire);
        if speaker_revision != speaker_revision_seen {
            recognition_bias.clear();
            if let Some(diarizer) = &mut diarizer {
                if let Some(tracker) = inference.speaker_tracker_config(speaker_mode) {
                    if let Err(error) = diarizer.reconfigure(tracker) {
                        warn!(%error, "failed to reconfigure speaker tracker; resetting");
                        diarizer.reset();
                    }
                } else {
                    diarizer.reset();
                }
            }
            speaker_revision_seen = speaker_revision;
            speaker_load_failed = false;
        }
        if job.revisable {
            // Completed windows already contain the audio needed for identity.
            // Resolve it before consuming a hint from the preceding speaker.
            job.speaker_id = Some(resolve_speaker(
                &inference,
                &job,
                speaker_enabled,
                speaker_mode,
                &mut diarizer,
                &mut speaker_load_failed,
            ));
            if job.speaker_id.as_deref() == Some("speaker-unknown")
                && let Some(active) = &active_revisable_transcript
                && active.generation == job.generation
                && active.audio_turn_id == audio_turn_id
            {
                // Too little audio for identity is not evidence of a new speaker.
                job.speaker_id = Some(active.speaker_id.clone());
            }
        }
        let recognized_result = if let Some(recognized) = prepared_recognition {
            Ok(Some(recognized))
        } else {
            let current_generation = *generation.borrow_and_update();
            if current_generation != job.generation {
                continue;
            }
            let asr_slot_started = Instant::now();
            let asr_permit = tokio::select! {
                permit = scheduler.acquire_asr(job.workload) => permit,
                changed = generation.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    continue;
                }
            };
            let asr_slot_wait = asr_slot_started.elapsed();
            if asr_slot_wait >= Duration::from_millis(25) {
                info!(
                    wait_ms = asr_slot_wait.as_millis(),
                    workload = ?job.workload,
                    "ASR waited for a scheduled model slot"
                );
            }
            let current_generation = *generation.borrow_and_update();
            if current_generation != job.generation {
                drop(asr_permit);
                continue;
            }
            let recognize = async {
                let prompt_context = AsrPromptContext {
                    vocabulary: asr_context.vocabulary.clone(),
                    recent_phrase: recognition_bias.take(&job),
                    mode: if job.revisable {
                        PromptMode::PseudoStreaming
                    } else {
                        PromptMode::Ordinary
                    },
                };
                let streamed = if let Some(input) = live_input {
                    let started = std::time::Instant::now();
                    let preview_generation = job.generation;
                    let preview_turn = job.turn_id.clone();
                    let transcript = inference
                        .transcribe_stream(
                            input.audio,
                            &job.source_language,
                            &adaptive_route.active_targets(&job.target_language),
                            &prompt_graph_for_revision,
                            &prompt_context,
                            |text| {
                                let turn_id = preview_turn.clone();
                                let events = &events;
                                async move {
                                    let _ = events.try_send(InferenceEvent::RecognitionPreview {
                                        generation: preview_generation,
                                        turn_id,
                                        text,
                                    });
                                }
                            },
                        )
                        .await?;
                    let timed = input.finished.await.map_err(|_| InferenceFailure {
                        message: "Live ASR input ended without a completed audio turn".into(),
                    })?;
                    let Some(timed) = timed else {
                        return Ok(None);
                    };
                    job.utterance = timed.utterance;
                    job.source_start_ms = timed.source_start_ms;
                    job.source_end_ms = timed.source_end_ms;
                    job.speaker_id = timed.speaker_id;
                    Some((transcript, started.elapsed()))
                } else {
                    None
                };
                inference
                    .transcribe(
                        &job.utterance.samples,
                        &job.source_language,
                        &job.target_language,
                        job.translation_options.asr_only,
                        &mut adaptive_route,
                        &prompt_graph_for_revision,
                        prompt_context,
                        &recognition_evidence.texts(),
                        streamed,
                    )
                    .instrument(tracing::info_span!(
                        "asr",
                        turn_id = %job.turn_id,
                        start_ms = job.source_start_ms,
                        end_ms = job.source_end_ms
                    ))
                    .await
            };
            let recognized_result = tokio::select! {
                result = recognize => result,
                changed = generation.changed() => {
                    drop(asr_permit);
                    if changed.is_err() {
                        break;
                    }
                    continue;
                }
            };
            drop(asr_permit);
            recognized_result
        };
        if was_live && !matches!(&recognized_result, Ok(Some(_))) {
            let _ = events
                .send(InferenceEvent::RecognitionPreview {
                    generation: job.generation,
                    turn_id: job.turn_id.clone(),
                    text: String::new(),
                })
                .await;
        }
        let mut recognized = match recognized_result {
            Ok(Some(recognized)) => recognized,
            Ok(None) => {
                info!(
                    turn_id = %job.turn_id,
                    start_ms = job.source_start_ms,
                    end_ms = job.source_end_ms,
                    "No usable ASR text; no subtitle emitted for this audio interval"
                );
                if !job.revisable
                    && matches!(
                        job.utterance.end_reason,
                        UtteranceEndReason::Flushed | UtteranceEndReason::SpeakerChange
                    )
                    && let Some(tail) = sentence_assembler.take_pending()
                {
                    prepared_work.push_back(InferenceWork::Prepared(tail));
                }
                if events
                    .send(InferenceEvent::WindowObserved {
                        generation: job.generation,
                        text_units: 0,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
            Err(failure) => {
                warn!(
                    turn_id = %job.turn_id,
                    start_ms = job.source_start_ms,
                    end_ms = job.source_end_ms,
                    error = %failure.message,
                    "ASR failed for this audio interval"
                );
                prepared_work.push_back(InferenceWork::ErrorFence {
                    generation: job.generation,
                    message: failure.message,
                });
                continue;
            }
        };
        let overlap_frames = job.utterance.overlap_frames;
        let overlap_ratio = (overlap_frames.saturating_mul(FRAME_SAMPLES) as f32
            / job.utterance.samples.len().max(1) as f32)
            .clamp(0.0, 1.0);
        if !is_prepared
            && !job.revisable
            && events
                .send(InferenceEvent::RecognitionReference {
                    generation: job.generation,
                    source_text: recognized.source_text.clone(),
                    samples: job.utterance.samples.clone(),
                })
                .await
                .is_err()
        {
            break;
        }
        if !is_prepared
            && !job.revisable
            && overlap_frames > 0
            && let Some((_, previous)) = &previous_transcript
            && !recognized.remove_overlap_with(previous)
        {
            info!(
                turn_id = %job.turn_id,
                start_ms = job.source_start_ms,
                end_ms = job.source_end_ms,
                overlap_frames,
                "ASR overlap contained no new text; suppressing duplicate result"
            );
            if was_live {
                let _ = events
                    .send(InferenceEvent::RecognitionPreview {
                        generation: job.generation,
                        turn_id: job.turn_id.clone(),
                        text: String::new(),
                    })
                    .await;
            }
            if matches!(
                job.utterance.end_reason,
                UtteranceEndReason::Flushed | UtteranceEndReason::SpeakerChange
            ) && let Some(tail) = sentence_assembler.take_pending()
            {
                prepared_work.push_back(InferenceWork::Prepared(tail));
            }
            if events
                .send(InferenceEvent::WindowObserved {
                    generation: job.generation,
                    text_units: 0,
                })
                .await
                .is_err()
            {
                break;
            }
            continue;
        }
        let speaker_id = resolve_speaker(
            &inference,
            &job,
            speaker_enabled,
            speaker_mode,
            &mut diarizer,
            &mut speaker_load_failed,
        );
        let window_text_units = text_density_units(&recognized.source_text);
        if job.revisable {
            let same_input = active_revisable_transcript.as_ref().is_some_and(|active| {
                active.generation == job.generation && active.audio_turn_id == audio_turn_id
            });
            let same_speaker_and_language =
                active_revisable_transcript.as_ref().is_some_and(|active| {
                    active.source_language == recognized.source_language
                        && active.target_language == recognized.target_language
                        && (active.speaker_id == speaker_id
                            || active.speaker_id == "speaker-unknown")
                });
            let source_snapshot = if !same_input || !same_speaker_and_language {
                if same_input {
                    job.topic_turn_id = job.turn_id.clone();
                }
                active_revisable_transcript = Some(RevisableRecognition {
                    generation: job.generation,
                    audio_turn_id,
                    logical_turn_id: job.topic_turn_id.clone(),
                    source_language: recognized.source_language.clone(),
                    target_language: recognized.target_language.clone(),
                    speaker_id: speaker_id.clone(),
                    start_ms: job.source_start_ms,
                    transcript: RevisableTranscript::new(&recognized.source_text),
                });
                active_revisable_transcript
                    .as_ref()
                    .expect("active recognition")
                    .transcript
                    .text()
            } else {
                let active = active_revisable_transcript
                    .as_mut()
                    .expect("active recognition");
                active.speaker_id = speaker_id.clone();
                active
                    .transcript
                    .update(&recognized.source_text, overlap_ratio)
            };
            let active = active_revisable_transcript
                .as_ref()
                .expect("active recognition");
            job.source_start_ms = active.start_ms;
            recognized.apply_source_correction(source_snapshot);
            recognized.prepare_sentence_snapshot();
        }
        if *generation.borrow() != job.generation {
            continue;
        }
        if !is_prepared
            && events
                .send(InferenceEvent::WindowObserved {
                    generation: job.generation,
                    text_units: window_text_units,
                })
                .await
                .is_err()
        {
            break;
        }
        if !is_prepared && !job.revisable {
            recognition_bias.clear();
            if let Some((_, _, gate)) = &active_sentence_gate {
                gate.finish();
            }
            previous_transcript = Some((job.generation, recognized.source_text.clone()));
            job.source_start_ms = (job.source_start_ms
                + overlap_frames as f64 * FRAME_SAMPLES as f64 * 1000.0
                    / f64::from(SAMPLE_RATE_HZ))
            .min(job.source_end_ms);
            job.utterance.overlap_frames = 0;
            job.speaker_id = Some(speaker_id);
            let prepared = sentence_assembly::PreparedRecognition {
                job,
                recognized,
                asr_context,
                prompt_graph: prompt_graph_for_revision,
                queue_elapsed: job_queue_elapsed,
            };
            match sentence_assembler.push(prepared, inference.asr_punctuation_mode()) {
                Ok(ready) => {
                    info!(
                        ready_sentences = ready
                            .iter()
                            .map(|part| part.recognized.segments.len())
                            .sum::<usize>(),
                        retained_characters = sentence_assembler.pending().map_or(0, |tail| tail
                            .recognized
                            .source_text
                            .chars()
                            .count()),
                        "final ASR sentence assembly completed"
                    );
                    prepared_work.extend(ready.into_iter().map(InferenceWork::Prepared));
                    if let Some(tail) = sentence_assembler.pending() {
                        prepared_work.push_back(InferenceWork::Unfinished(tail.clone()));
                    }
                }
                Err(overflow) => {
                    prepared_work.extend(overflow.ready.into_iter().map(InferenceWork::Prepared));
                    prepared_work.push_back(InferenceWork::AssemblyLimit(overflow.visible));
                }
            }
            continue;
        }
        let standalone_gate;
        let sentence_gate = if job.revisable {
            if active_sentence_gate
                .as_ref()
                .is_none_or(|(epoch, turn, _)| {
                    *epoch != job.generation || *turn != job.topic_turn_id
                })
            {
                recognition_bias.clear();
                if let Some((_, _, gate)) = &active_sentence_gate {
                    gate.finish();
                }
                active_sentence_gate = Some((
                    job.generation,
                    job.topic_turn_id.clone(),
                    sentence_gate::SentenceGate::new(),
                ));
            }
            &active_sentence_gate
                .as_ref()
                .expect("active sentence gate")
                .2
        } else {
            recognition_bias.clear();
            if let Some((_, _, gate)) = &active_sentence_gate {
                gate.finish();
            }
            standalone_gate = sentence_gate::SentenceGate::new();
            &standalone_gate
        };
        let sentence_end = if job.revisable {
            job.utterance.end_reason
        } else {
            // The assembler has already separated complete sentences.
            UtteranceEndReason::Flushed
        };
        let completed_sentences =
            sentence_gate::completed_sentences(&recognized.segments, sentence_end);
        if job.revisable && inference.asr_supports_recognition_bias() {
            recognition_bias.observe(
                &job,
                &recognized.source_text,
                &recognized.source_language,
                &speaker_id,
                completed_sentences,
            );
        } else {
            recognition_bias.clear();
        }
        // Bound ordinary turns without serializing recognition behind MT.
        // Source-only history supplies context while preceding translations run.
        if !job.revisable
            && !wait_for_translations(
                &mut pending_translations,
                TRANSLATION_CONCURRENCY_PER_SESSION - 1,
            )
            .await
        {
            break;
        }
        if *generation.borrow() != job.generation {
            continue;
        }
        let overlap_ms =
            overlap_frames as f64 * FRAME_SAMPLES as f64 * 1_000.0 / f64::from(SAMPLE_RATE_HZ);
        let non_overlapping_start_ms = if job.revisable {
            job.source_start_ms
        } else {
            (job.source_start_ms + overlap_ms).min(job.source_end_ms)
        };
        let boundary = segment_boundary(&job.utterance.end_reason);
        let stream_window = StreamWindowContext {
            start_ms: non_overlapping_start_ms,
            end_ms: job.source_end_ms,
            revisable: job.revisable,
            overlap_ratio,
            boundary,
            authoritative_snapshot: job.revisable || is_prepared,
            revision: job.revision,
        };
        let wire_turn_id = if job.revisable {
            job.topic_turn_id.clone()
        } else {
            job.turn_id.clone()
        };
        let context_binding = task_context.borrow().clone();
        let memory_turn_id = format!("{namespace}/{}", job.topic_turn_id);
        context_binding.observe(&memory_turn_id);
        let history_speaker = format!("{input_source}/{speaker_id}");
        if !job.revisable {
            context_binding.record(
                xrtranslate_prompt::PromptTurn {
                    turn_id: Some(memory_turn_id.clone()),
                    speaker_id: history_speaker.clone(),
                    source_language: recognized.source_language.clone(),
                    target_language: recognized.target_language.clone(),
                    source_text: recognized.source_text.clone(),
                    translated_text: String::new(),
                },
                job.revision,
            );
        }
        let task_reference = context_binding.snapshot(
            &memory_turn_id,
            &history_speaker,
            &recognized.source_language,
            &recognized.target_language,
        );
        recognition_evidence.record(&memory_turn_id, vec![recognized.source_text.clone()]);
        let translation_context = match corpus_session
            .prepare_translation(&PrepareTranslationRequest {
                asr_context_id: asr_context.context_id,
                turn_id: Some(job.topic_turn_id.clone()),
                context_evidence: context_evidence(&task_reference),
                source_language: recognized.source_language.clone(),
                target_language: recognized.target_language.clone(),
                recognized_text: recognized.source_text.clone(),
                segments: recognized
                    .segments
                    .iter()
                    .map(|segment| segment.translation_text.clone())
                    .collect(),
                budgets: context_budgets,
            })
            .await
        {
            Ok(context) => context,
            Err(message) => {
                let mut fallback_segments = segment_contexts(
                    &recognized.segments,
                    &[],
                    wire_turn_id.clone(),
                    speaker_id.clone(),
                    stream_window,
                );
                if is_prepared {
                    for context in &mut fallback_segments {
                        context.timing = SegmentTiming::EstimatedTextPartition;
                    }
                }
                // Corpus is optional enrichment. Preserve successful ASR even
                // when context selection is temporarily unavailable.
                let _ = events
                    .send(InferenceEvent::Recognized {
                        generation: job.generation,
                        recognized,
                        segments: fallback_segments,
                        reference_samples: (!is_prepared).then(|| job.utterance.samples.clone()),
                    })
                    .await;
                if events
                    .send(InferenceEvent::Error {
                        generation: job.generation,
                        scope: ErrorScope::Request,
                        message: message.to_string(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };
        let additional_source = recognized.clone();
        let translation_context_segments =
            align_translation_contexts(&recognized.segments, &translation_context.segments);
        recognized.apply_terminology(
            &translation_context.source_corrections,
            &translation_context_segments,
        );
        let sentence_readiness =
            sentence_gate.observe(job.revision, &recognized.segments, completed_sentences);
        stable_translation_cache.lock().await.retain(|key, output| {
            key.turn_id == memory_turn_id
                && recognized
                    .segments
                    .get(key.segment_index.saturating_sub(1) as usize)
                    .is_some_and(|segment| segment.source_text == output.source_text)
        });
        if !is_prepared {
            previous_transcript = Some((job.generation, recognized.source_text.clone()));
        }
        info!(
            asr_ms = recognized.asr_elapsed.as_millis(),
            segments = recognized.segments.len(),
            "ASR completed an utterance"
        );
        let asr_elapsed = recognized.asr_elapsed;
        let source_language = recognized.source_language.clone();
        let target_language = recognized.target_language.clone();
        let segments = recognized.segments.clone();
        let mut segment_contexts = segment_contexts(
            &segments,
            &translation_context_segments,
            wire_turn_id,
            speaker_id.clone(),
            stream_window,
        );
        if is_prepared {
            for context in &mut segment_contexts {
                context.timing = SegmentTiming::EstimatedTextPartition;
            }
        }
        let additional_turn = match additional_scope
            .prepare(
                &corpus_client,
                job.generation,
                job.translation_options
                    .additional_target_lang
                    .as_deref()
                    .filter(|_| !job.translation_options.asr_only),
                &additional_source,
                context_budgets,
                &job.topic_turn_id,
                &history_speaker,
                &context_binding,
                &memory_turn_id,
                job.revision,
            )
            .await
        {
            Ok(context) => context,
            Err(message) => {
                let _ = events
                    .send(InferenceEvent::Error {
                        generation: job.generation,
                        scope: ErrorScope::Request,
                        message,
                    })
                    .await;
                continue;
            }
        };
        let asr_only = job.translation_options.asr_only;
        if events
            .send(InferenceEvent::Recognized {
                generation: job.generation,
                recognized,
                segments: segment_contexts.clone(),
                reference_samples: (!is_prepared).then(|| job.utterance.samples.clone()),
            })
            .await
            .is_err()
        {
            break;
        }
        let translation_generation = generation.clone();
        let event_generation = job.generation;
        let workload = job.workload;
        let turn_started_at = job.enqueued_at;
        let queue_elapsed = job_queue_elapsed;
        let prompt_contexts = segments
            .iter()
            .enumerate()
            .map(|(index, _)| {
                prompt_context_for_segment(
                    &source_language,
                    &target_language,
                    &translation_context_segments[index],
                    &task_reference,
                    &segments,
                    index,
                    translation_tokens,
                )
            })
            .collect::<Vec<_>>();
        let turn_evidence = recognition_evidence.clone();
        let inference = inference.clone();
        let scheduler = scheduler.clone();
        let logical_turn_id = memory_turn_id;
        let history_speaker_id = history_speaker;
        let history_source_language = source_language.clone();
        let history_target_language = target_language.clone();
        // One immutable graph drives every provider page in this revision.
        let prompt_graph_for_turn = prompt_graph_for_revision;
        let prompt_mode_for_turn = if job.revisable {
            PromptMode::PseudoStreaming
        } else {
            PromptMode::Ordinary
        };
        let prompt_graph_fingerprint = prompt_graph_for_turn.fingerprint();
        let stable_translation_cache = Arc::clone(&stable_translation_cache);
        let cache_turn_id = logical_turn_id.clone();
        let translation_events = events.clone();
        let prompt_traces = prompt_traces.clone();
        let asr_revision = job.revision;
        let (published, preceding) = if job.revisable {
            (None, None)
        } else {
            let (published, next) = tokio::sync::oneshot::channel();
            (Some(published), publication_tail.replace(next))
        };
        let publication = async move {
            if let Some(preceding) = preceding {
                let _ = preceding.await;
            }
        }
        .boxed()
        .shared();
        pending_translations.push(tokio::spawn(async move {
            let translations = futures_util::stream::iter(
                segments
                    .into_iter()
                    .zip(segment_contexts)
                    .zip(translation_context_segments)
                    .zip(prompt_contexts),
            )
            .map(|(((segment, mut segment_context), corpus_context), mut prompt_context)| {
                let inference = inference.clone();
                let scheduler = scheduler.clone();
                let source_language = source_language.clone();
                let target_language = target_language.clone();
                let source_for_terms = segment.translation_text.clone();
                let prompt_terms = corpus_context.prompt_terms.clone();
                let prompt_graph = prompt_graph_for_turn.clone();
                let preview_events = translation_events.clone();
                let prompt_traces = prompt_traces.clone();
                let trace_generation = translation_generation.clone();
                let preview_generation = translation_generation.clone();
                let preview_source = segment.source_text.clone();
                let additional_segment = additional_turn.as_ref().and_then(|turn| turn.segment(segment_context.segment_index.saturating_sub(1) as usize));
                let stable_translation_cache = Arc::clone(&stable_translation_cache);
                let cache_turn_id = cache_turn_id.clone();
                let prompt_graph_fingerprint = prompt_graph_fingerprint.clone();
                let readiness = sentence_readiness.clone();
                let preview_publication = publication.clone();
                let mut gate_generation = translation_generation.clone();
                async move {
                    if *gate_generation.borrow_and_update() != event_generation { return None; }
                    let ready = tokio::select! {
                        ready = readiness.clone().wait(asr_revision, segment_context.segment_index.saturating_sub(1) as usize) => ready,
                        _ = gate_generation.changed() => false,
                    };
                    if !ready { return None; }
                    segment_context.revisable = false;
                    segment_context.authoritative_snapshot = false;
                    let preview_context = segment_context.clone();
                    prompt_context.mode = prompt_mode_for_turn;
                    let cache_key = SentenceTranslationKey {
                        additional_target: additional_segment.as_ref().map(|segment| segment.target.clone()),
                        asr_only,
                        turn_id: cache_turn_id,
                        segment_index: segment_context.segment_index,
                        source_language: source_language.clone(),
                        target_language: target_language.clone(),
                        prompt_graph: prompt_graph_fingerprint,
                    };
                    let sentence_index = segment_context.segment_index.saturating_sub(1) as usize;
                    if !readiness.contains(sentence_index, &segment.source_text) {
                        return None;
                    }
                    let cell = if prompt_mode_for_turn == PromptMode::PseudoStreaming {
                        let mut cache = stable_translation_cache.lock().await;
                        let entry = cache.entry(cache_key).or_insert_with(|| CachedSentenceTranslation {
                            source_text: segment.source_text.clone(),
                            result: Arc::new(tokio::sync::Mutex::new(None)),
                        });
                        if entry.source_text != segment.source_text {
                            *entry = CachedSentenceTranslation {
                                source_text: segment.source_text.clone(),
                                result: Arc::new(tokio::sync::Mutex::new(None)),
                            };
                        }
                        Arc::clone(&entry.result)
                    } else {
                        Arc::new(tokio::sync::Mutex::new(None))
                    };
                    let cached_output = tokio::select! {
                        output = cell.lock_owned() => output,
                        _ = gate_generation.changed() => return None,
                        () = readiness.source_changed(sentence_index, &segment.source_text) => return None,
                    };
                    let cached = cached_output.clone();
                    let already_translated = cached.is_some();
                    let output = if let Some(output) = cached {
                        Ok(output)
                    } else {
                        if !readiness.contains(sentence_index, &segment.source_text)
                            || *gate_generation.borrow() != event_generation {
                            return None;
                        }
                        let preview_readiness = readiness.clone();
                        let sentence_index = segment_context.segment_index.saturating_sub(1) as usize;
                        let activity = if asr_only { None } else { TranslationActivityGuard::begin(
                            &preview_events,
                            event_generation,
                        ).await };
                        let output = tokio::select! {
                            output = translation_outputs::translate(
                                &inference, &scheduler, workload,
                                &segment,
                                &source_language,
                                &target_language,
                                prompt_graph,
                                prompt_context,
                                additional_segment, asr_only,
                                move |translated_text| {
                                    let events = preview_events.clone();
                                    let generation = preview_generation.clone();
                                    let mut context = preview_context.clone();
                                    let source_text = preview_source.clone();
                                    let readiness = preview_readiness.clone();
                                    // Never hold an inference slot while waiting for an older
                                    // subtitle. Its successor's final result is still retained.
                                    let publish = preview_publication.clone().now_or_never().is_some();
                                    async move {
                                        if publish && *generation.borrow() == event_generation
                                            && readiness.contains(sentence_index, &source_text) {
                                            context.revision = readiness.revision();
                                            let _ = events.send(InferenceEvent::TranslationPreview {
                                                generation: event_generation, source_text, translated_text, context,
                                            }).await;
                                        }
                                    }
                                },
                                move |trace| {
                                    let current = trace_generation.borrow();
                                    if *current == event_generation {
                                        prompt_traces.send_replace(Some((event_generation, trace.clone())));
                                    }
                                },
                            )
                            => output,
                            _ = gate_generation.changed() => return None,
                            () = readiness.source_changed(sentence_index, &segment.source_text) => return None,
                        };
                        drop(activity);
                        if !readiness.contains(sentence_index, &segment.source_text)
                            || *gate_generation.borrow() != event_generation {
                            return None;
                        }
                        output
                    };
                    Some((segment_context, source_for_terms, prompt_terms, output, already_translated, cached_output))
                }
            })
            .buffered(TRANSLATION_CONCURRENCY_PER_SESSION);
            tokio::pin!(translations);
            let mut completed_pairs = Vec::new();
            let mut additional_pairs = Vec::new();
            let mut cancelled = false;
            while let Some(result) = translations.next().await {
                let Some((
                    mut segment_context,
                    source_for_terms,
                    prompt_terms,
                    mut output,
                    already_translated,
                    mut cached_output,
                )) = result
                else {
                    continue;
                };
                publication.clone().await;
                if *translation_generation.borrow() != event_generation {
                    cancelled = true;
                    break;
                }
                if output.as_ref().is_ok_and(|translated| {
                    !sentence_readiness.contains(
                        segment_context.segment_index.saturating_sub(1) as usize,
                        &translated.source_text,
                    )
                }) {
                    continue;
                }
                if already_translated {
                    if let Ok(translated) = &output {
                        additional_pairs.extend(
                            translated
                                .additional_translations
                                .iter()
                                .filter_map(|extra| {
                                    translated.additional_source_text.as_ref().map(|source| {
                                        (source.clone(), extra.translated_text.clone())
                                    })
                                }),
                        );
                        completed_pairs.push((
                            translated.source_text.clone(),
                            translated.translated_text.clone(),
                        ));
                    }
                    continue;
                }
                let Ok(permit) = translation_events.reserve().await else {
                    return;
                };
                if *translation_generation.borrow() != event_generation {
                    cancelled = true;
                    break;
                }
                if output.as_ref().is_ok_and(|translated| {
                    !sentence_readiness.contains(
                        segment_context.segment_index.saturating_sub(1) as usize,
                        &translated.source_text,
                    )
                }) {
                    continue;
                }
                if let Ok(translated) = &mut output {
                    let rewrite = rewrite_translation_terms(
                        &source_for_terms,
                        &translated.translated_text,
                        &translated.target_language,
                        &prompt_terms,
                    );
                    translated.translated_text = rewrite.translated_text;
                    translated.term_matches = rewrite.term_matches;
                    additional_pairs.extend(translated.additional_translations.iter().filter_map(
                        |extra| {
                            translated
                                .additional_source_text
                                .as_ref()
                                .map(|source| (source.clone(), extra.translated_text.clone()))
                        },
                    ));
                    completed_pairs.push((
                        translated.source_text.clone(),
                        translated.translated_text.clone(),
                    ));
                }
                *cached_output = output.as_ref().ok().cloned();
                segment_context.revision = sentence_readiness.revision();
                permit.send(InferenceEvent::Translation {
                    generation: event_generation,
                    target_language: target_language.clone(),
                    queue_elapsed,
                    asr_elapsed,
                    total_elapsed: turn_started_at.elapsed(),
                    context: segment_context,
                    output,
                });
            }
            // A newer revision records the complete sentence set; an older
            // task must not overwrite it with a prefix after finishing late.
            cancelled |= !sentence_readiness.is_current(asr_revision);
            if !cancelled
                && *translation_generation.borrow() == event_generation
                && let Some(additional) = &additional_turn
            {
                additional.record(
                    history_speaker_id.clone(),
                    &history_source_language,
                    &additional_pairs,
                );
            }
            if !cancelled
                && *translation_generation.borrow() == event_generation
                && let Some(turn) = completed_turn(
                    logical_turn_id,
                    history_speaker_id,
                    &history_source_language,
                    &history_target_language,
                    &completed_pairs,
                )
            {
                turn_evidence.record(
                    turn.turn_id.as_deref().unwrap_or_default(),
                    vec![turn.source_text.clone(), turn.translated_text.clone()],
                );
                context_binding.record(turn, asr_revision);
            }
            drop(published); // Release the next turn even after failure or cancellation.
        }));
    }
    additional_scope.close().await;
    let _ = corpus_session.close().await;
}

/// Show retained source immediately, while its unfinished sentence remains
/// ineligible for translation. The same turn identity is finalized later.
async fn emit_unfinished_recognition(
    events: &mpsc::Sender<InferenceEvent>,
    pending: &sentence_assembly::PreparedRecognition,
) -> bool {
    let mut recognized = pending.recognized.clone();
    recognized.prepare_sentence_snapshot();
    let mut segments = segment_contexts(
        &recognized.segments,
        &[],
        pending.job.turn_id.clone(),
        pending.job.speaker_id.clone().unwrap_or_default(),
        StreamWindowContext {
            start_ms: pending.job.source_start_ms,
            end_ms: pending.job.source_end_ms,
            revisable: true,
            overlap_ratio: 0.0,
            boundary: SegmentBoundary::DurationLimit,
            authoritative_snapshot: true,
            revision: pending.job.revision,
        },
    );
    for context in &mut segments {
        context.timing = SegmentTiming::EstimatedTextPartition;
    }
    events
        .send(InferenceEvent::Recognized {
            generation: pending.job.generation,
            recognized,
            segments,
            reference_samples: None,
        })
        .await
        .is_ok()
}

async fn send_prompt_trace(
    writer: &mpsc::Sender<OutboundMessage>,
    generation: PipelineGeneration,
    current: Option<(PipelineGeneration, PromptExecutionTrace)>,
) -> Result<(), axum::Error> {
    if let Some((trace_generation, trace)) = current
        && trace_generation == generation
    {
        send_event(writer, Some(generation), ServerEvent::PromptTrace(trace)).await?;
    }
    Ok(())
}

async fn handle_inference_event(
    writer: &mpsc::Sender<OutboundMessage>,
    session: &mut SessionAdapter,
    current_generation: PipelineGeneration,
    event: InferenceEvent,
    tts: Option<&TtsAdapter>,
    tts_jobs: Option<&mut VecDeque<TtsSynthesisJob>>,
    voice_name: &str,
    voice_ready: bool,
    max_input_chars: usize,
) -> Result<bool, axum::Error> {
    // A completion only removes its unique request; allow it through after a
    // reset even when the corresponding result is intentionally discarded.
    let completion = matches!(
        &event,
        InferenceEvent::TranslationActivity { activity, .. } if !activity.active
    );
    if event.generation() != current_generation && !completion {
        return Ok(false);
    }
    let mut tts_queued = false;
    match event {
        InferenceEvent::WindowObserved { .. } | InferenceEvent::RecognitionReference { .. } => {}
        InferenceEvent::RecognitionPreview {
            generation,
            turn_id,
            text,
        } => {
            if session
                .submit_recognized_for_route_and_turn(generation.route_epoch, text, false, turn_id)
                .map_err(axum::Error::new)?
            {
                send_session_output(writer, session, generation).await?;
            }
        }
        InferenceEvent::Recognized {
            generation,
            recognized,
            segments,
            reference_samples: _,
        } => {
            if let Some(target_lang) = &recognized.route_switched {
                send_event(
                    writer,
                    Some(generation),
                    ServerEvent::RouteChanged(RouteChanged {
                        source_lang: "auto".to_string(),
                        target_lang: target_lang.clone(),
                    }),
                )
                .await?;
            }
            let turn_id = segments
                .first()
                .map(|context| context.turn_id.clone())
                .unwrap_or_else(|| session.turn_id());
            let asr_prompt_trace = recognized.prompt_trace.clone();
            if !session
                .submit_recognized_for_route_and_turn(
                    generation.route_epoch,
                    recognized.source_text,
                    true,
                    turn_id,
                )
                .map_err(axum::Error::new)?
            {
                return Ok(false);
            }
            send_session_output(writer, session, generation).await?;
            for (segment, context) in recognized.segments.into_iter().zip(segments) {
                send_event(
                    writer,
                    Some(generation),
                    session.source_segment_ready_for_turn(
                        segment.source_text,
                        context,
                        asr_prompt_trace.clone(),
                    ),
                )
                .await?;
            }
        }
        InferenceEvent::TranslationActivity {
            generation,
            activity,
        } => {
            send_event(
                writer,
                activity.active.then_some(generation),
                ServerEvent::TranslationActivity(activity),
            )
            .await?;
        }
        InferenceEvent::TranslationPreview {
            generation,
            source_text,
            translated_text,
            context,
        } => {
            send_event(
                writer,
                Some(generation),
                ServerEvent::TranslationPreview(xrtranslate_protocol::TranslationPreview {
                    source_text,
                    translated_text,
                    turn_id: context.turn_id,
                    segment_index: context.segment_index,
                    revision: context.revision,
                    speaker_id: context.speaker_id,
                }),
            )
            .await?;
        }
        InferenceEvent::Translation {
            generation,
            target_language,
            queue_elapsed,
            asr_elapsed,
            total_elapsed,
            context,
            output,
        } => {
            let output = match output {
                Ok(output) => output,
                Err(error) if generation.route_epoch == session.route_epoch() => {
                    send_scoped_error(writer, generation, error.message, ErrorScope::Request)
                        .await?;
                    return Ok(false);
                }
                Err(_) => return Ok(false),
            };
            let tts_text = output.translated_text.clone();
            let speak_translation = session.tts_enabled()
                && !context.revisable
                && !output.asr_only
                && !tts_text.trim().is_empty();
            if session
                .submit_translation_segment_for_route_and_turn(
                    generation.route_epoch,
                    output.source_text,
                    output.translated_text,
                    (output.source_language, output.target_language),
                    output.term_matches,
                    output.additional_translations,
                    output.asr_only,
                    LatencyMetrics {
                        queue_ms: millis(queue_elapsed),
                        asr_ms: millis(asr_elapsed),
                        mt_ms: millis(output.mt_elapsed),
                        tts_ms: 0,
                        total_ms: millis(total_elapsed),
                    },
                    context,
                )
                .map_err(axum::Error::new)?
            {
                send_session_output(writer, session, generation).await?;
                if speak_translation && !voice_ready {
                    send_scoped_error(
                        writer,
                        generation,
                        "No speech voice is ready. Select a voice in the speech settings.".into(),
                        ErrorScope::Request,
                    )
                    .await?;
                    return Ok(false);
                }
                if speak_translation
                    && let Some(adapter) = tts
                    && let Some(tts_jobs) = tts_jobs
                {
                    if !adapter.supports_language(&target_language) {
                        send_scoped_error(writer, generation, format!("The selected TTS model does not support {target_language}. Choose another model on the Welcome Page."), ErrorScope::Request).await?;
                        return Ok(false);
                    }
                    let text_chunks = split_tts_text(&tts_text, max_input_chars);
                    if !text_chunks.is_empty() {
                        info!(
                            generation = ?generation,
                            voice = voice_name,
                            input_chars = tts_text.chars().count(),
                            chunk_count = text_chunks.len(),
                            "TTS synthesis queued"
                        );
                        tts_jobs.push_back(TtsSynthesisJob {
                            generation,
                            tts_epoch: session.tts_epoch(),
                            text_chunks,
                            voice_name: voice_name.to_owned(),
                            target_language,
                        });
                        tts_queued = true;
                    }
                }
            }
        }
        InferenceEvent::StreamEnded { turn_id, .. } => {
            send_event(
                writer,
                Some(current_generation),
                ServerEvent::RecognitionStreamEnded(RecognitionStreamEnded { turn_id }),
            )
            .await?;
        }
        InferenceEvent::Drained { .. } => {}
        InferenceEvent::Error {
            generation,
            message,
            scope,
        } if generation.route_epoch == session.route_epoch() => {
            send_scoped_error(writer, generation, message, scope).await?
        }
        InferenceEvent::Error { .. } => {}
    }
    Ok(tts_queued)
}

fn text_density_units(text: &str) -> usize {
    let mut units = 0;
    let mut in_word = false;
    for character in text.chars() {
        if matches!(
            character as u32,
            0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
        ) {
            units += 1;
            in_word = false;
        } else if character.is_alphanumeric() || character == '\'' {
            if !in_word {
                units += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    units
}

/// Keeps recognition segments total with the corpus response. Output-specific
/// corrections retain these shared boundaries; an incomplete context response
/// must never cause a plain `zip` to silently drop a recognized segment.
fn align_translation_contexts(
    segments: &[xrtranslate_engine::TranslationSegmentPair],
    contexts: &[CorpusSegmentContext],
) -> Vec<CorpusSegmentContext> {
    if segments.len() == contexts.len() {
        return contexts.to_vec();
    }
    warn!(
        segment_count = segments.len(),
        context_count = contexts.len(),
        "translation context count changed after source correction; preserving every segment"
    );
    segments
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            contexts
                .get(index)
                .cloned()
                .unwrap_or_else(|| CorpusSegmentContext {
                    corrected_text: segment.translation_text.clone(),
                    prompt_terms: Vec::new(),
                    source_corrections: Vec::new(),
                    activation_matches: Vec::new(),
                    context_matches: Vec::new(),
                })
        })
        .collect()
}

fn segment_contexts(
    segments: &[xrtranslate_engine::TranslationSegmentPair],
    corpus_contexts: &[CorpusSegmentContext],
    turn_id: String,
    speaker_id: String,
    window: StreamWindowContext,
) -> Vec<SegmentContext> {
    let timing = if segments.len() == 1 {
        SegmentTiming::UtteranceWindow
    } else {
        SegmentTiming::EstimatedTextPartition
    };
    let weights = segments
        .iter()
        // Latin text duration tracks spoken words better than punctuation and
        // byte/character length, while CJK text naturally uses one unit per
        // ideograph or kana. This is still an estimate and is labelled as such
        // in SegmentTiming rather than pretending to be word alignment.
        .map(|segment| text_density_units(&segment.source_text).max(1))
        .collect::<Vec<_>>();
    let total_weight = weights.iter().sum::<usize>().max(1) as f64;
    let duration = (window.end_ms - window.start_ms).max(0.0);
    let mut consumed = 0usize;
    weights
        .into_iter()
        .enumerate()
        .map(|(index, weight)| {
            let start = window.start_ms + duration * consumed as f64 / total_weight;
            consumed += weight;
            let end = if index + 1 == segments.len() {
                window.end_ms
            } else {
                window.start_ms + duration * consumed as f64 / total_weight
            };
            let corpus_context = corpus_contexts.get(index);
            SegmentContext {
                turn_id: turn_id.clone(),
                segment_index: u32::try_from(index + 1).unwrap_or(u32::MAX),
                segment_count: u32::try_from(segments.len()).unwrap_or(u32::MAX),
                speaker_id: speaker_id.clone(),
                source_start_ms: start,
                source_end_ms: end,
                timing,
                boundary: window.boundary,
                // Only the final segment is still mutable. Earlier sentence
                // boundaries are committed subtitle/meeting units while the
                // whole list remains one atomic snapshot for consumers.
                revisable: window.revisable && index + 1 == segments.len(),
                overlap_ratio: window.overlap_ratio,
                authoritative_snapshot: window.authoritative_snapshot,
                revision: window.revision,
                activation_matches: corpus_context
                    .map(|context| context.activation_matches.clone())
                    .unwrap_or_default(),
                context_matches: corpus_context.map_or_else(Vec::new, |context| {
                    let mut matches = context.context_matches.clone();
                    let rewrite = rewrite_recognition_terms(
                        &context.corrected_text,
                        &context.source_corrections,
                    );
                    matches.extend(rewrite.term_matches);
                    matches
                }),
            }
        })
        .collect()
}

fn segment_boundary(reason: &UtteranceEndReason) -> SegmentBoundary {
    match reason {
        UtteranceEndReason::Silence => SegmentBoundary::Silence,
        UtteranceEndReason::AdaptiveSilence => SegmentBoundary::AdaptiveSilence,
        UtteranceEndReason::MaxActiveFrames => SegmentBoundary::DurationLimit,
        UtteranceEndReason::SpeakerChange => SegmentBoundary::SpeakerChange,
        UtteranceEndReason::Flushed => SegmentBoundary::InputBoundary,
    }
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

async fn send_session_output(
    writer: &mpsc::Sender<OutboundMessage>,
    session: &mut SessionAdapter,
    generation: PipelineGeneration,
) -> Result<(), axum::Error> {
    debug_assert_eq!(generation.route_epoch, session.route_epoch());
    for output in session.drain_wire_output() {
        match output {
            WireOutput::Event(event) => send_event(writer, Some(generation), event).await?,
            WireOutput::Pcm(pcm) => writer
                .send(OutboundMessage::current(
                    generation,
                    Message::Binary(pcm.into()),
                ))
                .await
                .map_err(axum::Error::new)?,
        }
    }
    Ok(())
}

async fn send_error(
    writer: &mpsc::Sender<OutboundMessage>,
    message: String,
) -> Result<(), axum::Error> {
    warn!(%message, "session error");
    send_event(
        writer,
        None,
        ServerEvent::Error(ErrorEvent {
            message,
            scope: ErrorScope::Session,
        }),
    )
    .await
}

async fn send_scoped_error(
    writer: &mpsc::Sender<OutboundMessage>,
    generation: PipelineGeneration,
    message: String,
    scope: ErrorScope,
) -> Result<(), axum::Error> {
    warn!(?generation, ?scope, %message, "inference error");
    send_event(
        writer,
        Some(generation),
        ServerEvent::Error(ErrorEvent { message, scope }),
    )
    .await
}

async fn send_event(
    writer: &mpsc::Sender<OutboundMessage>,
    generation: Option<PipelineGeneration>,
    event: ServerEvent,
) -> Result<(), axum::Error> {
    let json = serde_json::to_string(&event).expect("protocol DTO must serialize");
    writer
        .send(OutboundMessage {
            generation,
            message: Message::Text(json.into()),
        })
        .await
        .map_err(axum::Error::new)
}

/// Drain queued client controls until the close handshake completes, so Windows
/// does not reset the socket with unread input and hide the startup diagnostic.
async fn reject_session(
    error: String,
    sender: mpsc::Sender<OutboundMessage>,
    reader: futures_util::stream::SplitStream<WebSocket>,
    writer: tokio::task::JoinHandle<()>,
) {
    let _ = send_error(&sender, error).await;
    drop(sender);
    finish_websocket(reader, writer).await;
}

// Finish the WebSocket handshake while consuming in-flight input. Dropping a
// socket with unread audio can reset TCP before the client receives the error.
async fn finish_websocket(
    mut reader: futures_util::stream::SplitStream<WebSocket>,
    mut writer: tokio::task::JoinHandle<()>,
) {
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(Ok(message)) = reader.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
        let _ = (&mut writer).await;
    })
    .await;
    writer.abort();
}

/// The only task allowed to write to this session's WebSocket sink.
async fn run_websocket_writer(
    mut writer: futures_util::stream::SplitSink<WebSocket, Message>,
    mut messages: mpsc::Receiver<OutboundMessage>,
    mut generation: watch::Receiver<PipelineGeneration>,
) {
    let mut sent_close = false;
    while let Some(outbound) = messages.recv().await {
        if !outbound_is_current(outbound.generation, *generation.borrow_and_update()) {
            continue;
        }
        let is_close = matches!(outbound.message, Message::Close(_));
        if writer.send(outbound.message).await.is_err() {
            break;
        }
        if is_close {
            sent_close = true;
            let _ = writer.flush().await;
            break;
        }
    }
    if !sent_close {
        let _ = writer.close().await;
    }
}

fn outbound_is_current(
    event_generation: Option<PipelineGeneration>,
    current_generation: PipelineGeneration,
) -> bool {
    event_generation.is_none_or(|event_generation| event_generation == current_generation)
}

async fn shutdown_signal() {
    match tokio::signal::ctrl_c().await {
        Ok(()) => info!("shutdown signal received"),
        Err(error) => {
            warn!(%error, "Ctrl+C listener is unavailable; keeping backend running");
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod speech_output_tests {
    use super::*;

    #[tokio::test]
    async fn synthesis_queues_only_the_completed_translation() {
        let provider = serde_json::json!({"provider": "google", "providers": {"google": {"api_key": "test-only"}}});
        let config = AppConfig::from_value(serde_json::json!({
            "asr": provider, "translation": provider, "tts": provider,
        }))
        .unwrap();
        let plan = NativeProviderPlan::resolve(&config, std::path::Path::new(".")).unwrap();
        let adapter = plan.tts_adapter(&config).unwrap().unwrap();
        for (enabled, revisable, asr_only, expected_jobs) in [
            (true, false, false, 1),
            (false, false, false, 0),
            (true, true, false, 0),
            (true, false, true, 0),
        ] {
            let mut session = SessionAdapter::new("zh", "en").unwrap();
            session.set_tts_enabled(enabled);
            let generation = PipelineGeneration {
                route_epoch: session.route_epoch(),
                audio_epoch: AudioEpoch::INITIAL,
            };
            let (writer, _reader) = mpsc::channel(8);
            let mut jobs = VecDeque::new();
            let event = InferenceEvent::Translation {
                generation,
                target_language: "en".into(),
                queue_elapsed: Duration::ZERO,
                asr_elapsed: Duration::ZERO,
                total_elapsed: Duration::ZERO,
                context: SegmentContext {
                    turn_id: "speech-test".into(),
                    segment_index: 0,
                    segment_count: 1,
                    speaker_id: String::new(),
                    source_start_ms: 0.0,
                    source_end_ms: 0.0,
                    timing: SegmentTiming::EstimatedTextPartition,
                    boundary: SegmentBoundary::Silence,
                    revisable,
                    overlap_ratio: 0.0,
                    authoritative_snapshot: false,
                    revision: 0,
                    activation_matches: Vec::new(),
                    context_matches: Vec::new(),
                },
                output: Ok(TranslationOutput {
                    source_text: "你打篮球吗？".into(),
                    translated_text: "Do you play basketball?".into(),
                    source_language: "zh".into(),
                    target_language: "en".into(),
                    additional_source_text: None,
                    additional_translations: Vec::new(),
                    asr_only,
                    term_matches: Vec::new(),
                    prompt_trace: None,
                    mt_elapsed: Duration::ZERO,
                }),
            };
            handle_inference_event(
                &writer,
                &mut session,
                generation,
                event,
                Some(&adapter),
                Some(&mut jobs),
                "Kore",
                true,
                2000,
            )
            .await
            .unwrap();
            assert_eq!(jobs.len(), expected_jobs);
            if let Some(job) = jobs.pop_front() {
                assert_eq!(job.text_chunks, ["Do you play basketball?"]);
                assert_eq!(job.target_language, "en");
            }
        }
    }
}

#[cfg(test)]
mod request_history_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn diagnostics_endpoint_returns_and_clears_recorded_requests() {
        let record = xrtranslate_inference::diagnostics::RequestRecord::start(
            "Translation",
            &serde_json::json!({"model": "diagnostics-endpoint-fixture", "messages": [{"role": "user", "content": "Full prompt"}]}),
            Vec::new(),
        );
        record.finish(Err::<&str, _>("fixture rejection"));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/diagnostics/requests",
            get(model_request_history).delete(model_request_history),
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        for method in ["GET", "DELETE"] {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(format!(
                "{method} /diagnostics/requests HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
            ).as_bytes()).await.unwrap();
            let mut response = String::new();
            tokio::time::timeout(Duration::from_secs(3), stream.read_to_string(&mut response))
                .await
                .unwrap()
                .unwrap();
            assert!(response.starts_with("HTTP/1.1 200"));
            let records: Vec<xrtranslate_prompt::diagnostics::ModelRequestRecord> =
                serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
            if method == "GET" {
                let record = records
                    .iter()
                    .find(|record| record.model == "diagnostics-endpoint-fixture")
                    .unwrap();
                assert_eq!(record.error.as_deref(), Some("fixture rejection"));
                assert_eq!(record.prompt_text(), "[user]\nFull prompt");
            } else {
                assert!(records.is_empty());
            }
        }
        server.abort();
        let external = model_request_history(
            axum::extract::ConnectInfo("192.0.2.1:1234".parse().unwrap()),
            axum::http::Method::GET,
        )
        .await
        .into_response();
        assert_eq!(external.status(), axum::http::StatusCode::FORBIDDEN);
    }
}
