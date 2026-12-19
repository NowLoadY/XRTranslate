//! Finite text tasks use the same scoped result stream as audio translation.
use crate::{
    CaptureSource,
    backend::{BackendManager, BackendStart, BackendStatus},
    network::{self, ExternalAudioGate, SessionConfig, SessionEvent, SessionHandle},
    session_coordinator::{TranslationInput, TranslationSessionOwner, TranslationTask},
    translation_service::{ChannelScope, TaskEvent},
};
use crossbeam_channel::{Receiver, Sender, bounded};
use eframe::egui;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use xrtranslate_engine::language::{LanguageMode, LanguageSelection};
use xrtranslate_prompt::TaskContext;
use xrtranslate_protocol::{ErrorEvent, PromptGraphSet};

pub(crate) use xrtranslate_client_core::services::select_text_languages as select_languages_with_options;

const IDLE_DRAINED_CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);

struct TextConnection {
    session: Option<SessionHandle>,
    tx: Sender<SessionEvent>,
    rx: Receiver<SessionEvent>,
    drained: bool,
}

impl Default for TextConnection {
    fn default() -> Self {
        let (tx, rx) = bounded(128);
        Self {
            session: None,
            tx,
            rx,
            drained: false,
        }
    }
}

impl TextConnection {
    fn close(&mut self) {
        if let Some(session) = self.session.take() {
            session.cancel();
        }
    }
}

struct TextTask {
    scope: Arc<ChannelScope>,
    host_tts: bool,
    pending: Option<String>,
    languages: LanguageSelection,
    context: TaskContext,
    workload: Option<xrtranslate_protocol::InferenceWorkload>,
    connection: TextConnection,
    last_activity: Instant,
    segments: BTreeMap<u32, String>,
    segment_count: u32,
    terminal: bool,
}

impl TextTask {
    fn compatible_connection(&self, other: &Self) -> bool {
        let pair = |mode| match mode {
            LanguageMode::Fixed { source, target } => Some([source, target]),
            LanguageMode::Bidirectional(pair) => Some(pair),
            _ => None,
        };
        // A conversation transport keeps its explicit context scope alive.
        // Snapshot requests can share a transport without sharing their facts.
        let same_languages = self.languages == other.languages
            || (self.languages.additional_target == other.languages.additional_target
                && pair(self.languages.mode)
                    .zip(pair(other.languages.mode))
                    .is_some_and(|(left, right)| left == right || left == [right[1], right[0]]));
        let compatible_context = self.same_conversation(other)
            || matches!(
                (&self.context, &other.context),
                (TaskContext::Snapshot { .. }, TaskContext::Snapshot { .. })
            );
        same_languages
            && compatible_context
            && self.scope.publish_to_host_outputs == other.scope.publish_to_host_outputs
            && self.host_tts == other.host_tts
            && self.scope.text_audio_source() == other.scope.text_audio_source()
    }

    fn same_conversation(&self, other: &Self) -> bool {
        matches!((&self.context, &other.context), (
            TaskContext::Conversation { scope: left, .. },
            TaskContext::Conversation { scope: right, .. }
        ) if left == right)
    }

    fn precedes_conversation(&self, other: &Self) -> bool {
        self.same_conversation(other)
            && (!self.terminal
                || (self.connection.session.is_some()
                    && (!self.scope.finished.load(Ordering::Acquire) || !self.connection.drained)))
    }

    fn is_idle(&self) -> bool {
        self.terminal && self.scope.finished.load(Ordering::Acquire) && self.connection.drained
    }

