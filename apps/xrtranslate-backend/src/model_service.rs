//! Owns local model startup, on-demand wake, idle memory release, and bounded
//! crash / sleep-wake recovery.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use tokio::{
    sync::{Mutex as AsyncMutex, Notify},
    task::JoinHandle,
    time::Instant,
};
use xrtranslate_assets::ModelCapability;
use xrtranslate_supervisor::LlamaServerProcessHandle;

use crate::{
    NativeProviderPlan, probe_managed_model_ready, start_llama_servers, wait_for_model_servers,
};

/// Unload managed `llama-server` processes after 3 minutes of zero active leases
/// so backgrounded / stopped sessions return GPU VRAM to games and other apps.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const DEFAULT_CRASH_WINDOW: Duration = Duration::from_secs(60);
/// Brief backoff for one retry when a launch fails right after system wake while
/// the GPU driver (CUDA/Vulkan) is still reinitializing.
const DEFAULT_WAKE_RETRY_DELAY: Duration = Duration::from_secs(2);
/// A wall-clock jump much larger than `poll_interval` indicates the host resumed
/// from OS sleep / hibernate.
const DEFAULT_SUSPEND_GAP: Duration = Duration::from_secs(15);

type BoxedProcess = Box<dyn LlamaServerProcessHandle + Send>;
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait ManagedLauncher: Send + Sync + 'static {
    fn launch(&self) -> BoxFuture<'_, Result<Vec<BoxedProcess>, String>>;
    fn probe_health(&self) -> BoxFuture<'_, bool>;
}

struct PlanLauncher {
    plan: Arc<NativeProviderPlan>,
    capability: ModelCapability,
    timeout_seconds: u64,
}

impl ManagedLauncher for PlanLauncher {
    fn launch(&self) -> BoxFuture<'_, Result<Vec<BoxedProcess>, String>> {
        Box::pin(async move {
            let mut processes = start_llama_servers(&self.plan, self.capability)?;
            wait_for_model_servers(
                &self.plan,
                self.timeout_seconds,
                &mut processes,
                self.capability,
            )
            .await?;
            Ok(processes
                .into_iter()
                .map(|process| Box::new(process) as BoxedProcess)
                .collect())
        })
    }

    fn probe_health(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { probe_managed_model_ready(&self.plan, self.capability).await })
    }
}

#[derive(Clone, Copy)]
struct ServicePolicy {
    idle_timeout: Duration,
    poll_interval: Duration,
    crash_window: Duration,
    wake_retry_delay: Duration,
    suspend_gap: Duration,
}

impl Default for ServicePolicy {
    fn default() -> Self {
        Self {
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            poll_interval: DEFAULT_POLL_INTERVAL,
            crash_window: DEFAULT_CRASH_WINDOW,
            wake_retry_delay: DEFAULT_WAKE_RETRY_DELAY,
            suspend_gap: DEFAULT_SUSPEND_GAP,
        }
    }
}

struct LeaseState {
    active: AtomicUsize,
    idle_since: Mutex<Instant>,
    shutdown: AtomicBool,
    wake: Notify,
}

impl LeaseState {
    fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            idle_since: Mutex::new(Instant::now()),
            shutdown: AtomicBool::new(false),
            wake: Notify::new(),
        }
    }

    fn acquire(self: &Arc<Self>) -> ModelLease {
        self.active.fetch_add(1, Ordering::AcqRel);
        ModelLease(Some(Arc::clone(self)))
    }

    fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    fn idle_elapsed(&self) -> Option<Duration> {
        if self.active_count() != 0 {
            return None;
        }
        let since = *self
            .idle_since
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        (self.active_count() == 0).then(|| since.elapsed())
    }
}

/// RAII lease keeping a managed local model warm while a session or request runs.
#[derive(Default)]
pub(crate) struct ModelLease(Option<Arc<LeaseState>>);

impl Drop for ModelLease {
    fn drop(&mut self) {
        let Some(state) = self.0.take() else {
            return;
        };
        if state.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            *state
                .idle_since
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Instant::now();
            state.wake.notify_waiters();
        }
    }
}

struct RuntimeSlot {
    processes: Vec<BoxedProcess>,
    restarted_at: Option<Instant>,
    unmanaged_noop: bool,
}

