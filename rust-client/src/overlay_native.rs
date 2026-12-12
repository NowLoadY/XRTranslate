//! Shared desktop surfaces: subtitles and a transparent screen-translation frame.
mod composer;
mod ocr;
mod platform;
mod quick;
pub(crate) use platform::configure_overlay_command;

use crate::i18n::{UiLanguage, tr};
use crate::overlay_ipc::{
    OcrOverlayState, OverlayCommand, OverlayControls, OverlayEvent, OverlayOpacity, OverlayRegion,
    OverlayState,
};
use crate::ui::{components, components::avatar, theme};
use eframe::egui::{self, Color32, Rect, RichText, Stroke, Vec2};
use std::{
    io::{BufRead, Write},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const TITLE: &str = "XRTranslate Floating Window";
const GAP: f32 = 6.0;
const CORNER: u8 = 16;

pub fn run_native_overlay() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([460.0, 360.0])
            .with_min_inner_size([360.0, 280.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_active(false)
            .with_taskbar(false)
            .with_visible(false),
        renderer: eframe::Renderer::Wgpu,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "XRTranslate Floating Window",
        platform::configure_native_options(options)?,
        Box::new(|context| {
            let graphics = context
                .wgpu_render_state
                .as_ref()
                .ok_or("Avatar rendering is unavailable.")?;
            platform::prepare_overlay_window(context)?;
            avatar::install_lightweight(
                &graphics.device,
                graphics.target_format,
                &mut graphics.renderer.write(),
            );
            crate::ui::fonts::configure_multilingual_fonts(&context.egui_ctx);
            theme::apply_theme(&context.egui_ctx);
            context.egui_ctx.on_end_pass(
                "floating text contrast",
                std::sync::Arc::new(outline_floating_text),
            );
            context.egui_ctx.all_styles_mut(|style| {
                for widget in [
                    &mut style.visuals.widgets.hovered,
                    &mut style.visuals.widgets.active,
                    &mut style.visuals.widgets.open,
                ] {
                    widget.fg_stroke.color = theme::text_strong();
                }
                style.visuals.hyperlink_color = theme::text_strong();
            });
            egui_extras::install_image_loaders(&context.egui_ctx);
            let window = context
                .winit_window()
                .ok_or("Unable to open the floating window.")?;
            let input = platform::InputRegion::new(window)?;
            let work = input.work_area(window);
            let size = window.inner_size();
            window.set_outer_position(winit::dpi::PhysicalPosition::new(
                (work.right() - size.width as f32 - 36.0).max(work.left()) as i32,
                (work.top() + 36.0) as i32,
            ));
            let (sender, receiver) = mpsc::channel();
            let ctx = context.egui_ctx.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                    let command = if line == "HIDE" {
                        Ok(OverlayCommand::Hide)
                    } else {
                        serde_json::from_str(&line)
                    };
                    if let Ok(command) = command {
                        if sender.send(command).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
                let _ = sender.send(OverlayCommand::Hide);
                ctx.request_repaint();
            });
            Ok(Box::new(OverlayWindow {
                receiver,
                input,
                language: UiLanguage::English,
                controls: OverlayControls::default(),
                opacity: OverlayOpacity::default(),
                wheel_remainder: 0.0,
                composer: composer::Composer::default(),
                subtitles: OverlayState {
                    font_size: 14,
                    max_items: 5,
                    visible_entries: Vec::new(),
                    partial_text: None,
                    vad_active: false,
                },
                ocr: None,
                collapsed: false,
                companion: avatar::Surface::default(),
                controller_region: None,
                recognition: ocr::OcrWindow::default(),
                closing: false,
                shown: false,
                stacking: WindowStacking::default(),
                result: ResultWindow::default(),
                quick: None,
                ready: false,
            }))
        }),
    )
}

struct OverlayWindow {
    receiver: Receiver<OverlayCommand>,
    input: platform::InputRegion,
    language: UiLanguage,
    controls: OverlayControls,
    opacity: OverlayOpacity,
    wheel_remainder: f32,
    composer: composer::Composer,
    subtitles: OverlayState,
    ocr: Option<OcrOverlayState>,
    collapsed: bool,
    companion: avatar::Surface,
    controller_region: Option<OverlayRegion>,
    recognition: ocr::OcrWindow,
    closing: bool,
    shown: bool,
    stacking: WindowStacking,
    result: ResultWindow,
    quick: Option<quick::Capsule>,
    ready: bool,
}

#[derive(Default)]
struct WindowStacking {
    state: Option<(bool, bool)>,
}

impl WindowStacking {
    fn update(&mut self, ctx: &egui::Context) {
        let state = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.focused.unwrap_or(false),
                viewport.minimized.unwrap_or(false),
            )
        });
        if self.state != Some(state) {
            // A hidden X11 window is not managed yet, so its initial stacking
            // request can be ignored. Reassert after showing or changing focus
            // without activating the window or repeatedly raising it.
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::viewport::WindowLevel::AlwaysOnTop,
            ));
            self.state = Some(state);
        }
    }
}

#[derive(Default)]
struct ResultWindow {
    docked_to: Option<Rect>,
    geometry: Option<Rect>,
    shown: bool,
    pending: Option<(OverlayRegion, Instant)>,
    reported: Option<OverlayRegion>,
    changing: bool,
    copied: Option<(usize, Instant)>,
    stacking: WindowStacking,
}

impl ResultWindow {
    fn moving(&mut self) {
        if !self.changing {
            send_event(OverlayEvent::ResultChanging);
            self.changing = true;
        }
        self.reported = None;
        if let Some((_, changed)) = &mut self.pending {
            *changed = Instant::now();
        }
    }

    fn observe(&mut self, rect: Rect) {
        self.geometry = Some(rect);
        // Cover the complete result window, including its antialiased edges.
        let region = OverlayRegion {
            x: rect.left().floor() as i32,
            y: rect.top().floor() as i32,
            width: (rect.right().ceil() - rect.left().floor()) as u32,
            height: (rect.bottom().ceil() - rect.top().floor()) as u32,
        };
        let now = Instant::now();
        if self.pending.is_none_or(|(previous, _)| previous != region) {
            self.moving();
            self.pending = Some((region, now));
        }
        if self.reported != Some(region)
            && self.pending.is_some_and(|(_, changed)| {
                now.duration_since(changed) >= Duration::from_millis(300)
            })
        {
            self.reported = Some(region);
            self.changing = false;
            send_event(OverlayEvent::ResultRegionChanged(Some(region)));
        }
    }