    fn connect(
        &mut self,
        server_url: &str,
        graphs: PromptGraphSet,
        tts: Option<crate::audio::TtsPlayerHandle>,
        tts_enabled: bool,
        ctx: Option<egui::Context>,
    ) {
        let session = network::start_text_session(
            self.connection.tx.clone(),
            SessionConfig {
                input_sample_rate: 16_000,
                input_channels: 1,
                save_separated_audio: false,
                preprocessing: None,
                context: self.context.clone(),
                server_url: server_url.to_owned(),
                languages: self.languages,
                external_audio_gate: ExternalAudioGate::default(),
                publish_to_host_outputs: self.scope.publish_to_host_outputs,
                tts: tts.filter(|_| self.host_tts),
                egui_ctx: ctx,
                vad_threshold: 0.0,
                vad_silence_ms: 0,
                continuous_recognition: false,
                speaker_separation: xrtranslate_protocol::SpeakerSeparation::Off,
                audio_source: self
                    .scope
                    .text_audio_source()
                    .unwrap_or(CaptureSource::Microphone),
                finish_when_audio_ends: false,
                workload: xrtranslate_protocol::InferenceWorkload::Realtime,
                prompt_graphs: Some(graphs),
            },
        );
        // Queue this before the first text request, including
        // when the UI switch was enabled before startup.
        session.set_tts_enabled(tts_enabled && session.uses_host_tts());
        self.scope
            .stream_id
            .store(session.stream_id(), Ordering::Release);
        self.connection.session = Some(session);
    }

    fn send_pending(&mut self) -> Result<(), String> {
        if let Some(text) = &self.pending {
            let (source, destination) = self.languages.wire();
            self.connection
                .session
                .as_ref()
                .ok_or("Text session is unavailable")?
                .translate_text(
                    text,
                    Some(source),
                    Some(destination),
                    self.context.clone(),
                    self.workload,
                )?;
            self.pending = None;
            self.connection.drained = false;
            self.last_activity = Instant::now();
        }
        Ok(())
    }

    fn emit(&self, event: SessionEvent, target: &Sender<TaskEvent>) {
        let _ = target.send(TaskEvent {
            scope: self.scope.clone(),
            event,
        });
    }

    fn finish(&mut self, reason: String, target: &Sender<TaskEvent>) {
        self.emit(SessionEvent::Disconnected(reason), target);
        self.terminal = true;
        // The event pump still needs this scope to deliver queued results.
    }

    fn fail(&mut self, error: String, target: &Sender<TaskEvent>, errors: &mut Vec<String>) {
        self.connection.close();
        self.emit(SessionEvent::Error(error.clone()), target);
        self.finish(error.clone(), target);
        if self.scope.publish_to_host_outputs {
            errors.push(error);
        }
    }

    fn cancel(&self) {
        self.scope.active.store(false, Ordering::Release);
        if let Some(session) = &self.connection.session {
            session.cancel();
        }
    }
}

pub(crate) struct TextTranslation {
    tasks: Vec<TextTask>,
    completed: VecDeque<CompletedText>,
    errors: Vec<String>,
    tts_enabled: bool,
    backend_preparing: bool,
    next_poll: Instant,
}

/// Completed finite text output, independent of any clipboard or UI policy.
pub(crate) struct CompletedText {
    pub owner: TranslationSessionOwner,
    pub translated: String,
}

#[derive(Default)]
pub(crate) struct TextPoll {
    pub errors: Vec<String>,
    pub completed: VecDeque<CompletedText>,
}

impl Default for TextTranslation {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            completed: VecDeque::new(),
            errors: Vec::new(),
            tts_enabled: false,
            backend_preparing: false,
            next_poll: Instant::now(),
        }
    }
}

impl TextTranslation {
    pub(crate) fn busy(&self) -> bool {
        self.tasks.iter().any(|task| !task.terminal)
    }

    pub(crate) fn close_idle_connections(&mut self) {
        self.retire_finished();
        for task in &mut self.tasks {
            if task.is_idle() {
                task.connection.close();
            }
        }
        self.retire_finished();
    }

    pub(crate) fn busy_host(&self) -> bool {
        self.tasks.iter().any(|task| {
            task.scope.owner.is_host()
                && (!task.terminal || !task.scope.finished.load(Ordering::Acquire))
        })
    }

    pub(crate) fn scopes(&self) -> impl Iterator<Item = &Arc<ChannelScope>> {
        self.tasks.iter().map(|task| &task.scope)
    }

