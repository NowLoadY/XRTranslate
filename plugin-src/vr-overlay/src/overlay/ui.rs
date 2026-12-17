//! Direct manipulation of the head-locked subtitle surface, with optional precision controls.

use super::renderer::{VrSubtitleCard, paint_cards};
use super::runtime::{VrOverlaySettings, VrRuntimeStatus};
use crate::ui::components::{self, ModernSlider, card};
use crate::ui::theme;
use eframe::egui;

#[derive(Clone, Copy)]
pub struct VrOverlayPageContext<'a> {
    pub language: crate::i18n::UiLanguage,
    pub status: &'a VrRuntimeStatus,
    pub speaker_separation_available: bool,
}

#[derive(Debug, PartialEq)]
pub enum VrOverlayUiAction {
    SettingsChanged,
    ClearSubtitles,
    ConnectSteamVr,
    DisconnectSteamVr,
    VisitAvatar,
}

// Reserve a complete button before wrapped layout chooses the next row.
// A nested frame alone can squeeze its label into the row's remaining sliver.
fn header_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let label = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(13.0),
        egui::Color32::WHITE,
    );
    ui.allocate_ui_with_layout(
        label.size() + egui::vec2(30.0, 14.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| crate::ui::components::secondary_button(ui, text),
    )
    .inner
}

fn render_header(
    settings: &mut VrOverlaySettings,
    ui: &mut egui::Ui,
    context: VrOverlayPageContext<'_>,
    actions: &mut Vec<VrOverlayUiAction>,
) {
    let lang = context.language;
    let tr = |s| crate::i18n::tr(lang, s);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("SteamVR")
                .size(20.0)
                .color(theme::text_strong())
                .strong(),
        );
        ui.add_space(8.0);
        let connected = context.status.steamvr_connected;
        let (state, label) = if connected {
            (
                crate::ui::components::StatusIcon::Connected,
                tr("SteamVR Connected"),
            )
        } else {
            (
                crate::ui::components::StatusIcon::Disconnected,
                tr("Not Connected"),
            )
        };
        crate::ui::components::status_icon(ui, state, label);
        if crate::ui::components::round_icon_button(
            ui,
            tr(if connected {
                "Disconnect"
            } else {
                "Connect SteamVR"
            }),
            xrtranslate_client_core::ui::icon!("power.svg"),
            36.0,
        )
        .clicked()
        {
            actions.push(if connected {
                VrOverlayUiAction::DisconnectSteamVr
            } else {
                VrOverlayUiAction::ConnectSteamVr
            });
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let more_settings = crate::ui::components::round_icon_button(
                ui,
                tr("More settings"),
                xrtranslate_client_core::ui::icon!("settings.svg"),
                32.0,
            );
            egui::Popup::from_toggle_button_response(&more_settings)
                .id(ui.make_persistent_id("vr_overlay_more_settings"))
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .align(egui::RectAlign::BOTTOM_END)
                .layout(egui::Layout::top_down(egui::Align::Min))
                .show(|ui| {
                    if crate::ui::components::toggle_with_label(
                        ui,
                        &mut settings.show_experimental,
                        tr("Show experimental features"),
                    )
                    .changed()
                        && !settings.show_experimental
                    {
                        settings.interaction_enabled = false;
                        settings.review_before_send = false;
                    }
                });
        });
    });
    ui.horizontal_wrapped(|ui| {
        for (label, enabled) in [
            ("Subtitles", &mut settings.captions_enabled),
            ("Avatar", &mut settings.avatar_enabled),
        ] {
            let label = tr(label);
            let width = ui
                .painter()
                .layout_no_wrap(
                    label.to_owned(),
                    egui::FontId::proportional(13.0),
                    theme::text_strong(),
                )
                .size()
                .x
                + 40.0
                + ui.spacing().item_spacing.x * 2.0;
            ui.allocate_ui_with_layout(
                egui::vec2(width, 28.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| crate::ui::components::toggle_with_label(ui, enabled, label),
            );
        }
        if context.status.avatar_available && header_button(ui, tr("Come here")).clicked() {
            actions.push(VrOverlayUiAction::VisitAvatar);
        }
    });
    if settings.show_experimental {
        ui.horizontal_wrapped(|ui| {
            if crate::ui::components::checkbox(
                ui,
                &mut settings.interaction_enabled,
                tr("Voice controls"),
            )
            .on_hover_text(tr("Spatial voice controls"))
            .changed()
                && settings.interaction_enabled
            {
                settings.avatar_enabled = true;
            }
            if settings.interaction_enabled {
                crate::ui::components::checkbox(
                    ui,
                    &mut settings.review_before_send,
                    tr("Review OSC"),
                )
                .on_hover_text(tr("Review before sending to OSC"));
            }
        });
    }
    crate::ui::notifications::observe_error(
        ui.ctx(),
        egui::Id::unique("steamvr_subtitles"),
        tr("SteamVR subtitles are unavailable."),
        context.status.last_error.as_deref(),
    );
    crate::ui::notifications::observe_error(
        ui.ctx(),
        egui::Id::unique("steamvr_avatar"),
        tr("VR avatar is unavailable."),
        context.status.avatar_error.as_deref(),
    );
    crate::ui::notifications::observe_error(
        ui.ctx(),
        egui::Id::unique("steamvr_voice_objects"),
        tr("Spatial voice controls are unavailable."),
        settings
            .show_experimental
            .then_some(context.status.interaction_error.as_deref())
            .flatten(),
    );
}

