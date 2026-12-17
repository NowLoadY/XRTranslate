#[cfg(windows)]
use crate::child_process::KillOnCloseJob;
use crate::logging::{LogPolicy, RotatingLog};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
use xrtranslate_config::{AppConfig, RuntimeLayout};

const DIAGNOSTIC_READ_BYTES: usize = 64 * 1024;
const STARTUP_ERROR_MARKER: &str = "[XRTRANSLATE_STARTUP_ERROR]";
const CORPUS_SERVER_URL: &str = "http://127.0.0.1:7766";

pub enum BackendStart {
    Ready,
    Starting(BackendStartupStage),
}

pub enum BackendStatus {
    Ready,
    Starting(BackendStartupStage),
    Failed(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendStartupStage {
    Corpus,
    Inference,
}

impl BackendStartupStage {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Corpus => "Starting terminology service...",
            Self::Inference => "Starting translation models...",
        }
    }
}

pub struct BackendManager {
    project_root: PathBuf,
    runtime_layout: RuntimeLayout,
    llama_server_path: String,
    log_policy: LogPolicy,
    corpus_log_policy: LogPolicy,
    processes: Option<Arc<Mutex<BackendProcesses>>>,
}

#[derive(Default)]
struct BackendProcesses {
    consumers: usize,
    log_capture: Option<BoundedLogCapture>,
    corpus_log_capture: Option<BoundedLogCapture>,
    child: Option<Child>,
    corpus_child: Option<Child>,
    backend_ready: bool,
    corpus_ready: bool,
    last_auto_restart: Option<std::time::Instant>,
    #[cfg(windows)]
    job: Option<KillOnCloseJob>,
}

fn acquire_processes() -> Arc<Mutex<BackendProcesses>> {
    #[cfg(target_os = "android")]
    let processes = {
        // Activity and background translation share startup and teardown under
        // one lock; either consumer can leave while the other keeps working.
        static SHARED: std::sync::OnceLock<Arc<Mutex<BackendProcesses>>> =
            std::sync::OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| Arc::new(Mutex::new(BackendProcesses::default()))))
    };
    #[cfg(not(target_os = "android"))]
    let processes = Arc::new(Mutex::new(BackendProcesses::default()));
    processes
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .consumers += 1;
    processes
}

impl BackendManager {
    pub fn load() -> Self {
        let project_root = project_root();
        let config = load_project_config(&project_root).ok();
        let layout = config
            .as_ref()
            .map(|config| config.runtime_layout(&project_root))
            .unwrap_or_else(|| RuntimeLayout::for_project_root(&project_root));
        let configured_path = config
            .as_ref()
            .map(|config| config.model_manager.llama_server_path.clone())
            .unwrap_or_default();
        let llama_server_path = preferred_llama_server_path(&layout, &configured_path);
        let log_policy = LogPolicy::new(
            &project_root,
            config
                .as_ref()
                .map(|config| config.storage.clone())
                .unwrap_or_default(),
            "backend_startup.log",
        );
        let corpus_log_policy = LogPolicy::new(
            &project_root,
            config
                .as_ref()
                .map(|config| config.storage.clone())
                .unwrap_or_default(),
            "corpus_startup.log",
        );
        let manager = Self {
            project_root,
            runtime_layout: layout,
            llama_server_path,
            log_policy,
            corpus_log_policy,
            processes: Some(acquire_processes()),
        };
        if manager.llama_server_path != configured_path
            && !manager.llama_server_path.trim().is_empty()
            && let Err(error) = Self::write_llama_server_path(
                &manager.project_root,
                &config_path_value(
                    &manager
                        .runtime_layout()
                        .config_path_for(std::path::Path::new(&manager.llama_server_path)),
                ),
            )
        {
            log::warn!("Cannot persist recovered llama-server path: {error}");
        }
        manager
    }

    pub fn runtime_layout(&self) -> &RuntimeLayout {
        &self.runtime_layout
    }

    pub fn project_root(&self) -> PathBuf {
        self.project_root.clone()
    }