    fn retire_finished(&mut self) {
        for task in self.tasks.iter_mut().filter(|task| task.terminal) {
            if task.scope.finished.load(Ordering::Acquire) && !task.segments.is_empty() {
                let segments = std::mem::take(&mut task.segments);
                if task.scope.active.load(Ordering::Acquire)
                    && !task.scope.failed.load(Ordering::Acquire)
                {
                    let mut translated = String::new();
                    for segment in segments.into_values() {
                        crate::streaming::append_segment(&mut translated, &segment);
                    }
                    if !translated.trim().is_empty() {
                        if self.completed.len() == 32 {
                            self.completed.pop_front();
                        }
                        self.completed.push_back(CompletedText {
                            owner: task.scope.owner.clone(),
                            translated,
                        });
                    }
                }
            }
            while let Ok(event) = task.connection.rx.try_recv() {
                match event {
                    SessionEvent::StreamEnded { .. } => task.connection.drained = true,
                    SessionEvent::Error(message)
                    | SessionEvent::TransportLost(message)
                    | SessionEvent::BackendError(ErrorEvent { message, .. }) => {
                        // Speech can fail after the final text result. Keep its
                        // diagnostic visible even though translation completed.
                        if task.scope.active.load(Ordering::Acquire)
                            && task.scope.publish_to_host_outputs
                        {
                            self.errors.push(message);
                        }
                        task.connection.close();
                    }
                    SessionEvent::Disconnected(_) => task.connection.close(),
                    _ => {}
                }
            }
            let idle_timeout = if task.connection.drained {
                IDLE_DRAINED_CONNECTION_TIMEOUT
            } else {
                Duration::from_secs(180)
            };
            if task.last_activity.elapsed() > idle_timeout {
                task.connection.close();
            }
        }
        self.tasks.retain(|task| {
            task.scope.accepts_events()
                || (task.scope.active.load(Ordering::Acquire) && task.connection.session.is_some())
        });
    }

    fn reuse_connections(&mut self) {
        for index in 0..self.tasks.len() {
            let task = &self.tasks[index];
            if task.terminal
                || task.connection.session.is_some()
                || self.tasks[..index]
                    .iter()
                    .any(|previous| previous.precedes_conversation(task))
            {
                continue;
            }
            let Some(previous) = self.tasks[..index].iter().position(|previous| {
                previous.compatible_connection(task)
                    && previous.is_idle()
                    && previous.connection.session.is_some()
            }) else {
                continue;
            };
            let (earlier, waiting) = self.tasks.split_at_mut(index);
            let previous = &mut earlier[previous];
            let task = &mut waiting[0];
            std::mem::swap(&mut previous.connection, &mut task.connection);
            task.scope.stream_id.store(
                task.connection.session.as_ref().unwrap().stream_id(),
                Ordering::Release,
            );
            let _ = task.connection.tx.send(SessionEvent::Connected);
            if let Err(error) = task.send_pending() {
                let _ = task.connection.tx.send(SessionEvent::Error(error));
            }
        }
        self.retire_finished();
        // Discard old snapshot transports before evicting conversation bindings.
        let mut excess = self
            .tasks
            .iter()
            .filter(|task| task.is_idle())
            .count()
            .saturating_sub(8);
        for snapshots_only in [true, false] {
            self.tasks.retain(|task| {
                let discard = excess > 0
                    && task.is_idle()
                    && (!snapshots_only || matches!(task.context, TaskContext::Snapshot { .. }));
                if discard {
                    excess -= 1;
                }
                !discard
            });
        }
    }

    fn needs_connection(&self, index: usize) -> bool {
        let task = &self.tasks[index];
        !task.terminal
            && task.connection.session.is_none()
            && !self.tasks[..index]
                .iter()
                .any(|previous| previous.precedes_conversation(task))
    }

