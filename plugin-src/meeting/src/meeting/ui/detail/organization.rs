use super::super::actions::UiAction;
use crate::meeting::{controller::MeetingController, i18n::tr};
use crate::ui::components;
use eframe::egui;

pub(super) fn render(
    controller: &mut MeetingController,
    language: crate::i18n::UiLanguage,
    action: &mut UiAction,
    ui: &mut egui::Ui,
) {
    let can_create_topic = controller.bundle.as_ref().is_some_and(|bundle| {
        bundle.meeting.status != crate::meeting::store::MeetingStatus::Processing
            && controller.active_capture.lock().ok().is_some_and(|active| {
                active.as_ref().is_some_and(|capture| {
                    capture.meeting_id == bundle.meeting.id && !capture.imported_audio
                })
            })
    });
    let speakers = controller
        .bundle
        .as_ref()
        .map(|bundle| bundle.speakers.clone())
        .unwrap_or_default();
    if !can_create_topic && speakers.is_empty() {
        return;
    }
    let title = if can_create_topic {
        "Topics and speakers"
    } else {
        "Manage speakers"
    };
    crate::ui::components::CollapsingHeader::new(tr(language, title)).show(ui, |ui| {
        if can_create_topic {
            let response = components::text_edit_ui(
                ui,
                "meeting_new_topic",
                egui::TextEdit::singleline(&mut controller.new_topic_title)
                    .hint_text(tr(language, "New topic title"))
                    .desired_width(f32::INFINITY),
            );
            let submitted = response.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter))
                && !controller.new_topic_title.trim().is_empty();
            ui_director::egui::text_response(
                ui,
                tr(language, "New topic title"),
                &mut controller.new_topic_title,
                response,
            );
            if submitted
                || components::animated_button_enabled(
                    ui,
                    tr(language, "New topic"),
                    !controller.new_topic_title.trim().is_empty(),
                )
                .clicked()
            {
                *action = UiAction::NewTopic;
            }
            ui.add_space(8.0);
        }

        if !speakers.is_empty() {
            let merge_state_id = ui.make_persistent_id("meeting_active_merge_speaker");
            let mut active_merge = ui
                .data(|data| data.get_temp::<Option<String>>(merge_state_id))
                .flatten();
            if active_merge
                .as_deref()
                .is_some_and(|id| !speakers.iter().any(|speaker| speaker.id == id))
                || speakers.len() <= 1
            {
                active_merge = None;
            }
            if active_merge.is_some()
                && !egui::Popup::is_any_open(ui.ctx())
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                active_merge = None;
            }

            for speaker in &speakers {
                ui.push_id(("speaker-editor", &speaker.id), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let name = controller
                            .speaker_name_drafts
                            .entry(speaker.id.clone())
                            .or_insert_with(|| {
                                crate::compact_speaker_label(&speaker.name).unwrap_or_default()
                            });
                        let response = crate::ui::components::text_edit_ui(
                            ui,
                            ("speaker_name", &speaker.id),
                            egui::TextEdit::singleline(name)
                                .desired_width(180.0_f32.min(ui.available_width())),
                        );
                        let rename_enter = response.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        ui_director::egui::text_response(
                            ui,
                            tr(language, "Speaker name"),
                            name,
                            response,
                        );
                        if rename_enter
                            || components::edit_button(ui, tr(language, "Rename")).clicked()
                        {
                            *action = UiAction::RenameSpeaker(speaker.id.clone(), name.clone());
                        }
                        if speakers.len() > 1 {
                            let is_merging = active_merge.as_deref() == Some(speaker.id.as_str());
                            if components::selectable_label(ui, is_merging, tr(language, "Merge"))
                                .on_hover_text(tr(
                                    language,
                                    if is_merging { "Cancel" } else { "Merge into…" },
                                ))
                                .clicked()
                            {
                                active_merge = if is_merging {
                                    None
                                } else {
                                    Some(speaker.id.clone())
                                };
                            }

                            if active_merge.as_deref() == Some(speaker.id.as_str()) {
                                let target = controller
                                    .speaker_merge_targets
                                    .entry(speaker.id.clone())
                                    .or_insert_with(|| {
                                        speakers
                                            .iter()
                                            .find(|other| other.id != speaker.id)
                                            .map(|other| other.id.clone())
                                            .unwrap_or_default()
                                    });

                                let merge_options: Vec<_> = speakers
                                    .iter()
                                    .filter(|other| other.id != speaker.id)
                                    .map(|other| (other.id.clone(), other.name.clone()))
                                    .collect();
                                if !merge_options
                                    .iter()
                                    .any(|(id, _)| id.as_str() == target.as_str())
                                {
                                    target.clear();
                                }

                                let current_target_name = speakers
                                    .iter()
                                    .find(|other| other.id == *target)
                                    .map(|other| other.name.as_str())
                                    .unwrap_or_else(|| tr(language, "Merge into…"));

                                components::searchable_combobox(
                                    ui,
                                    ("merge-target", &speaker.id),
                                    current_target_name,
                                    target,
                                    &merge_options,
                                );

                                if components::danger_button_enabled(
                                    ui,
                                    tr(language, "Confirm"),
                                    !target.is_empty(),
                                )
                                .clicked()
                                {
                                    *action =
                                        UiAction::MergeSpeaker(speaker.id.clone(), target.clone());
                                    active_merge = None;
                                }

                                if components::icon_button(
                                    ui,
                                    tr(language, "Cancel"),
                                    xrtranslate_client_core::ui::icon!("x.svg"),
                                )
                                .clicked()
                                {
                                    active_merge = None;
                                }
                            }
                        }
                    });
                });
            }
            ui.data_mut(|data| data.insert_temp(merge_state_id, active_merge));
            ui.add_space(4.0);
        }
    });
}
