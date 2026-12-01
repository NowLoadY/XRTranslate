//! Shared sherpa-onnx offline execution, configured by the model catalog.

use crate::asr::types::parse_language;
use crate::{AsrPunctuation, AsrTranscript, InferenceError};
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
mod firered_punc;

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
        let punc_files = if model == SherpaOfflineModel::FireRedAed {
            let file = |role| {
                asset.file_path(role).ok_or_else(|| InferenceError::InvalidConfiguration {
                    field: "asr.model_asset",
                    message: format!("{} is missing {role:?}", manifest.label),
                })
            };
            Some((
                file(ModelFileRole::PunctuationGraph)?,
                file(ModelFileRole::PunctuationTokenizer)?,
                file(ModelFileRole::PunctuationDictionary)?,
            ))
        } else {
            None
        };
        let (requests, receiver) = mpsc::channel::<RecognitionRequest>();
        thread::Builder::new()
            .name(format!("asr-{}", manifest.id.as_str()))
            .spawn(move || {
                let mut recognizers = HashMap::new();
                let mut punctuator: Option<firered_punc::FireRedPunc> = None;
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
                        if punctuator.is_none()
                            && let Some((graph, tok, dict)) = &punc_files
                        {
                            let loaded = firered_punc::FireRedPunc::load(graph, tok, dict)?;
                            tracing::info!(model = manifest.id.as_str(), "FireRedPunc CPU punctuation model initialized");
                            punctuator = Some(loaded);
                        }
                        let text = recognizers[&request.language].recognize(&request.samples)?;
                        Ok(match model {
                            // NeMo's tokenizer omits this special token; sherpa exposes it.
                            SherpaOfflineModel::NemoTransducer => {
                                text.replace("<unk>", "").trim().to_owned()
                            }
                            SherpaOfflineModel::FireRedAed => {
                                if let Some(punc) = punctuator.as_mut() {
                                    punc.restore(&text)?
                                } else {
                                    let stripped = firered_punc::strip_firered_special_tokens(&text);
                                    firered_punc::apply_english_casing(&stripped)
                                }
                            }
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

    /// Reports how this Sherpa offline card produces punctuation.
    #[must_use]
    pub fn punctuation_mode(&self) -> AsrPunctuation {
        match self.model {
            SherpaOfflineModel::FireRedAed => AsrPunctuation::TextPostProcessor,
            SherpaOfflineModel::SenseVoice | SherpaOfflineModel::NemoTransducer => {
                AsrPunctuation::Acoustic
            }
        }
    }

    fn error(&self, error: impl std::fmt::Display) -> InferenceError {
        InferenceError::InvalidResponse {
            endpoint: self.manifest.id.as_str().into(),
            message: error.to_string(),
            body_preview: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use xrtranslate_assets::{ModelAssetId, ModelAssetsConfig};

    #[test]
    fn firered_special_token_stripping_and_casing_work() {
        assert_eq!(firered_punc::strip_firered_special_tokens(" <sil> "), "");
        assert_eq!(
            firered_punc::strip_firered_special_tokens("<en> HELLO <sil> I'M DANNY <eos>"),
            "HELLO I'M DANNY"
        );
        assert_eq!(
            firered_punc::apply_english_casing(
                "rescue teams had already reached. now state media is reporting! do i know? yes, i'm sure."
            ),
            "Rescue teams had already reached. Now state media is reporting! Do I know? Yes, I'm sure."
        );
        assert_eq!(
            firered_punc::apply_english_casing("今天学习 english 听力。i'll keep going."),
            "今天学习 english 听力。I'll keep going."
        );
    }

    #[test]
    #[ignore = "requires local FireRedPunc ONNX files via FIRERED_PUNC_DIR"]
    fn firered_punc_real_onnx_fixture_smoke() {
        let dir = PathBuf::from(
            std::env::var_os("FIRERED_PUNC_DIR").expect("FIRERED_PUNC_DIR"),
        );
        let mut punc = firered_punc::FireRedPunc::load(
            &dir.join("punc.q8w.onnx"),
            &dir.join("punc_tokenizer.json"),
            &dir.join("punc_out_dict"),
        )
        .unwrap();
        for sample in [
            "<sil>",
            "HELLO MY NAME IS DANNY",
            "HOW ARE YOU",
            "DO YOU LIKE PLAYING BASKETBALL",
            "FEW COUNTRIES IN EUROPE THAT ALLOW DONORS TO RETAIN THEIR ANONYMITY FROM THE FIRST OF OCTOBER A NEW LAW WILL REDUCE THE NUMBER OF WOMEN WHO CAN BE IMPREGNATED USING",
            "ONE SPERM DONOR DOWN FROM TWENTY FIVE TO TWELVE IT WILL ALSO REQUIRE SPERM BANKS AND FERTILITY CLINICS TO ACT MORE QUICKLY AND STOP THE USE OF SPERM",
            "THAT COULD PASS ON AN INHERITABLE DISEASE AS SOON AS A SUSPICION IS RAISED",
            "THE STRONG EMPHASIS ON EDUCATIONAL ACHIEVEMENT IN CHINA JAPAN AND OTHER PARTS OF SOUTHEAST ASIA MAY BECOMING AT A HEAVY PRICE RESEARCHERS",
            "今天天气真好我们一起去公园散步吧好不好",
        ] {
            let out = punc.restore(sample).unwrap();
            eprintln!("IN : {sample}\nOUT: {out}\n");
        }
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