    pub fn llama_server_path_is_valid(&self) -> bool {
        let value = self.llama_server_path.trim();
        !value.is_empty() && configured_llama_server_path(self.runtime_layout(), value).is_file()
    }

    pub(crate) fn use_installed_llama_server(&mut self, path: &std::path::Path) {
        self.llama_server_path = path.display().to_string();
    }

    /// Stores the local llama.cpp executable where the Rust backend already
    /// expects it: `model_manager.llama_server_path` in `config.json`.
    fn save_llama_server_path(&mut self) -> Result<(), String> {
        let requested = self.llama_server_path.trim();
        if requested.is_empty() {
            return Err("llama-server path is empty".into());
        }
        let layout = self.runtime_layout();
        let path = configured_llama_server_path(layout, requested);
        let persisted = Self::persist_llama_server_path_with_layout(layout, &path)?;
        self.llama_server_path = persisted.display().to_string();
        Ok(())
    }

    pub(crate) fn persist_llama_server_path(
        project_root: &std::path::Path,
        path: &std::path::Path,
    ) -> Result<PathBuf, String> {
        let layout = RuntimeLayout::for_project_root(project_root);
        Self::persist_llama_server_path_with_layout(&layout, path)
    }

    pub(crate) fn persist_llama_server_path_with_layout(
        layout: &RuntimeLayout,
        path: &std::path::Path,
    ) -> Result<PathBuf, String> {
        let path = absolute_from_project_root(layout.project_root(), path.into());
        if !path.is_file() {
            if is_managed_llama_server_path(layout, &path) {
                return Err(format!(
                    "llama.cpp runtime is not installed. Open the Welcome Page and download the recommended runtime first. Expected executable: {}",
                    path.display()
                ));
            }
            return Err(format!(
                "llama-server executable does not exist: {}",
                path.display()
            ));
        }
        let value = config_path_value(&layout.config_path_for(&path));
        Self::write_llama_server_path(layout.project_root(), &value)?;
        Ok(path)
    }

    fn write_llama_server_path(project_root: &std::path::Path, value: &str) -> Result<(), String> {
        let config_path = project_root.join("config.json");
        let mut document =
            xrtranslate_config::load_user_config_document(&config_path, project_root)
                .map_err(|error| format!("Cannot read {}: {error}", config_path.display()))?;
        let root = document
            .as_object_mut()
            .ok_or("config.json root must be an object")?;
        let model_manager = root
            .entry("model_manager")
            .or_insert_with(|| Value::Object(serde_json::Map::new()))
            .as_object_mut()
            .ok_or("config.json model_manager must be an object")?;
        let trimmed = value.trim();
        if model_manager
            .get("llama_server_path")
            .and_then(Value::as_str)
            .is_some_and(|existing| existing == trimmed)
        {
            return Ok(());
        }
        model_manager.insert("llama_server_path".into(), Value::String(trimmed.into()));
        xrtranslate_config::save_user_config_document(&config_path, project_root, &document)
    }

    fn processes(&mut self) -> Arc<Mutex<BackendProcesses>> {
        Arc::clone(self.processes.get_or_insert_with(acquire_processes))
    }

    pub fn prepare(&mut self, server_url: &str) -> Result<BackendStart, String> {
        self.processes()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .prepare(self, server_url)
    }

    /// Starts only the local terminology service for Corpus Studio.
    pub fn prepare_corpus(&mut self) -> Result<BackendStart, String> {
        self.processes()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .prepare_corpus(self)
    }

    pub fn status(&mut self, server_url: &str) -> BackendStatus {
        self.processes()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .status(self, server_url)
    }

    pub fn get_latest_log(&self) -> String {
        self.log_policy.read_current(DIAGNOSTIC_READ_BYTES)
    }

    /// An explicit model or runtime change invalidates every consumer's service.
    pub(crate) fn invalidate_runtime(&mut self) {
        self.processes()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .shutdown();
    }

    pub(crate) fn has_managed_services(&mut self, keep_corpus: bool) -> bool {
        let processes = self.processes();
        let mut processes = processes.lock().unwrap_or_else(|error| error.into_inner());
        processes.has_live_inference_child() || (!keep_corpus && processes.has_live_corpus_child())
    }

