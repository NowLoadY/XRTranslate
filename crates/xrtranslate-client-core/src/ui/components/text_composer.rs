//! Shared draft editing and submission intent; translation and delivery belong to the host.
use crate::i18n::{UiLanguage, tr};
use crate::ui::{animation::AnimationSystem, theme};
use eframe::egui;
use xrtranslate_engine::language::LanguageCapabilities;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TextMode {
    #[default]
    Translate,
    Direct,
}

#[derive(Default)]
pub struct TextComposer {
    pub text: String,
    pub mode: TextMode,
    submit_key: SubmitShortcut,
    recognition_revision: u64,
}

/// Enter submission shared by text entry surfaces, including IME confirmation.
#[derive(Clone, Default)]
pub struct SubmitShortcut {
    composing: bool,
}

pub struct ComposerContext<'a> {
    pub language: UiLanguage,
    pub capabilities: LanguageCapabilities,
    pub preparing: bool,
    pub input_budget: Option<usize>,
    pub can_copy: bool,
    pub recognition: Option<&'a crate::services::RecognitionInput>,
    pub translation_enabled: bool,
    pub allow_direct: bool,
    pub direct_enabled: bool,
    pub show_languages: bool,
}

pub enum TextAction {
    ContextSettings,
    Copy,
    DismissCopy,
    CopyRecognition,
    CollectRecognition {
        enabled: bool,
        text: String,
    },
    Translate {
        text: String,
        source_lang: String,
        target_lang: String,
    },
    Direct(String),
}

impl TextComposer {
    fn submission(&self, source: &str, target: &str) -> Option<TextAction> {
        let text = self.text.trim();
        if text.is_empty() {
            return None;
        }
        if self.mode == TextMode::Direct {
            return Some(TextAction::Direct(text.to_owned()));
        }
        Some(TextAction::Translate {
            text: text.to_owned(),
            source_lang: source.to_owned(),
            target_lang: target.to_owned(),
        })
    }