fn render_position_card(
    settings: &mut VrOverlaySettings,
    ui: &mut egui::Ui,
    lang: crate::i18n::UiLanguage,
) {
    let tr = |s| crate::i18n::tr(lang, s);
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tr("Position")).strong());
            if crate::ui::components::reset_button(ui, "vr_spatial_all_reset").clicked() {
                settings.distance_meters = VrOverlaySettings::DEFAULT_DISTANCE;
                settings.vertical_offset_meters = VrOverlaySettings::DEFAULT_VERTICAL_OFFSET;
                settings.overlay_width_meters = VrOverlaySettings::DEFAULT_OVERLAY_WIDTH;
            }
        });
        ui.add_space(6.0);
        ModernSlider::new(
            tr("Distance"),
            &mut settings.distance_meters,
            0.5..=2.5,
            VrOverlaySettings::DEFAULT_DISTANCE,
        )
        .record_label(tr("Distance in Front"))
        .tooltip(tr("Distance in Front"))
        .step(0.05)
        .precision(2)
        .suffix(" m")
        .id_salt("vr_dist")
        .label_width(64.0)
        .show(ui);
        crate::ui::components::CollapsingHeader::new(tr("Adjust"))
            .id_salt("vr_precise_position")
            .default_open(true)
            .show(ui, |ui| {
                ModernSlider::new(
                    tr("Height"),
                    &mut settings.vertical_offset_meters,
                    -0.8..=0.4,
                    VrOverlaySettings::DEFAULT_VERTICAL_OFFSET,
                )
                .tooltip(tr("Height Offset"))
                .step(0.02)
                .precision(2)
                .suffix(" m")
                .id_salt("vr_v_offset")
                .label_width(64.0)
                .show(ui);
                ModernSlider::new(
                    tr("Width"),
                    &mut settings.overlay_width_meters,
                    0.3..=1.5,
                    VrOverlaySettings::DEFAULT_OVERLAY_WIDTH,
                )
                .record_label(tr("Overlay Width"))
                .tooltip(tr("Overlay Width"))
                .step(0.02)
                .precision(2)
                .suffix(" m")
                .id_salt("vr_width")
                .label_width(64.0)
                .show(ui);
            });
    });
}

