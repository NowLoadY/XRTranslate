//! Native configuration reader for the project-root `config.json`.
//!
//! The typed fields cover the settings needed by the native backend. The full
//! parsed document remains available through [`AppConfig::raw`], so optional
//! provider settings can evolve without forcing this crate to model each one.

#![forbid(unsafe_code)]

mod context_window;
mod language;
mod models;
mod native_runtime;
mod remote;
pub mod server_identity;
pub mod storage_migration;

pub use context_window::{
    ModelContextWindow, context_model_id, default_context_window, model_context_window,
};
pub use remote::{RemoteTtsConfig, apply_remote_defaults, release_config_document};
pub use server_identity::{
    ServerIdentity, default_display_name, is_lan_host, is_server_lan_sharing_enabled,
    set_server_lan_sharing,
};
pub use xrtranslate_assets::distribution::{Distribution, data_location_file, data_root};
pub use xrtranslate_assets::remote::AsrPromptMode;

pub use models::InstalledModel;
pub use native_runtime::LlamaLaunchOptions;

use std::{
    error::Error,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::RwLock,
};

/// Serializes in-process readers and writers of `runtime/user-config.json`.
///
/// On Windows, `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` (used by
/// `NamedTempFile::persist`) returns `ERROR_ACCESS_DENIED` (os error 5) when
/// another thread has the destination file open even for reading.
static USER_CONFIG_IO_LOCK: RwLock<()> = RwLock::new(());

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
pub use xr_corpus_core::CorpusConfig as PromptContextConfig;

/// A map of provider-specific settings retained without imposing a model
/// schema on optional providers.
pub type ProviderConfigs = Map<String, Value>;

/// Stable on-disk layout for managed native runtimes.
///
/// This is deliberately limited to path resolution. Archive selection and
/// executable validation remain owned by the installer/backend layers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeLayout {
    project_root: PathBuf,
    runtime_root: PathBuf,
}

/// Persisted host selection consumed before the native backend is spawned.
/// Paths are stored relative to the project root so a packaged installation
/// remains movable and no process needs to mutate the system `PATH`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativeRuntimeSelection {
    pub schema_version: u32,
    /// Effective ONNX backend retained for schema-v1 consumers.
    pub backend: NativeRuntimeBackend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llama_cpp_backend: Option<NativeRuntimeBackend>,
    /// Physical Vulkan adapter index, selected by the host before launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vulkan_device: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onnx_backend: Option<NativeRuntimeBackend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cuda_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_dir: Option<PathBuf>,
    /// ONNX Runtime core selected for this process. CUDA markers point to the
    /// core from the same official archive as their execution providers;
    /// CPU markers point to the compact core shipped with the application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onnx_core_library: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cuda_bin_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cudnn_bin_dir: Option<PathBuf>,
    /// Exact preload order for CUDA dependency libraries. ONNX provider DLLs
    /// are loaded by the colocated ONNX Runtime core and must not be preloaded
    /// directly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preload_libraries: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeRuntimeBackend {
    Cpu,
    Cuda,
    Vulkan,
}

