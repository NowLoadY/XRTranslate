pub mod avatar;
use crate::ui::theme;
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Stroke, Ui, Vec2};

mod action_button;
mod playback;
pub use playback::{
    playback_button, playback_popup, playback_slider, playback_tooltip, playback_volume,
};
mod library_start;
pub use library_start::{LibraryHint, library_navigation, library_start};
mod status_icon;
pub use status_icon::{StatusIcon, status_icon};
mod language_flag;
pub use language_flag::{language_flag_image, language_flags};
pub mod annotated_text;
pub use action_button::{
    add_button, back_button, copy_button, delete_button, edit_button, icon_button, icon_menu,
    next_button, open_button, refresh_button, round_icon_button, search_button,
};
mod audio_preprocessing;
mod audio_source_filter;
pub use audio_preprocessing::{
    AudioPreprocessingAction, AudioPreprocessingModelState, AudioPreprocessingModels,
    audio_preprocessing_selector, download_progress_button,
};
pub use audio_source_filter::audio_source_filter;
pub mod faded_scroll_text;
mod segmented_switch;
pub mod selectable_text;

pub use segmented_switch::segmented_switch;
mod expanded_text_edit;
mod source_input;
pub mod text_composer;
pub use expanded_text_edit::expanded_text_edit;
pub use source_input::source_input;

mod collapsing;
pub use collapsing::CollapsingHeader;

pub fn page_header(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui)) {
    let compact = ui.available_width() < 600.0;
    let full_title = title;
    let title = egui::RichText::new(title)
        .size(if compact { 18.0 } else { 22.0 })
        .color(theme::text_strong())
        .strong();
    if compact {
        ui.add(egui::Label::new(title).truncate())
            .on_hover_text(full_title);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 0.0),
            egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
            actions,
        );
    } else {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                actions(ui);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(title).truncate());
                });
            });
        });
    }
    ui.add_space(if compact { 6.0 } else { 14.0 });
}

pub fn live_preview(ui: &mut Ui, preview: &crate::session_coordinator::TranslationPreview) {
    ui.push_id(
        (preview.stream_id, &preview.turn_id, preview.segment_index),
        |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(&preview.source).color(theme::text_weak()))
                    .wrap(),
            );
            if let Some(text) = &preview.translated {
                ui.add(
                    egui::Label::new(egui::RichText::new(text).color(theme::text_strong())).wrap(),
                );
            }
            ui.add_space(6.0);
        },
    );
}

pub fn card<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    card_with_border(ui, theme::border().gamma_multiply(0.55), add_contents)
}

pub fn card_with_border<R>(
    ui: &mut Ui,
    border: Color32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let border_id = ui.next_auto_id().with("organic_card_border");
    crate::ui::organic_border::show(
        ui,
        border_id,
        card_frame(ui.ctx()),
        theme::container_radius_f32(16.0),
        border,
        add_contents,
    )
    .inner
}

pub fn card_margins(ctx: &egui::Context) -> Vec2 {
    crate::ui::organic_border::frame_margins(
        ctx,
        card_frame(ctx),
        theme::border().gamma_multiply(0.55),
    )
}

fn card_frame(ctx: &egui::Context) -> Frame {
    let is_hand_drawn = theme::is_hand_drawn(ctx);
    Frame::new()
        .fill(if is_hand_drawn {
            Color32::TRANSPARENT
        } else {
            theme::panel_fill(ctx, theme::surface_card())
        })
        .corner_radius(theme::container_radius(16))
        .inner_margin(if ctx.content_rect().width() < 600.0 {
            Margin::symmetric(12, 8)
        } else {
            Margin::same(16)
        })
        .shadow(if is_hand_drawn {
            egui::Shadow::NONE
        } else {
            theme::shadow_card()
        })
}

pub fn responsive_settings_button(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    compact: bool,
    language: crate::i18n::UiLanguage,
) -> egui::collapsing_header::CollapsingState {
    let id = ui.make_persistent_id(id_salt);
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, !compact);
    let previous = ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<bool>(id.with("compact"));
        data.insert_temp(id.with("compact"), compact);
        previous
    });
    if previous.is_some_and(|previous| previous != compact) {
        state.set_open(!compact);
    }
    let label = crate::i18n::tr(language, "Settings");
    let response = ui
        .add(
            egui::Button::image(
                egui::Image::new(egui::include_image!("../../resources/icons/settings.svg"))
                    .fit_to_exact_size(egui::vec2(18.0, 18.0))
                    .tint(theme::text_strong()),
            )
            .frame_when_inactive(false)
            .selected(state.is_open())
            .min_size(egui::vec2(36.0, ui.spacing().interact_size.y)),
        )
        .on_hover_text(label);
    if response.clicked()
        || matches!(
            ui_director::egui::Control::new(
                label,
                ui_director::egui::ElementKind::Button,
                ui_director::egui::ElementValue::Bool(state.is_open())
            )
            .record(ui, id, ui.is_enabled(), response.rect),
            Some(ui_director::egui::ControlAction::Click)
        )
    {
        state.toggle(ui);
    }
    state.store(ui.ctx());
    state
}

pub fn action_card<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let border_id = ui.next_auto_id().with("organic_action_card_border");
    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());
    crate::ui::organic_border::show(
        ui,
        border_id,
        Frame::new()
            .fill(if is_hand_drawn {
                theme::panel_fill(ui.ctx(), Color32::TRANSPARENT)
            } else {
                theme::panel_fill(ui.ctx(), theme::surface_card())
            })
            .corner_radius(theme::container_radius(12))
            .inner_margin(Margin::symmetric(16, 12))
            .shadow(if is_hand_drawn {
                egui::Shadow::NONE
            } else {
                theme::shadow_card()
            }),
        theme::container_radius_f32(12.0),
        theme::border(),
        add_contents,
    )
    .inner
}

pub fn dark_container_frame<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(Color32::from_rgb(15, 23, 42))
        .stroke(Stroke::new(1.0, Color32::from_rgb(51, 65, 85)))
        .corner_radius(theme::container_radius(12))
        .inner_margin(Margin::same(12))
        .show(ui, add_contents)
        .inner
}

pub fn swap_capsule_button(ui: &mut Ui, enabled: bool) -> egui::Response {
    let id = ui.make_persistent_id("lang_swap_capsule");
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        id.with("hover"),
        is_hovered && enabled,
    );
    let active_factor = crate::ui::animation::AnimationSystem::active(
        ui.ctx(),
        id.with("active"),
        is_active && enabled,
    );

    let current_time = ui.ctx().input(|i| i.time);
    let click_time = ui.memory(|m| m.data.get_temp::<f64>(id.with("click_time")).unwrap_or(0.0));
    let elapsed = (current_time - click_time) as f32;
    let click_duration = crate::ui::animation::AnimationSystem::button_click_duration(ui.ctx());
    let is_animating_click = elapsed >= 0.0 && elapsed < click_duration;
    let click_factor = if is_animating_click {
        ui.ctx().request_repaint();
        let t = (elapsed / click_duration).clamp(0.0, 1.0);
        (1.0 - crate::ui::animation::AnimationSystem::ease_out_cubic(t)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let interaction = hover_factor.max(active_factor);
    let fill = if enabled && interaction > 0.01 {
        let base = crate::ui::animation::AnimationSystem::lerp_color(
            Color32::TRANSPARENT,
            theme::surface_control_hover(),
            hover_factor,
        );
        crate::ui::animation::AnimationSystem::lerp_color(
            base,
            theme::surface_control_active(),
            active_factor,
        )
    } else {
        Color32::TRANSPARENT
    };

    let text_color = if enabled {
        let base = crate::ui::animation::AnimationSystem::lerp_color(
            theme::primary(),
            theme::primary_dark(),
            hover_factor,
        );
        let base = crate::ui::animation::AnimationSystem::lerp_color(
            base,
            theme::primary_dark(),
            active_factor,
        );
        crate::ui::animation::AnimationSystem::lerp_color(base, theme::primary_dark(), click_factor)
    } else {
        Color32::from_rgb(148, 163, 184)
    };

    let resp = Frame::new()
        .fill(fill)
        .stroke(Stroke::NONE)
        .shadow(if enabled && interaction > 0.01 {
            theme::shadow_control(hover_factor, active_factor)
        } else {
            egui::Shadow::NONE
        })
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(9, 4))
        .shadow(egui::Shadow::NONE)
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new("↔")
                    .color(text_color)
                    .size(13.0)
                    .strong(),
            )
        })
        .response
        .interact(egui::Sense::click());

    if resp.clicked() {
        ui.memory_mut(|m| {
            m.data.insert_temp(id.with("click_time"), current_time);
        });
        ui.ctx().request_repaint();
    }

    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("hover_state"), resp.hovered());
        m.data
            .insert_temp(id.with("active_state"), resp.is_pointer_button_down_on());
    });
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

pub const AUDIO_METER_WIDTH: f32 = 68.0;

pub fn segmented_audio_meter(
    ui: &mut Ui,
    id_source: &'static str,
    raw_fraction: f32,
    active: bool,
    updating: bool,
) {
    const HEIGHT: f32 = 13.0;
    const WIDTH: f32 = AUDIO_METER_WIDTH;
    const SAMPLES: usize = 20;
    const RENDER_POINTS: usize = 64;

    let id = ui.make_persistent_id(("audio_waveform_meter", id_source));
    let now = ui.ctx().input(|i| i.time);

    let raw_level = if updating && raw_fraction.is_finite() {
        raw_fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let target_amplitude = if raw_level < 0.015 {
        0.0
    } else {
        (raw_level.sqrt() * 1.5).clamp(0.0, 1.0)
    };

    let mut history = ui.memory(|m| {
        m.data
            .get_temp::<Vec<f32>>(id.with("history"))
            .unwrap_or_else(|| vec![0.0; SAMPLES])
    });
    if history.len() != SAMPLES {
        history.resize(SAMPLES, 0.0);
    }

    let last_sample_time =
        ui.memory(|m| m.data.get_temp::<f64>(id.with("last_time")).unwrap_or(now));

    if !updating {
        history.fill(0.0);
        ui.memory_mut(|m| {
            m.data.insert_temp(id.with("history"), history.clone());
            m.data.insert_temp(id.with("last_time"), now);
        });
    } else {
        let dt = (now - last_sample_time).clamp(0.0, 0.25);
        let sample_interval = 0.035;
        let mut steps = (dt / sample_interval).floor() as usize;

        if steps > 0 {
            if steps > SAMPLES {
                steps = SAMPLES;
            }
            let prev_val = history.last().copied().unwrap_or(0.0);
            for s in 1..=steps {
                let frac = s as f32 / steps as f32;
                let interp_level = prev_val + (target_amplitude - prev_val) * (0.65 * frac);
                history.push(interp_level);
                if history.len() > SAMPLES {
                    history.remove(0);
                }
            }
            ui.memory_mut(|m| {
                m.data.insert_temp(id.with("history"), history.clone());
                m.data.insert_temp(id.with("last_time"), now);
            });
        }
    }

    let max_in_history = history.iter().copied().fold(0.0_f32, f32::max);
    if updating && (max_in_history > 0.005 || target_amplitude > 0.005) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    }

    let (rect, _) = ui.allocate_exact_size(Vec2::new(WIDTH, HEIGHT), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let baseline = rect.center().y;
        let max_deviation = (HEIGHT * 0.5 - 0.8).max(1.0);

        let (base_color, sub_color, glow_color) = if !updating {
            (theme::border(), Color32::TRANSPARENT, Color32::TRANSPARENT)
        } else if active {
            (
                Color32::from_rgb(16, 185, 129),
                Color32::from_rgba_unmultiplied(16, 185, 129, 90),
                Color32::from_rgba_unmultiplied(16, 185, 129, 35),
            )
        } else {
            let primary = theme::primary();
            (
                primary,
                Color32::from_rgba_unmultiplied(primary.r(), primary.g(), primary.b(), 90),
                Color32::from_rgba_unmultiplied(primary.r(), primary.g(), primary.b(), 35),
            )
        };

        let anim_phase = now as f32 * 8.0;
        let mut main_points = Vec::with_capacity(RENDER_POINTS);
        let mut sub_points = Vec::with_capacity(RENDER_POINTS);

        for i in 0..RENDER_POINTS {
            let t = i as f32 / (RENDER_POINTS - 1) as f32;
            let x = rect.left() + t * rect.width();

            // Sample from rolling history envelope
            let sample_pos = t * (SAMPLES - 1) as f32;
            let idx0 = (sample_pos.floor() as usize).min(SAMPLES - 1);
            let idx1 = (idx0 + 1).min(SAMPLES - 1);
            let frac = sample_pos - sample_pos.floor();
            let smooth_frac = (1.0 - (frac * std::f32::consts::PI).cos()) * 0.5;
            let env = history[idx0] + (history[idx1] - history[idx0]) * smooth_frac;

            // Smooth Hann-like window taper at endpoints so wave gracefully terminates at baseline
            // sin(PI) can round slightly below zero; fractional powers must stay nonnegative.
            let window = (t * std::f32::consts::PI).sin().max(0.0).powf(0.75);

            // Wide, elegant fluid studio voice wave (2.4 cycles across full width instead of dense ripples)
            let tau = std::f32::consts::TAU;
            let wave_main = (t * 2.4 * tau - anim_phase).sin() * 0.78
                + (t * 4.8 * tau - anim_phase * 1.3).sin() * 0.22;
            let y_main = baseline + wave_main * env * window * max_deviation;
            main_points.push(egui::pos2(x, y_main));

            if max_in_history > 0.05 {
                let wave_sub = (t * 2.4 * tau - anim_phase + 1.2).sin() * 0.70
                    + (t * 4.8 * tau - anim_phase * 1.3 + 2.0).sin() * 0.20;
                let y_sub = baseline + wave_sub * env * window * (max_deviation * 0.60);
                sub_points.push(egui::pos2(x, y_sub));
            }
        }

        if max_in_history > 0.08 && glow_color != Color32::TRANSPARENT {
            painter.add(egui::Shape::line(
                main_points.clone(),
                Stroke::new(3.5, glow_color),
            ));
        }

        if !sub_points.is_empty() && sub_color != Color32::TRANSPARENT {
            painter.add(egui::Shape::line(sub_points, Stroke::new(1.2, sub_color)));
        }

        painter.add(egui::Shape::line(main_points, Stroke::new(1.8, base_color)));
    }
}