    pub(crate) fn is_inference_running(&mut self, server_url: &str) -> bool {
        if server_reachable(server_url) {
            return true;
        }
        self.processes()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .has_live_inference_child()
    }

    /// Stops managed idle child services so GPU arenas and unused corpus indexes
    /// are freed while preserving `xr-corpus-server` if `keep_corpus` is requested.
    pub(crate) fn stop_idle_services(&mut self, keep_corpus: bool) -> bool {
        self.processes()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .stop_idle_services(keep_corpus)
    }

    pub fn shutdown(&mut self) {
        let Some(processes) = self.processes.take() else {
            return;
        };
        let mut processes = processes.lock().unwrap_or_else(|error| error.into_inner());
        processes.consumers -= 1;
        if processes.consumers == 0 {
            processes.shutdown();
        }
    }

    fn native_backend_command_with_log(&self) -> Result<(Command, bool), String> {
        let executable = self.resolve_native_backend_executable()?;
        let mut command = Command::new(executable);
        command.current_dir(&self.project_root).stdin(Stdio::null());

        let capture_output = fs::create_dir_all(&self.log_policy.directory).is_ok();
        if capture_output {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        } else {
            log::error!("Cannot create backend log directory; forwarding logs to the console");
            command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }

        crate::child_process::hide_console(&mut command);
        Ok((command, capture_output))
    }

    fn resolve_native_backend_executable(&self) -> Result<PathBuf, String> {
        self.resolve_managed_executable("xrtranslate-backend")
    }

    fn resolve_corpus_executable(&self) -> Result<PathBuf, String> {
        self.resolve_managed_executable("xr-corpus-server")
    }

    #[cfg(target_os = "android")]
    fn resolve_managed_executable(&self, name: &str) -> Result<PathBuf, String> {
        Ok(crate::android::native_executable(name))
    }

    #[cfg(not(target_os = "android"))]
    fn resolve_managed_executable(&self, name: &str) -> Result<PathBuf, String> {
        let executable = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let candidates = [
            self.project_root
                .join("target")
                .join(profile)
                .join(&executable),
            self.project_root.join(&executable),
            self.project_root.join("bin").join(&executable),
            self.project_root.join("backend").join(&executable),
        ];
        candidates
            .iter()
            .find(|path| path.is_file())
            .cloned()
            .ok_or_else(|| {
                format!(
                    "{name} executable was not found. Looked for:\n{}",
                    candidates
                        .iter()
                        .map(|path| format!("- {}", path.display()))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            })
    }
}

impl BackendProcesses {
    fn has_live_inference_child(&mut self) -> bool {
        let Some(child) = &mut self.child else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => {
                if self.backend_ready {
                    self.child = None;
                    self.backend_ready = false;
                    self.finish_log_capture();
                }
                false
            }
            Err(_) => false,
        }
    }

