//! SM-2 spaced repetition state and persistent daily study progress.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const SECONDS_PER_DAY: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rating {
    Again,
    Hard,
    Good,
    Easy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mastery {
    New,
    Due,
    Learning,
    Mastered,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CardState {
    pub repetitions: u32,
    pub interval_days: f32,
    pub ease_factor: f32,
    pub due_unix: u64,
    pub lapses: u32,
    pub last_reviewed_unix: u64,
}

impl Default for CardState {
    fn default() -> Self {
        Self {
            repetitions: 0,
            interval_days: 0.0,
            ease_factor: 2.5,
            due_unix: 0,
            lapses: 0,
            last_reviewed_unix: 0,
        }
    }
}

impl CardState {
    /// Computes the next `(interval_days, repetitions, ease_factor)` under SM-2.
    pub(crate) fn preview(&self, rating: Rating) -> (f32, u32, f32) {
        let ef = self.ease_factor.clamp(1.3, 3.0);
        match rating {
            Rating::Again => (1.0 / 1440.0, 0, (ef - 0.20).max(1.3)),
            Rating::Hard => {
                let next_iv = if self.repetitions == 0 {
                    0.5 // 12 hours
                } else {
                    (self.interval_days * 1.2).max(1.0)
                };
                (next_iv, self.repetitions.max(1), (ef - 0.15).max(1.3))
            }
            Rating::Good => {
                let next_iv = match self.repetitions {
                    0 => 1.0,
                    1 => 3.0,
                    _ => (self.interval_days * ef).max(self.interval_days + 1.0),
                };
                (next_iv, self.repetitions + 1, ef)
            }
            Rating::Easy => {
                let next_iv = match self.repetitions {
                    0 => 4.0,
                    1 => 6.0,
                    _ => (self.interval_days * ef * 1.3).max(self.interval_days + 2.0),
                };
                (next_iv, self.repetitions + 1, (ef + 0.15).min(3.0))
            }
        }
    }

    pub(crate) fn apply(&mut self, rating: Rating, now_unix: u64) {
        let (interval_days, repetitions, ease_factor) = self.preview(rating);
        if rating == Rating::Again {
            self.lapses += 1;
        }
        self.interval_days = interval_days;
        self.repetitions = repetitions;
        self.ease_factor = ease_factor;
        self.last_reviewed_unix = now_unix;
        self.due_unix = now_unix.saturating_add((interval_days * SECONDS_PER_DAY as f32) as u64);
    }

    pub(crate) fn mastery(&self, now_unix: u64) -> Mastery {
        if self.last_reviewed_unix == 0 {
            Mastery::New
        } else if self.due_unix <= now_unix {
            Mastery::Due
        } else if self.interval_days >= 7.0 && self.repetitions >= 3 {
            Mastery::Mastered
        } else {
            Mastery::Learning
        }
    }
}

pub(crate) fn format_interval(days: f32) -> String {
    if days < 1.0 / 24.0 {
        let mins = (days * 1440.0).round().max(1.0) as u32;
        format!("{mins}m")
    } else if days < 1.0 {
        let hrs = (days * 24.0).round().max(1.0) as u32;
        format!("{hrs}h")
    } else if days < 30.0 {
        let d = days.round().max(1.0) as u32;
        format!("{d}d")
    } else {
        let mo = (days / 30.0).round().max(1.0) as u32;
        format!("{mo}mo")
    }
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn day_index(unix: u64) -> u64 {
    unix / SECONDS_PER_DAY
}

#[derive(Default, Serialize, Deserialize)]
struct PersistedStudy {
    #[serde(default)]
    cards: BTreeMap<String, CardState>,
    #[serde(default)]
    today_day: u64,
    #[serde(default)]
    today_reviews: u32,
}

#[derive(Default)]
pub(crate) struct StudyStore {
    path: Option<PathBuf>,
    data: PersistedStudy,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct FolderStats {
    pub due: usize,
    pub new_words: usize,
    pub learning: usize,
    pub mastered: usize,
}

impl StudyStore {
    pub(crate) fn load_from(dir: &Path) -> Self {
        let path = dir.join("study_progress.json");
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<PersistedStudy>(&text).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            data,
        }
    }

    fn key(source: &str, source_lang: &str) -> String {
        format!("{}\u{1f}{}", source_lang.to_lowercase(), source.trim())
    }

    pub(crate) fn state(&self, source: &str, source_lang: &str) -> CardState {
        self.data
            .cards
            .get(&Self::key(source, source_lang))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn mastery(&self, source: &str, source_lang: &str, now: u64) -> Mastery {
        self.data
            .cards
            .get(&Self::key(source, source_lang))
            .map_or(Mastery::New, |card| card.mastery(now))
    }

    pub(crate) fn record_review(&mut self, source: &str, source_lang: &str, rating: Rating) {
        let now = now_unix();
        let today = day_index(now);
        if self.data.today_day != today {
            self.data.today_day = today;
            self.data.today_reviews = 0;
        }
        self.data.today_reviews = self.data.today_reviews.saturating_add(1);
        let entry = self
            .data
            .cards
            .entry(Self::key(source, source_lang))
            .or_default();
        entry.apply(rating, now);
        self.save();
    }

    pub(crate) fn today_reviews(&self) -> u32 {
        let today = day_index(now_unix());
        if self.data.today_day == today {
            self.data.today_reviews
        } else {
            0
        }
    }

    pub(crate) fn folder_stats<'a>(
        &self,
        words: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> FolderStats {
        let now = now_unix();
        let mut stats = FolderStats::default();
        for (source, lang) in words {
            match self.mastery(source, lang, now) {
                Mastery::New => stats.new_words += 1,
                Mastery::Due => stats.due += 1,
                Mastery::Learning => stats.learning += 1,
                Mastery::Mastered => stats.mastered += 1,
            }
        }
        stats
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.data) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }
}
