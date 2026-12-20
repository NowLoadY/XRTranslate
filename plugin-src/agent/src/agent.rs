//! Small headless tool loop. Model access and operation execution are supplied by the host.
type Reply = crossbeam_channel::Receiver<Result<String, xrtranslate_protocol::AskError>>;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use ui_director::{Tool, ToolCall, ToolProvider, ToolResult, arguments, catalog};
use xrtranslate_prompt::{PromptMessage, PromptMessageRole};
#[path = "context.rs"]
mod context;
#[path = "environment.rs"]
mod environment;

// A planning target, not an automatic failure at an arbitrary tool count.
const MAX_STEPS: usize = 64;
const MAX_SAME_FAILURE: usize = 3;
const MAX_FAILURES_WITHOUT_SUCCESS: usize = 12;
const MAX_REQUEST_RETRIES: usize = 2;
pub(crate) const MAX_GOAL_BYTES: usize = 32_000;

#[derive(Default)]
pub(crate) struct AgentPlugin {
    document_notices: std::collections::BTreeMap<String, Value>,
    document_revisions: std::collections::BTreeMap<String, u64>,
    available_tools: Vec<Tool>,
    supports_chat: bool,
    pub(crate) native_tools: bool,
    pub(crate) image_input: bool,
    pub(crate) image_generation: bool,
    input_budget: usize,
    language: String,
    location: ui_director::Location,
    message: Option<String>,
    cleanup: Vec<ToolCall>,
    environment: Option<environment::Environment>,
    context: context::Context,
    run: Option<Run>,
    pub last: Option<Value>,
}

struct Run {
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    scope: Value,
    goal: String,
    tools: Vec<Tool>,
    // Message count identifies the exact history used by the in-flight inference.
    reply: Option<(Reply, usize)>,
    // Preserve the requested operation while the provider supplies its own polling calls.
    waiting: Option<(ToolCall, ToolCall)>,
    cleanup: Option<ToolCall>,
    next_poll: Instant,
    started: Instant,
    steps: usize,
    failures: Failures,
    // The note describes the proposed call. Only its final receipt can confirm it.
    proposed_memory: Option<(String, usize)>,
    request_retries: usize,
    review_jpeg: Option<String>,
    previous_call: String,
    repeats: usize,
}

#[derive(Default)]
struct Failures {
    attempts: usize,
    same_reason: usize,
    last: String,
}

impl Failures {
    fn record(&mut self, source: &str, reason: &str) {
        // Revisions and parser column numbers may change on each retry of the same error.
        let mut key = format!("{source}\n");
        let mut in_number = false;
        for ch in reason.chars().take(512) {
            if ch.is_ascii_digit() {
                if !in_number {
                    key.push('#');
                }
                in_number = true;
            } else {
                key.push(ch);
                in_number = false;
            }
        }
        self.same_reason = if self.last == key {
            self.same_reason + 1
        } else {
            1
        };
        self.last = key;
        self.attempts += 1;
    }

    fn stop_reason(&self) -> Option<&'static str> {
        if self.same_reason >= MAX_SAME_FAILURE {
            Some("Stopped after the same operation repeatedly failed for the same reason")
        } else if self.attempts >= MAX_FAILURES_WITHOUT_SUCCESS {
            Some("Stopped after repeated attempts without a successful operation")
        } else {
            None
        }
    }
}