    fn has_live_corpus_child(&mut self) -> bool {
        let Some(child) = &mut self.corpus_child else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => {
                if self.corpus_ready {
                    self.corpus_child = None;
                    self.corpus_ready = false;
                    self.finish_corpus_log_capture();
                }
                false
            }
            Err(_) => false,
        }
    }

    fn stop_idle_services(&mut self, keep_corpus: bool) -> bool {
        let mut stopped = self.stop_inference_only();
        if !keep_corpus {
            stopped |= self.stop_corpus_only();
        }
        stopped
    }

    fn stop_inference_only(&mut self) -> bool {
        let Some(mut child) = self.child.take() else {
            return false;
        };
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        self.backend_ready = false;
        self.last_auto_restart = None;
        self.finish_log_capture();
        true
    }

    fn stop_corpus_only(&mut self) -> bool {
        let Some(mut child) = self.corpus_child.take() else {
            return false;
        };
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        self.corpus_ready = false;
        self.finish_corpus_log_capture();
        true
    }

    fn reap_exited_ready_backend(&mut self) {
        if !self.backend_ready {
            return;
        }
        if let Some(child) = &mut self.child
            && let Ok(Some(status)) = child.try_wait()
        {
            log::warn!("Local backend exited after reaching ready ({status}); restarting on demand");
            self.child = None;
            self.backend_ready = false;
            self.finish_log_capture();
        }
    }

    fn prepare(
        &mut self,
        manager: &mut BackendManager,
        server_url: &str,
    ) -> Result<BackendStart, String> {
        if server_reachable(server_url) {
            if self.child.is_some() {
                self.backend_ready = true;
            }
            return Ok(BackendStart::Ready);
        }
        if !is_local_server(server_url) {
            return Err(format!(
                "Backend at {server_url} is unavailable. Automatic startup is only available for localhost."
            ));
        }
        if let BackendStart::Starting(stage) = self.prepare_corpus(manager)? {
            return Ok(BackendStart::Starting(stage));
        }
        self.reap_exited_ready_backend();
        if self.child.is_some() {
            return Ok(BackendStart::Starting(BackendStartupStage::Inference));
        }
        self.start_backend(manager)?;
        Ok(BackendStart::Starting(BackendStartupStage::Inference))
    }

    /// Starts only the local terminology service for Corpus Studio.
    fn prepare_corpus(&mut self, manager: &BackendManager) -> Result<BackendStart, String> {
        if let Some(state) = self.corpus_state(manager)? {
            return Ok(state);
        }
        self.start_corpus(manager)?;
        Ok(BackendStart::Starting(BackendStartupStage::Corpus))
    }

    fn corpus_state(&mut self, manager: &BackendManager) -> Result<Option<BackendStart>, String> {
        if server_reachable(CORPUS_SERVER_URL) {
            if self.corpus_child.is_some() {
                self.corpus_ready = true;
            }
            return Ok(Some(BackendStart::Ready));
        }
        if let Some(child) = &mut self.corpus_child {
            match child.try_wait() {
                Ok(None) => {
                    return Ok(Some(BackendStart::Starting(BackendStartupStage::Corpus)));
                }
                Ok(Some(status)) => {
                    let was_ready = std::mem::replace(&mut self.corpus_ready, false);
                    self.corpus_child = None;
                    self.finish_corpus_log_capture();
                    if was_ready {
                        log::warn!("XR Corpus exited unexpectedly ({status}); scheduling restart");
                        return Ok(None);
                    }
                    return Err(format!(
                        "XR Corpus exited before it became ready ({status})\n\nLog Traceback:\n{}",
                        manager
                            .corpus_log_policy
                            .read_current(DIAGNOSTIC_READ_BYTES)
                            .trim()
                    ));
                }
                Err(error) => return Err(format!("Cannot inspect XR Corpus process: {error}")),
            }
        }
        Ok(None)
    }

    fn status(&mut self, manager: &mut BackendManager, server_url: &str) -> BackendStatus {
        if server_reachable(server_url) {
            if self.child.is_some() {
                self.backend_ready = true;
            }
            return BackendStatus::Ready;
        }
        match self.corpus_state(manager) {
            Ok(Some(BackendStart::Ready)) => {}
            Ok(Some(BackendStart::Starting(stage))) => return BackendStatus::Starting(stage),
            Ok(None) => {
                if let Err(error) = self.start_corpus(manager) {
                    return BackendStatus::Failed(error);
                }
                return BackendStatus::Starting(BackendStartupStage::Corpus);
            }
            Err(error) => return BackendStatus::Failed(error),
        }
        if self.child.is_none() {
            if let Err(error) = self.start_backend(manager) {
                return BackendStatus::Failed(error);
            }
            return BackendStatus::Starting(BackendStartupStage::Inference);
        }
        let Some(child) = &mut self.child else {
            return BackendStatus::Failed("Backend process is no longer running".into());
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                let was_ready = std::mem::replace(&mut self.backend_ready, false);
                self.child = None;
                self.finish_log_capture();
                let within_cooldown = self
                    .last_auto_restart
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(30));
                if was_ready && !within_cooldown {
                    log::warn!(
                        "Backend exited unexpectedly ({status}); attempting automatic restart"
                    );
                    self.last_auto_restart = Some(std::time::Instant::now());
                    return match self.start_backend(manager) {
                        Ok(()) => BackendStatus::Starting(BackendStartupStage::Inference),
                        Err(error) => BackendStatus::Failed(error),
                    };
                }
                #[cfg(windows)]
                if self.corpus_child.is_none() {
                    self.job = None;
                }
                let log = manager.get_latest_log();
                let detail = if log.trim().is_empty() {
                    format!("Backend launcher exited before it became ready ({status})")
                } else {
                    let summary = startup_error_summary(&log).unwrap_or_else(|| {
                        format!("Backend launcher exited before it became ready ({status})")
                    });
                    format!("{summary}\n\nLog Traceback:\n{}", log.trim())
                };
                BackendStatus::Failed(detail)
            }
            Ok(None) => BackendStatus::Starting(BackendStartupStage::Inference),
            Err(error) => BackendStatus::Failed(format!("Cannot inspect backend process: {error}")),
        }
    }

    fn shutdown(&mut self) {
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            job.terminate();
        }

        if let Some(mut child) = self.child.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        if let Some(mut child) = self.corpus_child.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        self.backend_ready = false;
        self.corpus_ready = false;
        self.last_auto_restart = None;
        self.finish_log_capture();
        self.finish_corpus_log_capture();
    }

    fn finish_log_capture(&mut self) {
        if let Some(capture) = self.log_capture.take() {
            capture.finish();
        }
    }

    fn finish_corpus_log_capture(&mut self) {
        if let Some(capture) = self.corpus_log_capture.take() {
            capture.finish();
        }
    }

    fn start_backend(&mut self, manager: &mut BackendManager) -> Result<(), String> {
        // Revalidate and persist immediately before the backend reads
        // config.json. This also retries a recovery write that may have failed
        // transiently during application startup.
        let config = load_project_config(&manager.project_root)
            .map_err(|error| format!("Cannot read native route: {error}"))?;
        manager.runtime_layout = config.runtime_layout(&manager.project_root);
        manager.llama_server_path = preferred_llama_server_path(
            &manager.runtime_layout,
            &config.model_manager.llama_server_path,
        );
        let use_local_runtime = config
            .native_model_route()
            .map_err(|error| error.to_string())?
            .uses_local_runtime();
        if config
            .native_model_route()
            .map_err(|error| error.to_string())?
            .translation
            .uses_local_runtime()
        {
            manager.save_llama_server_path()?;
        }
        let (mut command, capture_output) = manager.native_backend_command_with_log()?;
        command
            .arg("--config")
            .arg(manager.project_root.join("config.json"))
            .arg("--corpus-url")
            .arg(CORPUS_SERVER_URL);
        if use_local_runtime {
            command.arg("--manage-llama-servers");
        }
        let mut child = crate::child_process::spawn(command)
            .map_err(|error| format!("Cannot start backend: {error}"))?;
        let log_capture = capture_output.then(|| {
            BoundedLogCapture::start(
                &mut child,
                manager.log_policy.clone(),
                std::env::var_os("XRTRANSLATE_BACKEND_CONSOLE_LOG").is_some(),
            )
        });

        #[cfg(windows)]
        {
            let created_new_job = self.job.is_none();
            if created_new_job {
                self.job = Some(KillOnCloseJob::new()?);
            }
            let job = self.job.as_ref().expect("Windows job initialized");
            if let Err(error) = job.assign(&child) {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                if let Some(capture) = log_capture {
                    capture.finish();
                }
                if created_new_job {
                    self.job = None;
                }
                return Err(error);
            }
            if created_new_job
                && let Some(corpus_child) = &self.corpus_child
                && let Err(error) = job.assign(corpus_child)
            {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                if let Some(capture) = log_capture {
                    capture.finish();
                }
                self.job = None;
                return Err(error);
            }
            self.child = Some(child);
            self.backend_ready = false;
            self.log_capture = log_capture;
        }
        #[cfg(not(windows))]
        {
            self.child = Some(child);
            self.backend_ready = false;
            self.log_capture = log_capture;
        }
        Ok(())
    }

    fn start_corpus(&mut self, manager: &BackendManager) -> Result<(), String> {
        let executable = manager.resolve_corpus_executable()?;
        // Corpus is independently built; resolve paths through its existing config contract.
        let mut config_path = manager.project_root.join("config.json");
        if xrtranslate_config::data_root(&manager.project_root) != manager.project_root {
            let config = load_project_config(&manager.project_root)?;
            let layout = config.runtime_layout(&manager.project_root);
            let mut corpus = config.prompt_context;
            corpus.database_path = layout.resolve_configured_path(&corpus.database_path);
            corpus.seed_database_path = layout.resolve_configured_path(&corpus.seed_database_path);
            let mut integrations = config.integrations;
            if let Some(path) = &mut integrations.vrcx.database_path {
                *path = layout.resolve_configured_path(&*path);
            }
            let document =
                serde_json::json!({"prompt_context": corpus, "integrations": integrations});
            config_path = layout.runtime_root().join("corpus-config.json");
            fs::create_dir_all(layout.runtime_root()).map_err(|error| error.to_string())?;
            fs::write(
                &config_path,
                serde_json::to_vec(&document).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        }
        let mut command = Command::new(executable);
        command
            .current_dir(&manager.project_root)
            .stdin(Stdio::null())
            .arg("--config")
            .arg(config_path)
            .arg("--wordbooks")
            .arg(xrtranslate_config::data_root(&manager.project_root).join("runtime/translation-history.sqlite3"));
        let mirror_to_console = std::env::var_os("XRTRANSLATE_BACKEND_CONSOLE_LOG").is_some();
        let capture_output = fs::create_dir_all(&manager.corpus_log_policy.directory).is_ok();
        if capture_output {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        } else {
            log::error!("Cannot create backend log directory; forwarding logs to the console");
            command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
        crate::child_process::hide_console(&mut command);
        let mut child = crate::child_process::spawn(command)
            .map_err(|error| format!("Cannot start XR Corpus: {error}"))?;
        self.corpus_log_capture = capture_output.then(|| {
            BoundedLogCapture::start(
                &mut child,
                manager.corpus_log_policy.clone(),
                mirror_to_console,
            )
        });
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.assign(&child)?;
        }
        self.corpus_child = Some(child);
        self.corpus_ready = false;
        Ok(())
    }
}