    /// Each accepted request captures its owner and language pair permanently.
    pub(crate) fn submit(&mut self, task: TranslationTask) -> Result<(), String> {
        let owner = task.owner();
        let TranslationInput::Text(text) = task.input else {
            return Err("A text translation task requires text input".into());
        };
        if text.trim().is_empty() {
            return Err("Text cannot be empty".into());
        }
        self.retire_finished();
        if self
            .tasks
            .iter()
            .filter(|task| !task.terminal || task.scope.accepts_events())
            .count()
            >= 32
        {
            return Err("Translation queue is full. Please try again.".into());
        }
        let publish_to_host_outputs = task
            .plugin
            .as_ref()
            .is_none_or(|binding| binding.publish_to_host_outputs());
        let scope = ChannelScope::text(owner, publish_to_host_outputs);
        let host_tts = task.plugin.as_ref().is_none_or(|binding| binding.host_tts);
        scope
            .asr_only
            .store(task.languages.asr_only(), Ordering::Release);
        self.tasks.push(TextTask {
            scope,
            host_tts,
            pending: Some(text),
            languages: task.languages,
            context: task.context,
            workload: task.text_workload,
            connection: TextConnection::default(),
            last_activity: Instant::now(),
            segments: BTreeMap::new(),
            segment_count: 0,
            terminal: false,
        });
        self.reuse_connections();
        self.next_poll = Instant::now();
        Ok(())
    }

    pub(crate) fn update_prompts(&self, graphs: PromptGraphSet) {
        for task in &self.tasks {
            if let Some(session) = &task.connection.session {
                session.update_prompt_templates(graphs.clone());
            }
        }
    }

    pub(crate) fn set_tts_enabled(&mut self, enabled: bool) {
        if self.tts_enabled == enabled {
            return;
        }
        self.tts_enabled = enabled;
        for task in &self.tasks {
            if let Some(session) = &task.connection.session
                && session.uses_host_tts()
            {
                session.set_tts_enabled(enabled);
            }
        }
    }

