//! Vocabulary browsing and editing; bookmarks remain independent of plugin enablement.
mod detail;
mod examples;
mod import;
use crate::{
    archive::{
        Archive, PAGE_SIZE,
        vocabulary::{Action, DEFAULT_FOLDER, Entry, Folder, Output, Record, Reply, Translation},
    },
    i18n::{UiLanguage, tr},
    ui::{components, theme},
};
use eframe::egui;
use std::collections::BTreeSet;
use xrtranslate_client_core::services::Capabilities;

fn word_key(entry: &Entry) -> (String, String) {
    (entry.source.clone(), entry.source_lang.clone())
}

struct Detail {
    source: String,
    source_lang: String,
    rows: Vec<Translation>,
    edit_on_load: Option<i64>,
}

pub(crate) struct Page {
    folder: i64,
    folders: Vec<Folder>,
    records: Vec<Record>,
    query: String,
    offset: usize,
    more: bool,
    reload: bool,
    revision: u64,
    pending: Option<(bool, Reply)>,
    error: Option<String>,
    folder_edit: Option<(Option<i64>, String, bool)>,
    add_word: Option<import::AddDraft>,
    import: Option<import::Draft>,
    import_result: Option<(usize, usize)>,
    selecting: bool,
    selected: BTreeSet<(String, String)>,
    last_selected_index: Option<usize>,
    pending_delete_folder: Option<(i64, String)>,
    pending_remove_word: Option<Entry>,
    pending_remove_words: Vec<(String, String)>,
    detail: Option<Detail>,
    word_edit: Option<(Translation, i64)>,
    examples: examples::Requests,
}
impl Default for Page {
    fn default() -> Self {
        Self {
            folder: DEFAULT_FOLDER,
            folders: Vec::new(),
            records: Vec::new(),
            query: String::new(),
            offset: 0,
            more: false,
            reload: true,
            revision: 0,
            pending: None,
            error: None,
            folder_edit: None,
            add_word: None,
            import: None,
            import_result: None,
            selecting: false,
            selected: BTreeSet::new(),
            last_selected_index: None,
            pending_delete_folder: None,
            pending_remove_word: None,
            pending_remove_words: Vec::new(),
            detail: None,
            word_edit: None,
            examples: Default::default(),
        }
    }
}
impl Page {
    #[cfg(target_os = "android")]
    pub(crate) fn handle_back(&mut self) -> bool {
        if self.pending_delete_folder.is_some()
            || self.pending_remove_word.is_some()
            || !self.pending_remove_words.is_empty()
        {
            self.pending_delete_folder = None;
            self.pending_remove_word = None;
            self.pending_remove_words.clear();
            return true;
        }
        if self.word_edit.is_some() || self.folder_edit.is_some() || self.add_word.is_some() {
            if self.pending.is_none() {
                self.word_edit = None;
                self.folder_edit = None;
                self.add_word = None;
            }
            return true;
        }
        if self.import.is_some() {
            if self.pending.is_none() {
                self.import = None;
            }
            return true;
        }
        if self.selecting {
            self.clear_selection();
            return true;
        }
        if self.detail.is_some() {
            self.back();
            return true;
        }
        false
    }

    fn clear_selection(&mut self) {
        self.selecting = false;
        self.selected.clear();
        self.last_selected_index = None;
    }