    fn hide(&mut self) {
        if self.shown || self.changing {
            send_event(OverlayEvent::ResultRegionChanged(None));
        }
        self.shown = false;
        self.pending = None;
        self.reported = None;
        self.changing = false;
        self.stacking = WindowStacking::default();
    }
}

impl OverlayWindow {
    fn set_opacity(&mut self, ctx: &egui::Context, opacity: OverlayOpacity) {
        if self.opacity != opacity {
            self.opacity = opacity;
            theme::set_backdrop_opacity(ctx, f32::from(opacity.percent()) / 100.0);
            ctx.request_repaint();
        }
    }

    fn close(&mut self, ctx: &egui::Context) {
        if !self.closing {
            send_event(OverlayEvent::CloseRequested);
        }
        self.closing = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn opacity_dial(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let dial = ui
            .interact(
                rect,
                ui.make_persistent_id("overlay_opacity"),
                egui::Sense::click_and_drag(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tr(
                self.language,
                "Scroll, drag, or click to adjust floating window background opacity",
            ));
        dial.widget_info(|| {
            egui::WidgetInfo::slider(
                true,
                f64::from(self.opacity.percent()),
                tr(self.language, "Background opacity"),
            )
        });
        let mut target_opacity = None;
        if dial.dragged() {
            let delta = dial.drag_delta();
            self.wheel_remainder += (delta.x - delta.y) * 0.6;
            let whole = self.wheel_remainder.trunc();
            self.wheel_remainder -= whole;
            target_opacity = Some(OverlayOpacity::from(
                (f32::from(self.opacity.percent()) + whole).clamp(10.0, 100.0) as u8,
            ));
        } else if dial.clicked() {
            self.wheel_remainder = 0.0;
            let current = self.opacity.percent();
            let preset = if current >= 88 {
                75
            } else if current >= 63 {
                50
            } else if current >= 38 {
                25
            } else {
                100
            };
            target_opacity = Some(OverlayOpacity::from(preset));
        } else if dial.hovered() {
            let steps = ui.input(|input| {
                input
                    .events
                    .iter()
                    .map(|event| match event {
                        egui::Event::MouseWheel { unit, delta, .. } => {
                            delta.y
                                * match unit {
                                    egui::MouseWheelUnit::Line => 5.0,
                                    egui::MouseWheelUnit::Point => 0.125,
                                    egui::MouseWheelUnit::Page => 90.0,
                                }
                        }
                        _ => 0.0,
                    })
                    .sum::<f32>()
            });
            self.wheel_remainder += steps;
            let whole = self.wheel_remainder.trunc();
            self.wheel_remainder -= whole;
            target_opacity = Some(OverlayOpacity::from(
                (f32::from(self.opacity.percent()) + whole).clamp(10.0, 100.0) as u8,
            ));
        } else {
            self.wheel_remainder = 0.0;
        }
        if let Some(next) = target_opacity
            && self.opacity != next
        {
            self.set_opacity(ui.ctx(), next);
            send_event(OverlayEvent::Opacity(next));
        }
        let active_hover = dial.hovered() || dial.dragged();
        let ink = if active_hover {
            theme::text_strong()
        } else {
            theme::text_normal()
        };
        let center = dial.rect.center();
        let radius = 12.5_f32;
        ui.painter()
            .circle_filled(center, radius, theme::control_backing(ui.ctx()));
        ui.painter()
            .circle_stroke(center, radius, Stroke::new(1.1, ink.gamma_multiply(0.24)));
        let fraction = (f32::from(self.opacity.percent()) / 100.0).clamp(0.0, 1.0);
        let arc_segments = 24usize;
        let arc_points: Vec<_> = (0..=arc_segments)
            .map(|step| {
                let angle = -std::f32::consts::FRAC_PI_2
                    + std::f32::consts::TAU * fraction * (step as f32 / arc_segments as f32);
                center + egui::vec2(angle.cos(), angle.sin()) * radius
            })
            .collect();
        ui.painter().add(egui::Shape::line(
            arc_points,
            Stroke::new(if active_hover { 1.9 } else { 1.5 }, ink.gamma_multiply(0.85)),
        ));
        ui.painter().text(
            center,
            egui::Align2::CENTER_CENTER,
            self.opacity.percent(),
            egui::FontId::proportional(10.5),
            ink,
        );
    }

    fn header(&mut self, ui: &mut egui::Ui) -> Rect {
        // Tooltips must never be painted over the area being captured.
        ui.ctx().all_styles_mut(|style| {
            style.interaction.tooltip_delay = if self.controls.ocr_enabled == Some(true) {
                f32::INFINITY
            } else {
                0.5
            };
            style.interaction.tooltip_grace_time = 0.0;
        });
        if self.collapsed {
            let (rect, response) = ui.allocate_exact_size(
                Vec2::splat(components::INPUT_TOGGLE_SIZE + 14.0),
                egui::Sense::click_and_drag(),
            );
            let response = response
                .on_hover_cursor(egui::CursorIcon::Grab)
                .on_hover_text(tr(self.language, "Expand floating bar"));
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "XRTranslate"));
            if !self.companion.visible() {
                let logo = rect.shrink(4.0);
                ui.painter().circle_filled(
                    logo.center(),
                    logo.width() * 0.5,
                    theme::content_backdrop(true).gamma_multiply(theme::backdrop_opacity(ui.ctx())),
                );
                if self.controls.translation_enabled {
                    let ring_color = if self.subtitles.vad_active {
                        Color32::from_rgb(16, 185, 129)
                    } else {
                        theme::primary()
                    };
                    ui.painter().circle_stroke(
                        logo.center(),
                        logo.width() * 0.5,
                        Stroke::new(2.0, ring_color),
                    );
                }
                egui::Image::new(egui::include_image!(
                    "../resources/branding/xrtranslate-logo.png"
                ))
                .corner_radius(255)
                .paint_at(ui, logo.shrink(5.0));
            }
            if response.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if response.clicked() {
                self.collapsed = false;
                send_event(OverlayEvent::CompanionDetached(false));
            }
            return rect;
        }
        panel(6)
            .multiply_with_opacity(theme::backdrop_opacity(ui.ctx()))
            .show(ui, |ui| {
                ui.spacing_mut().button_padding = Vec2::splat(4.0);
                let (bar, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), components::INPUT_TOGGLE_SIZE),
                    egui::Sense::hover(),
                );
                // Register background drag before child buttons so empty header space drags naturally.
                let bar_drag = ui.interact(bar, ui.make_persistent_id("drag_bar_bg"), egui::Sense::drag());
                let slot = |x| {
                    Rect::from_center_size(
                        egui::pos2(x, bar.center().y),
                        Vec2::splat(components::INPUT_TOGGLE_SIZE),
                    )
                };
                let drag = ui
                    .interact(
                        Rect::from_min_size(bar.min, egui::vec2(26.0, bar.height())),
                        ui.make_persistent_id("drag"),
                        egui::Sense::drag(),
                    )
                    .on_hover_cursor(egui::CursorIcon::Grab);
                ui.painter().rect_filled(
                    drag.rect.shrink2(egui::vec2(3.0, 6.0)),
                    7,
                    theme::control_backing(ui.ctx()),
                );
                if drag.hovered() || drag.dragged() || bar_drag.dragged() {
                    ui.painter().rect_filled(
                        drag.rect.shrink2(egui::vec2(1.0, 2.0)),
                        8,
                        theme::text_strong().gamma_multiply(0.08),
                    );
                }
                for x in [10.0, 15.0] {
                    for y in [-5.0, 0.0, 5.0] {
                        ui.painter().circle_filled(
                            egui::pos2(bar.left() + x, bar.center().y + y),
                            1.2,
                            theme::text_weak(),
                        );
                    }
                }
                if drag.drag_started() || bar_drag.drag_started() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                let collapse_rect = Rect::from_min_size(
                    bar.min + egui::vec2(26.0, 0.0),
                    egui::vec2(24.0, bar.height()),
                );
                ui.painter()
                    .rect_filled(collapse_rect, 10, theme::control_backing(ui.ctx()));
                let collapse = ui
                    .put(
                        collapse_rect,
                        egui::Button::new(
                            egui::Image::new(egui::include_image!(
                                "../../crates/xrtranslate-client-core/resources/icons/chevron-left.svg"
                            ))
                            .fit_to_exact_size(Vec2::splat(16.0))
                            .tint(theme::text_weak()),
                        )
                        .min_size(egui::vec2(24.0, bar.height()))
                        .corner_radius(10),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(tr(self.language, "Collapse floating bar"));
                if collapse.clicked() {
                    self.collapsed = true;
                    send_event(OverlayEvent::CompanionDetached(true));
                }
                let step = components::INPUT_TOGGLE_SIZE + 4.0;
                let inputs = usize::from(self.controls.microphone_enabled.is_some())
                    + usize::from(self.controls.system_audio_enabled.is_some())
                    + usize::from(self.controls.ocr_enabled.is_some())
                    + usize::from(self.controls.auto_input_available);
                let left = bar.left() + 72.0;
                let close_x = bar.right() - components::INPUT_TOGGLE_SIZE * 0.5;
                let right = (close_x - (inputs + 2) as f32 * step).max(left);
                let first = (bar.center().x - inputs as f32 * step * 0.5).clamp(left, right);
                let translation_x = first
                    + if self.controls.microphone_enabled.is_some() {
                        step
                    } else {
                        0.0
                    };
                let active = self.controls.translation_enabled;
                let label = tr(
                    self.language,
                    if active {
                        "Stop Translation"
                    } else {
                        "Start Translation"
                    },
                );
                let response = icon_button(ui, slot(translation_x), "translation", active, label);
                egui::Image::new(egui::include_image!(
                    "../../crates/xrtranslate-client-core/resources/icons/power.svg"
                ))
                .tint(if active || response.hovered() || response.has_focus() {
                    theme::text_strong()
                } else {
                    theme::text_weak()
                })
                .paint_at(ui, response.rect.shrink(7.0));
                if response.clicked() {
                    send_event(OverlayEvent::TranslationEnabled(!active));
                }
                use components::InputIcon;
                for (icon, enabled, x, id) in [
                    (
                        InputIcon::Microphone,
                        self.controls.microphone_enabled,
                        first,
                        "microphone_input",
                    ),
                    (
                        InputIcon::SystemAudio,
                        self.controls.system_audio_enabled,
                        translation_x + step,
                        "system_audio_input",
                    ),
                    (
                        InputIcon::Text,
                        self.controls.ocr_enabled,
                        translation_x
                            + if self.controls.system_audio_enabled.is_some() {
                                step * 2.0
                            } else {
                                step
                            },
                        "screen_text_input",
                    ),
                ] {
                    let Some(enabled) = enabled else { continue };
                    let label = tr(
                        self.language,
                        match (icon, enabled) {
                            (InputIcon::Microphone, true) => {
                                "Turn off microphone input (including meetings)"
                            }
                            (InputIcon::Microphone, false) => {
                                "Turn on microphone input (including meetings)"
                            }
                            (InputIcon::SystemAudio, true) => "Turn off system audio translation",
                            (InputIcon::SystemAudio, false) => "Turn on system audio translation",
                            (InputIcon::Text, true) => "Turn off screen text translation",
                            (InputIcon::Text, false) => "Turn on screen text translation",
                        },
                    );
                    let response = ui
                        .scope_builder(egui::UiBuilder::new().id_salt(id).max_rect(slot(x)), |ui| {
                            components::input_toggle_with_accent(
                                ui,
                                id,
                                enabled,
                                icon,
                                label,
                                Some(theme::text_strong()),
                            )
                        })
                        .inner;
                    if response.clicked() {
                        if matches!(icon, InputIcon::Text) {
                            self.recognition.invalidate();
                        }
                        send_event(match icon {
                            InputIcon::Microphone => OverlayEvent::MicrophoneEnabled(!enabled),
                            InputIcon::SystemAudio => OverlayEvent::SystemAudioEnabled(!enabled),
                            InputIcon::Text => OverlayEvent::OcrEnabled(!enabled),
                        });
                    }
                }
                if self.controls.auto_input_available {
                    let active = self.controls.auto_input_enabled;
                    let label = tr(
                        self.language,
                        if active {
                            "Turn off automatic typing of translations into the focused input"
                        } else {
                            "Turn on automatic typing of translations into the focused input"
                        },
                    );
                    let response = icon_button(
                        ui,
                        slot(first + inputs as f32 * step),
                        "auto_input",
                        active,
                        label,
                    );
                    paint_wave_pen(
                        ui.painter(),
                        response.rect.center(),
                        if active || response.hovered() || response.has_focus() {
                            theme::text_strong()
                        } else {
                            theme::text_weak()
                        },
                    );
                    if response.clicked() {
                        send_event(OverlayEvent::AutoInputEnabled(!active));
                    }
                }
                self.opacity_dial(ui, slot(close_x - step));
                let close = icon_button(
                    ui,
                    slot(close_x),
                    "close",
                    false,
                    tr(self.language, "Close"),
                );
                let center = close.rect.center();
                for y in [-1.0, 1.0] {
                    ui.painter().line_segment(
                        [
                            center + egui::vec2(-5.0, y * 5.0),
                            center + egui::vec2(5.0, -y * 5.0),
                        ],
                        Stroke::new(
                            1.6,
                            if close.hovered() {
                                theme::text_strong()
                            } else {
                                theme::text_weak()
                            },
                        ),
                    );
                }
                if close.clicked() {
                    self.close(ui.ctx());
                }
            })
            .response
            .rect
    }

    fn result(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        anchor: Rect,
        position: winit::dpi::PhysicalPosition<i32>,
    ) {
        let ocr_enabled = self.controls.ocr_enabled == Some(true);
        let ocr = self.ocr.as_ref().filter(|_| ocr_enabled);
        let ocr_busy = ocr.is_some_and(|ocr| ocr.busy);
        let waiting = self.controls.microphone_enabled == Some(true)
            || self.controls.system_audio_enabled == Some(true);
        // Keep the viewport alive between recognition passes, including empty
        // results. Recreating it also disrupts the capture exclusion region.
        if !ocr_enabled
            && self.subtitles.visible_entries.is_empty()
            && self.subtitles.partial_text.is_none()
            && !waiting
        {
            self.result.hide();
            return;
        }
        let Some(window) = frame.winit_window() else {
            return;
        };
        let scale = ctx.pixels_per_point();
        let desired = self.result.geometry.unwrap_or_else(|| {
            let work = (self.input.work_area(window) / scale).shrink(8.0);
            let anchor = anchor.translate(egui::vec2(position.x as f32, position.y as f32) / scale);
            if ocr_enabled {
                let size = egui::vec2(360.0, 312.0).min(work.size());
                return dock_ocr(anchor, size, work, None) * scale;
            }
            beside(anchor, work, |_| 240.0).unwrap_or_else(|| {
                let size = egui::vec2(320.0_f32.min(work.width()), 240.0_f32.min(work.height()));
                fit_rect(size, anchor.center(), work)
            }) * scale
        });
        // Move only after the frame settles. Recognition and translation updates
        // never reposition the panel or override a deliberate drag.
        let mut dock = None;
        if !ocr_enabled {
            self.result.docked_to = None;
        } else if let Some(frame) = self.recognition.settled_rect()
            && self.result.shown
            && self.result.docked_to != Some(frame)
        {
            let primary = self.input.work_area(window);
            let monitor = platform::monitor_for_region(window, frame).unwrap_or(primary);
            let work = if primary.intersects(monitor) {
                primary.intersect(monitor)
            } else {
                monitor
            };
            let work = (work / scale).shrink(8.0);
            let controller = self.controller_region.map(|r| {
                Rect::from_min_size(
                    egui::pos2(r.x as f32, r.y as f32),
                    egui::vec2(r.width as f32, r.height as f32),
                ) / scale
            });
            let current = desired / scale;
            if current.intersects(frame / scale)
                || !work.intersects(current)
            {
                dock = Some(dock_ocr(frame / scale, current.size(), work, controller) * scale);
            }
            self.result.docked_to = Some(frame);
        }
        let result = &mut self.result;
        let subtitles = &self.subtitles;
        let language = self.language;
        let mut close_requested = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("translation_results"),
            egui::ViewportBuilder::default()
                .with_title(tr(language, "Translation"))
                .with_inner_size([320.0, 240.0])
                .with_min_inner_size([120.0, 80.0])
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(true)
                .with_always_on_top()
                .with_active(false)
                .with_taskbar(false)
                .with_visible(false),
            |ui, _| {
                // Initial placement uses this window's DPI, which can differ from the bar's.
                let child_scale = ui.ctx().pixels_per_point();
                let actual = ui.ctx().input(|input| input.viewport().inner_rect);
                close_requested = ui.ctx().input(|input| input.viewport().close_requested());
                if !result.shown
                    && platform::prepare_transparent_viewport(tr(language, "Translation")).is_err()
                {
                    return;
                }
                place_viewport(ui.ctx(), desired, &mut result.shown);
                if let Some(target) = dock {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::OuterPosition(
                            target.min / child_scale,
                        ));
                }
                egui::CentralPanel::default()
                    .frame(
                        panel(10)
                            .fill(Color32::from_gray(250))
                            .corner_radius(0)
                            .multiply_with_opacity(theme::backdrop_opacity(ui.ctx())),
                    )
                    .show(ui, |ui| {
                        let (handle, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 12.0),
                            egui::Sense::hover(),
                        );
                        let drag = ui
                            .interact(
                                handle,
                                ui.make_persistent_id("drag_results"),
                                egui::Sense::drag(),
                            )
                            .on_hover_cursor(egui::CursorIcon::Grab);
                        let backing = theme::control_backing(ui.ctx());
                        ui.painter().rect_filled(
                            Rect::from_center_size(handle.center(), egui::vec2(32.0, 12.0)),
                            6,
                            if drag.hovered() || drag.dragged() {
                                backing.blend(theme::text_strong().gamma_multiply(0.08))
                            } else {
                                backing
                            },
                        );
                        for x in [-8.0, -4.0, 0.0, 4.0, 8.0] {
                            ui.painter().circle_filled(
                                handle.center() + egui::vec2(x, 0.0),
                                1.0,
                                theme::text_weak(),
                            );
                        }
                        // Activity belongs in the existing header, so capture
                        // and translation updates cannot shift the result list.
                        if ocr.is_some_and(|ocr| ocr.busy) {
                            egui::Spinner::new().color(theme::text_weak()).paint_at(
                                ui,
                                Rect::from_center_size(
                                    egui::pos2(handle.left() + 6.0, handle.center().y),
                                    Vec2::splat(12.0),
                                ),
                            );
                        }
                        if drag.drag_started() {
                            result.moving();
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
                        egui::ScrollArea::vertical()
                            .id_salt(("results", ocr_enabled))
                            .stick_to_bottom(!ocr_enabled)
                            .min_scrolled_height(0.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                result_contents(
                                    ui,
                                    language,
                                    subtitles,
                                    ocr,
                                    waiting,
                                    &mut result.copied,
                                );
                            });
                        let bounds = ui.max_rect().expand(10.0);
                        let corner = Rect::from_min_size(
                            ui.max_rect().right_bottom() - Vec2::splat(12.0),
                            Vec2::splat(12.0),
                        );
                        ui.painter().line_segment(
                            [corner.left_bottom(), corner.right_top()],
                            Stroke::new(3.5, backing),
                        );
                        ui.painter().line_segment(
                            [corner.left_bottom(), corner.right_top()],
                            Stroke::new(1.5, theme::text_weak()),
                        );
                        use egui::viewport::ResizeDirection::*;
                        let edge = 5.0;
                        let corner_sz = Vec2::splat(12.0);
                        for (zone, dir) in [
                            (
                                Rect::from_min_max(
                                    bounds.left_top() + egui::vec2(12.0, 0.0),
                                    egui::pos2(bounds.right() - 12.0, bounds.top() + edge),
                                ),
                                North,
                            ),
                            (
                                Rect::from_min_max(
                                    egui::pos2(bounds.left() + 12.0, bounds.bottom() - edge),
                                    bounds.right_bottom() - egui::vec2(12.0, 0.0),
                                ),
                                South,
                            ),
                            (
                                Rect::from_min_max(
                                    bounds.left_top() + egui::vec2(0.0, 12.0),
                                    egui::pos2(bounds.left() + edge, bounds.bottom() - 12.0),
                                ),
                                West,
                            ),
                            (
                                Rect::from_min_max(
                                    egui::pos2(bounds.right() - edge, bounds.top() + 12.0),
                                    bounds.right_bottom() - egui::vec2(0.0, 12.0),
                                ),
                                East,
                            ),
                            (Rect::from_min_size(bounds.left_top(), corner_sz), NorthWest),
                            (
                                Rect::from_min_size(
                                    bounds.right_top() - egui::vec2(12.0, 0.0),
                                    corner_sz,
                                ),
                                NorthEast,
                            ),
                            (
                                Rect::from_min_size(
                                    bounds.left_bottom() - egui::vec2(0.0, 12.0),
                                    corner_sz,
                                ),
                                SouthWest,
                            ),
                            (
                                Rect::from_min_size(bounds.right_bottom() - corner_sz, corner_sz),
                                SouthEast,
                            ),
                        ] {
                            if resize(ui, zone, dir) {
                                result.moving();
                            }
                        }
                    });
                if result.shown
                    && let Some(actual) = actual
                {
                    result.stacking.update(ui.ctx());
                    result.observe(actual * child_scale);
                }
            },
        );
        if close_requested {
            self.close(ctx);
        }
        if self.result.changing || self.result.copied.is_some() || ocr_busy {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

impl eframe::App for OverlayWindow {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        while let Ok(command) = self.receiver.try_recv() {
            self.ready = true;
            match command {
                OverlayCommand::Language(language) => self.language = language,
                OverlayCommand::Opacity(opacity) => self.set_opacity(ui.ctx(), opacity),
                OverlayCommand::Controls(controls) => {
                    if controls.ocr_enabled != self.controls.ocr_enabled {
                        self.recognition.invalidate();
                    }
                    self.controls = controls;
                }
                OverlayCommand::Subtitles(state) => self.subtitles = state,
                OverlayCommand::Composer(state) => self.composer.update(state),
                OverlayCommand::Ocr(state) => self.ocr = state,
                OverlayCommand::Companion(presentation) => self.companion.update(presentation),
                OverlayCommand::QuickTranslation(state) => {
                    self.quick
                        .get_or_insert_with(quick::Capsule::default)
                        .update(state);
                }
                OverlayCommand::Hide => {
                    self.closing = true;
                    self.close(ui.ctx());
                }
            }
        }
        if ui.ctx().input(|input| input.viewport().close_requested()) {
            self.close(ui.ctx());
        }
        if self.closing || !self.ready {
            return;
        }
        if let Some(quick) = &mut self.quick {
            if let Err(error) = quick.show(ui, frame, &mut self.input, self.language) {
                send_event(OverlayEvent::Failed(error));
                self.closing = true;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        let mut regions = Vec::new();
        let mut anchor = Rect::NOTHING;
        let collapsed = self.collapsed;
        let mut header_rect = Rect::NOTHING;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.inner_margin(4))
            .show(ui, |ui| {
                let header = self.header(ui);
                header_rect = header;
                regions.push((header, if collapsed { 8.0 } else { CORNER as f32 }));
                anchor = header;
                ui.add_space(GAP);
                if !collapsed && let Some(rect) = self.composer.show(ui, self.language) {
                    regions.push((rect.expand(3.0), 0.0));
                    anchor = anchor.union(rect);
                    ui.add_space(GAP);
                }
            });
        let Some(window) = frame.winit_window() else {
            return;
        };
        let position = window.inner_position().ok();
        let scale = ui.ctx().pixels_per_point();
        let bubble = if collapsed {
            let pointer = position.and_then(|origin| self.input.pointer_position_at(origin, scale));
            self.companion.paint(ui, header_rect, pointer)
        } else {
            None
        };
        let bubble = bubble.map(|rect| rect.intersect(ui.ctx().viewport_rect()));
        if let Some(rect) = bubble {
            regions.push((rect, 0.0));
        }
        // Windows clips painting as well as input to this region. Include only
        // popups painted this pass, with their shadows, until they disappear.
        let popups = ui.ctx().memory(|memory| {
            memory
                .areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|layer| {
                    matches!(layer.order, egui::Order::Tooltip | egui::Order::Foreground)
                })
                .filter_map(|layer| memory.area_rect(layer.id).map(|rect| (layer, rect)))
                .collect::<Vec<_>>()
        });
        let shadow = ui.ctx().global_style().visuals.popup_shadow.margin();
        ui.ctx().graphics(|graphics| {
            regions.extend(popups.into_iter().filter_map(|(layer, rect)| {
                graphics
                    .get(layer)
                    .filter(|paint| !paint.is_empty())
                    .map(|_| (rect.expand(1.0) + shadow, 0.0))
            }));
        });
        if self
            .input
            .update(&regions, scale)
            .is_err()
        {
            self.close(ui.ctx());
            return;
        }
        if !self.shown {
            window.set_visible(true);
            self.shown = true;
        }
        self.stacking.update(ui.ctx());
        let Some(position) = position.or_else(|| window.inner_position().ok()) else {
            return;
        };
        let origin = egui::vec2(position.x as f32, position.y as f32);
        let bounds = regions
            .iter()
            .fold(Rect::NOTHING, |bounds, (rect, _)| bounds.union(*rect));
        let bounds = bounds * scale;
        let region = Some(OverlayRegion {
            x: position.x + bounds.left().floor() as i32,
            y: position.y + bounds.top().floor() as i32,
            width: (bounds.right().ceil() - bounds.left().floor()) as u32,
            height: (bounds.bottom().ceil() - bounds.top().floor()) as u32,
        });
        if self.controller_region != region {
            self.controller_region = region;
            send_event(OverlayEvent::ControllerRegionChanged(region));
        }
        if self.controls.ocr_enabled == Some(true) {
            let full_work = self.input.work_area(window);
            let work = full_work.shrink(8.0 * scale);
            let size = egui::vec2(440.0, 220.0) * scale;
            let center = anchor.center_bottom() * scale
                + origin
                + egui::vec2(0.0, size.y * 0.5 + 8.0 * scale);
            let initial = fit_rect(size.min(work.size()), center, work);
            let ocr_busy = self.ocr.as_ref().is_some_and(|ocr| ocr.busy);
            let ocr_blocks = self
                .ocr
                .as_ref()
                .map(|ocr| ocr.blocks.as_slice())
                .unwrap_or(&[]);
            if let Err(error) = self.recognition.show(
                ui.ctx(),
                initial,
                full_work,
                window,
                self.language,
                ocr_busy,
                self.controls.ocr_always_show,
                ocr_blocks,
                [self.result.geometry, Some(bounds.translate(origin))],
            ) {
                send_event(OverlayEvent::Failed(error));
                self.close(ui.ctx());
                return;
            }
            if let Some(geometry) = self.recognition.geometry {
                anchor = geometry.translate(-origin) / scale;
            }
        } else {
            self.recognition.hide();
        }
        self.result(ui.ctx(), frame, anchor, position);
    }
}