impl NativeRuntimeBackend {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Cuda => "CUDA",
            Self::Vulkan => "Vulkan",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedNativeRuntimeSelection {
    pub backend: NativeRuntimeBackend,
    pub llama_cpp_backend: Option<NativeRuntimeBackend>,
    pub vulkan_device: Option<u32>,
    pub onnx_backend: Option<NativeRuntimeBackend>,
    pub cuda_version: Option<String>,
    pub provider_dir: Option<PathBuf>,
    pub onnx_core_library: Option<PathBuf>,
    pub cuda_bin_dir: Option<PathBuf>,
    pub cudnn_bin_dir: Option<PathBuf>,
    pub preload_libraries: Vec<PathBuf>,
    pub fallback_reason: Option<String>,
}

impl RuntimeLayout {
    pub const DEFAULT_RUNTIME_DIRECTORY: &'static str = "runtime";
    pub const LLAMA_CPP_DIRECTORY: &'static str = "runtime/llama.cpp";
    pub const CUDA_RUNTIME_DIRECTORY: &'static str = "runtime/cuda";
    pub const CUDNN_RUNTIME_DIRECTORY: &'static str = "runtime/cudnn";
    pub const ONNX_RUNTIME_DIRECTORY: &'static str = "runtime/onnxruntime";
    pub const ONNX_CPU_RUNTIME_DIRECTORY: &'static str = "runtime/onnxruntime/cpu";
    /// Immutable Windows application resources, supplied from Visual Studio's
    /// x64 release CRT redistributable directory before any app code can run.
    /// They ship beside the GUI and each helper in `bin`, outside managed model
    /// downloads and backend selection. Debug CRT and OS DLLs are never bundled.
    pub const WINDOWS_CRT_REQUIRED_FILES: &'static [&'static str] = &[
        "msvcp140.dll",
        "msvcp140_1.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
    ];
    /// Additional redistributable components available in some VS 14.x releases.
    pub const WINDOWS_CRT_OPTIONAL_FILES: &'static [&'static str] = &[
        "concrt140.dll",
        "msvcp140_2.dll",
        "msvcp140_atomic_wait.dll",
        "msvcp140_codecvt_ids.dll",
        "vccorlib140.dll",
        "vcruntime140_threads.dll",
    ];
    #[cfg(windows)]
    pub const ONNX_CORE_LIBRARY: &'static str = "onnxruntime.dll";
    #[cfg(not(windows))]
    pub const ONNX_CORE_LIBRARY: &'static str = "libonnxruntime.so.1.28.0";
    #[cfg(windows)]
    pub const ONNX_CUDA_CORE_LIBRARY: &'static str = Self::ONNX_CORE_LIBRARY;
    #[cfg(not(windows))]
    pub const ONNX_CUDA_CORE_LIBRARY: &'static str = "libonnxruntime.so";
    pub const NATIVE_RUNTIME_SELECTION_FILE: &'static str = "runtime/native-runtime.json";
    pub const VOICE_CLONES_DIRECTORY: &'static str = "runtime/voice_clones";

    pub const VAD_MODEL_PATH: &'static str =
        "models/silero-vad/src/silero_vad/data/silero_vad.onnx";
    pub const VAD_MODEL_BYTES: u64 = 2_327_524;

    pub const SPEAKER_MODEL_PATH: &'static str =
        "models/3D-Speaker-ERes2NetV2/speaker_embedding.onnx";
    pub const SPEAKER_MODEL_BYTES: u64 = 71_964_309;

    pub const DENOISE_MODEL_PATH: &'static str = "models/gtcrn/gtcrn_simple.onnx";
    pub const DENOISE_MODEL_BYTES: u64 = 535_638;

    pub const ONNX_CPU_CORE_WIN_BYTES: u64 = 16_277_856;
    pub const ONNX_CPU_CORE_WIN_SOURCE_ARCHIVE: &'static str =
        "onnxruntime-1.28.0-windows-x86_64.zip";
    pub const ONNX_CPU_DOWNLOAD_WIN_BYTES: u64 = 17_136_128;
    pub const ONNX_CUDA12_CORE_WIN_BYTES: u64 = 16_283_448;
    pub const ONNX_CUDA13_CORE_WIN_BYTES: u64 = 16_283_488;

    pub const ONNX_CPU_CORE_LINUX_BYTES: u64 = 24_268_848;
    pub const ONNX_CPU_DOWNLOAD_LINUX_BYTES: u64 = 27_912_889;
    pub const ONNX_CUDA12_CORE_LINUX_BYTES: u64 = 27_691_993;

    #[must_use]
    pub fn for_project_root(project_root: impl AsRef<Path>) -> Self {
        Self::new(project_root, None::<&Path>)
    }

    #[must_use]
    pub fn new(
        project_root: impl AsRef<Path>,
        runtime_directory: Option<impl AsRef<Path>>,
    ) -> Self {
        let project_root = project_root.as_ref().to_path_buf();
        let runtime_directory = runtime_directory.filter(|_| !cfg!(target_os = "android"));
        let runtime_root = match runtime_directory {
            Some(dir) => {
                let dir = normalized_runtime_root(dir.as_ref());
                data_root(&project_root).join(dir)
            }
            None => data_root(&project_root).join(Self::DEFAULT_RUNTIME_DIRECTORY),
        };
        Self {
            project_root,
            runtime_root,
        }
    }

    #[must_use]
    pub fn for_config(project_root: impl AsRef<Path>, config: &ModelManagerConfig) -> Self {
        Self::new(project_root, config.runtime_directory.as_deref())
    }

    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    #[must_use]
    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    #[must_use]
    pub fn llama_cpp_directory(&self) -> PathBuf {
        self.runtime_root.join("llama.cpp")
    }

    #[must_use]
    pub fn cuda_runtime_directory(&self, cuda_version: &str) -> PathBuf {
        self.runtime_root.join("cuda").join(cuda_version)
    }

    #[must_use]
    pub fn cudnn_runtime_directory(&self, cuda_major: &str) -> PathBuf {
        self.runtime_root.join("cudnn").join(cuda_major)
    }

    #[must_use]
    pub fn onnx_runtime_directory(&self, cuda_version: &str) -> PathBuf {
        self.runtime_root
            .join("onnxruntime")
            .join(format!("cuda-{cuda_version}"))
    }

    #[must_use]
    pub fn onnx_cpu_runtime_directory(&self) -> PathBuf {
        self.runtime_root.join("onnxruntime").join("cpu")
    }

    #[must_use]
    pub fn onnx_cpu_core_library(&self) -> PathBuf {
        let managed_dir = self.onnx_cpu_runtime_directory();
        for name in [Self::ONNX_CORE_LIBRARY, Self::ONNX_CUDA_CORE_LIBRARY] {
            let candidate = managed_dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
        let bundled_dir = self.project_root.join("runtime/onnxruntime/cpu");
        for name in [Self::ONNX_CORE_LIBRARY, Self::ONNX_CUDA_CORE_LIBRARY] {
            let candidate = bundled_dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
        managed_dir.join(Self::ONNX_CUDA_CORE_LIBRARY)
    }

    #[must_use]
    pub fn sherpa_cuda_library(&self) -> Option<PathBuf> {
        let (target, name) = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => ("linux-x86_64", "libsherpa-onnx-c-api.so"),
            ("windows", "x86_64") => ("windows-x86_64", "sherpa-onnx-c-api.dll"),
            _ => return None,
        };
        let bundled = self.project_root.join("bin").join(name);
        let source = self
            .project_root
            .join("third_party/sherpa-onnx/cuda")
            .join(target)
            .join(name);
        [bundled, source].into_iter().find(|path| path.is_file())
    }

    #[must_use]
    pub fn silero_vad_model_path(&self) -> PathBuf {
        self.project_root.join(Self::VAD_MODEL_PATH)
    }

    #[must_use]
    pub fn gtcrn_model_path(&self) -> PathBuf {
        self.project_root.join(Self::DENOISE_MODEL_PATH)
    }

    #[must_use]
    pub fn speaker_embedding_model_path(&self) -> PathBuf {
        self.project_root.join(Self::SPEAKER_MODEL_PATH)
    }

    #[must_use]
    pub fn native_runtime_selection_file(&self) -> PathBuf {
        self.runtime_root.join("native-runtime.json")
    }

    #[must_use]
    pub fn voice_clones_directory(&self) -> PathBuf {
        self.runtime_root.join("voice_clones")
    }

    #[must_use]
    pub fn resolve_native_runtime_selection(
        &self,
        selection: &NativeRuntimeSelection,
    ) -> ResolvedNativeRuntimeSelection {
        let resolve =
            |path: &Option<PathBuf>| path.as_ref().map(|path| self.resolve_configured_path(path));
        ResolvedNativeRuntimeSelection {
            backend: selection.backend,
            llama_cpp_backend: selection.llama_cpp_backend,
            vulkan_device: selection.vulkan_device,
            onnx_backend: selection.onnx_backend,
            cuda_version: selection.cuda_version.clone(),
            provider_dir: resolve(&selection.provider_dir),
            onnx_core_library: resolve(&selection.onnx_core_library),
            cuda_bin_dir: resolve(&selection.cuda_bin_dir),
            cudnn_bin_dir: resolve(&selection.cudnn_bin_dir),
            preload_libraries: selection
                .preload_libraries
                .iter()
                .map(|path| self.resolve_configured_path(path))
                .collect(),
            fallback_reason: selection.fallback_reason.clone(),
        }
    }

    /// Resolves a config path against the config/project root while preserving
    /// explicit absolute paths for existing manual installations.
    #[must_use]
    pub fn resolve_configured_path(&self, configured: impl AsRef<Path>) -> PathBuf {
        xrtranslate_assets::resolve_from_project_root(&self.project_root, configured.as_ref())
    }

    /// Resolves the one shared managed executable name on Linux and Windows.
    /// Earlier Windows defaults included `.exe`; both spellings map to the
    /// platform executable only inside the managed runtime directory.
    #[must_use]
    pub fn resolve_llama_server_path(&self, configured: impl AsRef<Path>) -> PathBuf {
        let resolved = self.resolve_configured_path(configured);
        let managed = self.managed_llama_server("llama-server");
        if resolved == managed || resolved == managed.with_extension("exe") {
            self.managed_llama_server(format!("llama-server{}", std::env::consts::EXE_SUFFIX))
        } else {
            resolved
        }
    }

    #[must_use]
    pub fn managed_llama_server(&self, executable: impl AsRef<Path>) -> PathBuf {
        self.llama_cpp_directory().join(executable)
    }

    /// Returns a stable config value: managed files are stored relative to the
    /// project root, while manually selected external files remain absolute.
    #[must_use]
    pub fn config_path_for(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        path.strip_prefix(&self.project_root)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.to_path_buf())
    }

    /// Returns the writable user override document for model/provider
    /// settings. The updater preserves runtime on every supported platform.
    #[must_use]
    pub fn user_config_path(project_root: impl AsRef<Path>) -> PathBuf {
        data_root(project_root.as_ref())
            .join("runtime")
            .join("user-config.json")
    }

    /// Location used by older packaged builds before the runtime directory
    /// became the single cross-platform owner of mutable model settings.
    fn legacy_user_config_path(project_root: impl AsRef<Path>) -> PathBuf {
        let directory = if cfg!(windows) {
            std::env::var_os("LOCALAPPDATA")
                .or_else(|| std::env::var_os("APPDATA"))
                .map(PathBuf::from)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
                })
        };
        directory
            .unwrap_or_else(|| project_root.as_ref().join("runtime"))
            .join("XRTranslate")
            .join("user-config.json")
    }
}

/// Older welcome builds accidentally persisted the managed llama-server
/// executable as `runtime_directory`. Keep those user configs usable without
/// treating the executable as a directory or requiring a manual reset.
fn normalized_runtime_root(path: &Path) -> &Path {
    let is_llama_server = path.file_stem().is_some_and(|name| name == "llama-server")
        && path
            .extension()
            .is_none_or(|extension| extension.eq_ignore_ascii_case("exe"));
    let managed_directory = path
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "llama.cpp"));
    if is_llama_server && let Some(runtime_root) = managed_directory.and_then(Path::parent) {
        runtime_root
    } else {
        path
    }
}

/// Loads the immutable project defaults and applies the writable user
/// override document with recursive object merging.
pub fn load_user_config_document(
    base_path: impl AsRef<Path>,
    project_root: impl AsRef<Path>,
) -> Result<Value, ConfigError> {
    let legacy_path =
        (!cfg!(debug_assertions)).then(|| RuntimeLayout::legacy_user_config_path(&project_root));
    load_user_config_document_with_legacy(base_path, project_root, legacy_path)
}

fn load_user_config_document_with_legacy(
    base_path: impl AsRef<Path>,
    project_root: impl AsRef<Path>,
    legacy_path: Option<PathBuf>,
) -> Result<Value, ConfigError> {
    let base_path = base_path.as_ref();
    let contents = fs::read_to_string(base_path).map_err(|source| ConfigError::Read {
        path: base_path.to_path_buf(),
        source,
    })?;
    let mut document: Value = serde_json::from_str(&contents).map_err(ConfigError::InvalidJson)?;
    // Normalize shipped legacy fields before overlaying user choices. A base
    // model's context value must never migrate onto a newly selected model.
    apply_remote_defaults(&mut document);
    let override_path = RuntimeLayout::user_config_path(&project_root);
    let migrate_from = {
        let _read_guard = USER_CONFIG_IO_LOCK
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let migrate_from = legacy_path
            .as_ref()
            .filter(|path| path.is_file() && !override_path.is_file())
            .cloned();
        for path in migrate_from
            .as_ref()
            .into_iter()
            .chain(std::iter::once(&override_path))
        {
            if path.is_file() {
                let contents = fs::read_to_string(path).map_err(|source| ConfigError::Read {
                    path: path.clone(),
                    source,
                })?;
                let overlay: Value =
                    serde_json::from_str(&contents).map_err(ConfigError::InvalidJson)?;
                merge_config_values(&mut document, overlay);
            }
        }
        migrate_from
    };
    apply_remote_defaults(&mut document);
    if let Some(legacy_path) = legacy_path
        .as_ref()
        .filter(|path| path.is_file() && *path != &override_path)
    {
        if migrate_from.is_some() {
            save_user_config_document(base_path, &project_root, &document)
                .map_err(ConfigError::Migration)?;
        }
        fs::remove_file(&legacy_path).map_err(|source| ConfigError::Write {
            path: legacy_path.clone(),
            source,
        })?;
    }
    Ok(document)
}

