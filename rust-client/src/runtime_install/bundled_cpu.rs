//! Local verification and recovery of the standalone CPU ONNX core.
//!
//! Windows and Linux follow the same contract: a local CPU core is ready when
//! it matches either the release-packaged core, the configured CPU fallback
//! archive, or a verified standalone-capable core from an installed GPU
//! provider archive. Provider selection remains independent.

use std::{fs, io::Write, path::Path, sync::LazyLock};

use xrtranslate_config::{AppConfig, ManagedRuntimeArchive, RuntimeLayout};

use super::{ManagedRuntimeAsset, OnnxRuntimeSelection, RuntimeBackend, RuntimeDownload};

struct RecoveryCatalog {
    cpu_archives: Vec<ManagedRuntimeArchive>,
    providers: Vec<ManagedRuntimeAsset>,
}

static SUPPORTED: LazyLock<Option<RecoveryCatalog>> = LazyLock::new(|| {
    let config = AppConfig::from_json_str(include_str!("../../../config.json")).ok()?;
    let runtime = &config.model_manager.onnxruntime;
    Some(RecoveryCatalog {
        cpu_archives: runtime.resolved_cpu_downloads(),
        providers: super::onnx_assets_from_config(runtime).ok()?,
    })
});

const fn packaged_cpu_core_bytes() -> u64 {
    if cfg!(windows) {
        RuntimeLayout::ONNX_CPU_CORE_WIN_BYTES
    } else {
        RuntimeLayout::ONNX_CPU_CORE_LINUX_BYTES
    }
}

const fn downloaded_cpu_core_bytes() -> u64 {
    if cfg!(windows) {
        RuntimeLayout::ONNX_CPU_DOWNLOAD_WIN_BYTES
    } else {
        RuntimeLayout::ONNX_CPU_DOWNLOAD_LINUX_BYTES
    }
}

fn expected_provider_core_bytes(archive_name: &str) -> Option<u64> {
    match archive_name {
        "sherpa-onnx-v2.0.1-cuda-12.x-cudnn-9.x-onnxruntime1.28.2-win-x64-cuda.tar.bz2" => {
            Some(RuntimeLayout::ONNX_CUDA12_CORE_WIN_BYTES)
        }
        "sherpa-onnx-v2.0.1-cuda-13.x-cudnn-9.x-onnxruntime1.28.2-win-x64-cuda.tar.bz2" => {
            Some(RuntimeLayout::ONNX_CUDA13_CORE_WIN_BYTES)
        }
        "onnxruntime-linux-x64-gpu_cuda12-1.28.2-patched.zip" => {
            Some(RuntimeLayout::ONNX_CUDA12_CORE_LINUX_BYTES)
        }
        _ => None,
    }
}

pub(super) fn supports_configured_cpu_archive(config: &AppConfig) -> bool {
    let target = super::current_runtime_target();
    let Some(supported) = SUPPORTED.as_ref() else {
        return false;
    };
    let Some(expected) = supported
        .cpu_archives
        .iter()
        .find(|archive| archive.target == target)
    else {
        return false;
    };
    config
        .model_manager
        .onnxruntime
        .resolved_cpu_downloads()
        .iter()
        .find(|archive| archive.target.trim() == target)
        == Some(expected)
}

pub(super) fn expected_downloaded_cpu_core_bytes(config: &AppConfig) -> Option<u64> {
    supports_configured_cpu_archive(config).then_some(downloaded_cpu_core_bytes())
}

