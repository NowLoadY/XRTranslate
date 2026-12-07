//! PC-side microphone and system-audio loopback enumeration and 16 kHz PCM capture for XR clients.

use std::{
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

impl HostAudioStreamHandle {
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn start(device_id: &str, sender: mpsc::Sender<Vec<u8>>) -> Result<Self, String> {
        let trimmed = device_id.trim();
        let (is_loopback, selector) = if let Some(rest) = trimmed.strip_prefix(PREFIX_MIC) {
            (false, rest.to_owned())
        } else if let Some(rest) = trimmed.strip_prefix(PREFIX_LOOPBACK) {
            (true, rest.to_owned())
        } else {
            return Err(format!("Unsupported PC audio device id: {trimmed}"));
        };

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let id_copy = trimmed.to_owned();

        let worker = thread::Builder::new()
            .name("xrt-pc-host-audio".into())
            .spawn(move || {
                run_capture_thread(is_loopback, &selector, sender, worker_stop, ready_tx);
            })
            .map_err(|e| format!("Cannot spawn PC audio thread: {e}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {
                info!(device_id = %id_copy, "PC host audio stream started for XR client");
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

    let mut resampler = LinearMonoResampler::new(in_rate, TARGET_SAMPLE_RATE, sender, Arc::clone(&stop));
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

struct LinearMonoResampler {
    step: f64,
    pos: f64,
    prev_sample: f32,
    has_prev: bool,
    pcm_bytes: Vec<u8>,
    sender: mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
}

impl LinearMonoResampler {
    fn new(
        in_rate: u32,
        out_rate: u32,
        sender: mpsc::Sender<Vec<u8>>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            step: f64::from(in_rate) / f64::from(out_rate),
            pos: 0.0,
            prev_sample: 0.0,
            has_prev: false,
            pcm_bytes: Vec::with_capacity(PCM_FRAME_SAMPLES * 2),
            sender,
            stop,
        }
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
        for frame in data.chunks_exact(channels) {
            let mut sum = 0.0f32;
            for &ch in frame {
                sum += to_f32(ch);
            }
            let cur = (sum / channels as f32).clamp(-1.0, 1.0);
            if !self.has_prev {
                self.prev_sample = cur;
                self.has_prev = true;
                self.pos = 0.0;
            }
            while self.pos <= 1.0 {
                let frac = self.pos as f32;
                let interp = self.prev_sample + (cur - self.prev_sample) * frac;
                let s16 = (interp.clamp(-1.0, 1.0) * 32767.0) as i16;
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
                self.pos += self.step;
            }
            self.pos -= 1.0;
            self.prev_sample = cur;
        }
    }
}
