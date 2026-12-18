//! Native llama.cpp runtime discovery and installation.
//!
//! The configured `model_manager.llama_cpp.downloads` list is the contract:
//! CUDA and Vulkan selection follows verified GPU capabilities and the selected
//! packages' memory requirements. CPU llama.cpp uses system RAM. Bundled small ONNX components remain
//! a separate resource class; their missing files can be repaired here, reusing
//! a compatible local ONNX core before scheduling any download.

use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    thread,
};
#[cfg(any(not(target_os = "android"), test))]
use xrtranslate_config::ManagedRuntimeArchive;
use xrtranslate_config::{
    AppConfig, LlamaCppArchiveFormat, LlamaCppAssetKind, LlamaCppRuntimeConfig,
    NativeRuntimeBackend, NativeRuntimeSelection, OnnxRuntimeConfig, RuntimeLayout,
    RuntimeRequirements,
};
use xrtranslate_download::{
    DEFAULT_CHINA_MODELSCOPE_REPO, DownloadCancellation, DownloadClient, DownloadSource,
    DownloadSpec, MirrorRegion,
};

#[cfg(any(not(target_os = "android"), test))]
const TURING_COMPUTE_CAPABILITY: (u16, u16) = (7, 5);
#[cfg(any(not(target_os = "android"), test))]
const BLACKWELL_MINIMUM_CUDA: (u16, u16) = (12, 8);
#[cfg(any(not(target_os = "android"), test))]
mod bundled_cpu;
mod hardware;
use hardware::Hardware;
pub use hardware::LocalModelAvailability;
pub(crate) use hardware::{CPU_DEVICE, NVIDIA_APP_URL};
#[cfg(any(not(target_os = "android"), test))]
use hardware::{NvidiaCuda, VulkanGpu};

type RuntimeBackend = NativeRuntimeBackend;

#[derive(Clone, Debug)]
struct RuntimeSelection {
    assets: Vec<ReleaseAsset>,
    backend: RuntimeBackend,
    executable: String,
    vulkan_device: Option<u32>,
    fallback_reason: Option<String>,
    min_build: Option<u32>,
}

#[derive(Clone, Debug)]
struct OnnxRuntimeSelection {
    backend: RuntimeBackend,
    provider: Option<ManagedRuntimeAsset>,
    cuda_runtime: Option<ReleaseAsset>,
    cuda_dependency: Option<ManagedRuntimeAsset>,
    cudnn: Option<ManagedRuntimeAsset>,
    cuda_version: Option<String>,
    fallback_reason: Option<String>,
}

#[derive(Clone, Debug)]
struct RuntimePlan {
    llama_cpp: Option<RuntimeSelection>,
    onnx: Option<OnnxRuntimeSelection>,
    downloads: Vec<RuntimeDownload>,
    updating_existing_runtime: bool,
    marker_ready: bool,
    requirements: RuntimeRequirements,
    model_assets: Vec<xrtranslate_assets::ModelAssetId>,
    local_models: LocalModelAvailability,
    blocking_error: Option<String>,
}

impl RuntimePlan {
    fn total_bytes(&self) -> u64 {
        self.downloads.iter().map(|download| download.bytes).sum()
    }

    fn backend(&self) -> RuntimeBackend {
        self.onnx
            .as_ref()
            .map(|selection| selection.backend)
            .or_else(|| self.llama_cpp.as_ref().map(|selection| selection.backend))
            .unwrap_or(RuntimeBackend::Cpu)
    }

    fn is_ready(&self) -> bool {
        self.blocking_error.is_none() && self.downloads.is_empty() && self.marker_ready
    }

    fn requires_marker_repair(&self) -> bool {
        self.blocking_error.is_none() && self.downloads.is_empty() && !self.marker_ready
    }
}

#[derive(Clone, Debug)]
pub enum RuntimeInstallState {
    Idle,
    Detecting,
    Ready,
    Downloading {
        asset: String,
        downloaded: u64,
        total: u64,
    },
    Extracting,
    Installed,
    Failed(String),
}

/// One missing archive selected for this computer's managed runtime closure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeDownload {
    pub label: String,
    pub archive_name: String,
    pub bytes: u64,
}

impl RuntimeInstallState {
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Detecting | Self::Downloading { .. } | Self::Extracting
        )
    }
}

#[derive(Debug)]
enum Event {
    Prepared(Result<RuntimePlan, String>),
    Downloading {
        asset: String,
        downloaded: u64,
        total: u64,
    },
    Extracting,
    SourceFallbackAvailable,
    Cancelled,
    // Only a real llama executable is returned to host coordination. An ONNX
    // marker is an installation side effect, never an executable candidate.
    Finished(Result<Option<PathBuf>, String>),
}

/// One background worker for the optional automatic llama.cpp installer.
pub struct RuntimeInstaller {
    state: RuntimeInstallState,
    events: Option<Receiver<Event>>,
    selection: Option<RuntimePlan>,
    proxy_url: Option<String>,
    use_mirror: bool,
    mirror_region: MirrorRegion,
    cancellation: Option<DownloadCancellation>,
    active_project_root: Option<PathBuf>,
    restart_after_source_switch: bool,
    paused: bool,
    download_progress: Option<(u64, u64)>,
    source_fallback_available: bool,
}

impl Default for RuntimeInstaller {
    fn default() -> Self {
        Self {
            state: RuntimeInstallState::Idle,
            events: None,
            selection: None,
            proxy_url: None,
            use_mirror: false,
            mirror_region: MirrorRegion::Global,
            cancellation: None,
            active_project_root: None,
            restart_after_source_switch: false,
            paused: false,
            download_progress: None,
            source_fallback_available: false,
        }
    }
}

impl RuntimeInstaller {
    pub fn set_proxy_url(&mut self, proxy_url: &str) {
        self.proxy_url = (!proxy_url.trim().is_empty()).then(|| proxy_url.trim().to_owned());
    }

    pub fn set_mirror_region(&mut self, region: MirrorRegion) {
        self.mirror_region = region;
    }

    /// Switches the source of the same pinned archives. In-flight downloads
    /// stop cooperatively before resuming their verified partial files.
    pub fn switch_download_source(
        &mut self,
        _project_root: PathBuf,
        use_mirror: bool,
    ) -> Result<(), String> {
        if self.use_mirror == use_mirror {
            return Ok(());
        }
        self.use_mirror = use_mirror;
        if self.cancellation.is_some() && self.is_busy() && !self.paused {
            self.restart_after_source_switch = true;
            if let Some(cancellation) = &self.cancellation {
                cancellation.cancel();
            }
            return Ok(());
        }
        Ok(())
    }

    #[must_use]
    pub const fn use_mirror(&self) -> bool {
        self.use_mirror
    }
    #[must_use]
    pub fn state(&self) -> &RuntimeInstallState {
        &self.state
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.state.is_busy()
    }

    /// Pause takes effect cooperatively; the worker remains busy until its
    /// file handles close. Its plan, chosen source and partial bytes survive.
    pub fn pause(&mut self) -> Result<(), String> {
        if self.paused {
            return Ok(());
        }
        let cancellation = self
            .cancellation
            .as_ref()
            .ok_or_else(|| "The runtime is not downloading.".to_owned())?;
        self.paused = true;
        self.restart_after_source_switch = false;
        cancellation.cancel();
        Ok(())
    }

    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    #[must_use]
    pub fn download_progress(&self) -> Option<(u64, u64)> {
        match &self.state {
            RuntimeInstallState::Downloading {
                downloaded, total, ..
            } => Some((*downloaded, *total)),
            _ => self.download_progress,
        }
    }

    #[must_use]
    pub fn download_size_bytes(&self) -> Option<u64> {
        self.selection.as_ref().map(RuntimePlan::total_bytes)
    }

    #[must_use]
    pub fn planned_downloads(&self) -> &[RuntimeDownload] {
        self.selection
            .as_ref()
            .map_or(&[], |selection| selection.downloads.as_slice())
    }

    #[must_use]
    pub fn plan_is_ready(&self) -> bool {
        self.selection.as_ref().is_some_and(RuntimePlan::is_ready)
    }

    #[must_use]
    pub fn plan_matches(
        &self,
        requirements: RuntimeRequirements,
        model_assets: &[xrtranslate_assets::ModelAssetId],
    ) -> bool {
        self.selection.as_ref().is_some_and(|selection| {
            selection.requirements == requirements && selection.model_assets == model_assets
        })
    }

    #[must_use]
    pub fn has_plan(&self) -> bool {
        self.selection.is_some()
    }

    #[must_use]
    pub fn backend_label(&self) -> Option<&'static str> {
        self.selection
            .as_ref()
            .filter(|selection| selection.blocking_error.is_none())
            .map(|selection| selection.backend().label())
    }

    #[must_use]
    pub fn local_model_availability(&self) -> LocalModelAvailability {
        if matches!(self.state, RuntimeInstallState::Detecting) {
            return LocalModelAvailability::Detecting;
        }
        if let RuntimeInstallState::Failed(error) = &self.state
            && self.selection.is_none()
        {
            return LocalModelAvailability::Unavailable(error.clone());
        }
        self.selection
            .as_ref()
            .map(|plan| plan.local_models.clone())
            .unwrap_or(LocalModelAvailability::Detecting)
    }

    #[must_use]
    pub fn cuda_version_label(&self) -> Option<&str> {
        let plan = self.selection.as_ref()?;
        plan.onnx
            .as_ref()
            .and_then(|selection| selection.cuda_version.as_deref())
            .or_else(|| {
                plan.llama_cpp.as_ref().and_then(|selection| {
                    selection
                        .assets
                        .iter()
                        .find(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime)
                        .and_then(|asset| asset.cuda_version.as_deref())
                })
            })
    }

    #[must_use]
    pub fn fallback_reason(&self) -> Option<&str> {
        let plan = self.selection.as_ref()?;
        plan.onnx
            .as_ref()
            .and_then(|selection| selection.fallback_reason.as_deref())
            .or_else(|| {
                plan.llama_cpp
                    .as_ref()
                    .and_then(|selection| selection.fallback_reason.as_deref())
            })
    }

    /// Rebuilds the union plan after provider choices change. Only required
    /// consumers participate, and CUDA archives shared by llama.cpp and ONNX
    /// are counted once.
    pub fn prepare_for(
        &mut self,
        project_root: PathBuf,
        requirements: RuntimeRequirements,
    ) -> Result<(), String> {
        if self.is_busy() {
            return Err("A native runtime installation is already running.".into());
        }
        let (sender, receiver) = unbounded();
        let worker_root = project_root.clone();
        thread::Builder::new()
            .name("native-runtime-planner".into())
            .spawn(move || {
                let result = configured_runtime_plan(&worker_root, requirements);
                let _ = sender.send(Event::Prepared(result));
            })
            .map_err(|error| format!("Cannot start native runtime planner: {error}"))?;
        self.selection = None;
        self.download_progress = None;
        self.state = RuntimeInstallState::Detecting;
        self.events = Some(receiver);
        self.active_project_root = Some(project_root);
        Ok(())
    }

    pub fn install_recommended(&mut self, project_root: PathBuf) -> Result<(), String> {
        if self.is_busy() {
            return Err("A llama.cpp installation is already running.".into());
        }
        let selection = self.selection.clone().ok_or_else(|| {
            "The llama.cpp download plan is not ready. Wait for hardware detection to finish."
                .to_owned()
        })?;
        if let Some(error) = selection.blocking_error.as_deref() {
            return Err(error.to_owned());
        }
        let (sender, receiver) = unbounded();
        let proxy_url = self.proxy_url.clone();
        let source = DownloadSource::from_mirror_and_region(self.use_mirror, self.mirror_region);
        let cancellation = DownloadCancellation::default();
        let worker_cancellation = cancellation.clone();
        let worker_root = project_root.clone();
        thread::Builder::new()
            .name("llama-cpp-installer".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("Cannot create download runtime: {error}"))
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            install_runtime_plan(
                                worker_root.clone(),
                                selection,
                                sender.clone(),
                                proxy_url.as_deref(),
                                source,
                                worker_cancellation.clone(),
                            )
                            .await
                        })
                    });
                if result.is_err() && worker_cancellation.is_cancelled() {
                    let _ = sender.send(Event::Cancelled);
                } else {
                    let _ = sender.send(Event::Finished(result));
                }
            })
            .map_err(|error| format!("Cannot start llama.cpp installer: {error}"))?;
        let (downloaded, total) = self
            .download_progress
            .unwrap_or((0, self.download_size_bytes().unwrap_or(0)));
        self.download_progress = Some((downloaded, total));
        self.paused = false;
        self.restart_after_source_switch = false;
        self.source_fallback_available = false;
        self.state = RuntimeInstallState::Downloading {
            asset: String::new(),
            downloaded,
            total,
        };
        self.events = Some(receiver);
        self.cancellation = Some(cancellation);
        self.active_project_root = Some(project_root);
        Ok(())
    }

    #[must_use]
    pub fn is_updating_existing_runtime(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|plan| plan.updating_existing_runtime)
    }

    #[must_use]
    pub fn managed_resources_are_present(&self, project_root: &Path) -> bool {
        let Ok(config) = load_app_config(project_root) else {
            return false;
        };
        let layout = config.runtime_layout(project_root);
        if !is_managed_runtime_root(&layout, project_root) {
            return false;
        }
        layout.llama_cpp_directory().is_dir()
            || directory_has_managed_subdirs(&layout.runtime_root().join("cuda"), &[])
            || directory_has_managed_subdirs(&layout.runtime_root().join("onnxruntime"), &["cpu"])
            || directory_has_managed_subdirs(&layout.runtime_root().join("cudnn"), &[])
    }

    /// Removes every runtime component managed by the download catalogue while
    /// preserving the packaged CPU ONNX core and any user-selected external
    /// runtime directory.
    pub fn delete_managed_resources(&mut self, project_root: &Path) -> Result<(), String> {
        if self.is_busy() {
            return Err("Wait for runtime preparation before deleting runtime resources.".into());
        }
        let config = load_app_config(project_root)?;
        let layout = config.runtime_layout(project_root);
        if !is_managed_runtime_root(&layout, project_root) {
            return Err(
                "The selected runtime directory is external and will not be deleted automatically."
                    .into(),
            );
        }

        remove_managed_directory(&layout.llama_cpp_directory())?;
        remove_managed_directory(&layout.runtime_root().join("cuda"))?;
        remove_managed_directory(&layout.runtime_root().join("cudnn"))?;
        remove_managed_subdirs_except(&layout.runtime_root().join("onnxruntime"), &["cpu"])?;
        match fs::remove_file(layout.native_runtime_selection_file()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot remove native runtime marker: {error}")),
        }
        clear_all_runtime_staging(layout.runtime_root())?;
        self.state = RuntimeInstallState::Idle;
        self.events = None;
        self.selection = None;
        self.cancellation = None;
        self.active_project_root = None;
        self.paused = false;
        self.download_progress = None;
        self.restart_after_source_switch = false;
        self.source_fallback_available = false;
        Ok(())
    }

    pub fn poll(&mut self) -> Option<PathBuf> {
        let Some(events) = &self.events else {
            return None;
        };
        let mut finished = false;
        let mut repair_prepared_marker = false;
        let mut retry_from_mirror = false;
        let mut installed_executable = None;
        loop {
            match events.try_recv() {
                Ok(Event::Prepared(result)) => {
                    match result {
                        Ok(selection) => {
                            repair_prepared_marker = selection.requires_marker_repair();
                            self.state = selection
                                .blocking_error
                                .as_ref()
                                .map_or(RuntimeInstallState::Ready, |error| {
                                    RuntimeInstallState::Failed(error.clone())
                                });
                            self.selection = Some(selection);
                        }
                        Err(error) => self.state = RuntimeInstallState::Failed(error),
                    }
                    finished = true;
                    break;
                }
                Ok(Event::Downloading {
                    asset,
                    downloaded,
                    total,
                }) => {
                    self.download_progress = Some((downloaded, total));
                    self.state = RuntimeInstallState::Downloading {
                        asset,
                        downloaded,
                        total,
                    };
                }
                Ok(Event::Extracting) => self.state = RuntimeInstallState::Extracting,
                Ok(Event::SourceFallbackAvailable) => self.source_fallback_available = true,
                Ok(Event::Cancelled) => {
                    self.state = RuntimeInstallState::Ready;
                    finished = true;
                    break;
                }
                Ok(Event::Finished(result)) => {
                    if result.is_ok()
                        && let Some(selection) = self.selection.as_mut()
                    {
                        selection.downloads.clear();
                        selection.marker_ready = true;
                    }
                    self.state = match result {
                        Ok(executable) => {
                            self.paused = false;
                            self.restart_after_source_switch = false;
                            if let Some((_, total)) = self.download_progress {
                                self.download_progress = Some((total, total));
                            }
                            installed_executable = executable;
                            RuntimeInstallState::Installed
                        }
                        Err(error) => {
                            retry_from_mirror = self.source_fallback_available
                                && !self.use_mirror
                                && !self.paused
                                && !self.restart_after_source_switch;
                            RuntimeInstallState::Failed(error)
                        }
                    };
                    finished = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.state = RuntimeInstallState::Failed(
                        "The llama.cpp installer stopped unexpectedly.".into(),
                    );
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.events = None;
            self.cancellation = None;
            let project_root = self.active_project_root.take();
            if repair_prepared_marker && !self.paused {
                if let Some(project_root) = project_root
                    && let Err(error) = self.install_recommended(project_root)
                {
                    self.state = RuntimeInstallState::Failed(error);
                }
            } else if self.restart_after_source_switch && !self.paused {
                self.restart_after_source_switch = false;
                if let Some(project_root) = project_root
                    && let Err(error) = self.install_recommended(project_root)
                {
                    self.state = RuntimeInstallState::Failed(error);
                }
            } else if retry_from_mirror {
                if let Some(project_root) = project_root {
                    let result = self
                        .switch_download_source(project_root.clone(), true)
                        .and_then(|()| self.install_recommended(project_root));
                    if let Err(error) = result {
                        self.state = RuntimeInstallState::Failed(error);
                    }
                }
            }
        }
        installed_executable
    }
}

const ARCHIVE_RECEIPT_FILE: &str = ".xrtranslate-archive.json";

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct InstalledRuntimeReceipt {
    #[serde(default)]
    slots: std::collections::BTreeMap<String, ArchiveStamp>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct ArchiveStamp {
    name: String,
    bytes: u64,
}

fn load_archive_receipt(directory: &Path) -> Option<InstalledRuntimeReceipt> {
    let bytes = fs::read(directory.join(ARCHIVE_RECEIPT_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn slot_matches_or_legacy_untracked(
    directory: &Path,
    slot: &str,
    name: &str,
    bytes: u64,
) -> bool {
    let Some(receipt) = load_archive_receipt(directory) else {
        return true;
    };
    receipt
        .slots
        .get(slot)
        .is_none_or(|stamp| stamp.name == name && stamp.bytes == bytes)
}

fn slot_matches_recorded(directory: &Path, slot: &str, name: &str, bytes: u64) -> bool {
    load_archive_receipt(directory)
        .and_then(|receipt| receipt.slots.get(slot).cloned())
        .is_some_and(|stamp| stamp.name == name && stamp.bytes == bytes)
}

fn record_archive_receipt(directory: &Path, entries: &[(&str, &str, u64)]) -> Result<(), String> {
    if !directory.is_dir() {
        return Ok(());
    }
    let mut receipt = load_archive_receipt(directory).unwrap_or_default();
    let mut changed = !directory.join(ARCHIVE_RECEIPT_FILE).is_file();
    for &(slot, name, bytes) in entries {
        let stamp = ArchiveStamp {
            name: name.to_owned(),
            bytes,
        };
        if receipt.slots.get(slot) != Some(&stamp) {
            receipt.slots.insert(slot.to_owned(), stamp);
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    let mut serialized = serde_json::to_vec_pretty(&receipt)
        .map_err(|error| format!("Cannot serialize runtime archive receipt: {error}"))?;
    serialized.push(b'\n');
    let path = directory.join(ARCHIVE_RECEIPT_FILE);
    let temporary = directory.join(format!(".xrtranslate-archive.json.tmp-{}", std::process::id()));
    fs::write(&temporary, serialized)
        .map_err(|error| format!("Cannot write {}: {error}", path.display()))?;
    atomic_replace_file(&temporary, &path)
}

fn has_obsolete_onnx_versioned_core(directory: &Path, required_files: &[String]) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("libonnxruntime.so.")
            && !required_files.iter().any(|required| required == name.as_ref())
    })
}

fn parse_llama_cpp_build(name: &str) -> Option<u32> {
    for segment in name.split(['-', '_', '.', '/']) {
        if let Some(digits) = segment.strip_prefix('b')
            && !digits.is_empty()
            && digits.bytes().all(|byte| byte.is_ascii_digit())
            && let Ok(build) = digits.parse::<u32>()
        {
            return Some(build);
        }
    }
    None
}

fn installed_llama_cpp_build(directory: &Path) -> Option<u32> {
    let receipt = load_archive_receipt(directory)?;
    receipt
        .slots
        .get("server")
        .and_then(|stamp| parse_llama_cpp_build(&stamp.name))
}

fn llama_server_is_ready(layout: &RuntimeLayout, selection: &RuntimeSelection) -> bool {
    let directory = layout.llama_cpp_directory();
    let server_assets = selection
        .assets
        .iter()
        .filter(|asset| asset.kind != LlamaCppAssetKind::CudaRuntime)
        .collect::<Vec<_>>();
    if let Some(min_build) = selection.min_build
        && installed_llama_cpp_build(&directory).is_none_or(|installed| installed < min_build)
    {
        return false;
    }
    let server_files = server_assets
        .iter()
        .flat_map(|asset| asset.required_files.iter().cloned())
        .collect::<Vec<_>>();
    let server_prefixes = server_assets
        .iter()
        .flat_map(|asset| asset.required_file_prefixes.iter().cloned())
        .collect::<Vec<_>>();
    let cuda_version = selection
        .assets
        .iter()
        .find(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime)
        .and_then(|asset| asset.cuda_version.as_deref());
    validate_runtime_files(
        &directory,
        &selection.executable,
        &server_files,
        &server_prefixes,
    )
    .is_ok()
        && installed_llama_backend_matches(layout, selection.backend, cuda_version)
}

fn cuda_runtime_is_ready(directory: &Path, asset: &ReleaseAsset) -> bool {
    validate_required_prefixes(directory, &asset.required_file_prefixes).is_ok()
}

fn cuda_dependency_is_ready(directory: &Path, asset: &ManagedRuntimeAsset) -> bool {
    slot_matches_or_legacy_untracked(directory, "cuda_dependency", &asset.name, asset.size)
        && validate_required_files(directory, &asset.required_files).is_ok()
}

fn cudnn_runtime_is_ready(directory: &Path, asset: &ManagedRuntimeAsset) -> bool {
    slot_matches_or_legacy_untracked(directory, "cudnn", &asset.name, asset.size)
        && validate_required_files(directory, &asset.required_files).is_ok()
}

fn onnx_provider_is_ready(directory: &Path, asset: &ManagedRuntimeAsset) -> bool {
    slot_matches_recorded(directory, "onnx_provider", &asset.name, asset.size)
        && validate_required_files(directory, &asset.required_files).is_ok()
        && !has_obsolete_onnx_versioned_core(directory, &asset.required_files)
}

fn is_managed_runtime_root(layout: &RuntimeLayout, project_root: &Path) -> bool {
    paths_refer_to_same_location(
        layout.runtime_root(),
        RuntimeLayout::for_project_root(project_root).runtime_root(),
    )
}

fn directory_has_managed_subdirs(parent: &Path, ignored: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir(parent) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        !name.starts_with('.')
            && !ignored.iter().any(|skip| *skip == name.as_ref())
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
    })
}

fn remove_managed_subdirs_except(parent: &Path, keep: &[&str]) -> Result<(), String> {
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Cannot inspect managed runtime folder {}: {error}",
                parent.display()
            ));
        }
    };
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "Cannot inspect managed runtime entry in {}: {error}",
                parent.display()
            )
        })?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let keep_entry = keep.iter().any(|allowed| *allowed == name.as_ref());
        if !keep_entry && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_managed_directory(&entry.path())?;
        }
    }
    let _ = fs::remove_dir(parent);
    Ok(())
}

