//! Plugin activation policy, bounded crash recovery, and deferred startup calls.
use crate::system_metrics::MetricsDemand;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use xrtranslate_plugin::{Manifest, host::Process};

const HEALTHY_UPTIME: Duration = Duration::from_secs(2);
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const MAX_RESTARTS_PER_WINDOW: usize = 2;
const MAX_QUEUED_CALLS: usize = 64;
const QUEUED_OPERATION_ID_BIT: u64 = 1 << 62;

static NEXT_QUEUED_OPERATION_ID: AtomicU64 = AtomicU64::new(QUEUED_OPERATION_ID_BIT);

/// Determines whether a plugin waits for explicit page or tool use instead of
/// launching with the application.
pub(super) fn runs_on_demand(manifest: &Manifest) -> bool {
    if manifest.on_demand {
        return true;
    }
    manifest.page
        && manifest.subscriptions.iter().all(|topic| {
            matches!(
                topic.as_str(),
                "host.services"
                    | "host.context"
                    | "bookmarks.revision"
                    | "guide.context"
                    | "plugin.state"
            )
        })
}

/// Reads a running plugin's public `state["system_metrics"]` demand declaration.
/// Subscribers that have not adopted the capability field receive the full feed
/// once their initial state has settled, preserving compatibility with older builds.
pub(super) fn state_metrics_demand(state: &Value, started_at: Option<Instant>) -> MetricsDemand {
    if let Some(declared) = state.get("system_metrics") {
        return serde_json::from_value::<MetricsDemand>(declared.clone())
            .unwrap_or(MetricsDemand::ALL);
    }
    if !state.is_null() || started_at.is_some_and(|at| at.elapsed() >= Duration::from_millis(500)) {
        MetricsDemand::ALL
    } else {
        MetricsDemand::default()
    }
}

#[derive(Default)]
pub(super) struct RestartPolicy {
    started_at: Option<Instant>,
    restart_after: Option<Instant>,
    crashes: VecDeque<Instant>,
}

impl RestartPolicy {
    pub const fn started_at(&self) -> Option<Instant> {
        self.started_at
    }

    pub const fn restart_after(&self) -> Option<Instant> {
        self.restart_after
    }

    pub fn is_ready(&self, now: Instant) -> bool {
        self.restart_after.is_none_or(|ready_at| now >= ready_at)
    }

    pub fn mark_started(&mut self, now: Instant) {
        self.started_at = Some(now);
        self.restart_after = None;
    }

    pub fn mark_stopped(&mut self, reset_budget: bool) {
        self.started_at = None;
        if reset_budget {
            self.restart_after = None;
            self.crashes.clear();
        }
    }

    pub fn schedule_after_crash(&mut self, now: Instant) -> Option<Duration> {
        let was_healthy = self
            .started_at
            .is_some_and(|at| now.saturating_duration_since(at) >= HEALTHY_UPTIME);
        if !was_healthy {
            self.restart_after = None;
            return None;
        }
        while self
            .crashes
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= CRASH_WINDOW)
        {
            self.crashes.pop_front();
        }
        if self.crashes.len() >= MAX_RESTARTS_PER_WINDOW {
            self.restart_after = None;
            return None;
        }
        self.crashes.push_back(now);
        let backoff = if self.crashes.len() == 1 {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(3)
        };
        self.restart_after = Some(now + backoff);
        Some(backoff)
    }
}

enum DeferredOperation {
    Waiting(ui_director::ToolCall),
    Dispatched(u64),
    Failed(String),
}

#[derive(Default)]
pub(super) struct CallQueue {
    invocations: Vec<ui_director::ToolCall>,
    operations: BTreeMap<u64, DeferredOperation>,
}

impl CallQueue {
    pub fn push_invocation(&mut self, call: ui_director::ToolCall) -> Result<(), String> {
        if self.invocations.len() >= MAX_QUEUED_CALLS {
            return Err("Too many pending plugin operations".into());
        }
        self.invocations.push(call);
        Ok(())
    }

    pub fn push_operation(&mut self, call: ui_director::ToolCall) -> Result<u64, String> {
        if self.operations.len() >= MAX_QUEUED_CALLS {
            return Err("Too many pending plugin operations".into());
        }
        let id = NEXT_QUEUED_OPERATION_ID.fetch_add(1, Ordering::Relaxed);
        self.operations.insert(id, DeferredOperation::Waiting(call));
        Ok(id)
    }

    pub fn contains_operation(&self, id: u64) -> bool {
        self.operations.contains_key(&id)
    }

    pub fn fail_all(&mut self, message: &str) {
        self.invocations.clear();
        for op in self.operations.values_mut() {
            *op = DeferredOperation::Failed(message.to_owned());
        }
    }

    pub fn clear(&mut self) {
        self.invocations.clear();
        self.operations.clear();
    }