struct ManagedInner {
    capability: ModelCapability,
    policy: ServicePolicy,
    leases: Arc<LeaseState>,
    launcher: Box<dyn ManagedLauncher>,
    slot: AsyncMutex<RuntimeSlot>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ManagedInner {
    fn drop(&mut self) {
        self.leases.shutdown.store(true, Ordering::Release);
        self.leases.wake.notify_waiters();
        if let Some(handle) = self
            .supervisor
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            handle.abort();
        }
        if let Ok(mut slot) = self.slot.try_lock() {
            stop_all(&mut slot.processes);
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct ModelService(Option<Arc<ManagedInner>>);

impl ModelService {
    pub(crate) fn new(
        plan: Arc<NativeProviderPlan>,
        capability: ModelCapability,
        timeout_seconds: u64,
        manage_models: bool,
    ) -> Self {
        if !manage_models {
            return Self(None);
        }
        Self::with_launcher(
            capability,
            ServicePolicy::default(),
            PlanLauncher {
                plan,
                capability,
                timeout_seconds,
            },
        )
    }

    fn with_launcher<L: ManagedLauncher>(
        capability: ModelCapability,
        policy: ServicePolicy,
        launcher: L,
    ) -> Self {
        Self(Some(Arc::new(ManagedInner {
            capability,
            policy,
            leases: Arc::new(LeaseState::new()),
            launcher: Box::new(launcher),
            slot: AsyncMutex::new(RuntimeSlot {
                processes: Vec::new(),
                restarted_at: None,
                unmanaged_noop: false,
            }),
            supervisor: Mutex::new(None),
        })))
    }

    /// Ensures the managed `llama-server` is running and healthy, launching or
    /// waking it on demand if it has not started yet, was unloaded after idle,
    /// or exited unexpectedly.
    pub(crate) async fn acquire(&self) -> Result<ModelLease, String> {
        let Some(inner) = &self.0 else {
            return Ok(ModelLease::default());
        };
        let lease = inner.leases.acquire();
        let mut slot = inner.slot.lock().await;
        if slot.unmanaged_noop {
            return Ok(lease);
        }
        let needs_launch = slot.processes.is_empty() || any_process_exited(&mut slot.processes)?;
        if needs_launch {
            stop_all(&mut slot.processes);
            let launched = launch_with_wake_retry(&*inner.launcher, inner.policy.wake_retry_delay).await?;
            if launched.is_empty() {
                slot.unmanaged_noop = true;
                return Ok(lease);
            }
            slot.processes = launched;
            tracing::info!(capability = ?inner.capability, "Local model service is ready");
            ensure_supervisor_running(inner);
        }
        Ok(lease)
    }

    /// Deterministically stops any running child processes before backend exit.
    pub(crate) async fn shutdown(&self) {
        let Some(inner) = &self.0 else {
            return;
        };
        inner.leases.shutdown.store(true, Ordering::Release);
        inner.leases.wake.notify_waiters();
        if let Some(handle) = inner
            .supervisor
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            handle.abort();
        }
        let mut slot = inner.slot.lock().await;
        stop_all(&mut slot.processes);
    }
}

fn any_process_exited(processes: &mut [BoxedProcess]) -> Result<bool, String> {
    for process in processes {
        if process.try_wait().map_err(|error| error.to_string())?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn stop_all(processes: &mut Vec<BoxedProcess>) {
    for mut process in processes.drain(..) {
        let _ = process.stop();
    }
}

async fn launch_with_wake_retry(
    launcher: &dyn ManagedLauncher,
    retry_delay: Duration,
) -> Result<Vec<BoxedProcess>, String> {
    match launcher.launch().await {
        Ok(processes) => Ok(processes),
        Err(first_error) if !retry_delay.is_zero() => {
            tracing::warn!(
                %first_error,
                retry_ms = retry_delay.as_millis(),
                "Local model launch failed; retrying once after brief settle delay"
            );
            tokio::time::sleep(retry_delay).await;
            launcher.launch().await
        }
        Err(error) => Err(error),
    }
}

fn ensure_supervisor_running(inner: &Arc<ManagedInner>) {
    let mut guard = inner
        .supervisor
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if guard.as_ref().is_some_and(|handle| !handle.is_finished()) {
        return;
    }
    let weak = Arc::downgrade(inner);
    *guard = Some(tokio::spawn(async move {
        supervise_loop(weak).await;
    }));
}

async fn supervise_loop(weak: std::sync::Weak<ManagedInner>) {
    let mut last_wall = SystemTime::now();
    loop {
        let (poll_interval, leases) = {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if inner.leases.shutdown.load(Ordering::Acquire) {
                return;
            }
            (inner.policy.poll_interval, Arc::clone(&inner.leases))
        };

        tokio::select! {
            _ = tokio::time::sleep(poll_interval) => {}
            _ = leases.wake.notified() => {
                if leases.shutdown.load(Ordering::Acquire) {
                    return;
                }
                tokio::time::sleep(poll_interval.min(Duration::from_millis(50))).await;
            }
        }

        let Some(inner) = weak.upgrade() else {
            return;
        };
        if inner.leases.shutdown.load(Ordering::Acquire) {
            return;
        }

        let now_wall = SystemTime::now();
        let resumed_from_suspend = now_wall
            .duration_since(last_wall)
            .is_ok_and(|gap| gap >= inner.policy.suspend_gap);
        last_wall = now_wall;

        let mut slot = inner.slot.lock().await;
        if slot.processes.is_empty() {
            return;
        }

        if resumed_from_suspend {
            // Do not penalize a post-suspend exit as a rapid crash loop.
            slot.restarted_at = None;
        }

        // 1. Idle VRAM eviction when no session or request holds a lease.
        if let Some(idle_for) = inner.leases.idle_elapsed()
            && idle_for >= inner.policy.idle_timeout
        {
            stop_all(&mut slot.processes);
            slot.restarted_at = None;
            tracing::info!(
                capability = ?inner.capability,
                idle_seconds = idle_for.as_secs(),
                "Unloaded idle local model service to free memory"
            );
            return;
        }

        // 2. Check for unexpected child exit, or unresponsive server after OS resume.
        let mut exited_status = None;
        for process in &mut slot.processes {
            match process.try_wait() {
                Ok(Some(status)) => {
                    exited_status = Some(status.to_string());
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(
                        capability = ?inner.capability,
                        %error,
                        "Cannot inspect managed local model process"
                    );
                    stop_all(&mut slot.processes);
                    return;
                }
            }
        }

        let unhealthy_after_resume = if exited_status.is_none() && resumed_from_suspend {
            if inner.leases.active_count() == 0 {
                // System slept while idle: release VRAM right away instead of
                // keeping a potentially stale GPU context resident.
                stop_all(&mut slot.processes);
                slot.restarted_at = None;
                tracing::info!(
                    capability = ?inner.capability,
                    "Released idle local model service after system resume"
                );
                return;
            }
            !inner.launcher.probe_health().await
        } else {
            false
        };

        if exited_status.is_none() && !unhealthy_after_resume {
            continue;
        }

        if let Some(status) = &exited_status {
            tracing::warn!(
                capability = ?inner.capability,
                %status,
                "Local model process exited unexpectedly"
            );
        } else {
            tracing::warn!(
                capability = ?inner.capability,
                "Local model process became unresponsive after system resume; restarting"
            );
        }

        // Always reap old processes before rebinding the same port.
        stop_all(&mut slot.processes);

        // If nobody currently needs the model, leave it unloaded so VRAM stays free
        // and the next acquire() launches it cleanly on demand.
        if inner.leases.active_count() == 0 {
            slot.restarted_at = None;
            tracing::info!(
                capability = ?inner.capability,
                "Deferred local model restart until next request because service is idle"
            );
            return;
        }

        if !resumed_from_suspend
            && slot
                .restarted_at
                .is_some_and(|time| time.elapsed() < inner.policy.crash_window)
        {
            tracing::error!(
                capability = ?inner.capability,
                "Local model exited again within crash window; deferring until next explicit request"
            );
            return;
        }

        match launch_with_wake_retry(&*inner.launcher, inner.policy.wake_retry_delay).await {
            Ok(processes) => {
                slot.processes = processes;
                slot.restarted_at = Some(Instant::now());
                tracing::info!(capability = ?inner.capability, "Local model service recovered");
            }
            Err(error) => {
                tracing::error!(
                    capability = ?inner.capability,
                    %error,
                    "Local model recovery failed; will retry on next request"
                );
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io,
        process::ExitStatus,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct FakeProcess {
        running: Arc<AtomicBool>,
        stopped: Arc<AtomicUsize>,
    }

    impl LlamaServerProcessHandle for FakeProcess {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            #[cfg(unix)]
            use std::os::unix::process::ExitStatusExt;
            #[cfg(windows)]
            use std::os::windows::process::ExitStatusExt;
            Ok((!self.running.load(Ordering::Acquire)).then(|| ExitStatus::from_raw(1)))
        }

        fn stop(&mut self) -> io::Result<ExitStatus> {
            self.running.store(false, Ordering::Release);
            Ok(self.try_wait()?.unwrap())
        }
    }

    impl Drop for FakeProcess {
        fn drop(&mut self) {
            self.stopped.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct ClosureLauncher<F> {
        launch_fn: F,
    }

    impl<F, Fut> ManagedLauncher for ClosureLauncher<F>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<BoxedProcess>, String>> + Send + 'static,
    {
        fn launch(&self) -> BoxFuture<'_, Result<Vec<BoxedProcess>, String>> {
            Box::pin((self.launch_fn)())
        }

        fn probe_health(&self) -> BoxFuture<'_, bool> {
            Box::pin(std::future::ready(true))
        }
    }

    fn fast_policy() -> ServicePolicy {
        ServicePolicy {
            idle_timeout: Duration::from_millis(80),
            poll_interval: Duration::from_millis(20),
            crash_window: Duration::from_secs(60),
            wake_retry_delay: Duration::ZERO,
            suspend_gap: Duration::from_secs(15),
        }
    }

    #[tokio::test]
    async fn idle_service_unloads_after_timeout_and_wakes_on_next_acquire() {
        let launches = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicUsize::new(0));
        let launches_cl = Arc::clone(&launches);
        let stopped_cl = Arc::clone(&stopped);

        let service = ModelService::with_launcher(
            ModelCapability::Translation,
            fast_policy(),
            ClosureLauncher {
                launch_fn: move || {
                    launches_cl.fetch_add(1, Ordering::SeqCst);
                    let proc = FakeProcess {
                        running: Arc::new(AtomicBool::new(true)),
                        stopped: Arc::clone(&stopped_cl),
                    };
                    std::future::ready(Ok(vec![Box::new(proc) as BoxedProcess]))
                },
            },
        );

        let lease = service.acquire().await.unwrap();
        assert_eq!(launches.load(Ordering::SeqCst), 1);

        // While lease is held, idle eviction must never fire.
        tokio::time::sleep(Duration::from_millis(140)).await;
        assert_eq!(stopped.load(Ordering::Relaxed), 0);

        // Once released, service unloads after idle_timeout.
        drop(lease);
        tokio::time::timeout(Duration::from_secs(2), async {
            while stopped.load(Ordering::Relaxed) < 1 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("idle model should be unloaded");

        // Subsequent acquire transparently wakes the model up again.
        let _lease2 = service.acquire().await.unwrap();
        assert_eq!(launches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn recovery_reaps_exited_process_while_active_and_bounds_repeated_crashes() {
        let launches = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicUsize::new(0));
        let current_running = Arc::new(Mutex::new(Arc::new(AtomicBool::new(true))));

        let launches_cl = Arc::clone(&launches);
        let stopped_cl = Arc::clone(&stopped);
        let running_slot = Arc::clone(&current_running);

        let service = ModelService::with_launcher(
            ModelCapability::Asr,
            ServicePolicy {
                idle_timeout: Duration::from_secs(30),
                ..fast_policy()
            },
            ClosureLauncher {
                launch_fn: move || {
                    launches_cl.fetch_add(1, Ordering::SeqCst);
                    let flag = Arc::new(AtomicBool::new(true));
                    *running_slot.lock().unwrap() = Arc::clone(&flag);
                    let proc = FakeProcess {
                        running: flag,
                        stopped: Arc::clone(&stopped_cl),
                    };
                    std::future::ready(Ok(vec![Box::new(proc) as BoxedProcess]))
                },
            },
        );

        let _lease = service.acquire().await.unwrap();
        assert_eq!(launches.load(Ordering::SeqCst), 1);

        // Simulate first unexpected child exit -> auto-recovers.
        current_running
            .lock()
            .unwrap()
            .store(false, Ordering::Release);
        tokio::time::timeout(Duration::from_secs(2), async {
            while launches.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("active model should auto-recover after first crash");
        assert_eq!(stopped.load(Ordering::Relaxed), 1);

        // Simulate immediate second crash within crash_window -> must NOT crash-loop.
        current_running
            .lock()
            .unwrap()
            .store(false, Ordering::Release);
        tokio::time::timeout(Duration::from_secs(2), async {
            while stopped.load(Ordering::Relaxed) < 2 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("second crashed process should be reaped");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            launches.load(Ordering::SeqCst),
            2,
            "do not enter a background crash loop"
        );
    }

    #[tokio::test]
    async fn transient_wake_launch_failure_retries_once_and_recovers() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_cl = Arc::clone(&attempts);

        let service = ModelService::with_launcher(
            ModelCapability::Translation,
            ServicePolicy {
                idle_timeout: Duration::from_secs(30),
                wake_retry_delay: Duration::from_millis(20),
                ..fast_policy()
            },
            ClosureLauncher {
                launch_fn: move || {
                    let n = attempts_cl.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        std::future::ready(Err("CUDA driver still waking up".into()))
                    } else {
                        let proc = FakeProcess {
                            running: Arc::new(AtomicBool::new(true)),
                            stopped: Default::default(),
                        };
                        std::future::ready(Ok(vec![Box::new(proc) as BoxedProcess]))
                    }
                },
            },
        );

        let _lease = service.acquire().await.expect("wake retry should succeed");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }
}
