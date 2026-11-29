mod formats;
pub use xrtranslate_client_core::playback::SubtitleStyle;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use xrtranslate_protocol::{SegmentBoundary, SegmentTiming};

pub(super) const SUBTITLE_CHAR_LIMIT_RANGE: std::ops::RangeInclusive<usize> = 20..=2_000;

pub(super) fn default_subtitle_char_limit() -> usize {
    200
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleCue {
    pub id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker_name: Option<String>,
    pub original_text: String,
    pub translated_text: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_language: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_language: String,
}

impl SubtitleCue {
    pub(super) fn export_text(&self) -> String {
        let original = normalize_cue_text(&self.original_text);
        let translated = normalize_cue_text(self.translated_text.as_deref().unwrap_or_default());
        if translated.is_empty() || translated == original {
            original
        } else if original.is_empty() {
            translated
        } else {
            format!("{original}\n{translated}")
        }
    }

    /// Count the exported bilingual text, including spaces and punctuation but
    /// excluding line separators. Never count UTF-8 bytes as characters.
    pub(super) fn character_count(&self) -> usize {
        self.export_text().chars().filter(|c| *c != '\n').count()
    }

    pub(super) fn normalize_text(&mut self) {
        self.original_text = normalize_cue_text(&self.original_text);
        self.translated_text = self
            .translated_text
            .as_deref()
            .map(normalize_cue_text)
            .filter(|text| !text.is_empty());
    }

    pub fn playback_text(&self) -> String {
        let original = playback_line(&self.original_text, &self.source_language);
        match self.translated_text.as_deref() {
            Some(translated)
                if translated != self.original_text && !translated.trim().is_empty() =>
            {
                format!(
                    "{original}\n{}",
                    playback_line(translated, &self.target_language)
                )
            }
            _ => original.to_owned(),
        }
    }
}

/// Paragraph separators are not part of a subtitle cue. Keep meaningful line
/// breaks, with one rule shared by generation, editing, persistence and export.
pub(super) fn normalize_cue_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn playback_line<'a>(text: &'a str, language: &str) -> &'a str {
    let text = text.trim();
    let chinese = language
        .split(['-', '_'])
        .next()
        .is_some_and(|code| code.eq_ignore_ascii_case("zh"));
    if chinese {
        // Presentation only: retain sentence boundaries in the editable source.
        if let Some(sentence) = text.strip_suffix('。') {
            return sentence.trim_end();
        }
        if !text.ends_with("..")
            && let Some(sentence) = text.strip_suffix('.')
        {
            return sentence.trim_end();
        }
    }
    text
}

#[cfg(test)]
mod text_normalization_tests {
    use super::*;

    #[test]
    fn length_check_counts_the_exported_bilingual_body() {
        let mut cue = SubtitleTimeline::parse("1\n00:00:00,000 --> 00:00:04,000\nHello.\n")
            .unwrap()
            .cues()[0]
            .clone();
        cue.original_text = " Hello.\r\n\r\nWorld! ".into();
        cue.translated_text = Some(" 你好。\n\n世界！ ".into());
        assert_eq!(cue.export_text(), "Hello.\nWorld!\n你好。\n世界！");
        assert_eq!(cue.character_count(), 18);
        cue.translated_text = Some("Hello.\nWorld!".into());
        assert_eq!(cue.character_count(), 12);
        cue.original_text = "测试 🧪".into();
        cue.translated_text = None;
        assert_eq!(cue.character_count(), 4);
    }

