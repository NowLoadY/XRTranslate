/// One normalized request shared by every ASR connector. Capability resolution
/// determines which optional hints the pipeline supplies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AsrOptions {
    pub language: Option<String>,
    pub instruction_prompt: Option<String>,
    pub context_bias: Option<String>,
    pub vocabulary_bias: Vec<AsrVocabularyBias>,
    pub max_tokens: u32,
}

impl Default for AsrOptions {
    fn default() -> Self {
        Self {
            language: None,
            instruction_prompt: None,
            context_bias: None,
            vocabulary_bias: Vec::new(),
            max_tokens: 128,
        }
    }
}

/// A completed ASR transcription. Empty text means no speech was recognized;
/// it is distinct from a failed request or a missing provider result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrTranscript {
    /// Canonical language code(s) reported or retained by the adapter, when available.
    pub language: Option<String>,
    pub text: String,
}

/// How an ASR adapter produces sentence punctuation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsrPunctuation {
    /// Multimodal/acoustic ASR predicts punctuation directly from audio prosody.
    Acoustic,
    /// Text-only post-processor (`FireRedPunc`): internal sentence boundaries have
    /// bidirectional text context, whereas forced `MaxActiveFrames` audio cuts
    /// lack right-context at the chunk tail.
    TextPostProcessor,
    /// Model emits no punctuation.
    None,
}

/// One provider-neutral ASR vocabulary preference.
///
/// Each adapter validates and translates this weight into its provider's
/// native vocabulary-bias contract. It is deliberately separate from an ASR
/// instruction prompt and from unweighted recognition context.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AsrVocabularyBias {
    pub text: String,
    pub weight: u8,
}

/// All ASR providers share input parsing; only their wire representations and
/// supported-language restrictions differ. None/empty/auto mean detection.
pub(super) fn parse_language(
    value: Option<&str>,
) -> Result<Option<xrtranslate_engine::language::SupportedLanguage>, crate::InferenceError> {
    let Some(value) = value
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("auto"))
    else {
        return Ok(None);
    };
    xrtranslate_engine::language::SupportedLanguage::parse(value)
        .map(Some)
        .ok_or_else(|| crate::InferenceError::InvalidConfiguration {
            field: "asr.language",
            message: format!("unknown language {value:?}"),
        })
}
