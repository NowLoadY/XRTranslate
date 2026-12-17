//! Owns capture and recognition lifetimes; plugins receive only recognized text.
use crate::{ocr_runtime::OcrRuntime, overlay_ipc::OverlayRegion, screen_capture::ScreenCapture};
use crossbeam_channel::{Receiver, Sender, bounded};
use image::RgbImage;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use xrtranslate_client_core::screen_text::ScreenTextBlock;

#[derive(Clone)]
struct Request {
    inline: Arc<[OverlayRegion]>,
    revision: u64,
    region: Option<OverlayRegion>,
    excluded: [Option<OverlayRegion>; 2],
    paused: bool,
}

pub use xrtranslate_client_core::screen_text::CaptureEvent;

/// Preserve the newest text while subsequent recognition is busy. Both slots
/// are bounded and publication never waits for the UI to consume an event.
#[derive(Default)]
struct Mailbox {
    text: Option<CaptureEvent>,
    status: Option<CaptureEvent>,
}

impl Mailbox {
    fn publish(&mut self, event: CaptureEvent) {
        if matches!(event, CaptureEvent::Text(..) | CaptureEvent::Blocks(..)) {
            self.status = Some(CaptureEvent::Idle(event.revision()));
            self.text = Some(event);
        } else {
            self.status = Some(event);
        }
    }
}

pub struct OcrCapture {
    request: Arc<Mutex<Request>>,
    cancelled: Arc<AtomicBool>,
    events: Arc<Mutex<Mailbox>>,
    wake: Sender<()>,
    worker: std::thread::JoinHandle<()>,
}

impl OcrCapture {
    pub fn start(
        root: PathBuf,
        region: OverlayRegion,
        revision: u64,
        excluded: [Option<OverlayRegion>; 2],
        paused: bool,
    ) -> Result<Self, String> {
        let request = Arc::new(Mutex::new(Request {
            revision,
            region: Some(region),
            inline: Arc::default(),
            excluded,
            paused,
        }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Mailbox::default()));
        let (wake, changes) = bounded(1);
        let pending = request.clone();
        let stop = cancelled.clone();
        let output = events.clone();
        let worker = std::thread::Builder::new()
            .name("screen-text".into())
            .spawn(move || {
                publish(&output, CaptureEvent::Busy(revision));
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(root, &pending, &stop, &output, &changes)
                }))
                .unwrap_or_else(|_| {
                    Err("Screen recognition stopped unexpectedly. Reopen OCR to try again.".into())
                });
                if let Err(error) = result
                    && !stop.load(Ordering::Acquire)
                {
                    let revision = pending.lock().unwrap_or_else(|e| e.into_inner()).revision;
                    publish(
                        &output,
                        CaptureEvent::Failed {
                            revision,
                            error,
                            fatal: true,
                        },
                    );
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            request,
            cancelled,
            events,
            wake,
            worker,
        })
    }

    pub fn update(
        &self,
        region: Option<OverlayRegion>,
        revision: u64,
        excluded: [Option<OverlayRegion>; 2],
        paused: bool,
    ) {
        let mut request = self.request.lock().unwrap_or_else(|e| e.into_inner());
        request.revision = revision;
        request.region = region;
        request.excluded = excluded;
        request.paused = paused;
        let _ = self.wake.try_send(());
    }

    pub fn set_inline_regions(&self, regions: Vec<OverlayRegion>) {
        self.request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inline = regions.into();
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }

    pub fn poll(&self) -> impl Iterator<Item = CaptureEvent> {
        let revision = self
            .request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revision;
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        [events.text.take(), events.status.take()]
            .into_iter()
            .flatten()
            .filter(move |event| event.revision() == revision)
    }
}