    pub fn hint(&self) -> &'static str {
        if let Some(detail) = &self.detail {
            if detail.rows.iter().any(|row| self.examples.busy(&row.entry)) {
                "Working on your example. Just a moment!"
            } else {
                "Explore this word in other languages, or try an example and a back-translation."
            }
        } else if self.records.is_empty()
            && self.query.trim().is_empty()
            && self.pending.is_none()
            && !self.reload
            && self.error.is_none()
        {
            "Tap the star in quick translation to start your wordbook."
        } else {
            "Keep your favorite words together in wordbooks."
        }
    }

    pub fn poll_examples(
        &mut self,
        archive: &Archive,
        ask: &mut crate::Inference,
        notifications: &crate::ui::notifications::Notifications,
        language: UiLanguage,
        ctx: &egui::Context,
    ) {
        self.examples
            .poll(archive, ask, notifications, language, ctx);
    }
    fn request(&mut self, action: Action, archive: &Archive, ctx: &egui::Context) {
        self.error = None;
        self.pending = Some((action.mutates(), archive.vocabulary(action, ctx)));
    }
    fn poll(&mut self, archive: &Archive, language: UiLanguage, ctx: &egui::Context) {
        if archive.vocabulary_revision() != self.revision {
            self.revision = archive.vocabulary_revision();
            self.reload = true;
        }
        if let Some((mutation, result)) = self
            .pending
            .as_ref()
            .and_then(|(mutation, reply)| reply.try_recv().ok().map(|result| (*mutation, result)))
        {
            self.pending = None;
            match result {
                Ok(Output::Page {
                    folders,
                    mut records,
                }) if !self.reload && self.detail.is_none() => {
                    self.more = records.len() > PAGE_SIZE;
                    records.truncate(PAGE_SIZE);
                    self.records = records;
                    self.folders = folders;
                    if !self.folders.iter().any(|folder| folder.id == self.folder) {
                        self.folder = DEFAULT_FOLDER;
                        self.offset = 0;
                        self.clear_selection();
                        self.reload = true;
                    } else if self.records.is_empty() && self.offset > 0 {
                        self.offset = self.offset.saturating_sub(PAGE_SIZE);
                        self.reload = true;
                    } else if self.records.is_empty() && self.query.trim().is_empty() {
                        self.clear_selection();
                    }
                }
                Ok(Output::Detail(rows)) if !self.reload => {
                    if rows.is_empty() {
                        self.back();
                    } else if let Some(detail) = &mut self.detail {
                        if let Some(id) = detail.edit_on_load.take() {
                            self.word_edit = rows
                                .iter()
                                .find(|row| row.id == id)
                                .cloned()
                                .map(|row| (row, self.folder));
                        }
                        detail.rows = rows;
                    }
                }
                Ok(Output::CreatedFolder(id)) => {
                    self.import_result = None;
                    self.query.clear();
                    self.folder = id;
                    self.offset = 0;
                    self.folder_edit = None;
                    self.back();
                }
                Ok(Output::Imported { added, skipped }) => {
                    self.import = None;
                    self.import_result = Some((added, skipped));
                    self.query.clear();
                    self.offset = 0;
                    self.reload = true;
                }
                Ok(Output::Exported(entries)) => {
                    let folder_name = self
                        .folders
                        .iter()
                        .find(|f| f.id == self.folder)
                        .map(|f| f.label(language))
                        .unwrap_or("vocabulary");
                    let mut tsv = String::new();
                    for entry in entries {
                        tsv.push_str(&entry.source);
                        if !entry.translated.is_empty() {
                            tsv.push('\t');
                            tsv.push_str(&entry.translated);
                        }
                        tsv.push('\n');
                    }
                    if let Err(error) = xrtranslate_client_core::export::save(
                        folder_name,
                        xrtranslate_client_core::export::Format::Tsv,
                        tsv,
                    ) {
                        self.error = Some(error);
                    }
                }
                Ok(Output::Updated { folder, entry }) => {
                    self.folder = folder;
                    if let Some(detail) = &mut self.detail {
                        detail.source = entry.source;
                        detail.source_lang = entry.source_lang;
                    }
                    self.word_edit = None;
                    self.reload = true;
                }
                Ok(_) if mutation => {
                    if self.add_word.is_some() {
                        self.add_word = None;
                        self.offset = 0;
                    }
                    self.folder_edit = None;
                    self.word_edit = None;
                    self.reload = true;
                }
                Err(error) => {
                    self.error = Some(error);
                    self.reload = false;
                }
                _ => {}
            }
        }
        if self.reload && self.pending.is_none() {
            self.reload = false;
            let action = if let Some(detail) = &self.detail {
                Action::Detail {
                    folder: self.folder,
                    source: detail.source.clone(),
                    source_lang: detail.source_lang.clone(),
                }
            } else {
                Action::Page {
                    folder: self.folder,
                    query: self.query.clone(),
                    offset: self.offset,
                }
            };
            self.request(action, archive, ctx);
        }
    }
    fn back(&mut self) {
        self.detail = None;
        self.word_edit = None;
        self.reload = true;
    }
    fn open(&mut self, entry: &Entry, edit: Option<i64>) {
        self.detail = Some(Detail {
            source: entry.source.clone(),
            source_lang: entry.source_lang.clone(),
            rows: Vec::new(),
            edit_on_load: edit,
        });
        self.word_edit = None;
        self.reload = true;
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        archive: &Archive,
        cap: &Capabilities,
        ask: &mut crate::Inference,
    ) {
        let language = cap.language;
        self.poll(archive, language, ui.ctx());
        let modal_open = self.import.is_some()
            || self.add_word.is_some()
            || self.pending_delete_folder.is_some()
            || self.pending_remove_word.is_some()
            || !self.pending_remove_words.is_empty();
        let width = ui
            .available_width()
            .min(if self.detail.is_some() { 860.0 } else { 980.0 });
        let inset = ((ui.available_width() - width) * 0.5).max(0.0);
        ui.add_enabled_ui(!modal_open, |ui| {
            ui.horizontal_top(|ui| {
                ui.add_space(inset);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    if self.detail.is_some() {
                        self.show_detail(ui, archive, language, cap.languages.for_text(), ask);
                    } else {
                        self.show_list(ui, archive, cap);
                    }
                    if let Some(error) = &self.error {
                        ui.add_space(12.0);
                        components::validation_notice(ui, language, error);
                    }
                });
            });
        });
        self.show_add_word(ui.ctx(), archive, language);
        self.show_import(ui.ctx(), archive, language);
        self.show_confirmations(ui.ctx(), archive, language);
        if self.reload {
            ui.ctx().request_repaint();
        }
    }
    fn show_list(&mut self, ui: &mut egui::Ui, archive: &Archive, cap: &Capabilities) {
        let language = cap.language;
        let busy = self.pending.is_some();
        let mut action = None;
        let current_folder = self.folders.iter().find(|folder| folder.id == self.folder);
        let folder_count = current_folder.map(|f| f.count).unwrap_or(self.records.len());
        let selected_label = current_folder
            .map(|folder| format!("{} ({})", folder.label(language), folder.count))
            .unwrap_or_else(|| tr(language, "Default wordbook").to_owned());
        components::page_header(ui, tr(language, "Vocabulary"), |ui| {
            if busy {
                ui.spinner();
            }
        });
        ui.horizontal_wrapped(|ui| {
            let old = self.folder;
            components::combobox_ui_with_width(
                ui,
                "vocabulary_folder",
                selected_label,
                Some(ui.available_width().min(220.0)),
                |ui| {
                    for folder in &self.folders {
                        components::selectable_value(
                            ui,
                            &mut self.folder,
                            folder.id,
                            format!("{} ({})", folder.label(language), folder.count),
                        );
                    }
                },
            );
            if self.folder != old {
                self.import_result = None;
                self.offset = 0;
                self.records.clear();
                self.folder_edit = None;
                self.clear_selection();
                self.reload = true;
            }
            ui.add_enabled_ui(!busy, |ui| {
                if components::add_button(ui, tr(language, "New wordbook")).clicked() {
                    self.folder_edit = Some((None, String::new(), false));
                }
                if components::primary_button(ui, tr(language, "Add word")).clicked() {
                    self.folder_edit = None;
                    self.import_result = None;
                    self.error = None;
                    self.add_word = Some(import::AddDraft::new(self.folder, cap));
                }
                if components::secondary_button(ui, tr(language, "Import words")).clicked() {
                    self.folder_edit = None;
                    self.import_result = None;
                    self.error = None;
                    self.import = Some(import::Draft::new(self.folder, cap));
                }
                if !self.records.is_empty() || self.selecting {
                    let select_label = tr(
                        language,
                        if self.selecting {
                            "Done"
                        } else {
                            "Batch select"
                        },
                    );
                    if components::secondary_button(ui, select_label).clicked() {
                        if self.selecting {
                            self.clear_selection();
                        } else {
                            self.selecting = true;
                            self.last_selected_index = None;
                        }
                    }
                }
                let more = more_button(ui, language);
                egui::Popup::menu(&more).show(|ui| {
                    if components::button(ui, tr(language, "Rename wordbook")).clicked() {
                        self.folder_edit = Some((
                            Some(self.folder),
                            self.folders
                                .iter()
                                .find(|f| f.id == self.folder)
                                .map(|f| f.label(language).to_owned())
                                .unwrap_or_default(),
                            false,
                        ));
                        ui.close();
                    }
                    if folder_count > 0
                        && components::button(ui, tr(language, "Export wordbook")).clicked()
                    {
                        action = Some(Action::Export {
                            folder: self.folder,
                        });
                        ui.close();
                    }
                    if self.folder != DEFAULT_FOLDER
                        && components::button(ui, tr(language, "Delete wordbook"))
                            .on_hover_text(tr(language, "Words will move to the default wordbook."))
                            .clicked()
                    {
                        let name = self
                            .folders
                            .iter()
                            .find(|f| f.id == self.folder)
                            .map(|f| f.label(language).to_owned())
                            .unwrap_or_default();
                        self.pending_delete_folder = Some((self.folder, name));
                        ui.close();
                    }
                });
            });
        });
        if let Some((added, skipped)) = self.import_result {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.weak(format!(
                    "{} {added} · {} {skipped}",
                    tr(language, "Added"),
                    tr(language, "Duplicates skipped")
                ));
                if components::icon_button(
                    ui,
                    tr(language, "Close"),
                    xrtranslate_client_core::ui::icon!("x.svg"),
                )
                .clicked()
                {
                    self.import_result = None;
                }
            });
        }
        if let Some((id, name, focused)) = &mut self.folder_edit {
            let mut cancel = false;
            let mut submit_enter = false;
            ui.add_space(8.0);
            let duplicate = !name.trim().is_empty()
                && self.folders.iter().any(|folder| {
                    Some(folder.id) != *id
                        && folder.label(language).to_lowercase() == name.trim().to_lowercase()
                });
            let can_save = !busy && !name.trim().is_empty() && !duplicate;
            ui.horizontal_wrapped(|ui| {
                let response = components::text_edit_ui(
                    ui,
                    "vocabulary_folder_name_edit",
                    egui::TextEdit::singleline(name)
                        .hint_text(tr(language, "Wordbook name"))
                        .margin(egui::vec2(8.0, 6.0))
                        .desired_width(ui.available_width().min(280.0)),
                );
                if !*focused {
                    response.request_focus();
                    *focused = true;
                }
                ui_director::egui::text_response(ui, tr(language, "Wordbook name"), name, response);
                if can_save
                    && ui.input_mut(|input| {
                        input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                    })
                {
                    submit_enter = true;
                }
                if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
                {
                    cancel = true;
                }
                if components::primary_button_enabled(ui, tr(language, "Save"), can_save).clicked()
                    || submit_enter
                {
                    action = Some(match *id {
                        Some(id) => Action::RenameFolder {
                            id,
                            name: name.trim().to_owned(),
                        },
                        None => Action::CreateFolder(name.trim().to_owned()),
                    });
                }
                cancel |= components::secondary_button(ui, tr(language, "Cancel")).clicked();
            });
            if duplicate {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    tr(language, "Wordbook already exists."),
                );
            }
            if cancel {
                self.folder_edit = None;
            }
        }
        ui.add_space(12.0);
        let search_hint = tr(language, "Search words or translations in this wordbook");
        if components::labeled_search_bar(
            ui,
            &mut self.query,
            search_hint,
            search_hint,
            tr(language, "Clear search"),
        ) {
            self.offset = 0;
            self.last_selected_index = None;
            self.reload = true;
        }
        let keyboard_free = !busy
            && self.folder_edit.is_none()
            && !ui.ctx().text_edit_focused()
            && !egui::Popup::is_any_open(ui.ctx());
        if keyboard_free && self.selecting {
            if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.clear_selection();
            } else if !self.records.is_empty()
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::A))
            {
                for record in &self.records {
                    self.selected.insert(word_key(&record.entry));
                }
            } else if !self.selected.is_empty()
                && ui.input_mut(|input| {
                    input.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                        || input.consume_key(egui::Modifiers::NONE, egui::Key::Backspace)
                })
            {
                self.pending_remove_words = self.selected.iter().cloned().collect();
            }
        }
        if self.selecting {
            ui.add_space(10.0);
            self.show_batch_bar(ui, language, busy);
        }
        ui.add_space(12.0);
        let mut open = None;
        let mut toggle_index = None;
        egui::ScrollArea::vertical()
            .id_salt("vocabulary_words")
            .max_height((ui.available_height() - 42.0).max(120.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.records.is_empty() && !busy {
                    components::card(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.weak(tr(
                            language,
                            if self.query.trim().is_empty() {
                                "No saved words in this wordbook."
                            } else {
                                "No matching words in this wordbook."
                            },
                        ));
                    });
                }
                for (index, record) in self.records.iter().enumerate() {
                    let key = word_key(&record.entry);
                    let is_selected = self.selected.contains(&key);
                    let border = if is_selected {
                        theme::primary()
                    } else {
                        theme::border().gamma_multiply(0.55)
                    };
                    ui.push_id(record.id, |ui| {
                        components::card_with_border(ui, border, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                if self.selecting {
                                    let mut checked = is_selected;
                                    if components::checkbox_labeled(
                                        ui,
                                        &mut checked,
                                        "",
                                        &record.entry.source,
                                    )
                                    .changed()
                                    {
                                        toggle_index = Some((
                                            index,
                                            checked,
                                            ui.input(|i| i.modifiers.shift),
                                        ));
                                    }
                                    ui.add_space(4.0);
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if !self.selecting {
                                            ui.add_enabled_ui(!busy, |ui| {
                                                if components::delete_button(
                                                    ui,
                                                    tr(
                                                        language,
                                                        "Remove word and all its translations",
                                                    ),
                                                )
                                                .clicked()
                                                {
                                                    self.pending_remove_word =
                                                        Some(record.entry.clone());
                                                }
                                                if components::edit_button(
                                                    ui,
                                                    tr(language, "Edit translation"),
                                                )
                                                .clicked()
                                                {
                                                    open = Some((
                                                        record.entry.clone(),
                                                        Some(record.id),
                                                    ));
                                                }
                                            });
                                            if !record.entry.translated.is_empty()
                                                && components::copy_button(
                                                    ui,
                                                    tr(language, "Copy translation"),
                                                )
                                                .clicked()
                                            {
                                                ui.ctx().copy_text(record.entry.translated.clone());
                                            }
                                        }
                                        let text_width = ui.available_width().max(40.0);
                                        ui.with_layout(
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.set_width(text_width);
                                                let words = ui.scope(|ui| {
                                                    let route = if record.languages > 1 {
                                                        format!(
                                                            "{} → {} (+{})",
                                                            crate::language_label(
                                                                language,
                                                                &record.entry.source_lang,
                                                            ),
                                                            crate::language_label(
                                                                language,
                                                                &record.entry.target_lang,
                                                            ),
                                                            record.languages - 1
                                                        )
                                                    } else {
                                                        format!(
                                                            "{} → {}",
                                                            crate::language_label(
                                                                language,
                                                                &record.entry.source_lang,
                                                            ),
                                                            crate::language_label(
                                                                language,
                                                                &record.entry.target_lang,
                                                            ),
                                                        )
                                                    };
                                                    ui.label(
                                                        egui::RichText::new(route)
                                                            .size(11.5)
                                                            .color(theme::text_weak()),
                                                    );
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(
                                                                &record.entry.source,
                                                            )
                                                            .size(18.0)
                                                            .strong()
                                                            .color(theme::text_strong()),
                                                        )
                                                        .wrap(),
                                                    );
                                                    let preview =
                                                        if record.entry.translated.is_empty() {
                                                            tr(language, "No translation yet")
                                                                .to_owned()
                                                        } else {
                                                            record.entry.translated.clone()
                                                        };
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(preview)
                                                                .size(14.0)
                                                                .color(
                                                                    if record
                                                                        .entry
                                                                        .translated
                                                                        .is_empty()
                                                                    {
                                                                        theme::text_weak()
                                                                    } else {
                                                                        theme::text_normal()
                                                                    },
                                                                ),
                                                        )
                                                        .wrap(),
                                                    );
                                                });
                                                let response = ui
                                                    .interact(
                                                        words.response.rect,
                                                        ui.make_persistent_id("open_word"),
                                                        egui::Sense::click(),
                                                    )
                                                    .on_hover_cursor(
                                                        egui::CursorIcon::PointingHand,
                                                    );
                                                if ui_director::egui::button_response(
                                                    ui,
                                                    response.id,
                                                    &record.entry.source,
                                                    true,
                                                    response,
                                                )
                                                .clicked()
                                                {
                                                    let shift = ui.input(|i| i.modifiers.shift);
                                                    if self.selecting || shift {
                                                        self.selecting = true;
                                                        toggle_index =
                                                            Some((index, !is_selected, shift));
                                                    } else {
                                                        open = Some((record.entry.clone(), None));
                                                    }
                                                }
                                            },
                                        );
                                    },
                                );
                            });
                        });
                        ui.add_space(8.0);
                    });
                }
            });
        if let Some((index, select, shift)) = toggle_index {
            self.apply_selection_toggle(index, select, shift);
        }
        if let Some((entry, edit)) = open {
            self.clear_selection();
            self.open(&entry, edit);
        }
        if self.offset > 0 || self.more {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled_ui(!busy && self.offset > 0, |ui| {
                        components::back_button(ui, tr(language, "Previous"))
                    })
                    .inner
                    .clicked()
                {
                    self.offset = self.offset.saturating_sub(PAGE_SIZE);
                    self.last_selected_index = None;
                    self.reload = true;
                }
                ui.label((self.offset / PAGE_SIZE + 1).to_string());
                if ui
                    .add_enabled_ui(!busy && self.more, |ui| {
                        components::next_button(ui, tr(language, "Next"))
                    })
                    .inner
                    .clicked()
                {
                    self.offset += PAGE_SIZE;
                    self.last_selected_index = None;
                    self.reload = true;
                }
            });
        }
        if let Some(action) = action {
            self.request(action, archive, ui.ctx());
        }
    }

    fn apply_selection_toggle(&mut self, index: usize, select: bool, shift: bool) {
        let range = match (shift, self.last_selected_index) {
            (true, Some(anchor)) if anchor < self.records.len() => {
                anchor.min(index)..=anchor.max(index)
            }
            _ => index..=index,
        };
        for idx in range {
            if let Some(record) = self.records.get(idx) {
                let key = word_key(&record.entry);
                if select {
                    self.selected.insert(key);
                } else {
                    self.selected.remove(&key);
                }
            }
        }
        self.last_selected_index = Some(index);
    }

    fn show_batch_bar(&mut self, ui: &mut egui::Ui, language: UiLanguage, busy: bool) {
        let all_visible_selected = !self.records.is_empty()
            && self
                .records
                .iter()
                .all(|record| self.selected.contains(&word_key(&record.entry)));
        let count = self.selected.len();
        egui::Frame::new()
            .fill(theme::surface_control())
            .stroke(egui::Stroke::new(1.0, theme::border().gamma_multiply(0.6)))
            .corner_radius(theme::container_radius(10))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let mut master = all_visible_selected;
                    if components::checkbox(
                        ui,
                        &mut master,
                        tr(language, "Select all"),
                    )
                    .changed()
                    {
                        for record in &self.records {
                            let key = word_key(&record.entry);
                            if master {
                                self.selected.insert(key);
                            } else {
                                self.selected.remove(&key);
                            }
                        }
                        self.last_selected_index = None;
                    }
                    ui.weak(format!("{count} {}", tr(language, "selected")));
                    if count > 0
                        && components::secondary_button_enabled(
                            ui,
                            tr(language, "Clear selection"),
                            !busy,
                        )
                        .clicked()
                    {
                        self.selected.clear();
                        self.last_selected_index = None;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let delete_label = if count > 0 {
                            format!("{} ({count})", tr(language, "Delete selected"))
                        } else {
                            tr(language, "Delete selected").to_owned()
                        };
                        if ui
                            .add_enabled_ui(!busy && count > 0, |ui| {
                                components::danger_button(ui, &delete_label)
                            })
                            .inner
                            .clicked()
                        {
                            self.pending_remove_words = self.selected.iter().cloned().collect();
                        }
                    });
                });
            });
    }

    fn show_confirmations(&mut self, ctx: &egui::Context, archive: &Archive, language: UiLanguage) {
        if let Some((folder_id, name)) = self.pending_delete_folder.clone() {
            let body = if name.is_empty() {
                tr(language, "Words will move to the default wordbook.").to_owned()
            } else {
                format!(
                    "{name}\n\n{}",
                    tr(language, "Words will move to the default wordbook.")
                )
            };
            match crate::ui::modal::confirm(
                ctx,
                egui::Id::unique("vocabulary_delete_folder"),
                language,
                tr(language, "Delete wordbook?"),
                &body,
                tr(language, "Delete wordbook"),
                self.pending.is_none(),
            ) {
                Some(true) => {
                    self.pending_delete_folder = None;
                    self.request(Action::DeleteFolder(folder_id), archive, ctx);
                }
                Some(false) => self.pending_delete_folder = None,
                None => {}
            }
        }
        if let Some(entry) = self.pending_remove_word.clone() {
            let body = format!(
                "{}\n\n{}",
                entry.source,
                tr(
                    language,
                    "Removes this word, all its translations in this wordbook, and saved examples."
                )
            );
            match crate::ui::modal::confirm(
                ctx,
                egui::Id::unique("vocabulary_remove_word"),
                language,
                tr(language, "Remove saved word?"),
                &body,
                tr(language, "Delete"),
                self.pending.is_none(),
            ) {
                Some(true) => {
                    self.pending_remove_word = None;
                    self.request(
                        Action::RemoveWord {
                            folder: self.folder,
                            source: entry.source,
                            source_lang: entry.source_lang,
                        },
                        archive,
                        ctx,
                    );
                }
                Some(false) => self.pending_remove_word = None,
                None => {}
            }
        }
        if !self.pending_remove_words.is_empty() {
            let words = self.pending_remove_words.clone();
            let preview: Vec<_> = words
                .iter()
                .take(5)
                .map(|(source, _)| source.as_str())
                .collect();
            let preview_line = if words.len() > 5 {
                format!("{} … (+{})", preview.join(" · "), words.len() - 5)
            } else {
                preview.join(" · ")
            };
            let body = format!(
                "{preview_line}\n\n{}",
                tr(
                    language,
                    "Removes the selected words, all their translations in this wordbook, and saved examples."
                )
            );
            let title = format!("{} ({})", tr(language, "Remove selected words?"), words.len());
            match crate::ui::modal::confirm(
                ctx,
                egui::Id::unique("vocabulary_remove_words_batch"),
                language,
                &title,
                &body,
                tr(language, "Delete selected"),
                self.pending.is_none(),
            ) {
                Some(true) => {
                    self.pending_remove_words.clear();
                    for key in &words {
                        self.selected.remove(key);
                    }
                    self.last_selected_index = None;
                    if self.selected.is_empty() {
                        self.selecting = false;
                    }
                    self.request(
                        Action::RemoveWords {
                            folder: self.folder,
                            words,
                        },
                        archive,
                        ctx,
                    );
                }
                Some(false) => self.pending_remove_words.clear(),
                None => {}
            }
        }
    }
}

