use super::{Action, Archive, Capabilities, Page, UiLanguage, components, egui, tr};
use xrtranslate_client_core::{bookmarks::import_rows, file_dialog::FileDialog};
use xrtranslate_engine::language::{LANGUAGES, SupportedLanguage};

pub(super) struct AddDraft {
    pub folder: i64,
    pub source: String,
    pub translated: String,
    pub languages: [SupportedLanguage; 2],
    pub focused: bool,
}

impl AddDraft {
    pub(super) fn new(folder: i64, cap: &Capabilities) -> Self {
        let [source, target] = default_languages(&cap.source_language, &cap.target_language);
        Self {
            folder,
            source: String::new(),
            translated: String::new(),
            languages: [source, target],
            focused: false,
        }
    }
}

fn default_languages(source_language: &str, target_language: &str) -> [SupportedLanguage; 2] {
    let en = SupportedLanguage::parse("en").unwrap();
    let zh = SupportedLanguage::parse("zh").unwrap();
    let target = target_language
        .split(',')
        .find_map(SupportedLanguage::parse)
        .unwrap_or(en);
    let source = SupportedLanguage::parse(source_language)
        .filter(|lang| lang.base_code() != target.base_code())
        .unwrap_or(if target == en { zh } else { en });
    [source, target]
}

pub(super) struct Draft {
    folder: i64,
    text: String,
    languages: [SupportedLanguage; 2],
    count: usize,
    invalid_line: Option<usize>,
}

impl Draft {
    pub(super) fn new(folder: i64, cap: &Capabilities) -> Self {
        Self {
            folder,
            text: String::new(),
            languages: default_languages(&cap.source_language, &cap.target_language),
            count: 0,
            invalid_line: None,
        }
    }
    fn preview(&mut self) {
        self.count = 0;
        self.invalid_line = None;
        for row in import_rows(&self.text) {
            match row {
                Ok(_) => self.count += 1,
                Err(line) => {
                    self.invalid_line = Some(line);
                    break;
                }
            }
        }
    }
}