fn startup_error_summary(log: &str) -> Option<String> {
    log.lines().rev().find_map(|line| {
        line.find(STARTUP_ERROR_MARKER).and_then(|index| {
            let message = line[index + STARTUP_ERROR_MARKER.len()..].trim();
            (!message.is_empty()).then(|| message.to_owned())
        })
    })
}

struct BoundedLogCapture {
    readers: Vec<JoinHandle<()>>,
    writer: JoinHandle<()>,
}

impl BoundedLogCapture {
    fn start(child: &mut Child, policy: LogPolicy, mirror_to_console: bool) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<Vec<u8>>(64);
        let writer = thread::Builder::new()
            .name("backend-log-writer".into())
            .spawn(move || write_bounded_log(policy, receiver, mirror_to_console))
            .expect("backend log writer thread must start");
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(spawn_log_reader("backend-stdout", stdout, sender.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(spawn_log_reader("backend-stderr", stderr, sender.clone()));
        }
        drop(sender);
        Self { readers, writer }
    }

    fn finish(mut self) {
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        let _ = self.writer.join();
    }
}

fn spawn_log_reader(
    name: &str,
    mut stream: impl Read + Send + 'static,
    sender: mpsc::SyncSender<Vec<u8>>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut buffer = vec![0_u8; 16 * 1024];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if sender.send(buffer[..count].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .expect("backend log reader thread must start")
}

fn write_bounded_log(
    policy: LogPolicy,
    receiver: mpsc::Receiver<Vec<u8>>,
    mirror_to_console: bool,
) {
    let mut output = match RotatingLog::open(policy) {
        Ok(output) => Some(output),
        Err(error) => {
            log::error!("Cannot open backend log: {error}");
            None
        }
    };
    for chunk in receiver {
        if mirror_to_console || output.is_none() {
            let _ = std::io::stderr().write_all(&chunk);
        }
        if let Some(file) = output.as_mut()
            && let Err(error) = file.write_all(&chunk)
        {
            log::error!("Cannot write backend log: {error}");
            let _ = std::io::stderr().write_all(&chunk);
            output = None;
        }
    }
}

impl Drop for BackendManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(target_os = "android")]
pub(crate) fn project_root() -> PathBuf {
    std::env::current_dir().expect("Application storage initialized")
}