/// Computes the minimal recursive override needed to represent `effective`
/// on top of `base`. Unchanged defaults therefore remain owned by config.json.
#[must_use]
pub fn user_config_override(base: &Value, effective: &Value) -> Option<Value> {
    if base == effective {
        return None;
    }
    match (base, effective) {
        (Value::Object(base), Value::Object(effective)) => {
            let mut changes = Map::new();
            for (key, value) in effective {
                let change = base
                    .get(key)
                    .and_then(|base_value| user_config_override(base_value, value))
                    .or_else(|| (!base.contains_key(key)).then(|| value.clone()));
                if let Some(change) = change {
                    changes.insert(key.clone(), change);
                }
            }
            Some(Value::Object(changes))
        }
        _ => Some(effective.clone()),
    }
}

/// Persists only user changes and leaves the shipped default document intact.
pub fn save_user_config_document(
    base_path: impl AsRef<Path>,
    project_root: impl AsRef<Path>,
    effective: &Value,
) -> Result<(), String> {
    let base_path = base_path.as_ref();
    let base_contents = fs::read_to_string(base_path)
        .map_err(|error| format!("Cannot read {}: {error}", base_path.display()))?;
    let mut base: Value = serde_json::from_str(&base_contents)
        .map_err(|error| format!("Invalid config.json: {error}"))?;
    base = release_config_document(base);
    let path = RuntimeLayout::user_config_path(project_root);
    let _write_guard = USER_CONFIG_IO_LOCK
        .write()
        .unwrap_or_else(|error| error.into_inner());
    match user_config_override(&base, effective) {
        Some(override_document) if !override_document.as_object().is_some_and(Map::is_empty) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("Cannot create {}: {error}", parent.display()))?;
            }
            let formatted = serde_json::to_string_pretty(&override_document)
                .map_err(|error| format!("Cannot serialize user configuration: {error}"))?;
            let mut desired = formatted;
            desired.push('\n');
            if fs::read_to_string(&path)
                .ok()
                .is_some_and(|existing| existing == desired)
            {
                return Ok(());
            }
            use std::io::Write;
            let parent = path.parent().expect("runtime config directory");
            let mut temporary = tempfile::NamedTempFile::new_in(parent)
                .map_err(|error| format!("Cannot prepare {}: {error}", path.display()))?;
            temporary
                .write_all(desired.as_bytes())
                .and_then(|()| temporary.as_file().sync_all())
                .map_err(|error| format!("Cannot save {}: {error}", path.display()))?;
            persist_temp_file_with_retry(temporary, &path)?;
        }
        _ => {
            remove_file_with_retry(&path)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_transient_windows_file_lock(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32))
}

#[cfg(not(windows))]
fn is_transient_windows_file_lock(_error: &io::Error) -> bool {
    false
}

fn persist_temp_file_with_retry(
    mut temporary: tempfile::NamedTempFile,
    path: &Path,
) -> Result<(), String> {
    #[cfg(windows)]
    const MAX_ATTEMPTS: usize = 12;
    #[cfg(not(windows))]
    const MAX_ATTEMPTS: usize = 1;

    for attempt in 0..MAX_ATTEMPTS {
        match temporary.persist(path) {
            Ok(_) => return Ok(()),
            Err(persist_error) => {
                if is_transient_windows_file_lock(&persist_error.error)
                    && attempt + 1 < MAX_ATTEMPTS
                {
                    temporary = persist_error.file;
                    std::thread::sleep(std::time::Duration::from_millis(10 * (attempt as u64 + 1)));
                    continue;
                }
                return Err(format!(
                    "Cannot replace {}: {persist_error}",
                    path.display()
                ));
            }
        }
    }
    unreachable!("MAX_ATTEMPTS is always >= 1")
}

fn remove_file_with_retry(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    const MAX_ATTEMPTS: usize = 12;
    #[cfg(not(windows))]
    const MAX_ATTEMPTS: usize = 1;

    for attempt in 0..MAX_ATTEMPTS {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if is_transient_windows_file_lock(&error) && attempt + 1 < MAX_ATTEMPTS => {
                std::thread::sleep(std::time::Duration::from_millis(10 * (attempt as u64 + 1)));
            }
            Err(error) => return Err(format!("Cannot remove {}: {error}", path.display())),
        }
    }
    unreachable!("MAX_ATTEMPTS is always >= 1")
}