pub fn wavy_divider_black_shadow(ui: &mut Ui) {
    let available_width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available_width, 8.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let y_center = rect.center().y;
        let amplitude = 2.0;
        let wavelength = 12.0;
        let stroke_width = 1.5;

        let points_shadow: Vec<egui::Pos2> = (0..=(rect.width() as i32))
            .step_by(2)
            .map(|x| {
                let x_pos = rect.min.x + x as f32;
                let phase = (x as f32 / wavelength) * std::f32::consts::TAU;
                let y_pos = y_center + phase.sin() * amplitude + 0.8;
                egui::pos2(x_pos, y_pos)
            })
            .collect();

        let points_main: Vec<egui::Pos2> = (0..=(rect.width() as i32))
            .step_by(2)
            .map(|x| {
                let x_pos = rect.min.x + x as f32;
                let phase = (x as f32 / wavelength) * std::f32::consts::TAU;
                let y_pos = y_center + phase.sin() * amplitude;
                egui::pos2(x_pos, y_pos)
            })
            .collect();

        painter.add(egui::Shape::line(
            points_shadow,
            Stroke::new(stroke_width, Color32::from_black_alpha(35)),
        ));

        painter.add(egui::Shape::line(
            points_main,
            Stroke::new(stroke_width, Color32::from_rgb(15, 23, 42)),
        ));
    }
}

/// Paints a wavy divider along `y_seam` that visually clips scrollable content
/// above it to the sine curve: content reaches down into the wave troughs
/// (`y_seam`), while a curved triangle-strip mask hides everything below the
/// wave arches before stroking the shadowed wavy line on top.
///
/// Call this *after* rendering the scrollable content above the bottom panel so
/// the mask and wave stroke layer cleanly over the clipped edge.
pub fn paint_wavy_clip_divider(ui: &egui::Ui, x_range: egui::Rangef, y_seam: f32) {
    let width = x_range.span();
    if width <= 1.0 {
        return;
    }

    let amplitude = 2.0_f32;
    let wavelength = 12.0_f32;
    let stroke_width = 1.5_f32;
    let y_center = y_seam - amplitude;
    let clip_rect = egui::Rect::from_x_y_ranges(
        x_range,
        (y_center - amplitude - stroke_width)..=(y_seam + 2.0),
    );
    if !ui.is_rect_visible(clip_rect) {
        return;
    }

    let focused = ui.input(|i| i.focused);
    let backdrop = theme::content_backdrop(focused);
    let a = backdrop.a() as f32 / 255.0;
    // `Color32` stores premultiplied RGB, so composite directly over light Mica.
    let mica = 242.0_f32;
    let r = (backdrop.r() as f32 + mica * (1.0 - a)).round().min(255.0) as u8;
    let g = (backdrop.g() as f32 + mica * (1.0 - a)).round().min(255.0) as u8;
    let b = (backdrop.b() as f32 + mica * (1.0 - a)).round().min(255.0) as u8;
    let mask_color = Color32::from_rgb(r, g, b);

    let steps = (width.ceil() as usize).max(1);
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve((steps + 1) * 2);
    mesh.indices.reserve(steps * 6);

    let mut points_shadow = Vec::with_capacity(steps / 2 + 2);
    let mut points_main = Vec::with_capacity(steps / 2 + 2);

    for i in 0..=steps {
        let dx = (i as f32).min(width);
        let x = x_range.min + dx;
        let phase = (dx / wavelength) * std::f32::consts::TAU;
        let y = y_center + phase.sin() * amplitude;

        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(egui::pos2(x, y), mask_color);
        mesh.colored_vertex(egui::pos2(x, y_seam + 1.5), mask_color);
        if i > 0 {
            let prev = base - 2;
            mesh.add_triangle(prev, prev + 1, base);
            mesh.add_triangle(prev + 1, base + 1, base);
        }

        if i % 2 == 0 || i == steps {
            points_shadow.push(egui::pos2(x, y + 0.8));
            points_main.push(egui::pos2(x, y));
        }
    }

    let painter = ui.painter();
    painter.add(egui::Shape::mesh(mesh));
    painter.add(egui::Shape::line(
        points_shadow,
        Stroke::new(stroke_width, Color32::from_black_alpha(35)),
    ));
    painter.add(egui::Shape::line(
        points_main,
        Stroke::new(stroke_width, Color32::from_rgb(15, 23, 42)),
    ));
}

pub fn wavy_divider(ui: &mut Ui, color: Color32) {
    let available_width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available_width, 8.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let y_center = rect.center().y;
        let amplitude = 2.0;
        let wavelength = 12.0;
        let points: Vec<egui::Pos2> = (0..=(rect.width() as i32))
            .step_by(2)
            .map(|x| {
                let x_pos = rect.min.x + x as f32;
                let phase = (x as f32 / wavelength) * std::f32::consts::TAU;
                let y_pos = y_center + phase.sin() * amplitude;
                egui::pos2(x_pos, y_pos)
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(1.5, color)));
    }
}

pub fn section_heading(ui: &mut Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(15.0)
            .color(crate::ui::theme::text_strong())
            .strong(),
    );
    ui.add_space(8.0);
}

pub fn section<R>(ui: &mut Ui, title: &str, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    ui.push_id(title, |ui| {
        card(ui, |ui| {
            section_heading(ui, title);
            add_contents(ui)
        })
    })
    .inner
}

pub fn animated_button(ui: &mut Ui, text: &str) -> egui::Response {
    animated_button_enabled(ui, text, true)
}

/// Formats a byte count for display.
pub fn format_file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn animated_button_enabled(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    animated_button_enabled_with_id(ui, text, text, enabled)
}

pub fn animated_button_enabled_with_id(
    ui: &mut Ui,
    id_source: impl egui::AsIdSalt,
    text: &str,
    enabled: bool,
) -> egui::Response {
    let id = ui.make_persistent_id(id_source);
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        id.with("anim_hover"),
        is_hovered && enabled,
    );
    let active_factor = crate::ui::animation::AnimationSystem::active(
        ui.ctx(),
        id.with("anim_active"),
        is_active && enabled,
    );

    let current_time = ui.ctx().input(|i| i.time);
    let click_time = ui.memory(|m| m.data.get_temp::<f64>(id.with("click_time")).unwrap_or(0.0));
    let elapsed = (current_time - click_time) as f32;
    let click_duration = crate::ui::animation::AnimationSystem::primary_click_duration(ui.ctx());
    let is_animating_click = elapsed >= 0.0 && elapsed < click_duration;
    let click_factor = if is_animating_click {
        ui.ctx().request_repaint();
        let t = (elapsed / click_duration).clamp(0.0, 1.0);
        (1.0 - crate::ui::animation::AnimationSystem::ease_out_cubic(t)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());

    let fill = if is_hand_drawn {
        if enabled {
            let hover_bg = theme::surface_control_hover();
            let active_bg = theme::surface_control_active();
            let bg = crate::ui::animation::AnimationSystem::lerp_color(
                Color32::TRANSPARENT,
                hover_bg,
                hover_factor,
            );
            crate::ui::animation::AnimationSystem::lerp_color(bg, active_bg, active_factor)
        } else {
            Color32::TRANSPARENT
        }
    } else if enabled {
        let hover_bg = theme::surface_control_hover();
        crate::ui::animation::AnimationSystem::lerp_color(
            theme::surface_control(),
            hover_bg,
            hover_factor,
        )
    } else {
        theme::surface_control()
    };

    let text_color = if enabled {
        let base = crate::ui::animation::AnimationSystem::lerp_color(
            theme::text_strong(),
            theme::primary(),
            hover_factor,
        );
        let base = crate::ui::animation::AnimationSystem::lerp_color(
            base,
            theme::primary_dark(),
            active_factor,
        );
        crate::ui::animation::AnimationSystem::lerp_color(base, theme::primary_dark(), click_factor)
    } else {
        crate::ui::theme::text_weak()
    };

    let stroke = if is_hand_drawn {
        Stroke::NONE
    } else if enabled {
        let stroke_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::border(),
            theme::primary(),
            hover_factor * 0.4,
        );
        Stroke::new(1.0, stroke_color)
    } else {
        Stroke::new(1.0, theme::border())
    };

    let corner_radius = if is_hand_drawn {
        CornerRadius::ZERO
    } else {
        CornerRadius::same(8)
    };

    let natural = egui::WidgetText::from(egui::RichText::new(text).size(13.0).strong())
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Body,
        )
        .size()
        + egui::vec2(28.0 + 2.0 * stroke.width, 14.0 + 2.0 * stroke.width);
    let size = egui::vec2(
        natural.x.min(ui.max_rect().width()),
        natural.y.max(ui.spacing().interact_size.y),
    );
    let resp = ui
        .allocate_ui(size, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(corner_radius)
                    .inner_margin(Margin::symmetric(14, 7))
                    .shadow(egui::Shadow::NONE)
                    .show(ui, |ui| {
                        ui.set_min_height(
                            (ui.spacing().interact_size.y - 14.0 - 2.0 * stroke.width).max(0.0),
                        );
                        ui.label(
                            egui::RichText::new(text)
                                .color(text_color)
                                .size(13.0)
                                .strong(),
                        );
                    })
                    .response
                    .interact(egui::Sense::click())
            })
            .inner
        })
        .inner;

    if is_hand_drawn && enabled && (hover_factor > 0.01 || active_factor > 0.01) {
        let line_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::border(),
            theme::primary(),
            hover_factor,
        );
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            id.with("hand_drawn_btn_bottom"),
            resp.rect,
            Stroke::new(1.3, line_color),
        );
    }

    if resp.clicked() {
        ui.memory_mut(|m| {
            m.data.insert_temp(id.with("click_time"), current_time);
        });
        ui.ctx().request_repaint();
    }

    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("hover_state"), resp.hovered());
        m.data
            .insert_temp(id.with("active_state"), resp.is_pointer_button_down_on());
    });
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui_director::egui::button_response(ui, id, text, enabled, resp)
}

pub fn primary_button(ui: &mut Ui, text: &str) -> egui::Response {
    primary_button_enabled(ui, text, true)
}

pub fn primary_button_enabled(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    primary_button_enabled_with_id(ui, text, text, enabled)
}