fn render_display_card(
    settings: &mut VrOverlaySettings,
    ui: &mut egui::Ui,
    lang: crate::i18n::UiLanguage,
    speaker_separation_available: bool,
) {
    let tr = |s| crate::i18n::tr(lang, s);
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tr("Display")).strong());
            if crate::ui::components::reset_button(ui, "vr_display_all_reset").clicked() {
                settings.max_items = VrOverlaySettings::DEFAULT_MAX_ITEMS;
                settings.bilingual = true;
                settings.show_speaker = true;
                settings.font_size = VrOverlaySettings::DEFAULT_FONT_SIZE;
                settings.opacity = VrOverlaySettings::DEFAULT_OPACITY;
                settings.display_timeout_seconds = VrOverlaySettings::DEFAULT_TIMEOUT;
            }
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Max")).on_hover_text(tr("Max Subtitle Count"));
            for count in 1..=5 {
                components::selectable_value(ui, &mut settings.max_items, count, count.to_string());
            }
        });
        ui.horizontal_wrapped(|ui| {
            crate::ui::components::checkbox(ui, &mut settings.bilingual, tr("Bilingual"))
                .on_hover_text(tr("Bilingual Subtitles"));
            ui.add_enabled_ui(speaker_separation_available, |ui| {
                let mut shown = speaker_separation_available && settings.show_speaker;
                let response = crate::ui::components::checkbox(ui, &mut shown, tr("ID"));
                if speaker_separation_available && response.changed() {
                    settings.show_speaker = shown;
                }
                response
                    .on_hover_text(tr("Speaker numbers"))
                    .on_disabled_hover_text(tr("Speaker separation is off in Translation."));
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Size")).on_hover_text(tr("Font Size"));
            let response = ui.add(
                egui::DragValue::new(&mut settings.font_size)
                    .range(12.0..=36.0)
                    .speed(0.5)
                    .suffix(" px"),
            );
            ui_director::egui::number_response(
                ui,
                tr("Font Size"),
                &mut settings.font_size,
                12.0..=36.0,
                response,
            );
            ui.add_space(8.0);
            ui.label(tr("Duration")).on_hover_text(tr("Display Duration"));
            let response = ui.add(
                egui::DragValue::new(&mut settings.display_timeout_seconds)
                    .range(3.0..=30.0)
                    .speed(0.5)
                    .suffix(" s"),
            );
            ui_director::egui::number_response(
                ui,
                tr("Display Duration"),
                &mut settings.display_timeout_seconds,
                3.0..=30.0,
                response,
            );
        });
        ModernSlider::new(
            tr("Opacity"),
            &mut settings.opacity,
            0.2..=1.0,
            VrOverlaySettings::DEFAULT_OPACITY,
        )
        .step(0.01)
        .percentage(true)
        .id_salt("vr_opacity")
        .label_width(64.0)
        .show(ui);
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for (is_border, label_key, id_salt) in [
                (false, "Background", "vr_swatch_bg"),
                (true, "Border", "vr_swatch_border"),
            ] {
                let current = if is_border {
                    settings.border_color
                } else {
                    settings.background_color
                };
                let swatch_fill = egui::Color32::from_rgba_unmultiplied(
                    current[0],
                    current[1],
                    current[2],
                    current[3].max(48),
                );
                let btn = egui::Frame::new()
                    .fill(theme::surface_control())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (dot_rect, _) =
                                ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                            ui.painter().circle(
                                dot_rect.center(),
                                5.5,
                                if is_border {
                                    egui::Color32::TRANSPARENT
                                } else {
                                    swatch_fill
                                },
                                egui::Stroke::new(
                                    if is_border { 2.0 } else { 1.0 },
                                    if is_border {
                                        swatch_fill
                                    } else {
                                        theme::border()
                                    },
                                ),
                            );
                            ui.label(
                                egui::RichText::new(tr(label_key))
                                    .size(12.5)
                                    .color(theme::text_strong()),
                            );
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let btn = ui_director::egui::Control::button(tr(label_key)).response(ui, btn);
                egui::Popup::from_toggle_button_response(&btn)
                    .id(ui.make_persistent_id(id_salt))
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        let color = if is_border {
                            &mut settings.border_color
                        } else {
                            &mut settings.background_color
                        };
                        ui.horizontal(|ui| {
                            ui.strong(tr(if is_border {
                                "Caption border color"
                            } else {
                                "Caption background color"
                            }));
                            if crate::ui::components::reset_button(ui, id_salt).clicked() {
                                *color = if is_border {
                                    super::runtime::default_border_color()
                                } else {
                                    super::runtime::default_background_color()
                                };
                            }
                        });
                        let mut value = egui::ecolor::Hsva::from_srgba_unmultiplied(*color);
                        if egui::color_picker::color_picker_hsva_2d(
                            ui,
                            &mut value,
                            egui::color_picker::Alpha::OnlyBlend,
                        ) {
                            *color = value.to_srgba_unmultiplied();
                        }
                        if components::secondary_button(ui, tr("Transparent")).clicked() {
                            color[3] = 0;
                        }
                    });
            }
        });
    });
}

