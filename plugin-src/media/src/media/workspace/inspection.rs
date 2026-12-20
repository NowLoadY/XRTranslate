//! Scan locally; send locations and counts, never the whole subtitle document.
use super::super::subtitles::SubtitleTimeline;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use unicode_segmentation::UnicodeSegmentation;
use xrtranslate_protocol::SegmentBoundary;

pub(super) const KINDS: &[&str] = &[
    "too_long",
    "untranslated",
    "invalid_timing",
    "multi_sentence",
    "mid_sentence_boundary",
    "short_source",
    "short_translation",
    "repeated_source_boundary",
    "repeated_translation_boundary",
];

#[derive(Serialize)]
struct Finding<'a> {
    cue: &'a str,
    index: usize,
    characters: usize,
    duration_ms: i64,
    problems: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hints: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_index: Option<usize>,
}

fn problems(timeline: &SubtitleTimeline, index: usize, limit: usize) -> Vec<&'static str> {
    let cue = &timeline.cues()[index];
    let mut result = Vec::new();
    if cue.character_count() > limit {
        result.push("too_long");
    }
    if cue
        .translated_text
        .as_deref()
        .is_none_or(|text| text.trim().is_empty())
    {
        result.push("untranslated");
    }
    if cue.start_ms < 0 || timeline.effective_end_at(index) <= cue.start_ms {
        result.push("invalid_timing");
    }
    result
}

pub(super) fn issues(timeline: &SubtitleTimeline, limit: usize) -> Vec<Value> {
    timeline.cues().iter().enumerate().filter_map(|(index, cue)| {
        let problems = problems(timeline, index, limit);
        (!problems.is_empty()).then(|| json!({"cue":cue.id,"index":index,"characters":cue.character_count(),"problems":problems}))
    }).collect()
}

fn words(text: &str) -> Vec<String> {
    text.unicode_words().map(str::to_lowercase).collect()
}

fn substantial_clause(text: &str) -> bool {
    text.unicode_words().take(3).count() >= 3
        || text.chars().filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation()).take(6).count() >= 6
}

fn ends_sentence(text: &str) -> bool {
    let trimmed = text
        .trim()
        .trim_end_matches(['"', '\'', '”', '’', '」', '』', '）', ')', ']']);
    trimmed
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | '?' | '!' | '。' | '？' | '！' | '…'))
}

fn has_substantial_sentence_break(text: &str) -> bool {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (idx, &(byte_pos, ch)) in chars.iter().enumerate() {
        if !matches!(ch, '.' | '?' | '!' | '。' | '？' | '！') {
            continue;
        }
        let prev = idx.checked_sub(1).map(|i| chars[i].1);
        let next = chars.get(idx + 1).map(|&(_, c)| c);
        if ch == '.' {
            if prev == Some('.') || next == Some('.') {
                continue;
            }
            if prev.is_some_and(|c| c.is_ascii_digit()) && next.is_some_and(|c| c.is_ascii_digit())
            {
                continue;
            }
            if !next.is_some_and(char::is_whitespace) {
                continue;
            }
        }
        let before = &text[..byte_pos];
        let after = text[byte_pos + ch.len_utf8()..]
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | '」' | '』' | ')' | '）')
            });
        if substantial_clause(before) && substantial_clause(after) {
            return true;
        }
    }
    false
}

fn repeated_boundary(previous: &[String], current: &[String]) -> bool {
    // Whole Unicode words avoid matching "he" with "the". Bound work per pair.
    (1..=previous.len().min(current.len()).min(32))
        .rev()
        .any(|size| {
            previous[previous.len() - size..] == current[..size]
                && current[..size]
                    .iter()
                    .map(|word| word.chars().count())
                    .sum::<usize>()
                    >= 2
        })
}