pub(super) fn cpu_core_is_ready(layout: &RuntimeLayout, config: &AppConfig) -> bool {
    let path = layout.onnx_cpu_core_library();
    let Ok(metadata) = fs::metadata(&path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    if !supports_configured_cpu_archive(config) {
        return true;
    }
    let len = metadata.len();
    if len == packaged_cpu_core_bytes() || len == downloaded_cpu_core_bytes() {
        return true;
    }
    let target = super::current_runtime_target();
    SUPPORTED.as_ref().is_some_and(|catalog| {
        catalog
            .providers
            .iter()
            .filter(|provider| provider.target == target)
            .filter_map(|provider| expected_provider_core_bytes(&provider.name))
            .any(|expected| expected == len)
    })
}

pub(super) fn restore_cpu_core(layout: &RuntimeLayout, config: &AppConfig) -> Result<bool, String> {
    if cpu_core_is_ready(layout, config) {
        return Ok(true);
    }
    if !supports_configured_cpu_archive(config) {
        return Ok(false);
    }
    let target = super::current_runtime_target();
    let destination = layout
        .onnx_cpu_runtime_directory()
        .join(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY);
    for archive in &config.model_manager.onnxruntime.downloads {
        if archive.target != target
            || archive.cuda_version.is_empty()
            || !archive
                .required_files
                .iter()
                .any(|file| file == RuntimeLayout::ONNX_CUDA_CORE_LIBRARY)
        {
            continue;
        }
        let Some(expected_bytes) = expected_provider_core_bytes(&archive.name) else {
            continue;
        };
        let source = layout
            .onnx_runtime_directory(&archive.cuda_version)
            .join(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY);
        if !fs::metadata(&source)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == expected_bytes)
        {
            continue;
        }
        let bytes = fs::read(&source).map_err(|error| {
            format!(
                "Cannot inspect local ONNX core {}: {error}",
                source.display()
            )
        })?;
        if bytes.len() as u64 != expected_bytes {
            continue;
        }
        if destination.is_file() {
            fs::remove_file(&destination)
                .map_err(|error| format!("Cannot remove incomplete CPU ONNX core: {error}"))?;
        }
        publish_missing_core(&destination, &bytes)?;
        log::info!("Restored CPU ONNX core from {}", source.display());
        return Ok(true);
    }
    Ok(false)
}

fn publish_missing_core(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    let directory = destination
        .parent()
        .ok_or("CPU ONNX core has no parent directory")?;
    fs::create_dir_all(directory)
        .map_err(|error| format!("Cannot create {}: {error}", directory.display()))?;
    let staging = directory.join(format!(".onnx-core-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match super::publish_file_if_absent(&staging, destination) {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists && destination.is_file() =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    })();
    let _ = fs::remove_file(&staging);
    result.map_err(|error| {
        format!(
            "Cannot restore CPU ONNX core {}: {error}",
            destination.display()
        )
    })
}

/// Defer the CPU copy only when this plan will actually install a known
/// verified GPU provider archive whose standalone core can satisfy CPU sessions.
pub(super) fn provider_download_supplies_cpu_core(
    config: &AppConfig,
    onnx: Option<&OnnxRuntimeSelection>,
    downloads: &[RuntimeDownload],
) -> bool {
    if !supports_configured_cpu_archive(config) {
        return false;
    }
    let Some(selection) = onnx.filter(|selection| selection.backend == RuntimeBackend::Cuda) else {
        return false;
    };
    let Some(provider) = &selection.provider else {
        return false;
    };
    expected_provider_core_bytes(&provider.name).is_some()
        && SUPPORTED
            .as_ref()
            .is_some_and(|catalog| catalog.providers.iter().any(|item| item == provider))
        && downloads
            .iter()
            .any(|download| download.archive_name == provider.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_gpu_core_restores_cpu_core_uniformly_across_platforms() {
        let root = tempfile::tempdir().unwrap();
        let config = AppConfig::from_json_str(include_str!("../../../config.json")).unwrap();
        let layout = config.runtime_layout(root.path());
        let target = super::super::current_runtime_target();
        let archive = config
            .model_manager
            .onnxruntime
            .downloads
            .iter()
            .find(|archive| archive.target == target)
            .unwrap();
        let expected_bytes = expected_provider_core_bytes(&archive.name).unwrap();
        let source = layout
            .onnx_runtime_directory(&archive.cuda_version)
            .join(RuntimeLayout::ONNX_CUDA_CORE_LIBRARY);
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        let file = fs::File::create(&source).unwrap();
        file.set_len(expected_bytes).unwrap();

        assert!(restore_cpu_core(&layout, &config).unwrap());
        assert!(cpu_core_is_ready(&layout, &config));
        assert!(
            !super::super::missing_base_bundled_downloads(root.path(), &config, false)
                .iter()
                .any(|download| download.label == "ONNX Runtime (CPU)")
        );
    }
}
