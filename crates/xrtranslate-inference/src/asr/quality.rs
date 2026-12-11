//! Provider-neutral checks on completed recognition results.

#[must_use]
pub fn is_probable_asr_hallucination(
    text: &str,
    sample_count: usize,
    sample_rate: u32,
    request_context: Option<&str>,
    echo_candidates: &[String],
    hotwords: &[String],
) -> bool {
    let text = text.trim();
    if text.is_empty() || sample_rate == 0 {
        return false;
    }

    let lowercase = text.to_lowercase();
    let has_context = request_context.is_some_and(|instruction| !instruction.trim().is_empty())
        || hotwords.iter().any(|word| !word.trim().is_empty());
    if lowercase.contains("# asr lexicon")
        || lowercase.contains("asr_lexicon")
        || lowercase.contains("<asr_context")
        || (has_context && lowercase.starts_with("vocabulary:"))
        || (has_context
            && (lowercase.contains("# asr context")
                || lowercase.contains("## language order")
                || lowercase.contains("## terminology")
                || lowercase.contains("## recent bilingual history")))
        || (has_context
            && text.starts_with('{')
            && (lowercase.contains("\"kind\"") || lowercase.contains("\"terms\"")))
    {
        return true;
    }

    let normalized_output = normalized_words(text);
    // Detect models regurgitating the supplied hotword list verbatim or near-verbatim
    // (e.g. "Supporting facilities, electrical equipment, a tutorial, melody.").
    if is_hotword_list_dump(&normalized_output, request_context, hotwords) {
        return true;
    }

    // Repeated speech is legitimate. History alone cannot prove a prompt echo;
    // the same words must also have been supplied in this recognition request.
    if spoken_unit_count(text) >= 2
        && request_context
            .is_some_and(|context| normalized_words(context).contains(&normalized_output))
        && echo_candidates
            .iter()
            .map(|candidate| normalized_words(candidate))
            .any(|candidate| !candidate.is_empty() && candidate == normalized_output)
    {
        return true;
    }

    let seconds = sample_count as f64 / f64::from(sample_rate);
    let maximum_units = ((seconds * 7.0).ceil() as usize + 1).max(4);
    spoken_unit_count(text) > maximum_units
}

fn is_hotword_list_dump(
    normalized_output: &str,
    request_context: Option<&str>,
    hotwords: &[String],
) -> bool {
    let total_units = spoken_unit_count(normalized_output);
    if total_units < 2 {
        return false;
    }
    let mut terms: Vec<String> = hotwords
        .iter()
        .map(|term| normalized_words(term))
        .filter(|term| !term.is_empty())
        .collect();
    if terms.is_empty()
        && let Some(context) = request_context
    {
        for line in context.lines() {
            let body = line
                .split_once(':')
                .map_or(line, |(_, rest)| rest);
            if body.contains([',', '，', '、']) {
                terms.extend(
                    body.split([',', '，', '、'])
                        .map(normalized_words)
                        .filter(|term| !term.is_empty()),
                );
            }
        }
    }
    if terms.len() < 2 {
        return false;
    }
    // Deduplicate and match longest terms first so multi-word phrases consume cleanly.
    terms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    terms.dedup();

    let mut remaining = normalized_output.to_owned();
    let mut matched_terms = 0usize;
    for term in &terms {
        if let Some((start, end)) = find_normalized_span(&remaining, term) {
            matched_terms += 1;
            let mut next = String::with_capacity(remaining.len());
            next.push_str(remaining[..start].trim_end());
            if !next.is_empty() && !remaining[end..].trim_start().is_empty() {
                next.push(' ');
            }
            next.push_str(remaining[end..].trim_start());
            remaining = next;
        }
    }
    if matched_terms < 2 {
        return false;
    }
    let leftover_units = spoken_unit_count(&remaining);
    let covered_units = total_units.saturating_sub(leftover_units);
    covered_units * 5 >= total_units * 4
}

fn find_normalized_span(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let is_ascii_word = needle.is_ascii();
    for (start, _) in haystack.match_indices(needle) {
        let end = start + needle.len();
        if !is_ascii_word {
            return Some((start, end));
        }
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric());
        if before_ok && after_ok {
            return Some((start, end));
        }
    }
    None
}

fn normalized_words(text: &str) -> String {
    let mut normalized = String::new();
    let mut previous_was_space = true;
    for character in text.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            normalized.push(character);
            previous_was_space = false;
        } else if !previous_was_space {
            normalized.push(' ');
            previous_was_space = true;
        }
    }
    normalized.trim().to_owned()
}

fn spoken_unit_count(text: &str) -> usize {
    let mut count = 0;
    let mut in_word = false;
    for character in text.chars() {
        if is_logographic_or_syllabic(character) {
            count += 1;
            in_word = false;
        } else if character.is_alphanumeric() || character == '\'' {
            if !in_word {
                count += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    count
}

fn is_logographic_or_syllabic(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

#[cfg(test)]
mod tests {
    use super::is_probable_asr_hallucination;

    #[test]
    fn detects_verbatim_hotword_list_dump_en_and_zh() {
        let hotwords: Vec<String> = [
            "Supporting facilities",
            "electrical equipment",
            "a tutorial",
            "melody",
            "配套设施",
            "电气设备",
            "教程",
            "旋律",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        assert!(is_probable_asr_hallucination(
            "Supporting facilities, electrical equipment, a tutorial, melody.",
            48_000,
            16_000,
            None,
            &[],
            &hotwords,
        ));
        assert!(is_probable_asr_hallucination(
            "配套设施、电气设备、教程、旋律。",
            48_000,
            16_000,
            None,
            &[],
            &hotwords,
        ));
        assert!(is_probable_asr_hallucination(
            "Supporting facilities, electrical equipment, and a tutorial, melody.",
            48_000,
            16_000,
            None,
            &[],
            &hotwords,
        ));
    }

    #[test]
    fn allows_legitimate_speech_containing_hotwords() {
        let hotwords: Vec<String> = [
            "Supporting facilities",
            "electrical equipment",
            "a tutorial",
            "melody",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        assert!(!is_probable_asr_hallucination(
            "Do you have a tutorial for electrical equipment?",
            48_000,
            16_000,
            None,
            &[],
            &hotwords,
        ));
        assert!(!is_probable_asr_hallucination(
            "melody.",
            32_000,
            16_000,
            None,
            &[],
            &hotwords,
        ));
    }
}
