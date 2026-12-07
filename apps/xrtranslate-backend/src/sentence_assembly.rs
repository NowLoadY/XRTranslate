//! Assemble linguistic sentences across bounded, non-revisable ASR chunks.
//!
//! An audio duration limit protects memory; it does not end the speaker's
//! sentence. Only the uncommitted tail is retained here. Committed sentences
//! leave the buffer once, while genuine input boundaries release the tail.

use std::time::Duration;

use xrtranslate_inference::AsrPunctuation;
use xrtranslate_vad::UtteranceEndReason;

use crate::{PipelineGeneration, UtteranceJob, pipeline::RecognizedOutput};

/// A pathological unpunctuated stream must stop with a recoverable diagnostic,
/// rather than consume unbounded memory or silently translate arbitrary cuts.
pub(super) const MAX_PENDING_CHARACTERS: usize = 4096;

/// Soft clause-split threshold when an ASR model produces commas across
/// continuous speech without an internal period.
const CLAUSE_COMMA_FALLBACK_CHARS: usize = 32;

/// Minimum length of an unpunctuated utterance ending on a post-clause micro-pause
/// (`UtteranceEndReason::AdaptiveSilence`) in realtime translation to release
/// immediately rather than holding for cross-chunk stitching.
/// Short 1-2 word fragments (`"We need"`) still stitch onto the next breath.
const ADAPTIVE_SILENCE_RELEASE_CHARS: usize = 14;
const ADAPTIVE_SILENCE_RELEASE_WORDS: usize = 3;

/// Maximum unpunctuated, comma-free characters retained across a forced
/// `MaxActiveFrames` cut for acoustic ASR models before releasing at a word boundary.
const FORCED_CUT_ACOUSTIC_RELEASE_CHARS: usize = 68;

#[derive(Clone)]
pub(super) struct PreparedRecognition {
    pub(super) job: UtteranceJob,
    pub(super) recognized: RecognizedOutput,
    pub(super) asr_context: xr_corpus_protocol::PrepareAsrResponse,
    pub(super) prompt_graph: xrtranslate_prompt::PromptNodeGraph,
    /// Actual worker queue time, excluding ASR and retention across chunks.
    pub(super) queue_elapsed: Duration,
}

#[derive(Default)]
pub(super) struct SentenceAssembler {
    pending: Option<PreparedRecognition>,
    stripped_terminal_period: Option<char>,
}

pub(super) struct AssemblyOverflow {
    pub(super) visible: PreparedRecognition,
    pub(super) ready: Vec<PreparedRecognition>,
}