fn merge_config_values(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                if let Some(existing) = base.get_mut(&key) {
                    merge_config_values(existing, value);
                } else {
                    base.insert(key, value);
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

/// The parsed native-backend configuration and the complete original JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub audio: AudioConfig,
    pub asr: AsrConfig,
    pub denoise: DenoiseConfig,
    pub speaker: SpeakerConfig,
    pub prompt_context: PromptContextConfig,
    pub integrations: IntegrationsConfig,
    pub storage: StorageConfig,
    pub translation: TranslationConfig,
    pub agent: AgentConfig,
    pub tts: TtsConfig,
    pub ocr: OcrConfig,
    pub model_manager: ModelManagerConfig,
    /// The unmodified parsed document, including sections unknown to this
    /// crate and frontend preferences.
    pub raw: Value,
    /// The source file when this configuration was loaded from disk.
    pub source_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RuntimeRequirements {
    pub llama_cpp: bool,
    /// Highest `llama.cpp` build number required by any active local model.
    /// `None` means any already-installed valid `llama.cpp` server suffices.
    pub min_llama_cpp_build: Option<u32>,
    /// A selected model uses the shared CPU ONNX runtime.
    pub onnx_cpu: bool,
    /// Managed ONNX model packages require the shared CUDA/cuDNN closure.
    /// Bundled small ONNX components do not participate in this requirement.
    pub onnx_cuda: bool,
    pub missing_api_key: bool,
}

impl AppConfig {
    /// Resolves host runtime prerequisites from every selected provider that
    /// follows the shared `provider` / `providers` / `transport` contract.
    /// New model capabilities therefore participate without UI changes.
    #[must_use]
    pub fn runtime_requirements(&self) -> RuntimeRequirements {
        let mut requirements = RuntimeRequirements::default();
        let Some(root) = self.raw.as_object() else {
            return requirements;
        };
        for (key, section) in root {
            if cfg!(target_os = "android") && key == "ocr" {
                continue;
            }
            let Some(section) = section.as_object() else {
                continue;
            };
            let Some(selected) = section.get("provider").and_then(Value::as_str) else {
                continue;
            };
            if selected == "none" {
                continue;
            }
            let Some(provider) = section
                .get("providers")
                .and_then(Value::as_object)
                .and_then(|providers| providers.get(selected))
                .and_then(Value::as_object)
            else {
                continue;
            };
            match provider.get("transport").and_then(Value::as_str) {
                Some("local") | None => requirements.llama_cpp = true,
                Some("onnx-cpu") => requirements.onnx_cpu = true,
                Some("onnx" | "onnx-cuda") => requirements.onnx_cuda = true,
                Some(_) => {
                    let account = provider
                        .get("connector")
                        .and_then(|value| {
                            serde_json::from_value::<xrtranslate_assets::remote::RemoteConnector>(
                                value.clone(),
                            )
                            .ok()
                        })
                        .and_then(|connector| connector.account_provider());
                    requirements.missing_api_key |= account.is_none()
                        && provider
                            .get("api_key")
                            .and_then(Value::as_str)
                            .is_none_or(|key| key.trim().is_empty());
                }
            }
        }
        if let Some(selection) = &self.agent.model
            && let Ok(mut agent) = self.with_text_model(selection)
        {
            agent.agent.model = None;
            let extra = agent.runtime_requirements();
            requirements.llama_cpp |= extra.llama_cpp;
            requirements.min_llama_cpp_build = requirements
                .min_llama_cpp_build
                .max(extra.min_llama_cpp_build);
            requirements.onnx_cpu |= extra.onnx_cpu;
            requirements.onnx_cuda |= extra.onnx_cuda;
            requirements.missing_api_key |= extra.missing_api_key;
        }
        for key in self.active_native_model_assets() {
            if let Some(id) = xrtranslate_assets::ModelAssetId::from_config_key(&key)
                && let Some(build) = xrtranslate_assets::manifest_for(id).minimum_llama_cpp_build
            {
                requirements.min_llama_cpp_build = Some(
                    requirements
                        .min_llama_cpp_build
                        .map_or(build, |current| current.max(build)),
                );
            }
        }
        requirements
    }

    /// Returns the resolved runtime layout for this configuration.
    #[must_use]
    pub fn runtime_layout(&self, project_root: impl AsRef<Path>) -> RuntimeLayout {
        RuntimeLayout::for_config(project_root, &self.model_manager)
    }

    /// Reads and validates JSON syntax from `path`.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref().to_path_buf();
        let contents = fs::read_to_string(&path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        let mut config = Self::from_json_str(&contents)?;
        config.source_path = Some(path);
        Ok(config)
    }

    /// Reads the project defaults and applies the user override document.
    pub fn from_path_with_user_config(
        path: impl AsRef<Path>,
        project_root: impl AsRef<Path>,
    ) -> Result<Self, ConfigError> {
        let path = path.as_ref().to_path_buf();
        let raw = load_user_config_document(&path, project_root)?;
        let mut config = Self::from_value(raw)?;
        config.source_path = Some(path);
        Ok(config)
    }

    /// Parses a `config.json` document without associating it with a path.
    pub fn from_json_str(contents: &str) -> Result<Self, ConfigError> {
        let raw: Value = serde_json::from_str(contents).map_err(ConfigError::InvalidJson)?;
        Self::from_value(raw)
    }

    /// Builds a typed configuration with declarative online defaults applied.
    pub fn from_value(mut raw: Value) -> Result<Self, ConfigError> {
        apply_remote_defaults(&mut raw);
        let typed: TypedConfig =
            serde_json::from_value(raw.clone()).map_err(ConfigError::InvalidStructure)?;
        Ok(Self {
            server: typed.server,
            audio: typed.audio,
            asr: typed.asr,
            denoise: typed.denoise,
            speaker: typed.speaker,
            prompt_context: typed.prompt_context,
            integrations: typed.integrations,
            storage: typed.storage,
            translation: typed.translation,
            agent: typed.agent,
            tts: typed.tts,
            ocr: typed.ocr,
            model_manager: typed.model_manager,
            raw,
            source_path: None,
        })
    }

    /// Resolves the common configuration contract for the selected local ASR
    /// and translation providers without knowing their concrete model family.
    /// Configuration resolves online wire connectors and model capabilities;
    /// the backend constructs the corresponding local or remote adapter.
    pub fn native_model_route(&self) -> Result<NativeModelRouteConfig, DefaultGgufValidationError> {
        let mut issues = Vec::new();
        let asr =
            active_native_provider(&self.asr.provider, &self.asr.providers, "asr", &mut issues);
        let translation = active_native_provider(
            &self.translation.provider,
            &self.translation.providers,
            "translation",
            &mut issues,
        );
        let llama_server_path = self.model_manager.llama_server_path.trim();

        if issues.is_empty() {
            Ok(NativeModelRouteConfig {
                llama_server_path: PathBuf::from(llama_server_path),
                asr: asr.expect("checked above"),
                translation: translation.expect("checked above"),
            })
        } else {
            Err(DefaultGgufValidationError { issues })
        }
    }

    /// Validates the first native, Python-free GGUF route and returns the
    /// values necessary to launch its two `llama-server` children.
    ///
    /// This validates configuration only; it intentionally does not check
    /// whether the executable, model files, or HTTP endpoints exist. Those
    /// environment checks belong to the process supervisor.
    pub fn default_gguf(&self) -> Result<DefaultGgufConfig, DefaultGgufValidationError> {
        let mut issues = Vec::new();

        if self.asr.provider.trim() != "qwen3-gguf" {
            issues.push(format!(
                "asr.provider must be \"qwen3-gguf\" for the default GGUF route (found {:?})",
                self.asr.provider
            ));
        }
        if self.translation.provider.trim() != "hunyuan" {
            issues.push(format!(
                "translation.provider must be \"hunyuan\" for the default GGUF route (found {:?})",
                self.translation.provider
            ));
        }
        let llama_server_path = required_non_empty(
            &self.model_manager.llama_server_path,
            "model_manager.llama_server_path",
            &mut issues,
        );
        let hunyuan_gguf_repo = required_non_empty(
            &self.model_manager.hunyuan_gguf_repo,
            "model_manager.hunyuan_gguf_repo",
            &mut issues,
        );
        let asr_url = required_provider_url(
            &self.asr.providers,
            "qwen3-gguf",
            "asr.providers.qwen3-gguf.url",
            &mut issues,
        );
        let translation_url = required_provider_url(
            &self.translation.providers,
            "hunyuan",
            "translation.providers.hunyuan.url",
            &mut issues,
        );
        let asr_runtime = provider_runtime_config(
            &self.asr.providers,
            "qwen3-gguf",
            "asr",
            "asr.providers.qwen3-gguf",
            &mut issues,
        );
        let translation_runtime = provider_runtime_config(
            &self.translation.providers,
            "hunyuan",
            "translation",
            "translation.providers.hunyuan",
            &mut issues,
        );

        if issues.is_empty() {
            Ok(DefaultGgufConfig {
                llama_server_path: PathBuf::from(llama_server_path.expect("checked above")),
                hunyuan_gguf_repo: hunyuan_gguf_repo.expect("checked above"),
                asr_url: asr_url.expect("checked above"),
                translation_url: translation_url.expect("checked above"),
                asr_runtime,
                translation_runtime,
            })
        } else {
            Err(DefaultGgufValidationError { issues })
        }
    }

    /// Convenience form of [`Self::default_gguf`] for callers that only need
    /// validation before their own startup logic.
    pub fn validate_default_gguf(&self) -> Result<(), DefaultGgufValidationError> {
        self.default_gguf().map(|_| ())
    }

    /// Returns the ordered native model-asset keys used by the currently
    /// selected provider objects. Plural
    /// `model_assets` takes precedence over the singular compatibility key.
    /// The UI and installer never hard-code a model name or provider pair.
    #[must_use]
    pub fn active_native_model_assets(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (provider, providers) in [
            (&self.asr.provider, &self.asr.providers),
            (&self.translation.provider, &self.translation.providers),
            (&self.tts.provider, &self.tts.providers),
            #[cfg(not(target_os = "android"))]
            (&self.ocr.provider, &self.ocr.providers),
        ] {
            let Some(model) = providers.get(provider.trim()).and_then(Value::as_object) else {
                continue;
            };
            let configured = model
                .get("model_assets")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|key| !key.is_empty())
                        .collect::<Vec<_>>()
                })
                .filter(|values| !values.is_empty())
                .unwrap_or_else(|| {
                    model
                        .get("model_asset")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|key| !key.is_empty())
                        .into_iter()
                        .collect()
                });
            for model_asset in configured {
                if !keys.iter().any(|existing| existing == model_asset) {
                    keys.push(model_asset.to_owned());
                }
            }
        }
        if let Some(selection) = &self.agent.model
            && xrtranslate_assets::ModelAssetId::from_config_key(&selection.model).is_some()
            && !keys.contains(&selection.model)
        {
            keys.push(selection.model.clone());
        }
        keys
    }
}

fn required_non_empty(value: &str, path: &str, issues: &mut Vec<String>) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        issues.push(format!("{path} must be a non-empty string"));
        None
    } else {
        Some(value.to_owned())
    }
}

fn required_provider_url(
    providers: &ProviderConfigs,
    provider: &str,
    path: &str,
    issues: &mut Vec<String>,
) -> Option<String> {
    let Some(provider_config) = providers.get(provider) else {
        issues.push(format!(
            "{path} is missing because provider {provider:?} is not configured"
        ));
        return None;
    };
    let Some(provider_config) = provider_config.as_object() else {
        issues.push(format!("{path} must be configured inside a JSON object"));
        return None;
    };
    let Some(url) = provider_config.get("url").and_then(Value::as_str) else {
        issues.push(format!("{path} must be a non-empty transport URL"));
        return None;
    };
    let url = url.trim();
    if !(url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("ws://")
        || url.starts_with("wss://"))
    {
        issues.push(format!(
            "{path} must start with http://, https://, ws://, or wss://"
        ));
        return None;
    }
    Some(url.to_owned())
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct TypedConfig {
    #[serde(default)]
    server: ServerConfig,
    #[serde(default)]
    audio: AudioConfig,
    #[serde(default)]
    asr: AsrConfig,
    #[serde(default)]
    denoise: DenoiseConfig,
    #[serde(default)]
    speaker: SpeakerConfig,
    #[serde(default)]
    prompt_context: PromptContextConfig,
    #[serde(default)]
    integrations: IntegrationsConfig,
    #[serde(default)]
    storage: StorageConfig,
    #[serde(default)]
    translation: TranslationConfig,
    #[serde(default)]
    agent: AgentConfig,
    #[serde(default)]
    tts: TtsConfig,
    #[serde(default)]
    ocr: OcrConfig,
    #[serde(default)]
    model_manager: ModelManagerConfig,
}

/// A role references existing provider settings; it never stores another credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextModelSelection {
    pub provider: String,
    /// Remote model ID or local catalogue asset ID.
    pub model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// None follows the selected translation model.
    pub model: Option<TextModelSelection>,
}

