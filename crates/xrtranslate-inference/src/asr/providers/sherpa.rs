//! Shared sherpa-onnx offline execution, configured by the model catalog.

use crate::asr::types::parse_language;
use crate::{AsrTranscript, InferenceError};
use sherpa_onnx::{
    OfflineFireRedAsrModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
    OfflineSenseVoiceModelConfig, OfflineTransducerModelConfig,
};
use std::{collections::HashMap, path::Path, sync::mpsc, thread};
use xrtranslate_assets::{
    ModelAssetManifest, ModelFileRole, ModelRuntime, ResolvedModelAsset, SherpaOfflineModel,
};
use xrtranslate_engine::language::LanguageSet;

#[allow(unsafe_code)]
mod cuda;

enum Recognizer {
    Cpu(OfflineRecognizer),
    Cuda(cuda::Recognizer),
}

impl Recognizer {
    fn recognize(&self, samples: &[f32]) -> Result<String, String> {
        match self {
            Self::Cpu(recognizer) => {
                let stream = recognizer.create_stream();
                stream.accept_waveform(16_000, samples);
                recognizer.decode(&stream);
                stream
                    .get_result()
                    .map(|result| result.text)
                    .ok_or_else(|| "recognizer returned no result".into())
            }
            Self::Cuda(recognizer) => recognizer.recognize(samples),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SherpaOfflineAsrAdapter {
    manifest: &'static ModelAssetManifest,
    model: SherpaOfflineModel,
    leading_silence_ms: u32,
    requests: mpsc::Sender<RecognitionRequest>,
}

#[derive(Debug)]
struct RecognitionRequest {
    samples: Vec<f32>,
    language: &'static str,
    reply: tokio::sync::oneshot::Sender<Result<String, String>>,
}

impl SherpaOfflineAsrAdapter {
    pub fn new(asset: &ResolvedModelAsset) -> Result<Self, InferenceError> {
        Self::with_cuda_library(asset, None)
    }

    pub fn with_cuda_library(
        asset: &ResolvedModelAsset,
        cuda_library: Option<&Path>,
    ) -> Result<Self, InferenceError> {
        let manifest = asset.manifest();
        let Some(ModelRuntime::SherpaOfflineAsr {
            model,
            leading_silence_ms,
            ..
        }) = manifest.runtime
        else {
            return Err(InferenceError::InvalidConfiguration {
                field: "asr.model_asset.runtime",
                message: format!("{} is not a Sherpa offline model", manifest.label),
            });
        };
        let path = |role| {
            asset
                .file_path(role)
                .map(|path| path.to_string_lossy().into_owned())
                .ok_or_else(|| InferenceError::InvalidConfiguration {
                    field: "asr.model_asset",
                    message: format!("{} is missing {role:?}", manifest.label),
                })
        };
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.tokens = Some(path(ModelFileRole::Tokenizer)?);
        config.model_config.provider = Some("cpu".into());
        let cuda_library = if model == SherpaOfflineModel::FireRedAed {
            Some(
                cuda_library
                    .ok_or_else(|| InferenceError::InvalidConfiguration {
                        field: "asr.sherpa_cuda",
                        message: "FireRedASR2-AED requires the bundled Sherpa CUDA library".into(),
                    })?
                    .to_path_buf(),
            )
        } else {
            None
        };
        match model {
            SherpaOfflineModel::SenseVoice => {
                config.model_config.num_threads = 2;
                config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
                    model: Some(path(ModelFileRole::Weights)?),
                    language: Some("auto".into()),
                    use_itn: true,
                };
            }
            SherpaOfflineModel::NemoTransducer => {
                config.model_config.num_threads =
                    thread::available_parallelism().map_or(2, |count| count.get().min(8)) as i32;
                config.model_config.model_type = Some("nemo_transducer".into());
                config.model_config.transducer = OfflineTransducerModelConfig {
                    encoder: Some(path(ModelFileRole::EncoderGraph)?),
                    decoder: Some(path(ModelFileRole::DecoderGraph)?),
                    joiner: Some(path(ModelFileRole::JoinerGraph)?),
                };
            }
            SherpaOfflineModel::FireRedAed => {
                config.model_config.num_threads = 2;
                config.model_config.fire_red_asr = OfflineFireRedAsrModelConfig {
                    encoder: Some(path(ModelFileRole::EncoderGraph)?),
                    decoder: Some(path(ModelFileRole::DecoderGraph)?),
                };
            }
        }
        let (requests, receiver) = mpsc::channel::<RecognitionRequest>();
        thread::Builder::new()
            .name(format!("asr-{}", manifest.id.as_str()))
            .spawn(move || {
                let mut recognizers = HashMap::new();
                for request in receiver {
                    let result = (|| {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            recognizers.entry(request.language)
                        {
                            if model == SherpaOfflineModel::SenseVoice {
                                config.model_config.sense_voice.language =
                                    Some(request.language.into());
                            }
                            let recognizer = if let Some(library) = &cuda_library {
                                let recognizer = cuda::Recognizer::create(library, &config)?;
                                tracing::info!(model = manifest.id.as_str(), provider = "cuda", "Sherpa ASR recognizer initialized");
                                Recognizer::Cuda(recognizer)
                            } else {
                                Recognizer::Cpu(OfflineRecognizer::create(&config).ok_or_else(|| {
                                    format!("cannot create {} recognizer (language={}); check sherpa-onnx diagnostics in runtime/logs/backend_startup.log", manifest.label, request.language)
                                })?)
                            };
                            entry.insert(recognizer);
                        }
                        let text = recognizers[&request.language].recognize(&request.samples)?;
                        Ok(match model {
                            // NeMo's tokenizer omits this special token; sherpa exposes it.
                            SherpaOfflineModel::NemoTransducer => {
                                text.replace("<unk>", "").trim().to_owned()
                            }
                            // FireRedASR2-AED's vocabulary emits uppercase-only English BPE tokens.
                            SherpaOfflineModel::FireRedAed => normalize_firered_text(&text),
                            SherpaOfflineModel::SenseVoice => text,
                        })
                    })();
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|error| InferenceError::InvalidConfiguration {
                field: "asr.worker",
                message: error.to_string(),
            })?;
        Ok(Self {
            manifest,
            model,
            leading_silence_ms,
            requests,
        })
    }

    pub async fn transcribe_pcm16(
        &self,
        pcm: &[u8],
        language: Option<&str>,
    ) -> Result<AsrTranscript, InferenceError> {
        if pcm.is_empty() || pcm.len() % 2 != 0 {
            return Err(InferenceError::InvalidAudio {
                message: "Sherpa offline ASR requires nonempty 16-bit mono PCM".into(),
            });
        }
        let language = parse_language(language)?;
        if let Some(language) = language
            && !LanguageSet::from_codes(self.manifest.languages, true).contains(language)
        {
            return Err(InferenceError::InvalidConfiguration {
                field: "asr.language",
                message: format!(
                    "{} does not support {}; supported codes: {}",
                    self.manifest.label,
                    language.code(),
                    self.manifest.languages.join(", ")
                ),
            });
        }
        let language = language.map(|language| language.base_code()).or_else(|| {
            match self.manifest.languages {
                [language] => Some(*language),
                _ => None,
            }
        });
        // Only SenseVoice consumes a language hint. Other models share the
        // recognizer for automatic and explicit language choices.
        let recognizer_language = match self.model {
            SherpaOfflineModel::SenseVoice => language.unwrap_or("auto"),
            SherpaOfflineModel::NemoTransducer | SherpaOfflineModel::FireRedAed => "auto",
        };
        let mut samples = vec![0.0; self.leading_silence_ms as usize * 16];
        samples.extend(
            pcm.chunks_exact(2)
                .map(|bytes| f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32768.0),
        );
        let (reply, result) = tokio::sync::oneshot::channel();
        self.requests
            .send(RecognitionRequest {
                samples,
                language: recognizer_language,
                reply,
            })
            .map_err(|error| self.error(error))?;
        let text = result
            .await
            .map_err(|error| self.error(error))?
            .map_err(|error| self.error(error))?;
        Ok(AsrTranscript {
            language: language.map(str::to_owned),
            text,
        })
    }

    /// FireRedASR2-AED's token inventory contains no sentence-ending punctuation.
    #[must_use]
    pub fn emits_punctuation(&self) -> bool {
        !matches!(self.model, SherpaOfflineModel::FireRedAed)
    }

    fn error(&self, error: impl std::fmt::Display) -> InferenceError {
        InferenceError::InvalidResponse {
            endpoint: self.manifest.id.as_str().into(),
            message: error.to_string(),
            body_preview: String::new(),
        }
    }
}

/// Normalizes FireRedASR2-AED's all-caps English output into natural sentence case
/// while leaving CJK characters, digits, and mixed-case text untouched.
fn normalize_firered_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_ascii_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
    let has_ascii_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
    if !has_ascii_upper || has_ascii_lower {
        return trimmed.to_owned();
    }

    let lowered = trimmed.to_ascii_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let bytes = lowered.as_bytes();
    let mut capitalize_first_alpha = lowered
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic());

    let mut i = 0;
    while i < lowered.len() {
        let ch = lowered[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if capitalize_first_alpha && ch.is_ascii_alphabetic() {
            out.push(ch.to_ascii_uppercase());
            capitalize_first_alpha = false;
            i += ch_len;
            continue;
        }
        if ch == 'i' {
            let prev_is_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'\'');
            let rest = &lowered[i + 1..];
            let next_boundary = rest.is_empty()
                || !rest.as_bytes()[0].is_ascii_alphanumeric()
                    && !matches!(rest.as_bytes()[0], b'\'')
                || rest.starts_with("'m") && !rest.as_bytes().get(2).is_some_and(u8::is_ascii_alphanumeric)
                || rest.starts_with("'d") && !rest.as_bytes().get(2).is_some_and(u8::is_ascii_alphanumeric)
                || rest.starts_with("'ve") && !rest.as_bytes().get(3).is_some_and(u8::is_ascii_alphanumeric)
                || rest.starts_with("'ll") && !rest.as_bytes().get(3).is_some_and(u8::is_ascii_alphanumeric);
            if !prev_is_word && next_boundary {
                out.push('I');
                i += ch_len;
                continue;
            }
        }
        out.push(ch);
        i += ch_len;
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use xrtranslate_assets::{ModelAssetId, ModelAssetsConfig};

    #[test]
    fn firered_text_normalization_converts_all_caps_english_to_sentence_case() {
        assert_eq!(
            normalize_firered_text("  RESCUE TEAMS HAD ALREADY REACHED THE REMOTE VILLAGES "),
            "Rescue teams had already reached the remote villages"
        );
        assert_eq!(
            normalize_firered_text("I THINK I'M READY AND I'LL GO IF I'VE TIME AND I'D LIKE IT"),
            "I think I'm ready and I'll go if I've time and I'd like it"
        );
        assert_eq!(
            normalize_firered_text("今天学习 ENGLISH 听力"),
            "今天学习 english 听力"
        );
        assert_eq!(normalize_firered_text("你好世界"), "你好世界");
        assert_eq!(
            normalize_firered_text("Mixed Case Stays Untouched"),
            "Mixed Case Stays Untouched"
        );
    }

    /// Set SENSEVOICE_TEST_DIR to a models root containing SenseVoiceSmall-INT8-ONNX and test WAVs.
    #[tokio::test]
    #[ignore = "requires downloaded SenseVoiceSmall model and en/zh/ja audio fixtures"]
    async fn sensevoice_multilingual_fixture_smoke() {
        use xrtranslate_engine::language::SupportedLanguage;

        let root =
            PathBuf::from(std::env::var_os("SENSEVOICE_TEST_DIR").expect("SENSEVOICE_TEST_DIR"));
        for code in ["en", "zh", "ja"] {
            let wave = sherpa_onnx::Wave::read(root.join(format!("{code}.wav")).to_str().unwrap())
                .unwrap();
            assert_eq!(wave.sample_rate(), 16_000);
            let pcm = wave
                .samples()
                .iter()
                .flat_map(|sample| ((*sample * 32767.0) as i16).to_le_bytes())
                .collect::<Vec<_>>();
            let assets =
                ModelAssetsConfig::with_directory_overrides(Some(root.clone()), None, None)
                    .resolve_selected(".");
            let adapter =
                SherpaOfflineAsrAdapter::new(assets.asset(ModelAssetId::SenseVoiceSmallInt8Onnx))
                    .unwrap();
            let language = SupportedLanguage::from_code(code).unwrap();
            let result = adapter
                .transcribe_pcm16(&pcm, Some(language.name()))
                .await
                .unwrap();
            assert!(!result.text.trim().is_empty());
            assert_eq!(result.language.as_deref(), Some(code));
            eprintln!("SenseVoice {code}: {}", result.text);

            let by_code = adapter.transcribe_pcm16(&pcm, Some(code)).await.unwrap();
            assert_eq!(by_code.text, result.text);
        }
    }
}
