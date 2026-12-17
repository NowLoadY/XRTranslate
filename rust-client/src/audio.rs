use crate::audio_processing::{SourceEffect, SourcePipeline, default_source_effects};
use audioadapter_buffers::direct::InterleavedSlice;
use cpal::Sample;
use cpal::traits::{DeviceTrait, HostTrait};
#[cfg(not(target_os = "android"))]
use cpal::{Stream, traits::StreamTrait};
#[cfg(target_os = "android")]
type Stream = crate::android::AudioStream;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use parking_lot::Mutex;
use rubato::{Fft, FixedSync, Indexing, Resampler};
#[cfg(windows)]
use std::collections::BTreeMap;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
};
use std::thread;
use std::time::Duration;

#[cfg(windows)]
use wasapi::{
    AudioClient, DeviceEnumerator, Direction, SampleType, SessionState, StreamMode, WaveFormat,
    deinitialize, initialize_mta,
};

pub struct InputDevice {
    /// Stable endpoint ID. Do not use the display name as an identifier.
    pub id: String,
    pub name: String,
}

pub struct OutputDevice {
    pub id: String,
    pub name: String,
    /// A playback endpoint whose recording side can be selected in another app.
    pub is_virtual: bool,
}

fn default_host() -> cpal::Host {
    // Preserve microphone capture and explicit ALSA IDs. Default and virtual
    // playback outputs use the Linux sound server in resolve_route_output.
    #[cfg(target_os = "linux")]
    return cpal::host_from_id(cpal::HostId::Alsa).expect("ALSA host is available");
    #[cfg(not(target_os = "linux"))]
    cpal::default_host()
}

/// ALSA exposes several PCM entry points for the same physical capture endpoint.
/// Keep the card and device number in the key so two identical USB microphones
/// remain separate choices.
fn alsa_capture_endpoint(id: &str) -> Option<String> {
    let pcm = id.strip_prefix("alsa:")?;
    let (kind, parameters) = pcm.split_once(':')?;
    if !matches!(kind, "hw" | "plughw" | "front" | "dsnoop") {
        return None;
    }
    let mut card = None;
    let mut device = None;
    for parameter in parameters.split(',') {
        card = card.or_else(|| parameter.strip_prefix("CARD="));
        device = device.or_else(|| parameter.strip_prefix("DEV="));
    }
    Some(format!("{}:{}", card?, device.unwrap_or("0")))
}

fn alsa_capture_preference(id: &str) -> u8 {
    match id.strip_prefix("alsa:").and_then(|pcm| pcm.split_once(':')) {
        Some(("plughw", _)) => 0,
        Some(("dsnoop", _)) => 1,
        Some(("front", _)) => 2,
        Some(("hw", _)) => 3,
        _ => 4,
    }
}

fn deduplicate_input_devices(devices: Vec<InputDevice>) -> Vec<InputDevice> {
    let mut unique = Vec::<InputDevice>::new();
    let mut seen = HashMap::<String, usize>::new();
    for device in devices {
        let key = alsa_capture_endpoint(&device.id)
            .map(|endpoint| format!("alsa:{endpoint}"))
            .unwrap_or_else(|| device.id.clone());
        if let Some(&index) = seen.get(&key) {
            if alsa_capture_preference(&device.id) < alsa_capture_preference(&unique[index].id) {
                unique[index] = device;
            }
        } else {
            seen.insert(key, unique.len());
            unique.push(device);
        }
    }
    let mut name_counts = HashMap::<String, usize>::new();
    for device in &unique {
        *name_counts.entry(device.name.clone()).or_default() += 1;
    }
    let mut name_ordinals = HashMap::<String, usize>::new();
    for device in &mut unique {
        if name_counts.get(&device.name).copied().unwrap_or_default() <= 1 {
            continue;
        }
        let suffix = alsa_capture_endpoint(&device.id)
            .and_then(|endpoint| {
                endpoint
                    .split_once(':')
                    .map(|(card, number)| format!("CARD={card}, DEV={number}"))
            })
            .unwrap_or_else(|| {
                let ordinal = name_ordinals.entry(device.name.clone()).or_default();
                *ordinal += 1;
                ordinal.to_string()
            });
        device.name = format!("{} ({suffix})", device.name);
    }
    unique
}

pub(crate) fn matching_available_input_id<'a>(
    selected_id: &str,
    devices: &'a [InputDevice],
) -> Option<&'a str> {
    if let Some(device) = devices.iter().find(|device| device.id == selected_id) {
        return Some(&device.id);
    }
    let endpoint = alsa_capture_endpoint(selected_id)?;
    devices
        .iter()
        .find(|device| alsa_capture_endpoint(&device.id).as_deref() == Some(endpoint.as_str()))
        .map(|device| device.id.as_str())
}

/// One application that currently owns a render-audio session.
/// `id` is derived from a stable application identity so a saved selection
/// survives a process restart; `process_id` is refreshed before activation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioApplication {
    pub id: String,
    pub name: String,
    pub process_id: u32,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct InputConfigInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: String,
}

pub const AUDIO_ROUTE_SAMPLE_RATE: u32 = 48_000;
const DEFAULT_ROUTE_QUEUE_MS: u32 = 250;
const MICROPHONE_SUBSCRIBER_QUEUE_CAPACITY: usize = 64;

/// One capture node in a host-owned audio route. An empty device ID selects
/// the current host default; endpoint names are deliberately not identifiers.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRouteSourceConfig {
    pub device_id: String,
    pub gain: f32,
    pub effects: Vec<SourceEffect>,
}