/// HTTP/WebSocket listener settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_server_port")]
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_server_port(),
        }
    }
}

/// Microphone and TTS PCM settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioConfig {
    #[serde(default = "default_pre_buffer_frames")]
    pub pre_buffer_frames: usize,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default = "default_tts_sample_rate")]
    pub tts_sample_rate: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            pre_buffer_frames: default_pre_buffer_frames(),
            sample_rate: default_sample_rate(),
            tts_sample_rate: default_tts_sample_rate(),
        }
    }
}

/// ASR selection and untyped provider options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AsrConfig {
    #[serde(default = "default_asr_provider")]
    pub provider: String,
    #[serde(default)]
    pub providers: ProviderConfigs,
    #[serde(default = "default_vad_threshold")]
    pub vad_threshold: f64,
    /// Ordinary silence required to close a short utterance.
    #[serde(default = "default_vad_silence_ms")]
    pub vad_silence_ms: u32,
    /// Duration after which a shorter micro-pause may close the utterance.
    #[serde(default = "default_vad_adaptive_after_ms")]
    pub vad_adaptive_after_ms: u32,
    /// Minimum pause approached between `vad_adaptive_after_ms` and the utterance limit.
    #[serde(default = "default_vad_adaptive_silence_ms")]
    pub vad_adaptive_silence_ms: u32,
    /// Hard limit for speech with no usable pause.
    #[serde(default = "default_vad_max_utterance_ms")]
    pub vad_max_utterance_ms: u32,
    /// Audio copied across a hard boundary to protect split phonemes.
    #[serde(default = "default_vad_overlap_ms")]
    pub vad_overlap_ms: u32,
}

impl Default for AsrConfig {
    fn default() -> Self {
        Self {
            provider: default_asr_provider(),
            providers: ProviderConfigs::new(),
            vad_threshold: default_vad_threshold(),
            vad_silence_ms: default_vad_silence_ms(),
            vad_adaptive_after_ms: default_vad_adaptive_after_ms(),
            vad_adaptive_silence_ms: default_vad_adaptive_silence_ms(),
            vad_max_utterance_ms: default_vad_max_utterance_ms(),
            vad_overlap_ms: default_vad_overlap_ms(),
        }
    }
}

impl AsrConfig {
    pub fn provider_config(&self, provider: &str) -> Option<&Value> {
        self.providers.get(provider)
    }
}

/// Native GTCRN-Light v3 speech enhancement and background noise suppression settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DenoiseConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_denoise_model_path")]
    pub model_path: PathBuf,
    #[serde(default = "default_denoise_intra_threads")]
    pub intra_threads: usize,
}

impl Default for DenoiseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model_path: default_denoise_model_path(),
            intra_threads: default_denoise_intra_threads(),
        }
    }
}

/// Native speaker-embedding and online-clustering settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerConfig {
    /// Speaker recognition is opt-in because the exported ONNX model is a
    /// separately licensed/downloaded artifact rather than part of the repo.
    #[serde(default)]
    pub enabled: bool,
    /// ERes2NetV2 ONNX file exported with 3D-Speaker's official exporter.
    #[serde(default = "default_speaker_model_path")]
    pub model_path: PathBuf,
    /// Cosine threshold above which an embedding joins an existing centroid.
    #[serde(default = "default_speaker_similarity_threshold")]
    pub similarity_threshold: f64,
    /// Lower threshold applied only to the immediately previous speaker.
    #[serde(default = "default_same_speaker_hysteresis")]
    pub same_speaker_hysteresis: f64,
    /// Required cosine advantage before changing a plausible previous speaker.
    #[serde(default = "default_speaker_switch_margin")]
    pub speaker_switch_margin: f64,
    /// Strict upper bound for per-session centroid memory.
    #[serde(default = "default_max_speakers")]
    pub max_speakers: usize,
    /// Very short speech is not reliable enough to create a voiceprint.
    #[serde(default = "default_speaker_min_utterance_ms")]
    pub min_utterance_ms: u32,
    /// ONNX Runtime CPU threads reserved for speaker embedding inference.
    #[serde(default = "default_speaker_intra_threads")]
    pub intra_threads: usize,
}

impl Default for SpeakerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_path: default_speaker_model_path(),
            similarity_threshold: default_speaker_similarity_threshold(),
            same_speaker_hysteresis: default_same_speaker_hysteresis(),
            speaker_switch_margin: default_speaker_switch_margin(),
            max_speakers: default_max_speakers(),
            min_utterance_ms: default_speaker_min_utterance_ms(),
            intra_threads: default_speaker_intra_threads(),
        }
    }
}

fn provider_runtime_config(
    providers: &ProviderConfigs,
    provider: &str,
    section: &str,
    path: &str,
    issues: &mut Vec<String>,
) -> LocalModelRuntimeConfig {
    let settings = providers.get(provider).unwrap_or(&Value::Null);
    let object = settings.as_object();
    for field in ["context_windows", "history_percentages"] {
        if settings.get(field).is_some_and(|value| !value.is_object()) {
            issues.push(format!("{path}.{field} must be an object"));
        }
    }
    // Online context capacity is independent of the local runtime's memory limit.
    let context_maximum = match object
        .and_then(|provider| provider.get("transport"))
        .and_then(Value::as_str)
    {
        None | Some("local" | "onnx-cpu" | "onnx-cuda") => 32_768,
        Some(_) => 1_048_576.max(default_context_window(section, provider, settings)),
    };
    let mut value = |field: &str, default: u32, minimum: u32, maximum: u32| {
        let raw = match field {
            "context_window_tokens" => context_window::model_override(settings, "context_windows"),
            "history_percentages" => context_window::model_override(settings, field),
            _ => object.and_then(|provider| provider.get(field)),
        };
        let Some(raw) = raw else {
            return default;
        };
        let Some(raw) = raw.as_u64().and_then(|value| u32::try_from(value).ok()) else {
            issues.push(format!("{path}.{field} must be an integer"));
            return default;
        };
        if !(minimum..=maximum).contains(&raw) {
            issues.push(format!(
                "{path}.{field} must be within {minimum}..={maximum}"
            ));
            return default;
        }
        raw
    };
    let runtime = LocalModelRuntimeConfig {
        history_percent: value("history_percentages", 100, 0, 100) as u8,
        context_window_tokens: value(
            "context_window_tokens",
            default_context_window(section, provider, settings),
            256,
            context_maximum,
        ),
        max_tokens: value(
            "max_tokens",
            if section == "asr" { 128 } else { 256 },
            16,
            4_096,
        ),
        parallel_slots: value(
            "parallel_slots",
            if section == "asr" { 1 } else { 2 },
            1,
            16,
        ) as u16,
    };
    if runtime.max_tokens.saturating_add(128) > runtime.context_window_tokens {
        issues.push(format!(
            "{path}.context_window_tokens must leave at least 128 input tokens beyond max_tokens"
        ));
    }
    runtime
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageConfig {
    #[serde(default = "default_log_directory")]
    pub log_dir: PathBuf,
    #[serde(default = "default_log_max_bytes")]
    pub log_max_bytes: u64,
    #[serde(default = "default_log_retained_files")]
    pub log_retained_files: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            log_dir: default_log_directory(),
            log_max_bytes: default_log_max_bytes(),
            log_retained_files: default_log_retained_files(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IntegrationsConfig {
    #[serde(default)]
    pub vrcx: VrcxIntegrationConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VrcxIntegrationConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_vrcx_snapshot_ttl_seconds")]
    pub snapshot_ttl_seconds: u64,
    #[serde(default = "default_vrcx_max_players")]
    pub max_players: usize,
    #[serde(default = "default_vrcx_poll_interval_ms")]
    pub poll_interval_ms: u64,
    #[serde(default)]
    pub database_path: Option<PathBuf>,
}

impl Default for VrcxIntegrationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            snapshot_ttl_seconds: default_vrcx_snapshot_ttl_seconds(),
            max_players: default_vrcx_max_players(),
            poll_interval_ms: default_vrcx_poll_interval_ms(),
            database_path: None,
        }
    }
}

/// Translation selection and untyped provider options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationConfig {
    #[serde(default = "default_translation_provider")]
    pub provider: String,
    #[serde(default)]
    pub providers: ProviderConfigs,
    #[serde(default = "default_source_lang")]
    pub source_lang: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
}

impl Default for TranslationConfig {
    fn default() -> Self {
        Self {
            provider: default_translation_provider(),
            providers: ProviderConfigs::new(),
            source_lang: default_source_lang(),
            target_lang: default_target_lang(),
        }
    }
}