fn render_preview_card(
    settings: &mut VrOverlaySettings,
    ui: &mut egui::Ui,
    context: VrOverlayPageContext<'_>,
    actions: &mut Vec<VrOverlayUiAction>,
    preview_height: f32,
) {
    let lang = context.language;
    let tr = |s| crate::i18n::tr(lang, s);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(tr("Preview")).strong());
            if context.status.cards.is_empty() {
                ui.label(
                    egui::RichText::new(tr("Sample"))
                        .small()
                        .color(theme::text_weak()),
                );
            }
            if !context.status.cards.is_empty()
                && crate::ui::components::secondary_button(ui, tr("Clear")).clicked()
            {
                actions.push(VrOverlayUiAction::ClearSubtitles);
            }
        });
        ui.add_space(8.0);
        let demo = [VrSubtitleCard {
            id: 0,
            source: if lang == crate::i18n::UiLanguage::English {
                "天气真好。"
            } else {
                "It's a beautiful day."
            }
            .into(),
            translated: tr("A beautiful day.").to_owned(),
            additional_translations: Vec::new(),
            speaker: String::new(),
            live: true,
        }];
        let cards = if context.status.cards.is_empty() {
            &demo[..]
        } else {
            &context.status.cards
        };
        spatial_preview(ui, settings, cards, preview_height, lang);
    });
}

