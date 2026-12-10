use super::{
    Page,
    examples::{self, Step},
};
use crate::{
    archive::{
        Archive,
        vocabulary::{Action, Translation},
    },
    i18n::{UiLanguage, tr, tr_dynamic},
    ui::{components, theme},
};
use eframe::egui;
use xrtranslate_engine::language::{LanguageCapabilities, SupportedLanguage};

impl Page {
    pub(super) fn show_detail(
        &mut self,
        ui: &mut egui::Ui,
        archive: &Archive,
        language: UiLanguage,
        capabilities: LanguageCapabilities,
        ask: &mut crate::Inference,
    ) {
        let detail = self.detail.take().unwrap();
        let escape_back = self.word_edit.is_none()
            && !egui::Popup::is_any_open(ui.ctx())
            && !ui.ctx().text_edit_focused()
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut back = escape_back;
        ui.horizontal(|ui| {
            back |= components::back_button(ui, tr(language, "Back to vocabulary")).clicked();
            ui.weak(tr(language, "Vocabulary"));
            if self.pending.is_some() {
                ui.spinner();
            }
        });
        ui.add_space(18.0);
        language_label(ui, &detail.source_lang, language);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if components::copy_button(ui, tr(language, "Copy word")).clicked() {
                    ui.ctx().copy_text(detail.source.clone());
                }
                let headword_width = ui.available_width().max(40.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_max_width(headword_width);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&detail.source)
                                .size(30.0)
                                .strong()
                                .color(theme::text_strong()),
                        )
                        .wrap()
                        .selectable(true),
                    );
                });
            });
        });
        ui.add_space(20.0);
        let busy = self.pending.is_some();
        let mut action = None;
        egui::ScrollArea::vertical()
            .id_salt("vocabulary_detail")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for row in &detail.rows {
                    ui.push_id(row.id, |ui| {
                        components::card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            language_label(ui, &row.entry.target_lang, language);
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add_enabled_ui(!busy, |ui| {
                                            let del = components::delete_button(
                                                ui,
                                                tr(language, "Remove this translation"),
                                            );
                                            egui::Popup::menu(&del).show(|ui| {
                                                ui.label(tr(language, "Remove this translation"));
                                                ui.horizontal(|ui| {
                                                    if components::danger_button(
                                                        ui,
                                                        tr(language, "Delete"),
                                                    )
                                                    .clicked()
                                                    {
                                                        action = Some(Action::Remove(row.id));
                                                        ui.close();
                                                    }
                                                    if components::secondary_button(
                                                        ui,
                                                        tr(language, "Cancel"),
                                                    )
                                                    .clicked()
                                                    {
                                                        ui.close();
                                                    }
                                                });
                                            });
                                            if components::edit_button(
                                                ui,
                                                tr(language, "Edit translation"),
                                            )
                                            .clicked()
                                            {
                                                self.word_edit = Some((row.clone(), self.folder));
                                            }
                                        });
                                        if !row.entry.translated.is_empty()
                                            && components::copy_button(
                                                ui,
                                                tr(language, "Copy translation"),
                                            )
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(row.entry.translated.clone());
                                        }
                                        let width = ui.available_width().max(40.0);
                                        ui.with_layout(
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.set_width(width);
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(
                                                            if row.entry.translated.is_empty() {
                                                                tr(language, "No translation yet")
                                                            } else {
                                                                &row.entry.translated
                                                            },
                                                        )
                                                        .size(22.0)
                                                        .strong()
                                                        .color(
                                                            if row.entry.translated.is_empty() {
                                                                theme::text_weak()
                                                            } else {
                                                                theme::text_strong()
                                                            },
                                                        ),
                                                    )
                                                    .wrap()
                                                    .selectable(true),
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                            if self
                                .word_edit
                                .as_ref()
                                .is_some_and(|(edit, _)| edit.id == row.id)
                            {
                                ui.add_space(16.0);
                                if let Some(update) =
                                    self.show_editor(ui, language, capabilities, ask, busy)
                                {
                                    action = Some(update);
                                }
                            } else if row.entry.translated.is_empty() {
                                ui.add_space(10.0);
                                let running = self.examples.busy(&row.entry);
                                let supported = capabilities
                                    .select(&row.entry.source_lang, &row.entry.target_lang)
                                    .is_ok();
                                ui.horizontal(|ui| {
                                    if components::primary_button_enabled(
                                        ui,
                                        tr(language, "Translate word"),
                                        !busy && !running && supported,
                                    )
                                    .on_disabled_hover_text(tr(
                                        language,
                                        "The current model does not support this language pair.",
                                    ))
                                    .clicked()
                                    {
                                        self.examples.start(
                                            row,
                                            Step::Word,
                                            capabilities,
                                            ask,
                                            ui.ctx(),
                                        );
                                    }
                                    if running {
                                        ui.spinner();
                                    }
                                });
                            } else {
                                self.show_example(ui, row, language, capabilities, ask, busy);
                            }
                        });
                        ui.add_space(14.0);
                    });
                }
            });
        self.detail = Some(detail);
        if back {
            self.back();
        }
        if let Some(action) = action {
            self.request(action, archive, ui.ctx());
        }
    }

    fn show_example(
        &mut self,
        ui: &mut egui::Ui,
        row: &Translation,
        language: UiLanguage,
        capabilities: LanguageCapabilities,
        ask: &mut crate::Inference,
        busy: bool,
    ) {
        let example = &row.example;
        if !example.sentence.is_empty() {
            ui.add_space(18.0);
            ui.weak(tr(language, "Example sentence"));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(&example.sentence)
                        .size(17.5)
                        .color(theme::text_strong()),
                )
                .wrap()
                .selectable(true),
            );
        }
        if !example.back_translation.is_empty() {
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(&example.back_translation)
                        .size(16.0)
                        .color(theme::text_normal()),
                )
                .wrap()
                .selectable(true),
            );
        }
        let running = self.examples.busy(&row.entry);
        let supported = examples::supported(&row.entry, capabilities);
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!busy && !running && supported, |ui| {
                if components::icon_button(
                    ui,
                    tr(
                        language,
                        if example.sentence.is_empty() {
                            "Generate example"
                        } else {
                            "Generate another example"
                        },
                    ),
                    xrtranslate_client_core::ui::icon!("example.svg"),
                )
                .clicked()
                {
                    self.examples
                        .start(row, Step::Sentence, capabilities, ask, ui.ctx());
                }
                if !example.sentence.is_empty()
                    && example.back_translation.is_empty()
                    && components::icon_button(
                        ui,
                        tr(language, "View example translation"),
                        xrtranslate_client_core::ui::icon!("translation.svg"),
                    )
                    .clicked()
                {
                    self.examples
                        .start(row, Step::Translation, capabilities, ask, ui.ctx());
                }
            });
            if !example.sentence.is_empty()
                && components::copy_button(ui, tr(language, "Copy example")).clicked()
            {
                let copied = if example.back_translation.is_empty() {
                    example.sentence.clone()
                } else {
                    format!("{}\n{}", example.sentence, example.back_translation)
                };
                ui.ctx().copy_text(copied);
            }
            if running {
                ui.spinner();
            }
        });
        if !supported {
            ui.add_space(8.0);
            ui.weak(tr(
                language,
                "The current model does not support this language pair.",
            ));
        }
    }

    fn show_editor(
        &mut self,
        ui: &mut egui::Ui,
        language: UiLanguage,
        capabilities: LanguageCapabilities,
        ask: &mut crate::Inference,
        busy: bool,
    ) -> Option<Action> {
        let (row, folder) = self.word_edit.as_mut()?;
        let mut action = None;
        let lang_options: Vec<(String, String)> = xrtranslate_engine::language::LANGUAGES
            .iter()
            .map(|l| (l.code().to_owned(), tr(language, l.name()).to_owned()))
            .collect();
        ui.horizontal_wrapped(|ui| {
            let src_label = SupportedLanguage::parse(&row.entry.source_lang)
                .map(|l| tr(language, l.name()).to_owned())
                .unwrap_or_else(|| row.entry.source_lang.clone());
            components::searchable_combobox_with_width(
                ui,
                ("edit_word_src_lang", row.id),
                &src_label,
                &mut row.entry.source_lang,
                &lang_options,
                Some(128.0),
            );
            if components::animated_button(ui, "↔")
                .on_hover_text(tr(language, "Swap languages"))
                .clicked()
            {
                std::mem::swap(&mut row.entry.source_lang, &mut row.entry.target_lang);
            }
            let dst_label = SupportedLanguage::parse(&row.entry.target_lang)
                .map(|l| tr(language, l.name()).to_owned())
                .unwrap_or_else(|| row.entry.target_lang.clone());
            components::searchable_combobox_with_width(
                ui,
                ("edit_word_dst_lang", row.id),
                &dst_label,
                &mut row.entry.target_lang,
                &lang_options,
                Some(128.0),
            );
        });
        ui.add_space(8.0);
        ui.weak(tr(language, "Original"));
        let response = components::text_edit_ui(
            ui,
            ("edit_word_original", row.id),
            egui::TextEdit::multiline(&mut row.entry.source)
                .desired_rows(1)
                .desired_width(f32::INFINITY),
        );
        ui_director::egui::text_response(
            ui,
            tr(language, "Original"),
            &mut row.entry.source,
            response,
        );
        ui.add_space(10.0);
        ui.weak(tr(language, "Translation"));
        let response = components::text_edit_ui(
            ui,
            ("edit_word_translation", row.id),
            egui::TextEdit::multiline(&mut row.entry.translated)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        ui_director::egui::text_response(
            ui,
            tr(language, "Translation"),
            &mut row.entry.translated,
            response,
        );
        ui.add_space(12.0);
        let valid = !row.entry.source.trim().is_empty();
        let shortcut_save = !busy
            && valid
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        let mut cancel = !busy
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        ui.horizontal_wrapped(|ui| {
            let label = self
                .folders
                .iter()
                .find(|item| item.id == *folder)
                .map(|item| item.label(language))
                .unwrap_or(tr(language, "Default wordbook"));
            components::combobox_ui_with_width(
                ui,
                "edit_word_folder",
                label,
                Some(ui.available_width().min(220.0)),
                |ui| {
                    for item in &self.folders {
                        components::selectable_value(ui, folder, item.id, item.label(language));
                    }
                },
            );
            if components::primary_button_enabled(ui, tr(language, "Save"), !busy && valid)
                .clicked()
                || shortcut_save
            {
                action = Some(Action::Update {
                    id: row.id,
                    folder: *folder,
                    entry: row.entry.clone(),
                });
            }
            let can_retranslate = !busy
                && valid
                && !self.examples.busy(&row.entry)
                && capabilities
                    .select(&row.entry.source_lang, &row.entry.target_lang)
                    .is_ok();
            if components::secondary_button_enabled(
                ui,
                tr(language, "Translate word"),
                can_retranslate,
            )
            .clicked()
            {
                let mut updated = row.entry.clone();
                updated.translated.clear();
                let updated_row = Translation {
                    id: row.id,
                    entry: updated.clone(),
                    example: row.example.clone(),
                };
                self.examples.start(&updated_row, Step::Word, capabilities, ask, ui.ctx());
                action = Some(Action::Update {
                    id: row.id,
                    folder: *folder,
                    entry: updated,
                });
            }
            cancel |=
                components::secondary_button_enabled(ui, tr(language, "Cancel"), !busy).clicked();
        });
        if cancel {
            self.word_edit = None;
        }
        action
    }
}

fn language_label(ui: &mut egui::Ui, tag: &str, language: UiLanguage) {
    let name = SupportedLanguage::parse(tag)
        .map(|value| value.name())
        .unwrap_or(tag);
    ui.label(
        egui::RichText::new(tr_dynamic(language, name))
            .size(12.0)
            .color(theme::text_weak()),
    );
}