fn paths_refer_to_same_location(left: &Path, right: &Path) -> bool {
    let left = std::path::absolute(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::path::absolute(right).unwrap_or_else(|_| right.to_path_buf());
    left == right
}

fn remove_managed_directory(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Cannot remove managed runtime resource {}: {error}",
            path.display()
        )),
    }
}

#[derive(Clone, Debug)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    archive_format: LlamaCppArchiveFormat,
    archive_directory: String,
    kind: LlamaCppAssetKind,
    #[cfg(any(not(target_os = "android"), test))]
    target: String,
    cuda_version: Option<String>,
    #[cfg(any(not(target_os = "android"), test))]
    executable: String,
    required_files: Vec<String>,
    required_file_prefixes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ManagedRuntimeAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    archive_format: LlamaCppArchiveFormat,
    #[cfg(any(not(target_os = "android"), test))]
    target: String,
    cuda_version: String,
    archive_directory: String,
    required_files: Vec<String>,
}

fn persist_cpu_onnx_marker(
    layout: &RuntimeLayout,
    fallback_reason: Option<&str>,
) -> Result<PathBuf, String> {
    let existing = NativeRuntimeSelection::load(layout)?;
    let marker = NativeRuntimeSelection {
        schema_version: 1,
        backend: NativeRuntimeBackend::Cpu,
        llama_cpp_backend: existing
            .as_ref()
            .and_then(|marker| marker.llama_cpp_backend),
        vulkan_device: existing.as_ref().and_then(|marker| marker.vulkan_device),
        onnx_backend: Some(NativeRuntimeBackend::Cpu),
        cuda_version: existing
            .as_ref()
            .and_then(|marker| marker.cuda_version.clone()),
        provider_dir: None,
        onnx_core_library: Some(layout.config_path_for(layout.onnx_cpu_core_library())),
        cuda_bin_dir: existing
            .as_ref()
            .and_then(|marker| marker.cuda_bin_dir.clone()),
        cudnn_bin_dir: existing
            .as_ref()
            .and_then(|marker| marker.cudnn_bin_dir.clone()),
        preload_libraries: Vec::new(),
        fallback_reason: fallback_reason.map(str::to_owned).or_else(|| {
            existing
                .as_ref()
                .and_then(|marker| marker.fallback_reason.clone())
        }),
    };
    persist_native_runtime_selection(layout, &marker)?;
    Ok(layout.native_runtime_selection_file())
}

async fn install_onnx_runtime(
    project_root: PathBuf,
    selection: OnnxRuntimeSelection,
    sender: crossbeam_channel::Sender<Event>,
    proxy_url: Option<&str>,
    source: DownloadSource,
    cancellation: DownloadCancellation,
    progress_base: u64,
    progress_total: u64,
) -> Result<PathBuf, String> {
    let layout = load_runtime_layout(&project_root);
    if selection.backend == RuntimeBackend::Cpu {
        return persist_cpu_onnx_marker(&layout, selection.fallback_reason.as_deref());
    }

    let provider = selection
        .provider
        .as_ref()
        .ok_or_else(|| "CUDA ONNX plan is missing its provider archive".to_owned())?;
    let cuda_runtime = selection
        .cuda_runtime
        .as_ref()
        .ok_or_else(|| "CUDA ONNX plan is missing its CUDA runtime archive".to_owned())?;
    let cudnn = selection
        .cudnn
        .as_ref()
        .ok_or_else(|| "CUDA ONNX plan is missing its cuDNN runtime archive".to_owned())?;
    let cuda_dependency = selection
        .cuda_dependency
        .as_ref()
        .ok_or_else(|| "CUDA ONNX plan is missing its CUDA dependency archive".to_owned())?;
    let cuda_version = selection
        .cuda_version
        .as_deref()
        .ok_or_else(|| "CUDA ONNX plan has no CUDA version".to_owned())?;
    let cuda_directory = layout.cuda_runtime_directory(cuda_version);
    let cudnn_directory = layout.cudnn_runtime_directory(&cudnn.cuda_version);
    let provider_directory = layout.onnx_runtime_directory(&provider.cuda_version);
    let cuda_ready = cuda_runtime_is_ready(&cuda_directory, cuda_runtime);
    let cuda_dependency_ready = cuda_dependency_is_ready(&cuda_directory, cuda_dependency);
    let provider_ready = onnx_provider_is_ready(&provider_directory, provider);
    let cudnn_ready = cudnn_runtime_is_ready(&cudnn_directory, cudnn);

    let release = load_onnx_runtime_config(&project_root)?.release;
    let runtime_root = layout.runtime_root().to_path_buf();
    let staging = runtime_root.join(format!(".onnxruntime-{release}-staging"));
    prune_named_runtime_staging(&runtime_root, &staging, ".onnxruntime-")?;
    let china_modelscope_repo = load_china_modelscope_repo(&project_root);
    let client = DownloadClient::with_proxy_source_and_cancellation(
        "XRTranslate ONNX runtime installer",
        proxy_url,
        source,
        cancellation,
    )
    .map(|client| client.with_china_modelscope_repo(china_modelscope_repo))
    .map_err(|error| error.to_string())?;
    let mut completed = 0_u64;

    if !cuda_ready || !cuda_dependency_ready || !cudnn_ready || !provider_ready {
        let downloads = staging.join("downloads");
        let payload = staging.join("payload");
        fs::create_dir_all(&downloads)
            .map_err(|error| format!("Cannot create ONNX runtime staging folder: {error}"))?;
        prune_staging_downloads(
            &downloads,
            &[
                &cuda_runtime.name,
                &cuda_dependency.name,
                &cudnn.name,
                &provider.name,
            ],
        );
        if payload.exists() {
            fs::remove_dir_all(&payload)
                .map_err(|error| format!("Cannot reset ONNX runtime extraction folder: {error}"))?;
        }
        fs::create_dir_all(&payload)
            .map_err(|error| format!("Cannot create ONNX runtime extraction folder: {error}"))?;

        if !cuda_ready || !cuda_dependency_ready {
            let staged_cuda = payload.join("cuda");
            if cuda_ready {
                fs::create_dir_all(&staged_cuda)
                    .map_err(|error| format!("Cannot create staged CUDA folder: {error}"))?;
                for source in resolve_required_prefixes(
                    &cuda_directory,
                    &cuda_runtime.required_file_prefixes,
                )? {
                    let filename = source.file_name().ok_or_else(|| {
                        format!("Invalid CUDA runtime file: {}", source.display())
                    })?;
                    fs::copy(&source, staged_cuda.join(filename)).map_err(|error| {
                        format!(
                            "Cannot stage existing CUDA file {}: {error}",
                            source.display()
                        )
                    })?;
                }
            } else {
                let archive = downloads.join(&cuda_runtime.name);
                download_file(
                    &client,
                    &cuda_runtime.name,
                    &cuda_runtime.browser_download_url,
                    cuda_runtime.size,
                    &archive,
                    progress_base.saturating_add(completed),
                    progress_total,
                    &sender,
                )
                .await?;
                completed = completed.saturating_add(cuda_runtime.size);
                let extracted_cuda = payload.join("cuda-archive");
                fs::create_dir_all(&extracted_cuda)
                    .map_err(|error| format!("Cannot create CUDA extraction folder: {error}"))?;
                extract_archive(&archive, &extracted_cuda, cuda_runtime.archive_format)?;
                let archive_directory = Path::new(&cuda_runtime.archive_directory);
                let cuda_contents = if archive_directory.as_os_str().is_empty() {
                    extracted_cuda
                } else {
                    safe_archive_path(&extracted_cuda, archive_directory)?
                };
                fs::rename(&cuda_contents, &staged_cuda).map_err(|error| {
                    format!(
                        "Cannot stage CUDA runtime from {}: {error}",
                        cuda_contents.display()
                    )
                })?;
            }
            if cuda_dependency_ready {
                for source in
                    resolve_required_files(&cuda_directory, &cuda_dependency.required_files)?
                {
                    let filename = source.file_name().ok_or_else(|| {
                        format!("Invalid CUDA dependency file: {}", source.display())
                    })?;
                    fs::copy(&source, staged_cuda.join(filename)).map_err(|error| {
                        format!(
                            "Cannot stage existing CUDA dependency {}: {error}",
                            source.display()
                        )
                    })?;
                }
            } else {
                let archive = downloads.join(&cuda_dependency.name);
                download_file(
                    &client,
                    &cuda_dependency.name,
                    &cuda_dependency.browser_download_url,
                    cuda_dependency.size,
                    &archive,
                    progress_base.saturating_add(completed),
                    progress_total,
                    &sender,
                )
                .await?;
                completed = completed.saturating_add(cuda_dependency.size);
                extract_declared_files(
                    &archive,
                    cuda_dependency.archive_format,
                    Path::new(&cuda_dependency.archive_directory),
                    &cuda_dependency.required_files,
                    &staged_cuda,
                )?;
            }
            validate_required_prefixes(&staged_cuda, &cuda_runtime.required_file_prefixes)?;
            validate_required_files(&staged_cuda, &cuda_dependency.required_files)?;
            record_archive_receipt(
                &staged_cuda,
                &[
                    ("cuda_runtime", &cuda_runtime.name, cuda_runtime.size),
                    (
                        "cuda_dependency",
                        &cuda_dependency.name,
                        cuda_dependency.size,
                    ),
                ],
            )?;
            client
                .ensure_not_cancelled("CUDA runtime")
                .map_err(|error| error.to_string())?;
            activate_runtime_directory(&staged_cuda, &cuda_directory)?;
        }

        if !cudnn_ready {
            let archive = downloads.join(&cudnn.name);
            download_file(
                &client,
                &cudnn.name,
                &cudnn.browser_download_url,
                cudnn.size,
                &archive,
                progress_base.saturating_add(completed),
                progress_total,
                &sender,
            )
            .await?;
            completed = completed.saturating_add(cudnn.size);
            let staged_cudnn = payload.join("cudnn");
            fs::create_dir_all(&staged_cudnn)
                .map_err(|error| format!("Cannot create staged cuDNN folder: {error}"))?;
            extract_declared_files(
                &archive,
                cudnn.archive_format,
                Path::new(&cudnn.archive_directory),
                &cudnn.required_files,
                &staged_cudnn,
            )?;
            validate_required_files(&staged_cudnn, &cudnn.required_files)?;
            record_archive_receipt(&staged_cudnn, &[("cudnn", &cudnn.name, cudnn.size)])?;
            client
                .ensure_not_cancelled(&cudnn.name)
                .map_err(|error| error.to_string())?;
            activate_runtime_directory(&staged_cudnn, &cudnn_directory)?;
        }

        if !provider_ready {
            let archive = downloads.join(&provider.name);
            download_file(
                &client,
                &provider.name,
                &provider.browser_download_url,
                provider.size,
                &archive,
                progress_base.saturating_add(completed),
                progress_total,
                &sender,
            )
            .await?;
            let staged_provider = payload.join("provider");
            fs::create_dir_all(&staged_provider)
                .map_err(|error| format!("Cannot create staged ONNX provider folder: {error}"))?;
            extract_declared_files(
                &archive,
                provider.archive_format,
                Path::new(&provider.archive_directory),
                &provider.required_files,
                &staged_provider,
            )?;
            validate_required_files(&staged_provider, &provider.required_files)?;
            record_archive_receipt(
                &staged_provider,
                &[("onnx_provider", &provider.name, provider.size)],
            )?;
            client
                .ensure_not_cancelled(&provider.name)
                .map_err(|error| error.to_string())?;
            activate_runtime_directory(&staged_provider, &provider_directory)?;
        }
    }

    record_archive_receipt(
        &cuda_directory,
        &[
            ("cuda_runtime", &cuda_runtime.name, cuda_runtime.size),
            (
                "cuda_dependency",
                &cuda_dependency.name,
                cuda_dependency.size,
            ),
        ],
    )?;
    record_archive_receipt(&cudnn_directory, &[("cudnn", &cudnn.name, cudnn.size)])?;
    record_archive_receipt(
        &provider_directory,
        &[("onnx_provider", &provider.name, provider.size)],
    )?;

    let mut preload_libraries =
        resolve_required_prefixes(&cuda_directory, &cuda_runtime.required_file_prefixes)?;
    preload_libraries.extend(resolve_required_files(
        &cuda_directory,
        &cuda_dependency.required_files,
    )?);
    preload_libraries.extend(resolve_required_files(
        &cudnn_directory,
        &cudnn.required_files,
    )?);
    let onnx_core_library = provider_directory.join(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY);
    let existing = NativeRuntimeSelection::load(&layout)?;
    let marker = NativeRuntimeSelection {
        schema_version: 1,
        backend: NativeRuntimeBackend::Cuda,
        llama_cpp_backend: existing
            .as_ref()
            .and_then(|marker| marker.llama_cpp_backend),
        vulkan_device: existing.as_ref().and_then(|marker| marker.vulkan_device),
        onnx_backend: Some(NativeRuntimeBackend::Cuda),
        cuda_version: Some(cuda_version.into()),
        provider_dir: Some(layout.config_path_for(&provider_directory)),
        onnx_core_library: Some(layout.config_path_for(&onnx_core_library)),
        cuda_bin_dir: Some(layout.config_path_for(&cuda_directory)),
        cudnn_bin_dir: Some(layout.config_path_for(&cudnn_directory)),
        preload_libraries: preload_libraries
            .iter()
            .map(|path| layout.config_path_for(path))
            .collect(),
        fallback_reason: None,
    };
    client
        .ensure_not_cancelled("ONNX runtime")
        .map_err(|error| error.to_string())?;
    persist_native_runtime_selection(&layout, &marker)?;
    let _ = fs::remove_dir_all(&staging);
    Ok(layout.native_runtime_selection_file())
}

async fn download_file(
    client: &DownloadClient,
    label: &str,
    url: &str,
    bytes: u64,
    destination: &Path,
    completed: u64,
    total: u64,
    sender: &crossbeam_channel::Sender<Event>,
) -> Result<(), String> {
    let mirror_path = destination
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("runtime/{name}"));
    let spec = match mirror_path.as_deref() {
        Some(path) => DownloadSpec::new(label, url, bytes).with_mirror_path(path),
        None => DownloadSpec::new(label, url, bytes),
    };
    let label_owned = label.to_owned();
    client
        .download_to(spec, destination, move |progress| {
            let _ = sender.send(Event::Downloading {
                asset: label_owned.clone(),
                downloaded: completed.saturating_add(progress.downloaded_bytes),
                total,
            });
        })
        .await
        .and_then(|()| client.ensure_not_cancelled(label))
        .map_err(|error| {
            if error.allows_source_fallback()
                && DownloadSource::has_alternate_for(
                    MirrorRegion::Global,
                    url,
                    mirror_path.as_deref(),
                    DEFAULT_CHINA_MODELSCOPE_REPO,
                )
            {
                let _ = sender.send(Event::SourceFallbackAvailable);
            }
            error.to_string()
        })
}

fn load_china_modelscope_repo(project_root: &Path) -> String {
    AppConfig::from_path_with_user_config(&project_root.join("config.json"), project_root)
        .map(|cfg| cfg.model_manager.china_modelscope_repo)
        .unwrap_or_else(|_| DEFAULT_CHINA_MODELSCOPE_REPO.to_owned())
}

fn file_has_expected_size(path: &Path, expected: Option<u64>) -> bool {
    fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && expected.map_or(metadata.len() > 0, |bytes| metadata.len() == bytes)
    })
}

fn cpu_core_is_ready(layout: &RuntimeLayout, config: &AppConfig) -> bool {
    #[cfg(any(not(target_os = "android"), test))]
    {
        bundled_cpu::cpu_core_is_ready(layout, config)
    }
    #[cfg(all(target_os = "android", not(test)))]
    {
        let _ = config;
        file_has_expected_size(&layout.onnx_cpu_core_library(), None)
    }
}

fn expected_downloaded_cpu_core_bytes(config: &AppConfig) -> Option<u64> {
    #[cfg(any(not(target_os = "android"), test))]
    {
        bundled_cpu::expected_downloaded_cpu_core_bytes(config)
    }
    #[cfg(all(target_os = "android", not(test)))]
    {
        let _ = config;
        None
    }
}

fn expected_bundled_model_bytes(asset: &xrtranslate_config::BundledModelAsset) -> Option<u64> {
    match asset.relative_path.as_str() {
        RuntimeLayout::VAD_MODEL_PATH => Some(RuntimeLayout::VAD_MODEL_BYTES),
        RuntimeLayout::SPEAKER_MODEL_PATH => Some(RuntimeLayout::SPEAKER_MODEL_BYTES),
        _ if asset.archive_format.is_none() => Some(asset.bytes),
        _ => None,
    }
}