fn result_contents(
    ui: &mut egui::Ui,
    language: UiLanguage,
    subtitles: &OverlayState,
    ocr: Option<&OcrOverlayState>,
    waiting: bool,
    copied: &mut Option<(usize, Instant)>,
) {
    if copied
        .as_ref()
        .is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(900))
    {
        *copied = None;
    }
    let size = subtitles.font_size.clamp(10, 32) as f32;
    if let Some(status) = ocr
        .filter(|ocr| ocr.blocks.iter().all(|b| !b.translated.is_empty()))
        .and_then(|ocr| ocr.status.as_ref())
    {
        ui.add(egui::Label::new(RichText::new(status).color(theme::text_weak())).truncate())
            .on_hover_text(status);
        ui.add_space(GAP);
    }
    if ocr.is_some_and(|ocr| ocr.paused) {
        ui.label(
            RichText::new(tr(language, "OCR paused"))
                .size((size * 0.78).max(11.0))
                .color(Color32::from_rgb(217, 119, 6)),
        );
        ui.add_space(GAP * 0.5);
    }
    if let Some(ocr) = ocr {
        let ordered_blocks = ocr::reading_order(&ocr.blocks);
        if !ordered_blocks.is_empty() {
            for (idx, block) in ordered_blocks.iter().enumerate() {
                // Reserve each row before its translation arrives. Cached
                // results can finish out of order, but labels stay aligned.
                if block.translated.is_empty() {
                    let failed = !ocr.busy && ocr.status.is_some();
                    let label = if failed {
                        tr(language, "Translation failed")
                    } else {
                        "…"
                    };
                    let row = panel(10).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(&block.source)
                                .size(size * 0.8)
                                .color(theme::text_weak()),
                        );
                        ui.label(RichText::new(label).size(size).color(theme::text_weak()));
                    });
                    if failed && let Some(error) = &ocr.status {
                        row.response.on_hover_text(error);
                    }
                    ui.add_space(GAP);
                    continue;
                }
                let card_id = 10_000 + idx;
                let just_copied = copied.is_some_and(|(c, _)| c == card_id);
                match card(
                    ui,
                    card_id,
                    language,
                    &block.source,
                    &block.translated,
                    size,
                    false,
                    false,
                    true,
                    just_copied,
                ) {
                    CardCopy::None => {}
                    CardCopy::Translated => {
                        ui.ctx().copy_text(block.translated.clone());
                        send_event(OverlayEvent::CopyText(block.translated.clone()));
                        *copied = Some((card_id, Instant::now()));
                    }
                    CardCopy::Source => {
                        ui.ctx().copy_text(block.source.clone());
                        send_event(OverlayEvent::CopyText(block.source.clone()));
                        *copied = Some((card_id, Instant::now()));
                    }
                }
                ui.add_space(GAP);
            }
        } else if ocr.status.is_none()
            && subtitles.visible_entries.is_empty()
            && subtitles.partial_text.is_none()
        {
            let hint = if ocr.busy {
                tr(language, "Recognizing screen text…")
            } else if ocr.paused {
                tr(language, "OCR paused")
            } else {
                tr(language, "Place the frame over text to translate")
            };
            card(
                ui,
                usize::MAX,
                language,
                "",
                hint,
                size,
                false,
                ocr.busy,
                false,
                false,
            );
        }
    }
    for (index, entry) in subtitles.visible_entries.iter().enumerate() {
        let just_copied = copied.is_some_and(|(idx, _)| idx == index);
        match card(
            ui,
            index,
            language,
            &entry.source,
            &entry.translated,
            size,
            entry.vad_active,
            entry.live,
            !entry.translated.trim().is_empty(),
            just_copied,
        ) {
            CardCopy::None => {}
            CardCopy::Translated => {
                ui.ctx().copy_text(entry.translated.clone());
                send_event(OverlayEvent::CopyText(entry.translated.clone()));
                *copied = Some((index, Instant::now()));
            }
            CardCopy::Source => {
                ui.ctx().copy_text(entry.source.clone());
                send_event(OverlayEvent::CopyText(entry.source.clone()));
                *copied = Some((index, Instant::now()));
            }
        }
        ui.add_space(GAP);
    }
    if let Some(partial) = &subtitles.partial_text {
        card(
            ui,
            usize::MAX - 1,
            language,
            "",
            partial,
            size,
            subtitles.vad_active,
            true,
            false,
            false,
        );
    } else if subtitles.visible_entries.is_empty() && ocr.is_none() && waiting {
        card(
            ui,
            usize::MAX,
            language,
            "",
            tr(language, "Waiting for speech"),
            size,
            subtitles.vad_active,
            false,
            false,
            false,
        );
    }
}