pub fn primary_button_enabled_with_id(
    ui: &mut Ui,
    id_source: impl egui::AsIdSalt,
    text: &str,
    enabled: bool,
) -> egui::Response {
    let id = ui.make_persistent_id(id_source);
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        id.with("anim_hover"),
        is_hovered && enabled,
    );
    let active_factor = crate::ui::animation::AnimationSystem::active(
        ui.ctx(),
        id.with("anim_active"),
        is_active && enabled,
    );

    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());
    let primary_rgb = theme::primary();
    let (fill, stroke, text_color) = if is_hand_drawn {
        let base_fill = Color32::TRANSPARENT;
        let hover_fill = theme::surface_control_hover();
        let active_fill = theme::surface_control_active();
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(base_fill, hover_fill, hover_factor);
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(fill, active_fill, active_factor);
        let text_color = if enabled {
            crate::ui::animation::AnimationSystem::lerp_color(
                theme::primary_dark(),
                theme::primary(),
                hover_factor,
            )
        } else {
            crate::ui::theme::text_weak()
        };
        (fill, Stroke::NONE, text_color)
    } else if enabled {
        let base = theme::primary();
        let hover_fill = Color32::from_rgb(66, 140, 252);
        let active_fill = theme::primary_dark();
        let current_fill = crate::ui::animation::AnimationSystem::lerp_color(
            base,
            hover_fill,
            hover_factor,
        );
        let current_fill = crate::ui::animation::AnimationSystem::lerp_color(
            current_fill,
            active_fill,
            active_factor,
        );
        (current_fill, Stroke::NONE, Color32::WHITE)
    } else {
        (
            theme::surface_control().gamma_multiply(0.72),
            Stroke::NONE,
            crate::ui::theme::text_weak(),
        )
    };

    let corner_radius = if is_hand_drawn {
        CornerRadius::ZERO
    } else {
        CornerRadius::same(8)
    };

    let label = egui::RichText::new(text)
        .color(text_color)
        .size(13.0)
        .strong();
    let label_size = egui::WidgetText::from(label.clone())
        .into_galley(
            ui,
            None,
            (ui.available_width() - 28.0 - 2.0 * stroke.width).max(0.0),
            egui::TextStyle::Body,
        )
        .size();
    let content_size = egui::vec2(
        label_size.x,
        label_size
            .y
            .max(ui.spacing().interact_size.y - 12.0 - 2.0 * stroke.width),
    );

    let primary_shadow = if !is_hand_drawn && enabled {
        theme::shadow_accent(primary_rgb, hover_factor, active_factor)
    } else {
        egui::Shadow::NONE
    };
    let resp = ui
        .add_enabled_ui(enabled, |ui| {
            Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(corner_radius)
                .inner_margin(Margin::symmetric(14, 6))
                .shadow(primary_shadow)
                .show(ui, |ui| {
                    ui.add_sized(content_size, egui::Label::new(label));
                })
                .response
                .interact(egui::Sense::click())
        })
        .inner;

    if is_hand_drawn && enabled && (hover_factor > 0.01 || active_factor > 0.01) {
        let line_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::border(),
            theme::primary(),
            hover_factor,
        );
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            id.with("primary_btn_line"),
            resp.rect,
            Stroke::new(1.3, line_color),
        );
    }

    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("hover_state"), resp.hovered());
        m.data
            .insert_temp(id.with("active_state"), resp.is_pointer_button_down_on());
    });
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui_director::egui::button_response(ui, id, text, enabled, resp)
}

pub fn secondary_button(ui: &mut Ui, text: &str) -> egui::Response {
    secondary_button_enabled(ui, text, true)
}

pub fn secondary_button_enabled(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let id = ui.make_persistent_id(text);
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        id.with("anim_hover"),
        is_hovered && enabled,
    );
    let active_factor = crate::ui::animation::AnimationSystem::active(
        ui.ctx(),
        id.with("anim_active"),
        is_active && enabled,
    );

    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());
    let (fill, stroke, text_color) = if is_hand_drawn {
        let base_fill = Color32::TRANSPARENT;
        let hover_fill = theme::surface_control_hover();
        let active_fill = theme::surface_control_active();
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(base_fill, hover_fill, hover_factor);
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(fill, active_fill, active_factor);
        let text_color = if enabled {
            crate::ui::animation::AnimationSystem::lerp_color(
                theme::text_strong(),
                theme::primary_dark(),
                hover_factor * 0.7 + active_factor * 0.3,
            )
        } else {
            crate::ui::theme::text_weak()
        };
        (fill, Stroke::NONE, text_color)
    } else if enabled {
        let base_fill = theme::surface_control();
        let hover_fill = theme::surface_control_hover();
        let active_fill = theme::surface_control_active();
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(base_fill, hover_fill, hover_factor);
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(fill, active_fill, active_factor);

        let text_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::text_strong(),
            theme::primary_dark(),
            hover_factor * 0.7 + active_factor * 0.3,
        );
        (fill, Stroke::NONE, text_color)
    } else {
        (
            theme::surface_control().gamma_multiply(0.72),
            Stroke::NONE,
            crate::ui::theme::text_weak(),
        )
    };

    let corner_radius = if is_hand_drawn {
        CornerRadius::ZERO
    } else {
        CornerRadius::same(8)
    };

    let secondary_shadow = if !is_hand_drawn && enabled {
        theme::shadow_control(hover_factor, active_factor)
    } else {
        egui::Shadow::NONE
    };
    let resp = ui
        .add_enabled_ui(enabled, |ui| {
            Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(corner_radius)
                .inner_margin(Margin::symmetric(14, 6))
                .shadow(secondary_shadow)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(text)
                                .color(text_color)
                                .size(13.0)
                                .strong(),
                        )
                        .extend(),
                    );
                })
                .response
                .interact(egui::Sense::click())
        })
        .inner;

    if is_hand_drawn && enabled && (hover_factor > 0.01 || active_factor > 0.01) {
        let stroke_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::border(),
            theme::primary(),
            hover_factor,
        );
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            id.with("sec_btn_line"),
            resp.rect,
            Stroke::new(1.3, stroke_color),
        );
    }

    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("hover_state"), resp.hovered());
        m.data
            .insert_temp(id.with("active_state"), resp.is_pointer_button_down_on());
    });
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui_director::egui::button_response(ui, id, text, enabled, resp)
}

pub fn combobox_ui<R>(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    selected_text: impl Into<String>,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    combobox_ui_with_width(ui, id_salt, selected_text, None, add_contents)
}

pub fn combobox_ui_with_width<R>(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    selected_text: impl Into<String>,
    width: Option<f32>,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    combobox_ui_with_close_behavior(
        ui,
        id_salt,
        selected_text,
        width,
        egui::PopupCloseBehavior::CloseOnClick,
        add_contents,
    )
}

/// Dropdowns containing text editors must stay open while those editors are used.
pub fn combobox_ui_with_close_behavior<R>(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    selected_text: impl Into<String>,
    width: Option<f32>,
    close_behavior: egui::PopupCloseBehavior,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let is_hand_drawn = crate::ui::theme::is_hand_drawn(ui.ctx());
    let combo_id = ui.make_persistent_id(&id_salt);
    let selected_text = selected_text.into();
    let selected_str = selected_text.clone();
    let control_width = crate::ui::layout::control_width(ui, &selected_text, width, 96.0, 240.0);

    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(combo_id.with("hover_state"))
            .unwrap_or(false)
    });
    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        combo_id.with("anim_hover"),
        is_hovered,
    );

    let inner_resp = ui.allocate_ui_with_layout(
        egui::vec2(control_width, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            if is_hand_drawn {
                ui.style_mut().visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.hovered.bg_fill =
                    crate::ui::theme::surface_control_hover();
                ui.style_mut().visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.active.bg_fill =
                    crate::ui::theme::surface_control_active();
                ui.style_mut().visuals.widgets.open.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.open.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.inactive.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.hovered.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.active.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.open.corner_radius = egui::CornerRadius::ZERO;
                ui.spacing_mut().button_padding = egui::vec2(6.0, 4.0);
            }

            let combo = egui::ComboBox::from_id_salt(&id_salt)
                .selected_text(
                    egui::RichText::new(selected_text)
                        .size(12.0)
                        .color(crate::ui::theme::text_strong()),
                )
                .width(control_width)
                .close_behavior(close_behavior)
                .truncate();

            combo.show_ui(ui, add_contents)
        },
    );

    let mut resp = inner_resp.inner;
    resp.response = resp.response.on_hover_text(&selected_str);
    ui_director::egui::record_combobox(
        ui,
        combo_id,
        &selected_str,
        &selected_str,
        std::iter::empty(),
        &resp.response,
    );
    let hovered = resp.response.hovered() || resp.response.is_pointer_button_down_on();
    ui.memory_mut(|m| {
        m.data.insert_temp(combo_id.with("hover_state"), hovered);
    });

    if is_hand_drawn {
        let stroke_color = crate::ui::animation::AnimationSystem::lerp_color(
            crate::ui::theme::border(),
            crate::ui::theme::primary(),
            hover_factor,
        );
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            combo_id.with("bottom_line"),
            resp.response.rect,
            egui::Stroke::new(1.3, stroke_color),
        );
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    resp
}

/// Native-looking controls share registration and keep their normal click handlers.
pub fn button(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    let text = text.into();
    let label = text.text().to_owned();
    let response = ui.button(text);
    ui_director::egui::Control::button(&label).response(ui, response)
}

pub fn selectable_label(
    ui: &mut Ui,
    selected: bool,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    let text = text.into();
    let label = text.text().to_owned();
    let response = ui.selectable_label(selected, text);
    use ui_director::egui::{Control, ElementKind, ElementValue};
    Control::new(&label, ElementKind::Button, ElementValue::Bool(selected)).response(ui, response)
}

pub fn selectable_value<T: PartialEq>(
    ui: &mut Ui,
    current: &mut T,
    value: T,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    let mut response = selectable_label(ui, *current == value, text);
    if response.clicked() && *current != value {
        *current = value;
        response.mark_changed();
    }
    response
}

/// Searchable choices shared by dropdowns and nested menus.
pub fn searchable_options<T: PartialEq + Clone>(
    ui: &mut Ui,
    search_id: egui::Id,
    selected: &mut T,
    options: &[(T, String)],
) -> bool {
    let mut changed = false;
    let is_more_than_3 = options.len() > 3;

    let mut search_query = if is_more_than_3 {
        ui.memory(|m| m.data.get_temp::<String>(search_id).unwrap_or_default())
    } else {
        String::new()
    };

    if is_more_than_3 {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            let te = egui::TextEdit::singleline(&mut search_query)
                .hint_text("Search...")
                .desired_width(130.0)
                .margin(Margin::symmetric(6, 4));
            text_edit_ui(ui, search_id.with("inner_search_edit"), te);
            ui.add_space(2.0);
        });
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(2.0);

        ui.memory_mut(|m| m.data.insert_temp(search_id, search_query.clone()));
    }

    let query_lower = search_query.trim().to_lowercase();
    let mut match_count = 0;

    for (val, label) in options {
        if !query_lower.is_empty() && !label.to_lowercase().contains(&query_lower) {
            continue;
        }
        match_count += 1;
        if selectable_value(ui, selected, val.clone(), label).clicked() {
            changed = true;
            ui.close();
            if is_more_than_3 {
                ui.memory_mut(|m| m.data.insert_temp(search_id, String::new()));
            }
        }
    }

    if is_more_than_3 && match_count == 0 {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("No matching items")
                .size(12.0)
                .color(crate::ui::theme::text_weak()),
        );
        ui.add_space(4.0);
    }
    changed
}

pub fn searchable_combobox<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    selected_text: impl Into<String>,
    selected: &mut T,
    options: &[(T, String)],
) -> bool {
    searchable_combobox_with_width(ui, id, selected_text, selected, options, None)
}

pub fn searchable_combobox_with_width<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    selected_text: impl Into<String>,
    selected: &mut T,
    options: &[(T, String)],
    width: Option<f32>,
) -> bool {
    searchable_combobox_with_options(ui, id, selected_text, selected, options, width, true)
}

pub fn searchable_combobox_with_options<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    selected_text: impl Into<String>,
    selected: &mut T,
    options: &[(T, String)],
    width: Option<f32>,
    frame: bool,
) -> bool {
    let is_hand_drawn = crate::ui::theme::is_hand_drawn(ui.ctx());
    let combo_id = ui.make_persistent_id(&id);
    let search_id = combo_id.with("combo_search");
    let selected_text = selected_text.into();
    let control_width = crate::ui::layout::control_width(ui, &selected_text, width, 96.0, 240.0);

    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(combo_id.with("hover_state"))
            .unwrap_or(false)
    });
    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        combo_id.with("anim_hover"),
        is_hovered,
    );

    let mut changed = false;
    let inner_resp = ui.allocate_ui_with_layout(
        egui::vec2(control_width, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            if is_hand_drawn && frame {
                ui.style_mut().visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.hovered.bg_fill =
                    crate::ui::theme::surface_control_hover();
                ui.style_mut().visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.active.bg_fill =
                    crate::ui::theme::surface_control_active();
                ui.style_mut().visuals.widgets.open.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.open.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.inactive.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.hovered.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.active.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.open.corner_radius = egui::CornerRadius::ZERO;
                ui.spacing_mut().button_padding = egui::vec2(6.0, 4.0);
            } else if !frame {
                ui.style_mut().visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.hovered.bg_fill =
                    crate::ui::theme::surface_control_hover();
                ui.style_mut().visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.active.bg_fill =
                    crate::ui::theme::surface_control_active();
                ui.style_mut().visuals.widgets.open.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.open.bg_fill = egui::Color32::TRANSPARENT;
                ui.spacing_mut().button_padding = egui::vec2(4.0, 2.0);
            }

            let combo = egui::ComboBox::from_id_salt(&id)
                .selected_text(
                    egui::RichText::new(&selected_text)
                        .size(12.0)
                        .color(crate::ui::theme::text_strong()),
                )
                .width(control_width)
                .truncate()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);

            combo.show_ui(ui, |ui| {
                changed |= searchable_options(ui, search_id, selected, options);
            })
        },
    );

    let resp = inner_resp.inner;
    if let Some(target_text) = ui_director::egui::record_combobox(
        ui,
        combo_id,
        &selected_text,
        &selected_text,
        options.iter().map(|(_, label)| label.clone()),
        &resp.response,
    ) {
        for (val, label) in options {
            if label == &target_text {
                *selected = val.clone();
                changed = true;
                break;
            }
        }
    }
    let hovered = resp.response.hovered() || resp.response.is_pointer_button_down_on();
    ui.memory_mut(|m| {
        m.data.insert_temp(combo_id.with("hover_state"), hovered);
    });

    if is_hand_drawn && frame {
        let stroke_color = crate::ui::animation::AnimationSystem::lerp_color(
            crate::ui::theme::border(),
            crate::ui::theme::primary(),
            hover_factor,
        );
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            combo_id.with("bottom_line"),
            resp.response.rect,
            egui::Stroke::new(1.3, stroke_color),
        );
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    changed
}

