//! One draft owns a term, its domain and incoming rules until the user saves.
use super::*;

#[derive(Clone, Default)]
pub(super) struct TermForm {
    pub incoming_edges: Vec<GraphEdge>,
    pub new_domain: Option<GraphDomain>,
    pub languages: Option<[usize; 2]>,
    manual_languages: [bool; 2],
    extra_languages: Vec<usize>,
    pub focus_input: bool,
    domain_search: String,
    duplicate_query: Option<(String, Vec<String>, usize)>,
    duplicates: Vec<usize>,
    pub aliases: aliases::Draft,
}

/// Lightweight script-based language inference so users can just type without
/// manually picking a language dropdown first.
fn detect_script_language(text: &str) -> Option<usize> {
    let mut has_hiragana_or_katakana = false;
    let mut has_hangul = false;
    let mut has_cyrillic = false;
    let mut has_han = false;
    let mut has_latin = false;
    for ch in text.chars() {
        match ch {
            '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' => {
                has_hiragana_or_katakana = true;
            }
            '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' => {
                has_hangul = true;
            }
            '\u{0400}'..='\u{04FF}' => has_cyrillic = true,
            '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' => has_han = true,
            'a'..='z' | 'A'..='Z' => has_latin = true,
            _ => {}
        }
    }
    let code = if has_hiragana_or_katakana {
        "ja"
    } else if has_hangul {
        "ko"
    } else if has_cyrillic {
        "ru"
    } else if has_han {
        "zh"
    } else if has_latin {
        "en"
    } else {
        return None;
    };
    LANGUAGE_CODES.iter().position(|&c| c == code)
}

impl TermForm {
    fn matching_words(&mut self, node: &GraphNode, snapshot: &GraphSnapshot) -> &[usize] {
        let query = (
            node.domain_id.clone(),
            node.values
                .iter()
                .map(|s| s.trim().to_lowercase())
                .collect::<Vec<_>>(),
            snapshot.nodes.len(),
        );
        if self.duplicate_query.as_ref() != Some(&query) {
            let values: Vec<_> = query
                .1
                .iter()
                .enumerate()
                .filter(|(_, v)| !v.is_empty())
                .collect();
            self.duplicates = snapshot
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, other)| {
                    other.promptable
                        && other.id != node.id
                        && other.domain_id == node.domain_id
                        && values.iter().any(|(i, value)| {
                            other
                                .values
                                .get(*i)
                                .is_some_and(|v| v.trim().to_lowercase() == **value)
                        })
                })
                .map(|(i, _)| i)
                .take(3)
                .collect();
            self.duplicate_query = Some(query);
        }
        &self.duplicates
    }

    pub fn load_rules(&mut self, snapshot: &GraphSnapshot, id: &str) {
        self.incoming_edges = rules::incoming(snapshot, id);
    }
}

enum Action {
    Save(bool),
    Discard,
    Close,
    Existing(String),
}

impl CorpusStudioController {
    pub(super) fn edit_trigger(&mut self, snapshot: &GraphSnapshot, source: &str, target: &str) {
        if self.pending || self.draft_dirty || source == target || is_wordbook_id(target) {
            return;
        }
        let Some(node) = snapshot.nodes.iter().find(|node| node.id == target) else {
            return;
        };
        self.select_node(node);
        self.term_form
            .incoming_edges
            .retain(|edge| edge.kind != GraphEdgeKind::Trigger || edge.source_id != source);
        self.term_form.incoming_edges.push(GraphEdge {
            source_id: source.to_owned(),
            target_id: target.to_owned(),
            kind: GraphEdgeKind::Trigger,
            enabled: true,
        });
        self.node_draft.as_mut().unwrap().activation = CorpusActivation::OnEvidence;
        self.node_draft.as_mut().unwrap().inherit_domain = false;
        self.draft_dirty = true;
    }
}