impl TranslationConfig {
    pub fn provider_config(&self, provider: &str) -> Option<&Value> {
        self.providers.get(provider)
    }
}

/// Optional capability selection, disabled until the user chooses a provider.
pub type TtsConfig = OptionalProviderConfig;
pub type OcrConfig = OptionalProviderConfig;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionalProviderConfig {
    #[serde(default = "default_optional_provider")]
    pub provider: String,
    #[serde(default)]
    pub providers: ProviderConfigs,
}

impl Default for OptionalProviderConfig {
    fn default() -> Self {
        Self {
            provider: default_optional_provider(),
            providers: ProviderConfigs::new(),
        }
    }
}

impl OptionalProviderConfig {
    pub fn provider_config(&self, provider: &str) -> Option<&Value> {
        self.providers.get(provider)
    }
}

/// Paths and repositories used to manage llama.cpp-backed GGUF models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelManagerConfig {
    /// Allow local recognition and translation requests to compute concurrently.
    #[serde(default = "default_true")]
    pub parallel_inference: bool,
    #[serde(default = "default_china_modelscope_repo")]
    pub china_modelscope_repo: String,
    #[serde(default = "default_hunyuan_gguf_repo")]
    pub hunyuan_gguf_repo: String,
    #[serde(default = "default_llama_server_path")]
    pub llama_server_path: String,
    /// Release files used by the desktop client's optional llama.cpp installer.
    /// Keeping the URLs in `config.json` makes a release update a configuration
    /// change instead of a client-code change.
    #[serde(default)]
    pub llama_cpp: LlamaCppRuntimeConfig,
    /// CUDA execution-provider archives for managed in-process ONNX models.
    /// The compact CPU core is reserved for small bundled application models.
    #[serde(default)]
    pub onnxruntime: OnnxRuntimeConfig,
    /// Optional runtime root, resolved relative to `config.json` by the native
    /// backend and desktop client.
    #[serde(default, alias = "runtime_root")]
    pub runtime_directory: Option<PathBuf>,
    /// Optional models root, resolved relative to `config.json` by the native
    /// backend and desktop client.  Keeping this here prevents each frontend
    /// from inventing a different model search path.
    #[serde(default, alias = "models_root", alias = "model_root")]
    pub models_directory: Option<PathBuf>,
    /// Optional package-directory overrides for a versioned native install.
    #[serde(default)]
    pub qwen3_asr_gguf_directory: Option<PathBuf>,
    #[serde(default)]
    pub hunyuan_mt_gguf_directory: Option<PathBuf>,
    /// Optional user preference for local inference GPU device name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_gpu: Option<String>,
    /// Base bundled models (Silero VAD and 3D-Speaker diarization).
    #[serde(default)]
    pub bundled_models: Vec<BundledModelAsset>,
}

/// One verified base bundled model required by the native backend pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundledModelAsset {
    pub name: String,
    pub label: String,
    pub relative_path: String,
    pub bytes: u64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub archive_format: Option<LlamaCppArchiveFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_path: Option<String>,
}

/// A fixed llama.cpp release and its downloadable runtime archives.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlamaCppRuntimeConfig {
    /// Human-readable release identifier used in installer diagnostics.
    #[serde(default)]
    pub release: String,
    /// Page shown by the desktop client's manual-install link.
    #[serde(default)]
    pub release_page: String,
    /// Exact archive names and URLs available to the automatic installer.
    #[serde(default)]
    pub downloads: Vec<LlamaCppDownload>,
}

/// A fixed ONNX Runtime release and its downloadable CUDA providers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnnxRuntimeConfig {
    #[serde(default)]
    pub release: String,
    /// ONNX Runtime core and execution-provider archives.
    #[serde(default)]
    pub downloads: Vec<ManagedRuntimeArchive>,
    /// Universal ONNX Runtime CPU core archive downloads.
    #[serde(default)]
    pub cpu_downloads: Vec<ManagedRuntimeArchive>,
    /// CUDA math-library archives not present in llama.cpp's compact runtime
    /// bundle but required to initialize the ONNX CUDA execution provider.
    #[serde(default)]
    pub cuda_dependency_downloads: Vec<ManagedRuntimeArchive>,
    /// cuDNN archives matched by CUDA major version. Keeping this dependency
    /// declarative lets every ONNX provider share the same GPU runtime closure.
    #[serde(default)]
    pub cudnn_downloads: Vec<ManagedRuntimeArchive>,
}

/// One verified native-runtime archive. Only the declared files are retained
/// after extraction, so SDK headers, import libraries and debug artifacts do
/// not enter a managed runtime directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedRuntimeArchive {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub archive_format: LlamaCppArchiveFormat,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub cuda_version: String,
    /// Directory inside the archive that contains `required_files`.
    #[serde(default)]
    pub archive_directory: String,
    #[serde(default)]
    pub required_files: Vec<String>,
}

/// Source-compatible name retained for downstream code written against the
/// original ONNX-provider-only archive schema.
pub type OnnxRuntimeDownload = ManagedRuntimeArchive;

/// One llama.cpp archive available from the configured release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlamaCppDownload {
    pub name: String,
    pub url: String,
    /// Archive encoding used by the release artifact.
    #[serde(default)]
    pub archive_format: LlamaCppArchiveFormat,
    /// Directory inside a runtime archive containing its shared libraries.
    #[serde(default)]
    pub archive_directory: String,
    #[serde(default)]
    pub bytes: u64,
    /// Rust target family this archive can run on, for example
    /// `windows-x86_64` or `linux-x86_64`.
    #[serde(default)]
    pub target: String,
    /// Runtime role. This keeps selection independent from vendor filenames.
    #[serde(default)]
    pub kind: LlamaCppAssetKind,
    /// Executable produced by a server archive, relative to its extracted root.
    /// An empty value is normalized by the runtime installer for legacy config
    /// entries; new entries must declare it explicitly.
    #[serde(default)]
    pub executable: String,
    /// CUDA runtime version for CUDA server/runtime archives.
    #[serde(default)]
    pub cuda_version: Option<String>,
    /// Exact files required after extraction, excluding `executable`.
    #[serde(default)]
    pub required_files: Vec<String>,
    /// Required file-name prefixes, used for versioned shared libraries.
    #[serde(default)]
    pub required_file_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LlamaCppArchiveFormat {
    #[default]
    Zip,
    TarGz,
    TarBz2,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LlamaCppAssetKind {
    #[default]
    ServerCpu,
    ServerCuda,
    ServerVulkan,
    CudaRuntime,
}

impl Default for ModelManagerConfig {
    fn default() -> Self {
        Self {
            parallel_inference: true,
            china_modelscope_repo: default_china_modelscope_repo(),
            hunyuan_gguf_repo: default_hunyuan_gguf_repo(),
            llama_server_path: default_llama_server_path(),
            llama_cpp: LlamaCppRuntimeConfig::default(),
            onnxruntime: OnnxRuntimeConfig::default(),
            runtime_directory: None,
            models_directory: None,
            qwen3_asr_gguf_directory: None,
            hunyuan_mt_gguf_directory: None,
            preferred_gpu: None,
            bundled_models: Vec::new(),
        }
    }
}

impl ModelManagerConfig {
    #[must_use]
    pub fn resolved_bundled_models(&self) -> Vec<BundledModelAsset> {
        if self.bundled_models.is_empty() {
            Self::default_bundled_models()
        } else {
            // GTCRN is embedded in the application and prepared offline.
            // It never belongs in the runtime download plan.
            self.bundled_models
                .iter()
                .filter(|asset| {
                    asset.relative_path.replace('\\', "/") != RuntimeLayout::DENOISE_MODEL_PATH
                })
                .cloned()
                .collect()
        }
    }

    #[must_use]
    pub fn default_bundled_models() -> Vec<BundledModelAsset> {
        vec![
            BundledModelAsset {
                name: "silero_vad.onnx".into(),
                label: "Silero VAD".into(),
                relative_path: RuntimeLayout::VAD_MODEL_PATH.into(),
                bytes: RuntimeLayout::VAD_MODEL_BYTES,
                url: "https://raw.githubusercontent.com/snakers4/silero-vad/v6.2.1/src/silero_vad/data/silero_vad.onnx".into(),
                target: None,
                archive_format: None,
                archive_path: None,
            },
            BundledModelAsset {
                name: "speaker_embedding.onnx".into(),
                label: "3D-Speaker Diarization".into(),
                relative_path: RuntimeLayout::SPEAKER_MODEL_PATH.into(),
                bytes: 129_865_511,
                url: "https://github.com/NowLoadY/XRTranslate/releases/download/v0.2.11/XRTranslate-v0.2.11-linux-x64.zip".into(),
                target: Some("linux-x86_64".into()),
                archive_format: Some(LlamaCppArchiveFormat::Zip),
                archive_path: Some("XRTranslate-v0.2.11-linux-x64/models/3D-Speaker-ERes2NetV2/speaker_embedding.onnx".into()),
            },
            BundledModelAsset {
                name: "speaker_embedding.onnx".into(),
                label: "3D-Speaker Diarization".into(),
                relative_path: RuntimeLayout::SPEAKER_MODEL_PATH.into(),
                bytes: 121_632_051,
                url: "https://github.com/NowLoadY/XRTranslate/releases/download/v0.2.11/XRTranslate-v0.2.11-win-x64.zip".into(),
                target: Some("windows-x86_64".into()),
                archive_format: Some(LlamaCppArchiveFormat::Zip),
                archive_path: Some(RuntimeLayout::SPEAKER_MODEL_PATH.into()),
            },
        ]
    }
}

impl OnnxRuntimeConfig {
    #[must_use]
    pub fn default_cpu_downloads() -> Vec<ManagedRuntimeArchive> {
        vec![
            ManagedRuntimeArchive {
                name: "onnxruntime-linux-x64-glibc2_28-Release-1.28.2.zip".into(),
                url: "https://github.com/csukuangfj/onnxruntime-libs/releases/download/v1.28.2/onnxruntime-linux-x64-glibc2_28-Release-1.28.2.zip".into(),
                archive_format: LlamaCppArchiveFormat::Zip,
                bytes: 9_307_967,
                target: "linux-x86_64".into(),
                cuda_version: String::new(),
                archive_directory: "onnxruntime-linux-x64-glibc2_28-Release-1.28.2/lib".into(),
                required_files: vec!["libonnxruntime.so".into()],
            },
            ManagedRuntimeArchive {
                name: "onnxruntime-win-x64-MD-Release-1.28.2.tar.bz2".into(),
                url: "https://github.com/csukuangfj/onnxruntime-libs/releases/download/v1.28.2/onnxruntime-win-x64-MD-Release-1.28.2.tar.bz2".into(),
                archive_format: LlamaCppArchiveFormat::TarBz2,
                bytes: 5_936_487,
                target: "windows-x86_64".into(),
                cuda_version: String::new(),
                archive_directory: "onnxruntime-win-x64-MD-Release-1.28.2/lib".into(),
                required_files: vec!["onnxruntime.dll".into()],
            },
        ]
    }

    #[must_use]
    pub fn resolved_cpu_downloads(&self) -> Vec<ManagedRuntimeArchive> {
        if self.cpu_downloads.is_empty() {
            Self::default_cpu_downloads()
        } else {
            self.cpu_downloads.clone()
        }
    }
}

/// Configuration needed by the default native GGUF supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultGgufConfig {
    pub llama_server_path: PathBuf,
    pub hunyuan_gguf_repo: String,
    pub asr_url: String,
    pub translation_url: String,
    pub asr_runtime: LocalModelRuntimeConfig,
    pub translation_runtime: LocalModelRuntimeConfig,
}

