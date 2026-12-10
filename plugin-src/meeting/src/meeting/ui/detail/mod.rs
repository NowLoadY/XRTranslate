mod highlights;
mod minutes;
mod organization;
mod playback;
mod rows;
mod timeline;
mod transcript;

use super::{
    actions::UiAction,
    presentation::{meeting_language_label, status_indicator},
};
use crate::meeting::{
    controller::{MeetingController, MeetingPane, MeetingRoute, can_continue},
    i18n::tr,
    store::MeetingStatus,
};
use crate::ui::components;
use eframe::egui;

pub(super) fn render_detail(
    controller: &mut MeetingController,
    language: crate::i18n::UiLanguage,
    waiting_for_microphone: bool,
    ui: &mut egui::Ui,
) -> UiAction {
    let Some(bundle) = controller.bundle.as_ref() else {
        controller.route = MeetingRoute::Library;
        return UiAction::None;
    };
    let meeting = bundle.meeting.clone();
    let capture = controller
        .active_capture
        .lock()
        .ok()
        .and_then(|capture| capture.clone());
    let active = capture
        .as_ref()
        .filter(|capture| capture.meeting_id == meeting.id);
    let processing_audio = active.is_some_and(|capture| capture.imported_audio);
    let finishing =
        active.is_some() && !processing_audio && meeting.status == MeetingStatus::Processing;
    let mut action = UiAction::None;
    let compact = ui.available_width() < 600.0;
    ui.spacing_mut().item_spacing.y = 4.0;

    // Row 1: Title + inline status & language pair + primary transport controls
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(&meeting.name)
                .size(if compact { 18.0 } else { 20.0 })
                .color(crate::ui::theme::text_strong())
                .strong(),
        );
        ui.add_space(4.0);
        status_indicator(ui, language, meeting.status, waiting_for_microphone);
        ui.label(
            egui::RichText::new(format!(
                "{} → {}",
                meeting_language_label(&meeting.source_language, language),
                meeting_language_label(&meeting.target_language, language)
            ))
            .color(crate::ui::theme::text_weak())
            .size(12.0),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if meeting.status == MeetingStatus::Live && active.is_some() && !processing_audio {
                let latest = controller
                    .bundle
                    .as_ref()
                    .and_then(|bundle| bundle.segments.last());
                let existing_marker_id = latest.and_then(|segment| {
                    controller.bundle.as_ref().and_then(|bundle| {
                        bundle
                            .markers
                            .iter()
                            .find(|marker| marker.segment_id == segment.id)
                            .map(|marker| marker.id.clone())
                    })
                });
                let marked = existing_marker_id.is_some();
                if ui
                    .add_enabled_ui(latest.is_some(), |ui| {
                        let star_label = if marked { "★" } else { "☆" };
                        let star_color = if marked {
                            crate::ui::theme::primary()
                        } else {
                            crate::ui::theme::text_normal()
                        };
                        ui.add(
                            egui::Button::new(
                                egui::RichText::new(star_label)
                                    .size(16.0)
                                    .color(star_color),
                            )
                            .frame(false)
                            .min_size(egui::vec2(28.0, 28.0)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(tr(
                            language,
                            if marked {
                                "Remove highlight"
                            } else {
                                "Mark latest highlight"
                            },
                        ))
                    })
                    .inner
                    .clicked()
                {
                    if let Some(marker_id) = existing_marker_id {
                        action = UiAction::RemoveMarker(marker_id);
                    } else if let Some(segment) = latest {
                        action = UiAction::Highlight(segment.id.clone());
                    }
                }
            }
            if active.is_some() {
                if ui
                    .add_enabled_ui(!finishing, |ui| {
                        components::round_icon_button(
                            ui,
                            tr(
                                language,
                                if processing_audio {
                                    "Stop processing"
                                } else {
                                    "Finish recording"
                                },
                            ),
                            xrtranslate_client_core::ui::icon!("stop.svg"),
                            32.0,
                        )
                    })
                    .inner
                    .clicked()
                {
                    action = UiAction::End;
                }
            }
            if meeting.status == MeetingStatus::Live && active.is_some() && !processing_audio {
                if components::icon_button(
                    ui,
                    tr(language, "Pause"),
                    xrtranslate_client_core::ui::icon!("pause.svg"),
                )
                .clicked()
                {
                    action = UiAction::Pause;
                }
            } else if !processing_audio
                && can_continue(&meeting)
                && ui
                    .add_enabled_ui(capture.is_none() || active.is_some(), |ui| {
                        components::round_icon_button(
                            ui,
                            tr(language, "Continue recording"),
                            xrtranslate_client_core::ui::icon!("record.svg"),
                            32.0,
                        )
                    })
                    .inner
                    .clicked()
            {
                action = UiAction::Continue(meeting.id.clone());
            }
            if !cfg!(target_os = "android")
                && components::back_button(ui, tr(language, "Meetings")).clicked()
            {
                action = UiAction::Back;
            }
        });
    });

    if let Some(error) = &controller.error {
        components::error_notice(ui, language, error);
    }
    playback::render(controller, language, ui);

    // Row 2: Unified view bar (tabs + highlights filter + inline search + menu)
    ui.horizontal(|ui| {
        if components::selectable_label(
            ui,
            controller.pane != MeetingPane::Minutes,
            tr(language, "Transcript"),
        )
        .clicked()
        {
            controller.pane = MeetingPane::Timeline;
        }
        components::selectable_value(
            ui,
            &mut controller.pane,
            MeetingPane::Minutes,
            tr(language, "Organize"),
        );
        if controller.pane == MeetingPane::Timeline {
            let star = if controller.highlights_only {
                "★"
            } else {
                "☆"
            };
            if components::selectable_label(ui, controller.highlights_only, star)
                .on_hover_text(tr(language, "Highlights"))
                .clicked()
            {
                controller.highlights_only = !controller.highlights_only;
            }
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            components::icon_menu(
                ui,
                tr(language, "More"),
                xrtranslate_client_core::ui::icon!("more.svg"),
                |ui| {
                    if components::button(ui, tr(language, "Export Markdown")).clicked() {
                        action = UiAction::Export;
                        ui.close();
                    }
                    if components::button(ui, tr(language, "Full transcript")).clicked() {
                        controller.pane = MeetingPane::Transcript;
                        ui.close();
                    }
                    if meeting.can_reprocess
                        && components::secondary_button_enabled(
                            ui,
                            tr(language, "Reprocess audio"),
                            controller.active_meeting_id().is_none(),
                        )
                        .clicked()
                    {
                        action = UiAction::Reprocess;
                        ui.close();
                    }
                },
            );
            if controller.pane == MeetingPane::Timeline {
                let search_width = ui.available_width().clamp(110.0, 220.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(search_width, ui.spacing().interact_size.y),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        components::search_bar(
                            ui,
                            &mut controller.search,
                            tr(language, "Search this meeting"),
                        );
                    },
                );
            }
        });
    });
    ui.add_space(4.0);

    if controller.pane != MeetingPane::Minutes
        && ui.rect_contains_pointer(ui.available_rect_before_wrap())
        && ui.input(|input| {
            input.smooth_scroll_delta.y.abs() > 0.1 || input.pointer.is_decidedly_dragging()
        })
    {
        controller.playback.follow = false;
    }
    let active = controller
        .bundle
        .as_ref()
        .and_then(|bundle| controller.playback.current_segment(&bundle.segments))
        .map(|segment| segment.id.clone());
    if controller.playback.follow
        && controller.evidence_target.is_none()
        && controller.search.trim().is_empty()
        && !controller.highlights_only
        && controller.pane != MeetingPane::Minutes
        && active != controller.playback.last_followed
    {
        controller.evidence_target = active.clone();
        controller.playback.last_followed = active;
    }
    ui.push_id(&meeting.id, |ui| match controller.pane {
        MeetingPane::Timeline => timeline::render_timeline(controller, language, &mut action, ui),
        MeetingPane::Minutes => minutes::render_minutes(controller, language, &mut action, ui),
        MeetingPane::Transcript => {
            transcript::render_transcript(controller, language, &mut action, ui)
        }
    });
    action
}