impl SentenceAssembler {
    pub(super) fn reset_unless_generation(&mut self, generation: PipelineGeneration) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.job.generation != generation)
        {
            self.pending = None;
            self.stripped_terminal_period = None;
        }
    }

    pub(super) fn take_pending(&mut self) -> Option<PreparedRecognition> {
        let restored_period = self.stripped_terminal_period.take();
        self.pending.take().map(|mut pending| {
            if let Some(period) = restored_period {
                let trimmed = pending.recognized.source_text.trim_end();
                if !trimmed.is_empty()
                    && !trimmed.ends_with(['.', '!', '?', '。', '！', '？'])
                {
                    let mut text = trimmed.to_owned();
                    text.push(period);
                    pending.recognized.apply_source_correction(text);
                }
            }
            pending.job.utterance.end_reason = UtteranceEndReason::Flushed;
            pending
        })
    }

    pub(super) fn pending(&self) -> Option<&PreparedRecognition> {
        self.pending.as_ref()
    }

    /// Input has already had duplicated audio text removed and its speaker
    /// resolved. Different speakers/languages never share an unfinished tail.
    pub(super) fn push(
        &mut self,
        mut current: PreparedRecognition,
        punctuation: AsrPunctuation,
    ) -> Result<Vec<PreparedRecognition>, AssemblyOverflow> {
        let mut ready = Vec::new();
        // File transcription is consumed by a plugin that owns subtitle editing
        // and translation context. Recognizers that never emit punctuation must
        // also release each finalized audio chunk immediately.
        if punctuation == AsrPunctuation::None
            || (current.job.workload == xrtranslate_protocol::InferenceWorkload::Offline
                && current.job.translation_options.asr_only)
        {
            if let Some(previous) = self.take_pending()
                && previous.job.generation == current.job.generation
            {
                ready.push(previous);
            }
            ready.push(current);
            return Ok(ready);
        }

        // A text-only punctuation restorer (`FireRedPunc`) has no audio prosody
        // at a forced `MaxActiveFrames` cut and synthetically places a period on
        // the final word. Strip that boundary artifact so mid-sentence cuts
        // stitch seamlessly with the next chunk, while keeping internal periods.
        let mut current_stripped_period = None;
        if punctuation == AsrPunctuation::TextPostProcessor
            && current.job.utterance.end_reason == UtteranceEndReason::MaxActiveFrames
        {
            let (stripped, period) = strip_forced_cut_terminal_period(&current.recognized.source_text);
            current_stripped_period = period;
            if stripped.len() != current.recognized.source_text.len() {
                let owned = stripped.to_owned();
                current.recognized.apply_source_correction(owned);
            }
        }

        let previous_stripped_period = self.stripped_terminal_period.take();
        let next_tail_id = format!("{}:tail", current.job.turn_id);
        if let Some(previous) = self.pending.take() {
            if same_stream(&previous, &current) {
                let mut text = previous.recognized.source_text;
                let continuation = if punctuation == AsrPunctuation::TextPostProcessor {
                    lowercase_synthetic_continuation_head(&current.recognized.source_text)
                } else {
                    std::borrow::Cow::Borrowed(current.recognized.source_text.as_str())
                };
                append_text(&mut text, &continuation);
                current.recognized.apply_source_correction(text);
                current.recognized.asr_elapsed += previous.recognized.asr_elapsed;
                current.queue_elapsed += previous.queue_elapsed;
                current.job.source_start_ms = previous.job.source_start_ms;
                current.job.turn_id = previous.job.turn_id;
                current.job.topic_turn_id = previous.job.topic_turn_id;
                current.job.enqueued_at = previous.job.enqueued_at;
            } else if previous.job.generation == current.job.generation {
                let mut previous = previous;
                if let Some(period) = previous_stripped_period {
                    let trimmed = previous.recognized.source_text.trim_end();
                    if !trimmed.is_empty()
                        && !trimmed.ends_with(['.', '!', '?', '。', '！', '？'])
                    {
                        let mut text = trimmed.to_owned();
                        text.push(period);
                        previous.recognized.apply_source_correction(text);
                    }
                }
                previous.job.utterance.end_reason = UtteranceEndReason::SpeakerChange;
                ready.push(previous);
            }
        }

        let text = &current.recognized.source_text;
        let is_realtime = current.job.workload == xrtranslate_protocol::InferenceWorkload::Realtime;
        // These are final, non-revisable results, not pseudo-streaming windows.
        // 1. On a full user-configured `Silence` pause (`vad_silence_ms`), release
        //    100% immediately so there is zero double-waiting beyond the user's Silence slider.
        // 2. On a realtime `AdaptiveSilence` micro-pause, release any >=3-word / >=14-char
        //    clause immediately (splitting off any tiny 1-2 word post-comma conjunction tail).
        // 3. On a forced `MaxActiveFrames` cut, split promptly at internal periods/commas,
        //    and prevent unpunctuated acoustic ASR text from piling up past ~68 chars.
        let mut complete_end = if current.job.utterance.end_reason == UtteranceEndReason::Silence
            && (is_realtime || punctuation == AsrPunctuation::TextPostProcessor)
        {
            text.len()
        } else if is_realtime
            && current.job.utterance.end_reason == UtteranceEndReason::AdaptiveSilence
            && (punctuation == AsrPunctuation::TextPostProcessor
                || should_release_on_adaptive_silence(text))
        {
            adaptive_silence_release_offset(text)
        } else {
            crate::sentence_gate::completed_recognition_prefix(
                text,
                current.job.utterance.end_reason,
            )
        };
        if complete_end == 0 && text.chars().count() >= CLAUSE_COMMA_FALLBACK_CHARS {
            complete_end = last_clause_comma_offset(text);
        }
        if complete_end == 0
            && is_realtime
            && punctuation == AsrPunctuation::Acoustic
            && current.job.utterance.end_reason == UtteranceEndReason::MaxActiveFrames
            && text.chars().count() >= FORCED_CUT_ACOUSTIC_RELEASE_CHARS
        {
            complete_end = forced_cut_word_boundary_offset(text);
        }

        let mut tail = text[complete_end..].trim().to_owned();
        if tail.is_empty() {
            ready.push(current);
            return Ok(ready);
        }
        if complete_end > 0 {
            if punctuation == AsrPunctuation::TextPostProcessor {
                tail = capitalize_leading_ascii_alpha(&tail);
            }
            // ASR has no word alignment in the neutral result contract. Use
            // explicitly estimated text partitions, never claimed timestamps.
            let prefix = text[..complete_end].trim().to_owned();
            let fraction =
                text[..complete_end].chars().count() as f64 / text.chars().count().max(1) as f64;
            let split_ms = current.job.source_start_ms
                + (current.job.source_end_ms - current.job.source_start_ms).max(0.0) * fraction;
            let mut completed = PreparedRecognition {
                job: current.job.clone(),
                recognized: current.recognized.clone(),
                asr_context: current.asr_context.clone(),
                prompt_graph: current.prompt_graph.clone(),
                queue_elapsed: current.queue_elapsed,
            };
            completed.job.source_end_ms = split_ms;
            completed.recognized.apply_source_correction(prefix);
            ready.push(completed);
            current.job.source_start_ms = split_ms;
            current.job.turn_id = next_tail_id.clone();
            current.job.topic_turn_id = next_tail_id;
        }
        current.recognized.apply_source_correction(tail);
        if current.recognized.source_text.chars().count() > MAX_PENDING_CHARACTERS {
            return Err(AssemblyOverflow {
                visible: current,
                ready,
            });
        }
        self.stripped_terminal_period = current_stripped_period;
        self.pending = Some(current);
        Ok(ready)
    }
}