fn panel(margin: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(theme::content_backdrop(true))
        .stroke(Stroke::new(1.0, theme::border().gamma_multiply(0.35)))
        .corner_radius(CORNER)
        .inner_margin(margin)
}

/// Keep glyph edges readable over arbitrary desktop content as their backing fades.
/// Menus and tooltips have their own opaque surfaces.
fn outline_floating_text(ui: &mut egui::Ui) {
    let outline = Color32::WHITE.gamma_multiply(1.0 - theme::backdrop_opacity(ui.ctx()));
    if outline.a() == 0 {
        return;
    }
    let pixel = 1.0 / ui.ctx().pixels_per_point();
    ui.ctx().graphics_mut(|layers| {
        let Some(list) = layers.get_mut(ui.layer_id()) else {
            return;
        };
        for index in 0..list.next_idx().0 {
            list.mutate_shape(egui::layers::ShapeIdx(index), |item| {
                let egui::Shape::Text(text) = &item.shape else {
                    return;
                };
                let mut strokes = Vec::with_capacity(5);
                for offset in [Vec2::X, -Vec2::X, Vec2::Y, -Vec2::Y] {
                    let mut edge = text.clone();
                    edge.pos += offset * pixel;
                    edge.override_text_color = Some(outline);
                    strokes.push(egui::Shape::Text(edge));
                }
                strokes.push(std::mem::replace(&mut item.shape, egui::Shape::Noop));
                item.shape = egui::Shape::Vec(strokes);
            });
        }
    });
}