pub fn search_bar(ui: &mut Ui, query: &mut String, hint: &str) -> bool {
    let label = if hint.is_empty() { "search" } else { hint };
    labeled_search_bar(ui, query, hint, label, "Clear search")
}

pub fn labeled_search_bar(
    ui: &mut Ui,
    query: &mut String,
    hint: &str,
    label: &str,
    clear_label: &str,
) -> bool {
    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());
    let id = ui.make_persistent_id("search_bar_comp");
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let hover_factor =
        crate::ui::animation::AnimationSystem::hover(ui.ctx(), id.with("anim_hover"), is_hovered);
    let mut changed = false;
    let has_query = !query.is_empty();

    let frame = if is_hand_drawn {
        Frame::new()
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::ZERO)
            .inner_margin(Margin::symmetric(8, 6))
    } else {
        Frame::new()
            .fill(theme::surface_control())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(theme::container_radius(12))
            .inner_margin(Margin::symmetric(12, 8))
    };

    let content_height = (ui.spacing().interact_size.y - frame.total_margin().sum().y)
        .max(ui.text_style_height(&egui::TextStyle::Body));
    let was_focused = ui.memory(|m| m.data.get_temp::<bool>(id.with("focused")).unwrap_or(false));
    let inner_resp = frame.show(ui, |ui| {
        ui.spacing_mut().interact_size.y = content_height;
        ui.horizontal(|ui| {
            let icon_size = Vec2::splat(16.0);
            let icon_tint = if was_focused {
                theme::primary()
            } else {
                ui.visuals().weak_text_color()
            };
            ui.add(
                egui::Image::new(egui::include_image!("../../resources/icons/search.svg"))
                    .fit_to_exact_size(icon_size)
                    .tint(icon_tint),
            );
            let clear_width = if has_query {
                24.0 + ui.spacing().item_spacing.x
            } else {
                0.0
            };
            let text_frame = Frame::new()
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::ZERO)
                .inner_margin(Margin::ZERO);
            let response = ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text(hint)
                    .align(egui::Align2::LEFT_CENTER)
                    .frame(text_frame)
                    .margin(Margin::symmetric(0, 0))
                    .desired_width((ui.available_width() - clear_width).max(0.0)),
            );
            if response.changed() {
                changed = true;
            }
            if has_query {
                let clear_icon = egui::Image::new(crate::ui::icon!("x.svg"))
                    .fit_to_exact_size(icon_size)
                    .tint(ui.visuals().text_color());
                let clear = ui
                    .add_sized(
                        [24.0, content_height],
                        egui::Button::image(clear_icon).frame(false),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                clear.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), clear_label)
                });
                if ui_director::egui::Control::button(clear_label)
                    .response(ui, clear)
                    .on_hover_text(clear_label)
                    .clicked()
                {
                    query.clear();
                    response.request_focus();
                    changed = true;
                }
            }
            response
        })
        .inner
    });

    let rect = inner_resp.response.rect;
    let has_focus = inner_resp.inner.has_focus();
    let hovered = inner_resp.response.hovered() || inner_resp.inner.hovered();
    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("focused"), has_focus);
        m.data
            .insert_temp(id.with("hover_state"), hovered || has_focus);
    });

    if is_hand_drawn {
        let stroke_color = if has_focus {
            theme::primary()
        } else {
            crate::ui::animation::AnimationSystem::lerp_color(
                theme::border(),
                theme::primary(),
                hover_factor,
            )
        };
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            id.with("bottom_line"),
            rect,
            Stroke::new(if has_focus { 1.5 } else { 1.3 }, stroke_color),
        );
    }

    if let Some(new_query) =
        ui_director::egui::record_text_input(ui, id, label, query, true, inner_resp.inner.rect)
    {
        *query = new_query;
        changed = true;
    }

    changed
}

pub fn input_field(ui: &mut Ui, text: &mut String, hint: &str) -> egui::Response {
    let edit = egui::TextEdit::singleline(text)
        .hint_text(hint)
        .margin(egui::vec2(8.0, 6.0))
        .desired_width(ui.available_width());
    let id_salt = ui.next_auto_id().with("input_field");
    let id = ui.make_persistent_id(&id_salt);
    let mut resp = text_edit_ui(ui, id_salt, edit);
    if let Some(new_text) = ui_director::egui::record_text_input(
        ui,
        id,
        if hint.is_empty() { "input" } else { hint },
        text,
        true,
        resp.rect,
    ) {
        *text = new_text;
        resp.mark_changed();
    }
    resp
}

pub fn error_notice(ui: &mut Ui, language: crate::i18n::UiLanguage, details: &str) {
    dismissible_error_notice(ui, language, details);
}

pub fn dismissible_error_notice(
    ui: &mut Ui,
    language: crate::i18n::UiLanguage,
    details: &str,
) -> bool {
    error_dialog(
        ui.ctx(),
        ui.make_persistent_id("error_notice"),
        language,
        details,
    )
}

pub fn error_dialog(
    ctx: &egui::Context,
    id: egui::Id,
    language: crate::i18n::UiLanguage,
    details: &str,
) -> bool {
    // Persistent errors can be acknowledged; a new failure after recovery opens again.
    let frame = ctx.cumulative_frame_nr();
    let (previous, mut dismissed, last_frame) =
        ctx.data_mut(|data| data.get_temp::<(String, bool, u64)>(id).unwrap_or_default());
    if previous != details || frame > last_frame + 1 {
        dismissed = false;
    }
    let acknowledged_id = egui::Id::unique("acknowledged_error");
    if ctx
        .data(|data| data.get_temp::<(String, u64)>(acknowledged_id))
        .is_some_and(|(message, seen)| message == details && frame <= seen + 1)
    {
        dismissed = true;
    }
    let pass = ctx.cumulative_pass_nr();
    let presented_id = egui::Id::unique("error_presented_pass");
    if !dismissed && ctx.data(|data| data.get_temp::<u64>(presented_id)) != Some(pass) {
        ctx.data_mut(|data| data.insert_temp(presented_id, pass));
        let mut modal = crate::ui::modal::ModalDialog::error(language, details, None);
        modal.render_with_id(ctx, language, id);
        dismissed = !modal.open;
    }
    ctx.data_mut(|data| {
        data.insert_temp(id, (details.to_owned(), dismissed, frame));
        if dismissed {
            data.insert_temp(acknowledged_id, (details.to_owned(), frame));
        }
    });
    dismissed
}

pub fn error_actions(ui: &mut Ui, language: crate::i18n::UiLanguage, details: &str) {
    error_actions_with_log(ui, language, details, None);
}

pub(crate) fn error_actions_with_log(
    ui: &mut Ui,
    language: crate::i18n::UiLanguage,
    details: &str,
    log: Option<&str>,
) {
    let report = crate::ui::error_report::for_error(ui.ctx(), details, log);
    let report = report.0.lock();
    let response = copy_button(ui, crate::i18n::tr(language, "Copy"));
    egui::Popup::from_toggle_button_response(&response).show(|ui| {
        ui.set_min_width(148.0);
        if selectable_label(ui, false, crate::i18n::tr(language, "Copy error")).clicked() {
            ui.ctx().copy_text(details.to_owned());
            ui.close();
        }
        ui.add_enabled_ui(!report.collecting, |ui| {
            if selectable_label(ui, false, crate::i18n::tr(language, "Copy full log")).clicked() {
                ui.ctx().copy_text(report.text.clone());
                ui.close();
            }
        });
        if report.collecting {
            ui.spinner();
        }
    });
    Frame::new()
        .fill(theme::surface_control())
        .stroke(Stroke::new(1.0, theme::border()))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.add(
                    egui::Image::new(egui::include_image!("../../resources/icons/github.svg"))
                        .fit_to_exact_size(Vec2::splat(13.0))
                        .tint(theme::primary_dark()),
                );
                ui.hyperlink_to(
                    egui::RichText::new(format!(
                        "{} ↗",
                        crate::i18n::tr(language, "GitHub Issues")
                    ))
                    .size(12.0)
                    .strong()
                    .color(theme::primary_dark()),
                    &report.issue_url,
                );
            });
        });
}

pub fn validation_notice(ui: &mut Ui, language: crate::i18n::UiLanguage, details: &str) {
    Frame::new()
        .fill(theme::panel_fill(ui.ctx(), theme::surface_subtle()))
        .stroke(Stroke::new(1.0, crate::ui::theme::danger()))
        .corner_radius(theme::container_radius(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(details).color(crate::ui::theme::danger()));
                if copy_button(ui, crate::i18n::tr(language, "Copy details")).clicked() {
                    ui.ctx().copy_text(details.to_owned());
                }
            });
        });
}

/// Shared source-language picker; only translation exposes bidirectional routing.
pub fn source_language_selector(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    source: &mut String,
    available: xrtranslate_engine::language::LanguageSet,
    bidirectional: bool,
    language: crate::i18n::UiLanguage,
) -> bool {
    source_language_selector_inner(ui, id, source, available, bidirectional, false, language)
}

fn source_language_selector_inner(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    source: &mut String,
    available: xrtranslate_engine::language::LanguageSet,
    bidirectional: bool,
    allow_asr_only: bool,
    language: crate::i18n::UiLanguage,
) -> bool {
    let tr = |label| crate::i18n::tr(language, label).to_string();
    let mut options = vec![("auto".to_owned(), tr("Auto Detect"))];
    if bidirectional {
        options.push(("auto-pair".to_owned(), tr("Auto (bidirectional)")));
    }
    if allow_asr_only {
        options.push(("asr-only".to_owned(), tr("Input only (ASR)")));
    }
    options.extend(
        available
            .iter()
            .map(|item| (item.code().to_owned(), tr(item.name()))),
    );
    let selected = options
        .iter()
        .find(|(code, _)| code == source)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| {
            if source == "auto-pair" {
                tr("Auto (bidirectional)")
            } else {
                crate::language_label(language, source).to_owned()
            }
        });
    searchable_combobox(ui, id, selected, source, &options)
}

pub fn translation_language_selector(
    ui: &mut Ui,
    id: &str,
    source: &mut String,
    target: &mut String,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    language: crate::i18n::UiLanguage,
) -> bool {
    translation_language_selector_inner(ui, id, source, target, None, false, capabilities, language)
}

/// Reuses the host route controls while leaving the fixed extra output unchanged.
pub fn translation_primary_language_selector(
    ui: &mut Ui,
    id: &str,
    source: &mut String,
    target: &mut String,
    additional_target: Option<&str>,
    asr_only: &mut bool,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    language: crate::i18n::UiLanguage,
) -> bool {
    let mut additional_target = additional_target.map(str::to_owned);
    translation_language_selector_inner(
        ui,
        id,
        source,
        target,
        Some((&mut additional_target, asr_only)),
        false,
        capabilities,
        language,
    )
}

/// The host's output options extend the same language rules used by task plugins.
pub fn translation_language_selector_with_options(
    ui: &mut Ui,
    id: &str,
    source: &mut String,
    target: &mut String,
    additional_target: &mut Option<String>,
    asr_only: &mut bool,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    language: crate::i18n::UiLanguage,
) -> bool {
    translation_language_selector_inner(
        ui,
        id,
        source,
        target,
        Some((additional_target, asr_only)),
        true,
        capabilities,
        language,
    )
}

fn additional_language_options(
    source: &str,
    target: &str,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
) -> xrtranslate_engine::language::LanguageSet {
    let source_language = xrtranslate_engine::language::SupportedLanguage::parse(source);
    xrtranslate_engine::language::LanguageSet::matching(|language| {
        Some(language) != source_language
            && capabilities
                .select_with_options(source, target, Some(language.code()), false)
                .is_ok()
    })
}