fn active_capture_visible(controller: &MeetingController) -> bool {
    controller.bundle.as_ref().is_some_and(|bundle| {
        controller.active_meeting_id().as_deref() == Some(bundle.meeting.id.as_str())
    })
}

fn timestamp(
    segment: &crate::meeting::store::Segment,
    can_seek: bool,
    active: bool,
    language: crate::i18n::UiLanguage,
    action: &mut UiAction,
    ui: &mut egui::Ui,
) {
    let text = timestamp_text(segment, active);
    if can_seek {
        select_sentence(ui.link(text), &segment.id, true, language, action);
    } else {
        ui.label(text);
    }
}

fn timestamp_text(segment: &crate::meeting::store::Segment, active: bool) -> egui::RichText {
    egui::RichText::new(super::presentation::format_duration(segment.start_ms))
        .monospace()
        .size(11.0)
        .color(if active {
            crate::ui::theme::primary()
        } else {
            crate::ui::theme::text_weak()
        })
}

fn sentence_text(
    text: impl Into<egui::WidgetText>,
    segment_id: &str,
    can_seek: bool,
    can_merge: bool,
    language: crate::i18n::UiLanguage,
    action: &mut UiAction,
    ui: &mut egui::Ui,
) {
    let label = egui::Label::new(text).wrap().selectable(!can_merge);
    let response = ui.add(if can_merge {
        label.sense(egui::Sense::click())
    } else {
        label
    });
    select_sentence(response, segment_id, can_seek, language, action);
}

fn select_sentence(
    response: egui::Response,
    segment_id: &str,
    can_seek: bool,
    language: crate::i18n::UiLanguage,
    action: &mut UiAction,
) {
    if can_seek
        && response
            .on_hover_text(tr(language, "Locate in recording"))
            .clicked()
    {
        *action = UiAction::SelectSegment(segment_id.to_owned());
    }
}
