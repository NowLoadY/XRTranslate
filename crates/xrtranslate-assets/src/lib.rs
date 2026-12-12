//! Local and remote model manifests, installation, and preflight checks.
//!
//! Backend startup remains read-only. Explicit installers may download the
//! immutable assets declared by the catalog.

#![forbid(unsafe_code)]

/// Conservative application baseline for models without a catalogue-specific default.
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: u32 = 8_192;

mod bundled;
mod catalog;
pub mod distribution;
mod import;
pub use import::identify_model_package;
mod install;
mod package;
pub use package::{ModelPackage, PackageArchive, PackageFile};
pub mod language;
mod preflight;
pub mod remote;
mod resolve;
pub mod voices;

pub use bundled::ensure_bundled_gtcrn;
pub use catalog::{
    AUDIO8_TTS_ONNX_FP16, AsrDelivery, AsrLanguageScore, AsrPromptStyle, BARK3_INT8_ONNX,
    CONFUCIUS4_R2T2_Q8_GGUF, CPU_MODEL_HARDWARE, DEFAULT_GGUF_MANIFEST, GTCRN_ONNX,
    HAIDASS_TRANSLATE_143M_Q8_GGUF, HUNYUAN_MT_7B_GGUF, HUNYUAN_MT_GGUF, HUNYUAN_MT_Q2K_GGUF,
    HY_MT3_1_8B_GGUF, HY_MT3_7B_GGUF, MANAGED_LOCAL_MODEL_HARDWARE,
    MANAGED_LOCAL_MODEL_MINIMUM_VRAM_BYTES, MANAGED_SMALL_MODEL_HARDWARE,
    MANAGED_SMALL_MODEL_MINIMUM_VRAM_BYTES, MODEL_ASSET_CATALOG, ModelAccelerator,
    ModelArchiveEntry, ModelArchiveSource, ModelAssetId, ModelAssetManifest, ModelAudioOutput,
    ModelAudioSampleFormat, ModelBenchmark, ModelCapability, ModelFileRole, ModelFileSource,
    ModelHardwareRequirements, ModelLevel, ModelRuntime, ModelSource, ModelVoicePreset,
    OPENVOICE_V2_ONNX_FP16, OPENVOICE_V2_ZH_ONNX_FP16, OPENVOICE_V3_ONNX_FP16,
    PADDLE_OCR_VL_16_GGUF, PADDLE_OCR_VL_18_GGUF, PLAMO_3_TRANSLATE_2B_GGUF,
    PLAMO_3_TRANSLATE_8B_GGUF,
    PP_OCRV6_SMALL_ONNX, QWEN3_ASR_06B_Q8_GGUF, QWEN3_ASR_GGUF, RequiredModelFile,
    SENSEVOICE_SMALL_INT8_ONNX, SherpaOfflineModel, TranslationLanguageScore,
    TranslationPromptProfile, UVR_MDXNET_9482_ONNX, manifest_for, manifests_for_capability,
    tier_default_manifest,
};
pub use install::{
    AtomicInstallError, DownloadProgress, ModelDownloadError, NativeModelInstaller,
    clear_model_staging, remove_model_asset,
};
pub use preflight::{
    ModelAssetDiagnostic, ModelAssetProblem, ModelAssetsPreflight, ModelAssetsPreflightError,
};
pub use resolve::{
    DefaultLlamaCppPaths, ModelAssetsConfig, ResolvedModelAsset, ResolvedModelAssets,
    resolve_from_project_root,
};