fn icon_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: &str,
    active: bool,
    label: &str,
) -> egui::Response {
    ui.scope_builder(egui::UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
        components::compact_icon_button(ui, id, active, label, Some(theme::text_strong()))
    })
    .inner
}

fn paint_wave_pen(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    let tip = center + egui::vec2(-7.0, 6.0);
    let axis = egui::vec2(1.0, -1.0) * std::f32::consts::FRAC_1_SQRT_2;
    let normal = egui::vec2(1.0, 1.0) * std::f32::consts::FRAC_1_SQRT_2;
    painter.add(egui::Shape::line(
        vec![
            tip + axis * 4.0 + normal * 2.2,
            tip,
            tip + axis * 4.0 - normal * 2.2,
        ],
        stroke,
    ));
    // The diagonal audio waveform forms the shaft, without a solid pen barrel.
    let wave = (0..=36)
        .map(|index| {
            let t = index as f32 / 36.0;
            tip + axis * (4.0 + 17.0 * t) + normal * ((t * std::f32::consts::TAU * 3.0).sin() * 2.8)
        })
        .collect();
    painter.add(egui::Shape::line(wave, stroke));
    painter.add(egui::Shape::line(
        vec![
            tip,
            center + egui::vec2(-9.0, 9.0),
            center + egui::vec2(-4.0, 9.0),
            center + egui::vec2(-1.0, 7.5),
            center + egui::vec2(2.0, 9.0),
            center + egui::vec2(7.0, 9.0),
        ],
        stroke,
    ));
}