impl Page {
    pub(super) fn show_import(
        &mut self,
        ctx: &egui::Context,
        archive: &Archive,
        language: UiLanguage,
    ) {
        let Some(mut draft) = self.import.take() else {
            return;
        };
        let busy = self.pending.is_some();
        let mut submit = false;
        let mut cancel = false;
        let ready = std::cell::Cell::new(false);
        let close = crate::ui::modal::dialog_with_width(
            ctx,
            egui::Id::unique("wordbook_import"),
            language,
            tr(language, "Import words"),
            440.0,
            |ui| {
                let mut file_loaded = false;
                ui.add_enabled_ui(!busy, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if self.folders.len() > 1 {
                            wordbook_picker(
                                ui,
                                "wordbook_import_folder",
                                &mut draft.folder,
                                &self.folders,
                                language,
                            );
                        }
                        let pick =
                            components::secondary_button(ui, tr(language, "Open TXT or TSV…"))
                                .clicked();
                        if let Some(path) = FileDialog::new()
                            .add_filter("TXT / TSV", &["txt", "tsv"])
                            .pick_file(ctx, "wordbook_import_file", pick)
                        {
                            match std::fs::read_to_string(path) {
                                Ok(text) => {
                                    draft.text = text;
                                    file_loaded = true;
                                }
                                Err(error) => self.error = Some(error.to_string()),
                            }
                        }
                    });
                    ui.add_space(6.0);
                    language_pair_picker(ui, "wordbook_import_lang", &mut draft.languages, language);
                    let response = components::text_edit_ui(
                        ui,
                        "wordbook_import_text",
                        egui::TextEdit::multiline(&mut draft.text)
                            .desired_rows(7)
                            .desired_width(ui.available_width())
                            .hint_text(tr(language, "Word [Tab] Translation")),
                    );
                    let changed = ui_director::egui::text_response(
                        ui,
                        tr(language, "Import words"),
                        &mut draft.text,
                        response,
                    )
                    .changed()
                        || file_loaded;
                    if changed {
                        draft.preview();
                    }
                    if let Some(line) = draft.invalid_line {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            format!("{} {line}", tr(language, "Check line")),
                        );
                    } else if draft.count > 0 {
                        ui.add_space(4.0);
                        ui.weak(format!("+{} {}", draft.count, tr(language, "terms")));
                    }
                    if let Some(error) = &self.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    ready.set(draft.invalid_line.is_none() && draft.count > 0);
                });
            },
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    submit = components::primary_button_enabled(
                        ui,
                        tr(language, "Import words"),
                        !busy && ready.get(),
                    )
                    .clicked();
                    cancel =
                        components::secondary_button_enabled(ui, tr(language, "Cancel"), !busy)
                            .clicked();
                });
            },
        );
        let close = close || cancel;
        if submit {
            self.folder = draft.folder;
            self.request(
                Action::Import {
                    folder: draft.folder,
                    source_lang: draft.languages[0].code().into(),
                    target_lang: draft.languages[1].code().into(),
                    text: draft.text.clone(),
                },
                archive,
                ctx,
            );
        }
        if !close || self.pending.is_some() {
            self.import = Some(draft);
        }
    }

    pub(super) fn show_add_word(
        &mut self,
        ctx: &egui::Context,
        archive: &Archive,
        language: UiLanguage,
    ) {
        let Some(mut draft) = self.add_word.take() else {
            return;
        };
        let busy = self.pending.is_some();
        let submit = std::cell::Cell::new(false);
        let mut cancel = false;
        let ready = std::cell::Cell::new(false);
        let close = crate::ui::modal::dialog_with_width(
            ctx,
            egui::Id::unique("wordbook_add_word"),
            language,
            tr(language, "Add word"),
            420.0,
            |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if self.folders.len() > 1 {
                        wordbook_picker(
                            ui,
                            "wordbook_add_folder",
                            &mut draft.folder,
                            &self.folders,
                            language,
                        );
                        ui.add_space(6.0);
                    }
                    language_pair_picker(ui, "wordbook_add_lang", &mut draft.languages, language);
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(tr(language, "Word or short phrase"))
                            .size(12.5)
                            .color(crate::ui::theme::text_normal()),
                    );
                    let source_resp =
                        components::input_field(ui, &mut draft.source, tr(language, "Word or short phrase"));
                    if !draft.focused {
                        source_resp.request_focus();
                        draft.focused = true;
                    }
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(tr(language, "Optional translation"))
                            .size(12.5)
                            .color(crate::ui::theme::text_normal()),
                    );
                    components::text_edit_ui(
                        ui,
                        "wordbook_add_translation",
                        egui::TextEdit::multiline(&mut draft.translated)
                            .desired_rows(2)
                            .desired_width(ui.available_width())
                            .hint_text(tr(language, "Optional translation")),
                    );
                    let trimmed = draft.source.trim();
                    let valid = xrtranslate_client_core::bookmarks::can_save(trimmed);
                    if !trimmed.is_empty() && !valid {
                        ui.add_space(4.0);
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            tr(language, "Vocabulary is available for words and short phrases."),
                        );
                    }
                    if let Some(error) = &self.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    ready.set(valid);
                    let source_submit = source_resp.has_focus() || source_resp.lost_focus();
                    if valid
                        && !egui::Popup::is_any_open(ui.ctx())
                        && ui.input_mut(|input| {
                            (source_submit
                                && input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                                || input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)
                        })
                    {
                        submit.set(true);
                    }
                });
            },
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if components::primary_button_enabled(
                        ui,
                        tr(language, "Save"),
                        !busy && ready.get(),
                    )
                    .clicked()
                    {
                        submit.set(true);
                    }
                    cancel =
                        components::secondary_button_enabled(ui, tr(language, "Cancel"), !busy)
                            .clicked();
                });
            },
        );
        let close = close || cancel;
        if submit.get() {
            self.folder = draft.folder;
            let entry = crate::archive::vocabulary::Entry {
                source: draft.source.trim().to_owned(),
                translated: draft.translated.trim().to_owned(),
                source_lang: draft.languages[0].code().to_owned(),
                target_lang: draft.languages[1].code().to_owned(),
            };
            self.request(
                Action::Add {
                    folder: draft.folder,
                    entry,
                },
                archive,
                ctx,
            );
        }
        if !close || self.pending.is_some() {
            self.add_word = Some(draft);
        }
    }
}