fn strip_forced_cut_terminal_period(text: &str) -> (&str, Option<char>) {
    let trimmed = text.trim_end();
    if let Some(stripped) = trimmed.strip_suffix('.') {
        (stripped, Some('.'))
    } else if let Some(stripped) = trimmed.strip_suffix('。') {
        (stripped, Some('。'))
    } else if let Some(stripped) = trimmed.strip_suffix(',') {
        (stripped, None)
    } else if let Some(stripped) = trimmed.strip_suffix('，') {
        (stripped, None)
    } else {
        (trimmed, None)
    }
}

/// Lowercases a synthetic sentence-initial capital letter (e.g. `"One "` -> `"one "`)
/// when stitching onto an unfinished preceding tail, while preserving `"I"` / `"I'm"`
/// and multi-letter acronyms (`"USA"`, `"AI"`).
fn lowercase_synthetic_continuation_head(text: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = text.trim_start();
    let bytes = trimmed.as_bytes();
    let Some(&first) = bytes.first() else {
        return std::borrow::Cow::Borrowed(trimmed);
    };
    if !first.is_ascii_uppercase() {
        return std::borrow::Cow::Borrowed(trimmed);
    }
    if first == b'I' {
        let second = bytes.get(1).copied();
        if second.is_none() || second == Some(b' ') || second == Some(b'\'') {
            return std::borrow::Cow::Borrowed(trimmed);
        }
    }
    if bytes.get(1).is_some_and(u8::is_ascii_uppercase) {
        return std::borrow::Cow::Borrowed(trimmed);
    }
    let mut owned = String::with_capacity(trimmed.len());
    owned.push(char::from(first.to_ascii_lowercase()));
    owned.push_str(&trimmed[1..]);
    std::borrow::Cow::Owned(owned)
}

fn capitalize_leading_ascii_alpha(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if first.is_ascii_lowercase() {
        let mut out = String::with_capacity(text.len());
        out.push(first.to_ascii_uppercase());
        out.push_str(chars.as_str());
        out
    } else {
        text.to_owned()
    }
}

fn should_release_on_adaptive_silence(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.chars().count() >= ADAPTIVE_SILENCE_RELEASE_CHARS {
        return true;
    }
    if trimmed.split_whitespace().count() >= ADAPTIVE_SILENCE_RELEASE_WORDS {
        return true;
    }
    trimmed.ends_with([',', '，', ';', '；', ':', '：', '—', '.', '!', '?', '。', '！', '？'])
}

