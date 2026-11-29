//! Shared playback controls and GPU video composed by egui.
use super::super::format_time_ms;
use crate::{
    media::{backend::PlaybackStatus, controller::MediaController, i18n::tr},
    ui::components::{self, playback_button, playback_slider, playback_volume},
};
use eframe::egui;

pub(super) fn render_audio_card(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
) {
    components::card(ui, |ui| {
        ui.set_width(ui.available_width());
        playback_controls(controller, language, ui);
    });
}

pub(super) fn render_viewport_card(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
    max_height: f32,
) {
    if controller.fullscreen_mode {
        render_fullscreen(controller, language, ui);
        return;
    }
    components::card(ui, |ui| {
        let height = (ui.available_width() * 9.0 / 16.0).clamp(100.0, max_height.max(100.0));
        video_surface(controller, egui::vec2(ui.available_width(), height), ui);
        ui.add_space(8.0);
        playback_controls(controller, language, ui);
    });
    crate::ui::components::CollapsingHeader::new(tr(language, "Playback details")).show(ui, |ui| {
        let diagnostics = controller.get_diagnostics();
        ui.weak(format!(
            "{} · {} × {} · {:.1} FPS · {} · {} {}",
            diagnostics.video_codec,
            diagnostics.width,
            diagnostics.height,
            diagnostics.fps,
            diagnostics.hwdec_current,
            diagnostics.dropped_frames,
            tr(language, "Dropped frames")
        ));
    });
}

fn render_fullscreen(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
) {
    let controls_id = ui.make_persistent_id("fullscreen_controls_rect");
    let controls_rect = ui.data(|data| data.get_temp::<egui::Rect>(controls_id));
    let interaction = ui.input(|input| {
        input.pointer.delta() != egui::Vec2::ZERO
            || input.pointer.any_down()
            || input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Key { pressed: true, .. }))
            || controls_rect.is_some_and(|rect| {
                input
                    .pointer
                    .hover_pos()
                    .is_some_and(|pos| rect.contains(pos))
            })
    });
    if interaction {
        controller.fullscreen_last_interaction = std::time::Instant::now();
    }
    let visible = controller.get_status() != PlaybackStatus::Playing
        || controller.fullscreen_last_interaction.elapsed() < std::time::Duration::from_secs(3);
    let video_rect = ui.available_rect_before_wrap();
    video_surface(controller, video_rect.size().max(egui::vec2(1.0, 1.0)), ui);
    if visible {
        let inset = 24.0_f32.min(video_rect.width() * 0.04);
        let overlay = egui::Area::new(controls_id)
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(
                video_rect.left() + inset,
                video_rect.top() + 20.0,
            ))
            .show(ui.ctx(), |ui| {
                ui.set_width((video_rect.width() - inset * 2.0).max(1.0));
                ui.visuals_mut().override_text_color = Some(egui::Color32::WHITE);
                playback_controls(controller, language, ui);
            });
        ui.data_mut(|data| data.insert_temp(controls_id, overlay.response.rect));
    } else {
        ui.data_mut(|data| data.remove::<egui::Rect>(controls_id));
        if ui.rect_contains_pointer(video_rect) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        }
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(100));
}