impl Drop for OcrCapture {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn publish(events: &Mutex<Mailbox>, event: CaptureEvent) {
    events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .publish(event);
}

const SIG_W: usize = 48;
const SIG_H: usize = 24;

#[derive(Clone)]
struct FrameSignature {
    dimensions: (u32, u32),
    luma: [Option<u8>; SIG_W * SIG_H],
    uniform: bool,
}

impl FrameSignature {
    fn from_image(image: &RgbImage, masks: &[(usize, usize, usize, usize)]) -> Self {
        let (w, h) = image.dimensions();
        let raw = image.as_raw();
        let mut luma = [None; SIG_W * SIG_H];
        if w == 0 || h == 0 {
            return Self {
                dimensions: (w, h),
                luma,
                uniform: true,
            };
        }
        let w_us = w as usize;
        let h_us = h as usize;
        let mut min_v = 255u8;
        let mut max_v = 0u8;
        for gy in 0..SIG_H {
            let y0 = gy * h_us / SIG_H;
            let y1 = ((gy + 1) * h_us / SIG_H).max(y0 + 1).min(h_us);
            // Sample up to 2 rows per cell for speed while catching thin text strokes.
            let y_mid = (y0 + y1) / 2;
            for gx in 0..SIG_W {
                let x0 = gx * w_us / SIG_W;
                let x1 = ((gx + 1) * w_us / SIG_W).max(x0 + 1).min(w_us);
                // Annotation pixels are unknown, not new screen content.
                // Ignore covered cells when comparing with a previous clean frame.
                if masks
                    .iter()
                    .any(|&(l, t, r, b)| l < x1 && t < y1 && r > x0 && b > y0)
                {
                    continue;
                }
                let x_mid = (x0 + x1) / 2;
                let mut sum = 0u32;
                let mut count = 0u32;
                for &y in &[y0, y_mid] {
                    if y < h_us {
                        for &x in &[x0, x_mid] {
                            if x < w_us {
                                let idx = (y * w_us + x) * 3;
                                let r = raw[idx] as u32;
                                let g = raw[idx + 1] as u32;
                                let b = raw[idx + 2] as u32;
                                sum += (r * 77 + g * 150 + b * 29) >> 8;
                                count += 1;
                            }
                        }
                    }
                }
                let val = if count > 0 { (sum / count) as u8 } else { 0 };
                min_v = min_v.min(val);
                max_v = max_v.max(val);
                luma[gy * SIG_W + gx] = Some(val);
            }
        }
        let uniform = max_v.saturating_sub(min_v) < 6;
        Self {
            dimensions: (w, h),
            luma,
            uniform,
        }
    }

    /// Returns true if two frames are visually similar enough that OCR does not
    /// need to re-run (filters out video compression noise & subtle cursor/glow flicker).
    fn similar_to(&self, other: &Self) -> bool {
        if self.dimensions != other.dimensions {
            return false;
        }
        let mut changed_cells = 0usize;
        let mut max_diff = 0u8;
        for (a, b) in self.luma.iter().zip(other.luma.iter()) {
            let (Some(a), Some(b)) = (a, b) else { continue };
            let diff = a.abs_diff(*b);
            if diff >= 10 {
                changed_cells += 1;
            }
            if diff > max_diff {
                max_diff = diff;
            }
        }
        changed_cells < 4 && max_diff < 28
    }
}

const VISUAL_CACHE_CAPACITY: usize = 8;
const IDLE_OCR_UNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

fn blocks_equivalent(a: &[ScreenTextBlock], b: &[ScreenTextBlock]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(lhs, rhs)| {
        lhs.source.split_whitespace().eq(rhs.source.split_whitespace())
            && (lhs.x - rhs.x).abs() < 0.02
            && (lhs.y - rhs.y).abs() < 0.02
    })
}