fn render_combined_preview_and_position_card(
    settings: &mut VrOverlaySettings,
    ui: &mut egui::Ui,
    context: VrOverlayPageContext<'_>,
    actions: &mut Vec<VrOverlayUiAction>,
    preview_height: f32,
) {
    let lang = context.language;
    let tr = |s| crate::i18n::tr(lang, s);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(tr("Preview")).strong());
            if context.status.cards.is_empty() {
                ui.label(
                    egui::RichText::new(tr("Sample"))
                        .small()
                        .color(theme::text_weak()),
                );
            }
            if crate::ui::components::reset_button(ui, "vr_spatial_all_reset").clicked() {
                settings.distance_meters = VrOverlaySettings::DEFAULT_DISTANCE;
                settings.vertical_offset_meters = VrOverlaySettings::DEFAULT_VERTICAL_OFFSET;
                settings.overlay_width_meters = VrOverlaySettings::DEFAULT_OVERLAY_WIDTH;
            }
            if !context.status.cards.is_empty()
                && crate::ui::components::secondary_button(ui, tr("Clear")).clicked()
            {
                actions.push(VrOverlayUiAction::ClearSubtitles);
            }
        });
        ui.add_space(8.0);
        let demo = [VrSubtitleCard {
            id: 0,
            source: if lang == crate::i18n::UiLanguage::English {
                "天气真好。"
            } else {
                "It's a beautiful day."
            }
            .into(),
            translated: tr("A beautiful day.").to_owned(),
            additional_translations: Vec::new(),
            speaker: String::new(),
            live: true,
        }];
        let cards = if context.status.cards.is_empty() {
            &demo[..]
        } else {
            &context.status.cards
        };
        spatial_preview(ui, settings, cards, preview_height, lang);
        ModernSlider::new(
            tr("Distance"),
            &mut settings.distance_meters,
            0.5..=2.5,
            VrOverlaySettings::DEFAULT_DISTANCE,
        )
        .record_label(tr("Distance in Front"))
        .tooltip(tr("Distance in Front"))
        .step(0.05)
        .precision(2)
        .suffix(" m")
        .id_salt("vr_dist")
        .label_width(64.0)
        .show(ui);
        crate::ui::components::CollapsingHeader::new(tr("Adjust"))
            .id_salt("vr_precise_position")
            .show(ui, |ui| {
                ModernSlider::new(
                    tr("Height"),
                    &mut settings.vertical_offset_meters,
                    -0.8..=0.4,
                    VrOverlaySettings::DEFAULT_VERTICAL_OFFSET,
                )
                .tooltip(tr("Height Offset"))
                .step(0.02)
                .precision(2)
                .suffix(" m")
                .id_salt("vr_v_offset")
                .label_width(64.0)
                .show(ui);
                ModernSlider::new(
                    tr("Width"),
                    &mut settings.overlay_width_meters,
                    0.3..=1.5,
                    VrOverlaySettings::DEFAULT_OVERLAY_WIDTH,
                )
                .record_label(tr("Overlay Width"))
                .tooltip(tr("Overlay Width"))
                .step(0.02)
                .precision(2)
                .suffix(" m")
                .id_salt("vr_width")
                .label_width(64.0)
                .show(ui);
            });
    });
}

pub fn render(
    settings: &mut VrOverlaySettings,
    ui: &mut egui::Ui,
    context: VrOverlayPageContext<'_>,
) -> Vec<VrOverlayUiAction> {
    let mut actions = Vec::new();
    let lang = context.language;
    let before = settings.clone();
    settings.normalize();
    if settings.vertical_offset_meters.abs() < 1e-6 {
        settings.vertical_offset_meters = 0.0;
    }

    render_header(settings, ui, context, &mut actions);
    ui.add_space(10.0);
    card(ui, |ui| {
        crate::ui::components::audio_source_filter(ui, &mut settings.audio_source_filter, lang);
    });
    ui.add_space(10.0);

    let is_wide = (ui.available_width() > ui.available_height() && ui.available_width() >= 540.0)
        || ui.available_width() >= 800.0;

    if is_wide {
        let total_width = ui.available_width();
        let left_width = (total_width * 0.46).clamp(300.0, 420.0);
        let right_width = (total_width - left_width - ui.spacing().item_spacing.x).max(240.0);
        let avail_h = ui.available_height();

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(left_width, avail_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("vr_overlay_landscape_controls_scroll")
                        .show(ui, |ui| {
                            render_position_card(settings, ui, lang);
                            ui.add_space(10.0);
                            render_display_card(
                                settings,
                                ui,
                                lang,
                                context.speaker_separation_available,
                            );
                        });
                },
            );
            ui.allocate_ui_with_layout(
                egui::vec2(right_width, avail_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("vr_overlay_landscape_preview_scroll")
                        .show(ui, |ui| {
                            let preview_h = (avail_h - 70.0).clamp(210.0, 380.0);
                            render_preview_card(settings, ui, context, &mut actions, preview_h);
                        });
                },
            );
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("vr_overlay_page_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                render_combined_preview_and_position_card(
                    settings,
                    ui,
                    context,
                    &mut actions,
                    230.0,
                );
                ui.add_space(12.0);
                render_display_card(
                    settings,
                    ui,
                    lang,
                    context.speaker_separation_available,
                );
            });
    }

    if settings.vertical_offset_meters.abs() < 1e-6 {
        settings.vertical_offset_meters = 0.0;
    }
    if *settings != before {
        actions.push(VrOverlayUiAction::SettingsChanged);
    }
    actions
}