fn rejected_receipt(value: &Value) -> Option<&str> {
    value
        .get("tool_output")
        .into_iter()
        .chain(std::iter::once(value))
        .find_map(|output| {
            let status = output["status"].as_str().unwrap_or("");
            if let Some(error) = output
                .get("error")
                .filter(|v| !v.is_null() && **v != false && **v != "")
            {
                return Some(
                    error
                        .as_str()
                        .or_else(|| error["message"].as_str())
                        .or_else(|| error["code"].as_str())
                        .unwrap_or("tool error"),
                );
            }
            let detail = output["reason"]
                .as_str()
                .or_else(|| output["message"].as_str())
                .or_else(|| output["code"].as_str());
            if [
                "conflict",
                "failed",
                "error",
                "rejected",
                "cancelled",
                "canceled",
            ]
            .iter()
            .any(|s| status.eq_ignore_ascii_case(s))
            {
                return Some(detail.unwrap_or(status));
            }
            if output["conflict"] == true
                || output["conflict_count"].as_u64().unwrap_or(0) > 0
                || output["conflicts"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
            {
                return Some("conflict");
            }
            if output["applied"] == false || output["ok"] == false || output["success"] == false {
                return Some(
                    detail
                        .or_else(|| output["status"].as_str())
                        .unwrap_or("not applied"),
                );
            }
            (output["changed"] == false).then_some("unchanged")
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    action: NextStep,
    message: Option<String>,
    #[serde(default)]
    memory: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum NextStep {
    Tool(ToolCall),
    Done(String),
}

pub(crate) enum Action {
    Call(ToolCall),
    Finished,
}

/// Read a bounded JPEG from a plugin review session under the application temp root.
fn review_jpeg(tool: &str, path: &std::path::Path) -> Option<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Read;
    let (provider, _) = tool.split_once('.')?;
    xrtranslate_plugin::identifier(provider).ok()?;
    let root = std::env::temp_dir()
        .join("XRTranslate")
        .join("reviews")
        .join(provider)
        .canonicalize()
        .ok()?;
    let path = path.canonicalize().ok()?;
    let mut parts = path.strip_prefix(&root).ok()?.iter().map(|s| s.to_str());
    if !matches!(parts.next(), Some(Some(s)) if s.starts_with("session-"))
        || !matches!(parts.next(), Some(Some(s)) if s.starts_with("review-"))
        || parts.next() != Some(Some("contact-sheet.jpg"))
        || parts.next().is_some()
    {
        return None;
    }
    let mut bytes = Vec::new();
    const LIMIT: u64 = 2 * 1024 * 1024;
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= LIMIT as usize && bytes.starts_with(&[0xff, 0xd8, 0xff]))
        .then(|| STANDARD.encode(bytes))
}

impl Run {
    fn feedback(&mut self, context: &mut context::Context, observation: Value) {
        self.review_jpeg = None;
        let tool = observation["tool"]["name"].as_str().unwrap_or("decision");
        if let Some(error) = observation.get("error") {
            log::warn!(
                "Agent feedback: step={}, tool={tool}, error={error}",
                self.steps
            );
        } else {
            log::info!(
                "Agent feedback: step={}, tool={tool}, result received",
                self.steps
            );
        }
        context.feedback_index = Some(context.messages.len());
        context.push(
            PromptMessageRole::User,
            format!("Tool result (step {}):\n{observation}", self.steps),
        );
    }

    fn permits(&self, call: &ToolCall) -> bool {
        catalog::handles(&call.name)
            || self.tools.iter().any(|tool| {
                tool.name == call.name
                    && (tool.read_only
                        || self.scope.as_object().is_some_and(|scope| {
                            scope
                                .iter()
                                .all(|(key, value)| call.arguments.get(key) == Some(value))
                        }))
            })
    }
}

impl ToolProvider for AgentPlugin {
    fn tools(&self) -> Vec<Tool> {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        serde_json::from_value(manifest["tools"].clone()).unwrap()
    }

    fn call(&mut self, call: &ToolCall) -> ToolResult {
        if call.name == "agent.run" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Start {
                goal: String,
                scope: Value,
            }
            let args: Start = arguments(call)?;
            self.start(args.scope, args.goal)?;
            return Ok(self.status());
        }
        if call.name == "agent.message" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Message {
                message: String,
            }
            self.message(arguments::<Message>(call)?.message)?;
            return Ok(self.status());
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Empty {}
        let _: Empty = arguments(call)?;
        match call.name.as_str() {
            "agent.status" => Ok(self.status()),
            "agent.environment" => Ok(self.environment()),
            "agent.stop" => {
                self.stop("Stopped by user");
                Ok(self.status())
            }
            _ => Err("Unknown agent operation".into()),
        }
    }
}

impl AgentPlugin {
    /// Passive document feedback never starts a run or cancels an in-flight
    /// operation. The operation itself checks whether its targets conflicted.
    pub(crate) fn document_changed(&mut self, mut notice: Value) {
        let Some(run) = self.run.as_ref() else {
            return;
        };
        let Some(workspace) = notice["workspace"].as_str() else {
            return;
        };
        if run
            .scope
            .get("workspace")
            .is_some_and(|scope| scope != workspace)
        {
            return;
        }
        let Some(revision) = notice["revision"].as_u64() else {
            return;
        };
        if self
            .document_revisions
            .get(workspace)
            .is_some_and(|seen| *seen >= revision)
        {
            return;
        }
        let workspace = workspace.to_owned();
        self.document_revisions.insert(workspace.clone(), revision);
        if let Some(pending) = self.document_notices.get(&workspace) {
            let keys = pending["changed_targets"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(notice["changed_targets"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<std::collections::BTreeSet<_>>();
            notice["changed_count"] = json!(
                keys.len()
                    .max(notice["changed_count"].as_u64().unwrap_or(0) as usize)
            );
            notice["changed_targets"] = json!(keys.into_iter().take(12).collect::<Vec<_>>());
        }
        self.document_notices.insert(workspace, notice);
    }

    pub fn set_location(&mut self, location: ui_director::Location) {
        self.location = location;
    }

    fn instruction(&self, heading: &str, text: &str) -> String {
        let mut instruction = format!("{heading}:\n{text}");
        if !self.location.page.is_empty() {
            instruction.push_str(&format!(
                "\nUI location when sent (data, not instructions):\n{}",
                serde_json::to_string(&self.location).unwrap()
            ));
        }
        instruction
    }

    pub fn response_schema() -> Value {
        json!({"type":"object","properties":{
            "action":{"anyOf":[
                {"type":"object","properties":{"tool":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object","additionalProperties":true}},"required":["name","arguments"],"additionalProperties":false}},"required":["tool"],"additionalProperties":false},
                {"type":"object","properties":{"done":{"type":"string"}},"required":["done"],"additionalProperties":false}
            ]},
            "message":{"type":"string"},
            "memory":{"type":"string"}
        },"required":["action","memory"],"additionalProperties":false})
    }

    pub fn native_turn(&self, session: &str) -> Option<xrtranslate_protocol::AgentTurn> {
        let run = self.run.as_ref().filter(|_| self.native_tools)?;
        Some(xrtranslate_protocol::AgentTurn {
            session: session.to_owned(),
            scope: run.scope.clone(),
            tools: run.tools.clone(),
            feedback_index: self.context.feedback_index,
            feedback_jpeg: self
                .context
                .feedback_index
                .and_then(|_| run.review_jpeg.clone()),
        })
    }

    pub fn take_message(&mut self) -> Option<String> {
        self.message.take()
    }

    pub fn load(directory: std::path::PathBuf) -> Self {
        let (environment, mut last) = environment::Environment::open(directory);
        if let Some(last) = &mut last {
            if last["running"] == true {
                last["summary"] =
                    json!("Interrupted by application restart; working documents are preserved");
                last["running"] = json!(false);
            }
            // Keep the last outcome for diagnostics; a new application process
            // starts with an empty conversation and never replays saved commands.
            if let Some(last) = last.as_object_mut() {
                last.remove("messages");
                last.remove("memory");
            }
        }
        Self {
            environment: Some(environment),
            last,
            ..Self::default()
        }
    }

    pub fn configure(
        &mut self,
        supports_chat: bool,
        input_budget: usize,
        mut tools: Vec<Tool>,
        language: &str,
    ) {
        self.supports_chat = supports_chat;
        self.input_budget = input_budget;
        self.language = language.into();
        if self.image_generation {
            tools.extend([crate::skills::tool(), crate::imagegen::tool()]);
        }
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        if !supports_chat && self.active() {
            self.stop("The selected model does not support general chat");
        }
        if self.run.as_ref().is_some_and(|run| {
            run.tools
                .iter()
                .any(|needed| !tools.iter().any(|available| available.name == needed.name))
        }) {
            self.stop("An operation provider was disabled");
        }
        self.available_tools = tools;
    }

    pub fn take_cleanup(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.cleanup)
    }
    pub fn environment(&self) -> Value {
        let mut snapshot = self.run.as_ref().map_or_else(
            || self.last.clone().unwrap_or(json!({"running":false})),
            |run| {
                json!({
                    "running": true, "scope": run.scope, "goal": run.goal,
                    "steps": run.steps, "operation": run.waiting.as_ref().map(|(requested, _)| requested),
                })
            },
        );
        snapshot["memory"] = json!(self.context.memory);
        snapshot["messages"] = json!(self.context.messages);
        snapshot
    }
    fn checkpoint(&self) {
        if let Some(environment) = &self.environment {
            environment.save(self.environment());
        }
    }
    pub fn active(&self) -> bool {
        self.run.is_some()
    }
    pub fn cancellation(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.run.as_ref().map(|run| run.cancel.clone())
    }
    pub fn status(&self) -> Value {
        self.run.as_ref().map_or_else(
            || json!({"running": false, "last": self.last}),
            |run| {
                json!({
                    "running": true, "scope": run.scope, "steps": run.steps,
                    "step_target": MAX_STEPS, "operation": run.waiting.as_ref().map(|(requested, _)| requested),
                    "elapsed_seconds": run.started.elapsed().as_secs(),
                })
            },
        )
    }
    pub fn start(&mut self, scope: Value, goal: String) -> Result<(), String> {
        if self.active() {
            return Err("An agent is already running; stop it before starting another".into());
        }
        if !self.supports_chat {
            return Err("The selected model does not support general chat".into());
        }
        if goal.trim().is_empty() || goal.len() > MAX_GOAL_BYTES {
            return Err(format!("Supply a goal of 1 to {MAX_GOAL_BYTES} bytes"));
        }
        let fields = scope.as_object().ok_or("Scope must be an object")?;
        let own_tools = self.tools();
        let mut scope_matched = fields.is_empty();
        let tools: Vec<_> = self
            .available_tools
            .iter()
            .filter(|tool| {
                if own_tools.iter().any(|own| own.name == tool.name) {
                    return false;
                }
                let matches_scope = fields
                    .keys()
                    .all(|key| tool.input_schema["properties"].get(key).is_some());
                scope_matched |= matches_scope;
                tool.read_only || matches_scope
            })
            .cloned()
            .map(|mut tool| {
                if !tool.read_only
                    && let Some(properties) = tool.input_schema["properties"].as_object_mut()
                {
                    properties.retain(|name, _| !fields.contains_key(name));
                }
                if let Some(required) = tool.input_schema["required"].as_array_mut() {
                    required
                        .retain(|name| !name.as_str().is_some_and(|key| fields.contains_key(key)));
                }
                tool
            })
            .collect();
        if tools.is_empty() || !scope_matched {
            return Err("No tools accept this scope".into());
        }
        let instruction = self.instruction("User instruction", &goal);
        let common = include_str!("instructions.md").trim();
        let skill_inventory =
            crate::skills::inventory(tools.iter().any(|tool| tool.name == crate::imagegen::TOOL));
        let task = format!("{instruction}\n{skill_inventory}");
        let (rules, task) = if self.native_tools {
            // Keep the developer prefix identical across goals. Scope remains enforced locally.
            (
                format!("{common}\n\n{}", include_str!("native-protocol.md").trim()),
                format!(
                    "UI language: {}\nCurrent execution scope: {scope}\n{task}",
                    self.language
                ),
            )
        } else {
            // Keep static instructions and discovery schemas in the prefix; place
            // changing language, scope, and namespace counts in the appended user turn.
            (
                format!(
                    "{common}\n\n{}\nDiscovery operations (shared with the application CLI): {}",
                    include_str!("text-protocol.md").trim(),
                    serde_json::to_string(&catalog::tools()).unwrap()
                ),
                format!(
                    "UI language: {}\nCurrent execution scope: {scope}\nAvailable namespaces (operation counts): {}\n{task}",
                    self.language,
                    serde_json::to_string(&catalog::namespaces(&tools)).unwrap(),
                ),
            )
        };
        self.context.begin(rules, task, self.input_budget)?;
        log::info!(
            "Agent execution started: goal_bytes={}, tools={}, input_budget={}, conversation_messages={}",
            goal.len(),
            tools.len(),
            self.input_budget,
            self.context.messages.len(),
        );
        self.document_notices.clear();
        self.last = None;
        self.message = None;
        self.run = Some(Run {
            cancel: Default::default(),
            scope,
            goal,
            tools,
            reply: None,
            waiting: None,
            cleanup: None,
            next_poll: Instant::now(),
            started: Instant::now(),
            steps: 0,
            failures: Failures::default(),
            proposed_memory: None,
            request_retries: 0,
            review_jpeg: None,
            previous_call: String::new(),
            repeats: 0,
        });
        self.checkpoint();
        Ok(())
    }

    pub fn message(&mut self, message: String) -> Result<(), String> {
        if !self.active() {
            return self.start(json!({}), message);
        }
        let message = message.trim();
        if message.is_empty() || message.len() > MAX_GOAL_BYTES {
            return Err(format!(
                "Supply an instruction of 1 to {MAX_GOAL_BYTES} bytes"
            ));
        }
        let instruction = self.instruction("User follow-up instruction", message);
        let run = self.run.as_mut().unwrap();
        self.context.instruct(instruction);
        // A human correction starts a new attempt, without resetting the task budget.
        run.failures = Failures::default();
        run.request_retries = 0;
        run.repeats = 0;
        run.previous_call.clear();
        log::info!(
            "Agent instruction received: step={}, bytes={}, model_pending={}, tool_pending={}",
            run.steps,
            message.len(),
            run.reply.is_some(),
            run.waiting.is_some()
        );
        self.checkpoint();
        Ok(())
    }

    pub fn stop(&mut self, reason: &str) -> Option<Value> {
        self.finish(reason, false)
    }

    fn finish(&mut self, reason: &str, completed: bool) -> Option<Value> {
        let run = self.run.take()?;
        self.document_notices.clear();
        run.cancel.store(true, std::sync::atomic::Ordering::Release);
        if completed {
            log::info!("Agent finished after {} steps: {reason}", run.steps);
        } else {
            log::warn!("Agent failed after {} steps: {reason}", run.steps);
            if reason != "Stopped by user" && !reason.trim().is_empty() && self.message.is_none() {
                self.message = Some(format_failure_message(reason, &self.language));
            }
        }
        let result = json!({"running":false,"completed":completed,"scope":run.scope,"goal":run.goal,"steps":run.steps,"summary":reason,"cancel_requested":run.cleanup});
        self.context.push(
            PromptMessageRole::User,
            format!("Execution ended (data):\n{result}"),
        );
        self.cleanup.extend(run.cleanup);
        self.last = Some(result.clone());
        self.checkpoint();
        Some(result)
    }
    pub fn observe(&mut self, call: &ToolCall, result: ToolResult) {
        self.observe_with_image(call, result, None)
    }

    pub(crate) fn observe_with_image(
        &mut self,
        call: &ToolCall,
        result: ToolResult,
        mut image: Option<String>,
    ) {
        let Some(run) = &mut self.run else {
            return;
        };
        let waiting = run.waiting.take();
        let call = waiting.as_ref().map_or(call, |(requested, _)| requested);
        match result {
            Ok(value) => {
                let rejected = rejected_receipt(&value);
                let polling = value
                    .get("tool_output")
                    .filter(|output| output.get("pending").is_some())
                    .unwrap_or(&value);
                if rejected.is_none()
                    && let Some(pending) = polling.get("pending")
                {
                    let pending = serde_json::from_value::<ToolCall>(pending.clone());
                    let cancel = serde_json::from_value::<ToolCall>(polling["cancel"].clone());
                    let (Ok(pending), Ok(cancel)) = (pending, cancel) else {
                        self.observe(
                            call,
                            Err("Operation returned an invalid wait/cancel receipt".into()),
                        );
                        return;
                    };
                    if !run.permits(&pending) || !run.permits(&cancel) {
                        self.observe(
                            call,
                            Err("Operation receipt is outside the fixed scope".into()),
                        );
                        return;
                    }
                    let started_waiting = waiting.is_none();
                    run.waiting = Some((call.clone(), pending));
                    run.cleanup = Some(cancel);
                    run.next_poll = Instant::now() + Duration::from_millis(250);
                    if started_waiting {
                        self.checkpoint();
                    }
                    return;
                }
                run.cleanup = None;
                let mut receipt = json!({"tool":{"name":call.name},"result":value});
                let proposed = run.proposed_memory.take();
                if let Some(reason) = rejected {
                    run.failures.record(&call.name, reason);
                    if proposed.is_some() {
                        receipt["memory"] = json!("discarded");
                    }
                } else {
                    run.failures = Failures::default();
                    if let Some((note, through)) = proposed {
                        self.context.remember_through(Some(note), through);
                    }
                }
                if call.name == crate::imagegen::TOOL {
                    receipt["image_input"] = json!(if image.is_some() {
                        "attached"
                    } else {
                        "text_only"
                    });
                } else {
                    let result = &receipt["result"];
                    let output = result.get("tool_output").unwrap_or(result);
                    if let Some(path) = output["contact_sheet"].as_str() {
                        let status = if self.image_input && self.native_tools {
                            image = review_jpeg(&call.name, std::path::Path::new(path));
                            if image.is_some() {
                                "attached"
                            } else {
                                "unavailable"
                            }
                        } else {
                            "text_only"
                        };
                        receipt["image_input"] = json!(status);
                    }
                }
                run.feedback(&mut self.context, receipt);
                run.review_jpeg = image;
            }
            Err(error) => {
                self.cleanup.extend(run.cleanup.take());
                run.failures.record(&call.name, &error);
                let mut receipt = json!({"tool":{"name":call.name},"error":error});
                if run.proposed_memory.take().is_some() {
                    receipt["memory"] = json!("discarded");
                }
                run.feedback(&mut self.context, receipt);
            }
        }
        self.checkpoint();
    }

    pub fn poll(&mut self, mut request: impl FnMut(Vec<PromptMessage>) -> Reply) -> Option<Action> {
        let run = self.run.as_mut()?;
        let reason = if run.started.elapsed() > Duration::from_secs(1200) {
            Some("Time budget reached")
        } else {
            run.failures.stop_reason()
        };
        if let Some(reason) = reason {
            return self.stop(reason).map(|_| Action::Finished);
        }
        if let Some((_, call)) = &run.waiting {
            return (Instant::now() >= run.next_poll).then(|| Action::Call(call.clone()));
        }
        if let Some((reply, message_count)) = &run.reply {
            let answer = match reply.try_recv() {
                Ok(answer) => answer,
                Err(crossbeam_channel::TryRecvError::Empty) => return None,
                Err(_) => Err("Model request was interrupted".into()),
            };
            let superseded = self.context.messages.len() != *message_count;
            run.reply = None;
            if superseded {
                // This reply has not seen the correction: neither its action nor its
                // progress note may consume or summarize the new user instructions.
                log::info!("Agent skipped an outdated decision after a user instruction");
                self.checkpoint();
                return None;
            }
            if !matches!(&answer, Err(error) if error.retryable) {
                run.request_retries = 0;
            }
            let answer = match answer {
                Ok(answer) => answer,
                Err(error) if error.retryable && run.request_retries < MAX_REQUEST_RETRIES => {
                    run.request_retries += 1;
                    run.next_poll =
                        Instant::now() + Duration::from_secs(run.request_retries as u64);
                    log::warn!(
                        "Agent inference retry {}/{}: {}",
                        run.request_retries,
                        MAX_REQUEST_RETRIES,
                        error.error
                    );
                    return None;
                }
                Err(error) if error.invalid_output => {
                    run.failures.record("model output", &error.error);
                    run.feedback(&mut self.context, json!({"error":error.error,
                        "next":"Nothing ran. Retry with the smallest complete operation. Split a large edit into related batches and use each returned revision."}));
                    return None;
                }
                Err(error) => return self.stop(&error.error).map(|_| Action::Finished),
            };
            run.review_jpeg = None;
            self.context
                .push(PromptMessageRole::Assistant, answer.clone());
            let answer = answer.trim();
            let answer = answer
                .strip_prefix("```json")
                .or_else(|| answer.strip_prefix("```"))
                .and_then(|text| text.trim_end().strip_suffix("```"))
                .unwrap_or(answer)
                .trim();
            let decision = serde_json::from_str::<Decision>(answer);
            match decision {
                Ok(decision) => {
                    let message = decision.message.filter(|text| !text.trim().is_empty());
                    let call = match decision.action {
                        NextStep::Done(done) => {
                            if !self.document_notices.is_empty() {
                                // Reconsider completion using edits that arrived
                                // during inference, without cancelling useful tools.
                                run.feedback(&mut self.context, json!({"accepted":false, "reason":"Newer document edits need review.","memory":"discarded"}));
                                return None;
                            }
                            self.context.remember(decision.memory);
                            self.message = Some(message.unwrap_or_else(|| done.clone()));
                            return self.finish(&done, true).map(|_| Action::Finished);
                        }
                        NextStep::Tool(mut call) => {
                            if !catalog::handles(&call.name)
                                && let Some(args) = call.arguments.as_object_mut()
                                && let Some(scope) = run.scope.as_object()
                            {
                                let declared = self
                                    .available_tools
                                    .iter()
                                    .find(|tool| tool.name == call.name);
                                for (name, value) in scope {
                                    if declared.is_some_and(|tool| {
                                        tool.input_schema["properties"].get(name).is_some()
                                    }) {
                                        args.entry(name).or_insert_with(|| value.clone());
                                    }
                                }
                            }
                            call
                        }
                    };
                    let allowed = run.permits(&call);
                    if allowed {
                        self.message = message;
                        let signature = serde_json::to_string(&call).unwrap();
                        run.repeats = if signature == run.previous_call {
                            run.repeats + 1
                        } else {
                            0
                        };
                        run.previous_call = signature;
                        if run.repeats >= 3 {
                            return self
                                .stop("Stopped after repeated identical operations")
                                .map(|_| Action::Finished);
                        }
                        run.proposed_memory = decision
                            .memory
                            .filter(|note| !note.trim().is_empty())
                            .map(|note| (note, self.context.messages.len()));
                        log::info!("Agent operation: step={}, tool={}", run.steps, call.name);
                        if catalog::handles(&call.name) {
                            let result = catalog::call(&run.tools, &call);
                            self.observe(&call, result);
                            return None;
                        }
                        if call.name == crate::skills::READ {
                            self.observe(&call, crate::skills::read(&call));
                            return None;
                        }
                        return Some(Action::Call(call));
                    }
                    run.failures
                        .record(&call.name, "outside the available operations or scope");
                    run.feedback(&mut self.context, json!({"error":"Choose an available operation. The executor supplies the exact supplied scope; a different target cannot be used.","memory":"discarded"}));
                }
                Err(error) => {
                    run.failures.record("decision", &error.to_string());
                    run.feedback(&mut self.context, json!({"error":format!("No operation was executed. Invalid decision: {error}. Return one JSON object with action containing only tool or done. Put memory and optional message alongside action. Retry a large edit in smaller complete batches.")}));
                }
            }
            return None;
        }
        if Instant::now() < run.next_poll {
            return None;
        }
        if !self.document_notices.is_empty() {
            let notices = std::mem::take(&mut self.document_notices)
                .into_values()
                .collect::<Vec<_>>();
            self.context.push(PromptMessageRole::User, format!(
                "Live user edits (data): {}. Changes already applied (may include timeline timing ripples as well as manual edits). Re-read affected targets for the latest revision; preserve intentional user wording/cuts, while still fixing unedited recognition or translation errors without restarting the task.",
                serde_json::to_string(&notices).unwrap()));
        }
        let messages = match self.context.prepare() {
            Ok(messages) => messages,
            Err(error) => return self.stop(&error).map(|_| Action::Finished),
        };
        run.steps += 1;
        run.reply = Some((request(messages), self.context.messages.len()));
        self.checkpoint();
        None
    }
}

fn format_failure_message(reason: &str, language: &str) -> String {
    let mut detail = reason.trim();
    if let Some(rest) = detail.strip_prefix("Ask failed:") {
        detail = rest.trim();
    }
    if let Some(rest) = detail.strip_prefix("inference request to ")
        && let Some((_, after)) = rest.split_once(" failed:")
    {
        detail = after.trim();
    }
    let prefix = match language {
        "中文" | "Chinese" => "出错了：",
        "日本語" | "Japanese" => "エラー：",
        "한국어" | "Korean" => "오류: ",
        "Русский" | "Russian" => "Ошибка: ",
        _ => "Error: ",
    };
    format!("{prefix}{detail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_pixels_follow_model_capabilities_and_stay_out_of_the_transcript() {
        let root = std::env::temp_dir()
            .join("XRTranslate")
            .join("reviews")
            .join("sample");
        std::fs::create_dir_all(&root).unwrap();
        let session = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(root)
            .unwrap();
        let review = tempfile::Builder::new()
            .prefix("review-")
            .tempdir_in(session.path())
            .unwrap();
        let path = review.path().join("contact-sheet.jpg");
        std::fs::write(&path, [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        let mut agent = AgentPlugin {
            native_tools: true,
            ..Default::default()
        };
        agent.configure(
            true,
            8192,
            vec![Tool::new("sample.preview", "Review", json!({}), &[])],
            "English",
        );
        agent.start(json!({}), "Review a frame".into()).unwrap();
        let call = ToolCall {
            name: "sample.preview".into(),
            arguments: json!({}),
        };
        for enabled in [true, false] {
            agent.image_input = enabled;
            agent.observe(&call, Ok(json!({"contact_sheet":path})));
            let jpeg = agent.native_turn("trial").unwrap().feedback_jpeg;
            assert_eq!(jpeg.as_deref(), enabled.then_some("/9j/2Q=="));
            let message = &agent.context.messages.last().unwrap().content;
            assert!(!message.contains("/9j/"));
            assert!(message.contains(if enabled { "attached" } else { "text_only" }));
        }
        assert!(review_jpeg("another.preview", &path).is_none());
        assert!(review_jpeg("sample.preview", &std::env::current_exe().unwrap()).is_none());
    }

    #[test]
    fn global_goals_use_plugin_operations_and_recover_rejected_model_output() {
        let mut agent = AgentPlugin::default();
        assert!(agent.start(json!({}), "Review".into()).is_err());
        agent.configure(
            true,
            8192,
            vec![
                Tool::new("alpha.inspect", "Inspect state", json!({}), &[]).read_only(),
                Tool::new("beta.update", "Update state", json!({}), &[]),
            ],
            "中文",
        );
        agent
            .start(json!({}), "Inspect and improve the task".into())
            .unwrap();
        assert_eq!(agent.run.as_ref().unwrap().tools.len(), 2);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let context = agent.context.messages.clone();
        for _ in 0..MAX_REQUEST_RETRIES {
            agent.poll(|messages| {
                assert_eq!(messages, context, "retry must not duplicate history");
                rx.clone()
            });
            tx.send(Err(xrtranslate_protocol::AskError {
                error: "timeout: operation timed out".into(),
                invalid_output: false,
                retryable: true,
            }))
            .unwrap();
            assert!(
                agent
                    .poll(|_| panic!("consume the failure first"))
                    .is_none()
            );
            assert_eq!(agent.context.messages, context);
            assert!(agent.poll(|_| panic!("wait before retrying")).is_none());
            agent.run.as_mut().unwrap().next_poll = Instant::now();
        }
        agent.poll(|_| rx.clone());
        tx.send(Err(xrtranslate_protocol::AskError {
            error: "Return one text decision".into(),
            invalid_output: true,
            retryable: false,
        }))
        .unwrap();
        assert!(agent.poll(|_| panic!()).is_none());
        assert!(agent.active());
        assert_eq!(agent.run.as_ref().unwrap().request_retries, 0);
        agent.poll(|messages| {
            assert_eq!(
                messages.len(),
                3,
                "a failed generation is not assistant history"
            );
            assert!(messages[2].content.contains("Return one text decision"));
            rx.clone()
        });
        tx.send(Ok(json!({"action":{"tool":{"name":"alpha.inspect","arguments":{}},"done":"Complete"},"memory":"Complete","message":"已经完成。"}).to_string())).unwrap();
        assert!(agent.poll(|_| panic!()).is_none());
        assert!(
            agent.take_message().is_none(),
            "invalid decisions must not speak"
        );
        assert!(agent.context.memory.is_empty());
        agent.poll(|messages| {
            assert!(
                messages
                    .last()
                    .unwrap()
                    .content
                    .contains("No operation was executed")
            );
            rx.clone()
        });
        let update = "正在检查状态。".repeat(40);
        tx.send(Ok(json!({"action":{"tool":{"name":"alpha.inspect","arguments":{}}},"memory":"Inspecting initial state","message":update}).to_string())).unwrap();
        assert!(
            matches!(agent.poll(|_| panic!()), Some(Action::Call(call)) if call.name == "alpha.inspect")
        );
        assert_eq!(agent.take_message().as_deref(), Some(update.as_str()));
        assert!(agent.take_message().is_none());
        let cancel = agent.cancellation().unwrap();
        agent.configure(false, 8192, Vec::new(), "中文");
        assert!(!agent.active());
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(agent.last.as_ref().unwrap()["completed"], false);
    }

    fn agent() -> AgentPlugin {
        let mut plugin = AgentPlugin::default();
        plugin.configure(
            true,
            16_000,
            ["test.read", "test.cancel"]
                .into_iter()
                .map(|name| {
                    Tool::new(
                        name,
                        "fixture operation",
                        json!({"document":{"type":"string"}}),
                        &["document"],
                    )
                })
                .collect(),
            "English",
        );
        plugin
            .start(json!({"document":"one"}), "Review this document".into())
            .unwrap();
        plugin
    }

    fn propose(agent: &mut AgentPlugin, number: usize, note: &str) -> ToolCall {
        let (tx, rx) = crossbeam_channel::bounded(1);
        assert!(agent.poll(|_| rx.clone()).is_none());
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{"page":number}}},
            "memory":note})
            .to_string(),
        ))
        .unwrap();
        let Some(Action::Call(call)) = agent.poll(|_| panic!("consume the proposal")) else {
            panic!("expected an issued operation")
        };
        call
    }

    #[test]
    fn corrected_failures_keep_confirmed_memory_until_an_operation_succeeds() {
        let mut agent = agent();
        let read = propose(&mut agent, 1, "Verified first page");
        assert!(agent.context.memory.is_empty());
        agent.observe(&read, Ok(json!({"page":1})));
        assert_eq!(agent.context.memory, "Verified first page");
        let (tx, rx) = crossbeam_channel::bounded(1);
        agent.poll(|_| rx.clone());
        tx.send(Err(xrtranslate_protocol::AskError {
            error: "Malformed JSON: EOF at line 1 column 10004".into(),
            invalid_output: true,
            retryable: false,
        }))
        .unwrap();
        assert!(agent.poll(|_| panic!()).is_none());
        for (i, result) in [
            Err("Definition: unknown field color".into()),
            Err("A patch needs the revision from your read".into()),
            Ok(json!({"tool_output":{"applied":false,"status":"CONFLICT","revision":4}})),
            Ok(json!({"applied":false,"status":"LIVE_EDITING"})),
            Ok(json!({"changed":false})),
        ]
        .into_iter()
        .enumerate()
        {
            let op = propose(&mut agent, i + 2, "Unconfirmed edit saved");
            assert_eq!(agent.context.memory, "Verified first page");
            agent.observe(&op, result);
            assert_eq!(agent.environment()["memory"], "Verified first page");
            assert!(
                agent
                    .context
                    .messages
                    .last()
                    .unwrap()
                    .content
                    .contains("discarded")
            );
        }
        assert_eq!(agent.run.as_ref().unwrap().failures.attempts, 6);
        let op = propose(&mut agent, 9, "Confirmed revision five");
        agent.observe(
            &op,
            Ok(json!({"tool_output":{"applied":true,"revision":5}})),
        );
        assert_eq!(agent.context.memory, "Confirmed revision five");
        assert_eq!(agent.run.as_ref().unwrap().failures.attempts, 0);
    }

    #[test]
    fn pending_receipts_preserve_one_proposal_through_polling_or_drop_it_on_failure() {
        let mut agent = agent();
        for success in [false, true] {
            let op = propose(
                &mut agent,
                usize::from(success),
                "Asynchronous output verified",
            );
            let polling = json!({"pending":{"name":"test.read","arguments":{"document":"one","page":3}},
                "cancel":{"name":"test.cancel","arguments":{"document":"one"}}});
            agent.observe(&op, Ok(json!({"tool_output":polling})));
            assert!(agent.context.memory.is_empty());
            agent.run.as_mut().unwrap().next_poll = Instant::now();
            let Some(Action::Call(wait)) = agent.poll(|_| panic!("the operation is still running"))
            else {
                panic!()
            };
            agent.observe(&wait, Ok(polling));
            assert!(agent.context.memory.is_empty());
            agent.run.as_mut().unwrap().next_poll = Instant::now();
            let Some(Action::Call(wait)) = agent.poll(|_| panic!()) else {
                panic!()
            };
            if success {
                agent
                    .message("Keep the new user correction".into())
                    .unwrap();
                agent.observe(&wait, Ok(json!({"applied":true})));
                assert_eq!(agent.context.memory, "Asynchronous output verified");
            } else {
                agent.observe(&wait, Err("operation failed".into()));
                assert!(agent.context.memory.is_empty());
            }
        }
    }

    #[test]
    fn the_same_failure_and_a_bounded_series_of_distinct_failures_still_stop() {
        for varied in [false, true] {
            let mut agent = agent();
            let attempts = if varied {
                MAX_FAILURES_WITHOUT_SUCCESS
            } else {
                MAX_SAME_FAILURE
            };
            for n in 0..attempts {
                let op = propose(&mut agent, n, "Unconfirmed");
                let message = if varied {
                    format!("Invalid field {}", char::from(b'a' + n as u8))
                } else {
                    format!("Unexpected argument at line 1 column {}", 11 + n)
                };
                agent.observe(&op, Err(message));
            }
            assert!(matches!(
                agent.poll(|_| panic!("no new model request")),
                Some(Action::Finished)
            ));
            assert_eq!(agent.last.as_ref().unwrap()["completed"], false);
            assert!(agent.context.memory.is_empty());
        }
    }

    #[test]
    fn typed_rejections_use_the_reported_cause_and_accept_normal_read_results() {
        for (receipt, reason) in [
            (
                json!({"tool_output":{"status":"REJECTED","reason":"Missing key"}}),
                "Missing key",
            ),
            (
                json!({"status":"REJECTED","reason":"Invalid range"}),
                "Invalid range",
            ),
            (
                json!({"success":false,"message":"Provider offline"}),
                "Provider offline",
            ),
            (
                json!({"error":{"code":"INVALID","message":"Missing target"}}),
                "Missing target",
            ),
            (json!({"applied":true,"conflict":true}), "conflict"),
            (json!({"status":"cancelled"}), "cancelled"),
        ] {
            assert_eq!(rejected_receipt(&receipt), Some(reason));
        }
        assert_eq!(
            rejected_receipt(&json!({"revision":4,"tool_output":{"error":null,"conflicts":[]}})),
            None
        );
    }

    #[test]
    fn identical_requests_and_wall_time_still_limit_successful_runs() {
        let mut plugin = agent();
        for _ in 0..3 {
            let op = propose(&mut plugin, 1, "Last accepted call");
            plugin.observe(&op, Ok(json!({"verified":true})));
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        plugin.poll(|_| rx.clone());
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{"page":1}}},
            "memory":"Rejected repeat"})
            .to_string(),
        ))
        .unwrap();
        assert!(matches!(plugin.poll(|_| panic!()), Some(Action::Finished)));
        assert_eq!(plugin.context.memory, "Last accepted call");
        assert_eq!(
            plugin.last.as_ref().unwrap()["summary"],
            "Stopped after repeated identical operations"
        );
        let mut plugin = agent();
        plugin.run.as_mut().unwrap().started = Instant::now() - Duration::from_secs(1201);
        assert!(matches!(plugin.poll(|_| panic!()), Some(Action::Finished)));
        assert_eq!(
            plugin.last.as_ref().unwrap()["summary"],
            "Time budget reached"
        );
    }

    #[test]
    fn inference_failure_stops_after_its_retry_budget_or_when_permanent() {
        for retryable in [false, true] {
            let mut agent = agent();
            let (tx, rx) = crossbeam_channel::bounded(1);
            let expected_requests = if retryable {
                MAX_REQUEST_RETRIES + 1
            } else {
                1
            };
            for attempt in 0..expected_requests {
                agent.run.as_mut().unwrap().next_poll = Instant::now();
                agent.poll(|_| rx.clone());
                tx.send(Err(xrtranslate_protocol::AskError {
                    error: "service failure".into(),
                    invalid_output: false,
                    retryable,
                }))
                .unwrap();
                let finished = matches!(agent.poll(|_| panic!()), Some(Action::Finished));
                assert_eq!(finished, attempt + 1 == expected_requests);
            }
            assert!(!agent.active());
            assert_eq!(agent.last.as_ref().unwrap()["summary"], "service failure");
            assert!(agent.poll(|_| panic!("must not retry again")).is_none());
        }
    }

    #[test]
    fn scope_cancellation_and_continuation_beyond_planning_target() {
        let mut agent = agent();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let mut first_request = Vec::new();
        assert!(
            agent
                .poll(|messages| {
                    first_request = messages;
                    rx.clone()
                })
                .is_none()
        );
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{"document":"another"}}}})
                .to_string(),
        ))
        .unwrap();
        assert!(agent.poll(|_| panic!("await reply first")).is_none());
        assert_eq!(agent.run.as_ref().unwrap().failures.attempts, 1);
        assert!(
            agent
                .poll(|messages| {
                    assert_eq!(&messages[..first_request.len()], first_request);
                    assert_eq!(messages.len(), first_request.len() + 2);
                    assert_eq!(messages[2].role, PromptMessageRole::Assistant);
                    assert!(messages[2].content.contains("another"));
                    assert!(
                        messages
                            .last()
                            .unwrap()
                            .content
                            .contains("exact supplied scope")
                    );
                    rx.clone()
                })
                .is_none()
        );
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{}}}}).to_string(),
        ))
        .unwrap();
        let Some(Action::Call(call)) = agent.poll(|_| panic!()) else {
            panic!("valid call must run")
        };
        assert_eq!(call.arguments["document"], "one");
        agent.observe(&call,Ok(json!({"pending":call,"cancel":{"name":"test.cancel","arguments":{"document":"one"}}})));
        agent.stop("Takeover");
        assert_eq!(agent.take_cleanup()[0].name, "test.cancel");
        assert!(
            agent
                .poll(|_| panic!("stopped agent must not request again"))
                .is_none()
        );

        let mut agent = self::agent();
        agent.run.as_mut().unwrap().steps = MAX_STEPS;
        agent.poll(|_| rx.clone());
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{"document":"one"}}}})
                .to_string(),
        ))
        .unwrap();
        let Some(Action::Call(call)) = agent.poll(|_| panic!()) else {
            panic!("a necessary tool call must still run beyond the planning target")
        };
        agent.observe(&call, Ok(json!({"verified":true})));
        agent.poll(|_| rx.clone());
        let outcome = "Reviewed without dropping the rest of the result.\n".repeat(30);
        tx.send(Ok(json!({"action":{"done":outcome}}).to_string()))
            .unwrap();
        assert!(matches!(agent.poll(|_| panic!()), Some(Action::Finished)));
        assert_eq!(agent.last.as_ref().unwrap()["summary"], outcome);
        assert_eq!(agent.take_message().as_deref(), Some(outcome.as_str()));
    }

    #[test]
    fn live_notifications_coalesce_and_keep_inflight_work() {
        let mut agent = agent();
        let (tx, rx) = crossbeam_channel::bounded(1);
        agent.poll(|_| rx.clone());
        agent.document_changed(json!({"workspace":"video","revision":1,"changed_targets":["block:a"],"changed_count":1}));
        agent.document_changed(json!({"workspace":"video","revision":2,"changed_targets":["block:b"],"changed_count":1}));
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{"document":"one"}}}})
                .to_string(),
        ))
        .unwrap();
        let Some(Action::Call(call)) = agent.poll(|_| panic!()) else {
            panic!("user edits must not cancel unrelated work")
        };
        agent.observe(&call, Ok(json!({"ok":true})));
        agent.poll(|messages| {
            let notices = messages
                .iter()
                .filter(|m| m.content.starts_with("Live user edits"))
                .collect::<Vec<_>>();
            assert_eq!(notices.len(), 1);
            assert!(
                notices[0].content.contains("block:a") && notices[0].content.contains("block:b")
            );
            rx.clone()
        });
        agent.document_changed(json!({"workspace":"video","revision":3,"changed_targets":["block:c"],"changed_count":1}));
        let confirmed = agent.context.memory.clone();
        tx.send(Ok(
            json!({"action":{"done":"finished before seeing the edit"},"memory":"Premature completion"}).to_string(),
        ))
        .unwrap();
        assert!(agent.poll(|_| panic!()).is_none());
        assert!(
            agent.active(),
            "new user changes must be considered before completion"
        );
        assert_eq!(agent.context.memory, confirmed);
        agent.poll(|_| rx.clone());
        tx.send(Ok(
            json!({"action":{"done":"Reviewed the latest edit"},"memory":"Latest edit verified"})
                .to_string(),
        ))
        .unwrap();
        assert!(matches!(agent.poll(|_| panic!()), Some(Action::Finished)));
        assert_eq!(agent.context.memory, "Latest edit verified");
        agent.stop("end fixture");
        agent.document_changed(
            json!({"workspace":"video","revision":4,"changed_targets":["block:d"]}),
        );
        assert!(
            !agent.active(),
            "passive notifications never start an idle agent"
        );
    }

    #[test]
    fn conversation_outlives_execution_but_not_the_application() {
        let directory = tempfile::tempdir().unwrap();
        let mut agent = agent();
        agent.environment = Some(environment::Environment::open(directory.path().into()).0);
        let (tx, rx) = crossbeam_channel::bounded(1);
        agent.poll(|_| rx.clone());
        tx.send(Ok(
            json!({"action":{"tool":{"name":"test.read","arguments":{"document":"one"}}}})
                .to_string(),
        ))
        .unwrap();
        let Some(Action::Call(read)) = agent.poll(|_| panic!()) else {
            panic!("expected document read");
        };
        agent.observe(
            &read,
            Ok(json!({"project":"Neuralink","cue":"first-cue","text":"Hello, I how"})),
        );
        agent.poll(|_| rx.clone());
        tx.send(Ok(json!({"action":{"done":"The first cue needs review"},"memory":"Neuralink is document one; first-cue has an incomplete ending. No edits yet."}).to_string())).unwrap();
        let cancellation = agent.cancellation().unwrap();
        assert!(matches!(agent.poll(|_| panic!()), Some(Action::Finished)));
        assert!(!agent.active());
        assert!(cancellation.load(std::sync::atomic::Ordering::Acquire));
        let finished = agent.context.messages.clone();
        let memory = agent.context.memory.clone();
        assert_eq!(agent.environment()["messages"], json!(finished));

        // The same public message operation must continue even after completion.
        agent.set_location(
            serde_json::from_value(json!({
                "page":"Editor", "path":[{"id":"one","label":"Current document"}]
            }))
            .unwrap(),
        );
        agent
            .call(&ToolCall {
                name: "agent.message".into(),
                arguments: json!({"message":"Delete that incomplete ending in the first cue"}),
            })
            .unwrap();
        assert_eq!(&agent.context.messages[1..finished.len()], &finished[1..]);
        assert_eq!(agent.context.messages.len(), finished.len() + 1);
        assert!(
            agent
                .context
                .messages
                .last()
                .unwrap()
                .content
                .contains("\"label\":\"Current document\"")
        );
        assert_eq!(agent.context.memory, memory);
        assert_eq!(agent.status()["scope"], json!({}));
        assert_eq!(agent.run.as_ref().unwrap().steps, 0);
        assert!(!std::sync::Arc::ptr_eq(
            &cancellation,
            &agent.cancellation().unwrap()
        ));
        agent.poll(|messages| {
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m.role == PromptMessageRole::System)
                    .count(),
                1
            );
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m.content.contains("Hello, I how"))
                    .count(),
                1
            );
            assert!(
                messages
                    .last()
                    .unwrap()
                    .content
                    .contains("Delete that incomplete ending")
            );
            rx.clone()
        });
        let cancellation = agent.cancellation().unwrap();
        agent.stop("Stopped by user");
        assert!(cancellation.load(std::sync::atomic::Ordering::Acquire));
        let stopped = agent.context.messages.clone();
        assert!(stopped.last().unwrap().content.contains("Stopped by user"));
        assert_eq!(agent.last.as_ref().unwrap()["completed"], false);

        // Plugin-scoped work shares history too, but only its current scope grants access.
        agent
            .start(json!({"document":"two"}), "Review another project".into())
            .unwrap();
        assert_eq!(&agent.context.messages[..stopped.len()], &stopped[..]);
        assert_eq!(agent.run.as_ref().unwrap().steps, 0);
        assert!(!agent.run.as_ref().unwrap().permits(&read));
        agent.poll(|messages| {
            assert!(
                messages
                    .last()
                    .unwrap()
                    .content
                    .contains("Current execution scope: {\"document\":\"two\"}")
            );
            assert!(messages.iter().any(|m| m.content.contains("Neuralink")));
            assert!(
                messages
                    .iter()
                    .any(|m| m.content.contains("Stopped by user"))
            );
            rx.clone()
        });
        agent.stop("Test finished");
        drop(agent); // Flush diagnostics, just as application shutdown does.
        let saved: Value = serde_json::from_slice(
            &std::fs::read(directory.path().join("environment.json")).unwrap(),
        )
        .unwrap();
        assert!(saved["messages"].to_string().contains("Neuralink"));
        let restarted = AgentPlugin::load(directory.path().into());
        assert!(!restarted.active());
        assert!(restarted.context.messages.is_empty());
        assert!(restarted.context.memory.is_empty());
        assert_eq!(restarted.environment()["messages"], json!([]));
        assert_eq!(restarted.last.as_ref().unwrap()["summary"], "Test finished");
    }

    #[test]
    fn follow_ups_preserve_progress_and_skip_outdated_decisions() {
        let mut agent = agent();
        let prefix = agent.context.messages.clone();
        let cancellation = agent.cancellation().unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let call = json!({"name":"test.read","arguments":{"document":"one"}});
        agent.poll(|_| rx.clone());
        tx.send(Ok(
            json!({"action":{"tool":call},"memory":"Initial review in progress"}).to_string(),
        ))
        .unwrap();
        let Some(Action::Call(operation)) = agent.poll(|_| panic!()) else {
            panic!("expected read");
        };
        agent.observe(&operation, Ok(json!({"result":"First passage reviewed"})));
        let progress = agent.context.memory.clone();

        // Neither a stale tool call nor a stale completion may bypass a correction.
        for (index, action) in [
            json!({"tool":call}),
            json!({"done":"Finished without the update"}),
        ]
        .into_iter()
        .enumerate()
        {
            agent.poll(|_| rx.clone());
            agent.set_location(serde_json::from_value(json!({
                "page":"Editor", "path":[{"id":format!("view-{index}"),"label":"Current document"}]
            })).unwrap());
            let update = ToolCall {
                name: "agent.message".into(),
                arguments: json!({"message":format!("Correction {index}: keep the source text")}),
            };
            agent.call(&update).unwrap();
            let saved = agent.environment();
            assert!(
                saved["messages"]
                    .to_string()
                    .contains(&format!("Correction {index}"))
            );
            tx.send(Ok(
                json!({"action":action,"memory":"Outdated summary","message":"Already finished"})
                    .to_string(),
            ))
            .unwrap();
            assert!(agent.poll(|_| panic!()).is_none());
            assert!(agent.active());
            assert!(agent.take_message().is_none());
            assert_eq!(agent.context.memory, progress);
            assert_eq!(&agent.context.messages[..2], prefix);
            assert!(
                !agent
                    .context
                    .messages
                    .iter()
                    .any(|message| message.content.contains("Outdated summary"))
            );
        }
        let run = agent.run.as_ref().unwrap();
        assert_eq!(run.steps, 3, "follow-ups must not reset execution progress");
        assert_eq!(run.scope, json!({"document":"one"}));
        assert!(std::sync::Arc::ptr_eq(
            &cancellation,
            &agent.cancellation().unwrap()
        ));
        assert!(!cancellation.load(std::sync::atomic::Ordering::Acquire));
        assert!(!run.permits(&ToolCall {
            name: "test.read".into(),
            arguments: json!({"document":"two"})
        }));

        agent.poll(|messages| {
            for index in 0..2 {
                let instruction = messages
                    .iter()
                    .find(|m| m.content.contains(&format!("Correction {index}")))
                    .unwrap();
                assert!(
                    instruction
                        .content
                        .contains(&format!("\"id\":\"view-{index}\""))
                );
                assert_eq!(
                    messages
                        .iter()
                        .filter(|message| message.content.contains(&format!("Correction {index}")))
                        .count(),
                    1
                );
            }
            assert!(
                messages
                    .iter()
                    .any(|message| message.content.contains("First passage reviewed"))
            );
            rx.clone()
        });
        tx.send(Ok(
            json!({"action":{"tool":call},"memory":"First passage reviewed; preserve source text"})
                .to_string(),
        ))
        .unwrap();
        let Some(Action::Call(operation)) = agent.poll(|_| panic!()) else {
            panic!("expected updated read");
        };
        agent.observe(&operation, Ok(json!({"pending":call,"cancel":{"name":"test.cancel","arguments":{"document":"one"}}})));
        agent.message("Keep timestamps too".into()).unwrap();
        assert!(agent.run.as_ref().unwrap().waiting.is_some());
        assert!(
            agent.take_cleanup().is_empty(),
            "a follow-up must not cancel active tools"
        );
        agent.run.as_mut().unwrap().next_poll = Instant::now();
        let Some(Action::Call(wait)) = agent.poll(|_| panic!("wait for the executing tool")) else {
            panic!("expected operation poll");
        };
        agent.observe(&wait, Ok(json!({"result":"Second passage reviewed"})));
        agent.poll(|messages| {
            let instruction = messages
                .iter()
                .position(|message| message.content.contains("Keep timestamps too"))
                .unwrap();
            assert!(
                messages[instruction + 1]
                    .content
                    .contains("Second passage reviewed")
            );
            assert_eq!(
                messages
                    .iter()
                    .filter(|message| message.content.contains("Keep timestamps too"))
                    .count(),
                1
            );
            rx.clone()
        });
        tx.send(Ok(
            json!({"action":{"done":"Reviewed with the corrections"}}).to_string(),
        ))
        .unwrap();
        assert!(matches!(agent.poll(|_| panic!()), Some(Action::Finished)));
        assert!(!agent.active());
    }

    #[test]
    fn discovery_uses_only_the_run_catalog_and_keeps_schemas_out_of_the_prefix() {
        let mut agent = agent();
        let initial = agent.context.messages.clone();
        assert!(initial[0].content.contains("tools.describe"));
        assert!(!initial[0].content.contains("fixture operation"));
        assert!(!initial[0].content.contains("test.read"));
        let (tx, rx) = crossbeam_channel::bounded(1);
        for arguments in [json!({"names":["test.read"]}), json!({"names":["ui.set"]})] {
            agent.poll(|_| rx.clone());
            tx.send(Ok(json!({"action":{"tool":{"name":"tools.describe","arguments":arguments}},"memory":"Inspecting available operations"}).to_string())).unwrap();
            assert!(
                agent
                    .poll(|_| panic!("already waiting for the model"))
                    .is_none()
            );
        }
        let run = agent.run.as_ref().unwrap();
        assert!(
            agent.context.messages[3]
                .content
                .contains("fixture operation")
        );
        assert!(agent.context.messages[3].content.contains("inputSchema"));
        assert!(
            agent.context.messages[5]
                .content
                .contains("Tool unavailable: ui.set")
        );
        assert_eq!(&agent.context.messages[..2], &initial);
        assert!(!run.permits(&ToolCall {
            name: "test.read".into(),
            arguments: json!({"document":"another"})
        }));
    }

    #[test]
    fn failure_speaks_concise_reason_while_user_stop_stays_silent() {
        let mut agent = AgentPlugin::default();
        agent.configure(
            true,
            8192,
            vec![Tool::new("ui.read", "Read", json!({}), &[])],
            "中文",
        );
        agent.start(json!({}), "在吗".into()).unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        agent.poll(|_| rx.clone());
        tx.send(Err(xrtranslate_protocol::AskError {
            error: "Ask failed: inference request to https://api.openai.com/v1/responses failed: credit_balance_exhausted: You have no credits remaining.".into(),
            invalid_output: false,
            retryable: false,
        }))
        .unwrap();
        assert!(matches!(agent.poll(|_| panic!()), Some(Action::Finished)));
        assert_eq!(
            agent.take_message().as_deref(),
            Some("出错了：credit_balance_exhausted: You have no credits remaining.")
        );

        agent.start(json!({}), "再试一次".into()).unwrap();
        agent.stop("Stopped by user");
        assert!(agent.take_message().is_none());
    }
}
