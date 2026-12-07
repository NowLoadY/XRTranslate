//! PC-side microphone and system-audio loopback enumeration and 16 kHz PCM capture for XR clients.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use cpal::{
    SampleFormat, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use tokio::sync::mpsc;
use tracing::{info, warn};
use xrtranslate_engine::audio::StreamingResampler;
use xrtranslate_protocol::{RemoteAudioDeviceWire, RemoteAudioDevicesResponse};

const TARGET_SAMPLE_RATE: u32 = 16_000;
const PCM_FRAME_SAMPLES: usize = 1024; // 64 ms at 16 kHz mono S16LE (2048 bytes)

const PREFIX_MIC: &str = "pc_mic:";
const PREFIX_LOOPBACK: &str = "pc_loopback:";

fn clean_device_name(device: &cpal::Device, fallback: &str) -> String {
    device
        .description()
        .ok()
        .map(|d| d.name().trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

/// Enumerates PC microphones and WASAPI loopback output endpoints available for remote XR selection.
pub fn list_host_audio_devices() -> RemoteAudioDevicesResponse {
    let host = cpal::default_host();
    let mut devices = Vec::new();

    let default_in_name = host
        .default_input_device()
        .map(|d| clean_device_name(&d, "默认麦克风"));
    if let Some(ref def_name) = default_in_name {
        devices.push(RemoteAudioDeviceWire {
            id: format!("{PREFIX_MIC}default"),
            name: format!("PC 默认麦克风 · {def_name}"),
            kind: "pc_microphone".to_owned(),
            is_default: true,
        });
    }

    if let Ok(inputs) = host.input_devices() {
        let mut seen = std::collections::HashSet::new();
        for dev in inputs {
            let name = clean_device_name(&dev, "PC 麦克风");
            if default_in_name.as_deref() == Some(name.as_str()) {
                continue;
            }
            if seen.insert(name.clone()) {
                devices.push(RemoteAudioDeviceWire {
                    id: format!("{PREFIX_MIC}{name}"),
                    name: format!("PC 麦克风 · {name}"),
                    kind: "pc_microphone".to_owned(),
                    is_default: false,
                });
            }
        }
    }

    let default_out_name = host
        .default_output_device()
        .map(|d| clean_device_name(&d, "默认扬声器"));
    if let Some(ref out_name) = default_out_name {
        devices.push(RemoteAudioDeviceWire {
            id: format!("{PREFIX_LOOPBACK}default"),
            name: format!("PC 系统声音 · {out_name}"),
            kind: "pc_loopback".to_owned(),
            is_default: true,
        });
    }

    RemoteAudioDevicesResponse { devices }
}

/// Owns a background PC audio capture thread feeding 16 kHz mono S16LE 2048-byte frames to a session.
pub struct HostAudioStreamHandle {
    device_id: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

const DEFAULT_MIC_GATE_THRESHOLD_DB: f32 = -45.0;

#[derive(Clone, Copy, Debug)]
struct HostMicProcessingConfig {
    gate_threshold_db: Option<f32>,
    gain_linear: f32,
}

impl Default for HostMicProcessingConfig {
    fn default() -> Self {
        Self {
            gate_threshold_db: Some(DEFAULT_MIC_GATE_THRESHOLD_DB),
            gain_linear: 1.0,
        }
    }
}

/// Reads the user's Audio Studio `microphone-gate` (`threshold_db`) and `gain-mic-asr` (`gain_db`)
/// from `runtime/audio_studio.json` so remote XR sessions using a PC microphone inherit the exact
/// same entry NoiseGate and gain as the PC desktop client.
fn load_host_mic_processing_config(runtime_root: &Path) -> HostMicProcessingConfig {
    let mut cfg = HostMicProcessingConfig::default();
    let path = runtime_root.join("audio_studio.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return cfg;
    };
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return cfg;
    };
    let Some(nodes) = root
        .get("settings")
        .and_then(|s| s.get("graph"))
        .and_then(|g| g.get("nodes"))
        .and_then(|n| n.as_array())
    else {
        return cfg;
    };
    for node in nodes {
        let id = node.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let bypassed = node.get("bypassed").and_then(|v| v.as_bool()).unwrap_or(false);
        let processor = node.get("processor");
        if id == "microphone-gate" {
            if bypassed {
                cfg.gate_threshold_db = None;
            } else if let Some(db) = processor
                .and_then(|p| p.get("threshold_db"))
                .and_then(|v| v.as_f64())
            {
                cfg.gate_threshold_db = Some((db as f32).clamp(-80.0, 0.0));
            }
        } else if id == "gain-mic-asr" && !bypassed {
            if let Some(db) = processor
                .and_then(|p| p.get("gain_db"))
                .and_then(|v| v.as_f64())
            {
                cfg.gain_linear = 10.0_f32.powf((db as f32).clamp(-24.0, 24.0) / 20.0);
            }
        }
    }
    cfg
}

/// Identical peak-envelope NoiseGate used by the PC desktop client (`audio_processing.rs`):
/// attenuates room/fan/USB floor below `threshold_db` (default `-45 dBFS`) to pure silence
/// while preserving speech timing with 2 ms attack, 350 ms hold, and 80 ms release.
struct HostNoiseGate {
    threshold: f32,
    hold_frames: u32,
    remaining: u32,
    gain: f32,
    attack_step: f32,
    release_step: f32,
}

impl HostNoiseGate {
    fn new(threshold_db: f32, sample_rate: u32) -> Self {
        let rate = sample_rate.max(1) as f32;
        Self {
            threshold: 10.0_f32.powf(threshold_db.clamp(-80.0, 0.0) / 20.0),
            hold_frames: (rate * 0.35).round() as u32,
            remaining: 0,
            gain: 0.0,
            attack_step: 1.0 / (rate * 0.002).max(1.0),
            release_step: 1.0 / (rate * 0.08).max(1.0),
        }
    }

    fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            if !sample.is_finite() {
                *sample = 0.0;
            }
            if sample.abs() > self.threshold {
                self.remaining = self.hold_frames;
            } else {
                self.remaining = self.remaining.saturating_sub(1);
            }
            self.gain = if self.remaining > 0 {
                (self.gain + self.attack_step).min(1.0)
            } else {
                (self.gain - self.release_step).max(0.0)
            };
            *sample *= self.gain;
        }
    }
}

