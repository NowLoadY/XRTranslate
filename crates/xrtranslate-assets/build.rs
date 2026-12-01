//! Turn the single reviewed JSON model catalog into immutable Rust manifests.
//! Build-time generation keeps runtime lookup allocation-free and lets one card
//! own its capabilities, resource estimate, files and source revision.

use serde_json::Value;
use std::{collections::HashSet, fs, path::PathBuf};

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    value
        .get(name)
        .unwrap_or_else(|| panic!("missing model catalog field {name}"))
}
fn string(value: &Value) -> String {
    format!(
        "{:?}",
        value.as_str().expect("expected model catalog string")
    )
}
fn number(value: &Value) -> String {
    value
        .as_u64()
        .expect("expected model catalog nonnegative integer")
        .to_string()
}
fn boolean(value: &Value) -> String {
    value
        .as_bool()
        .expect("expected model catalog boolean")
        .to_string()
}
fn enum_value(ty: &str, value: &Value) -> String {
    let variant = value.as_str().expect("expected model catalog enum");
    assert!(
        variant
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    );
    format!("{ty}::{variant}")
}
fn strings(value: &Value) -> String {
    let items = value
        .as_array()
        .expect("expected model catalog string array");
    format!(
        "&[{}]",
        items.iter().map(string).collect::<Vec<_>>().join(",")
    )
}
fn required_file(value: &Value) -> String {
    format!(
        "RequiredModelFile {{ role: {}, relative_path: {}, purpose: {}, bytes: {} }}",
        enum_value("ModelFileRole", field(value, "role")),
        string(field(value, "relative_path")),
        string(field(value, "purpose")),
        number(field(value, "bytes"))
    )
}
fn file_override(value: &Value) -> String {
    if let Some(source) = value.get("HuggingFace") {
        format!(
            "ModelFileSource::HuggingFace {{ relative_path: {}, repository: {}, revision: {}, remote_path: {} }}",
            string(field(source, "relative_path")),
            string(field(source, "repository")),
            string(field(source, "revision")),
            string(field(source, "remote_path"))
        )
    } else {
        let source = field(value, "DirectUrl");
        format!(
            "ModelFileSource::DirectUrl {{ relative_path: {}, url: {} }}",
            string(field(source, "relative_path")),
            string(field(source, "url"))
        )
    }
}
fn archive(value: &Value) -> String {
    if value.is_null() {
        return "None".into();
    }
    let entries = field(value, "entries")
        .as_array()
        .expect("archive entries")
        .iter()
        .map(|entry| {
            format!(
                "ModelArchiveEntry {{ relative_path: {}, archive_path: {} }}",
                string(field(entry, "relative_path")),
                string(field(entry, "archive_path"))
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "Some(ModelArchiveSource {{ filename: {}, url: {}, bytes: {}, entries: &[{}] }})",
        string(field(value, "filename")),
        string(field(value, "url")),
        number(field(value, "bytes")),
        entries
    )
}
fn source(value: &Value) -> String {
    let overrides = field(value, "file_overrides")
        .as_array()
        .expect("file overrides")
        .iter()
        .map(file_override)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "ModelSource {{ repository: {}, revision: {}, remote_directory: {}, include_patterns: {}, file_overrides: &[{}], archive: {} }}",
        string(field(value, "repository")),
        string(field(value, "revision")),
        string(field(value, "remote_directory")),
        strings(field(value, "include_patterns")),
        overrides,
        archive(field(value, "archive"))
    )
}
fn benchmark(value: &Value) -> String {
    if value.is_null() {
        return "None".into();
    }
    format!(
        "Some(ModelBenchmark {{ benchmark: {}, metric: {}, score_centipercent: {}, source_url: {}, note: {} }})",
        string(field(value, "benchmark")),
        string(field(value, "metric")),
        number(field(value, "score_centipercent")),
        string(field(value, "source_url")),
        string(field(value, "note"))
    )
}

fn parse_hundredths_score(score: &Value, context: &str) -> u8 {
    let score = score
        .as_f64()
        .unwrap_or_else(|| panic!("{context} score must be a number"));
    let hundredths = (score * 100.0).round();
    assert!(
        (0.0..=1.0).contains(&score) && (score * 100.0 - hundredths).abs() < 1e-9,
        "{context} score must be between 0 and 1 in hundredths"
    );
    hundredths as u8
}

fn asr_language_scores<'a>(card: &'a Value, id: &str, is_asr: bool) -> Vec<(&'a str, u8)> {
    if !is_asr {
        assert!(
            card.get("asr_language_scores").is_none(),
            "{id} is not an ASR model"
        );
        return Vec::new();
    }

    let scores = field(card, "asr_language_scores")
        .as_object()
        .unwrap_or_else(|| panic!("{id}: expected an ASR language score map"));
    assert!(!scores.is_empty(), "{id}: missing ASR language scores");
    if let Some(languages) = card
        .get("languages")
        .and_then(Value::as_array)
        .filter(|languages| !languages.is_empty())
    {
        assert!(
            languages.len() == scores.len()
                && languages
                    .iter()
                    .all(|language| scores.contains_key(language.as_str().expect("language code"))),
            "{id}: scores must match every declared ASR language"
        );
    }
    scores
        .iter()
        .map(|(language, score)| {
            (
                language.as_str(),
                parse_hundredths_score(score, &format!("{id}: {language}")),
            )
        })
        .collect()
}

