use crate::{
    i18n::UiLanguage,
    media::{
        controller::{SubtitleEdit, SubtitleField},
        i18n::tr,
    },
    ui::components,
};
use eframe::egui;

pub(super) enum EditAction {
    None,
    Save,
    SaveAndDub,
    Split,
    Cancel,
    Retranslate,
}

pub(super) fn render(
    draft: &mut SubtitleEdit,
    bounds: std::ops::RangeInclusive<i64>,
    char_limit: usize,
    playback_time_ms: Option<i64>,
    language: UiLanguage,
    height: f32,
    can_synthesize: bool,
    ui: &mut egui::Ui,
) -> EditAction {
    let id = egui::Id::unique(("media_subtitle_edit", &draft.task_id, &draft.cue.id));
    let focus = draft.focus.take();
    let translating = draft.retranslation.is_some();
    let mut original_changed = false;
    let can_save = !translating && !draft.cue.original_text.trim().is_empty();
    let shortcut_save = can_save
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
    let shortcut_cancel = !translating
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let body_height = (height
        - components::card_margins(ui.ctx()).y
        - ui.spacing().interact_size.y.max(32.0)
        - ui.spacing().item_spacing.y)
        .max(60.0);
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(body_height)
        .min_scrolled_height(body_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if translating {
                ui.disable();
            }
            crate::ui::layout::flow_row(ui, |ui| {
                ui.label(tr(language, "Start time"));
                if time_input(
                    ui,
                    "subtitle_start",
                    &mut draft.cue.start_ms,
                    bounds.clone(),
                    focus == Some(SubtitleField::Start),
                ) {
                    draft.cue.end_ms = draft.cue.end_ms.clamp(draft.cue.start_ms, *bounds.end());
                }
                if let Some(now_ms) = playback_time_ms {
                    let clamped = now_ms.clamp(*bounds.start(), *bounds.end());
                    if ui
                        .push_id("pin_start", |ui| {
                            components::round_icon_button(
                                ui,
                                &format!(
                                    "{} · {}",
                                    tr(language, "Use current playback time"),
                                    super::format_cue_time(clamped)
                                ),
                                xrtranslate_client_core::ui::icon!("history.svg"),
                                24.0,
                            )
                        })
                        .inner
                        .clicked()
                    {
                        draft.cue.start_ms = clamped;
                        draft.cue.end_ms =
                            draft.cue.end_ms.clamp(draft.cue.start_ms, *bounds.end());
                    }
                }
                ui.label(tr(language, "End time"));
                let end_bounds = draft.cue.start_ms..=(*bounds.end()).max(draft.cue.start_ms);
                time_input(
                    ui,
                    "subtitle_end",
                    &mut draft.cue.end_ms,
                    end_bounds.clone(),
                    focus == Some(SubtitleField::End),
                );
                if let Some(now_ms) = playback_time_ms {
                    let clamped = now_ms.clamp(*end_bounds.start(), *end_bounds.end());
                    if ui
                        .push_id("pin_end", |ui| {
                            components::round_icon_button(
                                ui,
                                &format!(
                                    "{} · {}",
                                    tr(language, "Use current playback time"),
                                    super::format_cue_time(clamped)
                                ),
                                xrtranslate_client_core::ui::icon!("history.svg"),
                                24.0,
                            )
                        })
                        .inner
                        .clicked()
                    {
                        draft.cue.end_ms = clamped;
                    }
                }
                let chars = draft.cue.character_count();
                let count_color = if chars > char_limit {
                    crate::ui::theme::danger()
                } else {
                    crate::ui::theme::text_weak()
                };
                ui.label(
                    egui::RichText::new(format!("{chars} / {char_limit}"))
                        .monospace()
                        .size(12.0)
                        .color(count_color),
                );
            });
            for (field, name, label, text) in [
                (
                    SubtitleField::Original,
                    "subtitle_original",
                    "Original",
                    &mut draft.cue.original_text,
                ),
                (
                    SubtitleField::Translation,
                    "subtitle_translation",
                    "Translation",
                    draft.cue.translated_text.get_or_insert_default(),
                ),
            ] {
                let label = ui.label(tr(language, label));
                let edit_id = id.with(name);
                let response = components::text_edit_ui(
                    ui,
                    name,
                    egui::TextEdit::multiline(text)
                        .id(edit_id)
                        .desired_width(f32::INFINITY)
                        .desired_rows(3),
                )
                .labelled_by(label.id);
                if field == SubtitleField::Original
                    && let Some(state) = egui::TextEdit::load_state(ui.ctx(), edit_id)
                {
                    draft.original_cursor =
                        state.cursor.char_range().map(|range| range.primary.index.0);
                }
                original_changed |= field == SubtitleField::Original && response.changed();
                if focus == Some(field) {
                    response.request_focus();
                    response.scroll_to_me(Some(egui::Align::Center));
                }
                if let Some(value) = ui_director::egui::record_text_input(
                    ui,
                    response.id,
                    name,
                    text,
                    ui.is_enabled(),
                    response.rect,
                ) {
                    original_changed |= field == SubtitleField::Original && *text != value;
                    *text = value;
                }
            }
        });
    if original_changed {
        draft.cue.source_language.clear();
        draft.cue.target_language.clear();
    }
    let can_split = !translating
        && draft.cue.end_ms.saturating_sub(draft.cue.start_ms) >= 1_000
        && draft.cue.original_text.trim().chars().count() >= 2;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let dub = can_synthesize
            && components::primary_button_enabled(
                ui,
                tr(language, "Save and update speech"),
                can_save
                    && draft
                        .cue
                        .translated_text
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty()),
            )
            .clicked();
        let save = ui
            .add_enabled_ui(can_save, |ui| {
                components::icon_button(
                    ui,
                    tr(language, "Save"),
                    xrtranslate_client_core::ui::icon!("check.svg"),
                )
            })
            .inner
            .clicked()
            || shortcut_save;
        let cancel = components::icon_button(
            ui,
            tr(language, "Cancel"),
            xrtranslate_client_core::ui::icon!("x.svg"),
        )
        .clicked()
            || shortcut_cancel;
        let split = ui
            .add_enabled_ui(can_split, |ui| {
                components::icon_button(
                    ui,
                    tr(language, "Split subtitle"),
                    xrtranslate_client_core::ui::icon!("scissors.svg"),
                )
            })
            .inner
            .clicked();
        let retranslate = ui
            .add_enabled_ui(can_save, |ui| {
                components::icon_button(
                    ui,
                    tr(language, "Retranslate original"),
                    xrtranslate_client_core::ui::icon!("translation.svg"),
                )
            })
            .inner
            .clicked();
        if translating {
            ui.spinner().on_hover_text(tr(language, "Translating"));
        }
        if dub {
            EditAction::SaveAndDub
        } else if save {
            EditAction::Save
        } else if cancel {
            EditAction::Cancel
        } else if split {
            EditAction::Split
        } else if retranslate {
            EditAction::Retranslate
        } else {
            EditAction::None
        }
    })
    .inner
}