fn primary_language_capabilities(
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    additional_target: Option<&str>,
) -> xrtranslate_engine::language::LanguageCapabilities {
    let Some(additional) =
        additional_target.and_then(xrtranslate_engine::language::SupportedLanguage::parse)
    else {
        return capabilities;
    };
    xrtranslate_engine::language::LanguageCapabilities {
        translation: Some(xrtranslate_engine::language::LanguageSet::matching(
            |language| language != additional && capabilities.targets().contains(language),
        )),
        ..capabilities
    }
}

#[derive(Clone)]
struct AdditionalLanguageOptionsCache {
    source: String,
    target: String,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    available: xrtranslate_engine::language::LanguageSet,
}

fn cached_additional_language_options(
    ui: &Ui,
    id: &str,
    source: &str,
    target: &str,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
) -> xrtranslate_engine::language::LanguageSet {
    let key = ui.make_persistent_id((id, "additional_language_options"));
    ui.data_mut(|data| {
        if let Some(cache) = data.get_temp::<AdditionalLanguageOptionsCache>(key)
            && cache.source == source
            && cache.target == target
            && cache.capabilities == capabilities
        {
            return cache.available;
        }
        let available = additional_language_options(source, target, capabilities);
        data.insert_temp(
            key,
            AdditionalLanguageOptionsCache {
                source: source.to_owned(),
                target: target.to_owned(),
                capabilities,
                available,
            },
        );
        available
    })
}

fn translation_language_selector_inner(
    ui: &mut Ui,
    id: &str,
    source: &mut String,
    target: &mut String,
    mut output_options: Option<(&mut Option<String>, &mut bool)>,
    show_additional: bool,
    capabilities: xrtranslate_engine::language::LanguageCapabilities,
    language: crate::i18n::UiLanguage,
) -> bool {
    let tr = |label| crate::i18n::tr(language, label).to_string();
    let label = |code: &str| crate::language_label(language, code).to_string();
    let primary_capabilities = primary_language_capabilities(
        capabilities,
        output_options
            .as_ref()
            .and_then(|(additional, _)| additional.as_deref()),
    );
    let asr_only = output_options.as_ref().is_some_and(|(_, asr)| **asr);
    let mut input = if asr_only {
        "asr-only".to_owned()
    } else if source == "auto" && target.contains(',') {
        "auto-pair".to_owned()
    } else {
        source.clone()
    };
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        if source_language_selector_inner(
            ui,
            format!("{id}_source"),
            &mut input,
            primary_capabilities.sources(),
            primary_capabilities
                .change_input("auto", target, true)
                .is_ok(),
            output_options.is_some(),
            language,
        ) {
            if input == "asr-only" {
                if let Some((_, asr)) = output_options.as_mut() {
                    **asr = true;
                }
                changed = true;
            } else {
                let pair = input == "auto-pair";
                let next_source = if pair { "auto" } else { &input };
                if let Ok(selection) = primary_capabilities.change_input(next_source, target, pair)
                {
                    (*source, *target) = selection.wire();
                    if let Some((_, asr)) = output_options.as_mut() {
                        **asr = false;
                    }
                    changed = true;
                }
            }
        }
        if output_options.as_ref().is_some_and(|(_, asr)| **asr) {
            changed |= source_language_selector(
                ui,
                format!("{id}_recognition_source"),
                source,
                capabilities.recognition_sources(),
                false,
                language,
            );
            return;
        }
        let pair = source == "auto" && target.contains(',');
        if pair && ui.available_width() < 390.0 {
            ui.end_row();
        }
        if source != "auto"
            && ui
                .push_id(id, |ui| {
                    swap_capsule_button(ui, primary_capabilities.select(target, source).is_ok())
                        .clicked()
                })
                .inner
        {
            std::mem::swap(source, target);
            changed = true;
        }
        let available = if pair {
            primary_capabilities.sources()
        } else {
            primary_capabilities.targets()
        };
        let mut targets: Vec<String> = target.split(',').map(str::to_owned).collect();
        for index in 0..targets.len() {
            if pair {
                if index > 0 {
                    ui.label("↔");
                }
            } else if index > 0 {
                ui.label("→");
            }
            let options: Vec<_> = available
                .iter()
                .filter(|item| {
                    if pair {
                        targets.iter().enumerate().all(|(other, code)| {
                            other == index || !crate::languages_conflict(item.code(), code)
                        })
                    } else {
                        item.code() != source
                    }
                })
                .map(|item| (item.code().to_owned(), tr(item.name())))
                .collect();
            let target_width = if pair && ui.available_width() < 420.0 {
                Some(((ui.available_width() - 40.0) / targets.len() as f32).clamp(96.0, 160.0))
            } else {
                None
            };
            if searchable_combobox_with_width(
                ui,
                format!("{id}_target_{index}"),
                label(&targets[index]),
                &mut targets[index],
                &options,
                target_width,
            ) {
                *target = targets.join(",");
                changed = true;
            }
        }
    });
    let asr_only = output_options.as_ref().is_some_and(|(_, asr)| **asr);
    if let Some((additional, _)) = output_options.as_mut() {
        if show_additional && !asr_only {
            let available =
                cached_additional_language_options(ui, id, source, target, capabilities);
            // Track whether any popup (e.g. the source/target ComboBox directly above)
            // was open on the previous frame so a click-outside dismissal never falls
            // through and accidentally toggles "Fixed extra language".
            let popup_guard_id = ui.make_persistent_id((id, "popup_open_prev_frame"));
            let popup_open_now = egui::Popup::is_any_open(ui.ctx());
            let popup_open_prev = ui.ctx().data(|d| d.get_temp::<bool>(popup_guard_id).unwrap_or(false));
            ui.ctx().data_mut(|d| d.insert_temp(popup_guard_id, popup_open_now));
            let block_click_through = popup_open_now || popup_open_prev;

            ui.push_id((id, "fixed_extra_row"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut enabled = additional.is_some();
                    let response = ui
                        .add_enabled_ui((enabled || !available.is_empty()) && !block_click_through, |ui| {
                            checkbox(ui, &mut enabled, tr("Fixed extra language"))
                        })
                        .inner;
                    response.clone().on_hover_text(tr(
                        "This output language stays fixed when the input language changes.",
                    ));
                    if response.changed() && !block_click_through {
                        **additional = enabled
                            .then(|| {
                                available
                                    .iter()
                                    .next()
                                    .map(|language| language.code().to_owned())
                            })
                            .flatten();
                        changed = true;
                    }
                    if let Some(selected) = additional.as_mut() {
                        let options: Vec<_> = available
                            .iter()
                            .map(|language| (language.code().to_owned(), tr(language.name())))
                            .collect();
                        changed |= searchable_combobox(
                            ui,
                            format!("{id}_additional_target"),
                            label(selected),
                            selected,
                            &options,
                        );
                    }
                });
            });
        }
    }
    let additional = output_options
        .as_ref()
        .filter(|_| !asr_only)
        .and_then(|(additional, _)| additional.as_deref());
    if let Err(error) = capabilities.select_with_options(source, target, additional, asr_only) {
        validation_notice(ui, language, &error);
    }
    changed
}

pub fn language_selector(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    language: &mut crate::i18n::UiLanguage,
) -> bool {
    let options: Vec<_> = crate::i18n::UiLanguage::ALL
        .into_iter()
        .map(|lang| (lang, lang.display_name().to_string()))
        .collect();
    let current_text = language.display_name().to_string();
    searchable_combobox(ui, id, current_text, language, &options)
}

pub fn danger_button(ui: &mut Ui, text: &str) -> egui::Response {
    danger_button_enabled(ui, text, true)
}

pub fn danger_button_enabled(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    danger_button_enabled_with_id(ui, text, text, enabled)
}

pub fn danger_button_enabled_with_id(
    ui: &mut Ui,
    id_source: impl egui::AsIdSalt,
    text: &str,
    enabled: bool,
) -> egui::Response {
    let id = ui.make_persistent_id(id_source);
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor = crate::ui::animation::AnimationSystem::hover(
        ui.ctx(),
        id.with("anim_hover"),
        is_hovered && enabled,
    );
    let active_factor = crate::ui::animation::AnimationSystem::active(
        ui.ctx(),
        id.with("anim_active"),
        is_active && enabled,
    );

    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());
    let danger_rgb = (239, 68, 68);
    let (fill, stroke, text_color) = if is_hand_drawn {
        let base_fill = Color32::TRANSPARENT;
        let hover_fill =
            Color32::from_rgba_unmultiplied(danger_rgb.0, danger_rgb.1, danger_rgb.2, 25);
        let active_fill =
            Color32::from_rgba_unmultiplied(danger_rgb.0, danger_rgb.1, danger_rgb.2, 45);
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(base_fill, hover_fill, hover_factor);
        let fill =
            crate::ui::animation::AnimationSystem::lerp_color(fill, active_fill, active_factor);
        let text_color = if enabled {
            crate::ui::animation::AnimationSystem::lerp_color(
                Color32::from_rgb(185, 28, 28),
                Color32::from_rgb(220, 38, 38),
                hover_factor,
            )
        } else {
            crate::ui::theme::text_weak()
        };
        (fill, Stroke::NONE, text_color)
    } else if enabled {
        let base = Color32::from_rgb(253, 238, 238);
        let hover_fill = Color32::from_rgb(252, 226, 226);
        let active_fill = Color32::from_rgb(249, 211, 211);
        let current_fill = crate::ui::animation::AnimationSystem::lerp_color(
            base,
            hover_fill,
            hover_factor,
        );
        let current_fill = crate::ui::animation::AnimationSystem::lerp_color(
            current_fill,
            active_fill,
            active_factor,
        );
        let text_color = crate::ui::animation::AnimationSystem::lerp_color(
            Color32::from_rgb(185, 28, 28),
            Color32::from_rgb(220, 38, 38),
            hover_factor,
        );
        (current_fill, Stroke::NONE, text_color)
    } else {
        (
            theme::surface_control().gamma_multiply(0.72),
            Stroke::NONE,
            crate::ui::theme::text_weak(),
        )
    };

    let corner_radius = if is_hand_drawn {
        CornerRadius::ZERO
    } else {
        CornerRadius::same(8)
    };

    let danger_shadow = if !is_hand_drawn && enabled {
        theme::shadow_accent(
            Color32::from_rgb(danger_rgb.0, danger_rgb.1, danger_rgb.2),
            hover_factor,
            active_factor,
        )
    } else {
        egui::Shadow::NONE
    };
    let resp = ui
        .add_enabled_ui(enabled, |ui| {
            Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(corner_radius)
                .inner_margin(Margin::symmetric(14, 6))
                .shadow(danger_shadow)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(text)
                            .color(text_color)
                            .size(13.0)
                            .strong(),
                    );
                })
                .response
                .interact(egui::Sense::click())
        })
        .inner;

    if is_hand_drawn && enabled && (hover_factor > 0.01 || active_factor > 0.01) {
        let line_color = crate::ui::animation::AnimationSystem::lerp_color(
            Color32::from_rgb(185, 28, 28),
            Color32::from_rgb(220, 38, 38),
            hover_factor,
        );
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            id.with("danger_btn_line"),
            resp.rect,
            Stroke::new(1.3, line_color),
        );
    }

    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("hover_state"), resp.hovered());
        m.data
            .insert_temp(id.with("active_state"), resp.is_pointer_button_down_on());
    });
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui_director::egui::button_response(ui, id, text, enabled, resp)
}

pub fn pill_toggle(ui: &mut Ui, checked: &mut bool) -> egui::Response {
    pill_toggle_control(ui, checked, None)
}