fn translation_score(card: &Value, id: &str, is_translation: bool) -> Option<u8> {
    if !is_translation {
        assert!(
            card.get("translation_score").is_none(),
            "{id} is not a translation model"
        );
        return None;
    }
    Some(parse_hundredths_score(
        field(card, "translation_score"),
        &format!("{id}: translation_score"),
    ))
}

fn translation_language_scores<'a>(
    card: &'a Value,
    id: &str,
    is_translation: bool,
) -> Vec<(&'a str, u8)> {
    if !is_translation {
        assert!(
            card.get("translation_language_scores").is_none(),
            "{id} is not a translation model"
        );
        return Vec::new();
    }

    let scores = field(card, "translation_language_scores")
        .as_object()
        .unwrap_or_else(|| panic!("{id}: expected a translation language score map"));
    assert!(
        !scores.is_empty(),
        "{id}: missing translation language scores"
    );
    if let Some(languages) = card
        .get("languages")
        .and_then(Value::as_array)
        .filter(|languages| !languages.is_empty())
    {
        assert!(
            languages.len() == scores.len()
                && languages
                    .iter()
                    .all(|language| scores.contains_key(language.as_str().expect("language code"))),
            "{id}: translation_language_scores must match every declared translation language"
        );
    }
    scores
        .iter()
        .map(|(language, score)| {
            (
                language.as_str(),
                parse_hundredths_score(score, &format!("{id}: {language}")),
            )
        })
        .collect()
}

fn validate_remote_asr_scores(catalog: &Value) {
    let asr_connectors: HashSet<_> = field(catalog, "providers")
        .as_array()
        .expect("remote providers")
        .iter()
        .flat_map(|provider| {
            field(provider, "services")
                .as_array()
                .expect("remote services")
        })
        .filter(|service| field(service, "capability").as_str() == Some("asr"))
        .map(|service| {
            field(field(service, "defaults"), "connector")
                .as_str()
                .expect("ASR connector")
        })
        .collect();
    for card in field(catalog, "models")
        .as_array()
        .expect("remote model cards")
    {
        let id = field(card, "model").as_str().expect("remote model id");
        let connector = field(card, "connector").as_str().expect("remote connector");
        asr_language_scores(card, id, asr_connectors.contains(connector));
    }
}

