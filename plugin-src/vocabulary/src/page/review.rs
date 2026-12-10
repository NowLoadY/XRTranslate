//! Interactive active-recall study session: Flashcards, Multiple-Choice Quiz,
//! and Spelling practice backed by SM-2 spaced repetition.

use super::Page;
use crate::{
    archive::vocabulary::Record,
    i18n::{UiLanguage, tr},
    study::{Mastery, Rating, StudyStore, format_interval, now_unix},
    ui::{components, theme},
};
use eframe::egui;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StudyMode {
    Flashcard,
    Quiz,
    Spelling,
}

#[derive(Clone)]
struct ReviewCard {
    source: String,
    source_lang: String,
    translated: String,
    target_lang: String,
}

pub(super) struct ReviewSession {
    mode: StudyMode,
    reverse: bool,
    queue: Vec<ReviewCard>,
    all_pool: Vec<ReviewCard>,
    index: usize,
    revealed: bool,
    // Quiz state
    choices: Vec<String>,
    selected_choice: Option<usize>,
    correct_choice: usize,
    // Spelling state
    typed: String,
    spell_submitted: bool,
    spell_correct: bool,
    hint_chars: usize,
    focus_input: bool,
    // Session telemetry
    reviewed: usize,
    remembered: usize,
    requeued: usize,
    seed: u64,
}

impl ReviewSession {
    pub(super) fn start(records: &[Record], store: &StudyStore, mode: StudyMode) -> Option<Self> {
        let now = now_unix();
        let mut items: Vec<(u8, u64, ReviewCard)> = records
            .iter()
            .filter(|r| !r.entry.source.trim().is_empty() && !r.entry.translated.trim().is_empty())
            .map(|r| {
                let state = store.state(&r.entry.source, &r.entry.source_lang);
                let priority = match state.mastery(now) {
                    Mastery::Due => 0,
                    Mastery::New => 1,
                    Mastery::Learning => 2,
                    Mastery::Mastered => 3,
                };
                (
                    priority,
                    state.due_unix,
                    ReviewCard {
                        source: r.entry.source.clone(),
                        source_lang: r.entry.source_lang.clone(),
                        translated: r.entry.translated.clone(),
                        target_lang: r.entry.target_lang.clone(),
                    },
                )
            })
            .collect();
        if items.is_empty() {
            return None;
        }
        items.sort_by_key(|(prio, due, _)| (*prio, *due));
        let all_pool: Vec<ReviewCard> = items.iter().map(|(_, _, c)| c.clone()).collect();
        // Prioritize due + new words (up to 20 cards per focused session).
        let queue: Vec<ReviewCard> = items
            .into_iter()
            .take(20)
            .map(|(_, _, card)| card)
            .collect();

        let mut session = Self {
            mode,
            reverse: false,
            queue,
            all_pool,
            index: 0,
            revealed: false,
            choices: Vec::new(),
            selected_choice: None,
            correct_choice: 0,
            typed: String::new(),
            spell_submitted: false,
            spell_correct: false,
            hint_chars: 1,
            focus_input: true,
            reviewed: 0,
            remembered: 0,
            requeued: 0,
            seed: now.max(1),
        };
        session.prepare_card();
        Some(session)
    }

    fn next_rand(&mut self) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed as usize
    }

    fn current(&self) -> Option<&ReviewCard> {
        self.queue.get(self.index)
    }

    fn finished(&self) -> bool {
        self.index >= self.queue.len()
    }

    fn prepare_card(&mut self) {
        self.revealed = false;
        self.selected_choice = None;
        self.typed.clear();
        self.spell_submitted = false;
        self.spell_correct = false;
        self.hint_chars = 1;
        self.focus_input = true;
        self.choices.clear();
        self.correct_choice = 0;

        let Some(card) = self.queue.get(self.index).cloned() else {
            return;
        };
        let answer = if self.reverse {
            card.source.clone()
        } else {
            card.translated.clone()
        };
        let mut distractors: Vec<String> = self
            .all_pool
            .iter()
            .map(|c| {
                if self.reverse {
                    c.source.clone()
                } else {
                    c.translated.clone()
                }
            })
            .filter(|text| !text.eq_ignore_ascii_case(&answer))
            .collect();
        distractors.sort();
        distractors.dedup();
        // Fisher-Yates shuffle distractors and pick up to 3.
        for i in (1..distractors.len()).rev() {
            let j = self.next_rand() % (i + 1);
            distractors.swap(i, j);
        }
        let mut opts: Vec<String> = distractors.into_iter().take(3).collect();
        opts.push(answer.clone());
        for i in (1..opts.len()).rev() {
            let j = self.next_rand() % (i + 1);
            opts.swap(i, j);
        }
        self.correct_choice = opts.iter().position(|x| x == &answer).unwrap_or(0);
        self.choices = opts;
    }

    fn commit_rating(&mut self, rating: Rating, store: &mut StudyStore) {
        let Some(card) = self.queue.get(self.index).cloned() else {
            return;
        };
        store.record_review(&card.source, &card.source_lang, rating);
        self.reviewed += 1;
        if rating == Rating::Again {
            // Re-queue missed card a few slots later so the learner actively reinforces it.
            if self.requeued < 10 {
                let insert_at = (self.index + 3).min(self.queue.len());
                self.queue.insert(insert_at, card);
                self.requeued += 1;
            }
        } else {
            self.remembered += 1;
        }
        self.index += 1;
        self.prepare_card();
    }
}

