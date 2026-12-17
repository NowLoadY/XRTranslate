//! Client-side runtime lifecycle policy: OS suspend/resume detection, bounded
//! live-session transport recovery, and idle local inference eviction.
use crate::{backend, client_settings::CaptureSource};
use crossbeam_channel::{Receiver, bounded};
use eframe::egui;
use std::{
    collections::VecDeque,
    time::{Duration, Instant, SystemTime},
};

const SYSTEM_SUSPEND_GAP: Duration = Duration::from_secs(15);
const SYSTEM_RESUME_GRACE: Duration = Duration::from_secs(20);
const LIVE_RECOVERY_WINDOW: Duration = Duration::from_secs(60);
const MAX_LIVE_RECOVERIES_PER_WINDOW: usize = 3;
const REMOTE_RECONNECT_WINDOW: Duration = Duration::from_secs(15);
const IDLE_RUNTIME_RELEASE_TIMEOUT: Duration = Duration::from_secs(180);

struct PendingRecovery {
    ready_at: Instant,
    deadline: Instant,
    probe_attempt: u32,
    probe_rx: Option<Receiver<bool>>,
    sources: Vec<CaptureSource>,
    fallback_error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecoveryAction {
    None,
    Reconnect(Vec<CaptureSource>),
    Fail(String),
}

pub(crate) struct RuntimeLifecycle {
    idle_since: Option<Instant>,
    last_wall_clock: SystemTime,
    resume_grace_until: Option<Instant>,
    recovery_attempts: VecDeque<Instant>,
    pending_recovery: Option<PendingRecovery>,
}

impl Default for RuntimeLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeLifecycle {
    pub fn new() -> Self {
        Self {
            idle_since: None,
            last_wall_clock: SystemTime::now(),
            resume_grace_until: None,
            recovery_attempts: VecDeque::new(),
            pending_recovery: None,
        }
    }

    pub fn in_resume_grace(&self) -> bool {
        self.resume_grace_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn has_pending_recovery(&self) -> bool {
        self.pending_recovery.is_some()
    }

    /// Detects an OS suspend/wake wall-clock jump and arms the recovery grace window.
    pub fn poll_system_resume(&mut self) -> bool {
        let now = SystemTime::now();
        let gap = now.duration_since(self.last_wall_clock).ok();
        self.last_wall_clock = now;
        let Some(gap) = gap.filter(|gap| *gap >= SYSTEM_SUSPEND_GAP) else {
            return false;
        };
        log::info!(
            "Detected system resume after {:.1}s; arming recovery grace window",
            gap.as_secs_f32()
        );
        self.resume_grace_until = Some(Instant::now() + SYSTEM_RESUME_GRACE);
        self.recovery_attempts.clear();
        true
    }

    pub fn cancel_source(&mut self, source: CaptureSource) {
        if let Some(recovery) = &mut self.pending_recovery {
            recovery.sources.retain(|pending| *pending != source);
            if recovery.sources.is_empty() {
                self.pending_recovery = None;
            }
        }
    }

    pub fn reset_recovery(&mut self) {
        self.pending_recovery = None;
        self.recovery_attempts.clear();
    }

    pub fn schedule_recovery(
        &mut self,
        sources: Vec<CaptureSource>,
        after_resume: bool,
        fallback_error: Option<String>,
    ) -> bool {
        self.schedule_recovery_at(Instant::now(), sources, after_resume, fallback_error)
    }

    fn schedule_recovery_at(
        &mut self,
        now: Instant,
        sources: Vec<CaptureSource>,
        after_resume: bool,
        fallback_error: Option<String>,
    ) -> bool {
        if sources.is_empty() {
            return false;
        }
        while self
            .recovery_attempts
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= LIVE_RECOVERY_WINDOW)
        {
            self.recovery_attempts.pop_front();
        }
        if self.recovery_attempts.len() >= MAX_LIVE_RECOVERIES_PER_WINDOW {
            log::warn!("Live translation recovery limit reached; skipping automatic retry");
            return false;
        }
        let attempt_index = self.recovery_attempts.len();
        self.recovery_attempts.push_back(now);
        let delay = if after_resume {
            Duration::from_millis(1500)
        } else {
            match attempt_index {
                0 => Duration::from_millis(750),
                1 => Duration::from_millis(2000),
                _ => Duration::from_millis(4000),
            }
        };
        let ready_at = now + delay;
        let deadline = now + REMOTE_RECONNECT_WINDOW;
        if let Some(existing) = &mut self.pending_recovery {
            existing.ready_at = existing.ready_at.max(ready_at);
            existing.deadline = existing.deadline.max(deadline);
            if fallback_error.is_some() {
                existing.fallback_error = fallback_error;
            }
            for source in sources {
                if !existing.sources.contains(&source) {
                    existing.sources.push(source);
                }
            }
        } else {
            self.pending_recovery = Some(PendingRecovery {
                ready_at,
                deadline,
                probe_attempt: 0,
                probe_rx: None,
                sources,
                fallback_error,
            });
        }
        true
    }