fn validate_extracted_file(
    archive: &Path,
    path: &Path,
    expected: Option<u64>,
) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|error| {
        let message = format!("Cannot inspect extracted file {}: {error}", path.display());
        if error.kind() == std::io::ErrorKind::NotFound {
            archive_content_error(archive, message)
        } else {
            message
        }
    })?;
    if !metadata.is_file() || !expected.map_or(metadata.len() > 0, |bytes| metadata.len() == bytes)
    {
        return Err(archive_content_error(
            archive,
            format!(
                "Archive contains an incorrectly sized file: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

async fn install_base_bundled_resources(
    project_root: &Path,
    config: &AppConfig,
    plan: &RuntimePlan,
    client: &DownloadClient,
    sender: &crossbeam_channel::Sender<Event>,
    completed: &mut u64,
    total: u64,
) -> Result<(), String> {
    let layout = config.runtime_layout(project_root);
    let target = current_runtime_target();

    if !cpu_core_is_ready(&layout, config) {
        if let Some(archive) = config
            .model_manager
            .onnxruntime
            .resolved_cpu_downloads()
            .into_iter()
            .find(|archive| archive.target.trim() == target)
        {
            if plan
                .downloads
                .iter()
                .any(|d| d.archive_name == archive.name)
            {
                let staging = layout.runtime_root().join(".onnxruntime-cpu-staging");
                let downloads_dir = staging.join("downloads");
                fs::create_dir_all(&downloads_dir)
                    .map_err(|e| format!("Cannot create CPU ONNX staging: {e}"))?;
                let archive_file = downloads_dir.join(&archive.name);

                download_file(
                    client,
                    "ONNX Runtime (CPU)",
                    &archive.url,
                    archive.bytes,
                    &archive_file,
                    *completed,
                    total,
                    sender,
                )
                .await?;
                *completed = completed.saturating_add(archive.bytes);

                let payload = staging.join("payload");
                if payload.exists() {
                    fs::remove_dir_all(&payload)
                        .map_err(|error| format!("Cannot reset CPU ONNX staging: {error}"))?;
                }
                fs::create_dir_all(&payload)
                    .map_err(|error| format!("Cannot create CPU ONNX staging: {error}"))?;
                extract_declared_files(
                    &archive_file,
                    archive.archive_format,
                    Path::new(&archive.archive_directory),
                    &archive.required_files,
                    &payload,
                )?;
                let extracted_core = archive
                    .required_files
                    .first()
                    .map(String::as_str)
                    .unwrap_or(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY);
                validate_extracted_file(
                    &archive_file,
                    &payload.join(extracted_core),
                    expected_downloaded_cpu_core_bytes(config),
                )?;

                #[cfg(unix)]
                {
                    let link = payload.join("libonnxruntime.so");
                    let symlink_target = Path::new(extracted_core);
                    if extracted_core != "libonnxruntime.so" && !link.exists() {
                        let _ = std::os::unix::fs::symlink(symlink_target, &link);
                    }
                }

                client
                    .ensure_not_cancelled("ONNX Runtime (CPU)")
                    .map_err(|error| error.to_string())?;
                activate_runtime_directory(&payload, &layout.onnx_cpu_runtime_directory())?;
                let _ = fs::remove_dir_all(&staging);
            }
        }
    }

    for bundled in config.model_manager.resolved_bundled_models() {
        if !bundled
            .target
            .as_deref()
            .map_or(true, |t| t.trim() == target)
        {
            continue;
        }
        if !plan
            .downloads
            .iter()
            .any(|d| d.archive_name == bundled.name)
        {
            continue;
        }
        let destination = project_root.join(&bundled.relative_path);
        if file_has_expected_size(&destination, expected_bundled_model_bytes(&bundled)) {
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
        }

        if let Some(archive_format) = bundled.archive_format {
            let archive_path = bundled
                .archive_path
                .as_deref()
                .ok_or_else(|| format!("Bundled model {} missing archive_path", bundled.name))?;
            let staging = layout.runtime_root().join(".model-staging");
            fs::create_dir_all(&staging)
                .map_err(|e| format!("Cannot create model staging: {e}"))?;
            let archive_file = staging.join(format!("{}.zip", bundled.name));

            download_file(
                client,
                &bundled.label,
                &bundled.url,
                bundled.bytes,
                &archive_file,
                *completed,
                total,
                sender,
            )
            .await?;
            *completed = completed.saturating_add(bundled.bytes);

            let archive_entry = Path::new(archive_path);
            let entry_dir = archive_entry.parent().unwrap_or(Path::new(""));
            let entry_file = archive_entry
                .file_name()
                .and_then(|f| f.to_str())
                .ok_or_else(|| {
                    format!("Invalid archive_path in {}: {archive_path}", bundled.name)
                })?;
            let payload = destination.with_file_name(format!(".{entry_file}-installing"));
            if payload.exists() {
                fs::remove_dir_all(&payload)
                    .map_err(|error| format!("Cannot reset model staging: {error}"))?;
            }
            fs::create_dir_all(&payload)
                .map_err(|error| format!("Cannot create model staging: {error}"))?;
            extract_declared_files(
                &archive_file,
                archive_format,
                entry_dir,
                &[entry_file.to_owned()],
                &payload,
            )?;
            let extracted = payload.join(entry_file);
            validate_extracted_file(
                &archive_file,
                &extracted,
                expected_bundled_model_bytes(&bundled),
            )?;
            client
                .ensure_not_cancelled(&bundled.label)
                .map_err(|error| error.to_string())?;
            atomic_replace_file(&extracted, &destination)?;
            let _ = fs::remove_dir_all(&payload);
            let _ = fs::remove_dir_all(&staging);
        } else {
            download_file(
                client,
                &bundled.label,
                &bundled.url,
                bundled.bytes,
                &destination,
                *completed,
                total,
                sender,
            )
            .await?;
            *completed = completed.saturating_add(bundled.bytes);
        }
    }

    Ok(())
}

async fn install_runtime_plan(
    project_root: PathBuf,
    plan: RuntimePlan,
    sender: crossbeam_channel::Sender<Event>,
    proxy_url: Option<&str>,
    source: DownloadSource,
    cancellation: DownloadCancellation,
) -> Result<Option<PathBuf>, String> {
    let config = load_app_config(&project_root)?;
    let layout = config.runtime_layout(&project_root);
    let progress_total = plan.total_bytes();
    #[cfg(target_os = "android")]
    let mut completed = 0_u64;
    #[cfg(not(target_os = "android"))]
    let restore_cpu_from_provider = bundled_cpu::provider_download_supplies_cpu_core(
        &config,
        plan.onnx.as_ref(),
        &plan.downloads,
    );

    // A resumed plan may already have activated earlier components. Count
    // them once so progress continues across archive boundaries without reset.
    #[cfg(not(target_os = "android"))]
    let mut completed = {
        let mut remaining =
            missing_runtime_downloads(&project_root, plan.llama_cpp.as_ref(), plan.onnx.as_ref());
        remaining.extend(missing_base_bundled_downloads(
            &project_root,
            &config,
            restore_cpu_from_provider,
        ));
        plan.downloads
            .iter()
            .filter(|download| {
                !remaining
                    .iter()
                    .any(|item| item.archive_name == download.archive_name)
            })
            .map(|download| download.bytes)
            .sum::<u64>()
    };

    if progress_total > 0 && !plan.downloads.is_empty() {
        let client = DownloadClient::with_proxy_source_and_cancellation(
            "XRTranslate runtime installer",
            proxy_url,
            source,
            cancellation.clone(),
        )
        .map(|client| {
            client.with_china_modelscope_repo(&config.model_manager.china_modelscope_repo)
        })
        .map_err(|error| error.to_string())?;

        install_base_bundled_resources(
            &project_root,
            &config,
            &plan,
            &client,
            &sender,
            &mut completed,
            progress_total,
        )
        .await?;
    }

    let mut llama_executable = None;
    let mut runtime_marker = None;
    let planned_llama = plan.llama_cpp.clone();
    let planned_onnx = plan.onnx.clone();
    if let Some(selection) = plan.llama_cpp {
        let llama_bytes = missing_runtime_bytes(&project_root, Some(&selection), None);
        llama_executable = Some(
            install(
                project_root.clone(),
                selection,
                sender.clone(),
                proxy_url,
                source,
                cancellation.clone(),
                completed,
                progress_total,
            )
            .await?,
        );
        completed = completed.saturating_add(llama_bytes);
    }
    if let Some(selection) = plan.onnx {
        runtime_marker = Some(
            install_onnx_runtime(
                project_root.clone(),
                selection,
                sender,
                proxy_url,
                source,
                cancellation,
                completed,
                progress_total,
            )
            .await?,
        );
    } else if cpu_core_is_ready(&layout, &config) {
        runtime_marker = Some(persist_cpu_onnx_marker(&layout, None)?);
    }
    #[cfg(not(target_os = "android"))]
    if restore_cpu_from_provider && !bundled_cpu::restore_cpu_core(&layout, &config)? {
        return Err(
            "The installed ONNX archive does not contain the expected bundled CPU core. Repair the runtime configuration and try again."
                .into(),
        );
    }
    if llama_executable.is_none() && runtime_marker.is_none() {
        return Err("No native runtime is required by the selected providers.".into());
    }
    prune_superseded_managed_runtimes(
        &layout,
        &project_root,
        &config,
        planned_llama.as_ref(),
        planned_onnx.as_ref(),
    );
    Ok(llama_executable)
}

async fn install(
    project_root: PathBuf,
    selection: RuntimeSelection,
    sender: crossbeam_channel::Sender<Event>,
    proxy_url: Option<&str>,
    source: DownloadSource,
    cancellation: DownloadCancellation,
    progress_base: u64,
    progress_total: u64,
) -> Result<PathBuf, String> {
    let executable_name = selection.executable.clone();
    let layout = load_runtime_layout(&project_root);
    let target = layout.llama_cpp_directory();
    let executable = target.join(&executable_name);
    let server_assets = selection
        .assets
        .iter()
        .filter(|asset| asset.kind != LlamaCppAssetKind::CudaRuntime)
        .collect::<Vec<_>>();
    let server_required_files = server_assets
        .iter()
        .flat_map(|asset| asset.required_files.iter().cloned())
        .collect::<Vec<_>>();
    let server_required_prefixes = server_assets
        .iter()
        .flat_map(|asset| asset.required_file_prefixes.iter().cloned())
        .collect::<Vec<_>>();
    let cuda_asset = selection
        .assets
        .iter()
        .find(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime);
    let cuda_version = cuda_asset.and_then(|asset| asset.cuda_version.as_deref());
    let cuda_directory = cuda_version.map(|version| layout.cuda_runtime_directory(version));
    let server_ready = llama_server_is_ready(&layout, &selection);
    let cuda_ready = match (cuda_asset, cuda_directory.as_deref()) {
        (Some(asset), Some(directory)) => cuda_runtime_is_ready(directory, asset),
        (None, None) => true,
        _ => false,
    };
    if server_ready && cuda_ready {
        persist_llama_runtime_marker(
            &layout,
            selection.backend,
            selection.vulkan_device,
            cuda_asset,
            cuda_directory.as_deref(),
            selection.fallback_reason.as_deref(),
        )?;
        return crate::backend::BackendManager::persist_llama_server_path_with_layout(
            &layout,
            &executable,
        );
    }
    if !server_ready && target.exists() && !target.is_dir() {
        return Err(format!(
            "{} already exists but is not a runtime directory containing {}.",
            target.display(),
            executable_name
        ));
    }

    let china_modelscope_repo = load_china_modelscope_repo(&project_root);
    let client = DownloadClient::with_proxy_source_and_cancellation(
        "XRTranslate runtime installer",
        proxy_url,
        source,
        cancellation,
    )
    .map(|client| client.with_china_modelscope_repo(china_modelscope_repo))
    .map_err(|error| error.to_string())?;
    let release = load_runtime_config(&project_root)?.release;
    let runtime_root = layout.runtime_root().to_path_buf();
    let staging = runtime_root.join(format!(".llama.cpp-{release}-staging"));
    prune_obsolete_runtime_staging(&runtime_root, &staging)?;
    let downloads = staging.join("downloads");
    let payload = staging.join("payload");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("Cannot create runtime staging folder: {error}"))?;
    let active_names = selection
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .collect::<Vec<_>>();
    prune_staging_downloads(&downloads, &active_names);
    let mut completed = 0_u64;
    for asset in selection.assets.iter().filter(|asset| {
        (asset.kind == LlamaCppAssetKind::CudaRuntime && !cuda_ready)
            || (asset.kind != LlamaCppAssetKind::CudaRuntime && !server_ready)
    }) {
        let archive = downloads.join(&asset.name);
        download_file(
            &client,
            &asset.name,
            &asset.browser_download_url,
            asset.size,
            &archive,
            progress_base.saturating_add(completed),
            progress_total,
            &sender,
        )
        .await?;
        completed = completed.saturating_add(asset.size);
    }
    let _ = sender.send(Event::Extracting);
    client
        .ensure_not_cancelled("llama.cpp runtime")
        .map_err(|error| error.to_string())?;
    if payload.exists() {
        fs::remove_dir_all(&payload)
            .map_err(|error| format!("Cannot reset runtime extraction folder: {error}"))?;
    }
    fs::create_dir_all(&payload)
        .map_err(|error| format!("Cannot create runtime extraction folder: {error}"))?;
    if !server_ready {
        let extracted_server = payload.join("llama.cpp");
        fs::create_dir_all(&extracted_server)
            .map_err(|error| format!("Cannot create staged llama.cpp folder: {error}"))?;
        for asset in &server_assets {
            extract_archive(
                &downloads.join(&asset.name),
                &extracted_server,
                asset.archive_format,
            )?;
        }
        let staged_server = safe_archive_path(
            &extracted_server,
            Path::new(&server_assets[0].archive_directory),
        )?;
        let staged_executable = staged_server.join(&executable_name);
        if !staged_executable.is_file() {
            return Err(format!(
                "The selected llama.cpp release did not contain {}.",
                executable_name
            ));
        }
        make_executable(&staged_executable)?;
        validate_runtime_files(
            &staged_server,
            &selection.executable,
            &server_required_files,
            &server_required_prefixes,
        )?;
        record_archive_receipt(
            &staged_server,
            &[(
                "server",
                &server_assets[0].name,
                server_assets[0].size,
            )],
        )?;
        client
            .ensure_not_cancelled("llama.cpp runtime")
            .map_err(|error| error.to_string())?;
        activate_runtime_directory(&staged_server, &target)?;
    }
    if !cuda_ready {
        let asset = cuda_asset.ok_or_else(|| "CUDA runtime asset is missing".to_owned())?;
        let directory = cuda_directory
            .as_deref()
            .ok_or_else(|| "CUDA runtime directory is missing".to_owned())?;
        let extracted_cuda = payload.join("cuda");
        fs::create_dir_all(&extracted_cuda)
            .map_err(|error| format!("Cannot create staged CUDA folder: {error}"))?;
        extract_archive(
            &downloads.join(&asset.name),
            &extracted_cuda,
            asset.archive_format,
        )?;
        let staged_cuda = safe_archive_path(&extracted_cuda, Path::new(&asset.archive_directory))?;
        preserve_shared_cuda_dependencies(&project_root, directory, &staged_cuda, cuda_version);
        validate_required_prefixes(&staged_cuda, &asset.required_file_prefixes)?;
        record_archive_receipt(&staged_cuda, &[("cuda_runtime", &asset.name, asset.size)])?;
        client
            .ensure_not_cancelled("CUDA runtime")
            .map_err(|error| error.to_string())?;
        activate_runtime_directory(&staged_cuda, directory)?;
    }
    client
        .ensure_not_cancelled("llama.cpp runtime")
        .map_err(|error| error.to_string())?;
    persist_llama_runtime_marker(
        &layout,
        selection.backend,
        selection.vulkan_device,
        cuda_asset,
        cuda_directory.as_deref(),
        selection.fallback_reason.as_deref(),
    )?;
    let _ = fs::remove_dir_all(&staging);
    crate::backend::BackendManager::persist_llama_server_path(&project_root, &executable)
}

fn preserve_shared_cuda_dependencies(
    project_root: &Path,
    existing_cuda_dir: &Path,
    staged_cuda_dir: &Path,
    cuda_version: Option<&str>,
) {
    if !existing_cuda_dir.is_dir() {
        return;
    }
    let Some(major) = cuda_version.and_then(|version| version.split('.').next()) else {
        return;
    };
    let Ok(onnx) = load_onnx_runtime_config(project_root) else {
        return;
    };
    let target = current_runtime_target();
    for dep in onnx
        .cuda_dependency_downloads
        .iter()
        .filter(|dep| dep.target.trim() == target && dep.cuda_version.trim() == major)
    {
        if let Ok(files) = resolve_required_files(existing_cuda_dir, &dep.required_files) {
            for source in files {
                if let Some(name) = source.file_name() {
                    let dest = staged_cuda_dir.join(name);
                    if !dest.exists() {
                        let _ = fs::copy(&source, &dest);
                    }
                }
            }
            if let Some(receipt) = load_archive_receipt(existing_cuda_dir)
                && let Some(stamp) = receipt.slots.get("cuda_dependency")
            {
                let _ = record_archive_receipt(
                    staged_cuda_dir,
                    &[("cuda_dependency", &stamp.name, stamp.bytes)],
                );
            }
        }
    }
}

fn prune_staging_downloads(downloads_dir: &Path, active_names: &[&str]) {
    let Ok(entries) = fs::read_dir(downloads_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let keep = active_names.iter().any(|active| {
            name == *active || name.strip_suffix(".part") == Some(*active)
        });
        if !keep {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)
        .map_err(|error| format!("Cannot inspect {}: {error}", path.display()))?
        .permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(path, permissions)
        .map_err(|error| format!("Cannot mark {} executable: {error}", path.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn prune_obsolete_runtime_staging(runtime_root: &Path, current: &Path) -> Result<(), String> {
    prune_named_runtime_staging(runtime_root, current, ".llama.cpp-")
}

fn prune_named_runtime_staging(
    runtime_root: &Path,
    current: &Path,
    prefix: &str,
) -> Result<(), String> {
    let entries = match fs::read_dir(runtime_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Cannot inspect runtime staging folders: {error}")),
    };
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("Cannot inspect runtime staging entry: {error}"))?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path != current
            && entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && name.starts_with(prefix)
            && name.ends_with("-staging")
        {
            fs::remove_dir_all(&path).map_err(|error| {
                format!(
                    "Cannot remove obsolete runtime staging {}: {error}",
                    path.display()
                )
            })?;
        }
    }
    Ok(())
}

pub(crate) fn archive_content_error(archive: &Path, message: String) -> String {
    let _ = fs::remove_file(archive);
    message
}

pub(crate) struct ArchiveReadError {
    message: String,
    invalid_content: bool,
}

impl ArchiveReadError {
    fn invalid(message: String) -> Self {
        Self {
            message,
            invalid_content: true,
        }
    }

    pub(crate) fn finish(self, archive: &Path) -> String {
        if self.invalid_content {
            archive_content_error(archive, self.message)
        } else {
            self.message
        }
    }
}

impl From<String> for ArchiveReadError {
    fn from(message: String) -> Self {
        Self {
            message,
            invalid_content: false,
        }
    }
}

pub(crate) fn archive_read_error(archive: &Path, error: std::io::Error) -> ArchiveReadError {
    use std::io::ErrorKind;
    // tar reports malformed headers as Other; operating-system I/O errors
    // retain their errno and must not trigger another download.
    let invalid_content = matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof
    ) || (error.kind() == ErrorKind::Other
        && error.raw_os_error().is_none()
        && error
            .get_ref()
            .is_some_and(|source| source.source().is_none()));
    ArchiveReadError {
        message: format!("Cannot read archive {}: {error}", archive.display()),
        invalid_content,
    }
}

pub(crate) fn zip_read_error(archive: &Path, error: zip::result::ZipError) -> ArchiveReadError {
    match error {
        zip::result::ZipError::Io(error) => archive_read_error(archive, error),
        error => {
            ArchiveReadError::invalid(format!("Invalid archive {}: {error}", archive.display()))
        }
    }
}

fn extract_archive(
    archive: &Path,
    destination: &Path,
    format: LlamaCppArchiveFormat,
) -> Result<(), String> {
    match format {
        LlamaCppArchiveFormat::Zip => extract_zip(archive, destination),
        LlamaCppArchiveFormat::TarGz => extract_tar_gz(archive, destination),
        LlamaCppArchiveFormat::TarBz2 => extract_tar_bz2(archive, destination),
    }
}

fn extract_declared_files(
    archive: &Path,
    format: LlamaCppArchiveFormat,
    archive_directory: &Path,
    files: &[String],
    destination: &Path,
) -> Result<(), String> {
    let result = (|| -> Result<(), ArchiveReadError> {
        match format {
            LlamaCppArchiveFormat::Zip => {
                let input = fs::File::open(archive)
                    .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
                let mut zip =
                    zip::ZipArchive::new(input).map_err(|error| zip_read_error(archive, error))?;
                for file in files {
                    let source = archive_directory.join(file);
                    let source = source.to_string_lossy().replace('\\', "/");
                    let mut entry = zip
                        .by_name(&source)
                        .map_err(|error| zip_read_error(archive, error))?;
                    let output = destination.join(file);
                    let mut target = fs::File::create(&output)
                        .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
                    let expected_bytes = entry.size();
                    let copied = std::io::copy(&mut entry, &mut target)
                        .map_err(|error| archive_read_error(archive, error))?;
                    if copied != expected_bytes {
                        return Err(ArchiveReadError::invalid(format!(
                            "Archive entry {} was truncated.",
                            output.display()
                        )));
                    }
                }
            }
            LlamaCppArchiveFormat::TarGz => {
                let input = fs::File::open(archive)
                    .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
                extract_declared_tar_files(
                    archive,
                    flate2::read::GzDecoder::new(input),
                    archive_directory,
                    files,
                    destination,
                )?;
            }
            LlamaCppArchiveFormat::TarBz2 => {
                let input = fs::File::open(archive)
                    .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
                extract_declared_tar_files(
                    archive,
                    bzip2::read::BzDecoder::new(input),
                    archive_directory,
                    files,
                    destination,
                )?;
            }
        }
        Ok(())
    })();
    result.map_err(|error| error.finish(archive))
}

fn extract_declared_tar_files<R: std::io::Read>(
    archive: &Path,
    decoder: R,
    archive_directory: &Path,
    files: &[String],
    destination: &Path,
) -> Result<(), ArchiveReadError> {
    let mut tar = tar::Archive::new(decoder);
    let expected = files
        .iter()
        .map(|file| (archive_directory.join(file), file))
        .collect::<Vec<_>>();
    let mut found = HashSet::new();
    for entry in tar
        .entries()
        .map_err(|error| archive_read_error(archive, error))?
    {
        let mut entry = entry.map_err(|error| archive_read_error(archive, error))?;
        let path = entry
            .path()
            .map_err(|error| archive_read_error(archive, error))?;
        let Some((_, file)) = expected.iter().find(|(expected, _)| path == *expected) else {
            continue;
        };
        let output = destination.join(file);
        let mut target = fs::File::create(&output)
            .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
        let expected_bytes = entry.size();
        let copied = std::io::copy(&mut entry, &mut target)
            .map_err(|error| archive_read_error(archive, error))?;
        if copied != expected_bytes {
            return Err(ArchiveReadError::invalid(format!(
                "Archive entry {} was truncated.",
                output.display()
            )));
        }
        found.insert((*file).clone());
        if found.len() == files.len() {
            break;
        }
    }
    if let Some(missing) = files.iter().find(|file| !found.contains(*file)) {
        return Err(ArchiveReadError::invalid(format!(
            "Archive {} is missing {}",
            archive.display(),
            archive_directory.join(missing).display()
        )));
    }
    Ok(())
}

fn safe_archive_path(destination: &Path, name: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    if name.is_absolute()
        || name.components().any(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::ParentDir
            )
        })
    {
        return Err(format!(
            "archive entry escapes extraction directory: {}",
            name.display()
        ));
    }
    Ok(destination.join(name))
}

fn extract_zip(archive: &Path, destination: &Path) -> Result<(), String> {
    let result = (|| -> Result<(), ArchiveReadError> {
        let file = fs::File::open(archive)
            .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|error| zip_read_error(archive, error))?;
        for index in 0..zip.len() {
            let mut entry = zip
                .by_index(index)
                .map_err(|error| zip_read_error(archive, error))?;
            let name = entry.enclosed_name().ok_or_else(|| {
                format!(
                    "archive entry escapes extraction directory: {}",
                    entry.name()
                )
            })?;
            let output = safe_archive_path(destination, &name)?;
            if entry.is_dir() {
                fs::create_dir_all(&output)
                    .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
                continue;
            }
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("Cannot create {}: {error}", parent.display()))?;
            }
            let mut file = fs::File::create(&output)
                .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
            std::io::copy(&mut entry, &mut file)
                .map_err(|error| archive_read_error(archive, error))?;
        }
        Ok(())
    })();
    result.map_err(|error| error.finish(archive))
}