pub(super) fn render_inspector(
    controller: &mut CorpusStudioController,
    snapshot: &GraphSnapshot,
    ui: &mut egui::Ui,
    language: UiLanguage,
    height: f32,
) {
    let Some(mut node) = controller.node_draft.clone() else {
        return;
    };
    if is_wordbook_id(&node.id) {
        if components::back_button(ui, tr(language, "Back")).clicked() {
            close(controller);
        }
        ui.heading(&node.title);
        for (i, value) in node
            .values
            .iter()
            .enumerate()
            .filter(|(_, v)| !v.is_empty())
        {
            ui.weak(language_name(language, i));
            ui.label(value);
        }
        return;
    }
    node.values.resize(LANGUAGE_CODES.len(), String::new());
    let mut form = controller.term_form.clone();
    let mut action = None;
    ui.horizontal(|ui| {
        if ui
            .add_enabled_ui(!controller.pending && !controller.draft_dirty, |ui| {
                components::back_button(ui, tr(language, "Back"))
            })
            .inner
            .clicked()
        {
            action = Some(Action::Close);
        }
        components::section_heading(
            ui,
            tr(
                language,
                if controller.new_node {
                    "Add term"
                } else {
                    "Term details"
                },
            ),
        );
        if controller.new_node {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(tr(language, "Paste terms")).clicked() {
                    let domain = if node.domain_id.is_empty() {
                        controller.selected_domain.clone()
                    } else {
                        Some(node.domain_id.clone())
                    };
                    close(controller);
                    controller.import = Some(import::Draft::new(domain, language));
                }
            });
        }
    });
    egui::ScrollArea::vertical().id_salt(("corpus_inspector", &node.id))
        .max_height((height - 36.0).max(80.0)).show(ui, |ui| {
        let form_width = ui.available_width().min(620.0);
        ui.set_max_width(form_width);
        ui.add_enabled_ui(!controller.pending, |ui| {
            let mut changed = false;
            let mut submit_enter = false;
            // Lead with the word/translation pair so users can start typing immediately.
            let primary = preferred_language_index(language);
            let languages = form
                .languages
                .get_or_insert([primary, if primary == 1 { 0 } else { 1 }]);
            let mut render_pair_slot = |ui: &mut egui::Ui, position: usize, slot_width: f32| {
                ui.push_id(("term_language", position), |ui| {
                    ui.horizontal(|ui| {
                        let combo_w = 104.0;
                        let before_lang = languages[position];
                        egui::ComboBox::from_id_salt("language")
                            .width(combo_w)
                            .selected_text(language_name(language, languages[position]))
                            .show_ui(ui, |ui| {
                                for index in 0..LANGUAGE_CODES.len() {
                                    if index != languages[1 - position] {
                                        components::selectable_value(
                                            ui,
                                            &mut languages[position],
                                            index,
                                            language_name(language, index),
                                        );
                                    }
                                }
                            });
                        if languages[position] != before_lang {
                            form.manual_languages[position] = true;
                        }
                        let edit_w = (slot_width - combo_w - 8.0).max(110.0);
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut node.values[languages[position]])
                                .id_salt("value")
                                .desired_width(edit_w)
                                .char_limit(512)
                                .hint_text(tr(
                                    language,
                                    if position == 0 {
                                        "Enter a word or phrase"
                                    } else {
                                        "Translation (optional)"
                                    },
                                )),
                        );
                        if position == 0 && form.focus_input {
                            response.request_focus();
                            form.focus_input = false;
                        }
                        if response.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.command)
                        {
                            submit_enter = true;
                        }
                        if response.changed() {
                            changed = true;
                            // Auto-assign language from typed script when not manually pinned.
                            if !form.manual_languages[position]
                                && let Some(detected) =
                                    detect_script_language(&node.values[languages[position]])
                                && detected != languages[position]
                            {
                                let cur = languages[position];
                                let other_pos = 1 - position;
                                if detected == languages[other_pos] {
                                    if !form.manual_languages[other_pos]
                                        && node.values[detected].trim().is_empty()
                                    {
                                        let typed = std::mem::take(&mut node.values[cur]);
                                        node.values[detected] = typed;
                                        languages.swap(0, 1);
                                    }
                                } else if node.values[detected].trim().is_empty() {
                                    let typed = std::mem::take(&mut node.values[cur]);
                                    node.values[detected] = typed;
                                    languages[position] = detected;
                                }
                            }
                        }
                    });
                });
            };
            if form_width >= 480.0 {
                let slot_w = ((form_width - 28.0) * 0.5).max(200.0);
                ui.horizontal(|ui| {
                    render_pair_slot(ui, 0, slot_w);
                    ui.weak("↔");
                    render_pair_slot(ui, 1, slot_w);
                });
            } else {
                render_pair_slot(ui, 0, form_width);
                render_pair_slot(ui, 1, form_width);
            }

            // Keep any populated secondary languages visible and let users add more on demand.
            form.extra_languages
                .retain(|idx| !languages.contains(idx));
            for idx in 0..LANGUAGE_CODES.len() {
                if !languages.contains(&idx)
                    && !node.values[idx].trim().is_empty()
                    && !form.extra_languages.contains(&idx)
                {
                    form.extra_languages.push(idx);
                }
            }
            let mut remove_extra = None;
            let extra_snapshot = form.extra_languages.clone();
            for (row, &lang_idx) in extra_snapshot.iter().enumerate() {
                let mut current = lang_idx;
                ui.push_id(("extra_term_language", row), |ui| {
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("extra_lang")
                            .width(104.0)
                            .selected_text(language_name(language, current))
                            .show_ui(ui, |ui| {
                                for candidate in 0..LANGUAGE_CODES.len() {
                                    let taken = languages.contains(&candidate)
                                        || (candidate != current
                                            && form.extra_languages.contains(&candidate));
                                    if !taken {
                                        components::selectable_value(
                                            ui,
                                            &mut current,
                                            candidate,
                                            language_name(language, candidate),
                                        );
                                    }
                                }
                            });
                        if current != lang_idx {
                            let moved = std::mem::take(&mut node.values[lang_idx]);
                            node.values[current] = moved;
                            form.extra_languages[row] = current;
                            changed = true;
                        }
                        let edit_w = (ui.available_width() - 30.0).max(120.0);
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut node.values[current])
                                    .desired_width(edit_w)
                                    .char_limit(512)
                                    .hint_text(tr(language, "Translation (optional)")),
                            )
                            .changed();
                        if ui.small_button("×").clicked() {
                            remove_extra = Some(row);
                        }
                    });
                });
            }
            if let Some(row) = remove_extra {
                let removed = form.extra_languages.remove(row);
                if !node.values[removed].is_empty() {
                    node.values[removed].clear();
                    changed = true;
                }
            }
            if let Some(next_lang) = (0..LANGUAGE_CODES.len())
                .find(|idx| !languages.contains(idx) && !form.extra_languages.contains(idx))
                && ui
                    .small_button(format!("+ {}", tr(language, "Add language")))
                    .clicked()
            {
                form.extra_languages.push(next_lang);
            }

            ui.add_space(10.0);
            if form.new_domain.is_some() {
                let mut cancel_new_domain = false;
                if let Some(domain) = &mut form.new_domain {
                    ui.horizontal(|ui| {
                        ui.weak(tr(language, "Domain"));
                        let back_label = tr(language, "Choose existing domain");
                        let input_width = (ui.available_width() - 210.0).max(140.0);
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut domain.title)
                                    .id_salt("new_term_domain")
                                    .desired_width(input_width)
                                    .hint_text(tr(language, "Domain name"))
                                    .char_limit(256),
                            )
                            .changed();
                        if ui.small_button(back_label).clicked() {
                            cancel_new_domain = true;
                        }
                    });
                }
                if cancel_new_domain {
                    form.new_domain = None;
                    changed = true;
                }
                if let Some(domain) = &form.new_domain {
                    let existing = snapshot.domains.iter().find(|existing| {
                        !is_wordbook_id(&existing.id)
                            && existing.parent_id.is_none()
                            && existing.title.trim().to_lowercase()
                                == domain.title.trim().to_lowercase()
                    });
                    if let Some(existing) = existing
                        && components::button(ui, tr(language, "Use existing domain")).clicked()
                    {
                        node.domain_id = existing.id.clone();
                        form.new_domain = None;
                        changed = true;
                    }
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(tr(language, "Domain"));
                    changed |= domains::picker(
                        ui,
                        snapshot,
                        language,
                        &mut node.domain_id,
                        &mut form.domain_search,
                    );
                    if ui
                        .small_button("+")
                        .on_hover_text(tr(language, "Create a domain"))
                        .clicked()
                    {
                        form.new_domain = Some(GraphDomain {
                            id: uuid::Uuid::new_v4().to_string(),
                            title: String::new(),
                            enabled: true,
                            parent_id: None,
                            cue_words: None,
                        });
                        changed = true;
                    }
                });
                if !node.domain_id.is_empty()
                    && !domain_effective_enabled(controller, snapshot, &node.domain_id)
                {
                    ui.weak(tr(
                        language,
                        "This domain is disabled. Saved terms apply after it is enabled.",
                    ));
                }
            }
            ui.add_space(6.0);
            if node.values.iter().any(|v| !v.trim().is_empty())
                || !node.recognition_aliases.is_empty()
            {
                changed |= form.aliases.render(ui, &mut node, language);
            }
            if form.new_domain.is_none() {
                let matches = form.matching_words(&node, snapshot);
                if !matches.is_empty() {
                    ui.weak(tr(language, "This domain already contains a matching word."));
                    for &index in matches {
                        let other = &snapshot.nodes[index];
                        let text = format!("{} · {}", tr(language, "Edit existing term"), node_label(other, language));
                        if ui.add(egui::Button::new(text).wrap()).clicked() { action = Some(Action::Existing(other.id.clone())); }
                    }
                }
            }
            if !controller.new_node {
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr(language, "Enabled"));
                    changed |= components::pill_toggle(ui, &mut node.enabled).changed();
                    if node.enabled {
                        ui.add_space(12.0);
                        let mut always = !node.inherit_domain
                            && node.activation == CorpusActivation::Always;
                        if components::checkbox(ui, &mut always, tr(language, "Always active"))
                            .on_hover_text(tr(
                                language,
                                "Always included in recognition and translation.",
                            ))
                            .changed()
                        {
                            changed = true;
                            if always {
                                node.inherit_domain = false;
                                node.activation = CorpusActivation::Always;
                            } else {
                                node.inherit_domain = true;
                                node.activation = CorpusActivation::OnEvidence;
                            }
                        }
                    }
                });
            }
            controller.draft_dirty |= changed;
            let valid_values = node.values.iter().all(|value|
                !value.contains(['\r', '\n']) && value.chars().count() <= 512);
            if !valid_values {
                ui.colored_label(graph_style::ERROR_BORDER,
                    tr(language, "Use one line of up to 512 characters per language."));
            }
            let valid_aliases = aliases::valid(&node);
            if !valid_aliases {
                ui.colored_label(graph_style::ERROR_BORDER, tr(language, "Each misrecognition needs a correct word in the same language; use one phrase per line, without commas, up to 512 characters."));
            }
            let domain_valid = form.new_domain.as_ref().map_or_else(
                || snapshot.domains.iter().any(|domain| domain.id == node.domain_id),
                |domain| !domain.title.trim().is_empty() && !domain.title.contains(['\r','\n'])
                    && !snapshot.domains.iter().any(|existing| existing.parent_id.is_none()
                        && existing.title.trim().to_lowercase() == domain.title.trim().to_lowercase()));
            let valid = domain_valid && valid_values && valid_aliases && node.values.iter().any(|v| !v.trim().is_empty())
                && valid_node_id(&node.id) && (!controller.new_node || !snapshot.nodes.iter().any(|n| n.id == node.id))
                && !node.title.contains(['\r','\n']) && node.title.chars().count() <= 256;
            ui.add_space(10.0);
            let can_save = valid && controller.draft_dirty && !controller.pending;
            ui.horizontal_wrapped(|ui| {
                if components::primary_button_enabled(ui, tr(language, "Save term"), can_save).clicked() {
                    action = Some(Action::Save(false));
                }
                if controller.new_node && components::secondary_button_enabled(ui,
                    tr(language, "Save and add another"), can_save).clicked() {
                    action = Some(Action::Save(true));
                }
                if controller.draft_dirty && components::secondary_button(ui,
                    tr(language, if controller.new_node { "Cancel" } else { "Discard" })).clicked() {
                    action = Some(Action::Discard);
                }
            });
            if can_save && submit_enter {
                action = Some(Action::Save(false));
            }
            if can_save && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
                action = Some(Action::Save(controller.new_node));
            }
            if !controller.draft_dirty
                && !controller.pending
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                action = Some(Action::Close);
            }
            if !controller.new_node && !controller.draft_dirty {
                ui.add_space(8.0);
                // Preserve access to legacy outgoing edges only if this term already has them.
                let has_legacy_edges = snapshot
                    .edges
                    .iter()
                    .any(|edge| edge.source_id == node.id);
                if has_legacy_edges {
                    egui::CollapsingHeader::new(tr(language, "Connections"))
                        .id_salt(("outgoing_rules", &node.id))
                        .show(ui, |ui| {
                            for edge in snapshot.edges.iter().filter(|edge| edge.source_id == node.id) {
                                ui.label(format!(
                                    "{} → {} · {}",
                                    node_label(&node, language),
                                    endpoint_label(snapshot, &edge.target_id, language),
                                    tr(
                                        language,
                                        if edge.kind == GraphEdgeKind::Trigger {
                                            "Cue word"
                                        } else {
                                            "Context condition"
                                        }
                                    )
                                ));
                                edge_controls(controller, edge, snapshot, ui, language);
                            }
                        });
                    ui.add_space(6.0);
                }
                if components::danger_button_enabled(ui, tr(language, "Delete term"), !controller.pending).clicked() {
                    controller.confirm_delete = true;
                }
            }
        });
    });
    controller.node_draft = Some(node.clone());
    controller.term_form = form.clone();
    match action {
        Some(Action::Save(another)) => {
            node.values
                .iter_mut()
                .for_each(|value| *value = value.trim().to_owned());
            node.title = node.title.trim().to_owned();
            if node.title.is_empty() {
                node.title = node_label(&node, language).chars().take(256).collect();
            }
            if let Some(domain) = &mut form.new_domain {
                domain.title = domain.title.trim().to_owned();
                node.domain_id = domain.id.clone();
            }
            controller.selected_node = Some(node.id.clone());
            controller.node_draft = Some(node.clone());
            controller.send(Command::SaveTerm(
                GraphTermEdit {
                    node,
                    domain: form.new_domain,
                    incoming_edges: form.incoming_edges,
                },
                another,
            ));
        }
        Some(Action::Discard) => {
            controller.draft_dirty = false;
            if let Some(original) = snapshot.nodes.iter().find(|n| n.id == node.id) {
                controller.select_node(original);
            } else {
                close(controller);
            }
        }
        Some(Action::Close) => close(controller),
        Some(Action::Existing(id)) => {
            controller.draft_dirty = false;
            if let Some(existing) = snapshot.nodes.iter().find(|n| n.id == id) {
                controller.select_node(existing);
            }
        }
        None => {}
    }
}

fn close(controller: &mut CorpusStudioController) {
    controller.selected_node = None;
    controller.selected_edge = None;
    controller.node_draft = None;
    controller.term_form = TermForm::default();
    controller.new_node = false;
    controller.draft_dirty = false;
    controller.focus_connections = false;
    controller.editor.clear_selection();
}

pub(super) fn language_name(language: UiLanguage, index: usize) -> String {
    format!(
        "{} · {}",
        LANGUAGE_CODES[index].to_uppercase(),
        crate::language_label(language, LANGUAGE_CODES[index])
    )
}
