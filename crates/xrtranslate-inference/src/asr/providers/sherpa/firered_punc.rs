//! CPU ONNX punctuation and casing restoration for `FireRedASR2-AED` (`FireRedPunc`).
//!
//! `FireRedASR2-AED` is a pure acoustic encoder-decoder whose vocabulary omits
//! punctuation and uses uppercase-only Latin subwords plus control tags such as
//! `<sil>`. `FireRedPunc` (12-layer Chinese-LERT token classifier) restores
//! `{，, 。, ？, ！}` in a few milliseconds on CPU without consuming GPU VRAM.

use std::{fs, path::Path};

use ndarray::Array2;
use ort::{
    session::{Session, builder::GraphOptimizationLevel},
    value::Value,
};
use tokenizers::Tokenizer;

/// Maximum content tokens per BERT forward pass (`512 - 1` for prepended `[CLS]`).
const MAX_CONTENT_TOKENS: usize = 511;

pub(super) struct FireRedPunc {
    session: Session,
    tokenizer: Tokenizer,
    labels: Vec<String>,
    cls_id: i64,
}

impl FireRedPunc {
    pub(super) fn load(
        graph_path: &Path,
        tokenizer_path: &Path,
        dict_path: &Path,
    ) -> Result<Self, String> {
        let labels = parse_out_dict(dict_path)?;
        if labels.len() < 2 {
            return Err(format!(
                "FireRedPunc dictionary {} must contain at least 2 classes",
                dict_path.display()
            ));
        }
        let tokenizer = Tokenizer::from_file(tokenizer_path).map_err(|error| {
            format!(
                "cannot load FireRedPunc tokenizer {}: {error}",
                tokenizer_path.display()
            )
        })?;
        let cls_id = i64::from(tokenizer.token_to_id("[CLS]").unwrap_or(101));
        let session = Session::builder()
            .map_err(|error| format!("cannot initialize ONNX Runtime for FireRedPunc: {error}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|error| format!("cannot configure FireRedPunc graph optimization: {error}"))?
            .with_intra_threads(2)
            .map_err(|error| format!("cannot configure FireRedPunc CPU threads: {error}"))?
            .commit_from_file(graph_path)
            .map_err(|error| {
                format!(
                    "cannot load FireRedPunc ONNX graph {}: {error}",
                    graph_path.display()
                )
            })?;
        Ok(Self {
            session,
            tokenizer,
            labels,
            cls_id,
        })
    }

    /// Strips `<sil>` / control tags, runs `FireRedPunc` token classification,
    /// and formats natural Chinese/English punctuation and sentence casing.
    pub(super) fn restore(&mut self, raw_text: &str) -> Result<String, String> {
        let stripped = strip_firered_special_tokens(raw_text);
        if stripped.is_empty() {
            return Ok(String::new());
        }
        let prepared = normalize_unpunctuated_input(&stripped);
        if prepared.is_empty() {
            return Ok(String::new());
        }
        let encoding = self
            .tokenizer
            .encode(prepared.as_str(), false)
            .map_err(|error| format!("FireRedPunc tokenization failed: {error}"))?;
        let ids = encoding.get_ids();
        let tokens = encoding.get_tokens();
        let offsets = encoding.get_offsets();
        if ids.is_empty() {
            return Ok(apply_english_casing(&stripped));
        }

        let num_classes = self.labels.len();
        let mut preds = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(MAX_CONTENT_TOKENS) {
            let seq_len = chunk.len() + 1;
            let mut input_ids = Vec::with_capacity(seq_len);
            input_ids.push(self.cls_id);
            input_ids.extend(chunk.iter().map(|&id| i64::from(id)));
            let attention_mask = vec![1_i64; seq_len];

            let ids_array = Array2::from_shape_vec((1, seq_len), input_ids)
                .map_err(|error| format!("invalid FireRedPunc input_ids shape: {error}"))?;
            let mask_array = Array2::from_shape_vec((1, seq_len), attention_mask)
                .map_err(|error| format!("invalid FireRedPunc attention_mask shape: {error}"))?;
            let ids_value = Value::from_array(ids_array)
                .map_err(|error| format!("cannot create FireRedPunc input_ids tensor: {error}"))?;
            let mask_value = Value::from_array(mask_array).map_err(|error| {
                format!("cannot create FireRedPunc attention_mask tensor: {error}")
            })?;

            let outputs = self
                .session
                .run(ort::inputs![
                    "input_ids" => ids_value,
                    "attention_mask" => mask_value,
                ])
                .map_err(|error| format!("FireRedPunc inference failed: {error}"))?;
            let (shape, logits) = outputs["logits"]
                .try_extract_tensor::<f32>()
                .map_err(|error| format!("cannot extract FireRedPunc logits: {error}"))?;
            let classes = shape
                .as_ref()
                .get(2)
                .copied()
                .and_then(|dim| usize::try_from(dim).ok())
                .unwrap_or(num_classes);
            if logits.len() < chunk.len() * classes {
                return Err(format!(
                    "FireRedPunc logits shorter than expected: got {}, expected {} * {}",
                    logits.len(),
                    chunk.len(),
                    classes
                ));
            }
            for step in 0..chunk.len() {
                let row = &logits[step * classes..(step + 1) * classes];
                let best = row
                    .iter()
                    .take(num_classes.min(classes))
                    .enumerate()
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))
                    .map_or(0, |(idx, _)| idx);
                preds.push(best);
            }
        }

        let punctuated = assemble_punctuated_text(&prepared, tokens, offsets, &preds, &self.labels);
        Ok(apply_english_casing(&punctuated))
    }
}