impl Page {
    pub(super) fn show_review(&mut self, ui: &mut egui::Ui, language: UiLanguage) {
        let Some(mut session) = self.review.take() else {
            return;
        };

        let escape_exit = !ui.ctx().text_edit_focused()
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut exit = escape_exit;

        // Top bar: back button, mode switcher, direction toggle, progress count.
        ui.horizontal_wrapped(|ui| {
            exit |= components::back_button(ui, tr(language, "Back to vocabulary")).clicked();
            ui.add_space(4.0);
            for (mode, label) in [
                (StudyMode::Flashcard, tr(language, "Flashcard")),
                (StudyMode::Quiz, tr(language, "Quiz")),
                (StudyMode::Spelling, tr(language, "Spelling")),
            ] {
                if components::selectable_value(ui, &mut session.mode, mode, label).changed() {
                    session.prepare_card();
                }
            }
            if session.mode != StudyMode::Spelling {
                ui.add_space(6.0);
                let dir_label = if session.reverse {
                    tr(language, "Meaning → Word")
                } else {
                    tr(language, "Word → Meaning")
                };
                if components::secondary_button(ui, dir_label).clicked() {
                    session.reverse = !session.reverse;
                    session.prepare_card();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let current_pos = (session.index + 1).min(session.queue.len());
                ui.label(
                    egui::RichText::new(format!("{current_pos} / {}", session.queue.len()))
                        .font(egui::FontId::monospace(12.0))
                        .color(theme::text_weak())
                        .strong(),
                );
            });
        });

        // Slim progress bar.
        ui.add_space(6.0);
        let frac = if session.queue.is_empty() {
            1.0
        } else {
            (session.index as f32 / session.queue.len() as f32).clamp(0.0, 1.0)
        };
        let (bar_rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
        let radius = egui::CornerRadius::same(2);
        ui.painter().rect_filled(
            bar_rect,
            radius,
            egui::Color32::from_rgba_unmultiplied(47, 124, 246, 28),
        );
        if frac > 0.001 {
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    bar_rect.min,
                    egui::vec2(bar_rect.width() * frac, bar_rect.height()),
                ),
                radius,
                theme::primary(),
            );
        }

        ui.add_space(16.0);

