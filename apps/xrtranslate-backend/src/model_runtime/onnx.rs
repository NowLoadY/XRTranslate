//! Consumption of the managed ONNX Runtime selected by the desktop host.
//!
//! Installation and GPU detection stay outside the backend. This module reads
//! the declarative selection marker, initializes one process-wide ORT core and
//! reports provider-neutral diagnostics.

use std::path::Path;

use tracing::info;
use xrtranslate_config::{AppConfig, NativeRuntimeBackend, NativeRuntimeSelection, RuntimeLayout};
use xrtranslate_inference::{
    OnnxExecutionDevice, initialize_onnx_runtime, preload_onnx_cuda_libraries,
};

#[derive(Clone, Debug, Default)]
pub(crate) struct OnnxRuntimeDiagnostic {
    pub(crate) backend: Option<String>,
    pub(crate) cuda_version: Option<String>,
}

pub(crate) fn initialize_managed_onnx_runtime(
    project_root: &Path,
    config: &AppConfig,
) -> Result<(), String> {
    let layout = config.runtime_layout(project_root);
    let runtime = NativeRuntimeSelection::load(&layout)?
        .map(|selection| layout.resolve_native_runtime_selection(&selection));

    let requirements = config.runtime_requirements();
    if requirements.onnx_cuda {
        let resolved = runtime
            .filter(|runtime| runtime.onnx_backend == Some(NativeRuntimeBackend::Cuda))
            .ok_or(
                "Managed ONNX models require a verified CUDA runtime marker; CPU fallback is disabled.",
            )?;
        let core = resolved.onnx_core_library.clone().or_else(|| {
            resolved
                .provider_dir
                .as_ref()
                .map(|directory| directory.join(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY))
        });
        let core = core
            .as_ref()
            .ok_or("CUDA runtime marker contains no ONNX core library")?;
        preload_onnx_cuda_libraries(&resolved.preload_libraries)
            .map_err(|error| error.to_string())?;
        initialize_onnx_runtime(core).map_err(|error| error.to_string())?;
        info!(
            cuda = resolved.cuda_version.as_deref().unwrap_or("unknown"),
            libraries = resolved.preload_libraries.len(),
            "managed ONNX CUDA runtime initialized"
        );
        return Ok(());
    }

    let cpu_core = runtime
        .and_then(|runtime| runtime.onnx_core_library)
        .filter(|path| path.is_file())
        .unwrap_or_else(|| layout.onnx_cpu_core_library());
    initialize_onnx_runtime(&cpu_core).map_err(|error| error.to_string())?;
    info!(core = %cpu_core.display(), "managed ONNX CPU runtime initialized");
    Ok(())
}

pub(crate) fn runtime_diagnostic(
    project_root: &Path,
    config: &AppConfig,
    device: OnnxExecutionDevice,
) -> OnnxRuntimeDiagnostic {
    let backend = match device {
        OnnxExecutionDevice::Cuda => "cuda",
        OnnxExecutionDevice::Cpu => "cpu",
        OnnxExecutionDevice::Auto => "auto",
    };
    let cuda_version = (device == OnnxExecutionDevice::Cuda)
        .then(|| {
            NativeRuntimeSelection::load(&config.runtime_layout(project_root))
                .ok()
                .flatten()?
                .cuda_version
        })
        .flatten();
    OnnxRuntimeDiagnostic {
        backend: Some(backend.into()),
        cuda_version,
    }
}