/// Selects whether a system-audio source captures an entire render endpoint or
/// one application's playback streams. Application capture is endpoint-independent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioRouteLoopbackTarget {
    Endpoint {
        device_id: String,
    },
    Application {
        process_id: u32,
        application_name: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioRouteLoopbackConfig {
    pub target: AudioRouteLoopbackTarget,
    pub gain: f32,
    pub effects: Vec<SourceEffect>,
}

impl Default for AudioRouteSourceConfig {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            gain: 1.0,
            effects: default_source_effects(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioRouteMediaConfig {
    pub path: String,
    pub loop_playback: bool,
    pub effects: Vec<SourceEffect>,
}

/// Neutral host composition for a low-latency route. `tts_gain: None` means
/// that synthesized speech is not connected to this route.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRouteConfig {
    pub follow_tts: bool,
    pub microphone: Option<AudioRouteSourceConfig>,
    pub system_loopback: Option<AudioRouteLoopbackConfig>,
    pub tts_gain: Option<f32>,
    pub tts_effects: Vec<SourceEffect>,
    pub media: Vec<AudioRouteMediaConfig>,
    pub output_device_id: String,
    /// Symmetric linear peak ceiling applied after mixing.
    pub output_ceiling: f32,
    pub queue_capacity_ms: u32,
}

impl Default for AudioRouteConfig {
    fn default() -> Self {
        Self {
            follow_tts: false,
            microphone: None,
            system_loopback: None,
            tts_gain: Some(1.0),
            tts_effects: default_source_effects(),
            media: Vec::new(),
            output_device_id: String::new(),
            output_ceiling: 1.0,
            queue_capacity_ms: DEFAULT_ROUTE_QUEUE_MS,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioRouteState {
    Starting,
    Running,
    Stopping,
    Stopped,
    Faulted,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioRouteStatus {
    pub state: AudioRouteState,
    pub last_error: Option<String>,
    pub dropped_samples: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioRouteLevels {
    pub microphone: f32,
    pub system_loopback: f32,
    pub tts: f32,
    pub media: f32,
    pub output: f32,
    pub microphone_input: Option<f32>,
    pub system_loopback_input: Option<f32>,
    pub tts_input: Option<f32>,
    pub media_input: Option<f32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioRouteError {
    InvalidConfiguration(String),
    #[cfg(not(any(windows, target_os = "linux")))]
    UnsupportedCapability(String),
    DeviceUnavailable(String),
    StreamStart(String),
}

impl fmt::Display for AudioRouteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, detail) = match self {
            Self::InvalidConfiguration(detail) => ("invalid audio route", detail),
            #[cfg(not(any(windows, target_os = "linux")))]
            Self::UnsupportedCapability(detail) => ("unsupported audio capability", detail),
            Self::DeviceUnavailable(detail) => ("audio device unavailable", detail),
            Self::StreamStart(detail) => ("could not start audio route", detail),
        };
        write!(formatter, "{kind}: {detail}")
    }
}

impl std::error::Error for AudioRouteError {}

/// A 10 Hz pre-gate peak meter. Audio processing never waits for its UI reader.
#[derive(Default)]
struct InputPeakMeter {
    level: AtomicU32,
    pending_peak: AtomicU32,
    pending_frames: AtomicU32,
}

impl InputPeakMeter {
    fn observe(&self, samples: &[f32], sample_rate: u32) {
        let peak = samples
            .iter()
            .filter(|sample| sample.is_finite())
            .map(|sample| sample.abs())
            .fold(0.0_f32, f32::max)
            .clamp(0.0, 1.0);
        self.pending_peak
            .fetch_max(peak.to_bits(), Ordering::Relaxed);
        if self
            .pending_frames
            .fetch_add(samples.len() as u32, Ordering::Relaxed)
            + samples.len() as u32
            >= (sample_rate / 10).max(1)
        {
            self.level.store(
                self.pending_peak.swap(0, Ordering::Relaxed),
                Ordering::Relaxed,
            );
            self.pending_frames.store(0, Ordering::Relaxed);
        }
    }

    fn value(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    fn clear(&self) {
        self.level.store(0, Ordering::Relaxed);
        self.pending_peak.store(0, Ordering::Relaxed);
        self.pending_frames.store(0, Ordering::Relaxed);
    }
}

#[derive(Clone, Default)]
struct RouteSample {
    value: f32,
    cancelled: Option<Arc<AtomicBool>>,
}

impl RouteSample {
    fn value(&self) -> f32 {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            0.0
        } else {
            self.value
        }
    }
}

struct RouteAudioChunk {
    samples: VecDeque<f32>,
    cancelled: Option<Arc<AtomicBool>>,
}

/// Keep ownership once per PCM chunk rather than once per sample. Reader-held
/// interpolation samples retain the same cancellation flag after leaving here.
#[derive(Default)]
struct RouteAudioQueue {
    chunks: VecDeque<RouteAudioChunk>,
    len: usize,
}

impl RouteAudioQueue {
    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.len = 0;
    }

    fn push(&mut self, samples: Vec<f32>, cancelled: Option<Arc<AtomicBool>>) {
        if samples.is_empty() {
            return;
        }
        self.len += samples.len();
        self.chunks.push_back(RouteAudioChunk {
            samples: samples.into(),
            cancelled,
        });
    }

    fn pop_front(&mut self) -> Option<RouteSample> {
        loop {
            let chunk = self.chunks.front_mut()?;
            if chunk
                .cancelled
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                self.len -= chunk.samples.len();
                self.chunks.pop_front();
                continue;
            }
            let sample = RouteSample {
                value: chunk.samples.pop_front()?,
                cancelled: chunk.cancelled.clone(),
            };
            self.len -= 1;
            if chunk.samples.is_empty() {
                self.chunks.pop_front();
            }
            return Some(sample);
        }
    }

    fn discard(&mut self, count: usize) {
        for _ in 0..count {
            if self.pop_front().is_none() {
                break;
            }
        }
    }

    fn cancel(&mut self, cancelled: &Arc<AtomicBool>) -> usize {
        let previous = self.len;
        self.chunks.retain(|chunk| {
            !chunk
                .cancelled
                .as_ref()
                .is_some_and(|flag| Arc::ptr_eq(flag, cancelled))
        });
        self.len = self.chunks.iter().map(|chunk| chunk.samples.len()).sum();
        previous - self.len
    }
}

struct AudioRouteSourceBuffer {
    queue: Arc<Mutex<RouteAudioQueue>>,
    /// Live capture keeps only recent samples; synthesized utterances must be
    /// retained in full, like the standalone TTS player.
    capacity: Option<usize>,
    gain: AtomicU32,
    level: Arc<AtomicU32>,
    input_meter: Arc<InputPeakMeter>,
    metering_enabled: Arc<AtomicBool>,
    playback_tail_samples: Arc<AtomicU64>,
    dropped_samples: Arc<AtomicU64>,
    processing: Mutex<SourcePipeline>,
}

impl AudioRouteSourceBuffer {
    fn new(
        capacity: Option<usize>,
        gain: f32,
        effects: &[SourceEffect],
        dropped_samples: Arc<AtomicU64>,
        metering_enabled: Arc<AtomicBool>,
    ) -> Self {
        Self {
            queue: Arc::new(Mutex::new(RouteAudioQueue::default())),
            capacity,
            gain: AtomicU32::new(gain.to_bits()),
            level: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            input_meter: Arc::new(InputPeakMeter::default()),
            metering_enabled,
            playback_tail_samples: Arc::new(AtomicU64::new(0)),
            dropped_samples,
            processing: Mutex::new(SourcePipeline::new(effects, AUDIO_ROUTE_SAMPLE_RATE)),
        }
    }

    fn push(&self, samples: Vec<f32>) {
        self.push_scoped(samples, None);
    }

    fn push_scoped(&self, mut samples: Vec<f32>, cancelled: Option<Arc<AtomicBool>>) {
        let metering = self.metering_enabled.load(Ordering::Relaxed);
        if metering {
            self.input_meter.observe(&samples, AUDIO_ROUTE_SAMPLE_RATE);
        }
        self.processing.lock().process(&mut samples);
        if metering {
            update_input_level(&samples, &self.level);
        }
        for sample in &mut samples {
            *sample = sample.clamp(-1.0, 1.0);
        }
        let input_excess = self
            .capacity
            .map_or(0, |capacity| samples.len().saturating_sub(capacity));
        if input_excess != 0 {
            samples.drain(..input_excess);
        }
        let mut queue = self.queue.lock();
        let queued_excess = self.capacity.map_or(0, |capacity| {
            queue
                .len()
                .saturating_add(samples.len())
                .saturating_sub(capacity)
        });
        if queued_excess != 0 {
            queue.discard(queued_excess);
        }
        queue.push(samples, cancelled);
        self.dropped_samples
            .fetch_add((input_excess + queued_excess) as u64, Ordering::Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

struct AudioRouteControl {
    follow_tts: bool,
    tts_enabled: Arc<AtomicBool>,
    state: AtomicU8,
    last_error: Mutex<Option<String>>,
    dropped_samples: Arc<AtomicU64>,
    output_level: Arc<AtomicU32>,
    studio_metering: Arc<AtomicBool>,
    output_sample_rate: u32,
    microphone: Option<Arc<AudioRouteSourceBuffer>>,
    system_loopback: Option<Arc<AudioRouteSourceBuffer>>,
    tts: Option<Arc<AudioRouteSourceBuffer>>,
    media: Vec<Arc<AudioRouteSourceBuffer>>,
    routed_tts_targets: Arc<Mutex<Vec<RoutedTtsTarget>>>,
    resources: Mutex<Option<AudioRouteResources>>,
}

impl AudioRouteControl {
    fn is_active(&self) -> bool {
        matches!(
            decode_route_state(self.state.load(Ordering::Acquire)),
            AudioRouteState::Starting | AudioRouteState::Running
        )
    }

    fn fail(&self, message: impl FnOnce() -> String) {
        let mut last_error = self.last_error.lock();
        if self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                matches!(
                    decode_route_state(state),
                    AudioRouteState::Starting | AudioRouteState::Running
                )
                .then_some(encode_route_state(AudioRouteState::Faulted))
            })
            .is_ok()
        {
            let message = message();
            log::error!("{message}");
            *last_error = Some(message);
        }
    }

    fn disconnect(&self, reason: impl FnOnce() -> String) {
        if self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                matches!(
                    decode_route_state(state),
                    AudioRouteState::Starting | AudioRouteState::Running
                )
                .then_some(encode_route_state(AudioRouteState::Faulted))
            })
            .is_ok()
        {
            log::info!("{}", reason());
        }
    }

    fn stream_error(&self, node: &str, error: cpal::Error) {
        if stream_error_is_recoverable(&error) {
            log::debug!("{node}: {error}");
        } else if stream_error_is_endpoint_disconnect(&error) {
            self.disconnect(|| format!("{node} endpoint disconnected: {error}"));
        } else {
            self.fail(|| format!("{node} stream failed: {error}"));
        }
    }
}

fn stream_error_is_recoverable(error: &cpal::Error) -> bool {
    // CPAL recovers xruns itself; rerouting and scheduling notices do not
    // invalidate the stream either.
    matches!(
        error.kind(),
        cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied
    )
}

fn stream_error_is_endpoint_disconnect(error: &cpal::Error) -> bool {
    error.kind() == cpal::ErrorKind::DeviceNotAvailable
        || message_is_endpoint_disconnect(&error.to_string())
}

fn message_is_endpoint_disconnect(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("0x88890004")
        || lower.contains("audclnt_e_device_invalidated")
        || lower.contains("0x88890026")
        || lower.contains("audclnt_e_resources_invalidated")
        || lower.contains("0x8007048f")
        || lower.contains("device is not connected")
        || lower.contains("0x80070490")
        || lower.contains("system audio capture stream disconnected")
        || lower.contains("no such entity")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CaptureIssue {
    /// Expected departure of an active audio endpoint or target application
    /// (for example when SteamVR or a captured game exits).
    Disconnected,
    /// Unexpected hardware, format, or subsystem failure.
    Failed(String),
}

#[derive(Clone)]
struct RoutedTtsTarget {
    control: Weak<AudioRouteControl>,
    source: Arc<AudioRouteSourceBuffer>,
    output_sample_rate: u32,
}

impl RoutedTtsTarget {
    fn is_running(&self) -> bool {
        self.control.upgrade().is_some_and(|control| {
            decode_route_state(control.state.load(Ordering::Acquire)) == AudioRouteState::Running
        })
    }

    fn enqueue_samples(&self, samples: &[f32], cancelled: &Arc<AtomicBool>) {
        if self.source.playback_tail_samples.load(Ordering::Acquire) == 0
            && self.source.queue.lock().is_empty()
        {
            self.source.processing.lock().reset();
        }
        self.source
            .push_scoped(samples.to_vec(), Some(cancelled.clone()));
        let queued_samples = self.source.queue.lock().len();
        self.source.playback_tail_samples.store(
            queued_samples as u64 * u64::from(self.output_sample_rate)
                / u64::from(AUDIO_ROUTE_SAMPLE_RATE)
                + u64::from(self.output_sample_rate) * 150 / 1_000,
            Ordering::Release,
        );
    }
}

/// Cloneable control/data handle for a route. It owns no plugin policy and can
/// safely be retained by a controller after the translation session stops.
#[derive(Clone)]
pub struct AudioRouteHandle {
    control: Arc<AudioRouteControl>,
}

impl AudioRouteHandle {
    pub fn status(&self) -> AudioRouteStatus {
        AudioRouteStatus {
            state: decode_route_state(self.control.state.load(Ordering::Acquire)),
            last_error: self.control.last_error.lock().clone(),
            dropped_samples: self.control.dropped_samples.load(Ordering::Relaxed),
        }
    }

    pub fn levels(&self) -> AudioRouteLevels {
        AudioRouteLevels {
            microphone: route_source_level(&self.control.microphone),
            system_loopback: route_source_level(&self.control.system_loopback),
            tts: self.control.tts.as_ref().map_or(0.0, |source| {
                (source.playback_tail_samples.load(Ordering::Acquire) != 0)
                    .then(|| source.level())
                    .unwrap_or(0.0)
            }),
            media: self
                .control
                .media
                .iter()
                .map(|source| {
                    if source.queue.lock().is_empty() {
                        0.0
                    } else {
                        source.level()
                    }
                })
                .fold(0.0, f32::max),
            output: f32::from_bits(self.control.output_level.load(Ordering::Relaxed)),
            microphone_input: self
                .control
                .microphone
                .as_ref()
                .map(|source| source.input_meter.value()),
            system_loopback_input: self
                .control
                .system_loopback
                .as_ref()
                .map(|source| source.input_meter.value()),
            tts_input: self
                .control
                .tts
                .as_ref()
                .map(|source| source.input_meter.value()),
            media_input: self
                .control
                .media
                .iter()
                .map(|source| source.input_meter.value())
                .reduce(f32::max),
        }
    }

    fn clear_levels(&self) {
        for source in [
            &self.control.microphone,
            &self.control.system_loopback,
            &self.control.tts,
        ]
        .into_iter()
        .flatten()
        .chain(self.control.media.iter())
        {
            source.level.store(0, Ordering::Relaxed);
            source.input_meter.clear();
        }
        self.control.output_level.store(0, Ordering::Relaxed);
    }

    /// Requests a clean stop independently of translation capture/playback.
    pub fn stop(&self) {
        self.control.routed_tts_targets.lock().retain(|target| {
            !target
                .control
                .upgrade()
                .is_some_and(|control| Arc::ptr_eq(&control, &self.control))
        });
        let resources = self.control.resources.lock().take();
        let Some(resources) = resources else {
            return;
        };
        self.control.state.store(
            encode_route_state(AudioRouteState::Stopping),
            Ordering::Release,
        );
        for source in [
            &self.control.microphone,
            &self.control.system_loopback,
            &self.control.tts,
        ]
        .into_iter()
        .flatten()
        .chain(self.control.media.iter())
        {
            source.queue.lock().clear();
            source.level.store(0.0f32.to_bits(), Ordering::Relaxed);
            source.input_meter.clear();
            source.playback_tail_samples.store(0, Ordering::Release);
        }
        self.control
            .output_level
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        let control = Arc::clone(&self.control);
        let spawn = thread::Builder::new()
            .name("audio-route-reaper".into())
            .spawn(move || {
                resources.stop();
                control.state.store(
                    encode_route_state(AudioRouteState::Stopped),
                    Ordering::Release,
                );
            });
        if let Err(error) = spawn {
            self.control.state.store(
                encode_route_state(AudioRouteState::Faulted),
                Ordering::Release,
            );
            *self.control.last_error.lock() = Some(format!("cannot stop audio route: {error}"));
        }
    }
}

pub struct AudioSystem {
    tts_enabled: Arc<AtomicBool>,
    host: cpal::Host,
    active_captures: Vec<(u64, ActiveCapture)>,
    capture_group: u64,
    voice_preview: Option<VoicePreview>,
    audio_routes: Vec<AudioRouteHandle>,
    routed_tts_targets: Arc<Mutex<Vec<RoutedTtsTarget>>>,
    microphone_fanouts: HashMap<String, Weak<MicrophoneFanout>>,
    microphone_effects: Arc<Mutex<Vec<SourceEffect>>>,
    loopback_effects: Arc<Mutex<Vec<SourceEffect>>>,
    studio_metering: Arc<AtomicBool>,
    microphone_input_meter: Arc<InputPeakMeter>,
    loopback_input_meter: Arc<InputPeakMeter>,
}

#[derive(Clone)]
pub struct TtsPlayerHandle {
    source_sample_rate: u32,
    routed_tts_targets: Arc<Mutex<Vec<RoutedTtsTarget>>>,
    playback: Arc<TtsPlaybackScope>,
}

#[derive(Default)]
struct TtsPlaybackScope {
    cancelled: Arc<AtomicBool>,
    /// Serialize cancellation with the final enqueue; resampling stays outside.
    enqueue: Mutex<()>,
}

impl TtsPlayerHandle {
    pub(crate) fn output_ready(&self) -> bool {
        !self.playback.cancelled.load(Ordering::Acquire)
            && self
                .routed_tts_targets
                .lock()
                .iter()
                .any(RoutedTtsTarget::is_running)
    }

    pub fn play_pcm(&self, pcm: &[u8]) -> Result<(), String> {
        if self.playback.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        if pcm.len() < 2 {
            return Ok(());
        }
        if self.source_sample_rate == 0 {
            return Err("TTS source sample rate must be greater than zero".into());
        }
        let targets = self
            .routed_tts_targets
            .lock()
            .iter()
            .filter(|target| target.is_running())
            .cloned()
            .collect::<Vec<_>>();
        // Never fall back to an output the user did not connect in the graph.
        if targets.is_empty() {
            return Err("No active speech output. Check the Audio Studio output connections and devices.".into());
        }
        let samples = resample_mono(
            pcm16_mono_samples(pcm),
            self.source_sample_rate,
            AUDIO_ROUTE_SAMPLE_RATE,
        )?;
        let _enqueue = self.playback.enqueue.lock();
        if self.playback.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        for target in &targets {
            target.enqueue_samples(&samples, &self.playback.cancelled);
        }
        log::info!(
            "Queued TTS audio for {} routed outputs: input_bytes={}, output_samples={}, source_rate={}, route_rate={}",
            targets.len(),
            pcm.len(),
            samples.len(),
            self.source_sample_rate,
            AUDIO_ROUTE_SAMPLE_RATE,
        );
        Ok(())
    }

    /// Cancel only this session, including audio already queued on shared routes.
    /// A device buffer already handed to the driver cannot be recalled.
    pub(crate) fn cancel(&self) {
        let _enqueue = self.playback.enqueue.lock();
        self.playback.cancelled.store(true, Ordering::Release);
        for target in self.routed_tts_targets.lock().iter() {
            let mut queue = target.source.queue.lock();
            if queue.cancel(&self.playback.cancelled) == 0 {
                continue;
            }
            let remaining = queue.len() as u64 * u64::from(target.output_sample_rate)
                / u64::from(AUDIO_ROUTE_SAMPLE_RATE);
            target.source.playback_tail_samples.store(
                // A short device drain can include another session's audio.
                remaining + u64::from(target.output_sample_rate) * 150 / 1_000,
                Ordering::Release,
            );
            if remaining == 0 {
                target
                    .source
                    .level
                    .store(0.0f32.to_bits(), Ordering::Relaxed);
            }
        }
    }

    pub fn is_playing(&self) -> bool {
        self.routed_tts_targets.lock().iter().any(|target| {
            target.is_running()
                && (!target.source.queue.lock().is_empty()
                    || target.source.playback_tail_samples.load(Ordering::Acquire) != 0)
        })
    }
}

struct VoicePreview {
    queue: Arc<Mutex<VecDeque<f32>>>,
    sample_rate: u32,
    _stream: Stream,
}

enum ActiveCapture {
    MicrophoneSubscription {
        worker: thread::JoinHandle<()>,
        stop: Arc<AtomicBool>,
        _fanout: Arc<MicrophoneFanout>,
    },
    #[cfg(any(windows, target_os = "linux"))]
    Loopback(LoopbackCapture),
}

/// A single physical microphone stream shared by multiple rendered routes.
/// Opening the same input endpoint more than once is rejected by some audio
/// backends, so route-local workers subscribe to this fanout instead.
struct MicrophoneFanout {
    senders: Arc<Mutex<Vec<Sender<Vec<f32>>>>>,
    failure: Arc<Mutex<Option<CaptureIssue>>>,
    sample_rate: u32,
    _stream: Stream,
}

impl MicrophoneFanout {
    fn attach(&self) -> Receiver<Vec<f32>> {
        // Both mode can have a render-route subscriber and an ASR subscriber
        // on the same physical stream. Keep enough buffered audio for a brief
        // scheduling stall so one subscriber does not immediately lose a turn.
        let (tx, rx) = bounded::<Vec<f32>>(MICROPHONE_SUBSCRIBER_QUEUE_CAPACITY);
        self.senders.lock().push(tx);
        rx
    }
}

struct AudioRouteResources {
    output: Stream,
    inputs: Vec<Stream>,
    source_workers: Vec<thread::JoinHandle<()>>,
    shared_microphones: Vec<Arc<MicrophoneFanout>>,
    #[cfg(any(windows, target_os = "linux"))]
    loopback: Option<LoopbackCapture>,
}

impl AudioRouteResources {
    fn stop(self) {
        let Self {
            output,
            inputs,
            source_workers,
            shared_microphones,
            #[cfg(any(windows, target_os = "linux"))]
            loopback,
        } = self;
        drop(output);
        drop(inputs);
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(loopback) = loopback {
            loopback.stop();
        }
        for worker in source_workers {
            let _ = worker.join();
        }
        drop(shared_microphones);
    }
}

impl ActiveCapture {
    fn issue(&self) -> Option<CaptureIssue> {
        match self {
            Self::MicrophoneSubscription { _fanout, .. } => _fanout.failure.lock().clone(),
            #[cfg(any(windows, target_os = "linux"))]
            Self::Loopback(capture) => capture.failure.as_ref()?.lock().clone(),
        }
    }

    fn stop(self) {
        match self {
            Self::MicrophoneSubscription {
                worker,
                stop,
                _fanout,
            } => {
                stop.store(true, Ordering::Release);
                drop(_fanout);
                let _ = thread::Builder::new()
                    .name("audio-subscription-reaper".into())
                    .spawn(move || {
                        let _ = worker.join();
                    });
            }
            #[cfg(any(windows, target_os = "linux"))]
            Self::Loopback(capture) => capture.stop(),
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
struct LoopbackCapture {
    stop_requested: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    // Audio Studio routes already publish faults through their route control.
    failure: Option<Arc<Mutex<Option<CaptureIssue>>>>,
}

#[cfg(any(windows, target_os = "linux"))]
impl LoopbackCapture {
    fn stop(mut self) {
        self.stop_requested.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            reap_worker(worker);
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        self.stop_requested.store(true, Ordering::Release);
    }
}

#[cfg(windows)]
fn start_route_loopback_capture(
    target: &AudioRouteLoopbackTarget,
    output_tx: Sender<Vec<f32>>,
    source: Arc<AudioRouteSourceBuffer>,
    control: Arc<AudioRouteControl>,
) -> Result<LoopbackCapture, AudioRouteError> {
    let target = target.clone();
    let stop_requested = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_requested);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("audio-route-loopback".into())
        .spawn(move || {
            if let Err(error) = run_loopback_capture(
                &target,
                Some(output_tx),
                Arc::clone(&source.level),
                worker_stop,
                &ready_tx,
                AUDIO_ROUTE_SAMPLE_RATE,
                Some(Arc::clone(&source.dropped_samples)),
                None,
                None,
                Arc::clone(&control.studio_metering),
                false,
            ) {
                let _ = ready_tx.send(Err(error.clone()));
                if message_is_endpoint_disconnect(&error) {
                    control.disconnect(|| format!("Audio route WASAPI loopback disconnected: {error}"));
                } else {
                    control.fail(|| format!("Audio route WASAPI loopback stopped: {error}"));
                }
            }
        })
        .map_err(|error| {
            AudioRouteError::StreamStart(format!("cannot start system-loopback worker: {error}"))
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => Ok(LoopbackCapture {
            stop_requested,
            worker: Some(worker),
            failure: None,
        }),
        Ok(Err(error)) => {
            stop_requested.store(true, Ordering::Release);
            reap_worker(worker);
            Err(AudioRouteError::StreamStart(error))
        }
        Err(_) => {
            stop_requested.store(true, Ordering::Release);
            reap_worker(worker);
            Err(AudioRouteError::StreamStart(
                "timed out while opening the selected system-loopback endpoint".into(),
            ))
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn reap_worker(worker: thread::JoinHandle<()>) {
    let _ = thread::Builder::new()
        .name("loopback-worker-reaper".into())
        .spawn(move || {
            let _ = worker.join();
        });
}

impl AudioSystem {
    pub fn set_tts_enabled(&self, enabled: bool) {
        self.tts_enabled.store(enabled, Ordering::Release);
    }
    /// Returns the latest lock-free RMS envelopes for the currently installed
    /// real-time routes. The audio callbacks already maintain these meters, so
    /// graph visualizations never need to inspect or copy PCM samples.
    pub fn set_capture_effects(&self, microphone: Vec<SourceEffect>, loopback: Vec<SourceEffect>) {
        *self.microphone_effects.lock() = microphone;
        *self.loopback_effects.lock() = loopback;
    }

    pub fn set_audio_studio_metering(&self, enabled: bool) {
        if self.studio_metering.swap(enabled, Ordering::Relaxed) == enabled {
            return;
        }
        if !enabled {
            self.microphone_input_meter.clear();
            self.loopback_input_meter.clear();
            for route in &self.audio_routes {
                route.clear_levels();
            }
        }
    }

    pub fn capture_input_levels(&self) -> (f32, f32) {
        (
            self.microphone_input_meter.value(),
            self.loopback_input_meter.value(),
        )
    }

    pub fn active_audio_route_levels(&self) -> Vec<AudioRouteLevels> {
        self.audio_routes
            .iter()
            .map(AudioRouteHandle::levels)
            .collect()
    }

    pub const fn supports_system_audio() -> bool {
        cfg!(any(windows, target_os = "linux"))
    }

    pub fn new() -> Self {
        Self {
            tts_enabled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            host: default_host(),
            active_captures: Vec::new(),
            capture_group: 0,
            voice_preview: None,
            audio_routes: Vec::new(),
            routed_tts_targets: Arc::new(Mutex::new(Vec::new())),
            microphone_fanouts: HashMap::new(),
            microphone_effects: Arc::new(Mutex::new(default_source_effects())),
            loopback_effects: Arc::new(Mutex::new(default_source_effects())),
            studio_metering: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            microphone_input_meter: Arc::new(InputPeakMeter::default()),
            loopback_input_meter: Arc::new(InputPeakMeter::default()),
        }
    }

    fn device_by_id(&self, id: &cpal::DeviceId) -> Option<cpal::Device> {
        self.host.device_by_id(id).or_else(|| {
            [
                self.host.default_input_device(),
                self.host.default_output_device(),
            ]
            .into_iter()
            .flatten()
            .find(|device| device.id().as_ref() == Ok(id))
        })
    }

    /// List input devices that can still be resolved by the ID used for capture.
    pub fn available_devices(&self) -> Vec<InputDevice> {
        let mut devices = Vec::new();
        if let Ok(input_devices) = self.host.input_devices() {
            for device in input_devices {
                match (device.id(), device.description()) {
                    (Ok(id), Ok(description)) => {
                        // Some ALSA hints enumerate successfully but cannot be
                        // found again by ID. Capture uses device_by_id, so such
                        // entries must not be offered as selectable microphones.
                        if self.device_by_id(&id).is_some() {
                            devices.push(InputDevice {
                                id: id.to_string(),
                                name: description.name().to_owned(),
                            });
                        } else {
                            log::debug!("Skipping input device that cannot be resolved: {id}");
                        }
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        log::warn!("Skipping input device that cannot be described: {error}");
                    }
                }
            }
        }
        deduplicate_input_devices(devices)
    }

    /// Lists render endpoints. Virtual microphone cables appear here as an
    /// output endpoint and can therefore receive game-bound synthesized audio.
    pub fn available_output_devices(&self) -> Vec<OutputDevice> {
        let devices = self
            .host
            .output_devices()
            .map(|devices| {
                devices
                    .filter_map(|device| match (device.id(), device.description()) {
                        (Ok(id), Ok(description)) => {
                            let name = description.name().to_owned();
                            let is_virtual = cfg!(windows)
                                && [
                                    "voicemeeter",
                                    "vb-audio",
                                    "cable input",
                                    "virtual cable",
                                    "virtual audio cable",
                                ]
                                .iter()
                                .any(|marker| name.to_ascii_lowercase().contains(marker));
                            Some(OutputDevice {
                                id: id.to_string(),
                                name,
                                is_virtual,
                            })
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        #[cfg(target_os = "linux")]
        let devices = {
            let mut devices = devices;
            match crate::audio_linux::virtual_outputs() {
                Ok(outputs) => devices.extend(outputs),
                Err(error) => log::warn!("Could not prepare Linux virtual outputs: {error}"),
            }
            devices
        };
        devices
    }

    /// Lists applications that currently own at least one render-audio
    /// session. The stable executable identity is kept separate from the live
    /// PID so Audio Studio can rebind a saved selection after an app restarts.
    #[cfg(windows)]
    pub fn available_audio_applications(&self) -> Vec<AudioApplication> {
        match self.try_available_audio_applications() {
            Ok(applications) => applications,
            Err(error) => {
                log::warn!("Could not enumerate application audio sessions: {error}");
                Vec::new()
            }
        }
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn available_audio_applications(&self) -> Vec<AudioApplication> {
        Vec::new()
    }

    /// Fallible form used by demand-driven discovery so a transient failure can
    /// preserve the last-good application list instead of looking like an
    /// authoritative empty result.
    #[cfg(windows)]
    pub fn try_available_audio_applications(&self) -> Result<Vec<AudioApplication>, String> {
        enumerate_audio_applications()
    }

    #[cfg(target_os = "linux")]
    pub fn available_audio_applications(&self) -> Vec<AudioApplication> {
        self.try_available_audio_applications()
            .unwrap_or_else(|error| {
                log::debug!("Could not enumerate Linux application audio: {error}");
                Vec::new()
            })
    }

    #[cfg(target_os = "linux")]
    pub fn try_available_audio_applications(&self) -> Result<Vec<AudioApplication>, String> {
        crate::audio_linux::available_applications()
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn try_available_audio_applications(&self) -> Result<Vec<AudioApplication>, String> {
        Ok(Vec::new())
    }

    /// Read the current default capture format for the selected device.
    pub fn input_config(&self, device_id: &str) -> Result<InputConfigInfo, String> {
        let device = if device_id.is_empty() {
            self.host
                .default_input_device()
                .ok_or("No default input device available.")?
        } else {
            let parsed_id = device_id
                .parse()
                .map_err(|error| format!("Invalid microphone ID '{device_id}': {error}"))?;
            self.device_by_id(&parsed_id)
                .ok_or_else(|| format!("Microphone '{device_id}' is no longer available"))?
        };
        let config = device
            .default_input_config()
            .map_err(|error| format!("Failed to read microphone format: {error}"))?;
        Ok(InputConfigInfo {
            sample_rate: config.sample_rate(),
            channels: config.channels(),
            sample_format: config.sample_format().to_string(),
        })
    }

    /// Stop the currently active audio stream
    pub(crate) fn set_capture_group(&mut self, id: u64) {
        self.capture_group = id;
    }

    /// Release one translation input without interrupting other consumers.
    pub(crate) fn stop_capture_group(&mut self, id: u64) {
        let mut kept = Vec::new();
        for (group, capture) in self.active_captures.drain(..) {
            if group == id {
                capture.stop();
            } else {
                kept.push((group, capture));
            }
        }
        self.active_captures = kept;
        self.microphone_fanouts
            .retain(|_, fanout| fanout.strong_count() > 0);
    }

    /// Actual device issues affect only sessions subscribed to that capture.
    pub(crate) fn capture_group_issue(&self, id: u64) -> Option<CaptureIssue> {
        self.active_captures
            .iter()
            .filter(|(group, _)| *group == id)
            .find_map(|(_, capture)| capture.issue())
    }

    pub fn stop(&mut self) {
        for (_, capture) in self.active_captures.drain(..) {
            capture.stop();
        }
        self.clear_tts_playback();
        self.microphone_fanouts
            .retain(|_, fanout| fanout.strong_count() > 0);
    }

    fn shared_microphone(
        &mut self,
        device_id: &str,
    ) -> Result<Arc<MicrophoneFanout>, AudioRouteError> {
        // Canonicalize the default endpoint so explicit/default selections share it.
        let key = if device_id.is_empty() {
            self.host
                .default_input_device()
                .and_then(|device| device.id().ok())
                .map(|id| id.to_string())
                .unwrap_or_default()
        } else {
            device_id.to_owned()
        };
        if let Some(fanout) = self.microphone_fanouts.get(&key).and_then(Weak::upgrade) {
            if fanout.failure.lock().is_none() {
                return Ok(fanout);
            }
        }
        let fanout = Arc::new(self.build_microphone_fanout(&key)?);
        self.microphone_fanouts.insert(key, Arc::downgrade(&fanout));
        Ok(fanout)
    }

    pub fn clear_tts_playback(&mut self) {
        let routed_targets = self.routed_tts_targets.lock().clone();
        for target in routed_targets {
            target.source.queue.lock().clear();
            target
                .source
                .level
                .store(0.0f32.to_bits(), Ordering::Relaxed);
            target
                .source
                .playback_tail_samples
                .store(0, Ordering::Release);
        }
    }

    /// Follow the current Audio Studio routes, including changes after session startup.
    pub fn tts_handle(&self, source_sample_rate: u32) -> TtsPlayerHandle {
        TtsPlayerHandle {
            source_sample_rate,
            routed_tts_targets: Arc::clone(&self.routed_tts_targets),
            playback: Arc::new(TtsPlaybackScope::default()),
        }
    }

    pub(crate) fn speech_output_ready(&self) -> bool {
        self.routed_tts_targets
            .lock()
            .iter()
            .any(RoutedTtsTarget::is_running)
    }

    pub fn preview_voice(&mut self, pcm: &[u8], sample_rate: u32) -> Result<(), String> {
        if self.voice_preview.is_none() {
            self.voice_preview = Some(self.create_voice_preview()?);
        }
        let player = self.voice_preview.as_ref().unwrap();
        let samples = resample_mono(pcm16_mono_samples(pcm), sample_rate, player.sample_rate)?;
        // Replace any previous preview; reference playback does not enter the audio graph.
        *player.queue.lock() = samples.into();
        Ok(())
    }

    pub fn voice_preview_playing(&self) -> bool {
        self.voice_preview
            .as_ref()
            .is_some_and(|player| !player.queue.lock().is_empty())
    }

    pub fn stop_voice_preview(&mut self) {
        self.voice_preview = None;
    }

    /// Build a complete set of replacement routes before swapping it into the
    /// host. If any route fails to build, every newly built route is stopped
    /// and the previous set remains active.
    pub fn replace_audio_routes(
        &mut self,
        configs: Vec<AudioRouteConfig>,
    ) -> Result<Vec<AudioRouteHandle>, AudioRouteError> {
        let mut microphone_counts = HashMap::<String, usize>::new();
        for config in &configs {
            if let Some(source) = &config.microphone {
                *microphone_counts
                    .entry(source.device_id.clone())
                    .or_default() += 1;
            }
        }
        let mut microphone_fanouts = HashMap::<String, Arc<MicrophoneFanout>>::new();
        for (device_id, _) in microphone_counts {
            microphone_fanouts.insert(device_id.clone(), self.shared_microphone(&device_id)?);
        }
        let mut replacements = Vec::with_capacity(configs.len());
        for config in configs {
            let fanout = config
                .microphone
                .as_ref()
                .and_then(|source| microphone_fanouts.get(&source.device_id).cloned());
            match self.build_audio_route(config, fanout) {
                Ok(handle) => replacements.push(handle),
                Err(error) => {
                    for handle in replacements {
                        handle.stop();
                    }
                    return Err(error);
                }
            }
        }

        let replacement_targets = replacements
            .iter()
            .filter_map(|handle| {
                handle.control.tts.as_ref().map(|source| RoutedTtsTarget {
                    control: Arc::downgrade(&handle.control),
                    source: Arc::clone(source),
                    output_sample_rate: handle.control.output_sample_rate,
                })
            })
            .collect::<Vec<_>>();
        *self.routed_tts_targets.lock() = replacement_targets;
        let previous = std::mem::replace(&mut self.audio_routes, replacements.clone());
        for handle in previous {
            handle.stop();
        }
        self.microphone_fanouts
            .retain(|_, fanout| fanout.strong_count() > 0);
        for (index, handle) in replacements.iter().enumerate() {
            let status = handle.status();
            let levels = handle.levels();
            log::info!(
                "Audio route {index} started: state={:?}, last_error={:?}, dropped_samples={}, microphone_level={:.3}, loopback_level={:.3}, tts_level={:.3}, output_level={:.3}",
                status.state,
                status.last_error,
                status.dropped_samples,
                levels.microphone,
                levels.system_loopback,
                levels.tts,
                levels.output,
            );
        }
        Ok(replacements)
    }

    fn sync_route_shared_microphones(&self) {
        for route in &self.audio_routes {
            let microphone_issue = route
                .control
                .resources
                .lock()
                .as_ref()
                .and_then(|resources| {
                    resources
                        .shared_microphones
                        .iter()
                        .find_map(|fanout| fanout.failure.lock().clone())
                });
            match microphone_issue {
                Some(CaptureIssue::Disconnected) => {
                    route
                        .control
                        .disconnect(|| "route microphone endpoint disconnected".into());
                }
                Some(CaptureIssue::Failed(error)) => {
                    route.control.fail(|| error);
                }
                None => {}
            }
        }
    }

    pub(crate) fn take_audio_route_disconnect(&mut self) -> bool {
        self.sync_route_shared_microphones();
        let disconnected = self.audio_routes.iter().any(|route| {
            let status = route.status();
            status.state == AudioRouteState::Faulted && status.last_error.is_none()
        });
        if !disconnected {
            return false;
        }
        // Only tear down cleanly if no route recorded an actual hardware error.
        if self.audio_routes.iter().any(|route| {
            let status = route.status();
            status.state == AudioRouteState::Faulted && status.last_error.is_some()
        }) {
            return false;
        }
        for route in self.audio_routes.drain(..) {
            route.stop();
        }
        self.microphone_fanouts
            .retain(|_, fanout| fanout.strong_count() > 0);
        true
    }

    /// Poll on the host thread, never from a CPAL callback: dropping a stream
    /// joins its callback thread. Stop the whole graph once and let the UI
    /// report the failure instead of leaving dead outputs marked as active.
    pub(crate) fn take_audio_route_error(&mut self) -> Option<String> {
        self.sync_route_shared_microphones();
        let error = self.audio_routes.iter().find_map(|route| {
            let status = route.status();
            (status.state == AudioRouteState::Faulted)
                .then_some(status.last_error)
                .flatten()
        })?;
        for route in self.audio_routes.drain(..) {
            route.stop();
        }
        self.microphone_fanouts
            .retain(|_, fanout| fanout.strong_count() > 0);
        Some(error)
    }

    fn build_audio_route(
        &self,
        config: AudioRouteConfig,
        microphone_fanout: Option<Arc<MicrophoneFanout>>,
    ) -> Result<AudioRouteHandle, AudioRouteError> {
        validate_audio_route_config(&config)?;

        #[cfg(not(any(windows, target_os = "linux")))]
        if config.system_loopback.is_some() {
            return Err(AudioRouteError::UnsupportedCapability(
                "system loopback routing currently requires the Windows WASAPI host; select a microphone/TTS-only route or install a platform backend"
                    .into(),
            ));
        }

        let output_device = self.resolve_route_output(&config.output_device_id)?;
        let output_config = output_device.default_output_config().map_err(|error| {
            AudioRouteError::DeviceUnavailable(format!(
                "cannot read the selected output format: {error}"
            ))
        })?;
        let output_rate = output_config.sample_rate();
        let output_channels = output_config.channels() as usize;
        let output_format = output_config.sample_format();
        let output_stream_config: cpal::StreamConfig = output_config.into();
        let capacity = (u64::from(AUDIO_ROUTE_SAMPLE_RATE) * u64::from(config.queue_capacity_ms)
            / 1_000) as usize;
        let dropped_samples = Arc::new(AtomicU64::new(0));
        let microphone = config.microphone.as_ref().map(|source| {
            Arc::new(AudioRouteSourceBuffer::new(
                Some(capacity),
                source.gain,
                &source.effects,
                Arc::clone(&dropped_samples),
                Arc::clone(&self.studio_metering),
            ))
        });
        let system_loopback = config.system_loopback.as_ref().map(|source| {
            Arc::new(AudioRouteSourceBuffer::new(
                Some(capacity),
                source.gain,
                &source.effects,
                Arc::clone(&dropped_samples),
                Arc::clone(&self.studio_metering),
            ))
        });
        let tts = config.tts_gain.map(|gain| {
            Arc::new(AudioRouteSourceBuffer::new(
                None,
                gain,
                &config.tts_effects,
                Arc::clone(&dropped_samples),
                Arc::clone(&self.studio_metering),
            ))
        });
        let media = config
            .media
            .iter()
            .map(|source| {
                Arc::new(AudioRouteSourceBuffer::new(
                    Some(capacity),
                    1.0,
                    &source.effects,
                    Arc::clone(&dropped_samples),
                    Arc::clone(&self.studio_metering),
                ))
            })
            .collect::<Vec<_>>();
        let output_level = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let control = Arc::new(AudioRouteControl {
            follow_tts: config.follow_tts,
            tts_enabled: Arc::clone(&self.tts_enabled),
            state: AtomicU8::new(encode_route_state(AudioRouteState::Starting)),
            last_error: Mutex::new(None),
            dropped_samples,
            output_level: Arc::clone(&output_level),
            studio_metering: Arc::clone(&self.studio_metering),
            output_sample_rate: output_rate,
            microphone: microphone.clone(),
            system_loopback: system_loopback.clone(),
            tts: tts.clone(),
            media: media.clone(),
            routed_tts_targets: Arc::clone(&self.routed_tts_targets),
            resources: Mutex::new(None),
        });

        macro_rules! build_output {
            ($sample:ty) => {
                build_route_output_stream::<$sample>(
                    &output_device,
                    output_stream_config,
                    output_channels,
                    output_rate,
                    microphone,
                    system_loopback,
                    tts,
                    media,
                    config.output_ceiling,
                    output_level,
                    Arc::clone(&control),
                )
            };
        }
        let output = match output_format {
            cpal::SampleFormat::F32 => build_output!(f32),
            cpal::SampleFormat::F64 => build_output!(f64),
            cpal::SampleFormat::I8 => build_output!(i8),
            cpal::SampleFormat::I16 => build_output!(i16),
            cpal::SampleFormat::I24 => build_output!(cpal::I24),
            cpal::SampleFormat::I32 => build_output!(i32),
            cpal::SampleFormat::I64 => build_output!(i64),
            cpal::SampleFormat::U8 => build_output!(u8),
            cpal::SampleFormat::U16 => build_output!(u16),
            cpal::SampleFormat::U24 => build_output!(cpal::U24),
            cpal::SampleFormat::U32 => build_output!(u32),
            cpal::SampleFormat::U64 => build_output!(u64),
            format => Err(AudioRouteError::StreamStart(format!(
                "unsupported output sample format: {format}"
            ))),
        }?;

        let mut inputs = Vec::new();
        let mut source_workers = Vec::new();
        let mut shared_microphones = Vec::new();
        if let (Some(source), Some(buffer)) = (&config.microphone, &control.microphone) {
            let (stream, worker) = self.build_route_microphone(
                source,
                Arc::clone(buffer),
                Arc::clone(&control),
                microphone_fanout.as_ref(),
            )?;
            if let Some(stream) = stream {
                inputs.push(stream);
            }
            if let Some(fanout) = microphone_fanout {
                shared_microphones.push(fanout);
            }
            source_workers.push(worker);
        }

        for (source, buffer) in config.media.into_iter().zip(&control.media) {
            source_workers.push(spawn_route_media_worker(
                source,
                Arc::clone(buffer),
                Arc::downgrade(&control),
            )?);
        }

        #[cfg(any(windows, target_os = "linux"))]
        let loopback = if let (Some(source), Some(buffer)) =
            (&config.system_loopback, &control.system_loopback)
        {
            let (raw_tx, raw_rx) = bounded::<Vec<f32>>(16);
            source_workers.push(spawn_route_source_worker(
                raw_rx,
                AUDIO_ROUTE_SAMPLE_RATE,
                Arc::clone(buffer),
                Arc::downgrade(&control),
            )?);
            Some(start_route_loopback_capture(
                &source.target,
                raw_tx,
                Arc::clone(buffer),
                Arc::clone(&control),
            )?)
        } else {
            None
        };

        if let Err(error) = output.play() {
            #[cfg(any(windows, target_os = "linux"))]
            if let Some(loopback) = loopback {
                loopback.stop();
            }
            drop(inputs);
            return Err(AudioRouteError::StreamStart(format!(
                "cannot start output node: {error}"
            )));
        }
        *control.resources.lock() = Some(AudioRouteResources {
            output,
            inputs,
            source_workers,
            shared_microphones,
            #[cfg(any(windows, target_os = "linux"))]
            loopback,
        });
        let handle = AudioRouteHandle { control };
        // A callback can fail as soon as play() returns. Do not overwrite that
        // failure with Running or leave the just-installed resources alive.
        if handle
            .control
            .state
            .compare_exchange(
                encode_route_state(AudioRouteState::Starting),
                encode_route_state(AudioRouteState::Running),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            let error = handle.control.last_error.lock().clone().unwrap_or_default();
            handle.stop();
            return Err(AudioRouteError::StreamStart(error));
        }
        Ok(handle)
    }

    fn resolve_route_output(&self, device_id: &str) -> Result<cpal::Device, AudioRouteError> {
        #[cfg(target_os = "linux")]
        if !device_id.starts_with("alsa:") {
            return crate::audio_linux::resolve_output(device_id)
                .map_err(AudioRouteError::DeviceUnavailable);
        }
        if device_id.is_empty() {
            self.host.default_output_device().ok_or_else(|| {
                AudioRouteError::DeviceUnavailable(
                    "no default render output is available; connect an output or virtual cable"
                        .into(),
                )
            })
        } else {
            let parsed_id = device_id.parse().map_err(|error| {
                AudioRouteError::DeviceUnavailable(format!(
                    "invalid render output ID '{device_id}': {error}"
                ))
            })?;
            self.device_by_id(&parsed_id).ok_or_else(|| {
                AudioRouteError::DeviceUnavailable(format!(
                    "render output '{device_id}' is no longer available"
                ))
            })
        }
    }

    fn build_microphone_fanout(
        &self,
        device_id: &str,
    ) -> Result<MicrophoneFanout, AudioRouteError> {
        #[cfg(target_os = "android")]
        if !crate::android::microphone_allowed() {
            let _ = crate::android::request_microphone(false);
            return Err(AudioRouteError::DeviceUnavailable(
                "Allow microphone access before recording.".into(),
            ));
        }
        let device = if device_id.is_empty() {
            self.host.default_input_device().ok_or_else(|| {
                AudioRouteError::DeviceUnavailable(
                    "no default microphone is available for the route".into(),
                )
            })?
        } else {
            let parsed_id = device_id.parse().map_err(|error| {
                AudioRouteError::DeviceUnavailable(format!(
                    "invalid microphone ID '{device_id}': {error}"
                ))
            })?;
            self.device_by_id(&parsed_id).ok_or_else(|| {
                AudioRouteError::DeviceUnavailable(format!(
                    "microphone '{device_id}' is no longer available"
                ))
            })?
        };
        let config = device.default_input_config().map_err(|error| {
            AudioRouteError::DeviceUnavailable(format!(
                "cannot read the selected microphone format: {error}"
            ))
        })?;
        let channels = config.channels() as usize;
        let sample_rate = config.sample_rate();
        let sample_format = config.sample_format();
        let stream_config: cpal::StreamConfig = config.into();
        let senders = Arc::new(Mutex::new(Vec::<Sender<Vec<f32>>>::new()));
        let failure = Arc::new(Mutex::new(None));
        let stream = match sample_format {
            cpal::SampleFormat::F32 => build_microphone_fanout_stream::<f32>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::F64 => build_microphone_fanout_stream::<f64>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::I8 => build_microphone_fanout_stream::<i8>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::I16 => build_microphone_fanout_stream::<i16>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::I24 => build_microphone_fanout_stream::<cpal::I24>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::I32 => build_microphone_fanout_stream::<i32>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::I64 => build_microphone_fanout_stream::<i64>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::U8 => build_microphone_fanout_stream::<u8>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::U16 => build_microphone_fanout_stream::<u16>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::U24 => build_microphone_fanout_stream::<cpal::U24>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::U32 => build_microphone_fanout_stream::<u32>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            cpal::SampleFormat::U64 => build_microphone_fanout_stream::<u64>(
                &device,
                stream_config,
                channels,
                Arc::clone(&senders),
                Arc::clone(&failure),
            ),
            format => Err(AudioRouteError::StreamStart(format!(
                "unsupported microphone sample format: {format}"
            ))),
        }?;
        stream.play().map_err(|error| {
            AudioRouteError::StreamStart(format!("cannot start microphone node: {error}"))
        })?;
        Ok(MicrophoneFanout {
            senders,
            failure,
            sample_rate,
            _stream: stream,
        })
    }

    /// Start capturing from a device by name.
    /// If name is empty, uses the system default input device.
    pub fn start_capture(
        &mut self,
        device_id: &str,
        tx: Sender<Vec<f32>>,
        level: Arc<AtomicU32>,
    ) -> Result<(), String> {
        let fanout = self
            .shared_microphone(device_id)
            .map_err(|error| error.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Self::spawn_processing_worker_with_level(
            fanout.attach(),
            fanout.sample_rate,
            16_000,
            tx,
            Some(level),
            Arc::clone(&self.microphone_effects),
            Arc::clone(&self.microphone_input_meter),
            Arc::clone(&self.studio_metering),
            Arc::clone(&stop),
        )
        .map_err(|error| format!("Failed to start microphone processing: {error}"))?;
        self.add_active_capture(ActiveCapture::MicrophoneSubscription {
            worker,
            stop,
            _fanout: fanout,
        });
        Ok(())
    }

    fn build_route_microphone(
        &self,
        source: &AudioRouteSourceConfig,
        sink: Arc<AudioRouteSourceBuffer>,
        control: Arc<AudioRouteControl>,
        fanout: Option<&Arc<MicrophoneFanout>>,
    ) -> Result<(Option<Stream>, thread::JoinHandle<()>), AudioRouteError> {
        if let Some(fanout) = fanout {
            let worker = spawn_route_source_worker(
                fanout.attach(),
                fanout.sample_rate,
                Arc::clone(&sink),
                Arc::downgrade(&control),
            )?;
            return Ok((None, worker));
        }
        let device = if source.device_id.is_empty() {
            self.host.default_input_device().ok_or_else(|| {
                AudioRouteError::DeviceUnavailable(
                    "no default microphone is available for the route".into(),
                )
            })?
        } else {
            let parsed_id = source.device_id.parse().map_err(|error| {
                AudioRouteError::DeviceUnavailable(format!(
                    "invalid microphone ID '{}': {error}",
                    source.device_id
                ))
            })?;
            self.device_by_id(&parsed_id).ok_or_else(|| {
                AudioRouteError::DeviceUnavailable(format!(
                    "microphone '{}' is no longer available",
                    source.device_id
                ))
            })?
        };
        let config = device.default_input_config().map_err(|error| {
            AudioRouteError::DeviceUnavailable(format!(
                "cannot read the selected microphone format: {error}"
            ))
        })?;
        let sample_rate = config.sample_rate();
        let channels = config.channels() as usize;
        let sample_format = config.sample_format();
        let stream_config: cpal::StreamConfig = config.into();
        let (raw_tx, raw_rx) = bounded::<Vec<f32>>(16);
        let worker = spawn_route_source_worker(
            raw_rx,
            sample_rate,
            Arc::clone(&sink),
            Arc::downgrade(&control),
        )?;

        macro_rules! build_input {
            ($sample:ty) => {
                build_route_input_stream::<$sample>(
                    &device,
                    stream_config,
                    channels,
                    raw_tx,
                    sink,
                    control,
                )
            };
        }
        let stream = match sample_format {
            cpal::SampleFormat::F32 => build_input!(f32),
            cpal::SampleFormat::F64 => build_input!(f64),
            cpal::SampleFormat::I8 => build_input!(i8),
            cpal::SampleFormat::I16 => build_input!(i16),
            cpal::SampleFormat::I24 => build_input!(cpal::I24),
            cpal::SampleFormat::I32 => build_input!(i32),
            cpal::SampleFormat::I64 => build_input!(i64),
            cpal::SampleFormat::U8 => build_input!(u8),
            cpal::SampleFormat::U16 => build_input!(u16),
            cpal::SampleFormat::U24 => build_input!(cpal::U24),
            cpal::SampleFormat::U32 => build_input!(u32),
            cpal::SampleFormat::U64 => build_input!(u64),
            format => Err(AudioRouteError::StreamStart(format!(
                "unsupported microphone sample format: {format}"
            ))),
        }?;
        Ok((Some(stream), worker))
    }

    fn spawn_processing_worker_with_level(
        raw_rx: Receiver<Vec<f32>>,
        src_rate: u32,
        target_rate: u32,
        output_tx: Sender<Vec<f32>>,
        level: Option<Arc<AtomicU32>>,
        effects: Arc<Mutex<Vec<SourceEffect>>>,
        input_meter: Arc<InputPeakMeter>,
        studio_metering: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    ) -> Result<thread::JoinHandle<()>, String> {
        let mut resampler = if src_rate != target_rate {
            Some(
                Fft::<f32>::new(
                    src_rate as usize,
                    target_rate as usize,
                    1024,
                    1,
                    FixedSync::Input,
                )
                .map_err(|error| format!("Failed to create resampler: {error}"))?,
            )
        } else {
            None
        };

        thread::Builder::new()
            .name("audio-resampler".into())
            .spawn(move || {
                let mut config = effects.lock().clone();
                let mut processing = SourcePipeline::new(&config, src_rate);
                let mut pending = VecDeque::new();
                'worker: while !stop.load(Ordering::Acquire) {
                    let mut samples = match raw_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(samples) => samples,
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let current = effects.lock();
                    if *current != config {
                        config.clone_from(&current);
                        processing = SourcePipeline::new(&config, src_rate);
                    }
                    drop(current);
                    let metering = studio_metering.load(Ordering::Relaxed);
                    if metering {
                        input_meter.observe(&samples, src_rate);
                    }
                    processing.process(&mut samples);
                    if let Some(level) = &level {
                        update_input_level(&samples, level);
                    }
                    if let Some(resampler) = &mut resampler {
                        pending.extend(samples);
                        while pending.len() >= resampler.input_frames_next() {
                            let input_len = resampler.input_frames_next();
                            let input: Vec<f32> = pending.drain(..input_len).collect();
                            let output_capacity = resampler.output_frames_max();
                            let input_adapter = InterleavedSlice::new(&input, 1, input_len)
                                .expect("valid mono input");
                            let mut output = vec![0.0; output_capacity];
                            let mut output_adapter =
                                InterleavedSlice::new_mut(&mut output, 1, output_capacity)
                                    .expect("valid mono output");
                            if let Ok((_, frames_written)) = resampler.process_into_buffer(
                                &input_adapter,
                                &mut output_adapter,
                                None,
                            ) {
                                output.truncate(frames_written);
                                match output_tx.send_timeout(output, Duration::from_millis(100)) {
                                    Ok(()) => {}
                                    Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {}
                                    Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                                        break 'worker;
                                    }
                                }
                            }
                        }
                    } else {
                        match output_tx.send_timeout(samples, Duration::from_millis(100)) {
                            Ok(()) => {}
                            Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {}
                            Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                                break 'worker;
                            }
                        }
                    }
                }
            })
            .map_err(|error| format!("Failed to start audio processing thread: {error}"))
    }

    fn add_active_capture(&mut self, capture: ActiveCapture) {
        self.active_captures.push((self.capture_group, capture));
    }

    fn create_voice_preview(&self) -> Result<VoicePreview, String> {
        let device = self
            .resolve_route_output("")
            .map_err(|error| error.to_string())?;
        let config = device
            .default_output_config()
            .map_err(|error| format!("Cannot read voice preview output format: {error}"))?;
        let sample_rate = config.sample_rate();
        let channels = config.channels() as usize;
        let sample_format = config.sample_format();
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let stream_config: cpal::StreamConfig = config.into();
        macro_rules! build_output {
            ($sample:ty) => {
                build_preview_output_stream::<$sample>(
                    &device,
                    stream_config,
                    channels,
                    Arc::clone(&queue),
                )
            };
        }
        let stream = match sample_format {
            cpal::SampleFormat::F32 => build_output!(f32),
            cpal::SampleFormat::F64 => build_output!(f64),
            cpal::SampleFormat::I8 => build_output!(i8),
            cpal::SampleFormat::I16 => build_output!(i16),
            cpal::SampleFormat::I24 => build_output!(cpal::I24),
            cpal::SampleFormat::I32 => build_output!(i32),
            cpal::SampleFormat::I64 => build_output!(i64),
            cpal::SampleFormat::U8 => build_output!(u8),
            cpal::SampleFormat::U16 => build_output!(u16),
            cpal::SampleFormat::U24 => build_output!(cpal::U24),
            cpal::SampleFormat::U32 => build_output!(u32),
            cpal::SampleFormat::U64 => build_output!(u64),
            format => Err(format!("Unsupported voice preview sample format: {format}")),
        }?;
        stream
            .play()
            .map_err(|error| format!("Cannot start voice preview output stream: {error}"))?;
        Ok(VoicePreview {
            queue,
            sample_rate,
            _stream: stream,
        })
    }
}

fn validate_route_gain(gain: f32) -> Result<(), AudioRouteError> {
    if !gain.is_finite() || !(0.0..=8.0).contains(&gain) {
        return Err(AudioRouteError::InvalidConfiguration(
            "source gains must be finite values between 0.0 and 8.0".into(),
        ));
    }
    Ok(())
}

fn validate_audio_route_config(config: &AudioRouteConfig) -> Result<(), AudioRouteError> {
    if config.microphone.is_none()
        && config.system_loopback.is_none()
        && config.tts_gain.is_none()
        && config.media.is_empty()
    {
        return Err(AudioRouteError::InvalidConfiguration(
            "connect at least one microphone, system-loopback, or TTS source".into(),
        ));
    }
    if !(20..=2_000).contains(&config.queue_capacity_ms) {
        return Err(AudioRouteError::InvalidConfiguration(
            "queue_capacity_ms must be between 20 and 2000 milliseconds".into(),
        ));
    }
    if let Some(source) = &config.microphone {
        validate_route_gain(source.gain)?;
    }
    if let Some(source) = &config.system_loopback {
        validate_route_gain(source.gain)?;
        if let AudioRouteLoopbackTarget::Application { process_id, .. } = &source.target {
            if *process_id == 0 {
                return Err(AudioRouteError::InvalidConfiguration(
                    "application audio capture requires a live process".into(),
                ));
            }
            if *process_id == std::process::id() {
                return Err(AudioRouteError::InvalidConfiguration(
                    "capturing XRTranslate's own process into its audio route would create a feedback loop"
                        .into(),
                ));
            }
        }
        if let AudioRouteLoopbackTarget::Endpoint { device_id } = &source.target
            && device_id == &config.output_device_id
        {
            let endpoint = if device_id.is_empty() {
                "the default render endpoint"
            } else {
                "the same explicit render endpoint"
            };
            return Err(AudioRouteError::InvalidConfiguration(format!(
                "system loopback and route output both select {endpoint}; choose a different output (normally a virtual cable) to prevent an audio feedback loop"
            )));
        }
    }
    if let Some(gain) = config.tts_gain {
        validate_route_gain(gain)?;
    }
    if !config.output_ceiling.is_finite() || !(0.01..=1.0).contains(&config.output_ceiling) {
        return Err(AudioRouteError::InvalidConfiguration(
            "output_ceiling must be a finite linear value between 0.01 and 1.0".into(),
        ));
    }
    Ok(())
}

fn route_source_level(source: &Option<Arc<AudioRouteSourceBuffer>>) -> f32 {
    source.as_ref().map_or(0.0, |source| source.level())
}

fn encode_route_state(state: AudioRouteState) -> u8 {
    match state {
        AudioRouteState::Starting => 0,
        AudioRouteState::Running => 1,
        AudioRouteState::Stopping => 2,
        AudioRouteState::Stopped => 3,
        AudioRouteState::Faulted => 4,
    }
}

fn decode_route_state(state: u8) -> AudioRouteState {
    match state {
        0 => AudioRouteState::Starting,
        1 => AudioRouteState::Running,
        2 => AudioRouteState::Stopping,
        3 => AudioRouteState::Stopped,
        _ => AudioRouteState::Faulted,
    }
}

fn pcm16_mono_samples(pcm: &[u8]) -> Vec<f32> {
    pcm.chunks_exact(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0)
        .collect()
}

fn build_route_input_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    raw_tx: Sender<Vec<f32>>,
    source: Arc<AudioRouteSourceBuffer>,
    control: Arc<AudioRouteControl>,
) -> Result<Stream, AudioRouteError>
where
    T: Sample + cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let device = device.clone();
    let create = move || {
        let raw_tx = raw_tx.clone();
        let source = source.clone();
        let control = control.clone();
        device.build_input_stream(
            config.clone(),
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mono = data
                    .chunks(channels)
                    .map(microphone_frame_to_mono::<T>)
                    .collect::<Vec<_>>();
                if let Err(error) = raw_tx.try_send(mono) {
                    source
                        .dropped_samples
                        .fetch_add(error.into_inner().len() as u64, Ordering::Relaxed);
                }
            },
            move |error| {
                control.stream_error("route microphone", error);
            },
            None,
        )
    };
    #[cfg(target_os = "android")]
    let result = crate::android::input_stream(create);
    #[cfg(not(target_os = "android"))]
    let result = create();
    result.map_err(|error| {
        AudioRouteError::StreamStart(format!("cannot create microphone node: {error}"))
    })
}

fn build_microphone_fanout_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    senders: Arc<Mutex<Vec<Sender<Vec<f32>>>>>,
    failure: Arc<Mutex<Option<CaptureIssue>>>,
) -> Result<Stream, AudioRouteError>
where
    T: Sample + cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let device = device.clone();
    let create = move || {
        let senders = senders.clone();
        let failure = Arc::clone(&failure);
        device.build_input_stream(
            config.clone(),
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mono = data
                    .chunks(channels)
                    .map(microphone_frame_to_mono::<T>)
                    .collect::<Vec<_>>();
                let mut subscribers = senders.lock();
                subscribers.retain(|sender| match sender.try_send(mono.clone()) {
                    Ok(()) | Err(TrySendError::Full(_)) => true,
                    Err(TrySendError::Disconnected(_)) => false,
                });
            },
            move |error| {
                if stream_error_is_recoverable(&error) {
                    log::debug!("shared microphone: {error}");
                } else if stream_error_is_endpoint_disconnect(&error) {
                    failure.lock().get_or_insert_with(|| {
                        log::info!("shared microphone endpoint disconnected: {error}");
                        CaptureIssue::Disconnected
                    });
                } else {
                    failure.lock().get_or_insert_with(|| {
                        log::error!("shared microphone stream failed: {error}");
                        CaptureIssue::Failed(format!("Microphone capture failed: {error}"))
                    });
                }
            },
            None,
        )
    };
    #[cfg(target_os = "android")]
    let result = crate::android::input_stream(create);
    #[cfg(not(target_os = "android"))]
    let result = create();
    result.map_err(|error| {
        AudioRouteError::StreamStart(format!("cannot create shared microphone node: {error}"))
    })
}

fn microphone_frame_to_mono<T>(frame: &[T]) -> f32
where
    T: Sample,
    f32: cpal::FromSample<T>,
{
    if frame.len() >= 6 {
        let left = f32::from_sample(frame[0]);
        let right = f32::from_sample(frame[1]);
        let center = f32::from_sample(frame[2]);
        let surround_left = f32::from_sample(frame[4]);
        let surround_right = f32::from_sample(frame[5]);
        center * 0.85 + (left + right) * 0.12 + (surround_left + surround_right) * 0.03
    } else if frame.len() == 2 {
        (f32::from_sample(frame[0]) + f32::from_sample(frame[1])) * 0.5
    } else {
        frame
            .iter()
            .map(|sample| f32::from_sample(*sample))
            .sum::<f32>()
            / frame.len().max(1) as f32
    }
}

fn spawn_route_media_worker(
    config: AudioRouteMediaConfig,
    buffer: Arc<AudioRouteSourceBuffer>,
    control: Weak<AudioRouteControl>,
) -> Result<thread::JoinHandle<()>, AudioRouteError> {
    use crate::media_import::{AudioImportEvent, AudioImportOptions, import_audio_file};
    if !std::path::Path::new(&config.path).is_file() {
        return Err(AudioRouteError::InvalidConfiguration(
            "Select an available media file".into(),
        ));
    }
    thread::Builder::new()
        .name("audio-route-media".into())
        .spawn(move || {
            let active = || control.upgrade().is_some_and(|control| control.is_active());
            let fail = |error: String| {
                if let Some(control) = control.upgrade() {
                    control.fail(|| error);
                }
            };
            while active() {
                let (tx, rx) = bounded(16);
                let result = import_audio_file(
                    &config.path,
                    tx,
                    AudioImportOptions {
                        chunk_frames: 960,
                        output_sample_rate: AUDIO_ROUTE_SAMPLE_RATE,
                        gate_threshold_db: None, // The visible source gate is applied by the route buffer.
                        ..AudioImportOptions::default()
                    },
                );
                let import = match result {
                    Ok(import) => import,
                    Err(error) => {
                        fail(error.to_string());
                        break;
                    }
                };
                let mut received = false;
                let mut failed = false;
                while active() {
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(samples) => {
                            received = true;
                            buffer.push(samples);
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                    for event in import.events().try_iter() {
                        if let AudioImportEvent::Error(error) = event {
                            fail(error);
                            failed = true;
                        }
                    }
                }
                for event in import.events().try_iter() {
                    if let AudioImportEvent::Error(error) = event {
                        fail(error);
                        failed = true;
                    }
                }
                import.stop();
                if !config.loop_playback || !received || failed {
                    break;
                }
            }
        })
        .map_err(|error| {
            AudioRouteError::StreamStart(format!("cannot start media source: {error}"))
        })
}

fn spawn_route_source_worker(
    raw_rx: Receiver<Vec<f32>>,
    source_rate: u32,
    sink: Arc<AudioRouteSourceBuffer>,
    control: Weak<AudioRouteControl>,
) -> Result<thread::JoinHandle<()>, AudioRouteError> {
    let mut resampler = if source_rate == AUDIO_ROUTE_SAMPLE_RATE {
        None
    } else {
        Some(
            Fft::<f32>::new(
                source_rate as usize,
                AUDIO_ROUTE_SAMPLE_RATE as usize,
                480,
                1,
                FixedSync::Input,
            )
            .map_err(|error| {
                AudioRouteError::StreamStart(format!(
                    "cannot initialize the 48 kHz route resampler: {error}"
                ))
            })?,
        )
    };
    thread::Builder::new()
        .name("audio-route-source".into())
        .spawn(move || {
            let mut pending = VecDeque::new();
            // A shared microphone may still be used by ASR or another route.
            // Stop this subscription without waiting for its sender to drop.
            while control.upgrade().is_some_and(|control| control.is_active()) {
                let samples = match raw_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(samples) => samples,
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                };
                let Some(resampler) = &mut resampler else {
                    sink.push(samples);
                    continue;
                };
                pending.extend(samples);
                while pending.len() >= resampler.input_frames_next() {
                    let input_len = resampler.input_frames_next();
                    let input = pending.drain(..input_len).collect::<Vec<_>>();
                    let input_adapter = InterleavedSlice::new(&input, 1, input_len)
                        .expect("valid mono route input");
                    let capacity = resampler.output_frames_max();
                    let mut output = vec![0.0; capacity];
                    let mut output_adapter = InterleavedSlice::new_mut(&mut output, 1, capacity)
                        .expect("valid mono route output");
                    match resampler.process_into_buffer(&input_adapter, &mut output_adapter, None) {
                        Ok((_, written)) => {
                            output.truncate(written);
                            sink.push(output);
                        }
                        Err(error) => {
                            log::error!("Audio route resampling failed: {error}");
                            sink.dropped_samples
                                .fetch_add(input_len as u64, Ordering::Relaxed);
                        }
                    }
                }
            }
        })
        .map_err(|error| {
            AudioRouteError::StreamStart(format!("cannot start route resampler: {error}"))
        })
}

#[derive(Default)]
struct RouteRateReader {
    phase: f64,
    current: RouteSample,
    next: RouteSample,
    primed: bool,
}

impl RouteRateReader {
    fn read(&mut self, queue: &mut RouteAudioQueue, output_rate: u32) -> f32 {
        if !self.primed {
            self.current = queue.pop_front().unwrap_or_default();
            self.next = queue.pop_front().unwrap_or_else(|| self.current.clone());
            self.primed = true;
        }
        let current = self.current.value();
        let sample = current + (self.next.value() - current) * self.phase as f32;
        self.phase += f64::from(AUDIO_ROUTE_SAMPLE_RATE) / f64::from(output_rate);
        while self.phase >= 1.0 {
            self.current = std::mem::take(&mut self.next);
            self.next = queue.pop_front().unwrap_or_default();
            self.phase -= 1.0;
        }
        sample
    }
}

#[cfg(test)]
mod route_failure_tests {
    use super::*;

    pub(super) fn control(state: AudioRouteState) -> Arc<AudioRouteControl> {
        Arc::new(AudioRouteControl {
            follow_tts: false,
            tts_enabled: Arc::new(AtomicBool::new(true)),
            state: AtomicU8::new(encode_route_state(state)),
            last_error: Mutex::new(None),
            dropped_samples: Arc::new(AtomicU64::new(0)),
            output_level: Arc::new(AtomicU32::new(0)),
            studio_metering: Arc::new(AtomicBool::new(false)),
            output_sample_rate: AUDIO_ROUTE_SAMPLE_RATE,
            microphone: None,
            system_loopback: None,
            tts: None,
            media: Vec::new(),
            routed_tts_targets: Arc::new(Mutex::new(Vec::new())),
            resources: Mutex::new(None),
        })
    }

    #[test]
    fn repeated_backend_failures_are_recorded_and_reported_once() {
        for state in [AudioRouteState::Starting, AudioRouteState::Running] {
            let control = control(state);
            control.stream_error(
                "route output",
                cpal::Error::with_message(cpal::ErrorKind::BackendError, "ALSA I/O error (5)"),
            );
            let first_error = control.last_error.lock().clone().unwrap();
            assert!(first_error.contains("ALSA I/O error (5)"));
            for _ in 0..1000 {
                control.fail(|| panic!("repeated failures must not format or log again"));
            }
            assert!(!control.is_active());
            assert_eq!(control.last_error.lock().as_ref(), Some(&first_error));

            let mut audio = AudioSystem::new();
            audio.audio_routes.push(AudioRouteHandle { control });
            assert_eq!(audio.take_audio_route_error(), Some(first_error));
            assert!(audio.audio_routes.is_empty());
            assert_eq!(audio.take_audio_route_error(), None);
        }
    }

    #[test]
    fn recoverable_callbacks_keep_routes_running_and_shutdown_ignores_late_errors() {
        let control = control(AudioRouteState::Running);
        for kind in [
            cpal::ErrorKind::Xrun,
            cpal::ErrorKind::DeviceChanged,
            cpal::ErrorKind::RealtimeDenied,
        ] {
            control.stream_error("route output", cpal::Error::new(kind));
            assert!(control.is_active());
            assert!(control.last_error.lock().is_none());
        }
        for state in [AudioRouteState::Stopping, AudioRouteState::Stopped] {
            control
                .state
                .store(encode_route_state(state), Ordering::Release);
            control.stream_error(
                "route output",
                cpal::Error::new(cpal::ErrorKind::BackendError),
            );
            assert_eq!(
                decode_route_state(control.state.load(Ordering::Acquire)),
                state
            );
            assert!(control.last_error.lock().is_none());
        }
    }

    #[test]
    fn endpoint_disconnect_stops_route_without_recording_error() {
        for error in [
            cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable),
            cpal::Error::with_message(
                cpal::ErrorKind::BackendError,
                "WASAPI AUDCLNT_E_DEVICE_INVALIDATED (0x88890004)",
            ),
        ] {
            let control = control(AudioRouteState::Running);
            control.stream_error("route output", error);
            assert!(!control.is_active());
            assert!(control.last_error.lock().is_none());

            let mut audio = AudioSystem::new();
            audio.audio_routes.push(AudioRouteHandle { control });
            assert_eq!(audio.take_audio_route_error(), None);
            assert!(audio.take_audio_route_disconnect());
            assert!(audio.audio_routes.is_empty());
            assert!(!audio.take_audio_route_disconnect());
        }
    }

    #[test]
    fn source_worker_exits_even_when_shared_capture_sender_remains_alive() {
        for state in [AudioRouteState::Stopping, AudioRouteState::Faulted] {
            let control = control(AudioRouteState::Running);
            let source = Arc::new(AudioRouteSourceBuffer::new(
                Some(480),
                1.0,
                &[],
                Arc::clone(&control.dropped_samples),
                Arc::clone(&control.studio_metering),
            ));
            let (tx, rx) = bounded(16);
            let worker = spawn_route_source_worker(
                rx,
                AUDIO_ROUTE_SAMPLE_RATE,
                source,
                Arc::downgrade(&control),
            )
            .unwrap();
            control
                .state
                .store(encode_route_state(state), Ordering::Release);
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !worker.is_finished() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                worker.is_finished(),
                "route shutdown waited on a shared capture"
            );
            worker.join().unwrap();
            assert!(tx.send(vec![0.0]).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "Requires the ALSA null PCM; opens a real stream without playing sound"]
    fn failed_output_releases_the_stream_and_can_be_reopened() {
        let mut audio = AudioSystem::new();
        let config = AudioRouteConfig {
            output_device_id: "alsa:null".into(),
            ..Default::default()
        };
        let routes = audio.replace_audio_routes(vec![config.clone()]).unwrap();
        assert_eq!(routes[0].status().state, AudioRouteState::Running);
        routes[0].control.stream_error(
            "route output",
            cpal::Error::with_message(cpal::ErrorKind::BackendError, "simulated ALSA I/O error"),
        );
        assert!(audio.take_audio_route_error().is_some());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while routes[0].status().state == AudioRouteState::Stopping
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(routes[0].status().state, AudioRouteState::Stopped);
        assert!(routes[0].control.resources.lock().is_none());
        assert!(audio.routed_tts_targets.lock().is_empty());
        assert!(audio.take_audio_route_error().is_none());
        let restarted = audio.replace_audio_routes(vec![config]).unwrap();
        assert_eq!(restarted[0].status().state, AudioRouteState::Running);
        audio.replace_audio_routes(Vec::new()).unwrap();
    }
}

#[cfg(test)]
impl TtsPlayerHandle {
    /// An in-memory output for transport tests; never opens a hardware device.
    pub(crate) fn test_output() -> (Self, impl Fn(bool)) {
        let control = route_failure_tests::control(AudioRouteState::Running);
        let source = Arc::new(AudioRouteSourceBuffer::new(
            None,
            1.0,
            &[],
            control.dropped_samples.clone(),
            control.studio_metering.clone(),
        ));
        let player = Self {
            source_sample_rate: AUDIO_ROUTE_SAMPLE_RATE,
            routed_tts_targets: Arc::new(Mutex::new(vec![RoutedTtsTarget {
                control: Arc::downgrade(&control),
                source,
                output_sample_rate: AUDIO_ROUTE_SAMPLE_RATE,
            }])),
            playback: Arc::new(TtsPlaybackScope::default()),
        };
        (player, move |ready| {
            control.state.store(
                encode_route_state(if ready {
                    AudioRouteState::Running
                } else {
                    AudioRouteState::Stopped
                }),
                Ordering::Release,
            );
        })
    }
}

#[cfg(test)]
mod playback_cancellation_tests {
    use super::*;

    #[test]
    fn missing_speech_output_reports_failure() {
        let player = TtsPlayerHandle {
            source_sample_rate: 24_000,
            routed_tts_targets: Arc::new(Mutex::new(Vec::new())),
            playback: Arc::new(TtsPlaybackScope::default()),
        };
        assert!(player.play_pcm(&[1, 0]).unwrap_err().contains("No active speech output"));
        player.cancel();
        assert!(player.play_pcm(&[1, 0]).is_ok());
    }

    #[test]
    fn cancelling_one_session_preserves_other_queued_audio() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        let mut queue = RouteAudioQueue::default();
        queue.push(vec![0.1, 0.2], Some(other.clone()));
        queue.push(vec![0.3, 0.4], Some(cancelled.clone()));
        queue.push(vec![0.5], Some(other));
        cancelled.store(true, Ordering::Release);
        assert_eq!(queue.cancel(&cancelled), 2);
        let mut retained = Vec::new();
        while let Some(sample) = queue.pop_front() {
            retained.push(sample.value());
        }
        assert_eq!(retained, vec![0.1, 0.2, 0.5]);
    }

    #[test]
    fn cancellation_silences_interpolation_samples_already_dequeued() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut queue = RouteAudioQueue::default();
        queue.push(vec![0.5; 8], Some(cancelled.clone()));
        let mut reader = RouteRateReader::default();
        assert_eq!(reader.read(&mut queue, AUDIO_ROUTE_SAMPLE_RATE * 2), 0.5);
        cancelled.store(true, Ordering::Release);
        queue.cancel(&cancelled);
        assert_eq!(reader.read(&mut queue, AUDIO_ROUTE_SAMPLE_RATE * 2), 0.0);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_output_tests {
    use super::*;

    #[test]
    #[ignore = "Creates a virtual microphone on a running PulseAudio/PipeWire server; optional XRTRANSLATE_TEST_VIRTUAL_SINK/SOURCE select an external cable"]
    fn virtual_output_routes_tts_to_microphone() {
        let sink = std::env::var("XRTRANSLATE_TEST_VIRTUAL_SINK")
            .unwrap_or_else(|_| crate::audio_linux::VIRTUAL_SINK_NAME.into());
        let source = std::env::var("XRTRANSLATE_TEST_VIRTUAL_SOURCE")
            .unwrap_or_else(|_| "xrtranslate_microphone".into());
        let mut audio = AudioSystem::new();
        let outputs = audio.available_output_devices();
        assert!(
            outputs
                .iter()
                .any(|device| device.id == sink && device.is_virtual)
        );
        assert!(
            outputs
                .iter()
                .filter(|device| device.id.starts_with("alsa:"))
                .all(|device| !device.is_virtual)
        );
        let monitor = audio
            .available_loopback_devices()
            .into_iter()
            .find(|device| device.id == sink)
            .unwrap();
        assert!(
            validate_audio_route_config(&AudioRouteConfig {
                output_device_id: sink.clone(),
                system_loopback: Some(AudioRouteLoopbackConfig {
                    target: AudioRouteLoopbackTarget::Endpoint {
                        device_id: monitor.id
                    },
                    gain: 1.0,
                    effects: Vec::new(),
                }),
                ..Default::default()
            })
            .is_err()
        );

        let host = cpal::host_from_id(cpal::HostId::PulseAudio).unwrap();
        let input = host
            .device_by_id(&cpal::DeviceId::new(cpal::HostId::PulseAudio, source))
            .unwrap();
        let peak = Arc::new(AtomicU32::new(0));
        let recorded_peak = Arc::clone(&peak);
        let recording = input
            .build_input_stream(
                cpal::StreamConfig {
                    channels: 2,
                    sample_rate: AUDIO_ROUTE_SAMPLE_RATE,
                    buffer_size: cpal::BufferSize::Fixed(AUDIO_ROUTE_SAMPLE_RATE / 100),
                },
                move |samples: &[f32], _| {
                    for sample in samples {
                        recorded_peak.fetch_max(sample.abs().to_bits(), Ordering::Relaxed);
                    }
                },
                |error| eprintln!("virtual microphone capture failed: {error}"),
                None,
            )
            .unwrap();
        recording.play().unwrap();
        audio.set_tts_enabled(true);
        let routes = audio
            .replace_audio_routes(vec![AudioRouteConfig {
                output_device_id: sink,
                tts_effects: Vec::new(),
                ..Default::default()
            }])
            .unwrap();
        let pcm: Vec<u8> = (0..AUDIO_ROUTE_SAMPLE_RATE * 2)
            .flat_map(|frame| {
                let phase =
                    frame as f32 * 440.0 * std::f32::consts::TAU / AUDIO_ROUTE_SAMPLE_RATE as f32;
                ((phase.sin() * 4096.0) as i16).to_le_bytes()
            })
            .collect();
        // Exercise speech arriving after an already-running route has been silent.
        thread::sleep(Duration::from_millis(100));
        let started = std::time::Instant::now();
        audio
            .tts_handle(AUDIO_ROUTE_SAMPLE_RATE)
            .play_pcm(&pcm)
            .unwrap();
        let deadline = started + Duration::from_secs(1);
        while f32::from_bits(peak.load(Ordering::Relaxed)) < 0.02
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        let received = f32::from_bits(peak.load(Ordering::Relaxed)) > 0.02;
        eprintln!("Virtual microphone speech onset: {:?}", started.elapsed());
        audio.replace_audio_routes(Vec::new()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while routes[0].status().state == AudioRouteState::Stopping
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(routes[0].status().state, AudioRouteState::Stopped);
        assert!(
            received,
            "TTS did not reach the virtual microphone within one second"
        );
        assert!(
            audio
                .resolve_route_output("xrtranslate_nonexistent_output")
                .is_err()
        );
    }
}

/// Read once per output buffer. Both queues continue draining, including the
/// muted branch, so switching cannot replay buffered original speech.
fn route_voice_selection(follow_tts: bool, tts_enabled: bool) -> (f32, f32) {
    if !follow_tts {
        (1.0, 1.0)
    } else if tts_enabled {
        (0.0, 1.0)
    } else {
        (1.0, 0.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_route_output_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    output_rate: u32,
    microphone: Option<Arc<AudioRouteSourceBuffer>>,
    system_loopback: Option<Arc<AudioRouteSourceBuffer>>,
    tts: Option<Arc<AudioRouteSourceBuffer>>,
    media: Vec<Arc<AudioRouteSourceBuffer>>,
    output_ceiling: f32,
    output_level: Arc<AtomicU32>,
    control: Arc<AudioRouteControl>,
) -> Result<Stream, AudioRouteError>
where
    T: Sample + cpal::SizedSample + cpal::FromSample<f32>,
{
    #[cfg(target_os = "linux")]
    let config = if device
        .id()
        .is_ok_and(|id| id.host() == cpal::HostId::PulseAudio)
    {
        // The server default can queue seconds of silence. A 10 ms callback
        // period keeps live microphone/TTS routes responsive (20 ms PA target).
        cpal::StreamConfig {
            buffer_size: cpal::BufferSize::Fixed((config.sample_rate / 100).max(1)),
            ..config
        }
    } else {
        config
    };
    let callback_control = Arc::clone(&control);
    let mut microphone_reader = RouteRateReader::default();
    let mut loopback_reader = RouteRateReader::default();
    let mut tts_reader = RouteRateReader::default();
    let mut media_readers = media
        .iter()
        .map(|_| RouteRateReader::default())
        .collect::<Vec<_>>();
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _: &cpal::OutputCallbackInfo| {
                if !control.is_active() {
                    output.fill(T::from_sample(0.0));
                    return;
                }
                let mut microphone_queue = microphone.as_ref().map(|source| source.queue.lock());
                let mut loopback_queue = system_loopback.as_ref().map(|source| source.queue.lock());
                let mut tts_queue = tts.as_ref().map(|source| source.queue.lock());
                let mut media_queues = media
                    .iter()
                    .map(|source| source.queue.lock())
                    .collect::<Vec<_>>();
                let (mic_enabled, tts_enabled) = route_voice_selection(
                    control.follow_tts,
                    control.tts_enabled.load(Ordering::Acquire),
                );
                let microphone_gain =
                    microphone.as_ref().map_or(0.0, |source| source.gain()) * mic_enabled;
                let loopback_gain = system_loopback.as_ref().map_or(0.0, |source| source.gain());
                let tts_gain = tts.as_ref().map_or(0.0, |source| source.gain()) * tts_enabled;
                let metering = control.studio_metering.load(Ordering::Relaxed);
                let mut energy = 0.0;
                let mut frames = 0;
                for frame in output.chunks_mut(channels) {
                    let microphone_sample = microphone_queue
                        .as_mut()
                        .map_or(0.0, |queue| microphone_reader.read(queue, output_rate));
                    let loopback_sample = loopback_queue
                        .as_mut()
                        .map_or(0.0, |queue| loopback_reader.read(queue, output_rate));
                    let tts_sample = tts_queue
                        .as_mut()
                        .map_or(0.0, |queue| tts_reader.read(queue, output_rate));
                    if let Some(tts) = &tts {
                        decrement_playback_tail(&tts.playback_tail_samples);
                    }
                    let media_sample: f32 = media_readers
                        .iter_mut()
                        .zip(&mut media_queues)
                        .map(|(reader, queue)| reader.read(queue, output_rate))
                        .sum();
                    let mixed = (media_sample
                        + microphone_sample * microphone_gain
                        + loopback_sample * loopback_gain
                        + tts_sample * tts_gain)
                        .clamp(-output_ceiling, output_ceiling);
                    if metering {
                        energy += mixed * mixed;
                        frames += 1;
                    }
                    for channel in frame {
                        *channel = T::from_sample(mixed);
                    }
                }
                if metering {
                    update_input_level_from_energy(energy, frames, &output_level);
                }
            },
            move |error| {
                callback_control.stream_error("route output", error);
            },
            None,
        )
        .map(|stream| {
            #[cfg(target_os = "android")]
            let stream = crate::android::AudioStream::Output(std::sync::Arc::new(stream));
            stream
        })
        .map_err(|error| {
            AudioRouteError::StreamStart(format!("cannot create output node: {error}"))
        })
}

fn build_preview_output_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    queue: Arc<Mutex<VecDeque<f32>>>,
) -> Result<Stream, String>
where
    T: cpal::Sample + cpal::SizedSample + cpal::FromSample<f32>,
{
    let error_callback = |error| log::error!("Voice preview output stream error: {error}");
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut pending = queue.lock();
                for frame in output.chunks_mut(channels) {
                    let sample = pending.pop_front().unwrap_or(0.0);
                    for channel in frame {
                        *channel = T::from_sample(sample);
                    }
                }
            },
            error_callback,
            None,
        )
        .map(|stream| {
            #[cfg(target_os = "android")]
            let stream = crate::android::AudioStream::Output(std::sync::Arc::new(stream));
            stream
        })
        .map_err(|error| format!("Cannot create voice preview output stream: {error}"))
}

fn decrement_playback_tail(remaining: &AtomicU64) {
    // Each stream owns one output callback, so a relaxed decrement is enough.
    // Avoid a compare/exchange on every silent frame.
    if remaining.load(Ordering::Relaxed) != 0 {
        remaining.fetch_sub(1, Ordering::Relaxed);
    }
}

fn resample_mono(
    samples: Vec<f32>,
    source_rate: u32,
    target_rate: u32,
) -> Result<Vec<f32>, String> {
    if source_rate == target_rate || samples.len() < 2 {
        return Ok(samples);
    }
    let expected =
        ((samples.len() as u64 * u64::from(target_rate)).div_ceil(u64::from(source_rate))) as usize;
    let mut resampler = Fft::<f32>::new(
        source_rate as usize,
        target_rate as usize,
        1024,
        1,
        FixedSync::Input,
    )
    .map_err(|error| format!("Cannot initialize TTS resampler: {error}"))?;
    let mut output = Vec::with_capacity(expected);
    let mut offset = 0;
    let mut trim_remaining = resampler.output_delay();
    while output.len() < expected {
        let required = resampler.input_frames_next();
        let valid = samples.len().saturating_sub(offset).min(required);
        let mut input = if valid == 0 {
            vec![0.0; required]
        } else {
            samples[offset..offset + valid].to_vec()
        };
        input.resize(required, 0.0);
        offset += valid;
        let input = InterleavedSlice::new(&input, 1, required)
            .map_err(|error| format!("Invalid TTS resampler input: {error}"))?;
        let capacity = resampler.output_frames_max();
        let mut chunk = vec![0.0; capacity];
        let mut output_adapter = InterleavedSlice::new_mut(&mut chunk, 1, capacity)
            .map_err(|error| format!("Invalid TTS resampler output: {error}"))?;
        let indexing = Indexing {
            partial_len: (valid < required).then_some(valid),
            ..Indexing::default()
        };
        let before = output.len();
        let (_, written) = resampler
            .process_into_buffer(&input, &mut output_adapter, Some(&indexing))
            .map_err(|error| format!("TTS resampling failed: {error}"))?;
        chunk.truncate(written);
        let trim = trim_remaining.min(chunk.len());
        chunk.drain(..trim);
        trim_remaining -= trim;
        chunk.truncate(expected - output.len());
        output.extend(chunk);
        if valid == 0 && output.len() == before {
            return Err("TTS resampler could not flush its delayed output".into());
        }
    }
    Ok(output)
}

#[cfg(windows)]
impl AudioSystem {
    /// List playback endpoints that can be captured with WASAPI loopback.
    pub fn available_loopback_devices(&self) -> Vec<InputDevice> {
        let Ok(enumerator) = DeviceEnumerator::new() else {
            return Vec::new();
        };
        let Ok(devices) = enumerator.get_device_collection(&Direction::Render) else {
            return Vec::new();
        };
        devices
            .into_iter()
            .filter_map(Result::ok)
            .filter_map(|device| {
                Some(InputDevice {
                    id: device.get_id().ok()?,
                    name: device.get_friendlyname().ok()?,
                })
            })
            .collect()
    }

    /// Read the Windows shared-mode format used by an output endpoint.
    pub fn loopback_config(&self, device_id: &str) -> Result<InputConfigInfo, String> {
        let enumerator = DeviceEnumerator::new()
            .map_err(|error| format!("Cannot enumerate playback devices: {error}"))?;
        let device = if device_id.is_empty() {
            enumerator
                .get_default_device(&Direction::Render)
                .map_err(|error| format!("No default playback device available: {error}"))?
        } else {
            enumerator
                .get_device(device_id)
                .map_err(|error| format!("Playback device is no longer available: {error}"))?
        };
        let format = device
            .get_device_format()
            .map_err(|error| format!("Cannot read playback format: {error}"))?;
        Ok(InputConfigInfo {
            sample_rate: format.get_samplespersec(),
            channels: format.get_nchannels(),
            sample_format: format
                .get_subformat()
                .map(|sample_type| sample_type.to_string())
                .unwrap_or_else(|_| "Unknown".into()),
        })
    }

    /// Capture the selected output endpoint through Windows WASAPI loopback.
    pub fn start_loopback_capture(
        &mut self,
        device_id: &str,
        output_tx: Sender<Vec<f32>>,
        level: Arc<AtomicU32>,
    ) -> Result<(), String> {
        self.start_loopback_target(
            AudioRouteLoopbackTarget::Endpoint {
                device_id: device_id.to_owned(),
            },
            Some(output_tx),
            level,
            "wasapi-loopback",
        )
    }

    pub fn start_application_loopback_capture(
        &mut self,
        process_id: u32,
        application_name: &str,
        output_tx: Sender<Vec<f32>>,
        level: Arc<AtomicU32>,
    ) -> Result<(), String> {
        self.start_loopback_target(
            AudioRouteLoopbackTarget::Application {
                process_id,
                application_name: application_name.to_owned(),
            },
            Some(output_tx),
            level,
            "wasapi-application-loopback",
        )
    }

    fn start_loopback_target(
        &mut self,
        target: AudioRouteLoopbackTarget,
        output_tx: Option<Sender<Vec<f32>>>,
        level: Arc<AtomicU32>,
        worker_name: &str,
    ) -> Result<(), String> {
        let stop_requested = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_requested);
        let failure = Arc::new(Mutex::new(None));
        let worker_failure = Arc::clone(&failure);
        let effects = Arc::clone(&self.loopback_effects);
        let input_meter = Arc::clone(&self.loopback_input_meter);
        let studio_metering = Arc::clone(&self.studio_metering);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(worker_name.into())
            .spawn(move || {
                if let Err(error) = run_loopback_capture(
                    &target,
                    output_tx,
                    level,
                    worker_stop,
                    &ready_tx,
                    16_000,
                    None,
                    Some(effects),
                    Some(input_meter),
                    studio_metering,
                    true,
                ) {
                    let issue = if message_is_endpoint_disconnect(&error) {
                        log::info!("WASAPI loopback endpoint disconnected: {error}");
                        CaptureIssue::Disconnected
                    } else {
                        log::error!("WASAPI loopback capture stopped: {error}");
                        CaptureIssue::Failed(error.clone())
                    };
                    *worker_failure.lock() = Some(issue);
                    let _ = ready_tx.send(Err(error));
                }
            })
            .map_err(|error| format!("Failed to start WASAPI loopback worker: {error}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => {
                self.add_active_capture(ActiveCapture::Loopback(LoopbackCapture {
                    stop_requested,
                    worker: Some(worker),
                    failure: Some(failure),
                }));
                Ok(())
            }
            Ok(Err(error)) => {
                stop_requested.store(true, Ordering::Release);
                reap_worker(worker);
                Err(error)
            }
            Err(_) => {
                stop_requested.store(true, Ordering::Release);
                reap_worker(worker);
                Err("Timed out while opening the WASAPI loopback device".into())
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl AudioSystem {
    pub fn available_loopback_devices(&self) -> Vec<InputDevice> {
        crate::audio_linux::available_devices().unwrap_or_else(|error| {
            log::debug!("Could not enumerate Linux playback monitors: {error}");
            Vec::new()
        })
    }

    pub fn loopback_config(&self, device_id: &str) -> Result<InputConfigInfo, String> {
        crate::audio_linux::device_config(device_id)?;
        Ok(InputConfigInfo {
            sample_rate: AUDIO_ROUTE_SAMPLE_RATE,
            channels: 2,
            sample_format: "Float32".into(),
        })
    }

    pub fn start_loopback_capture(
        &mut self,
        device_id: &str,
        output_tx: Sender<Vec<f32>>,
        level: Arc<AtomicU32>,
    ) -> Result<(), String> {
        self.start_linux_loopback_target(
            AudioRouteLoopbackTarget::Endpoint {
                device_id: device_id.to_owned(),
            },
            output_tx,
            level,
        )
    }

    pub fn start_application_loopback_capture(
        &mut self,
        process_id: u32,
        application_name: &str,
        output_tx: Sender<Vec<f32>>,
        level: Arc<AtomicU32>,
    ) -> Result<(), String> {
        self.start_linux_loopback_target(
            AudioRouteLoopbackTarget::Application {
                process_id,
                application_name: application_name.to_owned(),
            },
            output_tx,
            level,
        )
    }

    fn start_linux_loopback_target(
        &mut self,
        target: AudioRouteLoopbackTarget,
        output_tx: Sender<Vec<f32>>,
        level: Arc<AtomicU32>,
    ) -> Result<(), String> {
        let (raw_tx, raw_rx) = bounded::<Vec<f32>>(32);
        let processing = Self::spawn_processing_worker_with_level(
            raw_rx,
            AUDIO_ROUTE_SAMPLE_RATE,
            16_000,
            output_tx,
            Some(level),
            Arc::clone(&self.loopback_effects),
            Arc::clone(&self.loopback_input_meter),
            Arc::clone(&self.studio_metering),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )?;
        let stop_requested = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_requested);
        let failure = Arc::new(Mutex::new(None));
        let worker_failure = Arc::clone(&failure);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("pulse-loopback".into())
            .spawn(move || {
                if let Err(error) =
                    crate::audio_linux::run_capture(&target, worker_stop, &ready_tx, |samples| {
                        let _ = raw_tx.try_send(samples);
                    })
                {
                    let issue = if message_is_endpoint_disconnect(&error) {
                        log::info!("Linux audio capture endpoint disconnected: {error}");
                        CaptureIssue::Disconnected
                    } else {
                        log::error!("Linux audio capture stopped: {error}");
                        CaptureIssue::Failed(error.clone())
                    };
                    *worker_failure.lock() = Some(issue);
                    let _ = ready_tx.send(Err(error));
                }
            })
            .map_err(|error| format!("cannot start Linux audio capture worker: {error}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                self.add_active_capture(ActiveCapture::Loopback(LoopbackCapture {
                    stop_requested,
                    worker: Some(worker),
                    failure: Some(failure),
                }));
                reap_worker(processing);
                Ok(())
            }
            Ok(Err(error)) => {
                stop_requested.store(true, Ordering::Release);
                reap_worker(worker);
                reap_worker(processing);
                Err(error)
            }
            Err(_) => {
                stop_requested.store(true, Ordering::Release);
                reap_worker(worker);
                reap_worker(processing);
                Err("timed out while opening Linux audio capture".into())
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn start_route_loopback_capture(
    target: &AudioRouteLoopbackTarget,
    output_tx: Sender<Vec<f32>>,
    source: Arc<AudioRouteSourceBuffer>,
    control: Arc<AudioRouteControl>,
) -> Result<LoopbackCapture, AudioRouteError> {
    let target = target.clone();
    let stop_requested = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_requested);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("audio-route-pulse-loopback".into())
        .spawn(move || {
            if let Err(error) =
                crate::audio_linux::run_capture(&target, worker_stop, &ready_tx, |samples| {
                    if let Err(error) = output_tx.try_send(samples) {
                        source
                            .dropped_samples
                            .fetch_add(error.into_inner().len() as u64, Ordering::Relaxed);
                    }
                })
            {
                let _ = ready_tx.send(Err(error.clone()));
                if message_is_endpoint_disconnect(&error) {
                    control.disconnect(|| format!("Audio route Linux loopback disconnected: {error}"));
                } else {
                    control.fail(|| format!("Audio route Linux loopback stopped: {error}"));
                }
            }
        })
        .map_err(|error| {
            AudioRouteError::StreamStart(format!("cannot start Linux audio worker: {error}"))
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(LoopbackCapture {
            stop_requested,
            worker: Some(worker),
            failure: None,
        }),
        Ok(Err(error)) => {
            stop_requested.store(true, Ordering::Release);
            reap_worker(worker);
            Err(AudioRouteError::StreamStart(error))
        }
        Err(_) => {
            stop_requested.store(true, Ordering::Release);
            reap_worker(worker);
            Err(AudioRouteError::StreamStart(
                "timed out while opening Linux audio capture".into(),
            ))
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
impl AudioSystem {
    pub fn available_loopback_devices(&self) -> Vec<InputDevice> {
        Vec::new()
    }
    pub fn loopback_config(&self, _: &str) -> Result<InputConfigInfo, String> {
        Err("system audio capture is unavailable".into())
    }
    pub fn start_loopback_capture(
        &mut self,
        _: &str,
        _: Sender<Vec<f32>>,
        _: Arc<AtomicU32>,
    ) -> Result<(), String> {
        Err("system audio capture is unavailable".into())
    }
    pub fn start_application_loopback_capture(
        &mut self,
        _: u32,
        _: &str,
        _: Sender<Vec<f32>>,
        _: Arc<AtomicU32>,
    ) -> Result<(), String> {
        Err("application audio capture is unavailable".into())
    }
}

#[cfg(windows)]
fn enumerate_audio_applications() -> Result<Vec<AudioApplication>, String> {
    struct ComApartmentGuard;
    impl Drop for ComApartmentGuard {
        fn drop(&mut self) {
            deinitialize();
        }
    }
    let _apartment = match initialize_mta().ok() {
        Ok(()) => Some(ComApartmentGuard),
        Err(err)
            if err.code().0 == 0x80010106u32 as i32
                || err.to_string().contains("0x80010106")
                || err.to_string().contains("RPC_E_CHANGED_MODE") =>
        {
            // COM is already initialized on this thread (e.g. STA on GUI thread).
            // Proceed without deinitializing the caller's apartment on drop.
            None
        }
        Err(error) => return Err(format!("Cannot initialize WASAPI: {error}")),
    };
    let enumerator = DeviceEnumerator::new()
        .map_err(|error| format!("Cannot enumerate playback devices: {error}"))?;
    let endpoints = enumerator
        .get_device_collection(&Direction::Render)
        .map_err(|error| format!("Cannot enumerate render endpoints: {error}"))?;
    let mut applications = BTreeMap::<String, AudioApplication>::new();
    for endpoint in &endpoints {
        let Ok(endpoint) = endpoint else { continue };
        let Ok(manager) = endpoint.get_iaudiosessionmanager() else {
            continue;
        };
        let Ok(sessions) = manager.get_audiosessionenumerator() else {
            continue;
        };
        let Ok(count) = sessions.get_count() else {
            continue;
        };
        for index in 0..count {
            let Ok(session) = sessions.get_session(index) else {
                continue;
            };
            let Ok(process_id) = session.get_process_id() else {
                continue;
            };
            if process_id == 0 {
                continue;
            }
            let Some(path) = process_executable_path(process_id) else {
                continue;
            };
            let id = path.to_lowercase();
            let name = std::path::Path::new(&path)
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or("Audio application")
                .to_owned();
            let active = session
                .get_state()
                .is_ok_and(|state| state == SessionState::Active);
            let candidate = AudioApplication {
                id: id.clone(),
                name,
                process_id,
                active,
            };
            match applications.get_mut(&id) {
                Some(current) if !current.active && candidate.active => *current = candidate,
                None => {
                    applications.insert(id, candidate);
                }
                _ => {}
            }
        }
    }
    let mut applications = applications.into_values().collect::<Vec<_>>();
    applications.sort_by(|left, right| {
        right
            .active
            .cmp(&left.active)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(applications)
}

#[cfg(windows)]
fn process_executable_path(process_id: u32) -> Option<String> {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    use windows::core::PWSTR;

    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()? };
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    result.ok()?;
    String::from_utf16(&buffer[..length as usize]).ok()
}

#[cfg(windows)]
fn run_loopback_capture(
    target: &AudioRouteLoopbackTarget,
    output_tx: Option<Sender<Vec<f32>>>,
    level: Arc<AtomicU32>,
    stop_requested: Arc<AtomicBool>,
    ready_tx: &std::sync::mpsc::SyncSender<Result<(), String>>,
    target_rate: u32,
    dropped_samples: Option<Arc<AtomicU64>>,
    effects: Option<Arc<Mutex<Vec<SourceEffect>>>>,
    input_meter: Option<Arc<InputPeakMeter>>,
    studio_metering: Arc<AtomicBool>,
    emit_idle_silence_tail: bool,
) -> Result<(), String> {
    const LOOPBACK_CHUNK_FRAMES: usize = 960; // 20 ms at 48 kHz
    const LOOPBACK_CHUNK_DURATION: Duration = Duration::from_millis(20);
    // Windows WASAPI loopback stops delivering packets when all render streams
    // pause or stop. Feed 3.0 s of real-time silence so Silero VAD can finalize
    // active speech and emit `StreamEnded` before returning to zero-CPU sleep.
    const LOOPBACK_IDLE_SILENCE_CHUNKS: usize = 150;

    if let Err(err) = initialize_mta().ok() {
        if err.code().0 != 0x80010106u32 as i32
            && !err.to_string().contains("0x80010106")
            && !err.to_string().contains("RPC_E_CHANGED_MODE")
        {
            return Err(format!("Cannot initialize WASAPI: {err}"));
        }
    }
    let (mut client, name) = open_loopback_client(target)?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, 48_000, 2, None);
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 200_000,
    };
    client
        .initialize_client(&format, &Direction::Capture, &mode)
        .map_err(|error| format!("Cannot initialize WASAPI loopback capture: {error}"))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|error| format!("Cannot create WASAPI loopback event: {error}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|error| format!("Cannot create WASAPI capture client: {error}"))?;
    let raw_tx = match output_tx {
        Some(output_tx) if target_rate == AUDIO_ROUTE_SAMPLE_RATE => Some(output_tx),
        Some(output_tx) => {
            let (raw_tx, raw_rx) = bounded::<Vec<f32>>(32);
            AudioSystem::spawn_processing_worker_with_level(
                raw_rx,
                AUDIO_ROUTE_SAMPLE_RATE,
                target_rate,
                output_tx,
                Some(Arc::clone(&level)),
                effects.unwrap_or_else(|| Arc::new(Mutex::new(default_source_effects()))),
                input_meter.unwrap_or_else(|| Arc::new(InputPeakMeter::default())),
                studio_metering,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
            )?;
            Some(raw_tx)
        }
        None => None,
    };
    client
        .start_stream()
        .map_err(|error| format!("Cannot start WASAPI loopback capture: {error}"))?;
    log::info!("Started WASAPI loopback capture on '{name}'");
    let _ = ready_tx.send(Ok(()));

    let bytes_per_frame = format.get_blockalign() as usize;
    let mut pending = VecDeque::new();
    let mut last_audio_received = std::time::Instant::now();
    let mut last_waiting_log = std::time::Instant::now();
    let mut silence_chunks_remaining = 0usize;
    let mut silence_clock = std::time::Instant::now();
    while !stop_requested.load(Ordering::Acquire) {
        let pending_before_read = pending.len();
        capture
            .read_from_device_to_deque(&mut pending)
            .map_err(|error| format!("WASAPI loopback read failed: {error}"))?;
        let received_audio = pending.len() > pending_before_read;
        if received_audio {
            let now = std::time::Instant::now();
            last_audio_received = now;
            if emit_idle_silence_tail {
                silence_chunks_remaining = LOOPBACK_IDLE_SILENCE_CHUNKS;
                silence_clock = now;
            }
        } else if last_audio_received.elapsed() >= Duration::from_secs(3)
            && last_waiting_log.elapsed() >= Duration::from_secs(3)
        {
            log::debug!("WASAPI loopback is waiting for audio on '{name}'");
            last_waiting_log = std::time::Instant::now();
        }
        while pending.len() >= bytes_per_frame * LOOPBACK_CHUNK_FRAMES {
            let samples = take_loopback_mono(&mut pending, LOOPBACK_CHUNK_FRAMES);
            if let Some(raw_tx) = &raw_tx {
                if let Err(error) = raw_tx.try_send(samples)
                    && let Some(dropped_samples) = &dropped_samples
                {
                    dropped_samples.fetch_add(error.into_inner().len() as u64, Ordering::Relaxed);
                }
            }
        }
        if !received_audio && emit_idle_silence_tail && silence_chunks_remaining > 0 {
            let due_chunks =
                (silence_clock.elapsed().as_millis() / LOOPBACK_CHUNK_DURATION.as_millis()) as usize;
            if due_chunks > 0 {
                let mut remaining_due = due_chunks.min(4).min(silence_chunks_remaining);
                silence_clock += LOOPBACK_CHUNK_DURATION * (due_chunks as u32);
                if !pending.is_empty() && remaining_due > 0 {
                    let remainder = pending.len() % bytes_per_frame;
                    if remainder != 0 {
                        pending.truncate(pending.len() - remainder);
                    }
                    if !pending.is_empty() {
                        pending.resize(bytes_per_frame * LOOPBACK_CHUNK_FRAMES, 0);
                        let samples = take_loopback_mono(&mut pending, LOOPBACK_CHUNK_FRAMES);
                        if let Some(raw_tx) = &raw_tx {
                            let _ = raw_tx.try_send(samples);
                        }
                        silence_chunks_remaining -= 1;
                        remaining_due -= 1;
                    }
                }
                for _ in 0..remaining_due {
                    if let Some(raw_tx) = &raw_tx {
                        if raw_tx.try_send(vec![0.0f32; LOOPBACK_CHUNK_FRAMES]).is_ok() {
                            silence_chunks_remaining -= 1;
                        } else {
                            break;
                        }
                    } else {
                        silence_chunks_remaining -= 1;
                    }
                }
            }
        }
        // Keep route stop/apply responsive. `wait_for_event` takes
        // milliseconds; the former 100_000 value could strand a worker for
        // roughly 100 seconds after a route change.
        let wait_ms = if silence_chunks_remaining > 0 { 20 } else { 100 };
        let _ = event.wait_for_event(wait_ms);
    }
    let _ = client.stop_stream();
    Ok(())
}

fn update_input_level(samples: &[f32], level: &AtomicU32) {
    if samples.is_empty() {
        return;
    }

    update_input_level_from_energy(
        samples.iter().map(|sample| sample * sample).sum(),
        samples.len(),
        level,
    );
}

fn update_input_level_from_energy(sum: f32, sample_count: usize, level: &AtomicU32) {
    if sample_count == 0 {
        return;
    }
    if sum == 0.0 {
        level.store(0.0f32.to_bits(), Ordering::Relaxed);
        return;
    }
    let rms = (sum / sample_count as f32).sqrt().clamp(0.0, 1.0);
    let previous = f32::from_bits(level.load(Ordering::Relaxed));
    // A quick rise and gentle fall makes speech activity readable without the
    // meter flickering at the audio callback rate.
    let smoothed = if rms > previous {
        previous * 0.35 + rms * 0.65
    } else {
        previous * 0.8 + rms * 0.2
    };
    level.store(smoothed.to_bits(), Ordering::Relaxed);
}

#[cfg(windows)]
fn open_loopback_client(
    target: &AudioRouteLoopbackTarget,
) -> Result<(AudioClient, String), String> {
    if let AudioRouteLoopbackTarget::Application {
        process_id,
        application_name,
    } = target
    {
        if *process_id == 0 {
            return Err("The selected application's audio session is no longer available".into());
        }
        let client = AudioClient::new_application_loopback_client(*process_id, true)
            .map_err(|error| format!("Cannot capture audio from {application_name}: {error}"))?;
        return Ok((client, format!("{application_name} (process {process_id})")));
    }
    let AudioRouteLoopbackTarget::Endpoint { device_id } = target else {
        unreachable!();
    };
    // Endpoint IDs can briefly remain enumerable while Windows is re-registering a
    // USB, Bluetooth, VR, or virtual-audio device.  In that window Activate can
    // return ERROR_FILE_NOT_FOUND (0x80070002).  Re-resolve the endpoint before
    // each attempt so the default selection also follows an endpoint change.
    const MAX_ATTEMPTS: u8 = 3;
    let target = if device_id.is_empty() {
        "the default playback device"
    } else {
        "the selected playback device"
    };
    let mut last_error = None;

    for attempt in 1..=MAX_ATTEMPTS {
        let result = (|| -> Result<(AudioClient, String), String> {
            let enumerator = DeviceEnumerator::new()
                .map_err(|error| format!("Cannot enumerate playback devices: {error}"))?;
            let device = if device_id.is_empty() {
                enumerator
                    .get_default_device(&Direction::Render)
                    .map_err(|error| format!("No default playback device available: {error}"))?
            } else {
                enumerator
                    .get_device(device_id)
                    .map_err(|error| format!("Playback device is no longer available: {error}"))?
            };
            let name = device
                .get_friendlyname()
                .unwrap_or_else(|_| "selected playback device".into());
            let client = device
                .get_iaudioclient()
                .map_err(|error| format!("Cannot open WASAPI loopback device: {error}"))?;
            Ok((client, name))
        })();

        match result {
            Ok(client) => return Ok(client),
            Err(error) => {
                last_error = Some(error);
                if attempt < MAX_ATTEMPTS {
                    log::warn!(
                        "WASAPI loopback activation failed for {target} (attempt {attempt}/{MAX_ATTEMPTS}); retrying"
                    );
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }

    Err(format!(
        "Cannot open WASAPI loopback device after {MAX_ATTEMPTS} attempts ({target}): {}",
        last_error.unwrap_or_else(|| "unknown error".into())
    ))
}

#[cfg(windows)]
fn take_loopback_mono(pending: &mut VecDeque<u8>, frames: usize) -> Vec<f32> {
    let mut mono = Vec::with_capacity(frames);
    for _ in 0..frames {
        let left = f32::from_le_bytes([
            pending.pop_front().unwrap_or_default(),
            pending.pop_front().unwrap_or_default(),
            pending.pop_front().unwrap_or_default(),
            pending.pop_front().unwrap_or_default(),
        ]);
        let right = f32::from_le_bytes([
            pending.pop_front().unwrap_or_default(),
            pending.pop_front().unwrap_or_default(),
            pending.pop_front().unwrap_or_default(),
            pending.pop_front().unwrap_or_default(),
        ]);
        mono.push((left + right) * 0.5);
    }
    mono
}
