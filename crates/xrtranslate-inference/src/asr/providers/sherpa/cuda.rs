//! The bundled CUDA build exposes the same pinned Sherpa C ABI as the linked
//! CPU library. Keep its symbols separate so CPU users can start without CUDA.

use std::{
    ffi::{CStr, CString, c_char},
    path::Path,
};

use libloading::Library;
use ort::{ep::CUDA, session::Session};
use sherpa_onnx::OfflineRecognizerConfig;
use sherpa_onnx_sys as sys;

struct Api {
    _library: Library,
    create:
        unsafe extern "C" fn(*const sys::OfflineRecognizerConfig) -> *const sys::OfflineRecognizer,
    destroy: unsafe extern "C" fn(*const sys::OfflineRecognizer),
    create_stream: unsafe extern "C" fn(*const sys::OfflineRecognizer) -> *const sys::OfflineStream,
    destroy_stream: unsafe extern "C" fn(*const sys::OfflineStream),
    accept: unsafe extern "C" fn(*const sys::OfflineStream, i32, *const f32, i32),
    decode: unsafe extern "C" fn(*const sys::OfflineRecognizer, *const sys::OfflineStream),
    result: unsafe extern "C" fn(*const sys::OfflineStream) -> *const c_char,
    destroy_result: unsafe extern "C" fn(*const c_char),
}

impl Api {
    fn load(path: &Path) -> Result<Self, libloading::Error> {
        // The project or release supplies this exact library from the Sherpa
        // release matched to sherpa-onnx-sys. The process has already loaded ORT.
        unsafe {
            let library = Library::new(path)?;
            Ok(Self {
                create: *library.get(b"SherpaOnnxCreateOfflineRecognizer")?,
                destroy: *library.get(b"SherpaOnnxDestroyOfflineRecognizer")?,
                create_stream: *library.get(b"SherpaOnnxCreateOfflineStream")?,
                destroy_stream: *library.get(b"SherpaOnnxDestroyOfflineStream")?,
                accept: *library.get(b"SherpaOnnxAcceptWaveformOffline")?,
                decode: *library.get(b"SherpaOnnxDecodeOfflineStream")?,
                result: *library.get(b"SherpaOnnxGetOfflineStreamResultAsJson")?,
                destroy_result: *library.get(b"SherpaOnnxDestroyOfflineStreamResultJson")?,
                _library: library,
            })
        }
    }
}

pub(super) struct Recognizer {
    handle: *const sys::OfflineRecognizer,
    api: Api,
}

impl Recognizer {
    pub(super) fn create(path: &Path, config: &OfflineRecognizerConfig) -> Result<Self, String> {
        // Sherpa may silently fall back to CPU if CUDA registration fails.
        let _cuda_options = Session::builder()
            .map_err(|error| format!("cannot initialize ONNX Runtime for Sherpa ASR: {error}"))?
            .with_execution_providers([CUDA::default().build().error_on_failure()])
            .map_err(|error| format!("cannot enable CUDA for Sherpa ASR: {error}"))?;

        let api = Api::load(path).map_err(|error| {
            format!(
                "cannot load Sherpa CUDA library {}: {error}",
                path.display()
            )
        })?;
        let model = &config.model_config;
        let encoder = required_c_string(model.fire_red_asr.encoder.as_deref(), "encoder")?;
        let decoder = required_c_string(model.fire_red_asr.decoder.as_deref(), "decoder")?;
        let tokens = required_c_string(model.tokens.as_deref(), "tokens")?;

        // All fields in these C ABI structs are scalars or nullable pointers.
        // Sherpa copies the configuration and supplies defaults to unused fields.
        let mut raw: sys::OfflineRecognizerConfig = unsafe { std::mem::zeroed() };
        raw.feat_config.sample_rate = 16_000;
        raw.feat_config.feature_dim = 80;
        raw.model_config.tokens = tokens.as_ptr();
        raw.model_config.provider = c"cuda".as_ptr();
        raw.model_config.num_threads = model.num_threads;
        raw.model_config.fire_red_asr.encoder = encoder.as_ptr();
        raw.model_config.fire_red_asr.decoder = decoder.as_ptr();
        raw.decoding_method = c"greedy_search".as_ptr();
        raw.max_active_paths = 4;
        let handle = unsafe { (api.create)(&raw) };
        if handle.is_null() {
            return Err("cannot create FireRedASR2-AED CUDA recognizer".into());
        }
        Ok(Self { handle, api })
    }

    pub(super) fn recognize(&self, samples: &[f32]) -> Result<String, String> {
        let len =
            i32::try_from(samples.len()).map_err(|_| "Sherpa input contains too many samples")?;
        // The stream and result belong to this API and are released before the
        // next request. The caller owns the samples for the whole decode.
        unsafe {
            let stream = (self.api.create_stream)(self.handle);
            if stream.is_null() {
                return Err("cannot create Sherpa CUDA stream".into());
            }
            (self.api.accept)(stream, 16_000, samples.as_ptr(), len);
            (self.api.decode)(self.handle, stream);
            let json = (self.api.result)(stream);
            let result = if json.is_null() {
                Err("Sherpa CUDA recognizer returned no result".into())
            } else {
                #[derive(serde::Deserialize)]
                struct ResultText {
                    text: String,
                }
                let result = serde_json::from_slice::<ResultText>(CStr::from_ptr(json).to_bytes())
                    .map(|result| result.text)
                    .map_err(|error| format!("invalid Sherpa CUDA result: {error}"));
                (self.api.destroy_result)(json);
                result
            };
            (self.api.destroy_stream)(stream);
            result
        }
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        // Release the handle while its library is still loaded.
        unsafe { (self.api.destroy)(self.handle) };
    }
}

fn required_c_string(value: Option<&str>, name: &str) -> Result<CString, String> {
    let value = value.ok_or_else(|| format!("missing Sherpa CUDA {name} path"))?;
    CString::new(value).map_err(|error| format!("invalid Sherpa CUDA {name} path: {error}"))
}