fn more_button(ui: &mut egui::Ui, language: UiLanguage) -> egui::Response {
    components::icon_button(
        ui,
        tr(language, "More actions"),
        xrtranslate_client_core::ui::icon!("more.svg"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(id: i64, source: &str) -> Record {
        Record {
            id,
            entry: Entry {
                source: source.into(),
                translated: format!("{source}-zh"),
                source_lang: "en".into(),
                target_lang: "zh".into(),
            },
            languages: 1,
        }
    }

    #[test]
    fn shift_selection_covers_contiguous_range_and_clears_cleanly() {
        let mut page = Page::default();
        page.records = vec![
            sample_record(1, "alpha"),
            sample_record(2, "beta"),
            sample_record(3, "gamma"),
            sample_record(4, "delta"),
        ];
        page.selecting = true;
        page.apply_selection_toggle(1, true, false);
        page.apply_selection_toggle(3, true, true);
        assert_eq!(page.selected.len(), 3);
        assert!(!page.selected.contains(&("alpha".into(), "en".into())));
        assert!(page.selected.contains(&("beta".into(), "en".into())));
        assert!(page.selected.contains(&("gamma".into(), "en".into())));
        assert!(page.selected.contains(&("delta".into(), "en".into())));

        page.apply_selection_toggle(2, false, true);
        assert_eq!(page.selected.len(), 1);
        assert!(page.selected.contains(&("beta".into(), "en".into())));

        page.clear_selection();
        assert!(!page.selecting);
        assert!(page.selected.is_empty());
    }
}