#[cfg(not(target_os = "android"))]
pub(crate) fn project_root() -> PathBuf {
    // A packaged app owns its defaults regardless of the shortcut's working directory.
    if let Ok(exe) = std::env::current_exe()
        && let Some(root) = exe.parent()
        && root.join("release-manifest.json").is_file()
    {
        return root.to_path_buf();
    }
    for start in [std::env::current_dir().ok(), std::env::current_exe().ok()] {
        let Some(start) = start else {
            continue;
        };
        let directory = if start.is_dir() {
            start
        } else {
            start.parent().map(PathBuf::from).unwrap_or(start)
        };
        for ancestor in directory.ancestors() {
            if ancestor.join("config.json").exists()
                && (ancestor.join("Cargo.toml").exists()
                    || ancestor.join("xrtranslate-backend.exe").exists()
                    || ancestor
                        .join("bin")
                        .join("xrtranslate-backend.exe")
                        .exists()
                    || ancestor.join("xrtranslate-backend").exists()
                    || ancestor.join("bin").join("xrtranslate-backend").exists())
            {
                return ancestor.into();
            }
        }
    }
    PathBuf::from(".")
}

fn load_project_config(project_root: &std::path::Path) -> Result<AppConfig, String> {
    let path = project_root.join("config.json");
    AppConfig::from_path_with_user_config(&path, project_root)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))
}

