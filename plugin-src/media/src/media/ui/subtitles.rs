use crate::{
    media::{
        controller::{MediaController, SubtitleField, SubtitleFilter},
        i18n::tr,
        subtitles::SubtitleCue,
    },
    ui::{
        components,
        virtual_list::{self, MeasuredRow, Measurements, ScrollTarget, SubtitleMerge},
    },
};
use eframe::egui;

const SINGLE_LINE_HEADER_WIDTH: f32 = 360.0;

pub(super) fn render_subtitles_card(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    optimizing: bool,
    can_synthesize: bool,
    can_clone: bool,
    ui: &mut egui::Ui,
) {
    let can_play = controller.can_play();
    let current = can_play
        .then(|| {
            controller
                .subtitles
                .active_cue_at(controller.get_time_ms())
                .map(|cue| cue.id.clone())
        })
        .flatten();
    if ui.rect_contains_pointer(ui.max_rect())
        && ui.input(|input| input.smooth_scroll_delta.y.abs() > 0.1 || input.pointer.any_down())
    {
        controller.last_manual_scroll = Some(std::time::Instant::now());
    }
    let viewport = (
        ui.available_width().to_bits(),
        ui.available_height().to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
    );
    let resized = ui.ctx().data_mut(|data| {
        let id = ui.make_persistent_id("subtitle_viewport");
        let previous = data.get_temp::<(u32, u32, u32)>(id);
        data.insert_temp(id, viewport);
        previous != Some(viewport)
    });
    if resized {
        controller.last_auto_scrolled_cue_id = None;
    }
    let follow = can_play
        && !optimizing
        && controller.subtitle_edit.is_none()
        && controller.speech_edit.is_none()
        && controller
            .last_manual_scroll
            .is_none_or(|time| time.elapsed().as_secs() >= 5);
    let mut target_cue_index = None;
    if follow && current != controller.last_auto_scrolled_cue_id {
        target_cue_index = controller
            .subtitles
            .cues()
            .iter()
            .position(|cue| Some(&cue.id) == current.as_ref());
        controller.last_auto_scrolled_cue_id = current.clone();
    }
    super::detail::files::subtitle_header(controller, language, ui);
    let scope = super::voices::batch::toolbar(
        controller,
        language,
        optimizing,
        can_synthesize,
        can_clone,
        ui,
    );
    super::voices::shelf(controller, language, can_clone && !optimizing, ui);
    let pending: std::collections::HashMap<_, _> = controller
        .subtitles
        .cues()
        .iter()
        .filter_map(|cue| {
            controller
                .cue_speech(&cue.id)
                .map(|state| (cue.id.clone(), state))
        })
        .collect();
    let measurements_id = egui::Id::unique("media_subtitle_measurements");
    let task = controller
        .active_task_id
        .as_deref()
        .and_then(|id| controller.store.get(id));
    let show_speech = can_synthesize || task.is_some_and(|task| task.speech_track.is_some());
    let preview = task
        .and_then(|task| task.optimization.as_ref())
        .filter(|workspace| {
            optimizing && workspace.status == "open" && controller.subtitle_edit.is_none()
        });
    let subtitles = preview.map_or(&controller.subtitles, |workspace| &workspace.draft);
    let writing = ui_director::egui::feedback::current(ui.ctx())
        .iter()
        .any(|item| {
            matches!(
                item.feedback.effect,
                ui_director::feedback::Effect::Change { .. }
            )
        });
    // Follow actual changes, not verification reads. Manual browsing takes
    // priority, and feedback never changes the video's playback position.
    if !writing
        || controller
            .last_manual_scroll
            .is_some_and(|time| time.elapsed().as_secs() < 5)
        || controller.subtitle_edit.is_some()
        || controller.speech_edit.is_some()
    {
        ui_director::egui::feedback::dismiss_reveal(ui.ctx());
    }
    let list_rect = ui.available_rect_before_wrap();
    let mut seek = None;
    let idle = task.is_some_and(|task| !task.is_task_running);
    let can_trim = idle
        && preview.is_none()
        && controller
            .subtitle_edit
            .as_ref()
            .is_none_or(|edit| edit.dragging_time);
    let timeline_action = super::timeline::overview(
        controller,
        subtitles,
        can_trim,
        language,
        scope,
        can_synthesize,
        ui,
    );
    if subtitles.count() == 0 {
        ui.data_mut(|data| data.remove::<Measurements<usize>>(measurements_id));
        egui::scroll_area::State::default().store(
            ui.ctx(),
            ui.make_persistent_id(egui::IdSalt::new("media_subtitles")),
        );
        ui.weak(tr(language, "No subtitles yet"));
        if let Some(task) = task {
            ui_director::egui::feedback::record(ui, super::subtitles_target(&task.id), list_rect);
        }
        if let Some(action) = timeline_action {
            action.apply(controller);
        }
        return;
    }
    if let Some(super::timeline::Action::Select(index)) = &timeline_action {
        let cue = &subtitles.cues()[*index];
        let (id, start) = (cue.id.clone(), cue.start_ms);
        if can_play {
            seek = Some((start, false));
        }
        controller.last_manual_scroll = Some(std::time::Instant::now());
        controller.last_auto_scrolled_cue_id = Some(id);
        if controller.subtitle_edit.is_none() {
            target_cue_index = Some(*index);
        }
    }
    let char_limit = task.map_or_else(
        super::super::subtitles::default_subtitle_char_limit,
        |task| task.subtitle_char_limit,
    );
    let untranslated_count = subtitles
        .cues()
        .iter()
        .filter(|cue| {
            cue.translated_text
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
        })
        .count();
    let too_long_count = subtitles
        .cues()
        .iter()
        .filter(|cue| cue.character_count() > char_limit)
        .count();
    let show_search_bar = subtitles.count() >= 4 || !controller.subtitle_search.is_empty();
    let show_filter_chips = untranslated_count > 0
        || too_long_count > 0
        || controller.subtitle_filter != SubtitleFilter::All;
    if show_search_bar || show_filter_chips {
        crate::ui::layout::flow_row(ui, |ui| {
            if show_search_bar {
                let search_width = if show_filter_chips {
                    (ui.available_width() - 210.0).clamp(140.0, 280.0)
                } else {
                    ui.available_width()
                };
                ui.allocate_ui_with_layout(
                    egui::vec2(search_width, ui.spacing().interact_size.y),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let hint = tr(language, "Search subtitles");
                        if components::labeled_search_bar(
                            ui,
                            &mut controller.subtitle_search,
                            hint,
                            hint,
                            tr(language, "Clear search"),
                        ) {
                            controller.last_manual_scroll = Some(std::time::Instant::now());
                        }
                    },
                );
            }
            if show_filter_chips {
                for (filter, label) in [
                    (SubtitleFilter::All, tr(language, "All").to_owned()),
                    (
                        SubtitleFilter::Untranslated,
                        format!("{} ({untranslated_count})", tr(language, "Untranslated")),
                    ),
                    (
                        SubtitleFilter::TooLong,
                        format!("{} ({too_long_count})", tr(language, "Too long")),
                    ),
                ] {
                    if (filter == SubtitleFilter::Untranslated
                        && untranslated_count == 0
                        && controller.subtitle_filter != SubtitleFilter::Untranslated)
                        || (filter == SubtitleFilter::TooLong
                            && too_long_count == 0
                            && controller.subtitle_filter != SubtitleFilter::TooLong)
                    {
                        continue;
                    }
                    if components::selectable_value(
                        ui,
                        &mut controller.subtitle_filter,
                        filter,
                        label,
                    )
                    .clicked()
                    {
                        controller.last_manual_scroll = Some(std::time::Instant::now());
                    }
                }
            }
        });
        ui.add_space(4.0);
    }
    let playback_time_ms = can_play.then(|| controller.get_time_ms().max(0));
    let editing_index = controller
        .subtitle_edit
        .as_ref()
        .filter(|draft| !draft.dragging_time)
        .and_then(|draft| {
            controller
                .subtitles
                .cues()
                .iter()
                .position(|cue| cue.id == draft.cue.id)
        });
    let edit_bounds = editing_index.map(|index| controller.subtitle_time_bounds(index));
    let edit_height = ui.available_height().clamp(180.0, 300.0);
    if let Some(index) = editing_index
        && controller
            .subtitle_edit
            .as_ref()
            .is_some_and(|draft| draft.focus.is_some())
    {
        target_cue_index = Some(index);
    }
    let query_lower = controller.subtitle_search.trim().to_lowercase();
    let matches_cue = |index: usize, cue: &SubtitleCue, filter: SubtitleFilter, query: &str| {
        if editing_index == Some(index) {
            return true;
        }
        let filter_ok = match filter {
            SubtitleFilter::All => true,
            SubtitleFilter::Untranslated => cue
                .translated_text
                .as_deref()
                .is_none_or(|text| text.trim().is_empty()),
            SubtitleFilter::TooLong => cue.character_count() > char_limit,
        };
        filter_ok
            && (query.is_empty()
                || cue.original_text.to_lowercase().contains(query)
                || cue
                    .translated_text
                    .as_deref()
                    .is_some_and(|text| text.to_lowercase().contains(query)))
    };
    if let Some(selected) = target_cue_index
        && matches!(timeline_action, Some(super::timeline::Action::Select(_)))
        && !matches_cue(
            selected,
            &subtitles.cues()[selected],
            controller.subtitle_filter,
            &query_lower,
        )
    {
        controller.subtitle_filter = SubtitleFilter::All;
        controller.subtitle_search.clear();
    }
    let query_lower = controller.subtitle_search.trim().to_lowercase();
    let active_filter = controller.subtitle_filter;
    let filtered_indices: Vec<usize> = subtitles
        .cues()
        .iter()
        .enumerate()
        .filter_map(|(index, cue)| {
            matches_cue(index, cue, active_filter, &query_lower).then_some(index)
        })
        .collect();
    let target = target_cue_index
        .and_then(|cue_index| filtered_indices.binary_search(&cue_index).ok())
        .map_or(ScrollTarget::None, ScrollTarget::Row);
    if filtered_indices.is_empty() {
        ui.data_mut(|data| data.remove::<Measurements<usize>>(measurements_id));
        ui.weak(tr(language, "No matching subtitles"));
        if let Some(task) = task {
            ui_director::egui::feedback::record(ui, super::subtitles_target(&task.id), list_rect);
        }
        if let Some(action) = timeline_action {
            action.apply(controller);
        }
        if let Some((time, play)) = seek {
            controller.seek_to(time, play);
        }
        return;
    }
    let can_edit = idle && controller.subtitle_edit.is_none() && preview.is_none();
    let edit_hint = tr(
        language,
        if preview.is_some() {
            "Optimizing subtitles"
        } else if !idle {
            "Pause translation to edit."
        } else if !can_edit {
            "Save or cancel this edit first."
        } else {
            "Double-click to edit."
        },
    );
    let time_hint = if can_edit && can_play {
        tr(language, "Click to jump. Double-click to edit.")
    } else {
        edit_hint
    };
    let mut edit = None;
    let mut retranslate_cue = None;
    let mut merge_next = None;
    let mut delete = None;
    let mut voice_action = None;
    let can_generate = can_synthesize && can_edit && controller.speech_edit.is_none();
    let can_restore = can_edit && controller.speech_job.is_none();
    let mut edit_action = super::subtitle_edit::EditAction::None;
    let task_id = controller.active_task_id.as_deref();
    let voice_library = &controller.voice_library;
    let draft = &mut controller.subtitle_edit;
    let filter_salt = match active_filter {
        SubtitleFilter::All => 0_u8,
        SubtitleFilter::Untranslated => 1,
        SubtitleFilter::TooLong => 2,
    };
    let revision = egui::IdSalt::new((
        task_id,
        subtitles.revision(),
        preview.map(|workspace| (&workspace.id, workspace.revision)),
        editing_index,
        edit_height.to_bits(),
        show_speech,
        filter_salt,
        &query_lower,
        (active_filter == SubtitleFilter::TooLong).then_some(char_limit),
    ));
    let mut measurements = ui
        .data_mut(|data| data.remove_temp::<Measurements<usize>>(measurements_id))
        .unwrap_or_default();
    let merge = virtual_list::show_subtitle_rows(
        ui,
        "media_subtitles",
        8.0,
        target,
        |row: &MeasuredRow<usize>| row.id,
        SubtitleMerge {
            enabled: can_edit,
            language,
            index: &|row: &MeasuredRow<usize>| Some(row.entry),
            text: &|index| subtitles.cues()[index].original_text.as_str(),
        },
        |ui| {
            measurements.prepare(
                ui,
                revision,
                language,
                || {
                    filtered_indices
                        .iter()
                        .map(|&index| {
                            let cue = &subtitles.cues()[index];
                            MeasuredRow {
                                id: super::subtitle_target(task_id.unwrap_or_default(), &cue.id),
                                signature: egui::IdSalt::new((
                                    &cue.original_text,
                                    &cue.translated_text,
                                    (editing_index == Some(index)).then_some(edit_height.to_bits()),
                                )),
                                entry: index,
                            }
                        })
                        .collect()
                },
                |row| {
                    if editing_index == Some(row.entry) {
                        edit_height
                    } else {
                        prepare_cue_text(ui, &subtitles.cues()[row.entry]).0
                            + if show_speech {
                                ui.spacing().interact_size.y.max(32.0) + ui.spacing().item_spacing.y
                            } else {
                                0.0
                            }
                    }
                },
            )
        },
        |ui, _, _, row| {
            let index = row.entry;
            let cue = &subtitles.cues()[index];
            let text = (editing_index != Some(index)).then(|| prepare_cue_text(ui, cue).1);
            let displayed_cue = draft
                .as_ref()
                .filter(|draft| draft.cue.id == cue.id)
                .map_or(cue, |draft| &draft.cue);
            let displayed_start = displayed_cue.start_ms;
            let displayed_end = draft
                .as_ref()
                .filter(|draft| draft.cue.id == cue.id)
                .map_or(subtitles.effective_end_at(index), |draft| draft.cue.end_ms);
            let char_count = displayed_cue.character_count();
            let over_limit = char_count > char_limit;
            let border =
                if task.is_some_and(|task| scope.is_some_and(|scope| scope.contains(task, cue))) {
                    crate::ui::theme::primary()
                } else if over_limit {
                    crate::ui::theme::danger()
                } else {
                    crate::ui::theme::border().gamma_multiply(0.55)
                };
            let card_top = ui.next_widget_position();
            components::card_with_border(ui, border, |ui| {
                ui.set_width(ui.available_width());
                if editing_index == Some(index) {
                    edit_action = super::subtitle_edit::render(
                        draft.as_mut().unwrap(),
                        edit_bounds.clone().unwrap(),
                        char_limit,
                        playback_time_ms,
                        language,
                        edit_height,
                        can_synthesize,
                        ui,
                    );
                    return;
                }
                let wrap_actions = ui.available_width() < SINGLE_LINE_HEADER_WIDTH;
                crate::ui::layout::flow_row(ui, |ui| {
                    if can_play
                        && components::icon_button(
                            ui,
                            &format!(
                                "{} · {}",
                                tr(language, "Play from here"),
                                super::format_cue_time(cue.start_ms)
                            ),
                            xrtranslate_client_core::ui::icon!("play.svg"),
                        )
                        .clicked()
                    {
                        seek = Some((cue.start_ms, true));
                    }
                    for (field, time) in [
                        (SubtitleField::Start, displayed_start),
                        (SubtitleField::End, displayed_end),
                    ] {
                        if field == SubtitleField::End {
                            ui.weak("–");
                        }
                        let color = if current.as_deref() == Some(&cue.id) {
                            crate::ui::theme::primary()
                        } else {
                            crate::ui::theme::text_weak()
                        };
                        let mut response = ui.add(
                            egui::Label::new(
                                egui::RichText::new(super::format_cue_time(time)).color(color),
                            )
                            .selectable(!can_edit && !can_play)
                            .sense(egui::Sense::click()),
                        );
                        if can_play || can_edit {
                            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                        let response = response.on_hover_text(time_hint);
                        if can_edit && response.double_clicked() {
                            edit = Some((cue.id.clone(), field));
                        } else if can_play && response.clicked() {
                            seek = Some((cue.start_ms, false));
                        }
                    }
                    if over_limit {
                        ui.label(
                            egui::RichText::new(format!("{char_count}/{char_limit}"))
                                .monospace()
                                .size(11.5)
                                .color(crate::ui::theme::danger()),
                        )
                        .on_hover_text(tr(language, "Subtitle character limit"));
                    }
                    if wrap_actions {
                        ui.end_row();
                    }
                    if components::copy_button(ui, crate::i18n::tr(language, "Copy")).clicked() {
                        ui.ctx().copy_text(
                            cue.translated_text
                                .as_ref()
                                .filter(|text| !text.trim().is_empty())
                                .unwrap_or(&cue.original_text)
                                .clone(),
                        );
                    }
                    let retranslate_btn = ui
                        .add_enabled_ui(can_edit && !cue.original_text.trim().is_empty(), |ui| {
                            components::icon_button(
                                ui,
                                tr(language, "Retranslate original"),
                                xrtranslate_client_core::ui::icon!("translation.svg"),
                            )
                        })
                        .inner
                        .on_disabled_hover_text(edit_hint);
                    if retranslate_btn.clicked() {
                        retranslate_cue = Some(cue.id.clone());
                    }
                    let button = ui
                        .add_enabled_ui(can_edit, |ui| {
                            components::edit_button(ui, tr(language, "Edit subtitle"))
                        })
                        .inner
                        .on_disabled_hover_text(edit_hint);
                    if button.clicked() {
                        edit = Some((cue.id.clone(), SubtitleField::Original));
                    }
                    if index + 1 < subtitles.count() {
                        let merge_btn = ui
                            .add_enabled_ui(can_edit, |ui| {
                                components::icon_button(
                                    ui,
                                    tr(language, "Merge with next"),
                                    xrtranslate_client_core::ui::icon!("panels-top-bottom.svg"),
                                )
                            })
                            .inner
                            .on_disabled_hover_text(edit_hint);
                        if merge_btn.clicked() {
                            merge_next = Some((cue.id.clone(), subtitles.cues()[index + 1].id.clone()));
                        }
                    }
                    let button = ui
                        .add_enabled_ui(can_edit, |ui| {
                            components::delete_button(ui, tr(language, "Delete subtitle"))
                        })
                        .inner
                        .on_disabled_hover_text(edit_hint);
                    egui::Popup::menu(&button).show(|ui| {
                        let has_speech = task
                            .and_then(|task| task.speech_track.as_ref())
                            .and_then(|track| track.clip_for_cue(cue))
                            .is_some();
                        ui.label(tr(
                            language,
                            if has_speech {
                                "Delete this subtitle and its speech?"
                            } else {
                                "Delete this subtitle?"
                            },
                        ));
                        ui.horizontal(|ui| {
                            if components::secondary_button(ui, tr(language, "Delete")).clicked() {
                                delete = Some(cue.id.clone());
                                ui.close();
                            }
                            if components::secondary_button(ui, tr(language, "Cancel")).clicked() {
                                ui.close();
                            }
                        });
                    });
                });
                let text = text.as_ref().unwrap();
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (field, galley) in [
                        (SubtitleField::Original, Some(&text.original)),
                        (SubtitleField::Translation, text.translated.as_ref()),
                    ] {
                        let Some(galley) = galley else {
                            continue;
                        };
                        let response = ui
                            .add(
                                egui::Label::new(galley.clone())
                                    .selectable(!can_edit)
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text(edit_hint);
                        if can_edit && response.double_clicked() {
                            edit = Some((cue.id.clone(), field));
                        }
                    }
                });
                if show_speech && let Some(task) = task {
                    voice_action = super::voices::footer(
                        ui,
                        task,
                        cue,
                        language,
                        super::voices::Controls {
                            generate: can_generate,
                            assign: can_generate && can_clone,
                            pending: pending.get(&cue.id).copied(),
                            playing: task
                                .speech_track
                                .as_ref()
                                .and_then(|track| track.clip_for_cue(cue))
                                .is_some_and(|clip| voice_library.previewing(&clip.id)),
                            restore: can_restore,
                        },
                    )
                    .or(voice_action.take());
                }
            });
            if let Some(task) = task {
                let rect = egui::Rect::from_min_max(
                    card_top,
                    egui::pos2(
                        ui.max_rect().right(),
                        ui.next_widget_position().y - ui.spacing().item_spacing.y,
                    ),
                );
                voice_action =
                    super::voices::drop_on(ui, rect, task, cue, can_generate && can_clone)
                        .or(voice_action.take());
            }
        },
    );
    if let Some(task) = task {
        ui_director::egui::feedback::record(ui, super::subtitles_target(&task.id), list_rect);
    }
    ui.data_mut(|data| data.insert_temp(measurements_id, measurements));
    if let Some(id) = delete {
        controller.delete_subtitle(&id);
        return;
    }
    if let Some(action) = voice_action {
        action.apply(controller);
    }
    if let Some(action) = timeline_action {
        action.apply(controller);
    }
    if let Some((source, target)) = merge
        && let (Some(source), Some(target)) = (
            controller.subtitles.cues().get(source),
            controller.subtitles.cues().get(target),
        )
    {
        let (source, target) = (source.id.clone(), target.id.clone());
        controller.merge_subtitles(&source, &target);
    } else if let Some((source, target)) = merge_next {
        controller.merge_subtitles(&source, &target);
    }
    if let Some((time, play)) = seek {
        controller.seek_to(time, play);
    }
    if let Some(id) = retranslate_cue {
        controller.begin_retranslate_subtitle(&id);
    } else if let Some((id, field)) = edit {
        controller.begin_subtitle_edit(&id, field);
    }
    match edit_action {
        super::subtitle_edit::EditAction::Retranslate => {
            if let Some(draft) = &mut controller.subtitle_edit {
                draft.retranslate_requested = true;
            }
        }
        super::subtitle_edit::EditAction::Save => controller.save_subtitle_edit(),
        super::subtitle_edit::EditAction::SaveAndDub => {
            let cue = controller
                .subtitle_edit
                .as_ref()
                .map(|draft| draft.cue.id.clone());
            controller.save_subtitle_edit();
            if controller.subtitle_edit.is_none()
                && let Some(cue) = cue
            {
                controller.start_cue_speech(cue);
            }
        }
        super::subtitle_edit::EditAction::Split => {
            controller.split_edited_subtitle();
        }
        super::subtitle_edit::EditAction::Cancel => controller.cancel_subtitle_edit(),
        super::subtitle_edit::EditAction::None => {}
    }
}