/// On an `AdaptiveSilence` breath pause, releases the entire clause unless there is an
/// internal period/comma followed by a tiny 1-2 word dangling conjunction (e.g. `", and"`).
fn adaptive_silence_release_offset(text: &str) -> usize {
    let split = crate::sentence_gate::completed_recognition_prefix(
        text,
        UtteranceEndReason::MaxActiveFrames,
    )
    .max(last_clause_comma_offset(text));
    if split > 0 {
        let remainder = text[split..].trim();
        if !remainder.is_empty()
            && remainder.chars().count() <= 12
            && remainder.split_whitespace().count() <= 2
            && !remainder.ends_with(['.', '!', '?', '。', '！', '？'])
        {
            return split;
        }
    }
    text.len()
}

/// Releases rapid comma-free continuous speech cleanly at a word boundary so at most
/// 1-2 trailing words remain for cross-cut continuity (or releases whole CJK text).
fn forced_cut_word_boundary_offset(text: &str) -> usize {
    let trimmed = text.trim_end();
    let mut space_positions = trimmed.match_indices(char::is_whitespace).map(|(idx, _)| idx);
    let all_spaces: Vec<usize> = space_positions.by_ref().collect();
    if all_spaces.len() >= 4 {
        let release_at = all_spaces[all_spaces.len() - 2];
        if trimmed[..release_at].chars().count() >= 24 {
            return release_at;
        }
    }
    trimmed.len()
}

/// Finds the byte offset immediately after the last internal clause comma/semicolon
/// that still leaves a non-empty trailing phrase for the next audio chunk.
fn last_clause_comma_offset(text: &str) -> usize {
    let trimmed = text.trim_end();
    let mut best = 0;
    for (idx, ch) in trimmed.char_indices() {
        if matches!(ch, ',' | '，' | ';' | '；') {
            let after = idx + ch.len_utf8();
            if !trimmed[after..].trim().is_empty() {
                best = after;
            }
        }
    }
    best
}

fn same_stream(previous: &PreparedRecognition, current: &PreparedRecognition) -> bool {
    previous.job.generation == current.job.generation
        && previous.job.speaker_id == current.job.speaker_id
        && previous.recognized.source_language == current.recognized.source_language
        && previous.recognized.target_language == current.recognized.target_language
}

fn append_text(previous: &mut String, next: &str) {
    let next = next.trim();
    if next.is_empty() {
        return;
    }
    let needs_space = previous
        .chars()
        .next_back()
        .zip(next.chars().next())
        .is_some_and(|(left, right)| {
            !left.is_whitespace()
                && !right.is_whitespace()
                && !is_compact_script(left)
                && !is_compact_script(right)
                && !matches!(
                    right,
                    '.' | ',' | '!' | '?' | ';' | ':' | ')' | ']' | '，' | '。'
                )
        });
    if needs_space {
        previous.push(' ');
    }
    previous.push_str(next);
}