enum CardCopy {
    None,
    Translated,
    Source,
}

fn card(
    ui: &mut egui::Ui,
    index: usize,
    language: UiLanguage,
    source: &str,
    translated: &str,
    size: f32,
    active: bool,
    live: bool,
    copyable: bool,
    just_copied: bool,
) -> CardCopy {
    let border = if just_copied {
        theme::primary()
    } else if active {
        theme::text_strong()
    } else if live {
        theme::text_normal()
    } else {
        theme::border()
    };
    let inner = panel(10)
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(
            if just_copied { 1.4 } else { 1.0 },
            border.gamma_multiply(if just_copied { 0.85 } else { 0.35 }),
        ))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !source.is_empty() {
                ui.label(
                    RichText::new(source)
                        .size(size * 0.8)
                        .color(theme::text_weak()),
                );
            }
            if !translated.is_empty() {
                ui.label(
                    RichText::new(translated)
                        .size(size)
                        .color(theme::text_strong()),
                );
            }
        });
    if !copyable {
        return CardCopy::None;
    }
    let rect = inner.response.rect.intersect(ui.clip_rect());
    let has_source = !source.trim().is_empty();
    let src_btn_rect = Rect::from_center_size(
        egui::pos2(inner.response.rect.right() - 16.0, inner.response.rect.top() + 14.0),
        Vec2::splat(20.0),
    );
    let mut copy_source_clicked = false;
    let pointer_in_card = ui.rect_contains_pointer(rect);
    if has_source && !just_copied && pointer_in_card {
        let src_resp = ui
            .interact(
                src_btn_rect,
                ui.make_persistent_id(("floating_card_copy_src", index)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tr(language, "Copy source"));
        ui.painter().rect_filled(
            src_btn_rect,
            6,
            if src_resp.hovered() {
                theme::text_strong().gamma_multiply(0.14)
            } else {
                theme::control_backing(ui.ctx())
            },
        );
        egui::Image::new(egui::include_image!(
            "../../crates/xrtranslate-client-core/resources/icons/copy.svg"
        ))
        .tint(if src_resp.hovered() {
            theme::text_strong()
        } else {
            theme::text_weak()
        })
        .paint_at(ui, src_btn_rect.shrink(4.0));
        copy_source_clicked = src_resp.clicked();
    }
    let response = ui
        .interact(
            rect,
            ui.make_persistent_id(("floating_card_copy", index)),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tr(
            language,
            if just_copied {
                "Copied"
            } else {
                "Click to copy translation"
            },
        ));
    if response.hovered() && !just_copied {
        ui.painter().rect_stroke(
            inner.response.rect,
            CORNER,
            Stroke::new(1.0, theme::text_normal().gamma_multiply(0.45)),
            egui::StrokeKind::Inside,
        );
    }
    if just_copied {
        let badge = Rect::from_center_size(
            egui::pos2(inner.response.rect.right() - 14.0, inner.response.rect.top() + 14.0),
            Vec2::splat(14.0),
        );
        egui::Image::new(egui::include_image!(
            "../../crates/xrtranslate-client-core/resources/icons/check.svg"
        ))
        .tint(theme::primary())
        .paint_at(ui, badge);
    }
    if copy_source_clicked {
        CardCopy::Source
    } else if response.clicked() {
        CardCopy::Translated
    } else {
        CardCopy::None
    }
}