fn time_input(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut i64,
    bounds: std::ops::RangeInclusive<i64>,
    focus: bool,
) -> bool {
    ui.push_id(label, |ui| {
        let response = ui.add(
            egui::DragValue::new(value)
                .speed(10.0)
                .range(bounds.clone())
                .clamp_existing_to_range(false)
                .custom_formatter(|value, _| super::format_cue_time(value.round() as i64))
                .custom_parser(parse_time),
        );
        if focus {
            response.request_focus();
            let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::default(),
                    egui::text::CCursor::new(super::format_cue_time(*value).chars().count()),
                )));
            state.store(ui.ctx(), response.id);
            response.scroll_to_me(Some(egui::Align::Center));
        }
        let automated = ui_director::egui::record_slider(
            ui,
            response.id,
            label,
            *value as f64,
            ui.is_enabled(),
            response.rect,
        );
        if let Some(time) = automated {
            *value = (time.round() as i64).clamp(*bounds.start(), *bounds.end());
        }
        response.changed() || automated.is_some()
    })
    .inner
}

fn parse_time(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let parts = text.split(':').collect::<Vec<_>>();
    if parts.len() > 3 {
        return None;
    }
    let mut seconds = 0.0;
    for (index, part) in parts.iter().enumerate() {
        let value = part.parse::<f64>().ok()?;
        if !value.is_finite()
            || value < 0.0
            || (index > 0 && value >= 60.0)
            || (index + 1 < parts.len() && value.fract() != 0.0)
        {
            return None;
        }
        seconds = seconds * 60.0 + value;
    }
    (seconds.is_finite()).then_some(seconds * 1000.0)
}