fn pill_toggle_control(
    ui: &mut Ui,
    checked: &mut bool,
    control: Option<(egui::Id, &str)>,
) -> egui::Response {
    let id = ui.next_auto_id();
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor =
        crate::ui::animation::AnimationSystem::hover(ui.ctx(), id.with("hover"), is_hovered);
    let active_factor =
        crate::ui::animation::AnimationSystem::active(ui.ctx(), id.with("active"), is_active);
    let switch_factor =
        crate::ui::animation::AnimationSystem::toggle(ui.ctx(), id.with("switch"), *checked);

    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(36.0, 20.0), egui::Sense::click());
    let hit_rect = rect.expand2(Vec2::new(8.0, 8.0));
    let hit_response = ui.interact(hit_rect, id.with("touch_hit"), egui::Sense::click());
    if response.clicked() || hit_response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    let (control_id, label) = control.unwrap_or((id, "toggle"));
    if let Some(new_val) =
        ui_director::egui::record_toggle(ui, control_id, label, *checked, true, rect)
    {
        *checked = new_val;
        response.mark_changed();
    }

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let is_hand_drawn = theme::is_hand_drawn(ui.ctx());

        let interaction_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::border_strong(),
            theme::primary(),
            hover_factor,
        );
        let interaction_color = crate::ui::animation::AnimationSystem::lerp_color(
            interaction_color,
            theme::primary_dark(),
            active_factor,
        );
        let track_stroke = crate::ui::animation::AnimationSystem::lerp_color(
            interaction_color,
            theme::primary_dark(),
            switch_factor,
        );

        let knob_radius = 7.0;
        let min_x = rect.min.x + 9.5;
        let max_x = rect.max.x - 9.5;
        let current_x = min_x + (max_x - min_x) * switch_factor;
        let knob_center = egui::pos2(current_x, rect.center().y);
        let knob_color = crate::ui::animation::AnimationSystem::lerp_color(
            interaction_color,
            theme::primary(),
            switch_factor,
        );

        if is_hand_drawn {
            if switch_factor > 0.01 {
                let fill_alpha = (35.0 * switch_factor) as u8;
                painter.rect_filled(
                    rect,
                    CornerRadius::same(5),
                    Color32::from_rgba_unmultiplied(37, 99, 235, fill_alpha),
                );
            }
            crate::ui::organic_line::paint_hand_drawn_rect(
                painter,
                id.with("track"),
                rect,
                Stroke::new(1.2, track_stroke),
            );

            if switch_factor > 0.5 {
                painter.circle_filled(knob_center, knob_radius, knob_color);
                crate::ui::organic_line::paint_hand_drawn_circle(
                    painter,
                    id.with("knob"),
                    knob_center,
                    knob_radius,
                    Stroke::new(1.0, theme::primary_dark()),
                );
            } else {
                crate::ui::organic_line::paint_hand_drawn_circle(
                    painter,
                    id.with("knob"),
                    knob_center,
                    knob_radius,
                    Stroke::new(1.3, track_stroke),
                );
            }
        } else {
            painter.rect_stroke(
                rect,
                CornerRadius::same(10),
                Stroke::new(1.0, track_stroke),
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(knob_center, knob_radius, knob_color);
        }
    }

    ui.memory_mut(|m| {
        m.data
            .insert_temp(id.with("hover_state"), response.hovered());
        m.data.insert_temp(
            id.with("active_state"),
            response.is_pointer_button_down_on(),
        );
    });
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    response
}

/// Minimalist futuristic tech numeric readout (frameless, transparent background, pure crisp typography).
pub fn tech_numeric_badge(ui: &mut Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .font(egui::FontId::monospace(12.0))
            .color(theme::text_strong())
            .strong(),
    );
}

pub fn checkbox(
    ui: &mut Ui,
    checked: &mut bool,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    let text = text.into();
    let label = text.text().to_owned();
    checkbox_labeled(ui, checked, text, &label)
}

/// A separate label identifies compact checkboxes whose caption is outside the widget.
pub fn checkbox_labeled(
    ui: &mut Ui,
    checked: &mut bool,
    text: impl Into<egui::WidgetText>,
    label: &str,
) -> egui::Response {
    let id = ui.next_auto_id();
    let text = text.into();
    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());

    if !is_hand_drawn {
        let mut resp = ui
            .scope(|ui| {
                let visuals = ui.visuals_mut();
                let radius = CornerRadius::same(4);
                visuals.widgets.inactive.bg_fill = Color32::from_rgba_unmultiplied(255, 254, 252, 220);
                visuals.widgets.inactive.bg_stroke =
                    Stroke::new(1.2, Color32::from_rgba_unmultiplied(70, 64, 60, 120));
                visuals.widgets.inactive.corner_radius = radius;
                visuals.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(255, 254, 252, 245);
                visuals.widgets.hovered.bg_stroke = Stroke::new(1.3, theme::primary());
                visuals.widgets.hovered.corner_radius = radius;
                visuals.widgets.active.bg_fill = theme::surface_control_active();
                visuals.widgets.active.bg_stroke = Stroke::new(1.3, theme::primary_dark());
                visuals.widgets.active.corner_radius = radius;
                ui.checkbox(checked, text)
            })
            .inner;
        if let Some(new_val) =
            ui_director::egui::record_checkbox(ui, resp.id, label, *checked, true, resp.rect)
        {
            *checked = new_val;
            resp.mark_changed();
        }
        return resp;
    }

    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let hover_factor =
        crate::ui::animation::AnimationSystem::hover(ui.ctx(), id.with("hover"), is_hovered);
    let check_factor =
        crate::ui::animation::AnimationSystem::toggle(ui.ctx(), id.with("toggle"), *checked);

    let font_id = egui::TextStyle::Body.resolve(ui.style());
    let galley = text.into_galley(ui, None, f32::INFINITY, font_id);

    let box_size = 15.0;
    let spacing = 6.0;
    let total_width = box_size
        + if galley.text().is_empty() {
            0.0
        } else {
            spacing + galley.size().x
        };
    let total_height = box_size.max(galley.size().y);

    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(total_width, total_height), egui::Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    if let Some(new_val) = ui_director::egui::record_checkbox(ui, id, label, *checked, true, rect) {
        *checked = new_val;
        response.mark_changed();
    }

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(rect.min.x, rect.center().y - box_size / 2.0),
            Vec2::splat(box_size),
        );

        let border_color = crate::ui::animation::AnimationSystem::lerp_color(
            theme::border_strong(),
            theme::primary(),
            hover_factor,
        );
        let border_color = crate::ui::animation::AnimationSystem::lerp_color(
            border_color,
            theme::primary_dark(),
            check_factor,
        );

        if check_factor > 0.01 {
            let bg_alpha = (35.0 * check_factor) as u8;
            painter.rect_filled(
                box_rect,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(37, 99, 235, bg_alpha),
            );
        }

        crate::ui::organic_line::paint_hand_drawn_rect(
            painter,
            id.with("box"),
            box_rect,
            Stroke::new(1.2, border_color),
        );

        if check_factor > 0.05 {
            let check_color =
                Color32::from_rgba_unmultiplied(37, 99, 235, (255.0 * check_factor) as u8);
            crate::ui::organic_line::paint_hand_drawn_checkmark(
                painter,
                id.with("check"),
                box_rect,
                Stroke::new(1.6, check_color),
            );
        }

        if !galley.text().is_empty() {
            let text_pos = egui::pos2(
                box_rect.max.x + spacing,
                rect.center().y - galley.size().y / 2.0,
            );
            painter.galley(text_pos, galley, theme::text_strong());
        }
    }

    ui.memory_mut(|m| {
        m.data
            .insert_temp(id.with("hover_state"), response.hovered());
    });
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    response
}

pub fn toggle_with_label(ui: &mut Ui, checked: &mut bool, label: &str) -> egui::Response {
    let id = ui.make_persistent_id(label);
    ui.horizontal(|ui| {
        let mut resp = pill_toggle_control(ui, checked, Some((id, label)));
        ui.add_space(4.0);
        let text_resp = ui.label(
            egui::RichText::new(label)
                .color(crate::ui::theme::text_strong())
                .size(13.0),
        );
        if text_resp.clicked() {
            *checked = !*checked;
            resp.mark_changed();
        }
        resp
    })
    .inner
}

pub fn download_mirror_toggle(
    ui: &mut Ui,
    language: crate::i18n::UiLanguage,
    checked: &mut bool,
) -> egui::Response {
    toggle_with_label(ui, checked, crate::i18n::tr(language, "Use mirror")).on_hover_text(
        crate::i18n::tr(
            language,
            "Route supported GitHub and Hugging Face downloads through an alternate mirror.",
        ),
    )
}

pub fn resource_delete_button(
    ui: &mut Ui,
    id_source: impl egui::AsIdSalt,
    language: crate::i18n::UiLanguage,
) -> egui::Response {
    delete_icon_button(ui, id_source, crate::i18n::tr(language, "Delete"))
}

/// Shared trash button; callers explain what is removed in the tooltip.
pub fn delete_icon_button(
    ui: &mut Ui,
    id_source: impl egui::AsIdSalt,
    tooltip: &str,
) -> egui::Response {
    ui.push_id(id_source, |ui| delete_button(ui, tooltip)).inner
}

pub fn feature_checkbox(
    ui: &mut Ui,
    feature: crate::feature_access::Feature,
    language: crate::i18n::UiLanguage,
    checked: &mut bool,
    text: &str,
) -> egui::Response {
    let access = crate::feature_access::access(feature);
    let label_size = ui
        .painter()
        .layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(13.0),
            theme::text_strong(),
        )
        .size();
    let mut response = ui
        .allocate_ui_with_layout(
            egui::vec2(
                40.0 + 2.0 * ui.spacing().item_spacing.x + label_size.x,
                label_size.y.max(ui.spacing().interact_size.y).max(20.0),
            ),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.add_enabled_ui(access.available, |ui| toggle_with_label(ui, checked, text))
                    .inner
            },
        )
        .inner;
    response = decorate_unavailable(response, access, language);
    response
}

pub fn feature_ui<R>(
    ui: &mut Ui,
    feature: crate::feature_access::Feature,
    language: crate::i18n::UiLanguage,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    let access = crate::feature_access::access(feature);
    let mut response = ui.add_enabled_ui(access.available, add_contents);
    response.response = decorate_unavailable(response.response, access, language);
    response
}

fn decorate_unavailable(
    response: egui::Response,
    access: crate::feature_access::FeatureAccess,
    language: crate::i18n::UiLanguage,
) -> egui::Response {
    match access.unavailable_reason {
        Some(reason) if !access.available => {
            response.on_disabled_hover_text(crate::i18n::tr(language, reason))
        }
        _ => response,
    }
}

pub fn text_edit_ui(
    ui: &mut Ui,
    id_source: impl egui::AsIdSalt,
    text_edit: egui::TextEdit<'_>,
) -> egui::Response {
    let is_hand_drawn = crate::ui::theme::is_hand_drawn(ui.ctx());
    let id = ui.make_persistent_id(id_source);

    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let hover_factor =
        crate::ui::animation::AnimationSystem::hover(ui.ctx(), id.with("anim_hover"), is_hovered);

    let (response, rect) = ui
        .scope(|ui| {
            if is_hand_drawn {
                ui.style_mut().visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.hovered.bg_fill =
                    crate::ui::theme::surface_control_hover();
                ui.style_mut().visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.active.bg_fill =
                    crate::ui::theme::surface_control_active();
                ui.style_mut().visuals.widgets.open.bg_stroke = egui::Stroke::NONE;
                ui.style_mut().visuals.widgets.open.bg_fill = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.extreme_bg_color = egui::Color32::TRANSPARENT;
                ui.style_mut().visuals.widgets.inactive.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.hovered.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.active.corner_radius = egui::CornerRadius::ZERO;
                ui.style_mut().visuals.widgets.open.corner_radius = egui::CornerRadius::ZERO;
            }

            // A salt stabilizes the default ID while preserving an explicit
            // TextEdit::id supplied by its caller.
            let output = text_edit.id_salt(id).show(ui);
            #[cfg(target_os = "android")]
            if output.response.has_focus() {
                let cursor_rect = output.cursor_range.map_or(output.response.rect, |cursor| {
                    output
                        .galley
                        .pos_from_cursor(cursor.primary)
                        .translate(output.galley_pos.to_vec2())
                        .expand(2.0)
                });
                if !ui.clip_rect().contains_rect(cursor_rect) {
                    // Follow the caret, not a multiline field taller than the
                    // available space, when the keyboard reduces the viewport.
                    ui.scroll_to_rect_animation(
                        cursor_rect,
                        None,
                        egui::style::ScrollAnimation::none(),
                    );
                }
            }
            let response = output.response.response;
            let rect = response.rect;
            (response, rect)
        })
        .inner;

    let has_focus = response.has_focus();
    let hovered = response.hovered() || response.is_pointer_button_down_on();
    ui.memory_mut(|m| {
        m.data
            .insert_temp(id.with("hover_state"), hovered || has_focus);
    });

    if is_hand_drawn {
        let stroke_color = if has_focus {
            crate::ui::theme::primary()
        } else {
            crate::ui::animation::AnimationSystem::lerp_color(
                crate::ui::theme::border(),
                crate::ui::theme::primary(),
                hover_factor,
            )
        };
        crate::ui::organic_line::paint_hand_drawn_bottom_line(
            ui.painter(),
            id.with("bottom_line"),
            rect,
            egui::Stroke::new(if has_focus { 1.5 } else { 1.3 }, stroke_color),
        );
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
    }

    response
}