fn extract_tar_gz(archive: &Path, destination: &Path) -> Result<(), String> {
    let result = (|| -> Result<(), ArchiveReadError> {
        let file = fs::File::open(archive)
            .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
        extract_tar_reader(archive, flate2::read::GzDecoder::new(file), destination)
    })();
    result.map_err(|error| error.finish(archive))
}

fn extract_tar_bz2(archive: &Path, destination: &Path) -> Result<(), String> {
    let result = (|| -> Result<(), ArchiveReadError> {
        let file = fs::File::open(archive)
            .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
        extract_tar_reader(archive, bzip2::read::BzDecoder::new(file), destination)
    })();
    result.map_err(|error| error.finish(archive))
}

fn extract_tar_reader<R: std::io::Read>(
    archive: &Path,
    decoder: R,
    destination: &Path,
) -> Result<(), ArchiveReadError> {
    let mut tar = tar::Archive::new(decoder);
    #[cfg(unix)]
    let mut links = Vec::new();
    for entry in tar
        .entries()
        .map_err(|error| archive_read_error(archive, error))?
    {
        let mut entry = entry.map_err(|error| archive_read_error(archive, error))?;
        let name = entry
            .path()
            .map_err(|error| archive_read_error(archive, error))?
            .into_owned();
        let output = safe_archive_path(destination, &name)?;
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&output)
                .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
            continue;
        }
        #[cfg(unix)]
        if entry.header().entry_type().is_symlink() {
            let target = entry
                .link_name()
                .map_err(|error| format!("Cannot read tar link: {error}"))?
                .ok_or_else(|| format!("Tar link has no target: {}", name.display()))?;
            if target.components().count() != 1
                || !matches!(
                    target.components().next(),
                    Some(std::path::Component::Normal(_))
                )
            {
                return Err(ArchiveReadError::invalid(format!(
                    "Tar link leaves its directory: {}",
                    name.display()
                )));
            }
            links.push((output, target.into_owned()));
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(ArchiveReadError::invalid(format!(
                "unsupported tar entry type: {}",
                name.display()
            )));
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Cannot create {}: {error}", parent.display()))?;
        }
        let mut file = fs::File::create(&output)
            .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
        std::io::copy(&mut entry, &mut file).map_err(|error| archive_read_error(archive, error))?;
        #[cfg(unix)]
        if let Ok(mode) = entry.header().mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&output, fs::Permissions::from_mode(mode)).map_err(|error| {
                format!(
                    "Cannot restore permissions for {}: {error}",
                    output.display()
                )
            })?;
        }
    }
    #[cfg(unix)]
    for (output, target) in &links {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Cannot create {}: {error}", parent.display()))?;
        }
        std::os::unix::fs::symlink(target, output)
            .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
    }
    #[cfg(unix)]
    for (output, _) in &links {
        if !output.is_file() {
            return Err(ArchiveReadError::invalid(format!(
                "Tar link does not resolve to a file: {}",
                output.display()
            )));
        }
    }
    Ok(())
}

fn activate_runtime_directory(staged: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Cannot create runtime directory: {error}"))?;
    }
    if !target.exists() {
        return fs::rename(staged, target).map_err(|error| {
            format!(
                "Cannot atomically activate runtime {}: {error}",
                target.display()
            )
        });
    }
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Invalid runtime target: {}", target.display()))?;
    let backup = target.with_file_name(format!(".{name}.replaced-{}", std::process::id()));
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
    if backup.exists() {
        return Err(format!(
            "Cannot repair runtime while backup exists: {}",
            backup.display()
        ));
    }
    fs::rename(target, &backup).map_err(|error| {
        format!(
            "Cannot stage existing runtime {}: {error}",
            target.display()
        )
    })?;
    if let Err(error) = fs::rename(staged, target) {
        let _ = fs::rename(&backup, target);
        return Err(format!(
            "Cannot atomically activate repaired runtime {}: {error}",
            target.display()
        ));
    }
    fs::remove_dir_all(&backup).map_err(|error| {
        format!(
            "Repaired runtime activated, but old backup {} could not be removed: {error}",
            backup.display()
        )
    })
}

fn validate_required_files(directory: &Path, files: &[String]) -> Result<(), String> {
    resolve_required_files(directory, files).map(|_| ())
}

fn resolve_required_files(directory: &Path, files: &[String]) -> Result<Vec<PathBuf>, String> {
    files
        .iter()
        .map(|file| {
            let path = directory.join(file);
            path.is_file()
                .then_some(path)
                .ok_or_else(|| format!("runtime is missing required file: {file}"))
        })
        .collect()
}

fn validate_required_prefixes(directory: &Path, prefixes: &[String]) -> Result<(), String> {
    resolve_required_prefixes(directory, prefixes).map(|_| ())
}

fn resolve_required_prefixes(
    directory: &Path,
    prefixes: &[String],
) -> Result<Vec<PathBuf>, String> {
    prefixes
        .iter()
        .map(|prefix| {
            let exact = directory.join(prefix);
            if exact.is_file() {
                return Ok(exact);
            }
            let mut matches = fs::read_dir(directory)
                .map_err(|error| format!("Cannot inspect {}: {error}", directory.display()))?
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
                .map(|entry| entry.path())
                .collect::<Vec<_>>();
            matches.sort();
            match matches.as_slice() {
                [path] => Ok(path.clone()),
                [] => Err(format!(
                    "runtime is missing a required file with prefix: {prefix}"
                )),
                _ => Err(format!(
                    "runtime contains multiple files with required prefix {prefix}; the preload order would be ambiguous"
                )),
            }
        })
        .collect()
}

fn persist_native_runtime_selection(
    layout: &RuntimeLayout,
    selection: &NativeRuntimeSelection,
) -> Result<(), String> {
    let path = layout.native_runtime_selection_file();
    let parent = path
        .parent()
        .ok_or_else(|| "native runtime marker has no parent directory".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Cannot create native runtime directory: {error}"))?;
    let temporary = parent.join(format!(".native-runtime.json.tmp-{}", std::process::id()));
    let mut bytes = serde_json::to_vec_pretty(selection)
        .map_err(|error| format!("Cannot serialize native runtime marker: {error}"))?;
    bytes.push(b'\n');
    fs::write(&temporary, bytes)
        .map_err(|error| format!("Cannot write native runtime marker: {error}"))?;
    atomic_replace_file(&temporary, &path)?;
    Ok(())
}

fn persist_llama_runtime_marker(
    layout: &RuntimeLayout,
    backend: RuntimeBackend,
    vulkan_device: Option<u32>,
    cuda_asset: Option<&ReleaseAsset>,
    cuda_directory: Option<&Path>,
    fallback_reason: Option<&str>,
) -> Result<(), String> {
    let existing = NativeRuntimeSelection::load(layout)?;
    let marker = NativeRuntimeSelection {
        schema_version: 1,
        backend: existing
            .as_ref()
            .and_then(|marker| marker.onnx_backend)
            .unwrap_or(backend),
        llama_cpp_backend: Some(backend),
        vulkan_device,
        onnx_backend: existing.as_ref().and_then(|marker| marker.onnx_backend),
        cuda_version: cuda_asset
            .and_then(|asset| asset.cuda_version.clone())
            .or_else(|| {
                existing
                    .as_ref()
                    .and_then(|marker| marker.cuda_version.clone())
            }),
        provider_dir: existing
            .as_ref()
            .and_then(|marker| marker.provider_dir.clone()),
        onnx_core_library: existing
            .as_ref()
            .and_then(|marker| marker.onnx_core_library.clone())
            .filter(|path| layout.project_root().join(path).is_file() || Path::new(path).is_file())
            .or_else(|| {
                let cpu_core = layout.onnx_cpu_core_library();
                if cpu_core.is_file() {
                    Some(layout.config_path_for(&cpu_core))
                } else {
                    None
                }
            }),
        cuda_bin_dir: cuda_directory
            .map(|path| layout.config_path_for(path))
            .or_else(|| {
                existing
                    .as_ref()
                    .and_then(|marker| marker.cuda_bin_dir.clone())
            }),
        cudnn_bin_dir: existing
            .as_ref()
            .and_then(|marker| marker.cudnn_bin_dir.clone()),
        preload_libraries: existing
            .as_ref()
            .map(|marker| marker.preload_libraries.clone())
            .unwrap_or_default(),
        fallback_reason: fallback_reason.map(str::to_owned).or_else(|| {
            existing
                .as_ref()
                .and_then(|marker| marker.fallback_reason.clone())
        }),
    };
    persist_native_runtime_selection(layout, &marker)
}

#[cfg(windows)]
fn atomic_replace_file(source: &Path, destination: &Path) -> Result<(), String> {
    move_file_windows(source, destination, true)
        .map_err(|error| format!("Cannot publish {}: {error}", destination.display()))
}

#[cfg(windows)]
fn publish_file_if_absent(source: &Path, destination: &Path) -> std::io::Result<()> {
    move_file_windows(source, destination, false)
}

#[cfg(all(not(windows), any(not(target_os = "android"), test)))]
fn publish_file_if_absent(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::hard_link(source, destination)
}

#[cfg(windows)]
fn move_file_windows(
    source: &Path,
    destination: &Path,
    replace_existing: bool,
) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace_existing {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    const MAX_ATTEMPTS: usize = 12;
    for attempt in 0..MAX_ATTEMPTS {
        let result = unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) };
        if result != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if replace_existing
            && matches!(error.raw_os_error(), Some(5 | 32))
            && attempt + 1 < MAX_ATTEMPTS
        {
            std::thread::sleep(std::time::Duration::from_millis(10 * (attempt as u64 + 1)));
            continue;
        }
        return Err(error);
    }
    unreachable!("MAX_ATTEMPTS is always >= 1")
}

#[cfg(not(windows))]
fn atomic_replace_file(source: &Path, destination: &Path) -> Result<(), String> {
    fs::rename(source, destination)
        .map_err(|error| format!("Cannot publish {}: {error}", destination.display()))
}

fn load_app_config(project_root: &Path) -> Result<AppConfig, String> {
    let path = project_root.join("config.json");
    AppConfig::from_path_with_user_config(&path, project_root).map_err(|error| {
        format!(
            "Cannot read native runtime configuration from {}: {error}",
            path.display()
        )
    })
}

/// Removes resumable runtime staging and interrupted replacement backups inside
/// the managed runtime root. Final runtime directories are never touched.
fn clear_all_runtime_staging(runtime_root: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(runtime_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Cannot inspect runtime staging folders: {error}")),
    };
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("Cannot inspect runtime staging entry: {error}"))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && name.starts_with('.')
            && (name.ends_with("-staging") || name.contains(".replaced-"))
        {
            remove_managed_directory(&entry.path())?;
        }
    }
    Ok(())
}