fn wordbook_picker(
    ui: &mut egui::Ui,
    id: &'static str,
    selected: &mut i64,
    folders: &[crate::archive::vocabulary::Folder],
    language: UiLanguage,
) {
    let label = folders
        .iter()
        .find(|f| f.id == *selected)
        .map(|f| f.label(language))
        .unwrap_or_else(|| tr(language, "Default wordbook"));
    components::combobox_ui(ui, id, label, |ui| {
        for folder in folders {
            components::selectable_value(ui, selected, folder.id, folder.label(language));
        }
    });
}

fn language_pair_picker(
    ui: &mut egui::Ui,
    id_prefix: &'static str,
    languages: &mut [SupportedLanguage; 2],
    ui_language: UiLanguage,
) {
    ui.horizontal_wrapped(|ui| {
        for index in 0..2 {
            if index == 1
                && ui
                    .push_id((id_prefix, "swap"), |ui| {
                        components::swap_capsule_button(ui, true).clicked()
                    })
                    .inner
            {
                languages.swap(0, 1);
            }
            let name = crate::language_label(ui_language, languages[index].code());
            components::combobox_ui(ui, (id_prefix, index), name, |ui| {
                for &lang in LANGUAGES {
                    if lang.base_code() != languages[1 - index].base_code() {
                        components::selectable_value(
                            ui,
                            &mut languages[index],
                            lang,
                            crate::language_label(ui_language, lang.code()),
                        );
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_draft_picks_distinct_source_and_target_languages_from_host_capabilities() {
        let [source, target] = default_languages("auto", "zh");
        assert_eq!(source.code(), "en");
        assert_eq!(target.code(), "zh");

        let [source, target] = default_languages("ja", "zh,en");
        assert_eq!(source.code(), "ja");
        assert_eq!(target.code(), "zh");

        let [source, target] = default_languages("en", "en");
        assert_eq!(source.code(), "zh");
        assert_eq!(target.code(), "en");
    }

    #[test]
    fn show_add_word_handles_text_input_and_enter_without_deadlock() {
        let ctx = egui::Context::default();
        xrtranslate_client_core::ui::configure_surface(
            &ctx,
            &serde_json::json!({"theme": "light"}),
        );
        let archive = Archive::for_test();
        let mut page = Page::default();
        page.add_word = Some(AddDraft {
            folder: 0,
            source: String::new(),
            translated: String::new(),
            languages: default_languages("en", "zh"),
            focused: false,
        });

        let run_frame = |page: &mut Page, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                page.show_add_word(root.ctx(), &archive, UiLanguage::English);
            });
            out.textures_delta.clear();
        };

        // Frame 1: opens modal and focuses the word input field.
        run_frame(&mut page, Vec::new());
        assert!(page.add_word.is_some());
        assert!(page.pending.is_none());

        // Frame 2: typing text makes `valid == true` and exercises `ui.input_mut(...)`.
        run_frame(&mut page, vec![egui::Event::Text("serendipity".into())]);
        assert_eq!(
            page.add_word.as_ref().map(|d| d.source.as_str()),
            Some("serendipity")
        );
        assert!(page.pending.is_none());

        // Frame 3: pressing Enter in the singleline word field submits `Action::Add`.
        run_frame(
            &mut page,
            vec![
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(page.pending.is_some());
    }
}
