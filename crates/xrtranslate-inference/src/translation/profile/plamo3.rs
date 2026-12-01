use serde_json::{Map, Value, json};
use xrtranslate_engine::language::SupportedLanguage;
use xrtranslate_prompt::{
    PromptExecutionTrace, PromptMessage, PromptMessageRole, PromptNodeGraph,
    TranslationPromptContext, TranslationPromptProfile, estimated_tokens,
};

use super::{
    RenderedTranslationPrompt, TranslationProfile, output::clean_openai_compatible,
};
use crate::InferenceError;
use crate::translation::TranslationOptions;

const STOP_SEQUENCES: [&str; 2] = ["<|plamo:tag|>", "<|plamo:bos|>"];

/// PLaMo-3-Translate GGUF chat-template profile.
///
/// The model embeds a PFML3 Jinja chat template expecting:
/// - alternating `user`/`assistant` history pairs followed by the raw source text as the last `user` message,
/// - translation controls (`target_lang`, optional `source_lang`, `context`, `glossary`) in `chat_template_kwargs`,
/// - greedy decoding (`temperature: 0.0`) and PFML3 stop tokens.
pub(super) static PROFILE: TranslationProfile = TranslationProfile {
    target: TranslationPromptProfile::Plamo3.target(),
    graph: unused_graph,
    custom_build: Some(build_prompt),
    temperature: 0.0,
    apply_sampling,
    clean_output: clean_plamo3,
};

fn unused_graph(options: &TranslationOptions) -> Result<&PromptNodeGraph, InferenceError> {
    Ok(&options.prompt_graph)
}

fn build_prompt(
    source_text: &str,
    options: &TranslationOptions,
) -> Result<RenderedTranslationPrompt, InferenceError> {
    let mut context = options.prompt_context.clone();
    let input_limit = options
        .context_window_tokens
        .saturating_sub(options.max_tokens) as usize;
    let source = sanitize_plamo_text(source_text);
    let source_tokens = estimated_tokens(&source);

    if options.history_percent == 0 {
        context.recent_turns.clear();
    }

    let base_tokens = source_tokens
        + context_text(&context).map_or(0, |text| estimated_tokens(&text))
        + glossary_tokens(&context);
    let history_budget = if options.history_percent >= 100 {
        input_limit.saturating_sub(base_tokens)
    } else {
        let remaining = input_limit.saturating_sub(base_tokens) as u64;
        (remaining * u64::from(options.history_percent) / 100) as usize
    };

    let mut kept_turns = Vec::new();
    let mut used_history = 0usize;
    for turn in context.recent_turns.iter().rev() {
        let turn_tokens = estimated_tokens(&turn.source_text) + estimated_tokens(&turn.translated_text);
        if used_history + turn_tokens > history_budget {
            break;
        }
        used_history += turn_tokens;
        kept_turns.push(turn.clone());
    }
    kept_turns.reverse();
    context.recent_turns = kept_turns;

    while source_tokens
        + used_history
        + context_text(&context).map_or(0, |text| estimated_tokens(&text))
        + glossary_tokens(&context)
        > input_limit
    {
        if !context.reduce_reference_context() {
            break;
        }
        used_history = context
            .recent_turns
            .iter()
            .map(|turn| estimated_tokens(&turn.source_text) + estimated_tokens(&turn.translated_text))
            .sum();
    }

    let mut messages = Vec::with_capacity(context.recent_turns.len() * 2 + 1);
    for turn in &context.recent_turns {
        let src = sanitize_plamo_text(&turn.source_text);
        let dst = sanitize_plamo_text(&turn.translated_text);
        if !src.is_empty() && !dst.is_empty() {
            messages.push(PromptMessage {
                role: PromptMessageRole::User,
                content: src,
            });
            messages.push(PromptMessage {
                role: PromptMessageRole::Assistant,
                content: dst,
            });
        }
    }
    messages.push(PromptMessage {
        role: PromptMessageRole::User,
        content: source,
    });

    Ok(RenderedTranslationPrompt {
        messages,
        trace: PromptExecutionTrace {
            target: TranslationPromptProfile::Plamo3.target(),
            graph_fingerprint: String::new(),
            nodes: Vec::new(),
        },
        context,
    })
}

