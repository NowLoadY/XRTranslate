//! Exact source partitioning shared by subtitle tools; local code owns timing.
use super::subtitles::SubtitleCue;
#[cfg(test)]
use super::subtitles::SubtitleTimeline;
use unicode_segmentation::UnicodeSegmentation;
const MIN_CUE_MS: i64 = 1_000;
const MIN_INTERACTIVE_PART_MS: i64 = 500;
const MAX_PARTS: usize = 16;

/// Split a draft cue into two parts at the user's caret or natural sentence/clause midpoint.
pub(super) fn interactive_split(
    cue: &SubtitleCue,
    end_ms: i64,
    cursor_chars: Option<usize>,
) -> Option<[SubtitleCue; 2]> {
    let duration = end_ms.checked_sub(cue.start_ms)?;
    if cue.start_ms < 0 || duration < MIN_INTERACTIVE_PART_MS * 2 {
        return None;
    }
    let raw = cue.original_text.as_str();
    let total_chars = raw.chars().count();
    let split_byte = if let Some(cursor) = cursor_chars.filter(|&c| c > 0 && c < total_chars) {
        let target_byte = raw
            .char_indices()
            .nth(cursor)
            .map_or(raw.len(), |(idx, _)| idx);
        snap_split_boundary(raw, target_byte)?
    } else {
        natural_midpoint_boundary(raw)?
    };
    let left_orig = super::subtitles::normalize_cue_text(&raw[..split_byte]);
    let right_orig = super::subtitles::normalize_cue_text(&raw[split_byte..]);
    if left_orig.is_empty() || right_orig.is_empty() {
        return None;
    }
    let w1 = left_orig
        .chars()
        .filter(|c| !c.is_whitespace())
        .count()
        .max(1) as i128;
    let w2 = right_orig
        .chars()
        .filter(|c| !c.is_whitespace())
        .count()
        .max(1) as i128;
    let mid_ms = (cue.start_ms + (duration as i128 * w1 / (w1 + w2)) as i64).clamp(
        cue.start_ms + MIN_INTERACTIVE_PART_MS,
        end_ms - MIN_INTERACTIVE_PART_MS,
    );
    let (left_trans, right_trans) = cue
        .translated_text
        .as_deref()
        .map(super::subtitles::normalize_cue_text)
        .and_then(|text| {
            let lines: Vec<_> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            (lines.len() == 2).then(|| (Some(lines[0].to_owned()), Some(lines[1].to_owned())))
        })
        .unwrap_or((None, None));

    Some([
        SubtitleCue {
            id: uuid::Uuid::new_v4().to_string(),
            start_ms: cue.start_ms,
            end_ms: mid_ms,
            original_text: left_orig,
            translated_text: left_trans,
            ..cue.clone()
        },
        SubtitleCue {
            id: uuid::Uuid::new_v4().to_string(),
            start_ms: mid_ms,
            end_ms,
            original_text: right_orig,
            translated_text: right_trans,
            ..cue.clone()
        },
    ])
}

fn valid_split_sides(raw: &str, byte_idx: usize) -> bool {
    raw.get(..byte_idx)
        .is_some_and(|left| !left.trim().is_empty())
        && raw
            .get(byte_idx..)
            .is_some_and(|right| !right.trim().is_empty())
}

fn snap_split_boundary(raw: &str, target_byte: usize) -> Option<usize> {
    let boundaries: Vec<usize> = raw
        .split_word_bound_indices()
        .map(|(idx, _)| idx)
        .chain(std::iter::once(raw.len()))
        .filter(|&idx| valid_split_sides(raw, idx))
        .collect();
    boundaries
        .into_iter()
        .min_by_key(|&idx| idx.abs_diff(target_byte))
}