/// Provider-neutral local model route consumed by backend provider factories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeModelRouteConfig {
    pub llama_server_path: PathBuf,
    pub asr: NativeProviderConfig,
    pub translation: NativeProviderConfig,
}

impl NativeModelRouteConfig {
    /// Returns whether at least one selected capability still needs a local
    /// llama.cpp process. Remote API routes can run without the native model
    /// executable or package files.
    #[must_use]
    pub fn uses_local_runtime(&self) -> bool {
        self.asr.uses_local_runtime() || self.translation.uses_local_runtime()
    }
}

/// Common settings shared by every native model provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeProviderConfig {
    pub provider: String,
    /// Wire protocol: local runtime, OpenAI-compatible HTTP, native DashScope
    /// HTTP, or a provider-native WebSocket.
    pub transport: String,
    pub connector: Option<xrtranslate_assets::remote::RemoteConnector>,
    pub agent_endpoint: Option<(xrtranslate_assets::remote::AgentApi, String)>,
    pub capabilities: xrtranslate_assets::remote::RemoteCapabilities,
    pub url: String,
    /// Remote model identifier. Local routes may leave this empty and use the
    /// provider's stable server alias instead.
    pub model: String,
    /// Bearer credential for remote routes. It is intentionally optional in
    /// the typed contract so settings can be edited before a key is entered.
    pub api_key: Option<String>,
    /// Stable local package key. Older configurations may omit this and let
    /// the backend provider profile choose its compatibility default.
    pub model_asset: Option<String>,
    pub runtime: LocalModelRuntimeConfig,
    pub vocabulary_weight: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalModelRuntimeConfig {
    pub context_window_tokens: u32,
    pub history_percent: u8,
    pub max_tokens: u32,
    pub parallel_slots: u16,
}

/// JSON parse/read failures for [`AppConfig`].
#[derive(Debug)]
pub enum ConfigError {
    Read { path: PathBuf, source: io::Error },
    Write { path: PathBuf, source: io::Error },
    Migration(String),
    InvalidJson(serde_json::Error),
    InvalidStructure(serde_json::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => {
                write!(
                    formatter,
                    "cannot read configuration {}: {source}",
                    path.display()
                )
            }
            Self::Write { path, source } => {
                write!(
                    formatter,
                    "cannot write configuration {}: {source}",
                    path.display()
                )
            }
            Self::Migration(message) => formatter.write_str(message),
            Self::InvalidJson(source) => {
                write!(formatter, "config.json is not valid JSON: {source}")
            }
            Self::InvalidStructure(source) => {
                write!(
                    formatter,
                    "config.json has an invalid setting type: {source}"
                )
            }
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::Migration(_) => None,
            Self::InvalidJson(source) | Self::InvalidStructure(source) => Some(source),
        }
    }
}

/// A collection of actionable problems in the native default GGUF route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultGgufValidationError {
    issues: Vec<String>,
}

impl DefaultGgufValidationError {
    pub fn issues(&self) -> &[String] {
        &self.issues
    }
}

impl fmt::Display for DefaultGgufValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("default GGUF configuration is not runnable:")?;
        for issue in &self.issues {
            write!(formatter, "\n- {issue}")?;
        }
        Ok(())
    }
}

impl Error for DefaultGgufValidationError {}

fn default_host() -> String {
    "0.0.0.0".into()
}
const fn default_server_port() -> u16 {
    7654
}
const fn default_pre_buffer_frames() -> usize {
    20
}
const fn default_sample_rate() -> u32 {
    16_000
}
const fn default_tts_sample_rate() -> u32 {
    48_000
}
fn default_asr_provider() -> String {
    "qwen3-gguf".into()
}
const fn default_vad_threshold() -> f64 {
    0.6
}
const fn default_vad_silence_ms() -> u32 {
    300
}
const fn default_vad_adaptive_after_ms() -> u32 {
    4_000
}
const fn default_vad_adaptive_silence_ms() -> u32 {
    128
}
const fn default_vad_max_utterance_ms() -> u32 {
    8_000
}
const fn default_vad_overlap_ms() -> u32 {
    256
}
fn default_denoise_model_path() -> PathBuf {
    PathBuf::from("models/gtcrn/gtcrn_simple.onnx")
}
const fn default_denoise_intra_threads() -> usize {
    1
}
fn default_speaker_model_path() -> PathBuf {
    PathBuf::from("models/3D-Speaker-ERes2NetV2/speaker_embedding.onnx")
}
const fn default_true() -> bool {
    true
}
const fn default_vrcx_snapshot_ttl_seconds() -> u64 {
    60
}
const fn default_vrcx_max_players() -> usize {
    80
}
const fn default_vrcx_poll_interval_ms() -> u64 {
    2_000
}
fn default_log_directory() -> PathBuf {
    PathBuf::from("runtime/logs")
}
const fn default_log_max_bytes() -> u64 {
    2 * 1024 * 1024
}
const fn default_log_retained_files() -> usize {
    2
}
const fn default_speaker_similarity_threshold() -> f64 {
    0.60
}
const fn default_same_speaker_hysteresis() -> f64 {
    0.08
}