    pub fn poll_recovery(
        &mut self,
        translation_enabled: bool,
        server_url: &str,
        ctx: &egui::Context,
    ) -> RecoveryAction {
        if !translation_enabled {
            self.pending_recovery = None;
            return RecoveryAction::None;
        }
        let is_local = backend::is_local_server(server_url);
        let now = Instant::now();
        let Some(recovery) = &mut self.pending_recovery else {
            return RecoveryAction::None;
        };

        if let Some(rx) = &recovery.probe_rx {
            match rx.try_recv() {
                Ok(true) => {
                    recovery.probe_rx = None;
                }
                Ok(false) => {
                    recovery.probe_rx = None;
                    if now < recovery.deadline {
                        recovery.probe_attempt += 1;
                        let step = match recovery.probe_attempt {
                            1 => Duration::from_millis(1200),
                            2 => Duration::from_millis(2000),
                            _ => Duration::from_millis(3000),
                        };
                        let next_at = (now + step).min(recovery.deadline);
                        recovery.ready_at = next_at;
                        ctx.request_repaint_after(next_at.saturating_duration_since(now));
                        return RecoveryAction::None;
                    }
                    let failed = self.pending_recovery.take().unwrap();
                    let message = failed
                        .fallback_error
                        .unwrap_or_else(|| format!("Backend at {server_url} is unavailable."));
                    return RecoveryAction::Fail(message);
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(150));
                    return RecoveryAction::None;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    recovery.probe_rx = None;
                }
            }
        } else {
            if now < recovery.ready_at {
                ctx.request_repaint_after(recovery.ready_at - now);
                return RecoveryAction::None;
            }
            if !is_local {
                let (tx, rx) = bounded(1);
                let url = server_url.to_owned();
                let repaint = ctx.clone();
                recovery.probe_rx = Some(rx);
                if std::thread::Builder::new()
                    .name("backend-reconnect-probe".into())
                    .spawn(move || {
                        let reachable =
                            backend::probe_server_reachable(&url, Duration::from_millis(800));
                        let _ = tx.send(reachable);
                        repaint.request_repaint();
                    })
                    .is_ok()
                {
                    return RecoveryAction::None;
                }
                if let Some(recovery) = &mut self.pending_recovery {
                    recovery.probe_rx = None;
                }
            }
        }

        self.pending_recovery
            .take()
            .map_or(RecoveryAction::None, |recovery| {
                RecoveryAction::Reconnect(recovery.sources)
            })
    }

    /// Tracks idle duration for a local managed inference backend and returns `true`
    /// once the idle release threshold is reached.
    pub fn poll_idle_release(
        &mut self,
        active_demand: bool,
        local_server: bool,
        has_managed_inference: bool,
        ctx: &egui::Context,
    ) -> bool {
        if active_demand || !local_server || !has_managed_inference {
            self.idle_since = None;
            return false;
        }
        let idle_since = *self.idle_since.get_or_insert_with(Instant::now);
        let elapsed = idle_since.elapsed();
        if elapsed < IDLE_RUNTIME_RELEASE_TIMEOUT {
            ctx.request_repaint_after(
                (IDLE_RUNTIME_RELEASE_TIMEOUT - elapsed).min(Duration::from_secs(15)),
            );
            return false;
        }
        self.idle_since = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_budget_allows_three_attempts_per_window_and_supports_source_cancellation() {
        let mut lifecycle = RuntimeLifecycle::new();
        let start = Instant::now();

        assert!(lifecycle.schedule_recovery_at(
            start,
            vec![CaptureSource::Microphone],
            false,
            Some("drop 1".into()),
        ));
        assert!(lifecycle.has_pending_recovery());

        // Merging a second source preserves both until explicitly cancelled.
        assert!(lifecycle.schedule_recovery_at(
            start + Duration::from_secs(5),
            vec![CaptureSource::SystemAudio],
            false,
            None,
        ));
        lifecycle.cancel_source(CaptureSource::Microphone);
        assert!(lifecycle.has_pending_recovery());
        lifecycle.cancel_source(CaptureSource::SystemAudio);
        assert!(!lifecycle.has_pending_recovery());

        // Third attempt within 60s succeeds; fourth is rejected until the window slides.
        assert!(lifecycle.schedule_recovery_at(
            start + Duration::from_secs(10),
            vec![CaptureSource::Microphone],
            false,
            None,
        ));
        assert!(!lifecycle.schedule_recovery_at(
            start + Duration::from_secs(15),
            vec![CaptureSource::Microphone],
            false,
            None,
        ));
        assert!(lifecycle.schedule_recovery_at(
            start + Duration::from_secs(61),
            vec![CaptureSource::Microphone],
            false,
            None,
        ));
    }
}