fn run(
    root: PathBuf,
    request: &Mutex<Request>,
    cancelled: &AtomicBool,
    events: &Mutex<Mailbox>,
    changes: &Receiver<()>,
) -> Result<(), String> {
    let config =
        xrtranslate_config::AppConfig::from_path_with_user_config(&root.join("config.json"), &root)
            .map_err(|e| e.to_string())?;
    let mut capture = ScreenCapture::new(cancelled)?;
    let mut runtime = Some(OcrRuntime::load(&root, &config, cancelled)?);
    // Multi-frame visual LRU cache: returning to a recently seen screen/tab
    // hits the cache immediately with zero OCR inference.
    let mut visual_cache: VecDeque<(FrameSignature, Vec<ScreenTextBlock>)> =
        VecDeque::with_capacity(VISUAL_CACHE_CAPACITY);
    let mut last_seen_signature: Option<FrameSignature> = None;
    let mut pending_motion: Option<(FrameSignature, Instant)> = None;
    let mut previous_blocks: Option<(u64, Vec<ScreenTextBlock>)> = None;
    let mut empty_since: Option<(u64, Instant)> = None;
    let mut recognition_failures = 0;
    let mut static_streak: u32 = 0;
    let mut last_revision: Option<u64> = None;
    while !cancelled.load(Ordering::Acquire) {
        let current = request.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if last_revision != Some(current.revision) {
            last_revision = Some(current.revision);
            static_streak = 0;
        }
        if empty_since.is_some_and(|(revision, _)| revision != current.revision) {
            empty_since = None;
        }
        let Some(region) = current.region else {
            empty_since = None;
            pending_motion = None;
            static_streak = 0;
            if runtime.is_some() {
                if changes.recv_timeout(IDLE_OCR_UNLOAD_TIMEOUT).is_err() {
                    runtime = None;
                    log::info!("Unloaded idle OCR model while no region is selected");
                }
            } else {
                let _ = changes.recv();
            }
            continue;
        };
        if current.paused {
            empty_since = None;
            pending_motion = None;
            static_streak = 0;
            publish(events, CaptureEvent::Idle(current.revision));
            if runtime.is_some() {
                if changes.recv_timeout(IDLE_OCR_UNLOAD_TIMEOUT).is_err() {
                    runtime = None;
                    log::info!("Unloaded paused OCR model to release memory");
                }
            } else {
                let _ = changes.recv();
            }
            continue;
        }
        let started = Instant::now();
        let mut retry = false;
        match capture.region(region, cancelled) {
            Err(error) => {
                empty_since = None;
                pending_motion = None;
                if error.fatal {
                    return Err(error.message);
                }
                retry = true;
                publish(
                    events,
                    CaptureEvent::Failed {
                        revision: current.revision,
                        error: error.message,
                        fatal: false,
                    },
                );
            }
            Ok(mut frame) => {
                {
                    let latest = request.lock().unwrap_or_else(|e| e.into_inner());
                    if latest.revision != current.revision
                        || !Arc::ptr_eq(&latest.inline, &current.inline)
                    {
                        continue;
                    }
                }
                let mut occluded = false;
                for area in current.excluded.into_iter().flatten() {
                    occluded |= frame.mask(area).is_some();
                }
                // Annotations avoid source text. Unlike an opaque results window
                // they must not keep stale translations alive on an empty screen.
                let masks: Vec<_> = current
                    .inline
                    .iter()
                    .filter_map(|&area| frame.mask(area))
                    .collect();
                let image = frame.image;
                let signature = FrameSignature::from_image(&image, &masks);

                let same_as_previous = last_seen_signature
                    .as_ref()
                    .is_some_and(|prev| prev.similar_to(&signature));
                if same_as_previous {
                    static_streak = static_streak.saturating_add(1);
                } else {
                    static_streak = 0;
                }

                // 1. Check multi-frame visual LRU cache first.
                let cache_hit = visual_cache
                    .iter()
                    .position(|(prev, _)| prev.similar_to(&signature))
                    .map(|idx| {
                        let entry = visual_cache.remove(idx).unwrap();
                        let blocks = entry.1.clone();
                        visual_cache.push_back(entry);
                        blocks
                    });

                let result = if let Some(blocks) = cache_hit {
                    pending_motion = None;
                    last_seen_signature = Some(signature);
                    Ok(blocks)
                } else if signature.uniform {
                    pending_motion = None;
                    last_seen_signature = Some(signature);
                    Ok(Vec::new())
                } else {
                    // 2. Motion stabilization: if the screen just started moving
                    // (scrolling, fading, dragging), wait briefly for a crisp settled frame.
                    let should_wait_settle = if let Some((pending_sig, since)) = &pending_motion {
                        if pending_sig.similar_to(&signature)
                            || since.elapsed() >= Duration::from_millis(550)
                        {
                            false
                        } else {
                            pending_motion = Some((signature.clone(), *since));
                            true
                        }
                    } else if last_seen_signature.is_some() {
                        pending_motion = Some((signature.clone(), Instant::now()));
                        true
                    } else {
                        false
                    };

                    if should_wait_settle {
                        let _ = changes.recv_timeout(Duration::from_millis(180));
                        continue;
                    }

                    pending_motion = None;
                    publish(events, CaptureEvent::Busy(current.revision));
                    if runtime.as_mut().is_some_and(OcrRuntime::process_exited) {
                        log::warn!("OCR model process exited unexpectedly; reloading");
                        runtime = None;
                    }
                    let res = match &mut runtime {
                        Some(loaded) => loaded.recognize(image, cancelled),
                        None => match OcrRuntime::load(&root, &config, cancelled) {
                            Ok(mut loaded) => {
                                let recognized = loaded.recognize(image, cancelled);
                                runtime = Some(loaded);
                                recognized
                            }
                            Err(error) => Err(error),
                        },
                    };
                    if res.is_err() && runtime.as_mut().is_some_and(OcrRuntime::process_exited) {
                        log::warn!("OCR model process stopped during recognition; scheduling reload");
                        runtime = None;
                    }
                    if let Ok(blocks) = &res {
                        if visual_cache.len() >= VISUAL_CACHE_CAPACITY {
                            visual_cache.pop_front();
                        }
                        visual_cache.push_back((signature.clone(), blocks.clone()));
                        last_seen_signature = Some(signature);
                    }
                    res
                };

                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                if request.lock().unwrap_or_else(|e| e.into_inner()).revision != current.revision {
                    continue;
                }
                match result {
                    Ok(blocks) => {
                        recognition_failures = 0;
                        let ready = if blocks.is_empty() {
                            if occluded {
                                empty_since = None;
                                false
                            } else {
                                let (_, since) = empty_since
                                    .get_or_insert_with(|| (current.revision, Instant::now()));
                                since.elapsed() >= Duration::from_millis(500)
                            }
                        } else {
                            empty_since = None;
                            true
                        };
                        let unchanged =
                            previous_blocks.as_ref().is_some_and(|(revision, previous)| {
                                *revision == current.revision && blocks_equivalent(previous, &blocks)
                            });
                        if ready && !unchanged {
                            previous_blocks = Some((current.revision, blocks.clone()));
                            publish(events, CaptureEvent::Blocks(current.revision, blocks));
                        } else {
                            publish(events, CaptureEvent::Idle(current.revision));
                        }
                    }
                    Err(error) => {
                        empty_since = None;
                        recognition_failures += 1;
                        if recognition_failures >= 3 {
                            return Err(error);
                        }
                        retry = true;
                        publish(
                            events,
                            CaptureEvent::Failed {
                                revision: current.revision,
                                error,
                                fatal: false,
                            },
                        );
                    }
                }
            }
        }
        if retry {
            static_streak = 0;
        }
        let delay = adaptive_capture_interval(retry, static_streak, started.elapsed());
        let _ = changes.recv_timeout(delay);
    }
    Ok(())
}