    pub fn render(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        languages: (&mut String, &mut String),
        context: ComposerContext<'_>,
    ) -> Option<TextAction> {
        if !context.allow_direct {
            self.mode = TextMode::Translate;
        }
        if self.mode == TextMode::Translate
            && let Some(input) = context.recognition
            && input.revision != self.recognition_revision
        {
            self.text.clone_from(&input.text);
            self.recognition_revision = input.revision;
        }
        let collecting = context.recognition.is_some_and(|input| input.active);
        let mut toggle_collection = false;
        let mut edited = false;
        let editor_id = ui.make_persistent_id((id, "editor"));
        let enter = self.submit_key.pressed(ui.ctx(), editor_id);
        let focused = ui.memory(|memory| memory.has_focus(editor_id));
        let has_content = !self.text.trim().is_empty();
        let expansion = AnimationSystem::animate_bool(
            ui.ctx(),
            editor_id.with("expansion"),
            focused || collecting || has_content,
            theme::animation_timings(ui.ctx()).window_resize,
        );
        let expansion = AnimationSystem::ease_out_cubic(expansion);
        let expanded_height = (ui.ctx().content_rect().height() * 0.22).clamp(96.0, 160.0);
        let editor_height = egui::lerp(32.0..=expanded_height, expansion);
        let mut copy = false;
        let mut context_settings = false;
        let mut submit = false;
        let compact = ui.available_width() < 600.0;
        let radius = if compact { 22 } else { 10 };
        let backdrop = theme::backdrop_opacity(ui.ctx());
        crate::ui::organic_border::show(
            ui,
            editor_id.with("island"),
            egui::Frame::new()
                .fill(if compact {
                    theme::content_backdrop(true).gamma_multiply(backdrop)
                } else {
                    egui::Color32::TRANSPARENT
                })
                .corner_radius(egui::CornerRadius::same(radius))
                .inner_margin(egui::Margin::symmetric(12, 6)),
            radius as f32,
            theme::border().gamma_multiply(backdrop),
            |ui| {
                let input_budget = context
                    .input_budget
                    .filter(|_| self.mode == TextMode::Translate);
                if input_budget.is_some() || context.allow_direct {
                    ui.horizontal_wrapped(|ui| {
                        if context.allow_direct {
                            egui::Frame::new()
                                .fill(theme::history_viewport().gamma_multiply(backdrop))
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    theme::border().gamma_multiply(0.4 * backdrop),
                                ))
                                .corner_radius(8)
                                .inner_margin(2)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    ui.horizontal(|ui| {
                                        for (mode, label) in [
                                            (TextMode::Translate, "Translate"),
                                            (TextMode::Direct, "Direct"),
                                        ] {
                                            let label = tr(context.language, label);
                                            let active = self.mode == mode;
                                            let response = ui
                                                .add_enabled_ui(!collecting, |ui| {
                                                    let resp = ui.add(
                                                        egui::Button::new(
                                                            egui::RichText::new(label)
                                                                .size(11.5)
                                                                .color(if active {
                                                                    theme::primary_dark()
                                                                } else {
                                                                    theme::text_weak()
                                                                })
                                                                .strong(),
                                                        )
                                                        .fill(if active {
                                                            theme::panel_fill(
                                                                ui.ctx(),
                                                                egui::Color32::WHITE,
                                                            )
                                                        } else {
                                                            egui::Color32::TRANSPARENT
                                                        })
                                                        .stroke(if active {
                                                            egui::Stroke::new(
                                                                1.0,
                                                                theme::border()
                                                                    .gamma_multiply(0.45),
                                                            )
                                                        } else {
                                                            egui::Stroke::NONE
                                                        })
                                                        .corner_radius(6)
                                                        .min_size(egui::vec2(56.0, 22.0)),
                                                    );
                                                    ui_director::egui::Control::new(
                                                        label,
                                                        ui_director::egui::ElementKind::Button,
                                                        ui_director::egui::ElementValue::Bool(
                                                            active,
                                                        ),
                                                    )
                                                    .response(ui, resp)
                                                })
                                                .inner;
                                            if response.clicked() {
                                                edited |= self.mode != mode;
                                                self.mode = mode;
                                            }
                                        }
                                    });
                                });
                        }
                        if let Some(budget) = input_budget {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let settings_btn = ui
                                        .add(
                                            egui::Button::image(
                                                egui::Image::new(egui::include_image!(
                                                    "../../../resources/icons/settings.svg"
                                                ))
                                                .fit_to_exact_size(egui::vec2(13.0, 13.0))
                                                .tint(theme::text_weak()),
                                            )
                                            .frame(false)
                                            .min_size(egui::vec2(20.0, 20.0)),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(tr(context.language, "Context length"));
                                    context_settings = ui_director::egui::Control::button(tr(
                                        context.language,
                                        "Settings",
                                    ))
                                    .response(ui, settings_btn)
                                    .clicked();
                                    context_indicator(ui, &self.text, budget, context.language);
                                },
                            );
                        }
                    });
                }
                if context.show_languages && self.mode == TextMode::Translate {
                    edited |= super::translation_language_selector(
                        ui,
                        id,
                        languages.0,
                        languages.1,
                        context.capabilities,
                        context.language,
                    );
                }
                let waiting = self.mode == TextMode::Translate && context.preparing;
                // IME state guards the Enter shortcut, not an explicit click.
                let available = !waiting
                    && !collecting
                    && match self.mode {
                        TextMode::Translate => context.translation_enabled,
                        TextMode::Direct => context.direct_enabled,
                    };
                let mut clicked = false;
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), editor_height),
                    egui::Layout::right_to_left(egui::Align::Max),
                    |ui| {
                        let label = if context.allow_direct {
                            "Send"
                        } else {
                            "Translate"
                        };
                        clicked = super::primary_button_enabled(
                            ui,
                            tr(context.language, label),
                            available && !self.text.trim().is_empty(),
                        )
                        .on_hover_text(tr(
                            context.language,
                            "Enter to send · Shift+Enter for a new line",
                        ))
                        .clicked();
                        if waiting {
                            ui.spinner();
                        }
                        if self.mode == TextMode::Translate
                            && context.can_copy
                            && !waiting
                            && !collecting
                        {
                            copy = super::action_button::floating_copy_button(
                                ui,
                                tr(context.language, "Copy translation"),
                            )
                            .clicked();
                        }
                        if self.mode == TextMode::Translate && context.recognition.is_some() {
                            toggle_collection = ui
                                .add_enabled_ui(!waiting || collecting, |ui| {
                                    super::action_button::recognition_input_button(
                                        ui,
                                        tr(
                                            context.language,
                                            if collecting {
                                                "Finish collecting and translate"
                                            } else {
                                                "Collect recognized text"
                                            },
                                        ),
                                        collecting,
                                    )
                                })
                                .inner
                                .clicked();
                        }
                        egui::ScrollArea::vertical()
                            .id_salt((id, "draft_scroll"))
                            .min_scrolled_height(32.0)
                            .max_height(editor_height)
                            .stick_to_bottom(collecting)
                            .show(ui, |ui| {
                                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                    let hint = if self.mode == TextMode::Translate {
                                        "Type text to translate…"
                                    } else {
                                        "Type a message…"
                                    };
                                    let response = ui.add_enabled(
                                        !collecting,
                                        egui::TextEdit::multiline(&mut self.text)
                                            .id(editor_id)
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(1)
                                            .font(egui::FontId::proportional(13.5))
                                            .min_size(egui::vec2(0.0, editor_height))
                                            .align(egui::Align2::LEFT_TOP)
                                            .frame(
                                                egui::Frame::NONE
                                                    .inner_margin(egui::Margin::symmetric(0, 8)),
                                            )
                                            .hint_text(tr(context.language, hint)),
                                    );
                                    edited |= response.changed();
                                    if let Some(text) = ui_director::egui::record_text_input(
                                        ui,
                                        editor_id,
                                        id,
                                        &self.text,
                                        response.enabled(),
                                        response.rect,
                                    ) {
                                        edited |= self.text != text;
                                        self.text = text;
                                    }
                                });
                            });
                    },
                );
                submit = (clicked || enter) && available && !self.text.trim().is_empty();
            },
        );
        if context_settings {
            Some(TextAction::ContextSettings)
        } else if toggle_collection {
            Some(TextAction::CollectRecognition {
                enabled: !collecting,
                text: self.text.clone(),
            })
        } else if submit {
            self.submit_key = SubmitShortcut::default();
            ui.memory_mut(|memory| memory.request_focus(editor_id));
            self.submission(languages.0, languages.1)
        } else if edited
            && (context.can_copy || (context.preparing && context.recognition.is_some()))
        {
            Some(TextAction::DismissCopy)
        } else if copy {
            Some(TextAction::Copy)
        } else {
            None
        }
    }
}