    pub fn flush(&mut self, plugin: &str, process: &mut Process, commands: &mut Vec<(String, u64)>) {
        for call in std::mem::take(&mut self.invocations) {
            match process.request(&call.name, call.arguments) {
                Ok(request_id) => commands.push((plugin.to_owned(), request_id)),
                Err(error) => {
                    log::warn!("Plugin {plugin} deferred invoke {}: {error}", call.name);
                }
            }
        }
        for op in self.operations.values_mut() {
            if let DeferredOperation::Waiting(call) = op {
                *op = match process.request(&call.name, call.arguments.clone()) {
                    Ok(request_id) => DeferredOperation::Dispatched(request_id),
                    Err(error) => DeferredOperation::Failed(error),
                };
            }
        }
    }

    pub fn cancel_operation(&mut self, id: u64, mut process: Option<&mut Process>) -> Value {
        if let Some(DeferredOperation::Dispatched(real_id)) = self.operations.remove(&id)
            && let Some(process) = process.as_mut()
        {
            process.cancel(real_id);
        }
        json!({"cancelled": true})
    }

    pub fn poll_operation(
        &mut self,
        id: u64,
        plugin_error: Option<&str>,
        process: Option<&mut Process>,
        pending_receipt: impl FnOnce() -> Value,
    ) -> ui_director::ToolResult {
        match self.operations.get(&id) {
            Some(DeferredOperation::Waiting(_)) => {
                if let Some(error) = plugin_error {
                    let error = error.to_owned();
                    self.operations.remove(&id);
                    Err(error)
                } else {
                    Ok(pending_receipt())
                }
            }
            Some(DeferredOperation::Failed(_)) => {
                let Some(DeferredOperation::Failed(error)) = self.operations.remove(&id) else {
                    unreachable!()
                };
                Err(error)
            }
            Some(DeferredOperation::Dispatched(real_id)) => {
                let real_id = *real_id;
                let Some(process) = process else {
                    self.operations.remove(&id);
                    return Err("Plugin is stopped".into());
                };
                match process.result(real_id) {
                    Some(result) => {
                        self.operations.remove(&id);
                        result
                    }
                    None => Ok(pending_receipt()),
                }
            }
            None => Err("Unknown plugin operation".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_policy_respects_explicit_on_demand_and_pure_snapshot_pages() {
        let parse = |page: bool, on_demand: bool, subscriptions: &[&str]| -> Manifest {
            serde_json::from_value(json!({
                "id": "sample",
                "min_host_version": "0.4.0",
                "title": {"en": "Sample"},
                "executable": "sample",
                "page": page,
                "on_demand": on_demand,
                "subscriptions": subscriptions,
            }))
            .unwrap()
        };

        assert!(!runs_on_demand(&parse(
            true,
            false,
            &["host.services", "translation.output"]
        )));
        assert!(!runs_on_demand(&parse(false, false, &["plugin.state"])));
        assert!(!runs_on_demand(&parse(false, false, &["host.services"])));

        assert!(runs_on_demand(&parse(
            true,
            false,
            &["host.services", "plugin.state"]
        )));
        assert!(runs_on_demand(&parse(false, true, &["guide.context"])));
        assert!(runs_on_demand(&parse(
            false,
            true,
            &["host.context", "plugin.state"]
        )));
    }

    #[test]
    fn metrics_demand_reads_public_plugin_state_with_legacy_compatibility() {
        assert!(
            state_metrics_demand(&json!({"system_metrics": {"time": false, "cpu": false, "gpu": false}}), None)
                .is_empty()
        );
        assert_eq!(
            state_metrics_demand(
                &json!({"system_metrics": {"time": true, "cpu": false, "gpu": true}}),
                None
            ),
            MetricsDemand {
                time: true,
                cpu: false,
                gpu: true,
            }
        );
        assert_eq!(
            state_metrics_demand(&json!({"legacy_plugin": true}), None),
            MetricsDemand::ALL
        );
        assert!(state_metrics_demand(&Value::Null, Some(Instant::now())).is_empty());
    }

    #[test]
    fn restart_policy_rejects_startup_failures_and_bounds_runtime_crashes() {
        let mut policy = RestartPolicy::default();
        let start = Instant::now();
        policy.mark_started(start);
        assert!(
            policy
                .schedule_after_crash(start + Duration::from_millis(300))
                .is_none()
        );

        policy.mark_started(start);
        let crash_1 = start + Duration::from_secs(5);
        assert_eq!(
            policy.schedule_after_crash(crash_1),
            Some(Duration::from_secs(1))
        );
        policy.mark_started(crash_1 + Duration::from_secs(1));
        let crash_2 = crash_1 + Duration::from_secs(10);
        assert_eq!(
            policy.schedule_after_crash(crash_2),
            Some(Duration::from_secs(3))
        );
        policy.mark_started(crash_2 + Duration::from_secs(3));
        let crash_3 = crash_2 + Duration::from_secs(10);
        assert!(policy.schedule_after_crash(crash_3).is_none());
    }
}
