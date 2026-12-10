//! Multilingual OSC chatbox profanity filter backed by `assets/profanity.json`.
//!
//! Runs a unified pipeline: affectionate phrase/word replacement followed by
//! `*` masking for any remaining profanity. When `pro` is enabled, every
//! ASCII `N` / `n` is also replaced with `*`.

use serde::Deserialize;
use std::sync::OnceLock;

const LEXICON_JSON: &str = include_str!("../../assets/profanity.json");

#[derive(Deserialize)]
struct RawLexicon {
    #[serde(default)]
    mask: Vec<RawMaskRule>,
    #[serde(default)]
    affection: Vec<RawLoveRule>,
}

#[derive(Deserialize)]
struct RawMaskRule {
    pattern: String,
    mask: Vec<usize>,
    #[serde(default)]
    whole_word: bool,
}

#[derive(Deserialize)]
struct RawLoveRule {
    pattern: String,
    replacement: String,
    #[serde(default)]
    whole_word: bool,
}

struct MaskRule {
    pattern: Vec<char>,
    mask: Vec<usize>,
    whole_word: bool,
}

struct LoveRule {
    pattern: Vec<char>,
    replacement: String,
    whole_word: bool,
}

struct Lexicon {
    mask_rules: Vec<MaskRule>,
    love_rules: Vec<LoveRule>,
}

impl Lexicon {
    fn from_json(json: &str) -> Option<Self> {
        let raw: RawLexicon = serde_json::from_str(json).ok()?;
        let mask_rules = raw
            .mask
            .into_iter()
            .map(|r| MaskRule {
                pattern: r.pattern.to_lowercase().chars().collect(),
                mask: r.mask,
                whole_word: r.whole_word,
            })
            .collect();
        let love_rules = raw
            .affection
            .into_iter()
            .map(|r| LoveRule {
                pattern: r.pattern.to_lowercase().chars().collect(),
                replacement: r.replacement,
                whole_word: r.whole_word,
            })
            .collect();
        Some(Self {
            mask_rules,
            love_rules,
        })
    }

    fn apply_mask(&self, input: &str) -> Vec<char> {
        let mut chars: Vec<char> = input.chars().collect();
        let lower: Vec<char> = chars
            .iter()
            .map(|ch| ch.to_lowercase().next().unwrap_or(*ch))
            .collect();
        let len = lower.len();

        for rule in &self.mask_rules {
            let plen = rule.pattern.len();
            if plen == 0 || plen > len {
                continue;
            }
            let mut i = 0;
            while i + plen <= len {
                if lower[i..i + plen] == rule.pattern[..] {
                    let boundary_ok = !rule.whole_word
                        || ((i == 0 || !lower[i - 1].is_alphabetic())
                            && (i + plen == len || !lower[i + plen].is_alphabetic()));
                    if boundary_ok {
                        for &offset in &rule.mask {
                            if offset < plen {
                                chars[i + offset] = '*';
                            }
                        }
                        i += plen;
                        continue;
                    }
                }
                i += 1;
            }
        }
        chars
    }

    fn apply_affection(&self, input: &str) -> Vec<char> {
        let chars: Vec<char> = input.chars().collect();
        let lower: Vec<char> = chars
            .iter()
            .map(|ch| ch.to_lowercase().next().unwrap_or(*ch))
            .collect();
        let len = lower.len();
        let mut out = Vec::with_capacity(len + 16);
        let mut i = 0;

        'outer: while i < len {
            for rule in &self.love_rules {
                let plen = rule.pattern.len();
                if plen == 0 || i + plen > len {
                    continue;
                }
                if lower[i..i + plen] == rule.pattern[..] {
                    let boundary_ok = !rule.whole_word
                        || ((i == 0 || !lower[i - 1].is_alphabetic())
                            && (i + plen == len || !lower[i + plen].is_alphabetic()));
                    if boundary_ok {
                        let matched = &chars[i..i + plen];
                        out.extend(match_case(matched, &rule.replacement));
                        i += plen;
                        continue 'outer;
                    }
                }
            }
            out.push(chars[i]);
            i += 1;
        }

        let intermediate: String = out.into_iter().collect();
        self.apply_mask(&intermediate)
    }
}

fn lexicon() -> &'static Lexicon {
    static LEXICON: OnceLock<Lexicon> = OnceLock::new();
    LEXICON.get_or_init(|| {
        Lexicon::from_json(LEXICON_JSON).unwrap_or(Lexicon {
            mask_rules: Vec::new(),
            love_rules: Vec::new(),
        })
    })
}

pub(super) fn filter(input: &str, pro: bool) -> String {
    if input.is_empty() {
        return String::new();
    }

    let lex = lexicon();
    let mut chars: Vec<char> = lex.apply_affection(input);

    if pro {
        for ch in &mut chars {
            if *ch == 'n' || *ch == 'N' {
                *ch = '*';
            }
        }
    }

    chars.into_iter().collect()
}

/// Preserves ALL-CAPS or Title-Case of the original matched Latin/Cyrillic word.
fn match_case(original: &[char], replacement: &str) -> Vec<char> {
    let letters: Vec<char> = original
        .iter()
        .copied()
        .filter(|c| c.is_alphabetic())
        .collect();
    let all_upper = letters.len() > 1 && letters.iter().all(|c| c.is_uppercase());
    let first_upper = letters.first().is_some_and(|c| c.is_uppercase());

    if all_upper {
        replacement.to_uppercase().chars().collect()
    } else if first_upper {
        let mut rep = replacement.chars();
        let mut out = Vec::new();
        if let Some(first) = rep.next() {
            out.extend(first.to_uppercase());
            out.extend(rep);
        }
        out
    } else {
        replacement.chars().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_lexicon_loads_and_filters() {
        let lex = lexicon();
        assert!(lex.mask_rules.len() >= 100);
        assert!(lex.love_rules.len() >= 200);
        assert_eq!(filter("Nice morning!", true), "*ice mor*i*g!");
        assert_eq!(filter("classic cocktail", false), "classic cocktail");
    }
}
