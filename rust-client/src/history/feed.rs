use crate::session_coordinator::TranslationEvent;
use std::collections::HashSet;

/// First-arrival order for the combined feed, independent of translation latency.
#[derive(Clone, Default)]
pub(crate) struct FeedTimeline {
    turns: Vec<(u64, String)>,
    pub(crate) revision: u64,
}

impl FeedTimeline {
    pub(crate) fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn observe(&mut self, event: &TranslationEvent) {
        self.bump();
        match event {
            TranslationEvent::SeparatedAudio(_) => {}
            TranslationEvent::Preview(preview) => {
                self.remember(preview.stream_id, &preview.turn_id);
            }
            TranslationEvent::Segment(segment) => {
                self.remember(segment.stream_id, &segment.turn_id);
            }
            TranslationEvent::ReplaceSegments(segments) => {
                for segment in segments {
                    self.remember(segment.stream_id, &segment.turn_id);
                }
            }
            TranslationEvent::StreamEnded { .. } | TranslationEvent::Finished { .. } => {}
        }
    }

    fn remember(&mut self, stream_id: u64, turn_id: &str) {
        if !turn_id.is_empty() && self.position(Some(stream_id), turn_id).is_none() {
            self.turns.push((stream_id, turn_id.to_owned()));
        }
    }

    pub(crate) fn retain(
        &mut self,
        recognition: &[super::RecognitionHistoryEntry],
        translations: &[super::TranslationHistoryEntry],
        previews: &[super::TranslationHistoryEntry],
    ) {
        let mut live_keys =
            HashSet::with_capacity(recognition.len() + translations.len() + previews.len());
        for entry in recognition {
            if let Some(stream) = entry.stream_id {
                live_keys.insert((stream, entry.turn_id.as_str()));
            }
        }
        for entry in translations.iter().chain(previews) {
            if let Some(stream) = entry.stream_id {
                live_keys.insert((stream, entry.turn_id.as_str()));
            }
        }
        self.turns
            .retain(|(stream, turn)| live_keys.contains(&(*stream, turn.as_str())));
    }

    pub(crate) fn position(&self, stream_id: Option<u64>, turn_id: &str) -> Option<usize> {
        let stream_id = stream_id?;
        self.turns
            .iter()
            .position(|(stream, turn)| *stream == stream_id && turn == turn_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_settings::CaptureSource;

    #[test]
    fn retain_prunes_evicted_turns_while_preserving_arrival_order() {
        let mut timeline = FeedTimeline::default();
        timeline.remember(1, "turn-a");
        timeline.remember(2, "turn-b");
        timeline.remember(1, "turn-c");

        let recognition = vec![super::super::RecognitionHistoryEntry {
            stream_id: Some(1),
            turn_id: "turn-c".into(),
            segment_index: 1,
            speaker_id: String::new(),
            text: "hello".into(),
            live: false,
            timing: xrtranslate_protocol::SegmentTiming::Unknown,
            boundary: xrtranslate_protocol::SegmentBoundary::Unknown,
            revisable: false,
            overlap_ratio: 0.0,
            authoritative_snapshot: false,
            revision_id: 0,
            source_start_ms: 0.0,
            source_end_ms: 0.0,
            activation_matches: Vec::new(),
            context_matches: Vec::new(),
            revision: None,
        }];
        let translations = vec![super::super::TranslationHistoryEntry::preview(
            2,
            CaptureSource::SystemAudio,
            xrtranslate_protocol::TranslationPreview {
                turn_id: "turn-b".into(),
                segment_index: 1,
                speaker_id: String::new(),
                source_text: "world".into(),
                translated_text: "世界".into(),
                revision: 1,
            },
        )];

        timeline.retain(&recognition, &translations, &[]);
        assert_eq!(timeline.position(Some(1), "turn-a"), None);
        assert_eq!(timeline.position(Some(2), "turn-b"), Some(0));
        assert_eq!(timeline.position(Some(1), "turn-c"), Some(1));
    }
}
