//! Local audio playback without an optional video runtime. Decode off the UI
//! thread, keep at most two seconds queued, and never lock or do I/O in the
//! real-time audio callback.
use super::{PlaybackStatus, source};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::Mutex;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

const FADE_CANCEL_SENTINEL: u64 = u64::MAX;

struct SharedState {
    generation: AtomicU64,
    rate: AtomicU32,
    channels: AtomicUsize,
    duration_ms: AtomicI64,
    position_bits: AtomicU64,
    queued_frames: AtomicUsize,
    playing: AtomicBool,
    eof: AtomicBool,
    drained: AtomicBool,
    volume_bits: AtomicU32,
    muted: AtomicBool,
    fade_request_us: AtomicU64,
    enabled: Mutex<Vec<bool>>,
    error: Mutex<Option<String>>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(0),
            rate: AtomicU32::new(0),
            channels: AtomicUsize::new(0),
            duration_ms: AtomicI64::new(0),
            position_bits: AtomicU64::new(0.0_f64.to_bits()),
            queued_frames: AtomicUsize::new(0),
            playing: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            drained: AtomicBool::new(true),
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
            muted: AtomicBool::new(false),
            fade_request_us: AtomicU64::new(0),
            enabled: Mutex::new(Vec::new()),
            error: Mutex::new(None),
        }
    }
}

impl SharedState {
    fn position(&self) -> f64 {
        f64::from_bits(self.position_bits.load(Ordering::Acquire))
    }

    fn set_position(&self, frames: f64) {
        self.position_bits
            .store(frames.to_bits(), Ordering::Release);
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Acquire))
    }

    fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    fn set_error(&self, message: String) {
        *self.error.lock() = Some(message);
    }
}

struct PlaybackCursor {
    frames: VecDeque<[f32; 2]>,
    prev: [f32; 2],
    generation: u64,
    position: f64,
    phase: f64,
    fade: Option<(f64, f64)>,
}

impl Default for PlaybackCursor {
    fn default() -> Self {
        Self {
            frames: VecDeque::with_capacity(96_000),
            prev: [0.0; 2],
            generation: 0,
            position: 0.0,
            phase: 0.0,
            fade: None,
        }
    }
}

impl PlaybackCursor {
    fn sync(&mut self, shared: &SharedState, chunk_rx: &Receiver<(u64, Vec<[f32; 2]>)>) {
        let generation = shared.generation.load(Ordering::Acquire);
        if generation != self.generation {
            self.frames.clear();
            self.prev = [0.0; 2];
            self.generation = generation;
            self.position = shared.position();
            self.phase = 0.0;
            self.fade = None;
        }
        match shared.fade_request_us.swap(0, Ordering::AcqRel) {
            0 => {}
            FADE_CANCEL_SENTINEL => self.fade = None,
            us => {
                let seconds = us as f64 / 1_000_000.0;
                self.fade = Some((seconds, seconds));
            }
        }
        while let Ok((chunk_gen, chunk)) = chunk_rx.try_recv() {
            if chunk_gen == self.generation {
                self.frames.extend(chunk);
            }
        }
    }