        if session.finished() {
            let accuracy = if session.reviewed == 0 {
                100
            } else {
                ((session.remembered as f32 / session.reviewed as f32) * 100.0).round() as usize
            };
            components::card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        egui::RichText::new(tr(language, "Session complete"))
                            .size(22.0)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "{}: {}  ·  {}: {}%",
                            tr(language, "Reviewed"),
                            session.reviewed,
                            tr(language, "Accuracy"),
                            accuracy,
                        ))
                        .size(14.0)
                        .color(theme::text_normal()),
                    );
                    ui.add_space(18.0);
                    ui.horizontal(|ui| {
                        let btn_w = 220.0_f32.min(ui.available_width());
                        ui.add_space(((ui.available_width() - btn_w) * 0.5).max(0.0));
                        if components::primary_button(ui, tr(language, "Back to vocabulary"))
                            .clicked()
                        {
                            exit = true;
                        }
                        if components::secondary_button(ui, tr(language, "Review again")).clicked()
                        {
                            if let Some(restarted) =
                                ReviewSession::start(&self.records, &self.study, session.mode)
                            {
                                session = restarted;
                            }
                        }
                    });
                    ui.add_space(14.0);
                });
            });
        } else if let Some(card) = session.current().cloned() {
            match session.mode {
                StudyMode::Flashcard => {
                    self.render_flashcard(ui, &mut session, &card, language);
                }
                StudyMode::Quiz => {
                    self.render_quiz(ui, &mut session, &card, language);
                }
                StudyMode::Spelling => {
                    self.render_spelling(ui, &mut session, &card, language);
                }
            }
        }

        if !exit {
            self.review = Some(session);
        }
    }

    fn render_flashcard(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut ReviewSession,
        card: &ReviewCard,
        language: UiLanguage,
    ) {
        let (front_lang, front_text, back_lang, back_text) = if session.reverse {
            (
                &card.target_lang,
                &card.translated,
                &card.source_lang,
                &card.source,
            )
        } else {
            (
                &card.source_lang,
                &card.source,
                &card.target_lang,
                &card.translated,
            )
        };

        let key_flip = !ui.ctx().text_edit_focused()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space));
        if key_flip {
            session.revealed = !session.revealed;
        }

        let mut card_clicked = false;
        components::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(190.0);
            let inner = ui.scope(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(14.0);
                    ui.weak(crate::language_label(language, front_lang));
                    ui.add_space(10.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(front_text)
                                .size(28.0)
                                .strong()
                                .color(theme::text_strong()),
                        )
                        .wrap(),
                    );
                    ui.add_space(16.0);
                    if session.revealed {
                        ui.separator();
                        ui.add_space(12.0);
                        ui.weak(crate::language_label(language, back_lang));
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(back_text)
                                    .size(22.0)
                                    .strong()
                                    .color(theme::primary_dark()),
                            )
                            .wrap(),
                        );
                    } else {
                        ui.add_space(14.0);
                        ui.weak(tr(language, "Click card or press Space to reveal"));
                    }
                    ui.add_space(14.0);
                });
            });
            card_clicked = ui
                .interact(
                    inner.response.rect,
                    ui.make_persistent_id("vocab_flashcard_flip"),
                    egui::Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();
        });
        if card_clicked {
            session.revealed = !session.revealed;
        }

        ui.add_space(14.0);
        if !session.revealed {
            ui.vertical_centered(|ui| {
                if components::primary_button(ui, tr(language, "Show answer")).clicked() {
                    session.revealed = true;
                }
            });
        } else {
            let state = self.study.state(&card.source, &card.source_lang);
            let ratings = [
                (Rating::Again, tr(language, "Again"), egui::Key::Num1),
                (Rating::Hard, tr(language, "Hard"), egui::Key::Num2),
                (Rating::Good, tr(language, "Good"), egui::Key::Num3),
                (Rating::Easy, tr(language, "Easy"), egui::Key::Num4),
            ];
            let mut chosen = None;
            ui.columns(4, |cols| {
                for (col, (rating, label, key)) in cols.iter_mut().zip(ratings) {
                    let (days, _, _) = state.preview(rating);
                    let caption = format!("{label} ({})", format_interval(days));
                    let pressed = !col.ctx().text_edit_focused()
                        && col.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
                    let clicked = match rating {
                        Rating::Again => components::danger_button(col, &caption).clicked(),
                        Rating::Good => components::primary_button(col, &caption).clicked(),
                        _ => components::secondary_button(col, &caption).clicked(),
                    };
                    if clicked || pressed {
                        chosen = Some(rating);
                    }
                }
            });
            if let Some(rating) = chosen {
                session.commit_rating(rating, &mut self.study);
            }
        }
    }

    fn render_quiz(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut ReviewSession,
        card: &ReviewCard,
        language: UiLanguage,
    ) {
        let (prompt_lang, prompt_text) = if session.reverse {
            (&card.target_lang, &card.translated)
        } else {
            (&card.source_lang, &card.source)
        };

        components::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                ui.weak(crate::language_label(language, prompt_lang));
                ui.add_space(8.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(prompt_text)
                            .size(26.0)
                            .strong()
                            .color(theme::text_strong()),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
            });
        });

        ui.add_space(12.0);
        let keys = [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4];
        let mut pick = None;
        for (i, choice) in session.choices.iter().enumerate() {
            let answered = session.selected_choice.is_some();
            let is_correct = i == session.correct_choice;
            let is_selected = session.selected_choice == Some(i);
            let border = if answered && is_correct {
                egui::Color32::from_rgb(22, 163, 74)
            } else if answered && is_selected {
                egui::Color32::from_rgb(220, 38, 38)
            } else {
                theme::border().gamma_multiply(0.6)
            };
            let hotkey = !answered
                && !ui.ctx().text_edit_focused()
                && keys
                    .get(i)
                    .is_some_and(|k| ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, *k)));
            let mut choice_clicked = false;
            components::card_with_border(ui, border, |ui| {
                ui.set_width(ui.available_width());
                let inner = ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{}.", i + 1))
                            .font(egui::FontId::monospace(13.0))
                            .color(theme::text_weak())
                            .strong(),
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(choice)
                                .size(15.0)
                                .color(theme::text_strong()),
                        )
                        .wrap(),
                    );
                });
                choice_clicked = ui
                    .interact(
                        inner.response.rect,
                        ui.make_persistent_id(("vocab_quiz_choice", i)),
                        egui::Sense::click(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked();
            });
            if !answered && (choice_clicked || hotkey) {
                pick = Some(i);
            }
            ui.add_space(6.0);
        }

        if let Some(idx) = pick {
            session.selected_choice = Some(idx);
        }

        if let Some(chosen) = session.selected_choice {
            ui.add_space(6.0);
            let correct = chosen == session.correct_choice;
            let enter = !ui.ctx().text_edit_focused()
                && ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                        || i.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                });
            ui.horizontal(|ui| {
                if correct {
                    ui.colored_label(
                        egui::Color32::from_rgb(22, 163, 74),
                        tr(language, "Correct"),
                    );
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(220, 38, 38),
                        tr(language, "Keep practicing"),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if components::primary_button(ui, tr(language, "Next")).clicked() || enter {
                        let rating = if correct { Rating::Good } else { Rating::Again };
                        session.commit_rating(rating, &mut self.study);
                    }
                });
            });
        }
    }

    fn render_spelling(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut ReviewSession,
        card: &ReviewCard,
        language: UiLanguage,
    ) {
        let hint = build_spelling_hint(&card.source, session.hint_chars);
        components::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                ui.weak(format!(
                    "{} → {}",
                    crate::language_label(language, &card.target_lang),
                    crate::language_label(language, &card.source_lang),
                ));
                ui.add_space(8.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&card.translated)
                            .size(24.0)
                            .strong()
                            .color(theme::text_strong()),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(hint)
                        .font(egui::FontId::monospace(15.0))
                        .color(theme::text_weak()),
                );
                ui.add_space(10.0);
            });
        });

        ui.add_space(12.0);
        let mut submit = false;
        ui.horizontal(|ui| {
            let input_w = (ui.available_width() - 150.0).max(120.0);
            let resp = ui
                .add_enabled_ui(!session.spell_submitted, |ui| {
                    components::text_edit_ui(
                        ui,
                        "vocab_spell_input",
                        egui::TextEdit::singleline(&mut session.typed)
                            .hint_text(tr(language, "Type the word"))
                            .desired_width(input_w),
                    )
                })
                .inner;
            if session.focus_input && !session.spell_submitted {
                resp.request_focus();
                session.focus_input = false;
            }
            if !session.spell_submitted
                && resp.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                submit = true;
            }
            if !session.spell_submitted {
                if components::secondary_button(ui, tr(language, "Hint")).clicked() {
                    session.hint_chars = (session.hint_chars + 1).min(card.source.chars().count());
                    session.focus_input = true;
                }
                if components::primary_button(ui, tr(language, "Check")).clicked() {
                    submit = true;
                }
            }
        });

        if submit && !session.spell_submitted {
            let expected = card.source.trim().to_lowercase();
            let actual = session.typed.trim().to_lowercase();
            session.spell_correct = !actual.is_empty() && actual == expected;
            session.spell_submitted = true;
        }

        if session.spell_submitted {
            ui.add_space(10.0);
            let enter = !ui.ctx().text_edit_focused()
                && ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                        || i.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                });
            ui.horizontal(|ui| {
                if session.spell_correct {
                    ui.colored_label(
                        egui::Color32::from_rgb(22, 163, 74),
                        format!("✓ {}", card.source),
                    );
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(220, 38, 38),
                        format!("{} → {}", tr(language, "Answer"), card.source),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if components::primary_button(ui, tr(language, "Next")).clicked() || enter {
                        let rating = if session.spell_correct {
                            Rating::Good
                        } else {
                            Rating::Again
                        };
                        session.commit_rating(rating, &mut self.study);
                    }
                });
            });
        }
    }
}

fn build_spelling_hint(word: &str, reveal_chars: usize) -> String {
    let mut out = String::new();
    let mut revealed = 0usize;
    for ch in word.chars() {
        if ch.is_whitespace() || ch.is_ascii_punctuation() {
            out.push(ch);
        } else if revealed < reveal_chars {
            out.push(ch);
            revealed += 1;
        } else {
            out.push('_');
        }
        out.push(' ');
    }
    out.trim_end().to_owned()
}
