//! Spatial screen text translation with recent-translation LRU caching so
//! previously translated text blocks are never sent to the model again.
use crate::{
    screen_text::{ScreenTextBlock, ScreenTextState as OcrOverlayState},
    session_coordinator::{
        ContextFacts, PluginSessionBinding, PluginSessionOwner, PromptTurn, SessionOutputPolicy,
        SurroundingSource, TaskContext, TranslationOutcome,
    },
};
use std::collections::{HashMap, HashSet, VecDeque};

const RECENT_CACHE_CAPACITY: usize = 512;
const RECENT_CONTEXT_TURNS: usize = 6;
const MAX_SURROUNDING_NEIGHBORS: usize = 2;
const MAX_SURROUNDING_CHARS: usize = 240;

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
    source: String,
    translated: String,
}

#[derive(Default)]
pub struct OcrPlugin {
    pub state: OcrOverlayState,
    cache: RecentCache,
    context_lang_key: String,
    recent_turns: VecDeque<PromptTurn>,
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
        self.recent_turns.clear();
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
        blocks.retain_mut(|block| {
            block.source = block.source.trim().to_owned();
            let norm = normalize_ocr_key(&block.source);
            if !norm.chars().any(char::is_alphabetic) || (norm.is_ascii() && norm.len() == 1) {
                return false;
            }
            if let Some(cached) = self.cache.get(lang_key, &norm) {
                block.translated = cached;
            } else if seen_pending.insert(norm.clone()) {
                next_pending.push_back((norm, block.source.clone()));
            }
            true
        });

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
        let translated = if standalone_label(&active.source) {
            [('“', '”'), ('"', '"'), ('「', '」'), ('«', '»')]
                .into_iter()
                .find_map(|(left, right)| translated.strip_prefix(left)?.strip_suffix(right))
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .unwrap_or(translated)
        } else {
            translated
        };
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
                    self.record_turn(&job.lang_key, &job.source, &job.translated);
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

    /// Builds a reusable `TaskContext::Snapshot` for the active OCR block,
    /// combining recent cross-frame OCR translations with immediate spatial
    /// neighbors on the current screen so the shared backend prompt & corpus
    /// pipeline can resolve terminology, pronouns, and phrasing consistently.
    pub fn context_for_active(&self, source_language: &str, target_language: &str) -> TaskContext {
        let Some(active) = &self.active else {
            return TaskContext::default();
        };
        // A screen full of labels is not a dialogue. Only use context when
        // the capture is a single passage, not a set of independent controls.
        let blocks = &self.state.blocks;
        if blocks.windows(2).any(|pair| {
            let (a, b) = (&pair[0], &pair[1]);
            let gap = b.y - (a.y + a.height);
            let same_column = a.x < b.x + b.width && b.x < a.x + a.width;
            !same_column || gap > a.height.max(b.height) || b.y < a.y + a.height * 0.5
        }) {
            return TaskContext::default();
        }
        let recent_turns: Vec<PromptTurn> = if self.context_lang_key == active.lang_key {
            self.recent_turns
                .iter()
                .filter(|turn| normalize_ocr_key(&turn.source_text) != active.norm_key)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let recent_keys: HashSet<String> = recent_turns
            .iter()
            .map(|turn| normalize_ocr_key(&turn.source_text))
            .collect();

        let surrounding_source = self
            .state
            .blocks
            .iter()
            .position(|block| normalize_ocr_key(&block.source) == active.norm_key)
            .and_then(|idx| {
                let collect_neighbors = |slice: &[ScreenTextBlock], reverse: bool| -> String {
                    let mut parts: Vec<&str> = Vec::new();
                    let mut chars = 0usize;
                    let iter: Box<dyn Iterator<Item = &ScreenTextBlock>> = if reverse {
                        Box::new(slice.iter().rev())
                    } else {
                        Box::new(slice.iter())
                    };
                    for block in iter {
                        let key = normalize_ocr_key(&block.source);
                        if key.is_empty() || key == active.norm_key || recent_keys.contains(&key) {
                            continue;
                        }
                        let len = block.source.chars().count();
                        if !parts.is_empty() && chars + len + 1 > MAX_SURROUNDING_CHARS {
                            break;
                        }
                        parts.push(block.source.as_str());
                        chars += len + 1;
                        if parts.len() >= MAX_SURROUNDING_NEIGHBORS {
                            break;
                        }
                    }
                    if reverse {
                        parts.reverse();
                    }
                    parts.join("\n")
                };
                let before = collect_neighbors(&self.state.blocks[..idx], true);
                let after = collect_neighbors(&self.state.blocks[idx + 1..], false);
                (!before.is_empty() || !after.is_empty()).then(|| SurroundingSource {
                    speaker_id: String::new(),
                    source_language: source_language.to_owned(),
                    before,
                    after,
                })
            });

        let recent_turns = recent_turns
            .into_iter()
            .map(|mut turn| {
                if turn.source_language.is_empty() {
                    turn.source_language = source_language.to_owned();
                }
                if turn.target_language.is_empty() {
                    turn.target_language = target_language.to_owned();
                }
                turn
            })
            .collect();

        TaskContext::snapshot(ContextFacts {
            current_speaker_id: String::new(),
            recent_turns,
            surrounding_source,
        })
    }

    fn record_turn(&mut self, lang_key: &str, source: &str, translated: &str) {
        let source = source.trim();
        let translated = translated.trim();
        if source.is_empty() || translated.is_empty() {
            return;
        }
        if self.context_lang_key != lang_key {
            self.context_lang_key = lang_key.to_owned();
            self.recent_turns.clear();
        }
        let norm = normalize_ocr_key(source);
        self.recent_turns
            .retain(|turn| normalize_ocr_key(&turn.source_text) != norm);
        let (src_lang, dst_lang) = lang_key.split_once("->").unwrap_or(("auto", ""));
        self.recent_turns.push_back(PromptTurn {
            turn_id: None,
            speaker_id: String::new(),
            source_language: src_lang.to_owned(),
            target_language: dst_lang.to_owned(),
            source_text: source.to_owned(),
            translated_text: translated.to_owned(),
        });
        while self.recent_turns.len() > RECENT_CONTEXT_TURNS {
            self.recent_turns.pop_front();
        }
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
                source: raw_source.clone(),
                translated: String::new(),
            });
            // Quote isolated labels so the translator treats them as text,
            // not as a language instruction or a request for a definition.
            let input = if standalone_label(&raw_source) {
                format!("“{raw_source}”")
            } else {
                raw_source
            };
            return Some((
                input,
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

fn standalone_label(source: &str) -> bool {
    source.is_ascii() && source.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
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