/// This is a cropped central view, not a headset FOV or distortion simulation.
/// Keep the existing centered horizontal placement: only height and size are edited.
fn preview_geometry(view: egui::Rect, settings: &VrOverlaySettings) -> (egui::Rect, egui::Vec2) {
    let focal = view.width() * 1.2;
    let distance = settings.distance_meters.max(0.5);
    let mut center = view.center()
        - egui::vec2(
            0.0,
            settings.vertical_offset_meters * view.height() * 0.65 / distance,
        );
    let width = settings.overlay_width_meters * focal / distance;
    // Keep an editable edge visible even if the configured surface is off-view.
    center.y = center.y.clamp(
        view.top() - width * 0.25 + 32.0,
        view.bottom() + width * 0.25 - 32.0,
    );
    (
        egui::Rect::from_center_size(center, egui::vec2(width, width * 0.5)),
        egui::vec2(focal / distance, view.height() * 0.65 / distance),
    )
}

fn spatial_preview(
    ui: &mut egui::Ui,
    settings: &mut VrOverlaySettings,
    cards: &[VrSubtitleCard],
    preview_height: f32,
    language: crate::i18n::UiLanguage,
) {
    let tr = |text| crate::i18n::tr(language, text);
    let (view, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), preview_height),
        egui::Sense::hover(),
    );
    if ui.is_enabled()
        && ui.rect_contains_pointer(view)
        && !ui.input(|input| input.pointer.any_down())
    {
        // Handles native pinch gestures and the Ctrl+wheel events used by touchpads.
        // Leave ordinary two-finger scrolling to the surrounding ScrollArea.
        let zoom = ui.input(|input| input.zoom_delta());
        if zoom.is_finite() && zoom > 0.0 && zoom != 1.0 {
            settings.overlay_width_meters = (settings.overlay_width_meters * zoom).clamp(0.3, 1.5);
        }
    }
    let painter = ui.painter().with_clip_rect(view);
    painter.rect_filled(view, 10.0, theme::surface_subtle());
    painter.line_segment(
        [
            egui::pos2(view.left() + 12.0, view.center().y),
            egui::pos2(view.right() - 12.0, view.center().y),
        ],
        egui::Stroke::new(1.0, theme::border()),
    );
    let (surface, units) = preview_geometry(view, settings);
    let visible = surface.intersect(view.shrink(8.0));
    // Place the affordance on the visible edge, including oversized/off-center surfaces.
    let handle = egui::Rect::from_center_size(visible.right_bottom(), egui::vec2(22.0, 22.0))
        .intersect(view);
    let move_response = ui
        .interact(
            visible,
            ui.make_persistent_id("vr_preview_move"),
            egui::Sense::click_and_drag(),
        )
        .on_hover_cursor(egui::CursorIcon::ResizeVertical);
    let resize = ui
        .interact(
            handle,
            ui.make_persistent_id("vr_preview_resize"),
            egui::Sense::drag(),
        )
        .on_hover_cursor(egui::CursorIcon::ResizeNwSe);
    let moving = move_response.dragged() && !resize.dragged();
    if resize.dragged() {
        let delta = resize.drag_delta();
        // Project the corner gesture onto the fixed 2:1 surface diagonal.
        let width_delta = (delta.x + delta.y * 0.5) * 1.6 / units.x;
        settings.overlay_width_meters =
            (settings.overlay_width_meters + width_delta).clamp(0.3, 1.5);
    } else if moving {
        settings.vertical_offset_meters = (settings.vertical_offset_meters
            - move_response.drag_delta().y / units.y)
            .clamp(-0.8, 0.4);
    }
    let (surface, _) = preview_geometry(view, settings);
    let mut subtitle_painter = painter.clone();
    subtitle_painter.multiply_opacity(settings.opacity);
    let card_rects = paint_cards(
        &subtitle_painter,
        surface,
        &cards[cards.len().saturating_sub(settings.max_items.clamp(1, 5))..],
        settings.bilingual,
        settings.max_items == 1,
        settings.font_size,
        [settings.background_color, settings.border_color],
    );

    let edge_id = ui.make_persistent_id("vr_preview_color_edge");
    let edge_at = |pos: egui::Pos2| {
        let on_card_edge = card_rects
            .iter()
            .any(|rect| rect.expand(5.0).contains(pos) && !rect.shrink(5.0).contains(pos));
        on_card_edge || (visible.contains(pos) && !visible.shrink(6.0).contains(pos))
    };
    if move_response.clicked() && !resize.dragged() {
        if let Some(pos) = move_response.interact_pointer_pos() {
            ui.data_mut(|data| data.insert_temp(edge_id, edge_at(pos)));
        }
    }
    let move_response = move_response.on_hover_text(tr("Click to change color; drag to move."));
    let mut border = ui
        .data(|data| data.get_temp::<bool>(edge_id))
        .unwrap_or(false);
    egui::Popup::from_toggle_button_response(&move_response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.horizontal(|ui| {
                if components::selectable_value(ui, &mut border, false, tr("Background")).changed()
                    || components::selectable_value(ui, &mut border, true, tr("Border")).changed()
                {
                    ui.data_mut(|data| data.insert_temp(edge_id, border));
                }
                let color = if border {
                    &mut settings.border_color
                } else {
                    &mut settings.background_color
                };
                if crate::ui::components::reset_button(ui, "vr_caption_color_reset").clicked() {
                    *color = if border {
                        super::runtime::default_border_color()
                    } else {
                        super::runtime::default_background_color()
                    };
                }
            });
            let color = if border {
                &mut settings.border_color
            } else {
                &mut settings.background_color
            };
            let mut value = egui::ecolor::Hsva::from_srgba_unmultiplied(*color);
            if egui::color_picker::color_picker_hsva_2d(
                ui,
                &mut value,
                egui::color_picker::Alpha::OnlyBlend,
            ) {
                *color = value.to_srgba_unmultiplied();
            }
            if components::secondary_button(ui, tr("Transparent")).clicked() {
                color[3] = 0;
            }
        });
    let clipped_surface = surface.intersect(view.shrink(8.0));
    painter.rect_stroke(
        clipped_surface,
        8.0,
        egui::Stroke::new(1.0, theme::primary()),
        egui::StrokeKind::Inside,
    );
    if (move_response.hovered() || moving) && clipped_surface.height() >= 28.0 {
        let grip = egui::pos2(clipped_surface.left() + 8.0, clipped_surface.center().y);
        let grip_stroke = egui::Stroke::new(1.6, theme::primary());
        painter.line_segment([grip - egui::vec2(0.0, 6.0), grip + egui::vec2(0.0, 6.0)], grip_stroke);
        painter.line_segment([grip - egui::vec2(0.0, 6.0), grip + egui::vec2(-2.5, -3.0)], grip_stroke);
        painter.line_segment([grip - egui::vec2(0.0, 6.0), grip + egui::vec2(2.5, -3.0)], grip_stroke);
        painter.line_segment([grip + egui::vec2(0.0, 6.0), grip + egui::vec2(-2.5, 3.0)], grip_stroke);
        painter.line_segment([grip + egui::vec2(0.0, 6.0), grip + egui::vec2(2.5, 3.0)], grip_stroke);
    }
    let corner = handle.center();
    painter.line_segment(
        [corner - egui::vec2(7.0, 0.0), corner - egui::vec2(0.0, 7.0)],
        egui::Stroke::new(2.0, theme::primary()),
    );
    painter.line_segment(
        [corner - egui::vec2(4.0, 0.0), corner - egui::vec2(0.0, 4.0)],
        egui::Stroke::new(2.0, theme::primary()),
    );
}