    #[test]
    fn cue_updates_refinement_and_edits_store_normalized_text() {
        let mut timeline =
            SubtitleTimeline::parse("1\n00:00:01,000 --> 00:00:02,000\nFirst.\n").unwrap();
        let mut cue = timeline.cues()[0].clone();
        cue.original_text = "First.\r\n\r\nSecond.".into();
        cue.translated_text = Some("第一句。\n \n第二句。".into());
        assert!(timeline.add_cue_with_metadata(cue.clone(), SubtitleMetadata::authored()));
        assert_eq!(timeline.cues()[0].original_text, "First.\nSecond.");
        assert_eq!(
            timeline.cues()[0].translated_text.as_deref(),
            Some("第一句。\n第二句。")
        );
        assert!(!timeline.add_cue_with_metadata(cue.clone(), SubtitleMetadata::authored()));

        cue.original_text = "Refined.\r\rSentence.".into();
        timeline.replace_refined(0..1, vec![cue.clone()]);
        assert_eq!(timeline.cues()[0].original_text, "Refined.\nSentence.");
        cue.original_text = "Edited.\n\nSentence.".into();
        timeline.edit_cue(cue).unwrap();
        assert_eq!(timeline.cues()[0].original_text, "Edited.\nSentence.");
        timeline.set_translation("srt_0", "\r\n \n".into(), "en", "zh");
        assert!(timeline.cues()[0].translated_text.is_none());
    }
}

#[cfg(test)]
mod playback_tests {
    use super::playback_line;

    #[test]
    fn chinese_playback_omits_full_stops_but_preserves_other_punctuation() {
        for (text, language, expected) in [
            ("你好，世界。 ", "zh", "你好，世界"),
            ("第一句。第二句。", "zh-CN", "第一句。第二句"),
            ("完成了.", "zh_Hans", "完成了"),
            ("完成了。", "ZH-TW", "完成了"),
            ("真的吗？", "zh", "真的吗？"),
            ("太好了！", "zh", "太好了！"),
            ("稍等……", "zh", "稍等……"),
            ("稍等...", "zh", "稍等..."),
            ("版本 3.14", "zh", "版本 3.14"),
            ("Hello.", "en", "Hello."),
            ("こんにちは。", "ja", "こんにちは。"),
        ] {
            assert_eq!(playback_line(text, language), expected);
        }
    }
}

/// Neutral translation facts converted into a player-owned subtitle cue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslationCueInput {
    pub turn_id: String,
    pub segment_index: u32,
    pub stream_id: Option<u64>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker_id: String,
    pub source: String,
    pub translated: String,
    pub source_language: String,
    pub target_language: String,
    pub timing: SegmentTiming,
    pub boundary: SegmentBoundary,
    pub revisable: bool,
    pub finalized: bool,
}

/// Applies player subtitle identity and presentation metadata to a generic
/// translation result. Audio-source/session ownership decisions stay in host
/// coordination; this function is deterministic and platform-independent.
pub fn cue_from_translation(input: TranslationCueInput) -> (SubtitleCue, SubtitleMetadata) {
    let id = if !input.turn_id.is_empty() {
        let turn = format!("turn_{}_segment_{}", input.turn_id, input.segment_index);
        match input.stream_id {
            Some(stream) => format!("stream_{stream}_{turn}"),
            None => turn,
        }
    } else if let Some(stream_id) = input.stream_id {
        format!("stream_{}_{}", stream_id, input.start_ms)
    } else {
        format!("cue_{}", input.start_ms)
    };
    let speaker_name = (!input.speaker_id.is_empty()).then_some(input.speaker_id);
    let metadata = SubtitleMetadata {
        timing: input.timing,
        boundary: input.boundary,
        revisable: input.revisable,
        finalized: input.finalized,
    };
    (
        SubtitleCue {
            id,
            start_ms: input.start_ms,
            end_ms: input.end_ms,
            speaker_name,
            original_text: normalize_cue_text(&input.source),
            translated_text: Some(normalize_cue_text(&input.translated))
                .filter(|text| !text.is_empty()),
            source_language: input.source_language,
            target_language: input.target_language,
        },
        metadata,
    )
}

/// Generic recognition metadata used to turn a transcript window into a
/// display cue. It deliberately contains no player-specific or backend-model
/// details, so other subtitle-producing plugins can apply their own policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleMetadata {
    pub timing: SegmentTiming,
    pub boundary: SegmentBoundary,
    pub revisable: bool,
    pub finalized: bool,
}