const ACTIVE_CAPTURE_INTERVAL: Duration = Duration::from_millis(650);
const SETTLED_CAPTURE_INTERVAL: Duration = Duration::from_millis(1500);
const SETTLED_STREAK_THRESHOLD: u32 = 8;

fn adaptive_capture_interval(retry: bool, static_streak: u32, elapsed: Duration) -> Duration {
    if retry {
        return Duration::from_secs(2);
    }
    if static_streak >= SETTLED_STREAK_THRESHOLD {
        SETTLED_CAPTURE_INTERVAL
            .saturating_sub(elapsed)
            .max(Duration::from_millis(400))
    } else {
        ACTIVE_CAPTURE_INTERVAL
            .saturating_sub(elapsed)
            .max(Duration::from_millis(200))
    }
}

#[cfg(test)]
mod cadence_tests {
    use super::*;

    #[test]
    fn static_screen_relaxes_capture_interval_and_resets_immediately_on_change() {
        assert_eq!(
            adaptive_capture_interval(false, 0, Duration::from_millis(50)),
            Duration::from_millis(600)
        );
        assert_eq!(
            adaptive_capture_interval(false, 7, Duration::from_millis(50)),
            Duration::from_millis(600)
        );
        assert_eq!(
            adaptive_capture_interval(false, 8, Duration::from_millis(50)),
            Duration::from_millis(1450)
        );
        assert_eq!(
            adaptive_capture_interval(true, 20, Duration::from_millis(50)),
            Duration::from_secs(2)
        );
    }
}
