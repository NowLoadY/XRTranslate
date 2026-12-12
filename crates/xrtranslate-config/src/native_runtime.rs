use std::{ffi::OsString, fs, io, path::Path};

use crate::{
    NativeRuntimeBackend, NativeRuntimeSelection, ResolvedNativeRuntimeSelection, RuntimeLayout,
};

impl NativeRuntimeSelection {
    /// Read the activation marker written by the installer.
    pub fn load(layout: &RuntimeLayout) -> Result<Option<Self>, String> {
        let path = layout.native_runtime_selection_file();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "Cannot read native runtime marker {}: {error}",
                    path.display()
                ));
            }
        };
        let selection: Self = serde_json::from_slice(&bytes).map_err(|error| {
            format!("Invalid native runtime marker {}: {error}", path.display())
        })?;
        if selection.schema_version != 1 {
            return Err(format!(
                "Unsupported native runtime marker schema {} in {}",
                selection.schema_version,
                path.display()
            ));
        }
        Ok(Some(selection))
    }
}

/// Acceleration settings for a llama.cpp process using the activated runtime.
#[derive(Default)]
pub struct LlamaLaunchOptions {
    pub cpu_only: bool,
    pub arguments: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
}

impl ResolvedNativeRuntimeSelection {
    pub fn llama_launch_options(&self, has_mmproj: bool) -> Result<LlamaLaunchOptions, String> {
        let mut options = LlamaLaunchOptions::default();
        match self.llama_cpp_backend {
            Some(NativeRuntimeBackend::Cpu) => {
                options.cpu_only = true;
                options.arguments.extend(["--device".into(), "none".into()]);
                if has_mmproj {
                    options.arguments.push("--no-mmproj-offload".into());
                }
            }
            Some(NativeRuntimeBackend::Vulkan) => {
                let device = self.vulkan_device.ok_or(
                    "Managed Vulkan runtime has no selected GPU; run hardware detection again.",
                )?;
                options
                    .environment
                    .push(("GGML_VK_VISIBLE_DEVICES".into(), device.to_string().into()));
                options
                    .arguments
                    .extend(["--device".into(), "Vulkan0".into()]);
            }
            Some(NativeRuntimeBackend::Cuda) | None => {
                if let Some(directory) = &self.cuda_bin_dir {
                    options
                        .environment
                        .push(cuda_library_search_path(directory)?);
                }
            }
        }
        Ok(options)
    }
}

fn cuda_library_search_path(directory: &Path) -> Result<(OsString, OsString), String> {
    #[cfg(windows)]
    const VARIABLE: &str = "PATH";
    #[cfg(not(windows))]
    const VARIABLE: &str = "LD_LIBRARY_PATH";

    let mut paths = vec![directory.to_path_buf()];
    if let Some(existing) = std::env::var_os(VARIABLE) {
        paths.extend(std::env::split_paths(&existing));
    }
    let value = std::env::join_paths(paths)
        .map_err(|error| format!("Cannot build managed CUDA {VARIABLE}: {error}"))?;
    Ok((VARIABLE.into(), value))
}