impl HostAudioStreamHandle {
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn start(
        device_id: &str,
        runtime_root: &Path,
        sender: mpsc::Sender<Vec<u8>>,
    ) -> Result<Self, String> {
        let trimmed = device_id.trim();
        let (is_loopback, selector) = if let Some(rest) = trimmed.strip_prefix(PREFIX_MIC) {
            (false, rest.to_owned())
        } else if let Some(rest) = trimmed.strip_prefix(PREFIX_LOOPBACK) {
            (true, rest.to_owned())
        } else {
            return Err(format!("Unsupported PC audio device id: {trimmed}"));
        };
        let mic_processing = if is_loopback {
            HostMicProcessingConfig {
                gate_threshold_db: None,
                gain_linear: 1.0,
            }
        } else {
            load_host_mic_processing_config(runtime_root)
        };

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let id_copy = trimmed.to_owned();

        let worker = thread::Builder::new()
            .name("xrt-pc-host-audio".into())
            .spawn(move || {
                run_capture_thread(
                    is_loopback,
                    &selector,
                    mic_processing,
                    sender,
                    worker_stop,
                    ready_tx,
                );
            })
            .map_err(|e| format!("Cannot spawn PC audio thread: {e}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {
                info!(
                    device_id = %id_copy,
                    gate_db = ?mic_processing.gate_threshold_db,
                    gain = mic_processing.gain_linear,
                    "PC host audio stream started for XR client"
                );
                Ok(Self {
                    device_id: id_copy,
                    stop,
                    worker: Some(worker),
                })
            }
            Ok(Err(err)) => {
                stop.store(true, Ordering::Release);
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                Err("Timed out opening PC audio device".into())
            }
        }
    }
}

impl Drop for HostAudioStreamHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn resolve_cpal_device(
    host: &cpal::Host,
    is_loopback: bool,
    selector: &str,
) -> Result<(cpal::Device, cpal::SupportedStreamConfig), String> {
    if is_loopback {
        let device = if selector == "default" || selector.is_empty() {
            host.default_output_device()
                .ok_or_else(|| "PC has no default audio output device".to_owned())?
        } else {
            host.output_devices()
                .map_err(|e| e.to_string())?
                .find(|d| clean_device_name(d, "") == selector)
                .or_else(|| host.default_output_device())
                .ok_or_else(|| format!("PC output device not found: {selector}"))?
        };
        let cfg = device
            .default_output_config()
            .map_err(|e| format!("Cannot query PC loopback format: {e}"))?;
        Ok((device, cfg))
    } else {
        let device = if selector == "default" || selector.is_empty() {
            host.default_input_device()
                .ok_or_else(|| "PC has no default microphone".to_owned())?
        } else {
            host.input_devices()
                .map_err(|e| e.to_string())?
                .find(|d| clean_device_name(d, "") == selector)
                .or_else(|| host.default_input_device())
                .ok_or_else(|| format!("PC microphone not found: {selector}"))?
        };
        let cfg = device
            .default_input_config()
            .map_err(|e| format!("Cannot query PC microphone format: {e}"))?;
        Ok((device, cfg))
    }
}