fn absolute_from_project_root(project_root: &std::path::Path, path: PathBuf) -> PathBuf {
    let candidate = RuntimeLayout::for_project_root(project_root).resolve_configured_path(path);
    std::path::absolute(&candidate).unwrap_or(candidate)
}

fn config_path_value(path: &std::path::Path) -> String {
    let value = path.display().to_string();
    if path.is_relative() {
        value.replace('\\', "/")
    } else {
        value
    }
}

#[cfg(target_os = "android")]
fn preferred_llama_server_path(_layout: &RuntimeLayout, _configured: &str) -> String {
    crate::android::native_executable("llama-server")
        .display()
        .to_string()
}

#[cfg(not(target_os = "android"))]
fn preferred_llama_server_path(layout: &RuntimeLayout, configured: &str) -> String {
    let configured = configured.trim();
    if !configured.is_empty() {
        let candidate = configured_llama_server_path(layout, configured);
        if candidate.is_file() {
            return candidate.display().to_string();
        }

        // Keep the normalized managed path visible to the installer and the
        // error UI when the runtime has not been downloaded yet. External
        // stale paths retain their original value for manual repair.
        if is_managed_llama_server_path(layout, &candidate) {
            return candidate.display().to_string();
        }
    }

    let installed =
        layout.managed_llama_server(format!("llama-server{}", std::env::consts::EXE_SUFFIX));
    let installed = std::path::absolute(&installed).unwrap_or(installed);
    if installed.is_file() {
        installed.display().to_string()
    } else {
        configured.to_owned()
    }
}

fn configured_llama_server_path(layout: &RuntimeLayout, configured: &str) -> PathBuf {
    let candidate = layout.resolve_llama_server_path(configured);
    std::path::absolute(&candidate).unwrap_or(candidate)
}

fn is_managed_llama_server_path(layout: &RuntimeLayout, path: &std::path::Path) -> bool {
    let is_supported_name = path.file_stem().is_some_and(|name| name == "llama-server")
        && match path.extension().and_then(|extension| extension.to_str()) {
            None => true,
            Some("exe") => cfg!(windows),
            Some(_) => false,
        };
    path.parent() == Some(layout.llama_cpp_directory().as_path()) && is_supported_name
}

