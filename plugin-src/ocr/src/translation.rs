//! Spatial screen text translation with recent-translation LRU caching so
//! previously translated text blocks are never sent to the model again.
use crate::{
    screen_text::{ScreenTextBlock, ScreenTextState as OcrOverlayState},
    session_coordinator::{
        PluginSessionBinding, PluginSessionOwner, SessionOutputPolicy, TranslationOutcome,
    },
};
use std::collections::{HashMap, HashSet, VecDeque};

const RECENT_CACHE_CAPACITY: usize = 512;
const MAX_PENDING_BLOCKS_PER_FRAME: usize = 24;

#[derive(Default)]
struct RecentCache {
    entries: HashMap<(String, String), (String, u64)>,
    seq: u64,
}

impl RecentCache {
    fn get(&mut self, lang_key: &str, norm_source: &str) -> Option<String> {
        let key = (lang_key.to_owned(), norm_source.to_owned());
        if let Some((translated, used)) = self.entries.get_mut(&key) {
            self.seq = self.seq.wrapping_add(1);
            *used = self.seq;
            return Some(translated.clone());
        }
        None
    }

    fn insert(&mut self, lang_key: &str, norm_source: &str, translated: String) {
        if norm_source.is_empty() || translated.trim().is_empty() {
            return;
        }
        self.seq = self.seq.wrapping_add(1);
        let key = (lang_key.to_owned(), norm_source.to_owned());
        if !self.entries.contains_key(&key) && self.entries.len() >= RECENT_CACHE_CAPACITY {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(key, (translated, self.seq));
    }
}

struct ActiveJob {
    owner: PluginSessionOwner,
    lang_key: String,
    norm_key: String,
    translated: String,
}

#[derive(Default)]
pub struct OcrPlugin {
    pub state: OcrOverlayState,
    cache: RecentCache,
    active: Option<ActiveJob>,
    pending: VecDeque<(String, String)>, // (norm_key, raw_source)
    recognizing: bool,
    capture_error: Option<String>,
    translation_error: Option<String>,
}

impl OcrPlugin {
    pub fn clear(&mut self) {
        // Keep `self.cache` intact across screen clears/region moves so recently
        // translated text is still reused instantaneously!
        self.active = None;
        self.pending.clear();
        self.recognizing = false;
        self.capture_error = None;
        self.translation_error = None;
        self.state = OcrOverlayState::default();
    }

    pub fn set_recognizing(&mut self, recognizing: bool) {
        self.recognizing = recognizing;
        if !recognizing {
            self.capture_error = None;
        }
        self.refresh_status();
    }

    pub fn capture_failed(&mut self, error: String) {
        self.recognizing = false;
        self.capture_error = Some(error);
        self.refresh_status();
    }

    pub fn failed(&mut self, error: String) {
        self.active = None;
        self.pending.clear();
        self.recognizing = false;
        self.translation_error = Some(error);
        self.refresh_status();
    }

    /// Receive newly recognized spatial blocks, immediately fill any cached
    /// translations, and return the next uncached `(source_text, binding)` to
    /// translate if needed.
    pub fn recognized_blocks(
        &mut self,
        mut blocks: Vec<ScreenTextBlock>,
        lang_key: &str,
    ) -> Option<(String, PluginSessionBinding)> {
        self.recognizing = false;
        self.capture_error = None;
        self.translation_error = None;

        // Deduplicate & fill cached translations immediately (0ms, zero model calls).
        let mut seen_pending = HashSet::new();
        let mut next_pending = VecDeque::new();
        for block in &mut blocks {
            block.source = block.source.trim().to_owned();
            if block.source.is_empty() {
                continue;
            }
            let norm = normalize_ocr_key(&block.source);
            if norm.is_empty() {
                continue;
            }
            if let Some(cached) = self.cache.get(lang_key, &norm) {
                block.translated = cached;
            } else if next_pending.len() < MAX_PENDING_BLOCKS_PER_FRAME
                && seen_pending.insert(norm.clone())
            {
                next_pending.push_back((norm, block.source.clone()));
            }
        }
        blocks.retain(|b| !b.source.is_empty());

        self.state.source = blocks
            .iter()
            .map(|b| b.source.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.state.blocks = blocks;

        // If the currently running job is still needed for this frame, let it finish
        // instead of cancelling and wasting work!
        if let Some(active) = &self.active {
            if active.lang_key == lang_key && seen_pending.contains(&active.norm_key) {
                next_pending.retain(|(norm, _)| norm != &active.norm_key);
                self.pending = next_pending;
                self.refresh_status();
                return None;
            }
        }

        self.active = None;
        self.pending = next_pending;
        let next = self.start_next_pending(lang_key);
        self.refresh_status();
        next
    }

    /// Backward-compatible single-string path.
    pub fn recognized_text(
        &mut self,
        text: String,
        lang_key: &str,
    ) -> Option<(String, PluginSessionBinding)> {
        let trimmed = text.trim();
        let blocks = if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![ScreenTextBlock {
                x: 0.02,
                y: 0.05,
                width: 0.96,
                height: 0.9,
                source: trimmed.to_owned(),
                translated: String::new(),
            }]
        };
        self.recognized_blocks(blocks, lang_key)
    }