fn video_surface(controller: &mut MediaController, size: egui::Vec2, ui: &mut egui::Ui) {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.painter().rect_filled(rect, 0, egui::Color32::BLACK);
    if response.double_clicked() {
        controller.toggle_play();
        fullscreen(controller, ui);
    } else if response.clicked() {
        controller.toggle_play();
    }
    if let Some(backend) = &mut controller.backend {
        if ui.is_rect_visible(rect) {
            let scale = ui.ctx().pixels_per_point();
            match backend.video_frame([
                (rect.width() * scale).round() as u32,
                (rect.height() * scale).round() as u32,
            ]) {
                Ok(Some(texture)) => {
                    ui.painter().image(
                        texture,
                        rect,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
                Ok(None) => {}
                Err(error) => {
                    backend.set_video_visible(false);
                    controller.error = Some(error);
                    controller.video_unavailable = true;
                }
            }
        } else {
            backend.set_video_visible(false);
        }
    }
    if controller.get_status() != PlaybackStatus::Playing && response.hovered() {
        let center = rect.center();
        let radius = 26.0_f32.min(rect.height() * 0.28);
        if radius >= 14.0 {
            ui.painter().circle(
                center,
                radius,
                egui::Color32::from_black_alpha(128),
                egui::Stroke::new(1.2, egui::Color32::from_white_alpha(160)),
            );
            egui::Image::new(xrtranslate_client_core::ui::icon!("media-play.svg"))
                .tint(egui::Color32::WHITE)
                .paint_at(
                    ui,
                    egui::Rect::from_center_size(center, egui::Vec2::splat(radius * 0.95)),
                );
        }
    }
}

fn playback_controls(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
) {
    let duration = controller.get_duration_ms().max(0) as f64 / 1000.0;
    let mut position = (controller.get_time_ms().max(0) as f64 / 1000.0).min(duration);
    let time = egui::RichText::new(format!(
        "{} / {}",
        format_time_ms(controller.get_time_ms()),
        format_time_ms(controller.get_duration_ms())
    ))
    .size(12.0);
    let width = ui.available_width();
    let compact = width < 440.0;
    if compact {
        ui.label(time.clone());
    }
    let response = playback_slider(
        ui,
        &mut position,
        duration.max(1.0),
        ui.available_width(),
        duration > 0.0,
        controller.fullscreen_mode,
    );
    let automated = ui_director::egui::record_slider(
        ui,
        response.id,
        tr(language, "Playback position"),
        position,
        duration > 0.0,
        response.rect,
    );
    if let Some(value) = automated {
        position = value.clamp(0.0, duration);
    }
    if response.changed() || automated.is_some() {
        controller.seek_to((position * 1000.0) as i64, false);
    }
    // Native playback changes on an audio worker, including reaching EOF.
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(100));
    let overlay = controller.fullscreen_mode;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let playing = controller.get_status() == PlaybackStatus::Playing;
        if playback_button(
            ui,
            tr(language, if playing { "Pause" } else { "Play" }),
            if playing {
                xrtranslate_client_core::ui::icon!("media-pause.svg")
            } else {
                xrtranslate_client_core::ui::icon!("media-play.svg")
            },
            overlay,
            false,
        )
        .clicked()
        {
            controller.toggle_play();
        }
        let mut volume = controller.volume;
        let mut muted = controller.muted;
        if playback_volume(
            ui,
            language,
            &mut volume,
            &mut muted,
            (width * 0.15).clamp(32.0, 70.0),
            overlay,
        ) {
            controller.set_volume(volume);
            if muted != controller.muted {
                controller.toggle_mute();
            }
        }
        // Keep essential controls on one row, including on narrow screens.
        if !compact {
            ui.label(time);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if controller.can_show_video() {
                if playback_button(
                    ui,
                    tr(
                        language,
                        if overlay {
                            "Exit Fullscreen"
                        } else {
                            "Fullscreen"
                        },
                    ),
                    if overlay {
                        xrtranslate_client_core::ui::icon!("media-collapse.svg")
                    } else {
                        xrtranslate_client_core::ui::icon!("media-expand.svg")
                    },
                    overlay,
                    false,
                )
                .clicked()
                {
                    fullscreen(controller, ui);
                }
                super::subtitle_style::render(controller, language, ui);
                let response = playback_button(
                    ui,
                    tr(language, "Subtitles"),
                    xrtranslate_client_core::ui::icon!("media-subtitles.svg"),
                    overlay,
                    controller.show_subtitles,
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::CheckBox,
                        ui.is_enabled(),
                        controller.show_subtitles,
                        tr(language, "Subtitles"),
                    )
                });
                if response.clicked() {
                    controller.show_subtitles = !controller.show_subtitles;
                }
            }
            super::audio_tracks::render(controller, language, ui);
        });
    });
}

fn fullscreen(controller: &mut MediaController, ui: &egui::Ui) {
    controller.toggle_fullscreen();
    ui.ctx()
        .send_viewport_cmd(egui::ViewportCommand::Fullscreen(
            controller.fullscreen_mode,
        ));
}