fn audio_output(value: &Value) -> String {
    if value.is_null() {
        return "None".into();
    }
    format!(
        "Some(ModelAudioOutput {{ sample_rate_hz: {}, channels: {}, sample_format: {} }})",
        number(field(value, "sample_rate_hz")),
        number(field(value, "channels")),
        enum_value("ModelAudioSampleFormat", field(value, "sample_format"))
    )
}
fn runtime(card: &Value) -> String {
    let Some(value) = card.get("runtime").filter(|value| !value.is_null()) else {
        assert_eq!(field(card, "capability").as_str(), Some("tts"));
        return "None".into();
    };
    let kind = field(value, "kind").as_str().expect("runtime kind");
    let capability = field(card, "capability").as_str().expect("capability");
    let files = field(card, "required_files").as_array().expect("files");
    let has_role = |role: &str| {
        files
            .iter()
            .any(|file| field(file, "role").as_str() == Some(role))
    };
    let delivery = || match field(value, "delivery").as_str().expect("ASR delivery") {
        "utterance" => "AsrDelivery::Utterance",
        "live" => "AsrDelivery::Live",
        other => panic!("unknown ASR delivery {other}"),
    };
    let alias = || {
        let alias = field(value, "model_alias");
        assert!(!alias.as_str().expect("model alias").trim().is_empty());
        string(alias)
    };
    let extra_args = match value.get("extra_args") {
        Some(args) => strings(args),
        None => "&[]".into(),
    };
    let variant = match kind {
        "llama-audio-chat" => {
            assert_eq!(capability, "asr");
            assert!(has_role("Weights") && has_role("MultimodalProjection"));
            let style = match field(value, "prompt_style")
                .as_str()
                .expect("ASR prompt style")
            {
                "qwen-asr" => "AsrPromptStyle::QwenAsr",
                other => panic!("unknown ASR prompt style {other}"),
            };
            format!(
                "ModelRuntime::LlamaAudioChat {{ model_alias: {}, delivery: {}, prompt_style: {style}, context_bias: {}, vocabulary_bias: {}, extra_args: {extra_args} }}",
                alias(),
                delivery(),
                boolean(field(value, "context_bias")),
                boolean(field(value, "vocabulary_bias"))
            )
        }
        "sherpa-offline-asr" => {
            assert_eq!(capability, "asr");
            assert!(has_role("Tokenizer"));
            let model = match field(value, "model").as_str().expect("Sherpa model") {
                "sense-voice" => {
                    assert!(has_role("Weights"));
                    "SherpaOfflineModel::SenseVoice"
                }
                "nemo-transducer" => {
                    assert!(
                        has_role("EncoderGraph")
                            && has_role("DecoderGraph")
                            && has_role("JoinerGraph")
                    );
                    "SherpaOfflineModel::NemoTransducer"
                }
                "fire-red-aed" => {
                    assert!(
                        has_role("EncoderGraph")
                            && has_role("EncoderGraphData")
                            && has_role("DecoderGraph")
                    );
                    "SherpaOfflineModel::FireRedAed"
                }
                other => panic!("unknown Sherpa model {other}"),
            };
            assert_eq!(delivery(), "AsrDelivery::Utterance");
            format!(
                "ModelRuntime::SherpaOfflineAsr {{ delivery: AsrDelivery::Utterance, model: {model}, leading_silence_ms: {} }}",
                number(field(value, "leading_silence_ms"))
            )
        }
        "llama-text-chat" => {
            assert_eq!(capability, "translation");
            assert!(has_role("Weights") && !has_role("MultimodalProjection"));
            let style = match field(value, "prompt_style").as_str().expect("prompt style") {
                "chat_messages" => "TranslationPromptProfile::ChatMessages",
                "contextual" => "TranslationPromptProfile::Contextual",
                "bilingual" => "TranslationPromptProfile::Bilingual",
                "plamo3" => "TranslationPromptProfile::Plamo3",
                other => panic!("unknown translation prompt style {other}"),
            };
            format!(
                "ModelRuntime::LlamaTextChat {{ model_alias: {}, prompt_style: {style}, supports_ask: {}, supports_chat: {}, flash_attention: {}, allow_reference_context: {}, extra_args: {extra_args} }}",
                alias(),
                boolean(field(value, "supports_ask")),
                value
                    .get("supports_chat")
                    .map(boolean)
                    .unwrap_or_else(|| "false".into()),
                boolean(field(value, "flash_attention")),
                boolean(field(value, "allow_reference_context"))
            )
        }
        "paddle-ocr-onnx" => {
            assert_eq!(capability, "ocr");
            assert!(
                has_role("TextDetectionGraph")
                    && has_role("TextRecognitionGraph")
                    && has_role("ModelConfig")
            );
            "ModelRuntime::PaddleOcrOnnx".into()
        }
        "uvr-mdx-onnx" => {
            assert_eq!(capability, "source-separation");
            assert!(has_role("Weights"));
            "ModelRuntime::UvrMdxOnnx".into()
        }
        "gtcrn-onnx" => {
            assert_eq!(capability, "noise-suppression");
            assert!(has_role("Weights"));
            "ModelRuntime::GtcrnOnnx".into()
        }
        "llama-vision-chat" => {
            assert_eq!(capability, "ocr");
            assert!(has_role("Weights") && has_role("MultimodalProjection"));
            format!(
                "ModelRuntime::LlamaVisionChat {{ model_alias: {}, extra_args: {extra_args} }}",
                alias()
            )
        }
        other => panic!("unknown model runtime kind {other}"),
    };
    format!("Some({variant})")
}
fn manifest(value: &Value, variant: &str) -> String {
    let level = match field(value, "level").as_str().expect("level") {
        "small" => "ModelLevel::Small",
        "normal" => "ModelLevel::Normal",
        "big" => "ModelLevel::Big",
        "ultra" => "ModelLevel::Ultra",
        level => panic!("unknown model level {level}"),
    };
    let kind = field(value, "capability").as_str().expect("capability");
    let capability = match kind {
        "asr" => "ModelCapability::Asr",
        "translation" => "ModelCapability::Translation",
        "tts" => "ModelCapability::Tts",
        "ocr" => "ModelCapability::Ocr",
        "source-separation" => "ModelCapability::SourceSeparation",
        "noise-suppression" => "ModelCapability::NoiseSuppression",
        capability => panic!("unknown model capability {capability}"),
    };
    let id = field(value, "id").as_str().expect("local model id");
    let scores = asr_language_scores(value, id, kind == "asr")
        .into_iter()
        .map(|(language, score)| {
            format!("({language:?}, AsrLanguageScore::from_hundredths({score}))")
        })
        .collect::<Vec<_>>()
        .join(",");
    let translation_overall = match translation_score(value, id, kind == "translation") {
        Some(score) => format!("Some(TranslationLanguageScore::from_hundredths({score}))"),
        None => "None".into(),
    };
    let translation_scores = translation_language_scores(value, id, kind == "translation")
        .into_iter()
        .map(|(language, score)| {
            format!("({language:?}, TranslationLanguageScore::from_hundredths({score}))")
        })
        .collect::<Vec<_>>()
        .join(",");
    let hardware = field(value, "hardware");
    let files = field(value, "required_files")
        .as_array()
        .expect("files")
        .iter()
        .map(required_file)
        .collect::<Vec<_>>()
        .join(",");
    let presets = field(value, "voice_presets")
        .as_array()
        .expect("presets")
        .iter()
        .map(|preset| {
            format!(
                "ModelVoicePreset {{ key: {}, label: {}, language: {}, is_default: {} }}",
                string(field(preset, "key")),
                string(field(preset, "label")),
                string(field(preset, "language")),
                boolean(field(preset, "is_default"))
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let parameters = field(value, "parameters_millions");
    let parameters = if parameters.is_null() {
        "None".into()
    } else {
        format!("Some({})", number(parameters))
    };
    let context = value.get("default_context_window_tokens").map_or_else(
        || "None".to_owned(),
        |value| format!("Some({})", number(value)),
    );
    let runtime_expr = runtime(value);
    let min_llama_build = match value.get("minimum_llama_cpp_build").filter(|v| !v.is_null()) {
        Some(build) => {
            assert!(
                runtime_expr.contains("LlamaAudioChat")
                    || runtime_expr.contains("LlamaTextChat")
                    || runtime_expr.contains("LlamaVisionChat"),
                "{id}: minimum_llama_cpp_build is only valid for llama.cpp models"
            );
            let num = build
                .as_u64()
                .unwrap_or_else(|| panic!("{id}: minimum_llama_cpp_build must be a positive integer"));
            assert!(num > 0, "{id}: minimum_llama_cpp_build must be > 0");
            format!("Some({num})")
        }
        None => "None".to_owned(),
    };
    format!(
        "ModelAssetManifest {{ id: ModelAssetId::{variant}, label: {}, default_context_window_tokens: {context}, capability: {capability}, level: {level}, tier_default: {}, estimated_vram_bytes: {}, parameters_millions: {parameters}, benchmark: {}, provider: {}, languages: {}, asr_language_scores: &[{scores}], translation_score: {translation_overall}, translation_language_scores: &[{translation_scores}], voice_presets: &[{presets}], hardware: ModelHardwareRequirements {{ accelerator: {}, minimum_memory_bytes: {} }}, audio_output: {}, minimum_llama_cpp_build: {min_llama_build}, runtime: {runtime_expr}, relative_directory: {}, required_files: &[{files}], source: {} }}",
        string(field(value, "label")),
        boolean(field(value, "tier_default")),
        number(field(value, "estimated_vram_bytes")),
        benchmark(field(value, "benchmark")),
        string(field(value, "provider")),
        strings(field(value, "languages")),
        enum_value("ModelAccelerator", field(hardware, "accelerator")),
        number(field(hardware, "minimum_memory_bytes")),
        audio_output(field(value, "audio_output")),
        string(field(value, "relative_directory")),
        source(field(value, "source"))
    )
}

// Both documents are embedded in application binaries. Credentials belong only
// in runtime/user-config.json, in development as well as packaged installations.
fn assert_public_defaults(value: &Value, source: &str) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if key == "api_key" {
                    assert!(
                        value.as_str().is_some_and(|key| key.trim().is_empty()),
                        "{source} contains an API key; enter it on Welcome or store it in runtime/user-config.json"
                    );
                } else {
                    assert_public_defaults(value, source);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                assert_public_defaults(value, source);
            }
        }
        _ => {}
    }
}