fn prepare_cue_text(ui: &egui::Ui, cue: &SubtitleCue) -> (f32, CueText) {
    let margins = components::card_margins(ui.ctx());
    let wrap_width = (ui.available_width() - margins.x).max(20.0);
    let translated_str = cue
        .translated_text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty() && *text != cue.original_text.trim());
    let has_bilingual = translated_str.is_some();
    let original = ui.painter().layout(
        cue.original_text.clone(),
        egui::FontId::proportional(if has_bilingual { 13.0 } else { 14.0 }),
        if has_bilingual {
            crate::ui::theme::text_normal()
        } else {
            crate::ui::theme::text_strong()
        },
        wrap_width,
    );
    let translated = translated_str.map(|text| {
        ui.painter().layout(
            text.to_owned(),
            egui::FontId::proportional(14.5),
            crate::ui::theme::text_strong(),
            wrap_width,
        )
    });
    let header_height = ui.spacing().interact_size.y.max(32.0);
    let wrapped_actions = if ui.available_width() - margins.x < SINGLE_LINE_HEADER_WIDTH {
        header_height + ui.spacing().item_spacing.y
    } else {
        0.0
    };
    let height = original.size().y
        + translated.as_ref().map_or(0.0, |text| text.size().y + 2.0)
        + margins.y
        + header_height
        + wrapped_actions
        + ui.spacing().item_spacing.y;
    (
        height,
        CueText {
            original,
            translated,
        },
    )
}