fn apply_sampling(payload: &mut Value, options: &TranslationOptions) {
    payload["top_p"] = Value::from(1.0);
    payload["repeat_penalty"] = Value::from(1.0);
    payload["stop"] = json!(STOP_SEQUENCES);

    let mut kwargs = Map::new();
    let target_code = plamo_language_code(&options.target_language);
    if let Some(target) = target_code {
        kwargs.insert("target_lang".into(), Value::from(target));
        // PLaMo's Jinja template requires an explicit target_lang whenever source_lang is set.
        if let Some(source) = plamo_language_code(&options.source_language) {
            kwargs.insert("source_lang".into(), Value::from(source));
        }
    }
    if let Some(ctx) = context_text(&options.prompt_context) {
        kwargs.insert("context".into(), Value::from(ctx));
    }
    let glossary = parse_glossary(&options.prompt_context);
    if !glossary.is_empty() {
        kwargs.insert("glossary".into(), Value::Array(glossary));
    }
    if !kwargs.is_empty() {
        payload["chat_template_kwargs"] = Value::Object(kwargs);
    }
}

fn clean_plamo3(text: &str) -> String {
    let mut cleaned = text;
    for marker in STOP_SEQUENCES {
        if let Some((prefix, _)) = cleaned.split_once(marker) {
            cleaned = prefix;
        }
    }
    clean_openai_compatible(cleaned)
}

/// PLaMo-3's embedded Jinja template rejects `<|plamo:` tokens anywhere in user/context/glossary text.
fn sanitize_plamo_text(text: &str) -> String {
    text.replace("<|plamo:", "").trim().to_owned()
}

fn context_text(context: &TranslationPromptContext) -> Option<String> {
    let surrounding = context.surrounding_source.as_ref()?;
    let mut parts = Vec::new();
    let before = sanitize_plamo_text(&surrounding.before);
    let after = sanitize_plamo_text(&surrounding.after);
    if !before.is_empty() {
        parts.push(before);
    }
    if !after.is_empty() {
        parts.push(after);
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn parse_glossary(context: &TranslationPromptContext) -> Vec<Value> {
    context
        .terminology_rows
        .iter()
        .filter_map(|row| {
            let (source, target) = row.split_once(',')?;
            let source = sanitize_plamo_text(source);
            let target = sanitize_plamo_text(target);
            if source.is_empty()
                || target.is_empty()
                || (source.eq_ignore_ascii_case("source") && target.eq_ignore_ascii_case("target"))
            {
                return None;
            }
            Some(json!({ "source": source, "target": target }))
        })
        .collect()
}

fn glossary_tokens(context: &TranslationPromptContext) -> usize {
    context
        .terminology_rows
        .iter()
        .map(|row| estimated_tokens(row))
        .sum()
}

/// Maps XRTranslate language identifiers to PLaMo-3's strict lowercase BCP-47 subset
/// (2-3 letter primary tag with optional 4-letter script tag, e.g. `zh-hans`, `zh-hant`).
pub(super) fn plamo_language_code(label: &str) -> Option<&'static str> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") || trimmed.contains(',') {
        return None;
    }
    let language = SupportedLanguage::parse(trimmed)?;
    match language.code() {
        "zh" => Some("zh-hans"),
        "zh-TW" => Some("zh-hant"),
        "fil" | "tl" => Some("tl"),
        code @ ("ja" | "en" | "ko" | "ar" | "bg" | "bn" | "de" | "es" | "fa" | "fr" | "gu"
        | "he" | "hi" | "hr" | "hu" | "id" | "it" | "kk" | "km" | "mr" | "ms" | "my" | "nl"
        | "pl" | "ru" | "sk" | "ta" | "te" | "th" | "ur" | "vi") => Some(code),
        _ => None,
    }
}