fn active_native_provider(
    selected_provider: &str,
    providers: &ProviderConfigs,
    section: &str,
    issues: &mut Vec<String>,
) -> Option<NativeProviderConfig> {
    let provider = selected_provider.trim();
    if provider.is_empty() {
        issues.push(format!("{section}.provider must be a non-empty string"));
        return None;
    }
    let path = format!("{section}.providers.{provider}");
    let url = required_provider_url(providers, provider, &format!("{path}.url"), issues);
    let object = providers.get(provider).and_then(Value::as_object);
    let transport = object
        .and_then(|provider| provider.get("connector"))
        .and_then(|value| {
            serde_json::from_value::<xrtranslate_assets::remote::RemoteConnector>(value.clone())
                .ok()
        })
        .map(|connector| connector.transport().to_owned())
        .unwrap_or_else(|| {
            object
                .and_then(|provider| provider.get("transport"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("local")
                .to_owned()
        });
    if !matches!(
        transport.as_str(),
        "local" | "onnx-cpu" | "onnx-cuda" | "openai" | "dashscope" | "websocket"
    ) {
        issues.push(format!(
            "{path}.transport must be \"local\", \"onnx-cpu\", \"onnx-cuda\", \"openai\", \"dashscope\", or \"websocket\""
        ));
    }
    if let Some(url) = url.as_deref() {
        let uses_websocket_url = url.starts_with("ws://") || url.starts_with("wss://");
        if transport == "websocket" && !uses_websocket_url {
            issues.push(format!(
                "{path}.url must use ws:// or wss:// for websocket transport"
            ));
        } else if transport != "websocket" && uses_websocket_url {
            issues.push(format!(
                "{path}.url must use http:// or https:// for {transport} transport"
            ));
        }
    }
    let model = object
        .and_then(|provider| provider.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if !is_local_model_transport(&transport) && model.is_empty() {
        issues.push(format!(
            "{path}.model must be a non-empty string for remote providers"
        ));
    }
    let api_key = object
        .and_then(|provider| provider.get("api_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let account = object
        .and_then(|provider| provider.get("connector"))
        .and_then(|value| {
            serde_json::from_value::<xrtranslate_assets::remote::RemoteConnector>(value.clone())
                .ok()
        })
        .and_then(|connector| connector.account_provider());
    if !is_local_model_transport(&transport) && account.is_none() && api_key.is_none() {
        issues.push(format!(
            "{path}.api_key is required for remote API providers"
        ));
    }
    let model_asset = object
        .and_then(|provider| provider.get("model_asset"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let runtime = provider_runtime_config(providers, provider, section, &path, issues);
    let (connector, capabilities) =
        remote::resolve(section, provider, object, &transport, &path, issues);
    let agent_endpoint = if section == "translation" {
        let workspace = object
            .and_then(|o| o.get("workspace_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        remote::agent_endpoint(
            provider,
            &model,
            connector,
            url.as_deref().unwrap_or(""),
            workspace,
        )
        .unwrap_or_else(|error| {
            issues.push(format!("{path}.workspace_id: {error}"));
            None
        })
    } else {
        None
    };
    let vocabulary_weight = object
        .and_then(|provider| provider.get("vocabulary_weight"))
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .unwrap_or(4);
    if capabilities.vocabulary_bias && !matches!(vocabulary_weight, 1..=5 | 50) {
        issues.push(format!(
            "{path}.vocabulary_weight must be in 1..=5 or equal to 50"
        ));
    }
    if !issues
        .iter()
        .any(|issue| issue.starts_with(&format!("{path}.")))
    {
        match url {
            Some(url) => Some(NativeProviderConfig {
                provider: provider.to_owned(),
                transport,
                connector,
                agent_endpoint,
                capabilities,
                url,
                model,
                api_key,
                model_asset,
                runtime,
                vocabulary_weight,
            }),
            None => None,
        }
    } else {
        None
    }
}

fn is_local_model_transport(transport: &str) -> bool {
    matches!(transport, "local" | "onnx-cpu" | "onnx-cuda")
}

impl NativeProviderConfig {
    pub fn supports_reference_context(&self) -> bool {
        if self.uses_local_runtime()
            && let Ok(model) = xrtranslate_assets::language::provider_model(
                &self.provider,
                self.model_asset.as_deref(),
                xrtranslate_assets::ModelCapability::Translation,
            )
            && let Some(xrtranslate_assets::ModelRuntime::LlamaTextChat {
                allow_reference_context,
                ..
            }) = model.runtime
        {
            return allow_reference_context;
        }
        self.capabilities.supports_context
    }

    pub fn supports_audio_streaming(&self) -> bool {
        self.connector
            .is_some_and(|connector| connector.supports_audio_streaming())
            && self.capabilities.streaming
                == xrtranslate_assets::remote::RemoteStreaming::Cumulative
    }

    /// Instruction capability is declared by the model, not its prompt format.
    /// General chat includes single-request instructions.
    pub fn supports_ask(&self) -> Result<bool, String> {
        if !self.uses_local_runtime() {
            return Ok(self.capabilities.supports_ask || self.capabilities.supports_chat);
        }
        let model = xrtranslate_assets::language::provider_model(
            &self.provider,
            self.model_asset.as_deref(),
            xrtranslate_assets::ModelCapability::Translation,
        )?;
        match model.runtime {
            Some(xrtranslate_assets::ModelRuntime::LlamaTextChat {
                supports_ask,
                supports_chat,
                ..
            }) => Ok(supports_ask || supports_chat),
            _ => Err("selected translation model has no instruction capability contract".into()),
        }
    }

    /// Whether the selected translation model supports general chat.
    pub fn supports_chat(&self) -> Result<bool, String> {
        if !self.uses_local_runtime() {
            return Ok(self.capabilities.supports_chat);
        }
        let model = xrtranslate_assets::language::provider_model(
            &self.provider,
            self.model_asset.as_deref(),
            xrtranslate_assets::ModelCapability::Translation,
        )?;
        match model.runtime {
            Some(xrtranslate_assets::ModelRuntime::LlamaTextChat { supports_chat, .. }) => {
                Ok(supports_chat)
            }
            _ => Err("selected translation model has no chat capability contract".into()),
        }
    }

    /// One model contract for Prompt Studio and inference, resolved from the same
    /// local model card or normalized remote capabilities as the connector.
    pub fn translation_prompt_profile(
        &self,
    ) -> Result<xrtranslate_assets::TranslationPromptProfile, String> {
        if !self.uses_local_runtime() {
            return Ok(self.capabilities.translation_prompt_profile);
        }
        let model = xrtranslate_assets::language::provider_model(
            &self.provider,
            self.model_asset.as_deref(),
            xrtranslate_assets::ModelCapability::Translation,
        )?;
        match model.runtime {
            Some(xrtranslate_assets::ModelRuntime::LlamaTextChat { prompt_style, .. }) => {
                Ok(prompt_style)
            }
            _ => Err("selected translation model has no prompt contract".into()),
        }
    }

    #[must_use]
    pub fn uses_local_runtime(&self) -> bool {
        is_local_model_transport(&self.transport)
    }
}
const fn default_speaker_switch_margin() -> f64 {
    0.03
}
const fn default_max_speakers() -> usize {
    8
}
const fn default_speaker_min_utterance_ms() -> u32 {
    750
}
const fn default_speaker_intra_threads() -> usize {
    2
}
fn default_translation_provider() -> String {
    "hunyuan".into()
}
fn default_source_lang() -> String {
    "auto".into()
}
fn default_target_lang() -> String {
    "zh,en".into()
}
fn default_optional_provider() -> String {
    "none".into()
}
fn default_china_modelscope_repo() -> String {
    "NowLoadYCN/XRTranslate-Mirror".into()
}
fn default_hunyuan_gguf_repo() -> String {
    "tencent/Hy-MT2-1.8B-GGUF".into()
}
fn default_llama_server_path() -> String {
    "runtime/llama.cpp/llama-server".into()
}

#[cfg(test)]
mod user_config_concurrency_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn concurrent_reads_and_saves_do_not_fail_on_windows_replace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base_path = dir.path().join("config.json");
        let base = serde_json::json!({
            "model_manager": {
                "llama_server_path": "runtime/llama.cpp/llama-server"
            }
        });
        fs::write(&base_path, serde_json::to_string_pretty(&base).unwrap()).unwrap();

        let initial = serde_json::json!({
            "model_manager": {
                "llama_server_path": "runtime/llama.cpp/llama-server-0"
            }
        });
        save_user_config_document(&base_path, dir.path(), &initial).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let stop = Arc::clone(&stop);
            let base_path = base_path.clone();
            let root = dir.path().to_path_buf();
            readers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let doc = load_user_config_document(&base_path, &root)
                        .expect("concurrent config read should succeed");
                    assert!(doc["model_manager"]["llama_server_path"].is_string());
                }
            }));
        }

        for i in 1..=60 {
            let updated = serde_json::json!({
                "model_manager": {
                    "llama_server_path": format!("runtime/llama.cpp/llama-server-{i}")
                }
            });
            save_user_config_document(&base_path, dir.path(), &updated)
                .expect("concurrent config save should succeed without access denied");
        }
        // Saving identical contents should also succeed without error.
        let unchanged = serde_json::json!({
            "model_manager": {
                "llama_server_path": "runtime/llama.cpp/llama-server-60"
            }
        });
        save_user_config_document(&base_path, dir.path(), &unchanged).unwrap();

        stop.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.join().unwrap();
        }
    }
}