fn parse_out_dict(path: &Path) -> Result<Vec<String>, String> {
    let content = fs::read_to_string(path)
        .map_err(|error| format!("cannot read FireRedPunc out_dict {}: {error}", path.display()))?;
    let mut labels = Vec::new();
    for (line_idx, raw_line) in content.lines().enumerate() {
        let parts: Vec<&str> = raw_line.split_whitespace().collect();
        let (word, index) = match parts.as_slice() {
            [word, idx, ..] => {
                let parsed = idx.parse::<usize>().map_err(|error| {
                    format!(
                        "invalid class index in {}:{}: {error}",
                        path.display(),
                        line_idx + 1
                    )
                })?;
                (*word, parsed)
            }
            [word] => (*word, line_idx),
            [] => ("<space>", line_idx),
        };
        if index != labels.len() {
            return Err(format!(
                "non-contiguous class index {index} at {}:{}",
                path.display(),
                line_idx + 1
            ));
        }
        labels.push(if word == "<space>" {
            String::new()
        } else {
            word.to_owned()
        });
    }
    Ok(labels)
}

/// Removes FireRedASR2-AED control/dialect tags such as `<sil>`, `<unk>`, `<zh>`,
/// `<en>`, `<yue>`, etc., and collapses redundant whitespace.
pub(super) fn strip_firered_special_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>')
        {
            let inner = &bytes[i + 1..i + 1 + rel_end];
            if !inner.is_empty()
                && inner
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'/')
            {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                i += rel_end + 2;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Matches upstream `_remove_punc_and_fix_space`: removes pre-existing sentence
/// punctuation, drops unnecessary spaces adjacent to CJK characters, and
/// lowercases all-caps Latin text so WordPiece tokenization is clean.
fn normalize_unpunctuated_input(text: &str) -> String {
    let has_upper = text.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = text.bytes().any(|b| b.is_ascii_lowercase());
    let cased = if has_upper && !has_lower {
        text.to_ascii_lowercase()
    } else {
        text.to_owned()
    };

    let mut chars: Vec<char> = Vec::with_capacity(cased.len());
    for ch in cased.chars() {
        if matches!(ch, '，' | '。' | '？' | '！' | ',' | '.' | '?' | '!') || ch.is_whitespace() {
            if chars.last().is_some_and(|&prev| prev != ' ') {
                chars.push(' ');
            }
        } else {
            chars.push(ch);
        }
    }
    while chars.last() == Some(&' ') {
        chars.pop();
    }

    // Remove spaces adjacent to CJK characters while keeping spaces between Latin words.
    let mut out = String::with_capacity(chars.len());
    for idx in 0..chars.len() {
        let ch = chars[idx];
        if ch == ' ' {
            let prev_cjk = idx > 0 && is_cjk(chars[idx - 1]);
            let next_cjk = idx + 1 < chars.len() && is_cjk(chars[idx + 1]);
            if prev_cjk || next_cjk {
                continue;
            }
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

struct WordGroup<'a> {
    text: &'a str,
    start: usize,
    end: usize,
    pred: usize,
}

fn assemble_punctuated_text(
    prepared: &str,
    tokens: &[String],
    offsets: &[(usize, usize)],
    preds: &[usize],
    labels: &[String],
) -> String {
    let len = tokens.len().min(offsets.len()).min(preds.len());
    if len == 0 {
        return prepared.to_owned();
    }

    // Group subwords (`##...`) and contiguous contractions (`don't`, `i'm`) so
    // punctuation is only placed at whole-word boundaries while preserving exact
    // original slices (including any `[UNK]` characters).
    let mut groups: Vec<WordGroup<'_>> = Vec::with_capacity(len);
    let mut i = 0;
    while i < len {
        let (start, mut end) = offsets[i];
        let mut pred = preds[i];
        let mut j = i + 1;
        while j < len {
            let (next_start, next_end) = offsets[j];
            let next_tok = tokens[j].as_str();
            let prev_tok = tokens[j - 1].as_str();
            let prev_slice = &prepared[offsets[j - 1].0..offsets[j - 1].1];
            let next_slice = &prepared[next_start..next_end];
            let contiguous = end == next_start;
            let same_word = next_tok.starts_with("##")
                || (contiguous && (prev_slice == "'" || next_slice == "'" || prev_tok == "'" || next_tok == "'"))
                || (contiguous && is_ascii_word(prev_slice) && is_ascii_word(next_slice));
            if !same_word {
                break;
            }
            end = next_end.max(end);
            pred = preds[j];
            j += 1;
        }
        if end > start && end <= prepared.len() {
            groups.push(WordGroup {
                text: &prepared[start..end],
                start,
                end,
                pred,
            });
        }
        i = j;
    }

    let mut out = String::with_capacity(prepared.len() + groups.len() * 2);
    let mut prev_had_punc = false;
    let mut prev_punc_ascii = false;

    for (idx, group) in groups.iter().enumerate() {
        if idx > 0 {
            let prev = &groups[idx - 1];
            if !prev_had_punc {
                let had_space = prepared[prev.end..group.start]
                    .chars()
                    .any(char::is_whitespace);
                let both_latin = ends_with_ascii_word(prev.text) && starts_with_ascii_word(group.text);
                if had_space || both_latin {
                    out.push(' ');
                }
            } else if prev_punc_ascii {
                out.push(' ');
            }
        }

        out.push_str(group.text);

        let tag = labels.get(group.pred).map_or("", String::as_str);
        if tag.is_empty() {
            prev_had_punc = false;
            prev_punc_ascii = false;
        } else {
            let next_is_latin_or_end = groups
                .get(idx + 1)
                .is_none_or(|next| starts_with_ascii_word(next.text));
            let use_ascii = ends_with_ascii_word(group.text) && next_is_latin_or_end;
            if use_ascii {
                out.push(to_ascii_punc(tag));
                prev_punc_ascii = true;
            } else {
                out.push_str(tag);
                prev_punc_ascii = false;
            }
            prev_had_punc = true;
        }
    }

    out
}

fn to_ascii_punc(tag: &str) -> char {
    match tag {
        "，" => ',',
        "。" => '.',
        "？" => '?',
        "！" => '!',
        _ => '.',
    }
}

/// Applies sentence-initial capitalization after `.` / `?` / `!` / `。` / `？` / `！`
/// and capitalizes standalone English pronoun `I` and its contractions.
pub(super) fn apply_english_casing(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
    let base = if has_upper && !has_lower {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    };
    // Preserve intentional mixed-case text if already present.
    if has_upper && has_lower {
        return base;
    }

    let mut out = String::with_capacity(base.len());
    let bytes = base.as_bytes();
    let mut cap_next_alpha = base.chars().next().is_some_and(|ch| ch.is_ascii_alphabetic());

    let mut i = 0;
    while i < base.len() {
        let ch = base[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();

        if matches!(ch, '.' | '?' | '!' | '。' | '？' | '！') {
            out.push(ch);
            cap_next_alpha = true;
            i += ch_len;
            continue;
        }

        if cap_next_alpha {
            if ch.is_ascii_alphabetic() {
                out.push(ch.to_ascii_uppercase());
                cap_next_alpha = false;
                i += ch_len;
                continue;
            } else if !ch.is_whitespace() && !matches!(ch, '"' | '\'' | '(' | '[') {
                // e.g. CJK character starts the sentence -> don't capitalize a later mid-sentence English word.
                cap_next_alpha = false;
            }
        }

        if ch == 'i' {
            let prev_is_word =
                i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'\'');
            let rest = &base[i + 1..];
            let next_boundary = rest.is_empty()
                || (!rest.as_bytes()[0].is_ascii_alphanumeric() && rest.as_bytes()[0] != b'\'')
                || (rest.starts_with("'m")
                    && !rest.as_bytes().get(2).is_some_and(u8::is_ascii_alphanumeric))
                || (rest.starts_with("'d")
                    && !rest.as_bytes().get(2).is_some_and(u8::is_ascii_alphanumeric))
                || (rest.starts_with("'ve")
                    && !rest.as_bytes().get(3).is_some_and(u8::is_ascii_alphanumeric))
                || (rest.starts_with("'ll")
                    && !rest.as_bytes().get(3).is_some_and(u8::is_ascii_alphanumeric));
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

fn is_ascii_word(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn starts_with_ascii_word(s: &str) -> bool {
    s.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'\'')
}

fn ends_with_ascii_word(s: &str) -> bool {
    s.bytes()
        .next_back()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'\'')
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{31f0}'..='\u{31ff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{3134f}'
    )
}