    fn next_frame(&mut self, shared: &SharedState, output_rate: f64) -> [f32; 2] {
        if !shared.playing.load(Ordering::Acquire) {
            return [0.0; 2];
        }
        let envelope = if let Some((remaining, total)) = &mut self.fade {
            let phase = (*remaining / *total).clamp(0.0, 1.0);
            *remaining -= 1.0 / output_rate;
            if *remaining <= 0.0 {
                shared.playing.store(false, Ordering::Release);
                shared.eof.store(true, Ordering::Release);
                shared.drained.store(true, Ordering::Release);
                self.frames.clear();
                self.prev = [0.0; 2];
                return [0.0; 2];
            }
            (phase * phase * (3.0 - 2.0 * phase)) as f32
        } else {
            1.0
        };
        // A short decode underrun must not extrapolate past the next source frame.
        while self.phase >= 1.0 && !self.frames.is_empty() {
            if let Some(popped) = self.frames.pop_front() {
                self.prev = popped;
            }
            self.position += 1.0;
            self.phase -= 1.0;
        }
        let Some(p1) = self.frames.front().copied() else {
            if shared.eof.load(Ordering::Acquire) {
                shared.playing.store(false, Ordering::Release);
                shared.drained.store(true, Ordering::Release);
            }
            return [0.0; 2];
        };
        let p0 = self.prev;
        let p2 = self.frames.get(1).copied().unwrap_or(p1);
        let p3 = self.frames.get(2).copied().unwrap_or(p2);
        let gain = if shared.muted.load(Ordering::Acquire) {
            0.0
        } else {
            shared.volume() * envelope
        };
        let t = self.phase as f32;
        let frame = std::array::from_fn(|i| {
            (catmull_rom(p0[i], p1[i], p2[i], p3[i], t) * gain).clamp(-1.0, 1.0)
        });
        let source_rate = shared.rate.load(Ordering::Acquire).max(1) as f64;
        self.phase += source_rate / output_rate;
        while self.phase >= 1.0 && !self.frames.is_empty() {
            if let Some(popped) = self.frames.pop_front() {
                self.prev = popped;
            }
            self.position += 1.0;
            self.phase -= 1.0;
        }
        frame
    }
}