fn is_compact_script(character: char) -> bool {
    matches!(character, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use xrtranslate_protocol::{InferenceWorkload, TranslationOptions};

    fn recognized_chunk(
        text: &str,
        index: usize,
        workload: InferenceWorkload,
        asr_only: bool,
    ) -> PreparedRecognition {
        PreparedRecognition {
            job: UtteranceJob {
                utterance: xrtranslate_vad::Utterance {
                    samples: Vec::new(),
                    pre_roll_frames: 0,
                    overlap_frames: 0,
                    trailing_silence_frames: 0,
                    end_reason: UtteranceEndReason::AdaptiveSilence,
                },
                source_start_ms: index as f64 * 6_000.0,
                source_end_ms: (index + 1) as f64 * 6_000.0,
                revisable: false,
                generation: PipelineGeneration {
                    route_epoch: crate::RouteEpoch::INITIAL,
                    audio_epoch: crate::AudioEpoch::INITIAL,
                },
                turn_id: format!("turn-{index}"),
                topic_turn_id: format!("turn-{index}"),
                source_language: "en".into(),
                target_language: "zh".into(),
                translation_options: TranslationOptions {
                    asr_only,
                    ..Default::default()
                },
                speaker_id: None,
                workload,
                enqueued_at: tokio::time::Instant::now(),
                revision: 0,
            },
            recognized: RecognizedOutput {
                source_text: text.into(),
                segments: xrtranslate_engine::translation_segment_pairs_for_text_with_lang(
                    text, "en",
                ),
                source_language: "en".into(),
                target_language: "zh".into(),
                asr_elapsed: Duration::ZERO,
                route_switched: None,
                prompt_trace: None,
            },
            asr_context: xr_corpus_protocol::PrepareAsrResponse {
                context_id: 0,
                vocabulary: Vec::new(),
                prompt: None,
            },
            prompt_graph: xrtranslate_prompt::PromptNodeGraph::builtin_default(),
            queue_elapsed: Duration::ZERO,
        }
    }

    #[test]
    fn offline_transcription_preserves_unpunctuated_audio_boundaries() {
        let mut assembler = SentenceAssembler::default();
        for index in 0..8 {
            let source = format!("Unpunctuated lyric line {index}");
            let input = recognized_chunk(&source, index, InferenceWorkload::Offline, true);
            let expected_start = input.job.source_start_ms;
            let expected_end = input.job.source_end_ms;
            let ready = assembler
                .push(input, AsrPunctuation::Acoustic)
                .unwrap_or_else(|_| panic!("unexpected overflow"));
            assert_eq!(ready.len(), 1);
            assert_eq!(ready[0].recognized.source_text, source);
            assert_eq!(ready[0].job.source_start_ms, expected_start);
            assert_eq!(ready[0].job.source_end_ms, expected_end);
            assert_eq!(
                ready[0].job.utterance.end_reason,
                UtteranceEndReason::AdaptiveSilence
            );
            assert!(assembler.pending().is_none());
        }
    }

    #[test]
    fn unpunctuated_recognizer_releases_realtime_chunks_immediately() {
        let mut assembler = SentenceAssembler::default();
        for (index, source) in [
            "Rescue teams had already reached the remote villages",
            "Now state media is reporting that a path has been cleared",
        ]
        .into_iter()
        .enumerate()
        {
            let ready = assembler
                .push(
                    recognized_chunk(source, index, InferenceWorkload::Realtime, false),
                    AsrPunctuation::None,
                )
                .unwrap_or_else(|_| panic!("unexpected overflow"));
            assert_eq!(ready.len(), 1);
            assert_eq!(ready[0].recognized.source_text, source);
            assert!(assembler.pending().is_none());
        }
    }

    #[test]
    fn text_post_processor_stitches_forced_cuts_across_clauses_and_releases_on_silence() {
        let mut assembler = SentenceAssembler::default();

        // Chunk 1: forced 8s MaxActiveFrames cut with synthetic trailing `.` on `using.`
        let mut c1 = recognized_chunk(
            "Few countries in europe that allow donors to retain their anonymity from the first of october, a new law will reduce the number of women who can be impregnated using.",
            0,
            InferenceWorkload::Realtime,
            false,
        );
        c1.job.utterance.end_reason = UtteranceEndReason::MaxActiveFrames;
        let r1 = assembler
            .push(c1, AsrPunctuation::TextPostProcessor)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(r1.len(), 1);
        assert_eq!(
            r1[0].recognized.source_text,
            "Few countries in europe that allow donors to retain their anonymity from the first of october,"
        );
        assert_eq!(
            assembler.pending().unwrap().recognized.source_text,
            "A new law will reduce the number of women who can be impregnated using"
        );

        // Chunk 2: forced 8s MaxActiveFrames cut with true internal `.` after `twelve.` and synthetic `.` on `sperm.`
        let mut c2 = recognized_chunk(
            "One sperm donor down from twenty five to twelve. It will also require sperm banks and fertility clinics to act more quickly and stop the use of sperm.",
            1,
            InferenceWorkload::Realtime,
            false,
        );
        c2.job.utterance.end_reason = UtteranceEndReason::MaxActiveFrames;
        let r2 = assembler
            .push(c2, AsrPunctuation::TextPostProcessor)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(r2.len(), 1);
        assert_eq!(
            r2[0].recognized.source_text,
            "A new law will reduce the number of women who can be impregnated using one sperm donor down from twenty five to twelve."
        );
        assert_eq!(
            assembler.pending().unwrap().recognized.source_text,
            "It will also require sperm banks and fertility clinics to act more quickly and stop the use of sperm"
        );

        // Chunk 3: natural Silence pause finishes the relative clause cleanly.
        let mut c3 = recognized_chunk(
            "That could pass on an inheritable disease as soon as a suspicion is raised.",
            2,
            InferenceWorkload::Realtime,
            false,
        );
        c3.job.utterance.end_reason = UtteranceEndReason::Silence;
        let r3 = assembler
            .push(c3, AsrPunctuation::TextPostProcessor)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(r3.len(), 1);
        assert_eq!(
            r3[0].recognized.source_text,
            "It will also require sperm banks and fertility clinics to act more quickly and stop the use of sperm that could pass on an inheritable disease as soon as a suspicion is raised."
        );
        assert!(assembler.pending().is_none());
    }

    #[test]
    fn text_post_processor_restores_stripped_period_when_vad_stream_end_flushes_tail() {
        let mut assembler = SentenceAssembler::default();
        let mut chunk = recognized_chunk(
            "Used to rule the entertainment choices of generations of british children, but that's no longer the case, at least not, according to the latest annual survey of young people's media habits carried out by the british media regulator of com, the survey found.",
            0,
            InferenceWorkload::Realtime,
            false,
        );
        chunk.job.utterance.end_reason = UtteranceEndReason::MaxActiveFrames;
        let ready = assembler
            .push(chunk, AsrPunctuation::TextPostProcessor)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(ready.len(), 1);
        assert_eq!(
            assembler.pending().unwrap().recognized.source_text,
            "The survey found"
        );

        let flushed = assembler
            .take_pending()
            .expect("pending tail should be flushed on StreamEnded");
        assert_eq!(flushed.job.utterance.end_reason, UtteranceEndReason::Flushed);
        assert_eq!(flushed.recognized.source_text, "The survey found.");
    }

    #[test]
    fn direct_translation_still_joins_an_unfinished_sentence() {
        for (workload, asr_only) in [
            (InferenceWorkload::Realtime, false),
            (InferenceWorkload::Realtime, true),
            (InferenceWorkload::Offline, false),
        ] {
            let mut assembler = SentenceAssembler::default();
            let first = assembler
                .push(
                    recognized_chunk("We need", 0, workload, asr_only),
                    AsrPunctuation::Acoustic,
                )
                .unwrap_or_else(|_| panic!("unexpected overflow"));
            assert!(first.is_empty());
            assert!(assembler.pending().is_some());
            let ready = assembler
                .push(
                    recognized_chunk("more time.", 1, workload, asr_only),
                    AsrPunctuation::Acoustic,
                )
                .unwrap_or_else(|_| panic!("unexpected overflow"));
            assert_eq!(ready.len(), 1);
            assert_eq!(ready[0].recognized.source_text, "We need more time.");
            assert!(assembler.pending().is_none());
        }
    }

    #[test]
    fn acoustic_asr_releases_immediately_on_silence_and_adaptive_pauses_and_splits_commas() {
        let mut assembler = SentenceAssembler::default();

        // Even short 3-4 word unpunctuated speech ending on configured VAD `Silence` releases immediately
        let mut short_paused = recognized_chunk(
            "Can you hear me",
            0,
            InferenceWorkload::Realtime,
            false,
        );
        short_paused.job.utterance.end_reason = UtteranceEndReason::Silence;
        let ready_short = assembler
            .push(short_paused, AsrPunctuation::Acoustic)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(ready_short.len(), 1);
        assert_eq!(ready_short[0].recognized.source_text, "Can you hear me");
        assert!(assembler.pending().is_none());

        // Multi-word unpunctuated clause ending on `AdaptiveSilence` micro-pause also releases immediately
        let mut adaptive_clause = recognized_chunk(
            "And this allows us to create completely new proteins in the lab",
            1,
            InferenceWorkload::Realtime,
            false,
        );
        adaptive_clause.job.utterance.end_reason = UtteranceEndReason::AdaptiveSilence;
        let ready = assembler
            .push(adaptive_clause, AsrPunctuation::Acoustic)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(ready.len(), 1);
        assert!(assembler.pending().is_none());

        // Forced `MaxActiveFrames` cut on comma-separated run-on speech splits promptly at the last comma
        let mut run_on = recognized_chunk(
            "When we look at natural evolution, computational design",
            2,
            InferenceWorkload::Realtime,
            false,
        );
        run_on.job.utterance.end_reason = UtteranceEndReason::MaxActiveFrames;
        let split = assembler
            .push(run_on, AsrPunctuation::Acoustic)
            .unwrap_or_else(|_| panic!("unexpected overflow"));
        assert_eq!(split.len(), 1);
        assert_eq!(
            split[0].recognized.source_text,
            "When we look at natural evolution,"
        );
        assert_eq!(
            assembler.pending().unwrap().recognized.source_text,
            "computational design"
        );
    }
}