fn main() {
    for source in ["../../config.json", "remote_catalog.json"] {
        println!("cargo:rerun-if-changed={source}");
        let document: Value = serde_json::from_slice(&fs::read(source).expect("public defaults"))
            .expect("valid public default JSON");
        assert_public_defaults(&document, source);
        if source == "remote_catalog.json" {
            validate_remote_asr_scores(&document);
        }
    }
    println!("cargo:rerun-if-changed=model_catalog.json");
    let cards: Vec<Value> =
        serde_json::from_slice(&fs::read("model_catalog.json").expect("model catalog JSON"))
            .expect("valid model catalog JSON");
    let mut seen = HashSet::new();
    for card in &cards {
        for key in ["id", "rust_variant", "const_name"] {
            let value = field(card, key).as_str().expect("catalog symbol");
            assert!(
                seen.insert((key, value)),
                "duplicate model catalog {key}: {value}"
            );
            if key != "id" {
                assert!(
                    value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                );
            }
        }
    }

    let mut ids = String::from(
        "// Generated from model_catalog.json; edit that file.\n\
         #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]\n\
         pub enum ModelAssetId {\n",
    );
    for card in &cards {
        ids.push_str(&format!(
            "#[serde(rename = {})] {},\n",
            string(field(card, "id")),
            field(card, "rust_variant").as_str().expect("Rust variant")
        ));
    }
    ids.push_str("}\nimpl ModelAssetId {\n#[must_use] pub const fn as_str(self) -> &'static str { match self {\n");
    for card in &cards {
        ids.push_str(&format!(
            "Self::{} => {},\n",
            field(card, "rust_variant").as_str().expect("Rust variant"),
            string(field(card, "id"))
        ));
    }
    ids.push_str(
        "}}\n#[must_use] pub fn from_config_key(value: &str) -> Option<Self> {\n\
         MODEL_ASSET_CATALOG.iter().find(|manifest| manifest.id.as_str() == value).map(|manifest| manifest.id)\n\
         }}\nimpl std::fmt::Display for ModelAssetId {\n\
         fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n\
         formatter.write_str(self.as_str()) } }\n",
    );

    let mut output = String::from("// Generated from model_catalog.json; edit that file.\n");
    for card in &cards {
        let variant = field(card, "rust_variant").as_str().expect("Rust variant");
        let name = field(card, "const_name").as_str().expect("constant name");
        output.push_str(&format!(
            "pub const {name}: ModelAssetManifest = {};\n",
            manifest(card, variant)
        ));
    }
    output.push_str("pub const MODEL_ASSET_CATALOG: &[ModelAssetManifest] = &[\n");
    for card in &cards {
        let name = field(card, "const_name").as_str().expect("constant name");
        output.push_str(&format!("{name},\n"));
    }
    output.push_str(
        "];\npub const DEFAULT_GGUF_MANIFEST: &[ModelAssetManifest] = MODEL_ASSET_CATALOG;\n",
    );
    let directory = PathBuf::from(std::env::var("OUT_DIR").expect("Cargo OUT_DIR"));
    fs::write(directory.join("model_ids.rs"), ids).expect("write generated model IDs");
    fs::write(directory.join("model_catalog.rs"), output).expect("write generated model catalog");
}
