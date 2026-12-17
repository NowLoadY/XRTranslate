//! Recognition and translation history models plus deterministic stream merging.

pub(crate) mod archive;
mod feed;
mod merge;
mod model;

pub(crate) use feed::FeedTimeline;

pub(crate) use merge::{
    MAX_LIVE_HISTORY_ENTRIES, collect_authoritative_recognition_snapshot,
    collect_authoritative_translation_snapshot, collect_recognition_window,
    merge_authoritative_recognition_snapshot, merge_authoritative_translation_snapshot,
    merge_stream_recognition, merge_stream_translation, trim_completed_entries,
    upsert_completed_translation,
};
pub(crate) use model::{
    PendingAuthoritativeRecognition, PendingAuthoritativeTranslation, PendingFinalAsr,
    PendingRecognitionWindow, RecognitionHistoryEntry, TranslationHistoryEntry,
};