pub(super) fn report(
    timeline: &SubtitleTimeline,
    limit: usize,
    revision: u64,
    offset: usize,
    page_size: usize,
    kind: Option<&str>,
) -> Value {
    let mut findings = Vec::new();
    let mut counts = BTreeMap::<&str, usize>::new();
    let mut error_count = 0;
    let mut review_count = 0;
    let mut previous_words = [Vec::new(), Vec::new()];
    for (index, cue) in timeline.cues().iter().enumerate() {
        let end_ms = timeline.effective_end_at(index);
        let duration_ms = end_ms.saturating_sub(cue.start_ms);
        let current_words = [
            words(&cue.original_text),
            words(cue.translated_text.as_deref().unwrap_or("")),
        ];
        let mut hints = Vec::new();
        let internal_break = has_substantial_sentence_break(&cue.original_text);
        if (duration_ms >= 5_500 && internal_break)
            || (duration_ms >= 8_500
                && (current_words[0].len() >= 14
                    || cue.original_text.chars().filter(|c| !c.is_whitespace()).count() >= 32))
        {
            hints.push("multi_sentence");
        }
        let terminal = ends_sentence(&cue.original_text);
        let next_close = timeline
            .cues()
            .get(index + 1)
            .is_some_and(|next| next.start_ms.saturating_sub(end_ms) <= 1_000);
        if !terminal
            && (timeline.metadata_for(&cue.id).boundary == SegmentBoundary::DurationLimit
                || (internal_break && next_close))
        {
            hints.push("mid_sentence_boundary");
        }
        for (words, hint) in current_words
            .iter()
            .zip(["short_source", "short_translation"])
        {
            if (1..=2).contains(&words.len()) {
                hints.push(hint);
            }
        }
        let mut previous_index = None;
        if index > 0
            && cue
                .start_ms
                .saturating_sub(timeline.effective_end_at(index - 1))
                <= 2_000
        {
            for ((previous, current), hint) in previous_words
                .iter()
                .zip(&current_words)
                .zip(["repeated_source_boundary", "repeated_translation_boundary"])
            {
                if repeated_boundary(previous, current) {
                    hints.push(hint);
                    previous_index = Some(index - 1);
                }
            }
        }
        previous_words = current_words;
        let problems = problems(timeline, index, limit);
        error_count += usize::from(!problems.is_empty());
        review_count += usize::from(!hints.is_empty());
        for problem in problems.iter().chain(&hints) {
            *counts.entry(problem).or_default() += 1;
        }
        if problems.is_empty() && hints.is_empty() {
            continue;
        }
        if kind.is_some_and(|kind| !problems.contains(&kind) && !hints.contains(&kind)) {
            continue;
        }
        findings.push(Finding {
            cue: &cue.id,
            index,
            characters: cue.character_count(),
            duration_ms,
            problems,
            hints,
            previous_index,
        });
    }
    let matched = findings.len();
    let page: Vec<_> = findings.into_iter().skip(offset).take(page_size).collect();
    let next = offset.saturating_add(page.len());
    json!({"revision":revision,"cue_count":timeline.count(),"count":error_count,"review_count":review_count,"counts":counts,"matched_count":matched,"issues":page,"next_offset":(next < matched).then_some(next)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_length_index_is_paged_without_text_and_hints_do_not_become_errors() {
        let cues: Vec<_> = (0..2_000)
            .map(|index| {
                json!({
                    "id":format!("cue-{index}"),"start_ms":index*4_000,"end_ms":index*4_000+3_900,
                    "original_text":"Yes.","translated_text":"好的。","speaker_name":null,
                })
            })
            .collect();
        let timeline: SubtitleTimeline =
            serde_json::from_value(json!({"enabled":true,"cues":cues})).unwrap();
        let page = report(&timeline, 200, 3, 1_900, 12, Some("short_source"));
        assert_eq!(page["cue_count"], 2_000);
        assert_eq!(page["count"], 0, "short dialogue is not a structural error");
        assert_eq!(page["matched_count"], 2_000);
        assert_eq!(page["issues"][0]["index"], 1_900);
        assert_eq!(page["issues"].as_array().unwrap().len(), 12);
        assert_eq!(page["next_offset"], 1_912);
        assert!(!page.to_string().contains("original_text"));
        assert!(!page.to_string().contains("translated_text"));
        assert!(page.to_string().len() < 8_000);
        assert!(issues(&timeline, 200).is_empty());

        assert!(repeated_boundary(
            &words("We crossed the bridge."),
            &words("THE bridge was quiet.")
        ));
        assert!(repeated_boundary(
            &words("我们走到桥上。"),
            &words("桥上没有人。")
        ));
        assert!(!repeated_boundary(
            &words("I spoke with he"),
            &words("the next day")
        ));
        let mut cue = timeline.cues()[1].clone();
        cue.original_text = "A very long subtitle ".repeat(30);
        let mut timeline = timeline;
        timeline.edit_cue(cue).unwrap();
        let long = report(&timeline, 200, 4, 0, 12, Some("too_long"));
        assert_eq!(long["count"], 1);
        assert_eq!(long["matched_count"], 1);
        assert_eq!(long["issues"][0]["index"], 1);
    }

    #[test]
    fn flags_multi_sentence_pacing_and_mid_sentence_straddles_as_hints() {
        use crate::media::subtitles::SubtitleMetadata;

        let mut timeline: SubtitleTimeline = serde_json::from_value(json!({
            "enabled": true,
            "cues": [
                {
                    "id": "cue-0",
                    "start_ms": 0,
                    "end_ms": 7_200,
                    "original_text": "The joints have no motors inside. Everything moves through tendons in the frame",
                    "translated_text": "关节内部甚至没有电机。所有动作都通过机身肌腱驱动",
                },
                {
                    "id": "cue-1",
                    "start_ms": 7_240,
                    "end_ms": 11_000,
                    "original_text": "which makes the whole robot completely compliant.",
                    "translated_text": "这让整台机器人具备完全的柔顺性。",
                }
            ]
        }))
        .unwrap();
        let cue = timeline.cues()[0].clone();
        timeline.add_cue_with_metadata(
            cue,
            SubtitleMetadata {
                boundary: SegmentBoundary::DurationLimit,
                ..SubtitleMetadata::default()
            },
        );
        let multi = report(&timeline, 200, 1, 0, 12, Some("multi_sentence"));
        assert_eq!(multi["count"], 0);
        assert_eq!(multi["matched_count"], 1);
        assert_eq!(multi["issues"][0]["cue"], "cue-0");
        assert_eq!(multi["issues"][0]["duration_ms"], 7_200);

        let straddle = report(&timeline, 200, 1, 0, 12, Some("mid_sentence_boundary"));
        assert_eq!(straddle["matched_count"], 1);
        assert_eq!(straddle["issues"][0]["cue"], "cue-0");
    }
}