fn prune_replaced_backups(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.')
            && name.contains(".replaced-")
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn prune_superseded_managed_runtimes(
    layout: &RuntimeLayout,
    project_root: &Path,
    config: &AppConfig,
    llama: Option<&RuntimeSelection>,
    onnx: Option<&OnnxRuntimeSelection>,
) {
    if !is_managed_runtime_root(layout, project_root) {
        return;
    }
    let runtime_root = layout.runtime_root();
    let _ = clear_all_runtime_staging(runtime_root);
    prune_replaced_backups(runtime_root);
    for family in ["cuda", "onnxruntime", "cudnn"] {
        prune_replaced_backups(&runtime_root.join(family));
    }
    let active_cuda = onnx
        .filter(|selection| selection.backend == RuntimeBackend::Cuda)
        .and_then(|selection| selection.cuda_version.as_deref())
        .or_else(|| {
            llama.and_then(|selection| {
                selection
                    .assets
                    .iter()
                    .find(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime)
                    .and_then(|asset| asset.cuda_version.as_deref())
            })
        });
    let Some(active_cuda) = active_cuda else {
        return;
    };
    if layout.cuda_runtime_directory(active_cuda).is_dir() {
        let _ = remove_managed_subdirs_except(&runtime_root.join("cuda"), &[active_cuda]);
    }
    if let Some(major) = active_cuda
        .split('.')
        .next()
        .filter(|major| !major.is_empty())
    {
        let active_onnx = format!("cuda-{major}");
        #[cfg(any(not(target_os = "android"), test))]
        let keep_active_onnx = onnx
            .is_some_and(|selection| selection.backend == RuntimeBackend::Cuda)
            || onnx_assets_from_config(&config.model_manager.onnxruntime)
                .ok()
                .and_then(|assets| {
                    let target = current_runtime_target();
                    assets
                        .into_iter()
                        .find(|asset| asset.target == target && asset.cuda_version == major)
                })
                .is_some_and(|asset| {
                    onnx_provider_is_ready(&layout.onnx_runtime_directory(major), &asset)
                });
        #[cfg(all(target_os = "android", not(test)))]
        let keep_active_onnx = {
            let _ = config;
            true
        };
        if keep_active_onnx {
            let _ = remove_managed_subdirs_except(
                &runtime_root.join("onnxruntime"),
                &["cpu", active_onnx.as_str()],
            );
        } else {
            let _ = remove_managed_subdirs_except(&runtime_root.join("onnxruntime"), &["cpu"]);
        }
        let _ = remove_managed_subdirs_except(&runtime_root.join("cudnn"), &[major]);
    }
}

fn configured_runtime_plan(
    project_root: &Path,
    requirements: RuntimeRequirements,
) -> Result<RuntimePlan, String> {
    let config = load_app_config(project_root)?;
    #[cfg(not(target_os = "android"))]
    {
        let layout = config.runtime_layout(project_root);
        migrate_legacy_runtime_layout(&layout);
        // Preparation runs on the planner worker, not in per-frame UI queries.
        bundled_cpu::restore_cpu_core(&layout, &config)?;
    }
    let model_assets = config
        .active_native_model_assets()
        .into_iter()
        .filter_map(|key| xrtranslate_assets::ModelAssetId::from_config_key(&key))
        .collect::<Vec<_>>();
    let preferred_gpu = config.model_manager.preferred_gpu.as_deref();
    let hardware = Hardware::detect(preferred_gpu);
    let local_models = hardware.availability.clone();
    let requires_managed_model = requirements.llama_cpp || requirements.onnx_cuda;
    let mut blocking_error = requires_managed_model
        .then(|| {
            model_assets
                .iter()
                .map(|id| xrtranslate_assets::manifest_for(*id))
                .find(|model| !local_models.supports(model.hardware))
                .map(|model| {
                    if local_models.is_cpu() {
                        return format!(
                            "{} cannot run with the available memory and processor: {}",
                            model.label, local_models
                        );
                    }
                    format!(
                        "{} requires {} with at least {:.0} GiB of device memory. Detected: {}",
                        model.id,
                        model.hardware.accelerator.label(),
                        model.hardware.minimum_memory_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                        local_models,
                    )
                })
        })
        .flatten();
    #[cfg(target_os = "android")]
    let (llama_cpp, onnx, downloads, updating_existing_runtime, marker_ready) = {
        let executable = crate::android::native_executable("llama-server");
        let core = crate::android::native_executable("onnxruntime");
        let marker_ready = crate::android::resources_ready()
            && (!requirements.llama_cpp || executable.is_file())
            && (!(requirements.onnx_cuda || requirements.onnx_cpu) || core.is_file())
            && project_root.join("runtime/native-runtime.json").is_file();
        let llama_cpp = requirements.llama_cpp.then(|| RuntimeSelection {
            assets: Vec::new(),
            backend: NativeRuntimeBackend::Cpu,
            executable: executable.display().to_string(),
            vulkan_device: None,
            fallback_reason: None,
            min_build: requirements.min_llama_cpp_build,
        });
        (llama_cpp, None, Vec::new(), false, marker_ready)
    };
    #[cfg(not(target_os = "android"))]
    let (llama_cpp, onnx, downloads, updating_existing_runtime, marker_ready) = {
        let layout = config.runtime_layout(project_root);
        let required_model_vram_bytes = required_local_model_vram_bytes(&config);
        let eligible_nvidia = hardware.nvidia.as_ref().filter(|_| {
            matches!(&local_models, LocalModelAvailability::Available { cuda_memory_bytes, .. }
                if *cuda_memory_bytes >= required_model_vram_bytes)
        });
        let eligible_amd = hardware
            .amd
            .as_ref()
            .filter(|gpu| gpu.memory_bytes >= required_model_vram_bytes);
        // ONNX CUDA deliberately reuses the declared llama.cpp CUDA redistributable
        // catalogue. Bundled CPU resources never add GPU acceleration requirements.
        let llama_assets = (requirements.llama_cpp || requirements.onnx_cuda)
            .then(|| release_assets_from_config(&config.model_manager.llama_cpp))
            .transpose()?
            .unwrap_or_default();
        let offline_llama_override = if requirements.llama_cpp && blocking_error.is_none() {
            let vulkan_device_for_nvidia = eligible_nvidia.and_then(|nvidia| {
                local_models
                    .available_gpus()
                    .iter()
                    .filter(|gpu| {
                        gpu.raw_name.eq_ignore_ascii_case(&nvidia.gpu)
                            && gpu.memory_bytes >= required_model_vram_bytes
                    })
                    .find_map(|gpu| gpu.vulkan_index)
            });
            try_activate_bundled_offline_llama_runtime(
                &layout,
                &llama_assets,
                eligible_nvidia,
                eligible_amd,
                vulkan_device_for_nvidia,
                local_models.is_cpu(),
                requirements.min_llama_cpp_build,
            )
        } else {
            None
        };
        let reusable_llama_cuda = if requirements.llama_cpp && !local_models.is_cpu() && eligible_amd.is_none() {
            installed_reusable_llama_cuda_version(
                &layout,
                &llama_assets,
                eligible_nvidia,
                requirements.min_llama_cpp_build,
            )
        } else {
            None
        };
        let llama_cpp = if let Some(selection) = offline_llama_override {
            Some(selection)
        } else if requirements.llama_cpp && blocking_error.is_none() {
            select_llama_assets(
                &llama_assets,
                eligible_nvidia,
                eligible_amd,
                local_models.is_cpu(),
                requirements.min_llama_cpp_build,
                reusable_llama_cuda.as_deref(),
            )
            .map_err(|error| blocking_error = Some(error))
            .ok()
        } else {
            None
        };
        let onnx = if requirements.onnx_cuda && blocking_error.is_none() {
            let providers = onnx_assets_from_config(&config.model_manager.onnxruntime)?;
            let cuda_dependencies =
                cuda_dependency_assets_from_config(&config.model_manager.onnxruntime)?;
            let cudnn_runtimes = cudnn_assets_from_config(&config.model_manager.onnxruntime)?;
            let cuda_runtimes = llama_assets
                .iter()
                .filter(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime)
                .cloned()
                .collect::<Vec<_>>();
            let preferred_onnx_cuda = llama_cpp
                .as_ref()
                .and_then(|selection| {
                    selection
                        .assets
                        .iter()
                        .find(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime)
                        .and_then(|asset| asset.cuda_version.clone())
                })
                .or_else(|| installed_reusable_onnx_cuda_version(&layout, &cuda_runtimes));
            Some(select_onnx_assets_for_hardware(
                &providers,
                &cuda_runtimes,
                &cuda_dependencies,
                &cudnn_runtimes,
                eligible_nvidia,
                preferred_onnx_cuda.as_deref(),
            )?)
        } else {
            None
        };
        let runtime_downloads =
            missing_runtime_downloads(project_root, llama_cpp.as_ref(), onnx.as_ref());
        let updating_existing_runtime = planned_downloads_update_existing_runtime(
            &layout,
            llama_cpp.as_ref(),
            onnx.as_ref(),
            &runtime_downloads,
        );
        let cpu_from_provider = bundled_cpu::provider_download_supplies_cpu_core(
            &config,
            onnx.as_ref(),
            &runtime_downloads,
        );
        let mut downloads =
            missing_base_bundled_downloads(project_root, &config, cpu_from_provider);
        downloads.extend(runtime_downloads);
        let marker_ready =
            runtime_marker_matches_plan(project_root, llama_cpp.as_ref(), onnx.as_ref());
        if blocking_error.is_none() && downloads.is_empty() && marker_ready {
            prune_superseded_managed_runtimes(
                &layout,
                project_root,
                &config,
                llama_cpp.as_ref(),
                onnx.as_ref(),
            );
        }
        (
            llama_cpp,
            onnx,
            downloads,
            updating_existing_runtime,
            marker_ready,
        )
    };
    Ok(RuntimePlan {
        llama_cpp,
        onnx,
        downloads,
        updating_existing_runtime,
        marker_ready,
        requirements,
        model_assets,
        local_models,
        blocking_error,
    })
}

#[cfg(any(not(target_os = "android"), test))]
fn planned_downloads_update_existing_runtime(
    layout: &RuntimeLayout,
    llama: Option<&RuntimeSelection>,
    onnx: Option<&OnnxRuntimeSelection>,
    downloads: &[RuntimeDownload],
) -> bool {
    if downloads.is_empty() {
        return false;
    }
    let queued = |archive_name: &str| {
        downloads
            .iter()
            .any(|download| download.archive_name == archive_name)
    };
    let runtime_root = layout.runtime_root();
    if let Some(selection) = llama {
        for asset in &selection.assets {
            if !queued(&asset.name) {
                continue;
            }
            if asset.kind == LlamaCppAssetKind::CudaRuntime {
                if directory_has_managed_subdirs(&runtime_root.join("cuda"), &[]) {
                    return true;
                }
            } else if layout.llama_cpp_directory().is_dir() {
                return true;
            }
        }
    }
    if let Some(selection) = onnx {
        if selection
            .cuda_runtime
            .as_ref()
            .is_some_and(|asset| queued(&asset.name))
            && directory_has_managed_subdirs(&runtime_root.join("cuda"), &[])
        {
            return true;
        }
        if selection
            .provider
            .as_ref()
            .is_some_and(|asset| queued(&asset.name))
            && directory_has_managed_subdirs(&runtime_root.join("onnxruntime"), &["cpu"])
        {
            return true;
        }
        if selection
            .cudnn
            .as_ref()
            .is_some_and(|asset| queued(&asset.name))
            && directory_has_managed_subdirs(&runtime_root.join("cudnn"), &[])
        {
            return true;
        }
    }
    false
}

#[cfg(any(not(target_os = "android"), test))]
fn required_local_model_vram_bytes(config: &AppConfig) -> u64 {
    config
        .active_native_model_assets()
        .into_iter()
        .filter_map(|key| xrtranslate_assets::ModelAssetId::from_config_key(&key))
        .map(|id| {
            xrtranslate_assets::manifest_for(id)
                .hardware
                .minimum_memory_bytes
        })
        .max()
        .unwrap_or(xrtranslate_assets::MANAGED_LOCAL_MODEL_MINIMUM_VRAM_BYTES)
}

/// Verifies that the immutable files selected by a runtime plan are also
/// represented by the exact marker the backend will consume. File presence
/// alone is insufficient: without this binding the backend cannot safely know
/// which CUDA/ONNX/cuDNN closure it is allowed to load.
#[cfg(any(not(target_os = "android"), test))]
fn runtime_marker_matches_plan(
    project_root: &Path,
    llama: Option<&RuntimeSelection>,
    onnx: Option<&OnnxRuntimeSelection>,
) -> bool {
    let layout = load_runtime_layout(project_root);
    if onnx
        .as_ref()
        .map_or(true, |o| o.backend != RuntimeBackend::Cuda)
        && !layout.onnx_cpu_core_library().is_file()
    {
        return false;
    }
    if llama.is_none() && onnx.is_none() {
        return true;
    }
    let Ok(Some(marker)) = NativeRuntimeSelection::load(&layout) else {
        return false;
    };
    let resolved = layout.resolve_native_runtime_selection(&marker);

    if let Some(selection) = llama {
        let expected_backend = selection.backend;
        if marker.llama_cpp_backend != Some(expected_backend)
            || marker.vulkan_device != selection.vulkan_device
        {
            return false;
        }
        if let Some(cuda_asset) = selection
            .assets
            .iter()
            .find(|asset| asset.kind == LlamaCppAssetKind::CudaRuntime)
        {
            let Some(version) = cuda_asset.cuda_version.as_deref() else {
                return false;
            };
            if marker.cuda_version.as_deref() != Some(version)
                || resolved.cuda_bin_dir.as_deref()
                    != Some(layout.cuda_runtime_directory(version).as_path())
            {
                return false;
            }
        }
    }

    if let Some(selection) = onnx {
        let expected_backend = selection.backend;
        if marker.backend != expected_backend || marker.onnx_backend != Some(expected_backend) {
            return false;
        }
        if selection.backend == RuntimeBackend::Cuda {
            let (Some(version), Some(provider), Some(cuda), Some(cuda_dependency), Some(cudnn)) = (
                selection.cuda_version.as_deref(),
                selection.provider.as_ref(),
                selection.cuda_runtime.as_ref(),
                selection.cuda_dependency.as_ref(),
                selection.cudnn.as_ref(),
            ) else {
                return false;
            };
            let provider_directory = layout.onnx_runtime_directory(&provider.cuda_version);
            let cuda_directory = layout.cuda_runtime_directory(version);
            let cudnn_directory = layout.cudnn_runtime_directory(&cudnn.cuda_version);
            if marker.cuda_version.as_deref() != Some(version)
                || resolved.provider_dir.as_deref() != Some(provider_directory.as_path())
                || resolved.onnx_core_library.as_deref()
                    != Some(
                        provider_directory
                            .join(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY)
                            .as_path(),
                    )
                || resolved.cuda_bin_dir.as_deref() != Some(cuda_directory.as_path())
                || resolved.cudnn_bin_dir.as_deref() != Some(cudnn_directory.as_path())
            {
                return false;
            }
            let Ok(mut expected_preloads) =
                resolve_required_prefixes(&cuda_directory, &cuda.required_file_prefixes)
            else {
                return false;
            };
            let Ok(cuda_dependency_preloads) =
                resolve_required_files(&cuda_directory, &cuda_dependency.required_files)
            else {
                return false;
            };
            expected_preloads.extend(cuda_dependency_preloads);
            let Ok(cudnn_preloads) =
                resolve_required_files(&cudnn_directory, &cudnn.required_files)
            else {
                return false;
            };
            expected_preloads.extend(cudnn_preloads);
            if resolved.preload_libraries != expected_preloads {
                return false;
            }
        }
    }
    true
}

#[cfg(any(not(target_os = "android"), test))]
fn missing_base_bundled_downloads(
    project_root: &Path,
    config: &AppConfig,
    cpu_from_provider: bool,
) -> Vec<RuntimeDownload> {
    let layout = config.runtime_layout(project_root);
    let target = current_runtime_target();
    let mut downloads = Vec::new();

    if !bundled_cpu::cpu_core_is_ready(&layout, config) && !cpu_from_provider {
        if let Some(archive) = config
            .model_manager
            .onnxruntime
            .resolved_cpu_downloads()
            .into_iter()
            .find(|archive| archive.target.trim() == target)
        {
            downloads.push(RuntimeDownload {
                label: "ONNX Runtime (CPU)".to_owned(),
                archive_name: archive.name,
                bytes: archive.bytes,
            });
        }
    }

    for bundled in config.model_manager.resolved_bundled_models() {
        if bundled
            .target
            .as_deref()
            .map_or(true, |t| t.trim() == target)
        {
            let destination = project_root.join(&bundled.relative_path);
            if !file_has_expected_size(&destination, expected_bundled_model_bytes(&bundled)) {
                downloads.push(RuntimeDownload {
                    label: bundled.label,
                    archive_name: bundled.name,
                    bytes: bundled.bytes,
                });
            }
        }
    }

    downloads
}

fn missing_runtime_downloads(
    project_root: &Path,
    llama: Option<&RuntimeSelection>,
    onnx: Option<&OnnxRuntimeSelection>,
) -> Vec<RuntimeDownload> {
    let layout = load_runtime_layout(project_root);
    let mut missing = HashSet::new();
    let mut downloads = Vec::new();
    let mut add = |label: String, name: &str, size: u64| {
        if missing.insert(name.to_owned()) {
            downloads.push(RuntimeDownload {
                label,
                archive_name: name.to_owned(),
                bytes: size,
            });
        }
    };
    if let Some(selection) = llama {
        let server_ready = llama_server_is_ready(&layout, selection);
        for asset in &selection.assets {
            let ready = if asset.kind == LlamaCppAssetKind::CudaRuntime {
                asset.cuda_version.as_deref().is_some_and(|version| {
                    cuda_runtime_is_ready(&layout.cuda_runtime_directory(version), asset)
                })
            } else {
                server_ready
            };
            if !ready {
                let build_suffix = parse_llama_cpp_build(&asset.name)
                    .map(|build| format!(" b{build}"))
                    .unwrap_or_default();
                let label = match asset.kind {
                    LlamaCppAssetKind::ServerCpu => format!("llama.cpp{build_suffix} (CPU)"),
                    LlamaCppAssetKind::ServerVulkan => format!("llama.cpp{build_suffix} (Vulkan)"),
                    LlamaCppAssetKind::ServerCuda => format!(
                        "llama.cpp{build_suffix} (CUDA {})",
                        asset.cuda_version.as_deref().unwrap_or_default()
                    ),
                    LlamaCppAssetKind::CudaRuntime => format!(
                        "CUDA {} runtime",
                        asset.cuda_version.as_deref().unwrap_or_default()
                    ),
                };
                add(label, &asset.name, asset.size);
            }
        }
    }
    if let Some(selection) = onnx {
        if let Some(asset) = &selection.cuda_runtime {
            let ready = selection.cuda_version.as_deref().is_some_and(|version| {
                cuda_runtime_is_ready(&layout.cuda_runtime_directory(version), asset)
            });
            if !ready {
                add(
                    format!(
                        "CUDA {} runtime",
                        asset.cuda_version.as_deref().unwrap_or_default()
                    ),
                    &asset.name,
                    asset.size,
                );
            }
        }
        if let Some(asset) = &selection.cuda_dependency {
            let ready = selection.cuda_version.as_deref().is_some_and(|version| {
                cuda_dependency_is_ready(&layout.cuda_runtime_directory(version), asset)
            });
            if !ready {
                let component = if asset
                    .required_files
                    .iter()
                    .any(|file| file.starts_with("cufft"))
                {
                    "cuFFT"
                } else if asset
                    .required_files
                    .iter()
                    .any(|file| file.starts_with("nvrtc"))
                {
                    "NVRTC"
                } else {
                    "CUDA dependency"
                };
                add(
                    format!("{component} (CUDA {})", asset.cuda_version),
                    &asset.name,
                    asset.size,
                );
            }
        }
        if let Some(asset) = &selection.cudnn {
            let ready =
                cudnn_runtime_is_ready(&layout.cudnn_runtime_directory(&asset.cuda_version), asset);
            if !ready {
                add(
                    format!("cuDNN (CUDA {})", asset.cuda_version),
                    &asset.name,
                    asset.size,
                );
            }
        }
        if let Some(asset) = &selection.provider {
            let ready =
                onnx_provider_is_ready(&layout.onnx_runtime_directory(&asset.cuda_version), asset);
            if !ready {
                add(
                    format!("ONNX Runtime (CUDA {})", asset.cuda_version),
                    &asset.name,
                    asset.size,
                );
            }
        }
    }
    downloads
}

fn missing_runtime_bytes(
    project_root: &Path,
    llama: Option<&RuntimeSelection>,
    onnx: Option<&OnnxRuntimeSelection>,
) -> u64 {
    missing_runtime_downloads(project_root, llama, onnx)
        .iter()
        .map(|download| download.bytes)
        .sum()
}

fn load_runtime_layout(project_root: &Path) -> RuntimeLayout {
    let path = project_root.join("config.json");
    let layout = AppConfig::from_path_with_user_config(&path, project_root)
        .map(|config| config.runtime_layout(project_root))
        .unwrap_or_else(|_| RuntimeLayout::for_project_root(project_root));
    migrate_legacy_runtime_layout(&layout);
    layout
}

/// Discovers and automatically organizes legacy unshared runtime directories into
/// the unified `RuntimeLayout` structure (`llama.cpp/`, `cuda/<version>/`, `onnxruntime/`).
///
/// In older versions, CUDA DLLs (`cublas64_*.dll`, `cudart64_*.dll`, `cublasLt64_*.dll`)
/// were extracted directly into `llama.cpp/`. This migration identifies the exact CUDA
/// version (e.g. 13.3 or 12.4) by inspecting the filename suffix, and copies them to
/// `<runtime>/cuda/<version>/` so both llama.cpp and ONNX Runtime can share them
/// without requiring any re-downloading.
pub(crate) fn migrate_legacy_runtime_layout(layout: &RuntimeLayout) {
    migrate_legacy_directory(layout, &layout.llama_cpp_directory());
    let onnx_root = layout.runtime_root().join("onnxruntime");
    if onnx_root.is_dir() {
        migrate_legacy_directory(layout, &onnx_root);
    }
}

pub(crate) fn migrate_legacy_directory(layout: &RuntimeLayout, source_dir: &Path) {
    if !source_dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(source_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = file_name.to_ascii_lowercase();

        // 1. CUDA runtime shared DLL migration with version preservation
        if lower.starts_with("cudart64_")
            || lower.starts_with("cublas64_")
            || lower.starts_with("cublaslt64_")
        {
            let cuda_version = if lower.contains("_13") {
                Some("13.3")
            } else if lower.contains("_12") {
                Some("12.4")
            } else if lower.contains("_11") {
                Some("11.8")
            } else {
                None
            };
            if let Some(version) = cuda_version {
                let target_dir = layout.cuda_runtime_directory(version);
                let target_file = target_dir.join(file_name);
                if !target_file.exists() {
                    if let Ok(()) = fs::create_dir_all(&target_dir) {
                        let _ = fs::copy(&path, &target_file);
                    }
                }
                if target_file.is_file() {
                    let _ = fs::remove_file(&path);
                }
            }
        }

        // 2. ONNX runtime DLL migration if found in legacy mixed folder
        if lower.starts_with("onnxruntime") && lower.ends_with(".dll") {
            let cuda_version = if layout.cuda_runtime_directory("13.3").is_dir()
                || lower.contains("cuda13")
            {
                "13"
            } else if layout.cuda_runtime_directory("12.4").is_dir() || lower.contains("cuda12") {
                "12"
            } else {
                ""
            };
            let target_dir = if !cuda_version.is_empty() {
                layout.onnx_runtime_directory(cuda_version)
            } else {
                layout.onnx_cpu_runtime_directory()
            };
            let target_file = target_dir.join(file_name);
            if !target_file.exists() {
                if let Ok(()) = fs::create_dir_all(&target_dir) {
                    let _ = fs::copy(&path, &target_file);
                }
            }
            if target_file.is_file() {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn load_runtime_config(project_root: &Path) -> Result<LlamaCppRuntimeConfig, String> {
    let path = project_root.join("config.json");
    AppConfig::from_path_with_user_config(&path, project_root)
        .map(|config| config.model_manager.llama_cpp)
        .map_err(|error| {
            format!(
                "Cannot read llama.cpp download configuration from {}: {error}",
                path.display()
            )
        })
}

fn load_onnx_runtime_config(project_root: &Path) -> Result<OnnxRuntimeConfig, String> {
    let path = project_root.join("config.json");
    AppConfig::from_path_with_user_config(&path, project_root)
        .map(|config| config.model_manager.onnxruntime)
        .map_err(|error| {
            format!(
                "Cannot read ONNX Runtime download configuration from {}: {error}",
                path.display()
            )
        })
}

#[cfg(any(not(target_os = "android"), test))]
fn onnx_assets_from_config(config: &OnnxRuntimeConfig) -> Result<Vec<ManagedRuntimeAsset>, String> {
    if config.release.trim().is_empty() {
        return Err("model_manager.onnxruntime.release is empty in config.json.".into());
    }
    if config.downloads.is_empty() {
        return Err("model_manager.onnxruntime.downloads is empty in config.json.".into());
    }
    managed_runtime_assets_from_config("model_manager.onnxruntime.downloads", &config.downloads)
}

#[cfg(any(not(target_os = "android"), test))]
fn cudnn_assets_from_config(
    config: &OnnxRuntimeConfig,
) -> Result<Vec<ManagedRuntimeAsset>, String> {
    if config.cudnn_downloads.is_empty() {
        return Err("model_manager.onnxruntime.cudnn_downloads is empty in config.json.".into());
    }
    managed_runtime_assets_from_config(
        "model_manager.onnxruntime.cudnn_downloads",
        &config.cudnn_downloads,
    )
}

#[cfg(any(not(target_os = "android"), test))]
fn cuda_dependency_assets_from_config(
    config: &OnnxRuntimeConfig,
) -> Result<Vec<ManagedRuntimeAsset>, String> {
    if config.cuda_dependency_downloads.is_empty() {
        return Err(
            "model_manager.onnxruntime.cuda_dependency_downloads is empty in config.json.".into(),
        );
    }
    managed_runtime_assets_from_config(
        "model_manager.onnxruntime.cuda_dependency_downloads",
        &config.cuda_dependency_downloads,
    )
}

#[cfg(any(not(target_os = "android"), test))]
fn archive_name_matches_format(name: &str, format: LlamaCppArchiveFormat) -> bool {
    match format {
        LlamaCppArchiveFormat::Zip => name.ends_with(".zip"),
        LlamaCppArchiveFormat::TarGz => name.ends_with(".tar.gz") || name.ends_with(".tgz"),
        LlamaCppArchiveFormat::TarBz2 => name.ends_with(".tar.bz2") || name.ends_with(".tbz2"),
    }
}

#[cfg(any(not(target_os = "android"), test))]
fn managed_runtime_assets_from_config(
    config_path: &str,
    downloads: &[ManagedRuntimeArchive],
) -> Result<Vec<ManagedRuntimeAsset>, String> {
    let mut names = HashSet::new();
    downloads
        .iter()
        .map(|download| {
            let name = download.name.trim();
            let url = download.url.trim();
            if name.is_empty() || !archive_name_matches_format(name, download.archive_format) {
                return Err(format!(
                    "{config_path} contains an archive name incompatible with its declared format: {:?}.",
                    download.name
                ));
            }
            if !names.insert(name.to_owned()) {
                return Err(format!(
                    "{config_path} contains duplicate archive {name:?}."
                ));
            }
            if !url.starts_with("https://") || download.bytes == 0 {
                return Err(format!(
                    "{config_path}[{name}] must declare an HTTPS URL and non-zero byte size."
                ));
            }
            let cuda_version = download.cuda_version.trim();
            if cuda_version.parse::<u16>().is_err() {
                return Err(format!(
                    "{config_path}[{name}].cuda_version must be a CUDA major version."
                ));
            }
            if download.target.trim().is_empty()
                || download.archive_directory.trim().is_empty()
                || download.required_files.is_empty()
                || download.required_files.iter().any(|file| {
                    let path = Path::new(file);
                    file.trim().is_empty()
                        || path.is_absolute()
                        || path.components().count() != 1
                })
            {
                return Err(format!(
                    "{config_path}[{name}] has incomplete extraction metadata."
                ));
            }
            Ok(ManagedRuntimeAsset {
                name: name.into(),
                browser_download_url: url.into(),
                size: download.bytes,
                archive_format: download.archive_format,
                target: download.target.trim().into(),
                cuda_version: cuda_version.into(),
                archive_directory: download.archive_directory.trim().into(),
                required_files: download.required_files.clone(),
            })
        })
        .collect()
}

#[cfg(any(not(target_os = "android"), test))]
fn select_onnx_assets_for_hardware(
    providers: &[ManagedRuntimeAsset],
    cuda_runtimes: &[ReleaseAsset],
    cuda_dependencies: &[ManagedRuntimeAsset],
    cudnn_runtimes: &[ManagedRuntimeAsset],
    nvidia: Option<&NvidiaCuda>,
    preferred_cuda_version: Option<&str>,
) -> Result<OnnxRuntimeSelection, String> {
    let Some(nvidia) = nvidia else {
        return Err(
            "Managed ONNX models require an eligible NVIDIA GPU; CPU fallback is disabled."
                .to_owned(),
        );
    };
    let driver = parse_version(&nvidia.driver_cuda).ok_or_else(|| {
        format!(
            "NVIDIA GPU {} reported an invalid CUDA version {:?}.",
            nvidia.gpu, nvidia.driver_cuda
        )
    })?;
    let minimum = minimum_cuda_for_compute_capability(nvidia.compute_capability);
    let target = current_runtime_target();
    let candidates: Vec<_> = cuda_runtimes
        .iter()
        .filter(|runtime| runtime.target == target)
        .filter_map(|runtime| {
            let runtime_version = parse_version(runtime.cuda_version.as_deref()?)?;
            if runtime_version > driver
                || runtime_version < minimum
                || !cuda_supports_compute_capability(runtime_version, nvidia.compute_capability)
            {
                return None;
            }
            let provider = providers.iter().find(|provider| {
                provider.target == target
                    && provider.cuda_version.parse::<u16>().ok() == Some(runtime_version.0)
            })?;
            let cuda_dependency = cuda_dependencies.iter().find(|dependency| {
                dependency.target == target
                    && dependency.cuda_version.parse::<u16>().ok() == Some(runtime_version.0)
            })?;
            let cudnn = cudnn_runtimes.iter().find(|cudnn| {
                cudnn.target == target
                    && cudnn.cuda_version.parse::<u16>().ok() == Some(runtime_version.0)
            })?;
            Some((
                runtime_version,
                runtime.clone(),
                provider.clone(),
                cuda_dependency.clone(),
                cudnn.clone(),
            ))
        })
        .collect();
    let selected = preferred_cuda_version
        .and_then(|preferred| {
            candidates
                .iter()
                .find(|(_, runtime, _, _, _)| runtime.cuda_version.as_deref() == Some(preferred))
                .cloned()
        })
        .or_else(|| {
            candidates
                .into_iter()
                .max_by_key(|(version, _, _, _, _)| *version)
        });
    let Some((cuda_version, cuda_runtime, provider, cuda_dependency, cudnn)) = selected else {
        return Err(format!(
            "NVIDIA GPU {} supports CUDA {}, but no complete ONNX Runtime, CUDA math and cuDNN bundle is configured for {target}.",
            nvidia.gpu, nvidia.driver_cuda
        ));
    };
    Ok(OnnxRuntimeSelection {
        backend: RuntimeBackend::Cuda,
        provider: Some(provider),
        cuda_runtime: Some(cuda_runtime),
        cuda_dependency: Some(cuda_dependency),
        cudnn: Some(cudnn),
        cuda_version: Some(format_version(cuda_version)),
        fallback_reason: None,
    })
}

#[cfg(any(not(target_os = "android"), test))]
fn release_assets_from_config(config: &LlamaCppRuntimeConfig) -> Result<Vec<ReleaseAsset>, String> {
    if config.release.trim().is_empty() {
        return Err("model_manager.llama_cpp.release is empty in config.json.".into());
    }
    if config.downloads.is_empty() {
        return Err("model_manager.llama_cpp.downloads is empty in config.json.".into());
    }

    let mut names = HashSet::new();
    config
        .downloads
        .iter()
        .map(|download| {
            let name = download.name.trim();
            let url = download.url.trim();
            if name.is_empty() || !archive_name_matches_format(name, download.archive_format) {
                return Err(format!(
                    "model_manager.llama_cpp.downloads contains an archive name incompatible with its declared format: {:?}.",
                    download.name
                ));
            }
            if !names.insert(name.to_owned()) {
                return Err(format!(
                    "model_manager.llama_cpp.downloads contains duplicate archive {name:?}."
                ));
            }
            if !url.starts_with("https://") {
                return Err(format!(
                    "model_manager.llama_cpp.downloads[{name}] must use an HTTPS URL."
                ));
            }
            if download.bytes == 0 {
                return Err(format!(
                    "model_manager.llama_cpp.downloads[{name}].bytes must be greater than zero."
                ));
            }
            let target = if download.target.trim().is_empty() {
                legacy_target_from_name(name)
            } else {
                download.target.trim().to_owned()
            };
            let (kind, cuda_version, executable, required_files, required_file_prefixes) =
                normalize_runtime_metadata(download, name, &target)?;
            Ok(ReleaseAsset {
                name: name.into(),
                browser_download_url: url.into(),
                size: download.bytes,
                archive_format: download.archive_format,
                archive_directory: download.archive_directory.trim().into(),
                kind,
                target,
                cuda_version,
                executable,
                required_files,
                required_file_prefixes,
            })
        })
        .collect()
}

#[cfg(any(not(target_os = "android"), test))]
const OFFLINE_RUNTIMES_DIR: &str = "offline-runtimes";

#[cfg(any(not(target_os = "android"), test))]
fn staged_llama_directory_is_valid(
    directory: &Path,
    server_asset: &ReleaseAsset,
    min_build: Option<u32>,
) -> bool {
    if !directory.is_dir() {
        return false;
    }
    if let Some(required) = min_build
        && installed_llama_cpp_build(directory).is_none_or(|installed| installed < required)
    {
        return false;
    }
    validate_runtime_files(
        directory,
        &server_asset.executable,
        &server_asset.required_files,
        &server_asset.required_file_prefixes,
    )
    .is_ok()
}

#[cfg(any(not(target_os = "android"), test))]
fn activate_staged_llama_directory(source: &Path, destination: &Path) -> Result<(), String> {
    let runtime_root = destination
        .parent()
        .ok_or_else(|| format!("Invalid runtime target: {}", destination.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".llama.cpp-offline-")
        .tempdir_in(runtime_root)
        .map_err(|error| format!("Cannot stage bundled llama.cpp runtime: {error}"))?;
    let entries = fs::read_dir(source).map_err(|error| {
        format!(
            "Cannot read staged offline runtime directory {}: {error}",
            source.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "Cannot inspect staged offline runtime entry in {}: {error}",
                source.display()
            )
        })?;
        let path = entry.path();
        if path.is_file() {
            let target = staging.path().join(entry.file_name());
            fs::copy(&path, &target).map_err(|error| {
                format!(
                    "Cannot copy offline runtime file {} to {}: {error}",
                    path.display(),
                    target.display()
                )
            })?;
        }
    }
    activate_runtime_directory(staging.path(), destination)
}

/// Activates a pre-bundled offline llama.cpp runtime (`runtime/offline-runtimes/cuda-<ver>`
/// or `runtime/offline-runtimes/vulkan`) into `runtime/llama.cpp` when no compatible
/// runtime is currently active.
///
/// - NVIDIA GPUs whose driver supports a bundled CUDA runtime activate CUDA automatically.
/// - Non-NVIDIA GPUs (AMD/Intel Vulkan) and NVIDIA GPUs whose driver is older than the
///   bundled CUDA version fall back to the bundled Vulkan runtime with zero downloads.
#[cfg(any(not(target_os = "android"), test))]
fn try_activate_bundled_offline_llama_runtime(
    layout: &RuntimeLayout,
    assets: &[ReleaseAsset],
    eligible_nvidia: Option<&NvidiaCuda>,
    eligible_vulkan: Option<&VulkanGpu>,
    vulkan_device_for_nvidia: Option<u32>,
    is_cpu: bool,
    min_build: Option<u32>,
) -> Option<RuntimeSelection> {
    if is_cpu {
        return None;
    }
    let offline_root = layout.runtime_root().join(OFFLINE_RUNTIMES_DIR);
    if !offline_root.is_dir() {
        return None;
    }
    let target = current_runtime_target();

    let (gpu, vulkan_device, fallback_reason) = if let Some(nvidia) = eligible_nvidia
        && eligible_vulkan.is_none()
    {
        if installed_reusable_llama_cuda_version(layout, assets, Some(nvidia), min_build).is_some()
        {
            return None;
        }
        if let Some(supported) = parse_version(&nvidia.driver_cuda) {
            let minimum = minimum_cuda_for_compute_capability(nvidia.compute_capability);
            let mut cuda_dirs: Vec<((u16, u16), String, PathBuf)> = fs::read_dir(&offline_root)
                .ok()?
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = entry.file_name();
                    let ver_str = name.to_str()?.strip_prefix("cuda-")?;
                    let parsed = parse_version(ver_str)?;
                    Some((parsed, ver_str.to_owned(), path))
                })
                .collect();
            cuda_dirs.sort_by(|a, b| b.0.cmp(&a.0));

            for (parsed_ver, ver_str, staged_dir) in cuda_dirs {
                if parsed_ver < minimum
                    || parsed_ver > supported
                    || !cuda_supports_compute_capability(parsed_ver, nvidia.compute_capability)
                {
                    continue;
                }
                let Some(server_asset) = assets.iter().find(|asset| {
                    asset.target == target
                        && asset.kind == LlamaCppAssetKind::ServerCuda
                        && asset.cuda_version.as_deref() == Some(ver_str.as_str())
                        && asset_meets_min_build(asset, min_build)
                }) else {
                    continue;
                };
                let Some(cudart_asset) = assets.iter().find(|asset| {
                    asset.target == target
                        && asset.kind == LlamaCppAssetKind::CudaRuntime
                        && asset.cuda_version.as_deref() == Some(ver_str.as_str())
                }) else {
                    continue;
                };
                let cuda_dir = layout.cuda_runtime_directory(&ver_str);
                if !cuda_runtime_is_ready(&cuda_dir, cudart_asset)
                    || !staged_llama_directory_is_valid(&staged_dir, server_asset, min_build)
                {
                    continue;
                }
                if activate_staged_llama_directory(&staged_dir, &layout.llama_cpp_directory())
                    .is_ok()
                {
                    persist_llama_runtime_marker(
                        layout,
                        RuntimeBackend::Cuda,
                        None,
                        Some(cudart_asset),
                        Some(&cuda_dir),
                        None,
                    )
                    .ok()?;
                    log::info!(
                        "Activated bundled offline CUDA {ver_str} llama.cpp runtime for {}",
                        nvidia.gpu
                    );
                    return None;
                }
            }
        }

        // The same GPU must have a verified Vulkan index before it can be used
        // as a fallback for the bundled CUDA runtime.
        (
            &nvidia.gpu,
            vulkan_device_for_nvidia?,
            Some(format!(
                "Using bundled Vulkan runtime because {} (CUDA {}) does not match the bundled CUDA version.",
                nvidia.gpu, nvidia.driver_cuda
            )),
        )
    } else {
        let vulkan = eligible_vulkan?;
        (&vulkan.gpu, vulkan.index, None)
    };

    let vulkan_asset = assets.iter().find(|asset| {
        asset.target == target
            && asset.kind == LlamaCppAssetKind::ServerVulkan
            && asset_meets_min_build(asset, min_build)
    })?;
    let vulkan_staged = offline_root.join("vulkan");
    if !staged_llama_directory_is_valid(&vulkan_staged, vulkan_asset, min_build) {
        return None;
    }
    let vulkan_selection = RuntimeSelection {
        assets: vec![vulkan_asset.clone()],
        backend: RuntimeBackend::Vulkan,
        executable: vulkan_asset.executable.clone(),
        vulkan_device: Some(vulkan_device),
        fallback_reason,
        min_build,
    };
    let ready = llama_server_is_ready(layout, &vulkan_selection);
    if !ready {
        activate_staged_llama_directory(&vulkan_staged, &layout.llama_cpp_directory()).ok()?;
    }
    let marker_matches = NativeRuntimeSelection::load(layout)
        .ok()
        .flatten()
        .is_some_and(|marker| {
            marker.llama_cpp_backend == Some(RuntimeBackend::Vulkan)
                && marker.vulkan_device == Some(vulkan_device)
                && marker.fallback_reason == vulkan_selection.fallback_reason
        });
    if !ready || !marker_matches {
        persist_llama_runtime_marker(
            layout,
            RuntimeBackend::Vulkan,
            Some(vulkan_device),
            None,
            None,
            vulkan_selection.fallback_reason.as_deref(),
        )
        .ok()?;
        log::info!("Activated bundled offline Vulkan llama.cpp runtime for {gpu}");
    }
    vulkan_selection.fallback_reason.is_some().then_some(vulkan_selection)
}

#[cfg(any(not(target_os = "android"), test))]
fn asset_meets_min_build(asset: &ReleaseAsset, min_build: Option<u32>) -> bool {
    min_build.is_none_or(|required| {
        parse_llama_cpp_build(&asset.name).is_some_and(|build| build >= required)
    })
}

#[cfg(any(not(target_os = "android"), test))]
fn installed_reusable_llama_cuda_version(
    layout: &RuntimeLayout,
    assets: &[ReleaseAsset],
    nvidia: Option<&NvidiaCuda>,
    min_build: Option<u32>,
) -> Option<String> {
    let nvidia = nvidia?;
    let marker = NativeRuntimeSelection::load(layout).ok().flatten()?;
    if marker.llama_cpp_backend != Some(RuntimeBackend::Cuda) {
        return None;
    }
    let cuda_version = marker.cuda_version.as_deref()?;
    let installed_version = parse_version(cuda_version)?;
    let supported = parse_version(&nvidia.driver_cuda)?;
    let minimum = minimum_cuda_for_compute_capability(nvidia.compute_capability);
    if installed_version < minimum
        || installed_version > supported
        || !cuda_supports_compute_capability(installed_version, nvidia.compute_capability)
    {
        return None;
    }
    let target = current_runtime_target();
    let server = assets.iter().find(|asset| {
        asset.target == target
            && asset.kind == LlamaCppAssetKind::ServerCuda
            && asset.cuda_version.as_deref() == Some(cuda_version)
            && asset_meets_min_build(asset, min_build)
    })?;
    let cudart = assets.iter().find(|asset| {
        asset.target == target
            && asset.kind == LlamaCppAssetKind::CudaRuntime
            && asset.cuda_version.as_deref() == Some(cuda_version)
    })?;
    let probe = RuntimeSelection {
        assets: vec![server.clone(), cudart.clone()],
        backend: RuntimeBackend::Cuda,
        executable: server.executable.clone(),
        vulkan_device: None,
        fallback_reason: None,
        min_build,
    };
    (llama_server_is_ready(layout, &probe)
        && cuda_runtime_is_ready(&layout.cuda_runtime_directory(cuda_version), cudart))
    .then(|| cuda_version.to_owned())
}

#[cfg(any(not(target_os = "android"), test))]
fn installed_reusable_onnx_cuda_version(
    layout: &RuntimeLayout,
    cuda_runtimes: &[ReleaseAsset],
) -> Option<String> {
    let marker = NativeRuntimeSelection::load(layout).ok().flatten()?;
    let cuda_version = marker.cuda_version.as_deref()?;
    let target = current_runtime_target();
    let cudart = cuda_runtimes.iter().find(|asset| {
        asset.target == target && asset.cuda_version.as_deref() == Some(cuda_version)
    })?;
    cuda_runtime_is_ready(&layout.cuda_runtime_directory(cuda_version), cudart)
        .then(|| cuda_version.to_owned())
}

#[cfg(any(not(target_os = "android"), test))]
fn select_llama_assets(
    assets: &[ReleaseAsset],
    nvidia: Option<&NvidiaCuda>,
    amd: Option<&VulkanGpu>,
    cpu: bool,
    min_build: Option<u32>,
    preferred_cuda_version: Option<&str>,
) -> Result<RuntimeSelection, String> {
    let (kind, backend, vulkan_device) = if cpu {
        (LlamaCppAssetKind::ServerCpu, RuntimeBackend::Cpu, None)
    } else if let Some(gpu) = amd {
        (
            LlamaCppAssetKind::ServerVulkan,
            RuntimeBackend::Vulkan,
            Some(gpu.index),
        )
    } else {
        return select_cuda_assets(assets, nvidia, min_build, preferred_cuda_version);
    };
    let asset = assets
        .iter()
        .find(|asset| asset.target == current_runtime_target() && asset.kind == kind)
        .ok_or_else(|| {
            format!(
                "No {} llama.cpp runtime is configured for {}.",
                backend.label(),
                current_runtime_target()
            )
        })?;
    if let Some(required_build) = min_build
        && !asset_meets_min_build(asset, min_build)
    {
        return Err(format!(
            "The selected models require llama.cpp build b{required_build} or newer, but the configured {} package ({}) is older.",
            backend.label(),
            asset.name
        ));
    }
    Ok(RuntimeSelection {
        assets: vec![asset.clone()],
        backend,
        executable: asset.executable.clone(),
        vulkan_device,
        fallback_reason: None,
        min_build,
    })
}

#[cfg(any(not(target_os = "android"), test))]
fn select_cuda_assets(
    assets: &[ReleaseAsset],
    nvidia: Option<&NvidiaCuda>,
    min_build: Option<u32>,
    preferred_cuda_version: Option<&str>,
) -> Result<RuntimeSelection, String> {
    let target = current_runtime_target();
    let assets: Vec<_> = assets
        .iter()
        .filter(|asset| asset.target == target)
        .cloned()
        .collect();
    if assets.is_empty() {
        return Err(format!(
            "no llama.cpp runtime assets are configured for {target}"
        ));
    }
    if let Some(nvidia) = nvidia {
        let supported = parse_version(&nvidia.driver_cuda).ok_or_else(|| {
            format!(
                "NVIDIA GPU {} reported an invalid CUDA version {:?}.",
                nvidia.gpu, nvidia.driver_cuda
            )
        })?;
        let minimum = minimum_cuda_for_compute_capability(nvidia.compute_capability);
        let preferred_runtime = preferred_cuda_version.and_then(|preferred| {
            let version = parse_version(preferred)?;
            if version < minimum
                || version > supported
                || !cuda_supports_compute_capability(version, nvidia.compute_capability)
            {
                return None;
            }
            let has_cudart = assets.iter().any(|asset| {
                asset.kind == LlamaCppAssetKind::CudaRuntime
                    && asset.cuda_version.as_deref() == Some(preferred)
            });
            if !has_cudart {
                return None;
            }
            assets
                .iter()
                .find(|asset| {
                    asset.kind == LlamaCppAssetKind::ServerCuda
                        && asset.cuda_version.as_deref() == Some(preferred)
                        && asset_meets_min_build(asset, min_build)
                })
                .cloned()
        });
        let Some(runtime) = preferred_runtime.or_else(|| {
            best_cuda_asset(
                &assets,
                supported,
                minimum,
                nvidia.compute_capability,
                min_build,
            )
        }) else {
            let reason = if nvidia.compute_capability.0 >= 10 {
                let package_cuda = assets
                    .iter()
                    .filter(|asset| {
                        asset.kind == LlamaCppAssetKind::ServerCuda
                            && asset_meets_min_build(asset, min_build)
                    })
                    .filter_map(|asset| asset.cuda_version.as_deref())
                    .filter_map(parse_version)
                    .filter(|version| {
                        *version >= minimum
                            && cuda_supports_compute_capability(*version, nvidia.compute_capability)
                            && assets.iter().any(|asset| {
                                asset.kind == LlamaCppAssetKind::CudaRuntime
                                    && asset.cuda_version.as_deref().and_then(parse_version)
                                        == Some(*version)
                            })
                    })
                    .min()
                    .map(format_version)
                    .unwrap_or_else(|| format_version(minimum));
                let build_note = min_build
                    .map(|build| format!(" (llama.cpp b{build}+)"))
                    .unwrap_or_default();
                format!(
                    "This RTX 50-series GPU needs a CUDA {package_cuda}-capable NVIDIA driver to use the packaged llama.cpp runtime{build_note}. The installed driver only reports CUDA {}; using the CPU runtime. Update the graphics driver with NVIDIA App: {NVIDIA_APP_URL}",
                    nvidia.driver_cuda,
                )
            } else {
                let build_note = min_build
                    .map(|build| format!(" with llama.cpp build b{build}+"))
                    .unwrap_or_default();
                format!(
                    "NVIDIA GPU {} (compute capability {}) requires CUDA {} or newer, and the driver supports up to CUDA {}, but the configured llama.cpp download list has no compatible CUDA package{build_note} for {}; using the CPU runtime.",
                    nvidia.gpu,
                    format_version(nvidia.compute_capability),
                    format_version(minimum),
                    nvidia.driver_cuda,
                    target
                )
            };
            return Err(reason.replace("; using the CPU runtime", ""));
        };
        let cuda_version = runtime
            .cuda_version
            .as_deref()
            .ok_or_else(|| "selected CUDA asset has no CUDA version".to_owned())?;
        let Some(cudart) = assets
            .iter()
            .find(|asset| {
                asset.kind == LlamaCppAssetKind::CudaRuntime
                    && asset.cuda_version.as_deref() == Some(cuda_version)
            })
            .cloned()
        else {
            return Err(format!(
                "The configured llama.cpp download list is missing the CUDA runtime package for version {cuda_version}."
            ));
        };
        let executable = runtime.executable.clone();
        let selected_version = parse_version(cuda_version)
            .ok_or_else(|| "selected CUDA asset has an invalid CUDA version".to_owned())?;
        let newer_version = assets
            .iter()
            .filter(|asset| {
                asset.kind == LlamaCppAssetKind::ServerCuda
                    && asset_meets_min_build(asset, min_build)
            })
            .filter_map(|asset| asset.cuda_version.as_deref())
            .filter_map(parse_version)
            .filter(|version| *version > selected_version)
            .max();
        let fallback_reason = (nvidia.compute_capability.0 >= 10)
            .then_some(newer_version)
            .flatten()
            .map(|newer| {
                format!(
                    "Using the compatible CUDA {cuda_version} llama.cpp runtime for this RTX 50-series GPU. Update the graphics driver with NVIDIA App to enable the newer CUDA {} runtime: {NVIDIA_APP_URL}",
                    format_version(newer),
                )
            });
        return Ok(RuntimeSelection {
            assets: vec![runtime, cudart],
            backend: RuntimeBackend::Cuda,
            executable,
            vulkan_device: None,
            fallback_reason,
            min_build,
        });
    }
    Err("The selected CUDA runtime requires an eligible NVIDIA GPU.".to_owned())
}

/// Converts persisted runtime metadata into the installer representation.
/// The filename checks here are intentionally limited to legacy entries that
/// predate the declarative fields; new entries never use vendor filenames.
#[cfg(any(not(target_os = "android"), test))]
fn normalize_runtime_metadata(
    download: &xrtranslate_config::LlamaCppDownload,
    name: &str,
    target: &str,
) -> Result<
    (
        LlamaCppAssetKind,
        Option<String>,
        String,
        Vec<String>,
        Vec<String>,
    ),
    String,
> {
    let legacy = download.target.trim().is_empty();
    let legacy_cuda = legacy && name.contains("-cuda-");
    let legacy_cudart = legacy && name.contains("cudart");
    let kind = if legacy_cudart {
        LlamaCppAssetKind::CudaRuntime
    } else if legacy_cuda {
        LlamaCppAssetKind::ServerCuda
    } else {
        download.kind
    };
    let cuda_version = download.cuda_version.clone().or_else(|| {
        legacy_cuda
            .then_some(name)
            .and_then(|name| name.split("-cuda-").nth(1))
            .and_then(|version| version.split('-').next())
            .map(str::to_owned)
    });
    let executable = if download.executable.trim().is_empty() {
        if !legacy && kind != LlamaCppAssetKind::CudaRuntime {
            return Err(format!(
                "model_manager.llama_cpp.downloads[{name}].executable must be declared for new-format server assets."
            ));
        } else if target.starts_with("windows-") {
            "llama-server.exe".into()
        } else {
            "llama-server".into()
        }
    } else {
        download.executable.trim().to_owned()
    };
    let migrate_windows_requirements =
        download.required_files.is_empty() && target.starts_with("windows-");
    let required_files = if migrate_windows_requirements {
        match kind {
            LlamaCppAssetKind::ServerCpu => vec!["ggml.dll".into()],
            LlamaCppAssetKind::ServerCuda => vec!["ggml.dll".into(), "ggml-cuda.dll".into()],
            LlamaCppAssetKind::ServerVulkan => vec!["ggml.dll".into(), "ggml-vulkan.dll".into()],
            LlamaCppAssetKind::CudaRuntime => Vec::new(),
        }
    } else {
        download.required_files.clone()
    };
    let required_file_prefixes = if download.required_file_prefixes.is_empty()
        && target.starts_with("windows-")
        && kind == LlamaCppAssetKind::CudaRuntime
    {
        vec!["cudart64_".into(), "cublas64_".into(), "cublasLt64_".into()]
    } else {
        download.required_file_prefixes.clone()
    };
    Ok((
        kind,
        cuda_version,
        executable,
        required_files,
        required_file_prefixes,
    ))
}

#[cfg(any(not(target_os = "android"), test))]
fn best_cuda_asset(
    assets: &[ReleaseAsset],
    supported: (u16, u16),
    minimum: (u16, u16),
    compute_capability: (u16, u16),
    min_build: Option<u32>,
) -> Option<ReleaseAsset> {
    assets
        .iter()
        .filter_map(|asset| {
            if asset.kind != LlamaCppAssetKind::ServerCuda
                || !asset_meets_min_build(asset, min_build)
            {
                return None;
            }
            let cuda_version = asset.cuda_version.as_deref()?;
            let version = parse_version(cuda_version)?;
            let has_cudart = assets.iter().any(|candidate| {
                candidate.kind == LlamaCppAssetKind::CudaRuntime
                    && candidate.cuda_version.as_deref() == Some(cuda_version)
            });
            (has_cudart
                && version >= minimum
                && version <= supported
                && cuda_supports_compute_capability(version, compute_capability))
            .then_some((
                parse_llama_cpp_build(&asset.name).unwrap_or(0),
                version,
                asset.clone(),
            ))
        })
        .max_by_key(|(build, version, _)| (*build, *version))
        .map(|(_, _, asset)| asset)
}

fn current_runtime_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

#[cfg(any(not(target_os = "android"), test))]
fn legacy_target_from_name(name: &str) -> String {
    if name.contains("-win-") {
        "windows-x86_64".into()
    } else {
        current_runtime_target()
    }
}

fn parse_version(value: &str) -> Option<(u16, u16)> {
    let mut parts = value.split('.');
    let version = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some(version)
}

#[cfg(any(not(target_os = "android"), test))]
fn cuda_supports_compute_capability(
    cuda_version: (u16, u16),
    compute_capability: (u16, u16),
) -> bool {
    cuda_version.0 < 13 || compute_capability >= TURING_COMPUTE_CAPABILITY
}

#[cfg(any(not(target_os = "android"), test))]
fn format_version(version: (u16, u16)) -> String {
    format!("{}.{}", version.0, version.1)
}

#[cfg(any(not(target_os = "android"), test))]
fn minimum_cuda_for_compute_capability(capability: (u16, u16)) -> (u16, u16) {
    if capability.0 >= 10 {
        BLACKWELL_MINIMUM_CUDA
    } else {
        (0, 0)
    }
}

fn installed_llama_backend_matches(
    layout: &RuntimeLayout,
    requested: RuntimeBackend,
    cuda_version: Option<&str>,
) -> bool {
    // The CPU package's library names are also present in GPU distributions.
    // A different distribution must not be relabeled as a verified CPU install.
    match NativeRuntimeSelection::load(layout) {
        Ok(Some(marker)) => {
            let backend_ok = marker
                .llama_cpp_backend
                .map_or(requested != RuntimeBackend::Cpu, |backend| {
                    backend == requested
                });
            let cuda_ok = cuda_version.is_none_or(|expected| {
                marker
                    .cuda_version
                    .as_deref()
                    .map_or(true, |installed| installed == expected)
            });
            backend_ok && cuda_ok
        }
        Ok(None) => requested != RuntimeBackend::Cpu,
        Err(_) => false,
    }
}

fn validate_runtime_files(
    directory: &Path,
    executable: &str,
    required_files: &[String],
    required_file_prefixes: &[String],
) -> Result<(), String> {
    let executable_path = directory.join(executable);
    if !executable_path.is_file() {
        return Err(format!(
            "runtime executable is missing: {}",
            executable_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if executable_path
            .metadata()
            .map_err(|error| error.to_string())?
            .permissions()
            .mode()
            & 0o111
            == 0
        {
            return Err(format!(
                "runtime executable is not executable: {}",
                executable_path.display()
            ));
        }
    }
    for required in required_files {
        if !directory.join(required).is_file() {
            return Err(format!("runtime is missing required file: {required}"));
        }
    }
    for prefix in required_file_prefixes {
        if !directory_contains_file_prefix(directory, prefix)? {
            return Err(format!(
                "runtime is missing a required file with prefix: {prefix}"
            ));
        }
    }
    Ok(())
}

fn directory_contains_file_prefix(directory: &Path, prefix: &str) -> Result<bool, String> {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("Cannot inspect {}: {error}", directory.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "Cannot inspect an entry in {}: {error}",
                directory.display()
            )
        })?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(prefix) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod download_lifecycle_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn plan() -> RuntimePlan {
        RuntimePlan {
            llama_cpp: None,
            onnx: None,
            downloads: Vec::new(),
            updating_existing_runtime: false,
            marker_ready: false,
            requirements: RuntimeRequirements::default(),
            model_assets: Vec::new(),
            local_models: LocalModelAvailability::Detecting,
            blocking_error: None,
        }
    }

    fn worker(root: &Path) -> (RuntimeInstaller, crossbeam_channel::Sender<Event>) {
        let (sender, events) = unbounded();
        (
            RuntimeInstaller {
                state: RuntimeInstallState::Downloading {
                    asset: "runtime.zip".into(),
                    downloaded: 40,
                    total: 100,
                },
                events: Some(events),
                selection: Some(plan()),
                cancellation: Some(DownloadCancellation::default()),
                active_project_root: Some(root.to_path_buf()),
                download_progress: Some((40, 100)),
                ..Default::default()
            },
            sender,
        )
    }

    fn finish_worker(installer: &mut RuntimeInstaller) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while installer.is_busy() {
            installer.poll();
            assert!(Instant::now() < deadline, "runtime worker did not stop");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn pause_retains_final_progress_source_and_partial_archive() {
        let root = tempfile::tempdir().unwrap();
        let partial = root.path().join("runtime.zip.part");
        fs::write(&partial, b"retained prefix").unwrap();
        let (mut installer, sender) = worker(root.path());
        installer.use_mirror = true;
        let cancellation = installer.cancellation.clone().unwrap();
        installer.pause().unwrap();
        assert!(installer.is_paused() && installer.is_busy());
        assert!(cancellation.is_cancelled());
        sender
            .send(Event::Downloading {
                asset: "runtime.zip".into(),
                downloaded: 45,
                total: 100,
            })
            .unwrap();
        sender.send(Event::Cancelled).unwrap();
        installer.poll();
        assert!(installer.is_paused() && !installer.is_busy());
        assert!(installer.use_mirror());
        assert_eq!(installer.download_progress(), Some((45, 100)));
        assert_eq!(fs::read(partial).unwrap(), b"retained prefix");
        assert!(installer.selection.is_some());
    }

    #[test]
    fn prepared_marker_does_not_automatically_resume_a_paused_install() {
        let root = tempfile::tempdir().unwrap();
        let (mut installer, sender) = worker(root.path());
        installer.pause().unwrap();
        sender.send(Event::Prepared(Ok(plan()))).unwrap();
        installer.poll();
        assert!(installer.is_paused());
        assert!(matches!(installer.state(), RuntimeInstallState::Ready));
        assert!(installer.events.is_none());
        assert!(installer.cancellation.is_none());
    }

    #[test]
    fn official_failure_pause_resume_and_manual_return_preserve_source_choice() {
        let root = tempfile::tempdir().unwrap();
        // No providers or downloads: resumed workers terminate locally, so
        // this state-machine regression never contacts an external server.
        fs::write(root.path().join("config.json"), "{}").unwrap();
        let (mut installer, sender) = worker(root.path());
        sender.send(Event::SourceFallbackAvailable).unwrap();
        sender
            .send(Event::Finished(Err("official transport failed".into())))
            .unwrap();
        installer.poll();
        assert!(installer.use_mirror());
        assert!(installer.is_busy());
        installer.pause().unwrap();
        finish_worker(&mut installer);
        assert!(installer.is_paused() && installer.use_mirror());
        installer
            .install_recommended(root.path().to_path_buf())
            .unwrap();
        assert!(!installer.is_paused() && installer.use_mirror());
        installer
            .switch_download_source(root.path().to_path_buf(), false)
            .unwrap();
        finish_worker(&mut installer);
        assert!(!installer.use_mirror());
    }

    #[test]
    fn manual_source_selection_wins_over_a_queued_worker_failure() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("config.json"), "{}").unwrap();
        let (mut installer, sender) = worker(root.path());
        installer.use_mirror = true;
        sender.send(Event::SourceFallbackAvailable).unwrap();
        sender
            .send(Event::Finished(Err("previous source failed".into())))
            .unwrap();
        installer
            .switch_download_source(root.path().to_path_buf(), false)
            .unwrap();
        installer.poll();
        assert!(!installer.use_mirror());
        finish_worker(&mut installer);
        assert!(!installer.use_mirror());
    }

    #[test]
    fn local_failure_does_not_change_the_download_source() {
        let root = tempfile::tempdir().unwrap();
        let (mut installer, sender) = worker(root.path());
        sender
            .send(Event::Finished(Err("cannot write destination".into())))
            .unwrap();
        installer.poll();
        assert!(!installer.use_mirror());
        assert!(matches!(installer.state(), RuntimeInstallState::Failed(_)));
        assert!(!installer.is_busy());
    }

    #[test]
    fn updated_archive_receipt_and_legacy_onnx_core_trigger_runtime_update() {
        let root = tempfile::tempdir().unwrap();

        // Both Windows (.dll / tar-bz2) and Linux (.so / zip) treat untracked <= v0.4.8
        // 1.28.0 ONNX directories and mismatched receipts identically.
        for (subdir, asset) in [
            (
                "runtime/onnxruntime/cuda-13",
                ManagedRuntimeAsset {
                    name: "sherpa-onnx-v2.0.1-cuda-13.x-cudnn-9.x-onnxruntime1.28.2-win-x64-cuda.tar.bz2".into(),
                    browser_download_url: "https://example.com/ort-win.tar.bz2".into(),
                    size: 480_541_871,
                    archive_format: LlamaCppArchiveFormat::TarBz2,
                    target: "windows-x86_64".into(),
                    cuda_version: "13".into(),
                    archive_directory: "bin".into(),
                    required_files: vec![
                        "onnxruntime.dll".into(),
                        "onnxruntime_providers_shared.dll".into(),
                        "onnxruntime_providers_cuda.dll".into(),
                    ],
                },
            ),
            (
                "runtime/onnxruntime/cuda-12",
                ManagedRuntimeAsset {
                    name: "onnxruntime-linux-x64-gpu_cuda12-1.28.2-patched.zip".into(),
                    browser_download_url: "https://example.com/ort-linux.zip".into(),
                    size: 423_749_731,
                    archive_format: LlamaCppArchiveFormat::Zip,
                    target: "linux-x86_64".into(),
                    cuda_version: "12".into(),
                    archive_directory: "lib".into(),
                    required_files: vec![
                        "libonnxruntime.so".into(),
                        "libonnxruntime_providers_shared.so".into(),
                        "libonnxruntime_providers_cuda.so".into(),
                    ],
                },
            ),
        ] {
            let provider_dir = root.path().join(subdir);
            fs::create_dir_all(&provider_dir).unwrap();
            for file in &asset.required_files {
                fs::write(provider_dir.join(file), b"legacy-1.28.0").unwrap();
            }

            // Untracked <= v0.4.8 directory (1.28.0 without receipt) must update to 1.28.2.
            assert!(!onnx_provider_is_ready(&provider_dir, &asset));

            // Older receipt also triggers an update.
            record_archive_receipt(&provider_dir, &[("onnx_provider", "legacy-1.28.0.zip", 123)])
                .unwrap();
            assert!(!onnx_provider_is_ready(&provider_dir, &asset));

            // Matching 1.28.2 receipt marks the directory ready.
            record_archive_receipt(
                &provider_dir,
                &[("onnx_provider", &asset.name, asset.size)],
            )
            .unwrap();
            assert!(onnx_provider_is_ready(&provider_dir, &asset));
        }
    }

    #[test]
    fn tar_bz2_declared_file_extraction_extracts_selected_members() {
        let root = tempfile::tempdir().unwrap();
        let archive_path = root.path().join("ort-win.tar.bz2");
        {
            let file = fs::File::create(&archive_path).unwrap();
            let encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            for (entry_path, payload) in [
                ("pkg/bin/onnxruntime.dll", &b"win-ort-core"[..]),
                ("pkg/bin/unused.dll", &b"ignored"[..]),
                ("pkg/lib/onnxruntime.dll", &b"duplicate-lib"[..]),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(payload.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, entry_path, payload)
                    .unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }

        let destination = root.path().join("out");
        fs::create_dir_all(&destination).unwrap();
        extract_declared_files(
            &archive_path,
            LlamaCppArchiveFormat::TarBz2,
            Path::new("pkg/bin"),
            &["onnxruntime.dll".into()],
            &destination,
        )
        .unwrap();

        assert_eq!(
            fs::read(destination.join("onnxruntime.dll")).unwrap(),
            b"win-ort-core"
        );
        assert!(!destination.join("unused.dll").exists());
    }

    #[test]
    fn superseded_cuda_and_staging_directories_are_cleaned_automatically() {
        let root = tempfile::tempdir().unwrap();
        let config = AppConfig::from_json_str(include_str!("../../config.json")).unwrap();
        let layout = config.runtime_layout(root.path());
        fs::create_dir_all(layout.onnx_cpu_runtime_directory()).unwrap();
        fs::write(layout.onnx_cpu_core_library(), b"cpu-core").unwrap();
        fs::create_dir_all(layout.cuda_runtime_directory("12.4")).unwrap();
        fs::create_dir_all(layout.cuda_runtime_directory("12.8")).unwrap();
        fs::create_dir_all(layout.cuda_runtime_directory("13.1")).unwrap();
        fs::create_dir_all(layout.onnx_runtime_directory("12")).unwrap();
        fs::create_dir_all(layout.onnx_runtime_directory("13")).unwrap();
        fs::create_dir_all(layout.cudnn_runtime_directory("12")).unwrap();
        fs::create_dir_all(layout.cudnn_runtime_directory("13")).unwrap();
        fs::create_dir_all(layout.runtime_root().join(".onnxruntime-1.28.0-staging")).unwrap();
        fs::create_dir_all(layout.runtime_root().join(".llama.cpp-b8913-staging")).unwrap();
        fs::create_dir_all(layout.runtime_root().join(".llama.cpp.replaced-99999")).unwrap();

        let target = current_runtime_target();
        let active_onnx_asset = onnx_assets_from_config(&config.model_manager.onnxruntime)
            .unwrap()
            .into_iter()
            .find(|asset| asset.target == target && asset.cuda_version == "12")
            .unwrap();
        let active_cuda_ver = if cfg!(windows) { "12.4" } else { "12.8" };

        let llama = RuntimeSelection {
            assets: vec![ReleaseAsset {
                name: "cudart.zip".into(),
                browser_download_url: "https://example.com/cudart.zip".into(),
                size: 100,
                archive_format: LlamaCppArchiveFormat::Zip,
                archive_directory: String::new(),
                kind: LlamaCppAssetKind::CudaRuntime,
                target,
                cuda_version: Some(active_cuda_ver.into()),
                executable: String::new(),
                required_files: Vec::new(),
                required_file_prefixes: vec!["cudart".into()],
            }],
            backend: RuntimeBackend::Cuda,
            executable: "llama-server".into(),
            vulkan_device: None,
            fallback_reason: None,
            min_build: None,
        };

        // First: when cuda-12 ONNX is an obsolete untracked 1.28.0 folder and ONNX CUDA
        // is inactive, both superseded cuda-13 AND obsolete cuda-12 ONNX are cleaned.
        prune_superseded_managed_runtimes(&layout, root.path(), &config, Some(&llama), None);
        assert!(layout.cuda_runtime_directory(active_cuda_ver).is_dir());
        assert!(!layout.cuda_runtime_directory("13.1").exists());
        assert!(!layout.onnx_runtime_directory("13").exists());
        assert!(!layout.onnx_runtime_directory("12").exists());
        assert!(layout.onnx_cpu_core_library().is_file());
        assert!(!layout.cudnn_runtime_directory("13").exists());
        assert!(layout.cudnn_runtime_directory("12").is_dir());
        assert!(!layout.runtime_root().join(".onnxruntime-1.28.0-staging").exists());
        assert!(!layout.runtime_root().join(".llama.cpp-b8913-staging").exists());
        assert!(!layout.runtime_root().join(".llama.cpp.replaced-99999").exists());

        // Second: when cuda-12 ONNX has a valid 1.28.2 receipt + files, it is preserved
        // even while ONNX CUDA is temporarily inactive.
        let valid_onnx_dir = layout.onnx_runtime_directory("12");
        fs::create_dir_all(&valid_onnx_dir).unwrap();
        for file in &active_onnx_asset.required_files {
            fs::write(valid_onnx_dir.join(file), b"1.28.2").unwrap();
        }
        record_archive_receipt(
            &valid_onnx_dir,
            &[(
                "onnx_provider",
                &active_onnx_asset.name,
                active_onnx_asset.size,
            )],
        )
        .unwrap();
        prune_superseded_managed_runtimes(&layout, root.path(), &config, Some(&llama), None);
        assert!(valid_onnx_dir.is_dir());
    }

    #[test]
    fn legacy_migration_removes_duplicate_dlls_from_mixed_folders() {
        let root = tempfile::tempdir().unwrap();
        let layout = RuntimeLayout::for_project_root(root.path());
        let llama_dir = layout.llama_cpp_directory();
        fs::create_dir_all(&llama_dir).unwrap();
        fs::write(llama_dir.join("cudart64_12.dll"), b"cudart").unwrap();
        let onnx_root = layout.runtime_root().join("onnxruntime");
        fs::create_dir_all(&onnx_root).unwrap();
        fs::write(onnx_root.join("onnxruntime.dll"), b"ort").unwrap();

        migrate_legacy_runtime_layout(&layout);

        assert!(layout.cuda_runtime_directory("12.4").join("cudart64_12.dll").is_file());
        assert!(!llama_dir.join("cudart64_12.dll").exists());
        assert!(layout.onnx_runtime_directory("12").join("onnxruntime.dll").is_file());
        assert!(!onnx_root.join("onnxruntime.dll").exists());
    }

    #[test]
    fn llama_server_readiness_honors_minimum_build_without_forcing_unrelated_redownload() {
        let root = tempfile::tempdir().unwrap();
        let layout = RuntimeLayout::for_project_root(root.path());
        let target = current_runtime_target();
        let cuda_ver = if cfg!(windows) { "12.4" } else { "12.8" };
        let server_exe = if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        };
        let server_lib = if cfg!(windows) {
            "ggml-cuda.dll"
        } else {
            "libggml-cuda.so"
        };
        let cudart_file = if cfg!(windows) {
            "cudart64_12.dll"
        } else {
            "libcudart.so.12"
        };

        let llama_dir = layout.llama_cpp_directory();
        let cuda_dir = layout.cuda_runtime_directory(cuda_ver);
        fs::create_dir_all(&llama_dir).unwrap();
        fs::create_dir_all(&cuda_dir).unwrap();
        fs::write(llama_dir.join(server_exe), b"server").unwrap();
        make_executable(&llama_dir.join(server_exe)).unwrap();
        fs::write(llama_dir.join(server_lib), b"cuda-lib").unwrap();
        fs::write(cuda_dir.join(cudart_file), b"cudart").unwrap();

        let marker = NativeRuntimeSelection {
            schema_version: 1,
            backend: RuntimeBackend::Cuda,
            llama_cpp_backend: Some(RuntimeBackend::Cuda),
            vulkan_device: None,
            onnx_backend: None,
            cuda_version: Some(cuda_ver.into()),
            provider_dir: None,
            onnx_core_library: None,
            cuda_bin_dir: Some(layout.config_path_for(&cuda_dir)),
            cudnn_bin_dir: None,
            preload_libraries: Vec::new(),
            fallback_reason: None,
        };
        persist_native_runtime_selection(&layout, &marker).unwrap();

        let server_asset = ReleaseAsset {
            name: format!("llama-b12887-bin-cuda-{cuda_ver}-x64.zip"),
            browser_download_url: "https://example.com/server.zip".into(),
            size: 12345,
            archive_format: LlamaCppArchiveFormat::Zip,
            archive_directory: String::new(),
            kind: LlamaCppAssetKind::ServerCuda,
            target: target.clone(),
            cuda_version: Some(cuda_ver.into()),
            executable: server_exe.into(),
            required_files: vec![server_lib.into()],
            required_file_prefixes: Vec::new(),
        };
        let cudart_asset = ReleaseAsset {
            name: format!("cudart-llama-b12887-cuda-{cuda_ver}-x64.zip"),
            browser_download_url: "https://example.com/cudart.zip".into(),
            size: 67890,
            archive_format: LlamaCppArchiveFormat::Zip,
            archive_directory: String::new(),
            kind: LlamaCppAssetKind::CudaRuntime,
            target,
            cuda_version: Some(cuda_ver.into()),
            executable: String::new(),
            required_files: Vec::new(),
            required_file_prefixes: vec![if cfg!(windows) {
                "cudart64_".into()
            } else {
                "libcudart.so".into()
            }],
        };

        let make_selection = |min_build| RuntimeSelection {
            assets: vec![server_asset.clone(), cudart_asset.clone()],
            backend: RuntimeBackend::Cuda,
            executable: server_exe.into(),
            vulkan_device: None,
            fallback_reason: None,
            min_build,
        };

        // 1. Legacy untracked install (no archive receipt): ready when min_build is None,
        //    requires upgrade when min_build is Some(11500).
        assert!(llama_server_is_ready(&layout, &make_selection(None)));
        assert!(!llama_server_is_ready(&layout, &make_selection(Some(11500))));

        // 2. Tracked b10333 install: ready when min_build is None (no forced re-download).
        record_archive_receipt(
            &llama_dir,
            &[(
                "server",
                &format!("llama-b10333-bin-cuda-{cuda_ver}-x64.zip"),
                9999,
            )],
        )
        .unwrap();
        let no_min = make_selection(None);
        assert!(llama_server_is_ready(&layout, &no_min));
        assert!(missing_runtime_downloads(root.path(), Some(&no_min), None).is_empty());

        // 3. Same b10333 install when a model requires b11500+: queues ONLY llama-server
        //    b12887 and reuses existing CUDA runtime directory without re-downloading cudart.
        let need_11500 = make_selection(Some(11500));
        assert!(!llama_server_is_ready(&layout, &need_11500));
        let downloads = missing_runtime_downloads(root.path(), Some(&need_11500), None);
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0].archive_name, server_asset.name);
        assert!(downloads[0].label.contains("b12887"));
        assert!(planned_downloads_update_existing_runtime(
            &layout,
            Some(&need_11500),
            None,
            &downloads,
        ));
        let fresh_root = tempfile::tempdir().unwrap();
        let fresh_layout = RuntimeLayout::for_project_root(fresh_root.path());
        assert!(!planned_downloads_update_existing_runtime(
            &fresh_layout,
            Some(&need_11500),
            None,
            &downloads,
        ));

        // 4. After upgrading receipt to b12887, readiness succeeds for min_build Some(11500).
        record_archive_receipt(
            &llama_dir,
            &[("server", &server_asset.name, server_asset.size)],
        )
        .unwrap();
        assert!(llama_server_is_ready(&layout, &need_11500));
        assert!(missing_runtime_downloads(root.path(), Some(&need_11500), None).is_empty());
    }

    #[test]
    fn select_cuda_assets_preserves_compatible_install_and_upgrades_on_min_build() {
        let target = current_runtime_target();
        let make_pair = |build: u32, cuda_ver: &str| -> [ReleaseAsset; 2] {
            [
                ReleaseAsset {
                    name: format!("llama-b{build}-bin-cuda-{cuda_ver}-x64.zip"),
                    browser_download_url: format!("https://example.com/llama-b{build}-{cuda_ver}.zip"),
                    size: 1000,
                    archive_format: LlamaCppArchiveFormat::Zip,
                    archive_directory: String::new(),
                    kind: LlamaCppAssetKind::ServerCuda,
                    target: target.clone(),
                    cuda_version: Some(cuda_ver.into()),
                    executable: "llama-server".into(),
                    required_files: vec!["ggml-cuda.so".into()],
                    required_file_prefixes: Vec::new(),
                },
                ReleaseAsset {
                    name: format!("cudart-llama-b{build}-cuda-{cuda_ver}-x64.zip"),
                    browser_download_url: format!("https://example.com/cudart-{cuda_ver}.zip"),
                    size: 2000,
                    archive_format: LlamaCppArchiveFormat::Zip,
                    archive_directory: String::new(),
                    kind: LlamaCppAssetKind::CudaRuntime,
                    target: target.clone(),
                    cuda_version: Some(cuda_ver.into()),
                    executable: String::new(),
                    required_files: Vec::new(),
                    required_file_prefixes: vec!["cudart".into()],
                },
            ]
        };
        let assets: Vec<ReleaseAsset> = [
            make_pair(12887, "12.4"),
            make_pair(8913, "13.1"),
            make_pair(10333, "13.3"),
            make_pair(12000, "13.4"),
            make_pair(12887, "13.5"),
        ]
        .into_iter()
        .flatten()
        .collect();

        let rtx_4090_driver_13_5 = NvidiaCuda {
            gpu: "NVIDIA GeForce RTX 4090".into(),
            driver_cuda: "13.5".into(),
            compute_capability: (8, 9),
            memory_bytes: 24 * 1024 * 1024 * 1024,
        };
        let rtx_4090_driver_13_3 = NvidiaCuda {
            driver_cuda: "13.3".into(),
            ..rtx_4090_driver_13_5.clone()
        };
        let rtx_5070_driver_13_3 = NvidiaCuda {
            gpu: "NVIDIA GeForce RTX 5070 Ti".into(),
            driver_cuda: "13.3".into(),
            compute_capability: (12, 0),
            memory_bytes: 16 * 1024 * 1024 * 1024,
        };
        let rtx_5070_driver_13_4 = NvidiaCuda {
            driver_cuda: "13.4".into(),
            ..rtx_5070_driver_13_3.clone()
        };

        // 1. Existing user on CUDA 13.3 with driver 13.5 and no min_build preserves 13.3.
        let preserved = select_cuda_assets(
            &assets,
            Some(&rtx_4090_driver_13_5),
            None,
            Some("13.3"),
        )
        .unwrap();
        assert_eq!(preserved.assets[0].cuda_version.as_deref(), Some("13.3"));

        // 2. Same user switches to a model requiring b11500+: upgrades to CUDA 13.5 (b12887).
        let upgraded = select_cuda_assets(
            &assets,
            Some(&rtx_4090_driver_13_5),
            Some(11500),
            Some("13.3"),
        )
        .unwrap();
        assert_eq!(upgraded.assets[0].cuda_version.as_deref(), Some("13.5"));
        assert_eq!(parse_llama_cpp_build(&upgraded.assets[0].name), Some(12887));

        // 3. Non-Blackwell GPU on driver 13.3 requiring b11500+ picks CUDA 12.4 (b12887).
        let fallback_12_4 = select_cuda_assets(
            &assets,
            Some(&rtx_4090_driver_13_3),
            Some(11500),
            Some("13.3"),
        )
        .unwrap();
        assert_eq!(fallback_12_4.assets[0].cuda_version.as_deref(), Some("12.4"));
        assert_eq!(
            parse_llama_cpp_build(&fallback_12_4.assets[0].name),
            Some(12887)
        );

        // 4. Fresh install on non-Blackwell GPU with driver 13.3 prefers newer build 12.4 (b12887).
        let fresh_4090 =
            select_cuda_assets(&assets, Some(&rtx_4090_driver_13_3), None, None).unwrap();
        assert_eq!(fresh_4090.assets[0].cuda_version.as_deref(), Some("12.4"));

        // 5. Blackwell GPU on driver 13.3 works with min_build=None (13.3 b10333),
        //    but reports CUDA 13.4 requirement when min_build=Some(11500).
        let blackwell_old =
            select_cuda_assets(&assets, Some(&rtx_5070_driver_13_3), None, None).unwrap();
        assert_eq!(blackwell_old.assets[0].cuda_version.as_deref(), Some("13.3"));
        let blackwell_err =
            select_cuda_assets(&assets, Some(&rtx_5070_driver_13_3), Some(11500), None)
                .unwrap_err();
        assert!(blackwell_err.contains("CUDA 13.4"), "{blackwell_err}");
        assert!(blackwell_err.contains("b11500+"), "{blackwell_err}");

        // 6. Blackwell GPU on driver 13.4 satisfies min_build=Some(11500) via CUDA 13.4 (b12000).
        let blackwell_13_4 =
            select_cuda_assets(&assets, Some(&rtx_5070_driver_13_4), Some(11500), None).unwrap();
        assert_eq!(
            blackwell_13_4.assets[0].cuda_version.as_deref(),
            Some("13.4")
        );
        assert_eq!(
            parse_llama_cpp_build(&blackwell_13_4.assets[0].name),
            Some(12000)
        );

        // 7. End-to-end installed_reusable_llama_cuda_version check on disk.
        let root = tempfile::tempdir().unwrap();
        let layout = RuntimeLayout::for_project_root(root.path());
        let llama_dir = layout.llama_cpp_directory();
        let cuda_13_3_dir = layout.cuda_runtime_directory("13.3");
        fs::create_dir_all(&llama_dir).unwrap();
        fs::create_dir_all(&cuda_13_3_dir).unwrap();
        fs::write(llama_dir.join("llama-server"), b"server").unwrap();
        make_executable(&llama_dir.join("llama-server")).unwrap();
        fs::write(llama_dir.join("ggml-cuda.so"), b"lib").unwrap();
        fs::write(cuda_13_3_dir.join("cudart64_13.dll"), b"cudart").unwrap();
        record_archive_receipt(
            &llama_dir,
            &[("server", "llama-b10333-bin-cuda-13.3-x64.zip", 1000)],
        )
        .unwrap();
        persist_native_runtime_selection(
            &layout,
            &NativeRuntimeSelection {
                schema_version: 1,
                backend: RuntimeBackend::Cuda,
                llama_cpp_backend: Some(RuntimeBackend::Cuda),
                vulkan_device: None,
                onnx_backend: None,
                cuda_version: Some("13.3".into()),
                provider_dir: None,
                onnx_core_library: None,
                cuda_bin_dir: Some(layout.config_path_for(&cuda_13_3_dir)),
                cudnn_bin_dir: None,
                preload_libraries: Vec::new(),
                fallback_reason: None,
            },
        )
        .unwrap();
        assert_eq!(
            installed_reusable_llama_cuda_version(
                &layout,
                &assets,
                Some(&rtx_4090_driver_13_5),
                None,
            )
            .as_deref(),
            Some("13.3")
        );
        assert_eq!(
            installed_reusable_llama_cuda_version(
                &layout,
                &assets,
                Some(&rtx_4090_driver_13_5),
                Some(11500),
            ),
            None
        );
    }

    #[test]
    fn local_model_availability_keeps_detected_gpu_while_downloading_or_extracting() {
        let mut plan = plan();
        plan.local_models = LocalModelAvailability::Available {
            gpu: "NVIDIA GeForce RTX 5070 Ti".into(),
            memory_bytes: 16 * 1024 * 1024 * 1024,
            cuda_memory_bytes: 16 * 1024 * 1024 * 1024,
            cpu_memory_bytes: 32 * 1024 * 1024 * 1024,
            all_gpus: Vec::new(),
        };
        let mut installer = RuntimeInstaller {
            state: RuntimeInstallState::Downloading {
                asset: "runtime.zip".into(),
                downloaded: 73,
                total: 100,
            },
            selection: Some(plan.clone()),
            ..Default::default()
        };
        assert_eq!(installer.local_model_availability(), plan.local_models);

        installer.state = RuntimeInstallState::Extracting;
        assert_eq!(installer.local_model_availability(), plan.local_models);

        installer.state = RuntimeInstallState::Detecting;
        assert_eq!(
            installer.local_model_availability(),
            LocalModelAvailability::Detecting
        );
    }

    #[test]
    fn offline_dual_runtime_auto_activates_cuda_or_vulkan_by_gpu() {
        let target = current_runtime_target();
        let cuda_server = ReleaseAsset {
            name: "llama-b12887-bin-win-cuda-13.5-x64.zip".into(),
            browser_download_url: "https://example.com/llama-cuda-13.5.zip".into(),
            size: 1000,
            archive_format: LlamaCppArchiveFormat::Zip,
            archive_directory: String::new(),
            kind: LlamaCppAssetKind::ServerCuda,
            target: target.clone(),
            cuda_version: Some("13.5".into()),
            executable: "llama-server.exe".into(),
            required_files: vec!["ggml.dll".into(), "ggml-cuda.dll".into()],
            required_file_prefixes: Vec::new(),
        };
        let cudart = ReleaseAsset {
            name: "cudart-llama-bin-win-cuda-13.5-x64.zip".into(),
            browser_download_url: "https://example.com/cudart-13.5.zip".into(),
            size: 2000,
            archive_format: LlamaCppArchiveFormat::Zip,
            archive_directory: String::new(),
            kind: LlamaCppAssetKind::CudaRuntime,
            target: target.clone(),
            cuda_version: Some("13.5".into()),
            executable: String::new(),
            required_files: Vec::new(),
            required_file_prefixes: vec!["cudart64_".into()],
        };
        let vulkan_server = ReleaseAsset {
            name: "llama-b12887-bin-win-vulkan-x64.zip".into(),
            browser_download_url: "https://example.com/llama-vulkan.zip".into(),
            size: 900,
            archive_format: LlamaCppArchiveFormat::Zip,
            archive_directory: String::new(),
            kind: LlamaCppAssetKind::ServerVulkan,
            target,
            cuda_version: None,
            executable: "llama-server.exe".into(),
            required_files: vec!["ggml.dll".into(), "ggml-vulkan.dll".into()],
            required_file_prefixes: Vec::new(),
        };
        let assets = vec![cuda_server.clone(), cudart.clone(), vulkan_server.clone()];

        let stage_bundle = |root: &Path| {
            let layout = RuntimeLayout::for_project_root(root);
            let offline_cuda = layout.runtime_root().join(OFFLINE_RUNTIMES_DIR).join("cuda-13.5");
            let offline_vulkan = layout.runtime_root().join(OFFLINE_RUNTIMES_DIR).join("vulkan");
            let cuda_dir = layout.cuda_runtime_directory("13.5");
            fs::create_dir_all(&offline_cuda).unwrap();
            fs::create_dir_all(&offline_vulkan).unwrap();
            fs::create_dir_all(&cuda_dir).unwrap();
            fs::write(offline_cuda.join("llama-server.exe"), b"cuda").unwrap();
            make_executable(&offline_cuda.join("llama-server.exe")).unwrap();
            fs::write(offline_cuda.join("ggml.dll"), b"dll").unwrap();
            fs::write(offline_cuda.join("ggml-cuda.dll"), b"dll").unwrap();
            record_archive_receipt(&offline_cuda, &[("server", &cuda_server.name, cuda_server.size)]).unwrap();
            fs::write(cuda_dir.join("cudart64_13.dll"), b"dll").unwrap();
            fs::write(offline_vulkan.join("llama-server.exe"), b"vulkan").unwrap();
            make_executable(&offline_vulkan.join("llama-server.exe")).unwrap();
            fs::write(offline_vulkan.join("ggml.dll"), b"dll").unwrap();
            fs::write(offline_vulkan.join("ggml-vulkan.dll"), b"dll").unwrap();
            record_archive_receipt(&offline_vulkan, &[("server", &vulkan_server.name, vulkan_server.size)]).unwrap();
            layout
        };

        // 1. NVIDIA RTX 5070 Ti with driver 13.5 activates bundled CUDA 13.5 with 0 downloads.
        let root_nv = tempfile::tempdir().unwrap();
        let layout_nv = stage_bundle(root_nv.path());
        let rtx_5070 = NvidiaCuda {
            gpu: "NVIDIA GeForce RTX 5070 Ti".into(),
            driver_cuda: "13.5".into(),
            compute_capability: (12, 0),
            memory_bytes: 16 * 1024 * 1024 * 1024,
        };
        let override_nv = try_activate_bundled_offline_llama_runtime(
            &layout_nv,
            &assets,
            Some(&rtx_5070),
            None,
            Some(3),
            false,
            Some(12000),
        );
        assert!(override_nv.is_none());
        assert_eq!(
            installed_reusable_llama_cuda_version(&layout_nv, &assets, Some(&rtx_5070), Some(12000))
                .as_deref(),
            Some("13.5")
        );
        let sel_nv = select_llama_assets(&assets, Some(&rtx_5070), None, false, Some(12000), Some("13.5")).unwrap();
        assert_eq!(sel_nv.backend, RuntimeBackend::Cuda);
        assert!(missing_runtime_downloads(root_nv.path(), Some(&sel_nv), None).is_empty());

        // 2. NVIDIA GPU with older driver (12.4) falls back to bundled Vulkan with 0 downloads.
        let root_old_nv = tempfile::tempdir().unwrap();
        let layout_old_nv = stage_bundle(root_old_nv.path());
        let rtx_3060_old = NvidiaCuda {
            gpu: "NVIDIA GeForce RTX 3060".into(),
            driver_cuda: "12.4".into(),
            compute_capability: (8, 6),
            memory_bytes: 12 * 1024 * 1024 * 1024,
        };
        let override_old_nv = try_activate_bundled_offline_llama_runtime(
            &layout_old_nv,
            &assets,
            Some(&rtx_3060_old),
            None,
            Some(3),
            false,
            Some(12000),
        )
        .expect("older NVIDIA driver should fall back to bundled Vulkan");
        assert_eq!(override_old_nv.backend, RuntimeBackend::Vulkan);
        assert_eq!(override_old_nv.vulkan_device, Some(3));
        assert!(missing_runtime_downloads(root_old_nv.path(), Some(&override_old_nv), None).is_empty());
        let mut marker = NativeRuntimeSelection::load(&layout_old_nv).unwrap().unwrap();
        assert_eq!(marker.vulkan_device, Some(3));
        // Repair a previously activated Vulkan runtime whose marker lacks the
        // physical adapter index, while reusing its existing files.
        marker.vulkan_device = None;
        persist_native_runtime_selection(&layout_old_nv, &marker).unwrap();
        let repaired = try_activate_bundled_offline_llama_runtime(
            &layout_old_nv,
            &assets,
            Some(&rtx_3060_old),
            None,
            Some(3),
            false,
            Some(12000),
        )
        .unwrap();
        let marker = NativeRuntimeSelection::load(&layout_old_nv).unwrap().unwrap();
        let launch = layout_old_nv
            .resolve_native_runtime_selection(&marker)
            .llama_launch_options(false)
            .unwrap();
        assert_eq!(repaired.vulkan_device, Some(3));
        assert_eq!(
            launch.environment,
            vec![("GGML_VK_VISIBLE_DEVICES".into(), "3".into())]
        );

        // 3. AMD GPU activates bundled Vulkan with 0 downloads.
        let root_amd = tempfile::tempdir().unwrap();
        let layout_amd = stage_bundle(root_amd.path());
        let rx_7800 = VulkanGpu {
            index: 0,
            gpu: "AMD Radeon RX 7800 XT".into(),
            memory_bytes: 16 * 1024 * 1024 * 1024,
        };
        let override_amd = try_activate_bundled_offline_llama_runtime(
            &layout_amd,
            &assets,
            None,
            Some(&rx_7800),
            None,
            false,
            Some(12000),
        );
        assert!(override_amd.is_none());
        let sel_amd = select_llama_assets(&assets, None, Some(&rx_7800), false, Some(12000), None).unwrap();
        assert_eq!(sel_amd.backend, RuntimeBackend::Vulkan);
        assert!(missing_runtime_downloads(root_amd.path(), Some(&sel_amd), None).is_empty());
    }
}