fn run_capture_thread(
    is_loopback: bool,
    selector: &str,
    mic_processing: HostMicProcessingConfig,
    sender: mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    let host = cpal::default_host();
    let (device, supported) = match resolve_cpal_device(&host, is_loopback, selector) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let in_rate = config.sample_rate.max(8_000);
    let channels = usize::from(config.channels.max(1));

    let mut resampler = match AntiAliasedMonoResampler::new(
        in_rate,
        TARGET_SAMPLE_RATE,
        mic_processing,
        sender,
        Arc::clone(&stop),
    ) {
        Ok(r) => r,
        Err(err) => {
            let _ = ready_tx.send(Err(format!("Cannot initialize PC audio resampler: {err}")));
            return;
        }
    };
    let err_fn = |err| warn!(?err, "PC host audio stream warning");

    let stream_res = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _| resampler.push_interleaved(data, channels, |s| s),
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _| {
                resampler.push_interleaved(data, channels, |s| f32::from(s) / 32768.0)
            },
            err_fn,
            None,
        ),
        SampleFormat::U16 => device.build_input_stream(
            config,
            move |data: &[u16], _| {
                resampler.push_interleaved(data, channels, |s| (f32::from(s) - 32768.0) / 32768.0)
            },
            err_fn,
            None,
        ),
        SampleFormat::I32 => device.build_input_stream(
            config,
            move |data: &[i32], _| {
                resampler.push_interleaved(data, channels, |s| (s as f64 / 2147483648.0) as f32)
            },
            err_fn,
            None,
        ),
        other => {
            let _ = ready_tx.send(Err(format!("Unsupported PC audio sample format: {other:?}")));
            return;
        }
    };

    let stream = match stream_res {
        Ok(s) => s,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("Cannot open PC audio input stream: {e}")));
            return;
        }
    };

    if let Err(e) = stream.play() {
        let _ = ready_tx.send(Err(format!("Cannot start PC audio stream: {e}")));
        return;
    }

    let _ = ready_tx.send(Ok(()));

    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(40));
    }
}

/// Proper FFT anti-aliased mono resampler (48/44.1 kHz -> 16 kHz) with an 80 Hz DC/rumble
/// high-pass filter so high-frequency USB hiss, fan whine, and desk thumps never alias into
/// Silero VAD's 0–8 kHz speech band.
struct AntiAliasedMonoResampler {
    resampler: StreamingResampler,
    noise_gate: Option<HostNoiseGate>,
    gain_linear: f32,
    hp_prev_in: f32,
    hp_prev_out: f32,
    mono_scratch: Vec<f32>,
    pcm_bytes: Vec<u8>,
    sender: mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
}

impl AntiAliasedMonoResampler {
    /// 1st-order high-pass coefficient for ~80 Hz cutoff at 16 kHz (`alpha = 1 / (1 + 2*pi*80/16000)`).
    const HP_ALPHA: f32 = 0.9695;

    fn new(
        in_rate: u32,
        out_rate: u32,
        mic_processing: HostMicProcessingConfig,
        sender: mpsc::Sender<Vec<u8>>,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        Ok(Self {
            resampler: StreamingResampler::new(in_rate, out_rate, 1)?,
            noise_gate: mic_processing
                .gate_threshold_db
                .map(|db| HostNoiseGate::new(db, in_rate)),
            gain_linear: mic_processing.gain_linear,
            hp_prev_in: 0.0,
            hp_prev_out: 0.0,
            mono_scratch: Vec::with_capacity(2048),
            pcm_bytes: Vec::with_capacity(PCM_FRAME_SAMPLES * 2),
            sender,
            stop,
        })
    }

    fn push_interleaved<T: Copy>(
        &mut self,
        data: &[T],
        channels: usize,
        to_f32: impl Fn(T) -> f32,
    ) {
        if self.stop.load(Ordering::Relaxed) || data.is_empty() || channels == 0 {
            return;
        }
        self.mono_scratch.clear();
        let inv_ch = 1.0 / channels as f32;
        for frame in data.chunks_exact(channels) {
            let mut sum = 0.0f32;
            for &ch in frame {
                sum += to_f32(ch);
            }
            self.mono_scratch.push((sum * inv_ch).clamp(-1.0, 1.0));
        }
        if let Some(gate) = &mut self.noise_gate {
            gate.process(&mut self.mono_scratch);
        }
        if (self.gain_linear - 1.0).abs() > 1e-4 {
            for sample in &mut self.mono_scratch {
                *sample = (*sample * self.gain_linear).clamp(-1.0, 1.0);
            }
        }
        let Ok(resampled) = self.resampler.push(&self.mono_scratch) else {
            return;
        };
        for sample in resampled {
            let filtered = Self::HP_ALPHA * (self.hp_prev_out + sample - self.hp_prev_in);
            self.hp_prev_in = sample;
            self.hp_prev_out = filtered;
            let s16 = (filtered.clamp(-1.0, 1.0) * 32767.0) as i16;
            self.pcm_bytes.extend_from_slice(&s16.to_le_bytes());
            if self.pcm_bytes.len() == PCM_FRAME_SAMPLES * 2 {
                let chunk = std::mem::replace(
                    &mut self.pcm_bytes,
                    Vec::with_capacity(PCM_FRAME_SAMPLES * 2),
                );
                if self.sender.try_send(chunk).is_err() && self.sender.is_closed() {
                    self.stop.store(true, Ordering::Release);
                    return;
                }
            }
        }
    }
}