struct CueText {
    original: std::sync::Arc<egui::Galley>,
    translated: Option<std::sync::Arc<egui::Galley>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{
        backend::MediaSource,
        subtitles::SubtitleTimeline,
        task::{MediaTask, SubtitleMode},
    };

    #[test]
    fn long_rows_turn_red_and_follow_limit_and_draft_changes_without_a_model() {
        let storage = tempfile::tempdir().unwrap();
        let mut controller = MediaController::open(storage.path().into(), None);
        controller.backend = None;
        controller.storage_dir = storage.path().to_owned();
        controller.store.tasks.clear();
        let mut task = MediaTask::new(
            "Test subtitle border".into(),
            MediaSource::LocalFile("test.srt".into()),
            "en".into(),
            "zh".into(),
            SubtitleMode::None,
            Default::default(),
        );
        task.subtitle_char_limit = 20;
        controller.active_task_id = Some(task.id.clone());
        controller.store.add_or_update(task);
        controller.subtitles = SubtitleTimeline::parse(
            "1\n00:00:01,000 --> 00:00:17,000\nFirst sentence. Second sentence.",
        )
        .unwrap();
        let ctx = egui::Context::default();
        let render = |controller: &mut MediaController, optimizing| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    render_subtitles_card(
                        controller,
                        crate::i18n::UiLanguage::English,
                        optimizing,
                        true,
                        true,
                        ui,
                    )
                },
            );
            output.textures_delta.clear();
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape,
                    egui::Shape::Rect(rect) if rect.stroke.color == crate::ui::theme::danger()
                )
            })
        };
        assert!(render(&mut controller, false));
        controller.store.tasks[0].subtitle_char_limit = 200;
        assert!(!render(&mut controller, false));
        controller.store.tasks[0].subtitle_char_limit = 20;
        controller.begin_subtitle_edit("srt_0", SubtitleField::Original);
        controller.subtitle_edit.as_mut().unwrap().cue.original_text = "Short.".into();
        assert!(!render(&mut controller, false));
        controller.subtitle_edit = None;
        let base = controller.subtitles.clone();
        let mut draft = base.clone();
        let mut cue = draft.cues()[0].clone();
        cue.original_text = "Short.".into();
        draft.edit_cue(cue).unwrap();
        controller.store.tasks[0].optimization = Some(crate::media::workspace::Workspace {
            id: "preview".into(),
            revision: 1,
            status: "open".into(),
            context: serde_json::Value::Null,
            base: base.clone(),
            draft,
            committed: None,
            records: Vec::new(),
            trials: Vec::new(),
        });
        assert!(
            !render(&mut controller, true),
            "render the optimized draft during the run"
        );
        assert!(
            render(&mut controller, false),
            "return to the published document when optimization stops"
        );
        assert_eq!(
            controller.subtitles.export_srt(),
            base.export_srt(),
            "preview must not publish edits"
        );
        ui_director::egui::feedback::show_in(
            &ctx,
            [ui_director::feedback::Feedback::changed(
                super::super::subtitle_target(
                    controller.active_task_id.as_deref().unwrap(),
                    "srt_0",
                )
                .value(),
                "00:01",
                "Long subtitle.",
                "Short.",
            )
            .unwrap()],
        );
        controller.last_manual_scroll = Some(std::time::Instant::now());
        render(&mut controller, true);
        assert_eq!(
            ui_director::egui::feedback::reveal_target(&ctx),
            None,
            "agent feedback must yield to manual browsing"
        );
        assert!(
            matches!(
                ui_director::egui::feedback::current(&ctx)[0]
                    .feedback
                    .effect,
                ui_director::feedback::Effect::Change { .. }
            ),
            "keep the change visible without forcing navigation"
        );
    }

    #[test]
    fn search_and_issue_filters_narrow_visible_rows_without_mutating_timeline() {
        let storage = tempfile::tempdir().unwrap();
        let mut controller = MediaController::open(storage.path().into(), None);
        controller.backend = None;
        controller.storage_dir = storage.path().to_owned();
        controller.store.tasks.clear();
        let mut task = MediaTask::new(
            "Filter test".into(),
            MediaSource::LocalFile("test.srt".into()),
            "en".into(),
            "zh".into(),
            SubtitleMode::None,
            Default::default(),
        );
        task.subtitle_char_limit = 25;
        controller.active_task_id = Some(task.id.clone());
        controller.store.add_or_update(task);
        let mut timeline = SubtitleTimeline::parse(
            "1\n00:00:01,000 --> 00:00:03,000\nShort line.\n\n2\n00:00:04,000 --> 00:00:08,000\nAn intentionally overlong subtitle line for filtering.\n",
        )
        .unwrap();
        timeline.set_translation("srt_0", "短句。".into(), "en", "zh");
        controller.subtitles = timeline;
        let ctx = egui::Context::default();
        let has_danger_border = |controller: &mut MediaController| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    render_subtitles_card(
                        controller,
                        crate::i18n::UiLanguage::English,
                        false,
                        false,
                        false,
                        ui,
                    )
                },
            );
            output.textures_delta.clear();
            output.shapes.iter().any(|shape| {
                matches!(
                    &shape.shape,
                    egui::Shape::Rect(rect) if rect.stroke.color == crate::ui::theme::danger()
                )
            })
        };

        assert!(has_danger_border(&mut controller));
        controller.subtitle_search = "短句".into();
        assert!(!has_danger_border(&mut controller));
        controller.subtitle_search.clear();
        controller.subtitle_filter = SubtitleFilter::TooLong;
        assert!(has_danger_border(&mut controller));
        controller.subtitle_search = "nonexistent phrase".into();
        assert!(!has_danger_border(&mut controller));
        assert_eq!(controller.subtitles.count(), 2);
    }
}