fn natural_midpoint_boundary(raw: &str) -> Option<usize> {
    let mid_byte = {
        let total = raw.chars().count();
        raw.char_indices()
            .nth(total / 2)
            .map_or(raw.len() / 2, |(idx, _)| idx)
    };
    let newline_candidates: Vec<usize> = raw
        .match_indices('\n')
        .map(|(idx, _)| idx)
        .filter(|&idx| valid_split_sides(raw, idx))
        .collect();
    if let Some(best) = newline_candidates
        .into_iter()
        .min_by_key(|&idx| idx.abs_diff(mid_byte))
    {
        return Some(best);
    }
    for punct_set in [
        &['.', '!', '?', '。', '！', '？', '…', ';', '；'][..],
        &[',', '，', '、', ':', '：', '—'][..],
    ] {
        let candidates: Vec<usize> = raw
            .char_indices()
            .filter_map(|(idx, ch)| {
                punct_set.contains(&ch).then(|| {
                    let mut end = idx + ch.len_utf8();
                    while let Some(next) = raw[end..].chars().next() {
                        if matches!(next, '"' | '\'' | '”' | '’' | ')' | '）' | '」' | '』') {
                            end += next.len_utf8();
                        } else {
                            break;
                        }
                    }
                    end
                })
            })
            .filter(|&idx| valid_split_sides(raw, idx))
            .collect();
        if let Some(best) = candidates
            .into_iter()
            .min_by_key(|&idx| idx.abs_diff(mid_byte))
        {
            return Some(best);
        }
    }
    let ws_candidates: Vec<usize> = raw
        .char_indices()
        .filter_map(|(idx, ch)| ch.is_whitespace().then_some(idx))
        .filter(|&idx| valid_split_sides(raw, idx))
        .collect();
    if let Some(best) = ws_candidates
        .into_iter()
        .min_by_key(|&idx| idx.abs_diff(mid_byte))
    {
        return Some(best);
    }
    snap_split_boundary(raw, mid_byte)
}