pub fn singleline_input(
    ui: &mut Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    secret: bool,
) -> egui::Response {
    let mut edit = egui::TextEdit::singleline(value)
        .hint_text(hint)
        .desired_width(width)
        .margin(egui::vec2(8.0, 6.0));
    if secret {
        edit = edit.password(true);
    }
    let id_salt = ui.next_auto_id().with("singleline_input");
    let mut response = text_edit_ui(ui, id_salt, edit);
    if !secret
        && let Some(text) = ui_director::egui::record_text_input(
            ui,
            response.id,
            if hint.is_empty() { "input" } else { hint },
            value,
            response.enabled(),
            response.rect,
        )
    {
        *value = text;
        response.mark_changed();
    }
    response
}

pub fn number_input<T: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut T,
    label: &str,
    range: std::ops::RangeInclusive<T>,
) -> egui::Response {
    let response = ui.add(egui::DragValue::new(value).range(range.clone()));
    ui_director::egui::number_response(ui, label, value, range, response)
}

pub fn status_badge(ui: &mut Ui, status: &str, is_active: bool, is_error: bool) {
    let fg_color = if is_error {
        Color32::from_rgb(220, 38, 38)
    } else if is_active {
        theme::text_strong()
    } else {
        theme::text_weak()
    };
    ui.label(
        egui::RichText::new(status)
            .color(fg_color)
            .size(12.0)
            .strong(),
    );
}

pub struct SubNavItem<T: Copy + PartialEq> {
    pub id: T,
    pub icon: &'static str,
    pub label: &'static str,
}

pub fn sub_sidebar<T: Copy + PartialEq>(
    ui: &mut Ui,
    selected: &mut T,
    items: &[SubNavItem<T>],
    language: crate::i18n::UiLanguage,
) {
    let width = 160.0;
    let gap = 4.0;
    let item_height = 38.0_f32;

    ui.allocate_ui_with_layout(
        egui::vec2(width, ui.available_height()),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            let border_id = ui.make_persistent_id("sub_sidebar_organic_border");
            crate::ui::organic_border::show(
                ui,
                border_id,
                Frame::new()
                    .fill(theme::panel_fill(ui.ctx(), Color32::TRANSPARENT))
                    .corner_radius(theme::container_radius(10))
                    .inner_margin(Margin::symmetric(8, 10)),
                theme::container_radius_f32(10.0),
                theme::border(),
                |ui| {
                    ui.set_width(width);
                    egui::ScrollArea::vertical()
                        .id_salt("sub_navigation_scroll")
                        .auto_shrink([false, true])
                        .min_scrolled_height(0.0)
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new(crate::i18n::tr(language, "NAVIGATE"))
                                        .size(10.5)
                                        .color(crate::ui::theme::text_weak())
                                        .strong(),
                                );
                                ui.add_space(6.0);

                                for (idx, item) in items.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(gap);
                                    }

                                    let is_selected = *selected == item.id;
                                    let id = ui.make_persistent_id(item.label);

                                    let is_hovered = ui.memory(|m| {
                                        m.data
                                            .get_temp::<bool>(id.with("hover_state"))
                                            .unwrap_or(false)
                                    });
                                    let is_active = ui.memory(|m| {
                                        m.data
                                            .get_temp::<bool>(id.with("active_state"))
                                            .unwrap_or(false)
                                    });

                                    let select_factor =
                                        crate::ui::animation::AnimationSystem::selection(
                                            ui.ctx(),
                                            id.with("select"),
                                            is_selected,
                                        );

                                    let hover_factor = crate::ui::animation::AnimationSystem::hover(
                                        ui.ctx(),
                                        id.with("hover"),
                                        is_hovered && !is_selected,
                                    );

                                    let active_factor =
                                        crate::ui::animation::AnimationSystem::active(
                                            ui.ctx(),
                                            id.with("active"),
                                            is_active && !is_selected,
                                        );

                                    let bg_fill = Color32::TRANSPARENT;
                                    let text_color =
                                        crate::ui::animation::AnimationSystem::lerp_color(
                                            theme::text_normal(),
                                            theme::primary(),
                                            hover_factor,
                                        );
                                    let text_color =
                                        crate::ui::animation::AnimationSystem::lerp_color(
                                            text_color,
                                            theme::primary_dark(),
                                            active_factor,
                                        );
                                    let text_color =
                                        crate::ui::animation::AnimationSystem::lerp_color(
                                            text_color,
                                            theme::primary_dark(),
                                            select_factor,
                                        );

                                    let text = if item.icon.is_empty() {
                                        item.label.to_string()
                                    } else {
                                        format!("{} {}", item.icon, item.label)
                                    };

                                    let button_h = item_height;
                                    let v_padding = ((button_h - 18.0) / 2.0).max(6.0);

                                    let resp = Frame::new()
                                        .fill(bg_fill)
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::symmetric(10, v_padding as i8))
                                        .stroke(Stroke::NONE)
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                if select_factor > 0.1 {
                                                    let (bar_rect, _) = ui.allocate_exact_size(
                                                        Vec2::new(3.0, 14.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    let accent = theme::primary_dark();
                                                    let bar_color =
                                                        Color32::from_rgba_premultiplied(
                                                            accent.r(),
                                                            accent.g(),
                                                            accent.b(),
                                                            (255.0 * select_factor) as u8,
                                                        );
                                                    ui.painter().rect_filled(
                                                        bar_rect,
                                                        CornerRadius::same(2),
                                                        bar_color,
                                                    );
                                                    ui.add_space(4.0);
                                                }
                                                let mut rt = egui::RichText::new(&text)
                                                    .size(13.5)
                                                    .color(text_color);
                                                if is_selected {
                                                    rt = rt.strong();
                                                }
                                                ui.label(rt)
                                            })
                                        })
                                        .response
                                        .interact(egui::Sense::click());

                                    ui.memory_mut(|m| {
                                        m.data.insert_temp(id.with("hover_state"), resp.hovered());
                                        m.data.insert_temp(
                                            id.with("active_state"),
                                            resp.is_pointer_button_down_on(),
                                        );
                                    });

                                    if resp.clicked() {
                                        *selected = item.id;
                                    }
                                    let simulated_click = ui_director::egui::record_button(
                                        ui,
                                        id,
                                        &item.label,
                                        true,
                                        resp.rect,
                                    );
                                    if simulated_click {
                                        *selected = item.id;
                                        ui.ctx().request_repaint();
                                    }
                                    if resp.hovered() && !is_selected {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                }
                            });
                        });
                },
            );
        },
    );
}

pub fn audio_processing_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/audio-processing.svg")
}

pub fn recognition_mode_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/recognition-mode.svg")
}

pub fn speaker_separation_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/speaker-separation.svg")
}

pub fn filter_strength_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/filter-strength.svg")
}

pub fn pause_tolerance_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/pause-tolerance.svg")
}

pub fn microphone_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/microphone.svg")
}

pub fn system_audio_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/system-audio.svg")
}

pub fn text_input_icon() -> egui::ImageSource<'static> {
    egui::include_image!("../../resources/icons/text.svg")
}

pub fn setting_label_icon(ui: &mut Ui, icon: egui::ImageSource<'_>) {
    ui.add(
        egui::Image::new(icon)
            .fit_to_exact_size(Vec2::splat(15.5))
            .tint(theme::text_strong()),
    );
}

pub struct ModernSlider<'a, Num: egui::emath::Numeric> {
    label: &'a str,
    record_label: Option<&'a str>,
    tooltip: Option<&'a str>,
    icon: Option<egui::ImageSource<'a>>,
    value: &'a mut Num,
    range: std::ops::RangeInclusive<Num>,
    default: Num,
    step: Option<f64>,
    suffix: Option<String>,
    precision: Option<usize>,
    states: &'a [&'a str],
    percentage: bool,
    id_salt: Option<String>,
    label_width: Option<f32>,
    value_badge: Option<(egui::ImageSource<'a>, String)>,
    display_value: Option<String>,
}

impl<'a, Num: egui::emath::Numeric> ModernSlider<'a, Num> {
    pub fn new(
        label: &'a str,
        value: &'a mut Num,
        range: std::ops::RangeInclusive<Num>,
        default: Num,
    ) -> Self {
        Self {
            label,
            record_label: None,
            tooltip: None,
            icon: None,
            value,
            range,
            default,
            step: None,
            suffix: None,
            precision: None,
            states: &[],
            percentage: false,
            id_salt: None,
            label_width: None,
            value_badge: None,
            display_value: None,
        }
    }

    pub fn record_label(mut self, label: &'a str) -> Self {
        self.record_label = Some(label);
        self
    }

    pub fn tooltip(mut self, tooltip: &'a str) -> Self {
        self.tooltip = Some(tooltip);
        self
    }

    pub fn icon(mut self, icon: egui::ImageSource<'a>) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn step(mut self, step: f64) -> Self {
        self.step = Some(step);
        self
    }

    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = Some(suffix.into());
        self
    }

    pub fn precision(mut self, precision: usize) -> Self {
        self.precision = Some(precision);
        self
    }

    pub fn states(mut self, states: &'a [&'a str]) -> Self {
        self.states = states;
        self
    }

    pub fn percentage(mut self, percentage: bool) -> Self {
        self.percentage = percentage;
        self
    }

    pub fn id_salt(mut self, id_salt: impl Into<String>) -> Self {
        self.id_salt = Some(id_salt.into());
        self
    }

    pub fn label_width(mut self, width: f32) -> Self {
        self.label_width = Some(width);
        self
    }

    pub fn value_badge(mut self, icon: egui::ImageSource<'a>, text: impl Into<String>) -> Self {
        self.value_badge = Some((icon, text.into()));
        self
    }

    pub fn display_value(mut self, text: impl Into<String>) -> Self {
        self.display_value = Some(text.into());
        self
    }

    pub fn show(self, ui: &mut Ui) -> egui::Response {
        ui.horizontal(|ui| {
            let available = ui.available_width();
            let is_narrow = available < 280.0;
            let default_label_w = if is_narrow { 72.0 } else { 88.0 };
            let icon_extra = if self.icon.is_some() { 22.0 } else { 0.0 };
            let label_w = self.label_width.unwrap_or(default_label_w + icon_extra);

            if !self.label.is_empty() || self.icon.is_some() {
                let label_resp = ui
                    .allocate_ui_with_layout(
                        Vec2::new(label_w, 20.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if let Some(icon) = self.icon {
                                setting_label_icon(ui, icon);
                            }
                            if !self.label.is_empty() {
                                ui.label(
                                    egui::RichText::new(self.label)
                                        .color(crate::ui::theme::text_strong())
                                        .size(if is_narrow { 12.0 } else { 13.0 })
                                        .strong(),
                                );
                            }
                        },
                    )
                    .response;
                if let Some(tooltip) = self.tooltip {
                    label_resp.on_hover_text(tooltip);
                }
            }

            let badge_text = if let Some(custom) = &self.display_value {
                custom.clone()
            } else if let Some((_, text)) = &self.value_badge {
                text.clone()
            } else if !self.states.is_empty() {
                let val_f = self.value.to_f64() as f32;
                let start_f = self.range.start().to_f64() as f32;
                let end_f = self.range.end().to_f64() as f32;
                let range_f = start_f..=end_f;
                slider_state_label(val_f, &range_f, self.states)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let prec = self.precision.unwrap_or(2);
                        format!("{:.prec$}", val_f)
                    })
            } else if self.percentage {
                let percent = (self.value.to_f64() * 100.0).round() as i64;
                format!("{percent} %")
            } else {
                let val = self.value.to_f64();
                let suffix = self.suffix.as_deref().unwrap_or("");
                if let Some(prec) = self.precision {
                    format!("{val:.prec$}{suffix}")
                } else if Num::INTEGRAL {
                    format!("{val:.0}{suffix}")
                } else {
                    format!("{val:.2}{suffix}")
                }
            };

            let icon_width = if self.value_badge.is_some() {
                24.0 + ui.spacing().item_spacing.x
            } else {
                0.0
            };
            let reserve_w = (badge_text.chars().count() as f32 * 7.5 + 36.0).max(82.0) + icon_width;
            let slider_w = (ui.available_width() - reserve_w).max(50.0);
            let mut response = ui
                .scope(|ui| {
                    let style = ui.style_mut();
                    style.spacing.slider_rail_height = 8.0;
                    style.visuals.widgets.inactive.bg_fill =
                        Color32::from_rgba_unmultiplied(130, 139, 143, 170);
                    style.visuals.widgets.hovered.bg_fill = theme::primary();
                    style.visuals.widgets.hovered.fg_stroke = Stroke::NONE;
                    style.visuals.widgets.active.bg_fill = theme::primary();
                    style.visuals.widgets.active.fg_stroke = Stroke::NONE;
                    style.visuals.widgets.inactive.fg_stroke = Stroke::NONE;
                    style.visuals.selection.bg_fill = theme::primary_fill();
                    style.visuals.widgets.inactive.corner_radius = CornerRadius::same(4);
                    style.visuals.handle_shape =
                        egui::style::HandleShape::Rect { aspect_ratio: 0.0 };

                    let mut slider = egui::Slider::new(self.value, self.range.clone())
                        .show_value(false)
                        .trailing_fill(true);
                    if let Some(step) = self.step {
                        slider = slider.step_by(step);
                    }
                    ui.add_sized(Vec2::new(slider_w, 20.0), slider)
                })
                .inner;

            let salt_str = self
                .id_salt
                .as_deref()
                .or(self.record_label)
                .unwrap_or(self.label);
            let salt = if salt_str.is_empty() {
                "slider"
            } else {
                salt_str
            };
            let slider_id = ui.make_persistent_id(salt);
            let record_label = self.record_label.unwrap_or(if self.label.is_empty() {
                salt
            } else {
                self.label
            });
            use ui_director::egui::{Control, ControlAction, ElementKind, ElementValue};
            if let Some(ControlAction::Set(ElementValue::Number(value))) = Control::new(
                record_label,
                ElementKind::Slider,
                ElementValue::Number(self.value.to_f64()),
            )
            .range(self.range.start().to_f64(), self.range.end().to_f64())
            .record(ui, slider_id, response.enabled(), response.rect)
            {
                *self.value = Num::from_f64(value);
                response.mark_changed();
            }

            ui.add_space(4.0);
            if let Some((icon, _)) = self.value_badge {
                ui.add(
                    egui::Image::new(icon)
                        .fit_to_exact_size(Vec2::splat(24.0))
                        .tint(theme::text_strong()),
                );
            }
            tech_numeric_badge(ui, &badge_text);

            let mut reset = reset_button(ui, salt);
            let diff = (self.value.to_f64() - self.default.to_f64()).abs();
            if reset.clicked() && (diff > 1e-6 || *self.value != self.default) {
                *self.value = self.default;
                reset.mark_changed();
            }

            response | reset
        })
        .inner
    }
}