#[inline]
fn catmull_rom(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

enum Command {
    Load(source::Source, u64),
    Seek(i64),
    Stop,
    Play,
    Pause,
    Quit,
}

pub struct AudioPlayer {
    state: Arc<SharedState>,
    commands: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    pub fn new() -> Result<Self, String> {
        let state = Arc::new(SharedState::default());
        let (commands, rx) = bounded(16);
        let (chunk_tx, chunk_rx) = bounded::<(u64, Vec<[f32; 2]>)>(128);
        let shared = state.clone();
        let worker = std::thread::Builder::new()
            .name("media-audio-playback".into())
            .spawn(move || {
                let mut source: Option<source::Source> = None;
                let mut output = None;
                let mut generation = 0;
                loop {
                    let active = shared.playing.load(Ordering::Acquire);
                    if !active {
                        output = None;
                    }
                    let command = if active {
                        rx.recv_timeout(Duration::from_millis(5)).ok()
                    } else {
                        rx.recv().ok()
                    };
                    match command {
                        Some(Command::Quit) => break,
                        Some(Command::Load(loaded, loaded_generation)) => {
                            output = None;
                            while chunk_rx.try_recv().is_ok() {}
                            shared.queued_frames.store(0, Ordering::Release);
                            source = Some(loaded);
                            generation = loaded_generation;
                        }
                        Some(Command::Seek(ms)) => {
                            if generation == shared.generation.load(Ordering::Acquire)
                                && let Some(source) = &mut source
                            {
                                let was_playing = shared.playing.load(Ordering::Acquire);
                                let result = source.seek(ms);
                                if generation != shared.generation.load(Ordering::Acquire) {
                                    continue;
                                }
                                match result {
                                    Ok(()) => {
                                        let rate = shared.rate.load(Ordering::Acquire) as f64;
                                        shared.set_position(ms.max(0) as f64 * rate / 1000.0);
                                        shared.eof.store(false, Ordering::Release);
                                        shared.drained.store(false, Ordering::Release);
                                        generation =
                                            shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
                                        while chunk_rx.try_recv().is_ok() {}
                                        shared.queued_frames.store(0, Ordering::Release);
                                        shared.playing.store(was_playing, Ordering::Release);
                                    }
                                    Err(error) => {
                                        shared.set_error(error);
                                        shared.playing.store(false, Ordering::Release);
                                    }
                                }
                            }
                        }
                        Some(Command::Stop) => {
                            output = None;
                            if let Some(source) = &mut source {
                                let _ = source.seek(0);
                            }
                            shared.playing.store(false, Ordering::Release);
                            shared.set_position(0.0);
                            shared.eof.store(false, Ordering::Release);
                            shared.drained.store(true, Ordering::Release);
                            generation = shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
                            while chunk_rx.try_recv().is_ok() {}
                            shared.queued_frames.store(0, Ordering::Release);
                        }
                        Some(Command::Play) => {
                            if generation == shared.generation.load(Ordering::Acquire)
                                && let Some(source) = &mut source
                            {
                                let restart = shared.eof.load(Ordering::Acquire)
                                    && shared.drained.load(Ordering::Acquire);
                                let result = if restart { source.seek(0) } else { Ok(()) };
                                if generation != shared.generation.load(Ordering::Acquire) {
                                    continue;
                                }
                                match result {
                                    Ok(()) => {
                                        if restart {
                                            shared.set_position(0.0);
                                            shared.eof.store(false, Ordering::Release);
                                            shared.drained.store(false, Ordering::Release);
                                            generation =
                                                shared.generation.fetch_add(1, Ordering::AcqRel)
                                                    + 1;
                                            while chunk_rx.try_recv().is_ok() {}
                                            shared.queued_frames.store(0, Ordering::Release);
                                        }
                                        shared.playing.store(true, Ordering::Release);
                                    }
                                    Err(error) => {
                                        shared.set_error(error);
                                        shared.playing.store(false, Ordering::Release);
                                    }
                                }
                            }
                        }
                        Some(Command::Pause) => {
                            shared.playing.store(false, Ordering::Release);
                        }
                        None => {}
                    }
                    if !shared.playing.load(Ordering::Acquire)
                        || generation != shared.generation.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    let rate = shared.rate.load(Ordering::Acquire).max(1) as usize;
                    let target_buffer = rate * 2;
                    // Pre-fill a small cushion before opening the audio stream so the
                    // first callback never starves.
                    if let Some(source) = &mut source {
                        let enabled = shared.enabled.lock().clone();
                        while !shared.eof.load(Ordering::Acquire)
                            && shared.queued_frames.load(Ordering::Acquire) < target_buffer
                            && !chunk_tx.is_full()
                        {
                            if generation != shared.generation.load(Ordering::Acquire) {
                                break;
                            }
                            match source.read(&enabled) {
                                Ok(Some(frames)) => {
                                    let count = frames.len();
                                    if chunk_tx.try_send((generation, frames)).is_ok() {
                                        shared.queued_frames.fetch_add(count, Ordering::AcqRel);
                                        shared.drained.store(false, Ordering::Release);
                                    } else {
                                        break;
                                    }
                                }
                                Ok(None) => {
                                    shared.eof.store(true, Ordering::Release);
                                    break;
                                }
                                Err(error) => {
                                    shared.set_error(error);
                                    shared.playing.store(false, Ordering::Release);
                                    break;
                                }
                            }
                        }
                    }
                    if output.is_none() && shared.playing.load(Ordering::Acquire) {
                        match create_output(shared.clone(), chunk_rx.clone()) {
                            Ok(stream) => output = Some(stream),
                            Err(error) => {
                                shared.set_error(error);
                                shared.playing.store(false, Ordering::Release);
                                continue;
                            }
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            state,
            commands,
            worker: Some(worker),
        })
    }

    fn command(&self, command: Command) {
        if self.commands.send(command).is_err() {
            self.state
                .set_error("Audio playback stopped unexpectedly".into());
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        // Silence the callback immediately, including a Play still in the queue.
        self.state.playing.store(false, Ordering::Release);
        self.state.generation.fetch_add(1, Ordering::AcqRel);
        let _ = self.commands.send(Command::Quit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl AudioPlayer {
    pub fn load_local_file(&mut self, path: PathBuf) -> Result<(), String> {
        let source = source::Source::open(&path)?;
        self.load(source)
    }

    /// Play bundled narration without extracting temporary files or copying audio.
    pub fn load_embedded(&mut self, bytes: &'static [u8]) -> Result<(), String> {
        self.load(source::Source::embedded(bytes)?)
    }

    fn load(&mut self, source: source::Source) -> Result<(), String> {
        self.state.playing.store(false, Ordering::Release);
        let generation = self.state.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.state.set_position(0.0);
        self.state.queued_frames.store(0, Ordering::Release);
        self.state.eof.store(false, Ordering::Release);
        self.state.drained.store(true, Ordering::Release);
        self.state
            .fade_request_us
            .store(FADE_CANCEL_SENTINEL, Ordering::Release);
        self.state.rate.store(source.rate, Ordering::Release);
        self.state
            .channels
            .store(source.channels, Ordering::Release);
        self.state
            .duration_ms
            .store(source.duration_ms, Ordering::Release);
        *self.state.error.lock() = None;
        self.command(Command::Load(source, generation));
        Ok(())
    }

    pub fn play(&mut self) {
        self.state
            .fade_request_us
            .store(FADE_CANCEL_SENTINEL, Ordering::Release);
        self.command(Command::Play);
    }

    pub fn pause(&mut self) {
        self.state.playing.store(false, Ordering::Release);
        self.command(Command::Pause);
    }

    pub fn stop(&mut self) {
        self.state.playing.store(false, Ordering::Release);
        self.command(Command::Stop);
    }

    /// Finish the current sound smoothly; progress follows the output clock,
    /// so callers need neither a timer thread nor UI repaints.
    pub fn fade_out(&mut self, duration: Duration) {
        if duration.is_zero() {
            self.stop();
        } else {
            let us = (duration.as_micros() as u64).clamp(1, FADE_CANCEL_SENTINEL - 1);
            self.state.fade_request_us.store(us, Ordering::Release);
        }
    }

    pub fn seek(&mut self, ms: i64) {
        let duration = self.state.duration_ms.load(Ordering::Acquire);
        let position = if duration > 0 {
            ms.clamp(0, duration.saturating_sub(1))
        } else {
            ms.max(0)
        };
        self.command(Command::Seek(position));
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.state.set_volume(volume);
    }

    pub fn set_mute(&mut self, mute: bool) {
        self.state.muted.store(mute, Ordering::Release);
    }

    pub fn get_time_ms(&self) -> i64 {
        let rate = self.state.rate.load(Ordering::Acquire).max(1) as f64;
        (self.state.position() * 1000.0 / rate) as i64
    }

    pub fn get_duration_ms(&self) -> i64 {
        self.state.duration_ms.load(Ordering::Acquire)
    }

    pub fn get_status(&self) -> PlaybackStatus {
        if self.state.playing.load(Ordering::Acquire) {
            PlaybackStatus::Playing
        } else if self.state.position() > 0.0
            && !(self.state.eof.load(Ordering::Acquire)
                && self.state.drained.load(Ordering::Acquire))
        {
            PlaybackStatus::Paused
        } else {
            PlaybackStatus::Stopped
        }
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.state.error.lock().take()
    }

    pub fn get_audio_channel_count(&self) -> Option<usize> {
        let count = self.state.channels.load(Ordering::Acquire);
        (count > 0).then_some(count)
    }

    pub fn set_enabled_channels(&mut self, enabled: Vec<bool>) {
        let changed = {
            let mut guard = self.state.enabled.lock();
            if *guard == enabled {
                false
            } else {
                *guard = enabled;
                true
            }
        };
        if changed {
            self.seek(self.get_time_ms());
        }
    }
}

fn create_output(
    state: Arc<SharedState>,
    chunk_rx: Receiver<(u64, Vec<[f32; 2]>)>,
) -> Result<cpal::Stream, String> {
    // Playback follows the system audio service; it has no saved device IDs.
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("No audio output device is available.")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let mut config = supported.config();
    // Use the system's native glitch-free shared buffer size instead of forcing
    // an overly tight fixed period that triggers WASAPI xruns.
    config.buffer_size = cpal::BufferSize::Default;
    macro_rules! stream {
        ($sample:ty) => {
            build_output::<$sample>(&device, config, state, chunk_rx)
        };
    }
    let output = match supported.sample_format() {
        cpal::SampleFormat::F32 => stream!(f32),
        cpal::SampleFormat::F64 => stream!(f64),
        cpal::SampleFormat::I16 => stream!(i16),
        cpal::SampleFormat::I24 => stream!(cpal::I24),
        cpal::SampleFormat::I32 => stream!(i32),
        cpal::SampleFormat::U8 => stream!(u8),
        cpal::SampleFormat::U16 => stream!(u16),
        _ => Err("Unsupported audio output format".into()),
    }?;
    output.play().map_err(|e| e.to_string())?;
    Ok(output)
}

fn build_output<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    state: Arc<SharedState>,
    chunk_rx: Receiver<(u64, Vec<[f32; 2]>)>,
) -> Result<cpal::Stream, String> {
    let error_state = state.clone();
    let channels = config.channels as usize;
    let rate = config.sample_rate as f64;
    let mut cursor = PlaybackCursor {
        generation: state.generation.load(Ordering::Acquire),
        position: state.position(),
        ..Default::default()
    };
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                cursor.sync(&state, &chunk_rx);
                for frame in output.chunks_mut(channels) {
                    let stereo = cursor.next_frame(&state, rate);
                    for (index, sample) in frame.iter_mut().enumerate() {
                        let value = if channels == 1 {
                            (stereo[0] + stereo[1]) * 0.5
                        } else {
                            stereo[index.min(1)]
                        };
                        *sample = T::from_sample(value);
                    }
                }
                state.set_position(cursor.position);
                state
                    .queued_frames
                    .store(cursor.frames.len(), Ordering::Release);
            },
            move |error| {
                // These notifications leave the stream usable; CPAL handles recovery.
                if matches!(
                    error.kind(),
                    cpal::ErrorKind::DeviceChanged
                        | cpal::ErrorKind::RealtimeDenied
                        | cpal::ErrorKind::Xrun
                ) {
                    return;
                }
                error_state.set_error(error.to_string());
                error_state.playing.store(false, Ordering::Release);
            },
            None,
        )
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_uses_the_output_clock_and_reaches_silence_smoothly() {
        let state = SharedState::default();
        state.rate.store(24_000, Ordering::Release);
        state.playing.store(true, Ordering::Release);
        state.set_volume(1.0);
        let mut cursor = PlaybackCursor {
            frames: vec![[1.0, 1.0]; 24_000].into(),
            prev: [1.0, 1.0],
            fade: Some((0.18, 0.18)),
            ..Default::default()
        };
        let mut previous = 1.0;
        for index in 0..8641 {
            let sample = cursor.next_frame(&state, 48_000.0)[0];
            assert!(sample <= previous && previous - sample < 0.001);
            if index == 4320 {
                assert!((sample - 0.5).abs() < 0.001);
            }
            previous = sample;
        }
        assert!(!state.playing.load(Ordering::Acquire) && cursor.frames.is_empty());
        assert_eq!(cursor.next_frame(&state, 48_000.0), [0.0, 0.0]);
    }

    #[test]
    fn cubic_upsampling_from_16khz_to_48khz_preserves_smooth_sine() {
        let state = SharedState::default();
        state.rate.store(16_000, Ordering::Release);
        state.playing.store(true, Ordering::Release);
        state.set_volume(1.0);
        let freq = 1000.0_f32;
        let frames: Vec<[f32; 2]> = (0..1600)
            .map(|i| {
                let v = (std::f32::consts::TAU * freq * i as f32 / 16_000.0).sin() * 0.5;
                [v, v]
            })
            .collect();
        let mut cursor = PlaybackCursor {
            frames: frames.into(),
            ..Default::default()
        };
        let mut prev = cursor.next_frame(&state, 48_000.0)[0];
        for _ in 0..3000 {
            let sample = cursor.next_frame(&state, 48_000.0)[0];
            assert!((sample - prev).abs() < 0.1, "unexpected jump: {prev} -> {sample}");
            prev = sample;
        }
    }
}