/// Accept only an exact partition, never replacement wording or model timings.
pub(super) fn validated_split(
    cue: &SubtitleCue,
    end_ms: i64,
    parts: &[&str],
) -> Option<Vec<SubtitleCue>> {
    let duration = end_ms.checked_sub(cue.start_ms)?;
    if cue.start_ms < 0
        || !(2..=MAX_PARTS).contains(&parts.len())
        || duration < MIN_CUE_MS * parts.len() as i64
    {
        return None;
    }
    let source = cue.original_text.trim();
    let boundaries: Vec<_> = source
        .split_word_bound_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(source.len()))
        .collect();
    let mut offset = 0;
    let mut weights = Vec::with_capacity(parts.len());
    for part in parts {
        let part = part.trim();
        let rest = source.get(offset..)?.trim_start();
        offset = source.len() - rest.len();
        if part.is_empty()
            || !part.chars().any(char::is_alphanumeric)
            || !rest.starts_with(part)
            || boundaries.binary_search(&offset).is_err()
        {
            return None;
        }
        offset += part.len();
        if boundaries.binary_search(&offset).is_err() {
            return None;
        }
        weights.push(part.chars().filter(|c| !c.is_whitespace()).count() as i128);
    }
    if !source.get(offset..)?.trim().is_empty() {
        return None;
    }
    let total: i128 = weights.iter().sum();
    let mut consumed = 0;
    let mut start_ms = cue.start_ms;
    let mut result = Vec::with_capacity(parts.len());
    for (part, weight) in parts.iter().zip(weights) {
        consumed += weight;
        let end_ms = cue.start_ms + (duration as i128 * consumed / total) as i64;
        if end_ms - start_ms < MIN_CUE_MS {
            return None;
        }
        result.push(SubtitleCue {
            id: uuid::Uuid::new_v4().to_string(),
            start_ms,
            end_ms,
            original_text: part.trim().into(),
            translated_text: None,
            ..cue.clone()
        });
        start_ms = end_ms;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xrtranslate_protocol::SegmentTiming;

    fn timeline(text: &str) -> SubtitleTimeline {
        SubtitleTimeline::parse(&format!(
            "WEBVTT\n\ncaption\n00:00:01.000 --> 00:00:13.000 align:start\n{text}\n"
        ))
        .unwrap()
    }

    #[test]
    fn split_preserves_source_coverage_timing_and_export_settings() {
        let mut timeline = timeline("One. Two. Three.");
        timeline.set_translation("srt_0", "一。二。三。".into(), "en", "zh");
        let source = &timeline.cues()[0];
        let parts = validated_split(source, 13_000, &["One. Two.", "Three."]).unwrap();
        assert_eq!((parts[0].start_ms, parts[0].end_ms), (1_000, 7_857));
        assert_eq!((parts[1].start_ms, parts[1].end_ms), (7_857, 13_000));
        assert_ne!(parts[0].id, parts[1].id);
        assert!(
            parts
                .iter()
                .all(|cue| cue.translated_text.is_none() && cue.source_language == "en")
        );
        timeline.replace_split(0, parts);
        assert!(timeline.cues().iter().all(|cue| {
            let metadata = timeline.metadata_for(&cue.id);
            metadata.timing == SegmentTiming::EstimatedTextPartition
                && metadata.finalized
                && !metadata.revisable
        }));
        let vtt = timeline.export_vtt();
        assert_eq!(vtt.matches("align:start").count(), 2);
        let roundtrip = SubtitleTimeline::parse(&vtt).unwrap();
        assert_eq!(
            roundtrip
                .cues()
                .iter()
                .map(|cue| cue.original_text.as_str())
                .collect::<Vec<_>>(),
            ["One. Two.", "Three."]
        );
        assert_eq!(roundtrip.cues()[1].end_ms, 13_000);
        assert_eq!(
            SubtitleTimeline::parse(&timeline.export_srt())
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn rejects_rewrites_omissions_duplicates_word_splits_and_impossible_timings() {
        let timeline = timeline("Test 12 robots. Then deploy.");
        let source = &timeline.cues()[0];
        for parts in [
            &["Test twelve robots.", "Then deploy."][..],
            &["Test 12 robots.", "deploy."],
            &["Test 12 robots.", "Test 12 robots."],
            &["Test 12 rob", "ots. Then deploy."],
            &["Test 12 robots. Then deploy."],
            &["", "Test 12 robots. Then deploy."],
        ] {
            assert!(
                validated_split(source, 13_000, parts).is_none(),
                "{parts:?}"
            );
        }
        let parts = &["Test 12 robots.", "Then deploy."];
        assert!(validated_split(source, 13_000, parts).is_some());
        assert!(validated_split(source, 2_900, parts).is_none());
        let mut unicode = source.clone();
        unicode.original_text = "Cafe\u{301} is open. 欢迎光临。".into();
        assert!(
            validated_split(&unicode, 13_000, &["Cafe", "\u{301} is open. 欢迎光临。"]).is_none()
        );
        assert!(
            validated_split(&unicode, 13_000, &["Cafe\u{301} is open.", "欢迎光临。"]).is_some()
        );
    }

    #[test]
    fn interactive_split_uses_cursor_or_natural_midpoint_and_splits_two_line_translations() {
        let mut timeline = timeline("First sentence. Second sentence.");
        timeline.set_translation("srt_0", "第一句。\n第二句。".into(), "en", "zh");
        let source = &timeline.cues()[0];
        let auto_parts = interactive_split(source, 13_000, None).unwrap();
        assert_eq!(auto_parts[0].original_text, "First sentence.");
        assert_eq!(auto_parts[1].original_text, "Second sentence.");
        assert_eq!(auto_parts[0].translated_text.as_deref(), Some("第一句。"));
        assert_eq!(auto_parts[1].translated_text.as_deref(), Some("第二句。"));
        assert_eq!(auto_parts[0].start_ms, 1_000);
        assert_eq!(auto_parts[0].end_ms, auto_parts[1].start_ms);
        assert_eq!(auto_parts[1].end_ms, 13_000);

        let mut mid_word = source.clone();
        mid_word.original_text = "Hello world again".into();
        mid_word.translated_text = Some("单行译文不强行切分".into());
        // Caret inside "world" snaps to the nearest word boundary instead of splitting a word.
        let snapped = interactive_split(&mid_word, 5_000, Some(7)).unwrap();
        assert_eq!(snapped[0].original_text, "Hello");
        assert_eq!(snapped[1].original_text, "world again");
        assert!(snapped[0].translated_text.is_none());
        assert!(snapped[1].translated_text.is_none());
    }
}