impl SubtitleMetadata {
    pub const fn authored() -> Self {
        Self {
            timing: SegmentTiming::Authored,
            boundary: SegmentBoundary::InputBoundary,
            revisable: false,
            finalized: true,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SubtitleTimeline {
    cues: Vec<SubtitleCue>,
    #[serde(default)]
    metadata: BTreeMap<String, SubtitleMetadata>,
    #[serde(skip)]
    snapshot_cues: BTreeMap<u64, BTreeSet<String>>,
    #[serde(default)]
    origins: BTreeMap<String, formats::CueOrigin>,
    #[serde(skip)]
    revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    vtt_prelude: Vec<String>,
    pub enabled: bool,
}

impl SubtitleTimeline {
    pub(super) fn normalize_text(&mut self) {
        for cue in &mut self.cues {
            cue.normalize_text();
        }
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn new() -> Self {
        Self {
            cues: Vec::new(),
            metadata: BTreeMap::new(),
            snapshot_cues: BTreeMap::new(),
            origins: BTreeMap::new(),
            revision: 0,
            vtt_prelude: Vec::new(),
            enabled: true,
        }
    }

    pub(super) fn replace(&mut self, mut timeline: Self) {
        timeline.revision = self.revision.wrapping_add(1);
        *self = timeline;
    }

    pub fn clear(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.vtt_prelude.clear();
        self.origins.clear();
        self.cues.clear();
        self.metadata.clear();
        self.snapshot_cues.clear();
    }

    pub(crate) fn finalize_live_cues(&mut self, stream_id: u64) {
        let prefix = format!("stream_{stream_id}_");
        let mut changed = false;
        for (id, metadata) in &mut self.metadata {
            if id.starts_with(&prefix) && !metadata.finalized {
                metadata.finalized = true;
                changed = true;
            }
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn finish_stream(&mut self, stream_id: u64) {
        self.finalize_live_cues(stream_id);
        self.snapshot_cues.remove(&stream_id);
    }

    pub(crate) fn replace_stream_cues(
        &mut self,
        stream_id: u64,
        cues: impl IntoIterator<Item = (SubtitleCue, SubtitleMetadata)>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        let previous = self.snapshot_cues.remove(&stream_id).unwrap_or_default();
        let prefix = format!("stream_{stream_id}_");
        self.cues.retain(|cue| {
            let metadata = self.metadata.get(&cue.id).copied().unwrap_or_default();
            let replace = metadata.timing != SegmentTiming::Authored
                && (previous.contains(&cue.id)
                    || (cue.id.starts_with(&prefix) && !metadata.finalized));
            if replace {
                self.metadata.remove(&cue.id);
            }
            !replace
        });
        let mut ids = BTreeSet::new();
        for (cue, metadata) in cues {
            ids.insert(cue.id.clone());
            self.add_cue_with_metadata(cue, metadata);
        }
        self.snapshot_cues.insert(stream_id, ids);
    }

    /// Keeps completed translations only while their recognized sentence still
    /// belongs to this turn. Other turns and authored subtitles are independent.
    pub(crate) fn retain_source_snapshot<'a>(
        &mut self,
        stream_id: u64,
        turn_id: &str,
        sources: impl IntoIterator<Item = (u32, &'a str)>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        let sources = sources
            .into_iter()
            .map(|(index, source)| (index, normalize_cue_text(source)))
            .collect::<BTreeMap<_, _>>();
        let prefix = format!("stream_{stream_id}_turn_{turn_id}_segment_");
        self.cues.retain(|cue| {
            let Some(index) = cue
                .id
                .strip_prefix(&prefix)
                .and_then(|index| index.parse::<u32>().ok())
            else {
                return true;
            };
            if self
                .metadata
                .get(&cue.id)
                .is_some_and(|metadata| metadata.timing == SegmentTiming::Authored)
                || sources
                    .get(&index)
                    .is_some_and(|source| *source == cue.original_text)
            {
                return true;
            }
            self.metadata.remove(&cue.id);
            if let Some(snapshot) = self.snapshot_cues.get_mut(&stream_id) {
                snapshot.remove(&cue.id);
            }
            false
        });
    }

    pub fn add_cue_with_metadata(
        &mut self,
        mut cue: SubtitleCue,
        metadata: SubtitleMetadata,
    ) -> bool {
        cue.normalize_text();
        self.revision = self.revision.wrapping_add(1);
        if cue.original_text.trim().is_empty()
            && cue
                .translated_text
                .as_ref()
                .is_none_or(|t| t.trim().is_empty())
        {
            return false;
        }

        // 1. Check exact ID match (turn_id or stream_id based)
        if let Some(index) = self.cues.iter().position(|c| c.id == cue.id) {
            return self.replace_cue(index, cue, metadata);
        }

        // 2. Check semantic & temporal duplication. Proximity alone is not a
        // duplicate: fast dialogue legitimately produces distinct nearby cues.
        let cue_orig = cue.original_text.trim();
        let cue_translation = cue.translated_text.as_deref().map(str::trim);
        if let Some(index) = self.cues.iter().position(|c| {
            if has_stable_identity(&cue.id) && has_stable_identity(&c.id) {
                return false;
            }
            let time_diff = (c.start_ms - cue.start_ms).abs();
            let same_content = if cue_orig.is_empty() {
                cue_translation.is_some_and(|translation| {
                    !translation.is_empty()
                        && c.translated_text.as_deref().map(str::trim) == Some(translation)
                })
            } else {
                c.original_text.trim() == cue_orig
            };
            time_diff <= 3500 && same_content
        }) {
            return self.replace_cue(index, cue, metadata);
        }

        // 3. New distinct subtitle
        self.metadata.insert(cue.id.clone(), metadata);
        self.cues.push(cue);
        self.cues.sort_by_key(|c| c.start_ms);
        true
    }

    fn replace_cue(&mut self, index: usize, cue: SubtitleCue, metadata: SubtitleMetadata) -> bool {
        let previous_id = self.cues[index].id.clone();
        if self.metadata_for(&previous_id).timing == SegmentTiming::Authored
            && metadata.timing != SegmentTiming::Authored
        {
            return false;
        }
        let cue_unchanged = self.cues[index] == cue;
        let metadata_unchanged =
            self.metadata.get(&previous_id).copied().unwrap_or_default() == metadata;
        if cue_unchanged && metadata_unchanged {
            return false;
        }
        if previous_id != cue.id {
            self.metadata.remove(&previous_id);
        }
        self.metadata.insert(cue.id.clone(), metadata);
        self.cues[index] = cue;
        self.cues.sort_by_key(|cue| cue.start_ms);
        true
    }

    pub fn active_cue_at(&self, current_ms: i64) -> Option<&SubtitleCue> {
        if !self.enabled {
            return None;
        }
        let index = self
            .cues
            .partition_point(|cue| cue.start_ms <= current_ms)
            .checked_sub(1)?;
        (current_ms < self.effective_end_at(index)).then_some(&self.cues[index])
    }

    pub(super) fn effective_end_at(&self, index: usize) -> i64 {
        let cue = &self.cues[index];
        let metadata = self.metadata_for(&cue.id);
        let supplied_end = if metadata.timing == SegmentTiming::Authored {
            cue.end_ms.max(cue.start_ms)
        } else if cue.end_ms <= cue.start_ms {
            cue.start_ms.saturating_add(3000)
        } else {
            cue.end_ms
        };
        let padded_end = if metadata.timing == SegmentTiming::Unknown {
            supplied_end.max(cue.start_ms.saturating_add(2000))
        } else {
            supplied_end
        };
        self.cues
            .get(index + 1)
            .map_or(padded_end, |next| padded_end.min(next.start_ms))
    }

    pub(super) fn time_bounds(&self, index: usize) -> std::ops::RangeInclusive<i64> {
        let start = index
            .checked_sub(1)
            .map_or(0, |previous| self.cues[previous].start_ms.max(0));
        let end = self
            .cues
            .get(index + 1)
            .map_or(i64::MAX, |next| next.start_ms.max(start));
        start..=end
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub fn count(&self) -> usize {
        self.cues.len()
    }

    pub fn cues(&self) -> &[SubtitleCue] {
        &self.cues
    }

    pub(super) fn insert_blank_cue(&mut self, mut cue: SubtitleCue) -> usize {
        cue.normalize_text();
        let id = cue.id.clone();
        self.metadata
            .insert(id.clone(), SubtitleMetadata::authored());
        self.cues.push(cue);
        self.cues.sort_by_key(|c| c.start_ms);
        self.revision = self.revision.wrapping_add(1);
        self.cues
            .iter()
            .position(|c| c.id == id)
            .unwrap_or_default()
    }

    pub(super) fn remove_cue(&mut self, id: &str) -> bool {
        let Some(index) = self.cues.iter().position(|cue| cue.id == id) else {
            return false;
        };
        self.cues.remove(index);
        self.metadata.remove(id);
        self.origins.remove(id);
        for snapshot in self.snapshot_cues.values_mut() {
            snapshot.remove(id);
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub(super) fn replace_refined(
        &mut self,
        range: std::ops::Range<usize>,
        mut cues: Vec<SubtitleCue>,
    ) {
        for cue in &mut cues {
            cue.normalize_text();
        }
        if self.cues[range.clone()] == cues {
            return;
        }
        for old in &self.cues[range.clone()] {
            if !cues.iter().any(|cue| cue.id == old.id) {
                self.metadata.remove(&old.id);
                self.origins.remove(&old.id);
                for snapshot in self.snapshot_cues.values_mut() {
                    snapshot.remove(&old.id);
                }
            }
        }
        self.cues.splice(range, cues);
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn replace_split(&mut self, index: usize, cues: Vec<SubtitleCue>) {
        let original = &self.cues[index];
        let origin = self.origins.get(&original.id).cloned();
        let metadata = SubtitleMetadata {
            timing: SegmentTiming::EstimatedTextPartition,
            finalized: true,
            revisable: false,
            ..self.metadata_for(&original.id)
        };
        for cue in &cues {
            self.metadata.insert(cue.id.clone(), metadata);
            if let Some(origin) = &origin {
                self.origins
                    .insert(cue.id.clone(), origin.for_split(&cue.id));
            }
        }
        self.replace_refined(index..index + 1, cues);
    }

    pub(super) fn replace_range_from(&mut self, range: std::ops::Range<usize>, replacement: &Self) {
        for cue in replacement.cues() {
            self.metadata
                .insert(cue.id.clone(), replacement.metadata_for(&cue.id));
            if let Some(origin) = replacement.origins.get(&cue.id) {
                self.origins.insert(cue.id.clone(), origin.clone());
            }
        }
        self.replace_refined(range, replacement.cues().to_vec());
    }

    /// Merge neighboring text in timeline order while retaining the drop target's identity.
    pub(super) fn merge_adjacent(&mut self, source_id: &str, target_id: &str) -> bool {
        let Some(source_index) = self.cues.iter().position(|cue| cue.id == source_id) else {
            return false;
        };
        let Some(target_index) = self.cues.iter().position(|cue| cue.id == target_id) else {
            return false;
        };
        if source_index.abs_diff(target_index) != 1 {
            return false;
        }

        let first = &self.cues[source_index.min(target_index)];
        let second = &self.cues[source_index.max(target_index)];
        let join = |first: &str, second: &str| {
            [first.trim(), second.trim()]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let original = join(&first.original_text, &second.original_text);
        let translated = join(
            first.translated_text.as_deref().unwrap_or_default(),
            second.translated_text.as_deref().unwrap_or_default(),
        );
        let start_ms = first.start_ms.min(second.start_ms);
        let end_ms = first.end_ms.max(second.end_ms).max(start_ms);
        let target = &mut self.cues[target_index];
        target.original_text = original;
        target.translated_text = (!translated.is_empty()).then_some(translated);
        target.normalize_text();
        target.start_ms = start_ms;
        target.end_ms = end_ms;
        self.metadata
            .insert(target_id.to_owned(), SubtitleMetadata::authored());
        self.cues.remove(source_index);
        self.metadata.remove(source_id);
        self.origins.remove(source_id);
        for snapshot in self.snapshot_cues.values_mut() {
            snapshot.remove(source_id);
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub(super) fn edit_cue(
        &mut self,
        mut cue: SubtitleCue,
    ) -> Option<(SubtitleCue, Option<SubtitleMetadata>)> {
        cue.normalize_text();
        let index = self.cues.iter().position(|current| current.id == cue.id)?;
        let bounds = self.time_bounds(index);
        cue.start_ms = cue.start_ms.clamp(*bounds.start(), *bounds.end());
        cue.end_ms = cue.end_ms.clamp(cue.start_ms, *bounds.end());
        let timing_changed =
            cue.start_ms != self.cues[index].start_ms || cue.end_ms != self.effective_end_at(index);
        let metadata = self.metadata.get(&cue.id).copied();
        if timing_changed {
            self.metadata
                .insert(cue.id.clone(), SubtitleMetadata::authored());
        } else {
            // Display padding and overlap clipping are derived, not source edits.
            cue.end_ms = self.cues[index].end_ms;
        }
        if cue != self.cues[index] || timing_changed {
            self.revision = self.revision.wrapping_add(1);
        }
        Some((std::mem::replace(&mut self.cues[index], cue), metadata))
    }

    pub(super) fn restore_cue(&mut self, mut cue: SubtitleCue, metadata: Option<SubtitleMetadata>) {
        cue.normalize_text();
        let Some(current) = self.cues.iter_mut().find(|current| current.id == cue.id) else {
            return;
        };
        if let Some(metadata) = metadata {
            self.metadata.insert(cue.id.clone(), metadata);
        } else {
            self.metadata.remove(&cue.id);
        }
        *current = cue;
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn set_translation(
        &mut self,
        id: &str,
        translated: String,
        source_language: &str,
        target_language: &str,
    ) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(cue) = self.cues.iter_mut().find(|cue| cue.id == id) {
            cue.translated_text =
                Some(normalize_cue_text(&translated)).filter(|text| !text.is_empty());
            cue.source_language = source_language.to_owned();
            cue.target_language = target_language.to_owned();
        }
    }

    pub(crate) fn clear_translations(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        for cue in &mut self.cues {
            cue.translated_text = None;
            cue.source_language.clear();
            cue.target_language.clear();
        }
    }

    pub fn metadata_for(&self, cue_id: &str) -> SubtitleMetadata {
        self.metadata.get(cue_id).copied().unwrap_or_default()
    }

    pub fn export_lrc(&self, title: Option<&str>) -> String {
        let mut out = String::new();
        if let Some(t) = title {
            let clean = t.trim();
            if !clean.is_empty() {
                out.push_str(&format!("[ti:{}]\n", clean));
            }
        }
        for cue in self.cues() {
            let time_tag = format_timestamp_lrc(cue.start_ms);
            let single_line = |text: &str| {
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let mut text = single_line(&cue.original_text);
            if let Some(translated) = cue.translated_text.as_deref().map(single_line) {
                if !translated.is_empty() && translated != text {
                    if !text.is_empty() {
                        text.push_str(" / ");
                    }
                    text.push_str(&translated);
                }
            }
            if !text.is_empty() {
                out.push_str(&time_tag);
                out.push_str(&text);
                out.push('\n');
            }
        }
        out
    }
}

fn has_stable_identity(id: &str) -> bool {
    id.starts_with("turn_") || id.starts_with("stream_") || id.starts_with("srt_")
}

fn format_timestamp_lrc(ms: i64) -> String {
    let ms_max = ms.max(0);
    let mins = ms_max / 60000;
    let secs = (ms_max % 60000) / 1000;
    let hundredths = (ms_max % 1000) / 10;
    format!("[{:02}:{:02}.{:02}]", mins, secs, hundredths)
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn timeline() -> SubtitleTimeline {
        let mut timeline = SubtitleTimeline::parse(
            "WEBVTT\n\nfirst\n00:00.000 --> 00:02.500 align:start\nFirst.\n\nsecond\n00:02.000 --> 00:04.000 align:end\nSecond.\n\nthird\n00:05.000 --> 00:06.000\nThird.\n",
        )
        .unwrap();
        for (index, cue) in timeline.cues.iter_mut().enumerate() {
            cue.speaker_name = Some(format!("Speaker {index}"));
            cue.translated_text = Some(format!("Translation {index}."));
            cue.source_language = format!("source-{index}");
            cue.target_language = format!("target-{index}");
        }
        timeline
    }

    #[test]
    fn merging_either_direction_keeps_target_identity_and_timeline_order() {
        for (source, target) in [("srt_0", "srt_1"), ("srt_1", "srt_0")] {
            let mut timeline = timeline();
            let previous_target = timeline
                .cues
                .iter()
                .find(|cue| cue.id == target)
                .unwrap()
                .clone();
            let untouched = timeline.cues[2].clone();
            timeline
                .snapshot_cues
                .insert(7, [source.to_owned(), target.to_owned()].into());
            let revision = timeline.revision();

            assert!(timeline.merge_adjacent(source, target));
            assert_eq!(timeline.count(), 2);
            let merged = &timeline.cues()[0];
            assert_eq!(merged.id, target);
            assert_eq!(merged.speaker_name, previous_target.speaker_name);
            assert_eq!(merged.source_language, previous_target.source_language);
            assert_eq!(merged.target_language, previous_target.target_language);
            assert_eq!((merged.start_ms, merged.end_ms), (0, 4_000));
            assert_eq!(merged.original_text, "First. Second.");
            assert_eq!(
                merged.translated_text.as_deref(),
                Some("Translation 0. Translation 1.")
            );
            assert_eq!(timeline.cues()[1], untouched);
            assert_eq!(timeline.metadata_for(target), SubtitleMetadata::authored());
            assert!(!timeline.metadata.contains_key(source));
            assert!(!timeline.origins.contains_key(source));
            assert!(timeline.origins.contains_key(target));
            assert!(!timeline.snapshot_cues[&7].contains(source));
            assert_eq!(timeline.revision(), revision + 1);
            let exported = timeline.export_vtt();
            let retained_settings = if target == "srt_0" {
                "align:start"
            } else {
                "align:end"
            };
            assert!(exported.contains(retained_settings));
            assert!(exported.contains("00:00:00.000 --> 00:00:04.000"));
        }
    }

    #[test]
    fn invalid_merges_leave_everything_unchanged() {
        let mut timeline = timeline();
        let before = serde_json::to_value(&timeline).unwrap();
        let revision = timeline.revision();
        for (source, target) in [
            ("srt_0", "srt_0"),
            ("srt_0", "srt_2"),
            ("missing", "srt_0"),
            ("srt_0", "missing"),
        ] {
            assert!(!timeline.merge_adjacent(source, target));
            assert_eq!(serde_json::to_value(&timeline).unwrap(), before);
            assert_eq!(timeline.revision(), revision);
        }
    }

    #[test]
    fn merging_preserves_available_translation_without_extra_spaces() {
        for (first, second, expected) in [
            (None, None, None),
            (Some("  "), None, None),
            (Some(" First. "), None, Some("First.")),
            (None, Some(" Second. "), Some("Second.")),
            (Some(" First. "), Some(" Second. "), Some("First. Second.")),
        ] {
            let mut timeline = timeline();
            timeline.cues[0].translated_text = first.map(str::to_owned);
            timeline.cues[1].translated_text = second.map(str::to_owned);
            assert!(timeline.merge_adjacent("srt_0", "srt_1"));
            assert_eq!(timeline.cues()[0].translated_text.as_deref(), expected);
        }
    }
}