pub(crate) fn is_local_server(server_url: &str) -> bool {
    let address = server_address(server_url).unwrap_or_default();
    let host = if let Some(ipv6) = address.strip_prefix('[') {
        ipv6.split(']').next().unwrap_or_default()
    } else {
        address.split(':').next().unwrap_or_default()
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn server_reachable(server_url: &str) -> bool {
    let timeout = if is_local_server(server_url) {
        Duration::from_millis(25)
    } else {
        Duration::from_millis(600)
    };
    probe_server_reachable(server_url, timeout)
}

pub(crate) fn probe_server_reachable(server_url: &str, timeout: Duration) -> bool {
    let Some(address) = server_address(server_url) else {
        return false;
    };
    let Ok(addresses) = address.to_socket_addrs() else {
        return false;
    };
    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, timeout).is_ok())
}

fn server_address(server_url: &str) -> Option<&str> {
    let (scheme, without_scheme) = server_url.split_once("://")?;
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss"
    ) {
        return None;
    }
    let address = without_scheme.split('/').next()?.trim();
    (!address.is_empty()).then_some(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn_short_lived_child() -> Child {
        #[cfg(unix)]
        {
            Command::new("sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn exited test child")
        }
        #[cfg(windows)]
        {
            Command::new("cmd")
                .args(["/C", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn exited test child")
        }
    }

    fn spawn_long_lived_child() -> Child {
        #[cfg(unix)]
        {
            Command::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sleeping test child")
        }
        #[cfg(windows)]
        {
            Command::new("ping")
                .args(["-n", "31", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sleeping test child")
        }
    }

    #[test]
    fn stop_inference_only_stops_backend_while_preserving_corpus() {
        let mut processes = BackendProcesses {
            child: Some(spawn_long_lived_child()),
            corpus_child: Some(spawn_long_lived_child()),
            backend_ready: true,
            corpus_ready: true,
            ..BackendProcesses::default()
        };
        assert!(processes.has_live_inference_child());
        assert!(processes.stop_inference_only());
        assert!(!processes.has_live_inference_child());
        assert!(!processes.backend_ready);
        assert!(processes.corpus_ready);
        assert!(
            processes
                .corpus_child
                .as_mut()
                .unwrap()
                .try_wait()
                .unwrap()
                .is_none(),
            "corpus process must remain alive when keep_corpus is true"
        );
        assert!(processes.stop_idle_services(false));
        assert!(!processes.has_live_corpus_child());
        assert!(!processes.corpus_ready);
        processes.shutdown();
    }

    #[test]
    fn post_ready_exit_is_reaped_while_startup_exit_is_preserved_for_error_reporting() {
        let mut ready_exited = spawn_short_lived_child();
        let _ = ready_exited.wait();
        let mut processes = BackendProcesses {
            child: Some(ready_exited),
            backend_ready: true,
            ..BackendProcesses::default()
        };
        processes.reap_exited_ready_backend();
        assert!(
            processes.child.is_none(),
            "exited post-ready backend must be reaped so next prepare() restarts cleanly"
        );
        assert!(!processes.backend_ready);

        let mut startup_exited = spawn_short_lived_child();
        let _ = startup_exited.wait();
        let mut startup_failed = BackendProcesses {
            child: Some(startup_exited),
            backend_ready: false,
            ..BackendProcesses::default()
        };
        startup_failed.reap_exited_ready_backend();
        assert!(
            startup_failed.child.is_some(),
            "pre-ready exit must remain visible to status() startup error diagnostics"
        );
        startup_failed.shutdown();
    }

    #[test]
    fn probe_server_reachable_detects_listening_endpoint_and_rejects_closed_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        assert!(probe_server_reachable(&url, Duration::from_millis(200)));
        drop(listener);
        // Privileged port 9 (Discard) is outside the ephemeral range so parallel
        // test servers binding 127.0.0.1:0 cannot reclaim it mid-assertion.
        assert!(!probe_server_reachable(
            "http://127.0.0.1:9",
            Duration::from_millis(50)
        ));
        assert!(!probe_server_reachable(
            "ftp://127.0.0.1:7890",
            Duration::from_millis(50)
        ));
    }
}