    /// Update the active job's translation text as segments stream in.
    pub fn segment_translated(&mut self, operation: &str, translated: &str) {
        let Some(active) = &mut self.active else {
            return;
        };
        if active.owner.operation_id() != operation {
            return;
        }
        let translated = translated.trim();
        if translated.is_empty() {
            return;
        }
        active.translated = translated.to_owned();
        let norm_key = active.norm_key.clone();
        for block in &mut self.state.blocks {
            if normalize_ocr_key(&block.source) == norm_key {
                block.translated = active.translated.clone();
            }
        }
    }

    /// Complete the active job, store in the recent cache, and start the next
    /// queued uncached block if any remain.
    pub fn finished(
        &mut self,
        operation: &str,
        outcome: TranslationOutcome,
        lang_key: &str,
    ) -> Option<(String, PluginSessionBinding)> {
        let is_current = self
            .active
            .as_ref()
            .is_some_and(|job| job.owner.operation_id() == operation);
        if !is_current {
            return None;
        }
        let job = self.active.take().unwrap();
        match outcome {
            TranslationOutcome::Completed => {
                if !job.translated.trim().is_empty() {
                    self.cache
                        .insert(&job.lang_key, &job.norm_key, job.translated.clone());
                    for block in &mut self.state.blocks {
                        if normalize_ocr_key(&block.source) == job.norm_key {
                            block.translated = job.translated.clone();
                        }
                    }
                }
            }
            TranslationOutcome::Cancelled => {}
            TranslationOutcome::Failed(error) => {
                self.translation_error = Some(error);
            }
        }
        let next = self.start_next_pending(lang_key);
        self.refresh_status();
        next
    }

    pub fn active_owner(&self) -> Option<PluginSessionOwner> {
        self.active.as_ref().map(|job| job.owner.clone())
    }

    fn start_next_pending(&mut self, lang_key: &str) -> Option<(String, PluginSessionBinding)> {
        while let Some((norm_key, raw_source)) = self.pending.pop_front() {
            if let Some(cached) = self.cache.get(lang_key, &norm_key) {
                for block in &mut self.state.blocks {
                    if normalize_ocr_key(&block.source) == norm_key {
                        block.translated = cached.clone();
                    }
                }
                continue;
            }
            let owner = PluginSessionOwner::new(
                "ocr",
                uuid::Uuid::new_v4().to_string(),
                "Screen Translation",
                "Screen Translation",
                "Translating screen text",
            );
            self.active = Some(ActiveJob {
                owner: owner.clone(),
                lang_key: lang_key.to_owned(),
                norm_key,
                translated: String::new(),
            });
            return Some((
                raw_source,
                PluginSessionBinding::text(owner, SessionOutputPolicy::PluginOnly),
            ));
        }
        None
    }

    fn refresh_status(&mut self) {
        let translating = self.active.is_some() || !self.pending.is_empty();
        self.state.busy =
            translating || (self.recognizing && self.state.blocks.is_empty());
        self.state.status = self
            .translation_error
            .as_ref()
            .or(self.capture_error.as_ref())
            .cloned();
    }
}

/// Normalize OCR text for cache lookup & jitter-resistant deduplication.
pub fn normalize_ocr_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '.' | ',' | '|' | '_' | '~' | '·' | '•' | '`'))
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_cache_prevents_retranslation() {
        let mut plugin = OcrPlugin::default();
        let make_block = |text: &str| ScreenTextBlock {
            x: 0.1,
            y: 0.1,
            width: 0.3,
            height: 0.1,
            source: text.to_owned(),
            translated: String::new(),
        };

        // First observation misses cache and starts translation.
        let job = plugin.recognized_blocks(vec![make_block("Hello world.")], "en->zh");
        let (src, binding) = job.expect("first block should queue translation");
        assert_eq!(src, "Hello world.");
        let op = binding.owner.operation_id().to_owned();
        plugin.segment_translated(&op, "你好世界");
        assert!(
            plugin
                .finished(&op, TranslationOutcome::Completed, "en->zh")
                .is_none()
        );

        // Even after clear + slight trailing punctuation jitter, cache hits immediately!
        plugin.clear();
        let second = plugin.recognized_blocks(vec![make_block("Hello world")], "en->zh");
        assert!(second.is_none(), "cached text must not be re-translated");
        assert_eq!(plugin.state.blocks[0].translated, "你好世界");
    }
}