pub fn modern_slider_f64(
    ui: &mut Ui,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    default: f64,
    label: &str,
    suffix: &str,
) -> egui::Response {
    ModernSlider::new(label, value, range, default)
        .step(0.5)
        .suffix(suffix)
        .precision(1)
        .show(ui)
}

pub fn modern_slider_f32(
    ui: &mut Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default: f32,
    label: &str,
    states: &[&str],
) -> egui::Response {
    ModernSlider::new(label, value, range, default)
        .step(0.01)
        .precision(2)
        .states(states)
        .show(ui)
}

fn slider_state_label<'a>(
    value: f32,
    range: &std::ops::RangeInclusive<f32>,
    states: &'a [&str],
) -> Option<&'a str> {
    if states.is_empty() {
        return None;
    }
    let span = *range.end() - *range.start();
    let fraction = if span > 0.0 {
        (value - *range.start()) / span
    } else {
        0.0
    };
    let index = (fraction.clamp(0.0, 1.0) * (states.len() - 1) as f32).round() as usize;
    states.get(index).copied()
}

pub fn reset_button(ui: &mut Ui, id_salt: &str) -> egui::Response {
    let id = ui.make_persistent_id("slider_reset_btn").with(id_salt);
    let is_hovered = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("hover_state"))
            .unwrap_or(false)
    });
    let is_active = ui.memory(|m| {
        m.data
            .get_temp::<bool>(id.with("active_state"))
            .unwrap_or(false)
    });

    let hover_factor =
        crate::ui::animation::AnimationSystem::hover(ui.ctx(), id.with("hover"), is_hovered);
    let active_factor =
        crate::ui::animation::AnimationSystem::active(ui.ctx(), id.with("active"), is_active);

    let current_time = ui.ctx().input(|i| i.time);
    let spin_start = ui.memory(|m| m.data.get_temp::<f64>(id.with("spin_start")).unwrap_or(0.0));
    let elapsed = (current_time - spin_start) as f32;
    let spin_duration = 0.40;
    let is_spinning = elapsed >= 0.0 && elapsed < spin_duration;

    let (rotation_angle, spin_accent_factor) = if is_spinning {
        ui.ctx().request_repaint();
        let t = (elapsed / spin_duration).clamp(0.0, 1.0);
        let progress = crate::ui::animation::AnimationSystem::ease_out_cubic(t);
        let angle = -std::f32::consts::TAU * progress;
        let accent = (1.0 - progress).clamp(0.0, 1.0);
        (angle, accent)
    } else {
        (0.0, 0.0)
    };

    let is_hand_drawn = theme::is_hand_drawn(ui.ctx());
    let (fill, stroke_color) = if is_hand_drawn {
        (Color32::TRANSPARENT, Color32::TRANSPARENT)
    } else {
        (theme::surface_control(), theme::border())
    };

    let icon_rest_tint = crate::ui::animation::AnimationSystem::lerp_color(
        theme::text_normal(),
        theme::primary(),
        hover_factor,
    );
    let icon_rest_tint = crate::ui::animation::AnimationSystem::lerp_color(
        icon_rest_tint,
        theme::primary_dark(),
        active_factor,
    );
    let icon_spin_tint = Color32::from_rgb(37, 99, 235);
    let icon_tint = crate::ui::animation::AnimationSystem::lerp_color(
        icon_rest_tint,
        icon_spin_tint,
        spin_accent_factor,
    );

    let mut image = egui::Image::new(egui::include_image!("../../resources/icons/reset.svg"))
        .fit_to_exact_size(Vec2::splat(13.0))
        .tint(icon_tint);

    if rotation_angle.abs() > 0.0001 {
        image = image.rotate(rotation_angle, Vec2::splat(0.5));
    }

    let (rect, _) = ui.allocate_exact_size(Vec2::splat(27.0), egui::Sense::hover());
    let resp = ui.interact(rect, id, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        ui.painter().circle(
            rect.center(),
            (rect.width() - 1.0) * 0.5,
            fill,
            Stroke::new(1.0, stroke_color),
        );
        image.paint_at(
            ui,
            egui::Rect::from_center_size(rect.center(), Vec2::splat(13.0)),
        );
    }

    if resp.clicked() {
        ui.memory_mut(|m| {
            m.data.insert_temp(id.with("spin_start"), current_time);
        });
        ui.ctx().request_repaint();
    }

    ui.memory_mut(|m| {
        m.data.insert_temp(id.with("hover_state"), resp.hovered());
        m.data
            .insert_temp(id.with("active_state"), resp.is_pointer_button_down_on());
    });
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

pub const INPUT_TOGGLE_SIZE: f32 = 36.0;

#[derive(Clone, Copy)]
pub enum InputIcon {
    Microphone,
    SystemAudio,
    #[cfg(any(target_os = "linux", windows))]
    Text,
}

/// Compact, keyboard-accessible input controls beside the translation switch.
pub fn input_toggle(
    ui: &mut Ui,
    id: &str,
    active: bool,
    microphone: bool,
    label: &str,
) -> egui::Response {
    let icon = if microphone {
        InputIcon::Microphone
    } else {
        InputIcon::SystemAudio
    };
    input_toggle_with_accent(ui, id, active, icon, label, None)
}

/// Shared compact button surface for input sources and floating controls.
pub fn compact_icon_button(
    ui: &mut Ui,
    id: &str,
    active: bool,
    label: &str,
    accent: Option<Color32>,
) -> egui::Response {
    use crate::ui::animation::AnimationSystem;
    ui.push_id(id, |ui| {
        let response = ui.add(
            egui::Button::new("")
                .min_size(egui::Vec2::splat(INPUT_TOGGLE_SIZE))
                .frame(false),
        );
        let response =
            ui_director::egui::button_response(ui, response.id, label, ui.is_enabled(), response);
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), active, label)
        });
        let accent = accent.unwrap_or_else(theme::primary);
        let hover = AnimationSystem::hover(
            ui.ctx(),
            response.id.with("hover"),
            response.hovered() || response.has_focus(),
        );
        let pressed = AnimationSystem::active(
            ui.ctx(),
            response.id.with("pressed"),
            response.is_pointer_button_down_on(),
        );
        let base = if active {
            accent.gamma_multiply(0.15)
        } else {
            theme::surface_subtle()
        };
        let fill = AnimationSystem::lerp_color(
            base,
            accent.gamma_multiply(if active { 0.24 } else { 0.10 }),
            hover,
        );
        let fill = AnimationSystem::lerp_color(fill, accent.gamma_multiply(0.30), pressed);
        let border = AnimationSystem::lerp_color(
            if active {
                accent.gamma_multiply(0.55)
            } else {
                theme::border()
            },
            accent,
            hover * 0.65 + pressed * 0.35,
        );
        ui.painter().rect(
            response.rect,
            CornerRadius::same(12),
            theme::control_backing(ui.ctx()).blend(fill),
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        // Skip creation as well as delay: an already-open tooltip otherwise
        // stays visible when a capture surface disables tooltips.
        if ui
            .ctx()
            .global_style()
            .interaction
            .tooltip_delay
            .is_finite()
        {
            response.on_hover_text(label)
        } else {
            response
        }
    })
    .inner
}

pub fn input_toggle_with_accent(
    ui: &mut Ui,
    id: &str,
    active: bool,
    icon: InputIcon,
    label: &str,
    accent: Option<Color32>,
) -> egui::Response {
    let response = compact_icon_button(ui, id, active, label, accent);
    let center = response.rect.center();
    let painter = ui.painter();
    let color = if active {
        accent.unwrap_or_else(theme::primary_dark)
    } else if response.hovered() || response.has_focus() {
        theme::text_strong()
    } else {
        theme::text_weak()
    };
    let stroke = Stroke::new(1.8, color);
    match icon {
        InputIcon::Microphone => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center + egui::vec2(0.0, -3.0), egui::vec2(8.0, 13.0)),
                CornerRadius::same(4),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.add(egui::Shape::line(
                vec![
                    center + egui::vec2(-7.0, -3.0),
                    center + egui::vec2(-7.0, 1.0),
                    center + egui::vec2(-5.0, 5.0),
                    center + egui::vec2(0.0, 7.0),
                    center + egui::vec2(5.0, 5.0),
                    center + egui::vec2(7.0, 1.0),
                    center + egui::vec2(7.0, -3.0),
                ],
                stroke,
            ));
            painter.line_segment(
                [
                    center + egui::vec2(0.0, 7.0),
                    center + egui::vec2(0.0, 11.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    center + egui::vec2(-4.0, 11.0),
                    center + egui::vec2(4.0, 11.0),
                ],
                stroke,
            );
        }
        InputIcon::SystemAudio => {
            painter.rect_stroke(
                egui::Rect::from_center_size(
                    center + egui::vec2(0.0, -2.0),
                    egui::vec2(20.0, 14.0),
                ),
                CornerRadius::same(4),
                stroke,
                egui::StrokeKind::Middle,
            );
            for (x, height) in [(-4.0, 3.0), (0.0, 6.0), (4.0, 4.0)] {
                painter.line_segment(
                    [
                        center + egui::vec2(x, -2.0 - height / 2.0),
                        center + egui::vec2(x, -2.0 + height / 2.0),
                    ],
                    stroke,
                );
            }
            painter.line_segment(
                [center + egui::vec2(0.0, 5.0), center + egui::vec2(0.0, 9.0)],
                stroke,
            );
            painter.line_segment(
                [
                    center + egui::vec2(-5.0, 9.0),
                    center + egui::vec2(5.0, 9.0),
                ],
                stroke,
            );
        }
        #[cfg(any(target_os = "linux", windows))]
        InputIcon::Text => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center, egui::vec2(23.0, 22.0)),
                CornerRadius::same(4),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "文",
                egui::FontId::proportional(15.0),
                color,
            );
        }
    }
    if !active {
        painter.line_segment(
            [
                center + egui::vec2(-11.0, -11.0),
                center + egui::vec2(11.0, 11.0),
            ],
            Stroke::new(2.2, color),
        );
    }
    response
}

pub fn format_timestamp(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    let secs = ms / 1000;
    let days = (secs / 86400) as i64;
    let daytime = (secs % 86400) as i64;
    let hours = daytime / 3600;
    let minutes = (daytime % 3600) / 60;

    let z = days + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{y:04}-{m:02}-{d:02} {hours:02}:{minutes:02}")
}

mod showcase;
pub use showcase::{ShowcaseSlide, showcase};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_meter_tessellates_finite_geometry_including_silent_endpoints() {
        for (level, updating) in [(0.0, false), (0.0, true), (1.0, true), (f32::NAN, true)] {
            let ctx = egui::Context::default();
            for time in [0.0, 0.1] {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        time: Some(time),
                        ..Default::default()
                    },
                    |ui| {
                        segmented_audio_meter(ui, "meter", level, true, updating);
                    },
                );
                let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
                output.textures_delta.clear();
                for primitive in primitives {
                    if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                        assert!(mesh.vertices.iter().all(|v| v.pos.is_finite()));
                    }
                }
            }
        }
    }
}