fn context_indicator(ui: &mut egui::Ui, text: &str, budget: usize, language: UiLanguage) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let used = xrtranslate_prompt::estimated_tokens(trimmed);
    let exceeded = used > budget;
    let color = if exceeded {
        crate::ui::theme::danger()
    } else {
        crate::ui::theme::text_weak()
    };
    let remaining = budget as i64 - used as i64;
    let label = if ui.available_width() < 240.0 {
        format!("≈{remaining}")
    } else {
        format!("{} · ≈{remaining}", tr(language, "Context remaining"))
    };
    ui.label(egui::RichText::new(label).size(11.0).color(color))
        .on_hover_text(tr(
            language,
            "Estimated tokens available for one translation. Longer text is split automatically.",
        ));
}

impl SubmitShortcut {
    pub fn pressed(&mut self, ctx: &egui::Context, editor_id: egui::Id) -> bool {
        let focused = ctx.memory(|memory| memory.has_focus(editor_id));
        let was_composing = self.composing;
        let ime_event = ctx.input(|input| {
            let mut changed = false;
            if focused {
                for event in &input.events {
                    match event {
                        egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                            // Some platforms send empty preedit events while the
                            // editor is merely focused, without any composition.
                            changed |= self.composing || !text.is_empty();
                            self.composing = !text.is_empty();
                        }
                        egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                            changed |= self.composing || !text.is_empty();
                            self.composing = false;
                        }
                        _ => {}
                    }
                }
            } else {
                self.composing = false;
            }
            changed
        });
        let ime_busy = was_composing || self.composing || ime_event;
        focused
            && ctx.input_mut(|input| {
                let mut enter = false;
                input.events.retain(|event| {
                    if let egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        repeat,
                        modifiers,
                        ..
                    } = event
                        && *modifiers == egui::Modifiers::NONE
                    {
                        // Confirming an IME candidate must neither submit the
                        // draft nor insert a newline into the committed text.
                        enter |= !repeat && !ime_busy;
                        false
                    } else {
                        true
                    }
                });
                enter
            })
    }
}