    pub(crate) fn cancel_owner(&mut self, owner: &TranslationSessionOwner) {
        self.completed.retain(|result| result.owner != *owner);
        self.tasks.retain(|task| {
            if task.scope.owner == *owner {
                task.cancel();
                false
            } else {
                true
            }
        });
        if self.tasks.is_empty() {
            self.backend_preparing = false;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.completed.clear();
        self.errors.clear();
        for task in self.tasks.drain(..) {
            task.cancel();
        }
        self.backend_preparing = false;
    }

    pub(crate) fn poll(
        &mut self,
        backend: &mut BackendManager,
        server_url: &str,
        graphs: PromptGraphSet,
        tts: impl Fn() -> Option<crate::audio::TtsPlayerHandle>,
        ctx: Option<egui::Context>,
        target: &Sender<TaskEvent>,
    ) -> TextPoll {
        self.retire_finished();
        self.reuse_connections();
        let waiting: Vec<_> = (0..self.tasks.len())
            .filter(|&index| self.needs_connection(index))
            .collect();
        if !waiting.is_empty() && Instant::now() >= self.next_poll {
            self.next_poll = Instant::now() + Duration::from_millis(250);
            let state = if self.backend_preparing {
                match backend.status(server_url) {
                    BackendStatus::Ready => Ok(BackendStart::Ready),
                    BackendStatus::Starting(stage) => Ok(BackendStart::Starting(stage)),
                    BackendStatus::Failed(error) => Err(error),
                }
            } else {
                backend.prepare(server_url)
            };
            match state {
                Ok(BackendStart::Ready) => {
                    self.backend_preparing = false;
                    for index in waiting {
                        let task = &mut self.tasks[index];
                        task.connect(
                            server_url,
                            graphs.clone(),
                            tts(),
                            self.tts_enabled,
                            ctx.clone(),
                        );
                    }
                }
                Ok(BackendStart::Starting(_)) => self.backend_preparing = true,
                Err(error) => {
                    self.backend_preparing = false;
                    for index in waiting {
                        let task = &mut self.tasks[index];
                        task.fail(error.clone(), target, &mut self.errors);
                    }
                }
            }
        }
        for task in self.tasks.iter_mut().filter(|task| !task.terminal) {
            while let Ok(event) = task.connection.rx.try_recv() {
                task.last_activity = Instant::now();
                match &event {
                    SessionEvent::Connected => {
                        task.emit(event, target);
                        if let Err(error) = task.send_pending() {
                            task.fail(error, target, &mut self.errors);
                        }
                    }
                    SessionEvent::Error(error)
                    | SessionEvent::TransportLost(error)
                    | SessionEvent::BackendError(ErrorEvent { message: error, .. }) => {
                        task.fail(error.clone(), target, &mut self.errors);
                    }
                    SessionEvent::Disconnected(reason) => {
                        task.fail(reason.clone(), target, &mut self.errors);
                    }
                    SessionEvent::Translation {
                        revisable,
                        segment_index,
                        segment_count,
                        translated,
                        ..
                    } => {
                        task.segment_count = task.segment_count.max((*segment_count).max(1));
                        if !revisable && *segment_index > 0 && *segment_index <= task.segment_count
                        {
                            task.segments.insert(*segment_index, translated.clone());
                        }
                        task.emit(event, target);
                        if task.segments.len() == task.segment_count as usize {
                            task.finish("Finished".into(), target);
                        }
                    }
                    _ => task.emit(event, target),
                }
                if task.terminal {
                    break;
                }
            }
            if !task.terminal && task.last_activity.elapsed() > Duration::from_secs(180) {
                let error = if task.pending.is_some() {
                    "Text translation startup timed out"
                } else {
                    "Text translation timed out"
                };
                task.fail(error.into(), target, &mut self.errors);
            }
        }
        if self
            .tasks
            .iter()
            .any(|task| !task.terminal || task.scope.accepts_events())
            && let Some(ctx) = ctx
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        TextPoll {
            errors: std::mem::take(&mut self.errors),
            completed: std::mem::take(&mut self.completed),
        }
    }
}

impl Drop for TextTranslation {
    fn drop(&mut self) {
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_coordinator::{
        PluginSessionBinding, PluginSessionOwner, SessionOutputPolicy,
    };
    use futures::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::Message;
    use xrtranslate_prompt::{ContextFacts, SurroundingSource};
    use xrtranslate_protocol::InferenceWorkload;

    fn speech_task(host_tts: bool) -> TranslationTask {
        let plugin = (!host_tts).then(|| {
            PluginSessionBinding::text(
                PluginSessionOwner::new(
                    "media",
                    uuid::Uuid::new_v4().to_string(),
                    "Media",
                    "Media",
                    "Translating",
                ),
                SessionOutputPolicy::Host,
            )
        });
        TranslationTask::text(
            "Hello.".into(),
            LanguageSelection::parse("en", "zh").unwrap(),
            plugin,
        )
        .with_context(TaskContext::conversation("typing-test"))
    }

    async fn speech_backend() -> (String, Receiver<Value>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("ws://{}", listener.local_addr().unwrap());
        let (sent, received) = crossbeam_channel::unbounded();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                stream,
                |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                    sent.send(json!({"query": request.uri().query()})).unwrap();
                    Ok(response)
                },
            )
            .await
            .unwrap();
            socket
                .send(Message::Text(
                    json!({"action": "session_ready", "data": {}})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            while let Some(Ok(message)) = socket.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let command: Value = serde_json::from_str(&text).unwrap();
                if command["action"] == "session_config" {
                    continue;
                }
                let translate = command["action"] == "translate_text";
                sent.send(command).unwrap();
                if translate {
                    socket
                        .send(Message::Binary(vec![1, 0, 2, 0].into()))
                        .await
                        .unwrap();
                    socket
                        .send(Message::Text(
                            json!({"action": "recognition_stream_ended"})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                }
            }
        });
        (address, received, server)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn typing_speech_follows_startup_toggle_and_reused_connections_without_enabling_plugins()
    {
        for (host_tts, initially_enabled) in [(true, true), (true, false), (false, true)] {
            let (address, wire, server) = speech_backend().await;
            let (player, _output) = crate::audio::TtsPlayerHandle::test_output();
            let mut translator = TextTranslation::default();
            translator.set_tts_enabled(initially_enabled);
            translator.submit(speech_task(host_tts)).unwrap();
            translator.tasks[0].connect(
                &address,
                PromptGraphSet {
                    graph: Default::default(),
                },
                Some(player),
                translator.tts_enabled,
                None,
            );
            let receive = || wire.recv_timeout(Duration::from_secs(3)).unwrap();
            let handshake = receive();
            let query = handshake["query"].as_str().unwrap();
            assert!(query.contains("text_only=true"));
            assert_eq!(query.contains("tts=true"), host_tts);
            assert_eq!(
                receive(),
                json!({"action": "toggle_feature", "feature": "tts", "enabled": false})
            );
            if host_tts && initially_enabled {
                assert_eq!(
                    receive(),
                    json!({"action": "toggle_feature", "feature": "tts", "enabled": true})
                );
            }
            let task = &mut translator.tasks[0];
            let session = task.connection.session.as_ref().unwrap();
            let stream = session.stream_id();
            assert_eq!(session.uses_host_tts(), host_tts);
            task.send_pending().unwrap();
            assert_eq!(receive()["action"], "translate_text");
            let mut audio_received = false;
            loop {
                match task
                    .connection
                    .rx
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                {
                    SessionEvent::TtsAudio(bytes) => {
                        assert_eq!(bytes, [1, 0, 2, 0]);
                        audio_received = true;
                    }
                    SessionEvent::StreamEnded { .. } => break,
                    SessionEvent::Error(error)
                    | SessionEvent::TransportLost(error)
                    | SessionEvent::BackendError(ErrorEvent { message: error, .. }) => {
                        panic!("{error}")
                    }
                    _ => {}
                }
            }
            assert!(audio_received);
            task.terminal = true;
            task.scope.finished.store(true, Ordering::Release);
            task.connection.drained = true;

            translator.set_tts_enabled(!initially_enabled);
            if host_tts {
                assert_eq!(
                    receive(),
                    json!({"action": "toggle_feature", "feature": "tts", "enabled": !initially_enabled})
                );
            }
            translator.submit(speech_task(host_tts)).unwrap();
            let reused = translator
                .tasks
                .last()
                .unwrap()
                .connection
                .session
                .as_ref()
                .unwrap();
            assert_eq!(reused.stream_id(), stream);
            assert_eq!(reused.uses_host_tts(), host_tts);
            assert_eq!(receive()["action"], "translate_text");
            reused.finish();
            assert_eq!(receive()["event"], "input_ended");
            translator.reset();
            server.abort();
            let _ = server.await;
        }
    }

    #[test]
    fn silent_plugin_tasks_cannot_reuse_typing_speech_connections() {
        let mut translator = TextTranslation::default();
        translator.submit(speech_task(true)).unwrap();
        translator.submit(speech_task(false)).unwrap();
        assert_eq!(
            translator.tasks[0].scope.publish_to_host_outputs,
            translator.tasks[1].scope.publish_to_host_outputs
        );
        assert!(!translator.tasks[0].compatible_connection(&translator.tasks[1]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn speech_waits_for_output_and_recovers_without_reconnecting() {
        let (address, wire, server) = speech_backend().await;
        let (player, set_output_ready) = crate::audio::TtsPlayerHandle::test_output();
        set_output_ready(false);
        let mut translator = TextTranslation::default();
        translator.set_tts_enabled(true);
        translator.submit(speech_task(true)).unwrap();
        translator.tasks[0].connect(
            &address,
            PromptGraphSet {
                graph: Default::default(),
            },
            Some(player),
            true,
            None,
        );
        let receive = || wire.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(receive()["query"].as_str().unwrap().contains("tts=true"));
        assert_eq!(
            receive(),
            json!({"action": "toggle_feature", "feature": "tts", "enabled": false})
        );
        translator.tasks[0].send_pending().unwrap();
        assert_eq!(receive()["action"], "translate_text");
        // A late audio response must not turn a deliberately disconnected output into an error.
        loop {
            match translator.tasks[0]
                .connection
                .rx
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
            {
                SessionEvent::StreamEnded { .. } => break,
                SessionEvent::Error(error)
                | SessionEvent::TransportLost(error)
                | SessionEvent::BackendError(ErrorEvent { message: error, .. }) => {
                    panic!("{error}")
                }
                _ => {}
            }
        }
        for ready in [true, false, true] {
            set_output_ready(ready);
            assert_eq!(
                receive(),
                json!({"action": "toggle_feature", "feature": "tts", "enabled": ready})
            );
        }
        translator.set_tts_enabled(false);
        assert_eq!(
            receive(),
            json!({"action": "toggle_feature", "feature": "tts", "enabled": false})
        );
        set_output_ready(false);
        assert!(wire.recv_timeout(Duration::from_millis(250)).is_err());
        set_output_ready(true);
        assert!(wire.recv_timeout(Duration::from_millis(250)).is_err());
        translator.reset();
        server.abort();
        let _ = server.await;
    }

    #[test]
    fn completed_text_combines_chunks_in_source_order_and_rejects_failures() {
        for failed in [false, true] {
            let mut translator = TextTranslation::default();
            translator.submit(speech_task(true)).unwrap();
            let task = &mut translator.tasks[0];
            task.segments.insert(2, "Second paragraph.".into());
            task.segments.insert(1, "First paragraph.".into());
            task.segment_count = 2;
            task.terminal = true;
            task.scope.finished.store(true, Ordering::Release);
            task.scope.failed.store(failed, Ordering::Release);
            translator.retire_finished();
            assert_eq!(translator.completed.len(), usize::from(!failed));
            if let Some(result) = translator.completed.pop_front() {
                assert_eq!(result.translated, "First paragraph. Second paragraph.");
            }
        }
    }

    #[test]
    fn late_speech_failures_are_reported_after_translation_completes() {
        let mut translator = TextTranslation::default();
        translator.submit(speech_task(true)).unwrap();
        let task = &mut translator.tasks[0];
        task.terminal = true;
        task.scope.finished.store(true, Ordering::Release);
        task.segments.insert(1, "你好。".into());
        task.connection
            .tx
            .send(SessionEvent::BackendError(ErrorEvent::request(
                "TTS failed: unavailable",
            )))
            .unwrap();
        translator.retire_finished();
        assert_eq!(
            translator.completed.pop_front().unwrap().translated,
            "你好。"
        );
        assert_eq!(translator.errors, ["TTS failed: unavailable"]);
        translator.retire_finished();
        assert_eq!(translator.errors.len(), 1);
        translator.reset();
        assert!(translator.errors.is_empty());
    }

    #[test]
    fn offline_snapshots_do_not_change_live_conversation_or_each_others_facts() {
        let mut translator = TextTranslation::default();
        let languages = LanguageSelection::parse("en", "zh").unwrap();
        let live = TaskContext::conversation("live-test");
        translator
            .submit(
                TranslationTask::text("Hello.".into(), languages, None).with_context(live.clone()),
            )
            .unwrap();
        for before in ["First document.", "Second document."] {
            translator
                .submit(
                    TranslationTask::text("Next.".into(), languages, None)
                        .with_context(TaskContext::snapshot(ContextFacts {
                            recent_turns: Vec::new(),
                            surrounding_source: Some(SurroundingSource {
                                speaker_id: String::new(),
                                source_language: "en".into(),
                                before: before.into(),
                                after: String::new(),
                            }),
                            ..Default::default()
                        }))
                        .with_text_workload(InferenceWorkload::Offline),
                )
                .unwrap();
        }
        assert_eq!(translator.tasks[0].context, live);
        assert_eq!(translator.tasks[0].workload, None);
        assert_eq!(
            translator.tasks[1].workload,
            Some(InferenceWorkload::Offline)
        );
        assert!(!translator.tasks[0].compatible_connection(&translator.tasks[1]));
        assert!(translator.tasks[1].compatible_connection(&translator.tasks[2]));
        for (index, expected) in [(1, "First document."), (2, "Second document.")] {
            let TaskContext::Snapshot { facts } = &translator.tasks[index].context else {
                unreachable!()
            };
            assert_eq!(facts.surrounding_source.as_ref().unwrap().before, expected);
        }
    }
}