fn resize(ui: &mut egui::Ui, rect: Rect, direction: egui::viewport::ResizeDirection) -> bool {
    use egui::viewport::ResizeDirection::*;
    let cursor = match direction {
        North | South => egui::CursorIcon::ResizeVertical,
        East | West => egui::CursorIcon::ResizeHorizontal,
        NorthWest | SouthEast => egui::CursorIcon::ResizeNwSe,
        NorthEast | SouthWest => egui::CursorIcon::ResizeNeSw,
    };
    let response = ui
        .interact(
            rect,
            ui.make_persistent_id(("resize", direction as u8)),
            egui::Sense::drag(),
        )
        .on_hover_cursor(cursor);
    if response.drag_started() {
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
    response.drag_started()
}

fn place_viewport(ctx: &egui::Context, desired: Rect, shown: &mut bool) {
    if *shown {
        return;
    }
    let scale = ctx.pixels_per_point();
    let desired = desired.round() / scale;
    let (actual, outer) = ctx.input(|input| {
        let viewport = input.viewport();
        (viewport.inner_rect, viewport.outer_rect)
    });
    if actual.is_some_and(|actual| rect_matches(actual, desired, 1.0 / scale)) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        *shown = true;
    } else {
        if actual.is_none_or(|actual| actual.min.distance(desired.min) > 1.0 / scale) {
            // Borderless Windows windows can still have a one-pixel client
            // inset. Position the client area, not the invisible native border.
            let inset = actual
                .zip(outer)
                .map_or(Vec2::ZERO, |(inner, outer)| inner.min - outer.min);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(desired.min - inset));
        }
        if actual.is_none_or(|actual| (actual.size() - desired.size()).length() > 1.0 / scale) {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(desired.size()));
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

fn rect_matches(a: Rect, b: Rect, tolerance: f32) -> bool {
    a.min.distance(b.min) <= tolerance && (a.size() - b.size()).length() <= tolerance
}

fn fit_rect(size: Vec2, center: egui::Pos2, bounds: Rect) -> Rect {
    // Equal sizes can invert the clamp range by a fraction at noninteger DPI.
    let max = (bounds.max - size).max(bounds.min);
    Rect::from_min_size((center - size * 0.5).clamp(bounds.min, max), size)
}

fn side_spaces(anchor: Rect, bounds: Rect) -> [Rect; 4] {
    let gap = 8.0;
    [
        Rect::from_min_max(egui::pos2(anchor.right() + gap, bounds.top()), bounds.max),
        Rect::from_min_max(bounds.min, egui::pos2(anchor.left() - gap, bounds.bottom())),
        Rect::from_min_max(bounds.min, egui::pos2(bounds.right(), anchor.top() - gap)),
        Rect::from_min_max(egui::pos2(bounds.left(), anchor.bottom() + gap), bounds.max),
    ]
    .map(|space| space.intersect(bounds))
}

/// Prefer a top-aligned side column, then a strip below or above. For a
/// full-screen selection the result window is masked out of the captured image.
fn dock_ocr(anchor: Rect, size: Vec2, work: Rect, controller: Option<Rect>) -> Rect {
    let gap = 8.0;
    let candidates = [
        egui::pos2(anchor.right() + gap, anchor.top()),
        egui::pos2(anchor.left() - size.x - gap, anchor.top()),
        egui::pos2(anchor.left(), anchor.bottom() + gap),
        egui::pos2(anchor.left(), anchor.top() - size.y - gap),
        work.right_top() - egui::vec2(size.x, 0.0),
        work.right_bottom() - size,
        work.left_top(),
        work.left_bottom() - egui::vec2(0.0, size.y),
    ];
    let cost = |r: Rect| {
        let overlap = r.intersect(anchor);
        let area = if overlap.is_positive() {
            overlap.area()
        } else {
            0.0
        };
        (
            controller.is_some_and(|bar| bar.intersects(r)),
            area.round() as u64,
        )
    };
    candidates
        .into_iter()
        .map(|pos| fit_rect(size, pos + size * 0.5, work))
        .min_by_key(|r| cost(*r))
        .unwrap()
}

fn beside(anchor: Rect, bounds: Rect, height_for_width: impl Fn(f32) -> f32) -> Option<Rect> {
    side_spaces(anchor, bounds)
        .into_iter()
        .filter(|space| space.width() >= 120.0 && space.height() >= 80.0)
        .map(|space| {
            let width = 320.0_f32.min(space.width());
            let height = height_for_width(width).clamp(80.0, 360.0);
            let size = egui::vec2(width, height.min(space.height()));
            let rect = fit_rect(size, anchor.center(), space);
            (
                rect,
                (height - size.y) / height,
                rect.center().distance_sq(anchor.center()),
            )
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)))
        .map(|(rect, _, _)| rect)
}

fn send_event(event: OverlayEvent) {
    let mut stdout = std::io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &event).is_ok() {
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }
}
