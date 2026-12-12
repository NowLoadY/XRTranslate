//! Independently movable, click-through OCR viewfinder with fullscreen/region
//! switching, inline translations, and hover tooltips.
use super::{GAP, WindowStacking, place_viewport, platform, resize, send_event, theme};
use crate::i18n::{UiLanguage, tr};
use crate::overlay_ipc::{OverlayEvent, OverlayRegion};
use eframe::egui::{self, Color32, Rect, Stroke, Vec2};
use std::time::{Duration, Instant};
use xrtranslate_client_core::screen_text::ScreenTextBlock;

mod inline;

const TITLE: &str = "XRTranslate OCR";

#[derive(Default)]
pub(super) struct OcrWindow {
    pub geometry: Option<Rect>,
    saved_region_geometry: Option<Rect>,
    fullscreen: bool,
    expanded_anchor: Option<Rect>,
    input: Option<platform::InputRegion>,
    shown: bool,
    inline: inline::Inline,
    pending: Option<(OverlayRegion, Instant)>,
    reported: Option<OverlayRegion>,
    stacking: WindowStacking,
}

enum FrameAction {
    None,
    ToggleFullscreen,
    ToggleAlwaysShow,
    Close,
}

impl OcrWindow {
    pub(super) fn settled_rect(&self) -> Option<Rect> {
        self.reported.and(self.geometry)
    }

    pub fn invalidate(&mut self) {
        self.pending = None;
        if self.reported.take().is_some() {
            send_event(OverlayEvent::RegionChanging);
        }
    }

    pub fn hide(&mut self) {
        self.inline.clear();
        self.invalidate();
        self.expanded_anchor = None;
        self.input = None;
        self.shown = false;
        self.stacking = WindowStacking::default();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        initial: Rect,
        work_area: Rect,
        window: &winit::window::Window,
        language: UiLanguage,
        busy: bool,
        always_show: bool,
        blocks: &[ScreenTextBlock],
        obstacles: [Option<Rect>; 2],
    ) -> Result<(), String> {
        let desired = self.geometry.unwrap_or(initial);
        let mut outcome = Ok(());
        let mut pointer_active = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("ocr_selection"),
            egui::ViewportBuilder::default()
                .with_title(TITLE)
                .with_inner_size([440.0, 220.0])
                .with_min_inner_size([136.0, 76.0])
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(true)
                .with_always_on_top()
                .with_active(false)
                .with_taskbar(false)
                .with_visible(false),
            |ui, _| {
                outcome = self.ui(
                    ui,
                    desired,
                    initial,
                    work_area,
                    window,
                    language,
                    always_show,
                    blocks,
                    &mut pointer_active,
                );
            },
        );
        if always_show
            && self.shown
            && let Some(region) = self.reported
            && blocks.iter().any(|b| !b.translated.trim().is_empty())
        {
            let selection = Rect::from_min_size(
                egui::pos2(region.x as f32, region.y as f32),
                egui::vec2(region.width as f32, region.height as f32),
            );
            let monitor = platform::monitor_for_region(window, selection).unwrap_or(work_area);
            self.inline
                .show(ctx, monitor, selection, obstacles, blocks)?;
        } else {
            self.inline.clear();
        }
        let interval = if pointer_active && (!blocks.is_empty() || always_show) {
            33
        } else if busy {
            80
        } else {
            140
        };
        ctx.request_repaint_after(Duration::from_millis(interval));
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn ui(
        &mut self,
        ui: &mut egui::Ui,
        desired: Rect,
        initial: Rect,
        work_area: Rect,
        window: &winit::window::Window,
        language: UiLanguage,
        always_show: bool,
        blocks: &[ScreenTextBlock],
        pointer_active: &mut bool,
    ) -> Result<(), String> {
        if ui.ctx().input(|input| input.viewport().close_requested()) {
            self.hide();
            send_event(OverlayEvent::OcrEnabled(false));
            return Ok(());
        }
        if self.input.is_none() {
            let input = platform::InputRegion::for_viewport(TITLE)?;
            input.exclude_from_capture();
            self.input = Some(input);
        }
        let scale = ui.ctx().pixels_per_point();
        let actual = ui.ctx().input(|input| input.viewport().inner_rect);
        let pointer = actual.and_then(|rect| {
            let origin = winit::dpi::PhysicalPosition::new(
                (rect.min.x * scale).round() as i32,
                (rect.min.y * scale).round() as i32,
            );
            self.input
                .as_ref()
                .and_then(|input| input.pointer_position_at(origin, scale))
        });

        let mut regions = Vec::new();
        let (selection, moving, action) =
            recognition_area(ui, &mut regions, language, self.fullscreen, always_show);

        *pointer_active = pointer.is_some_and(|p| selection.expand(40.0).contains(p));

        // The shaped input region already passes clicks through the interior.
        // Whole-window passthrough would also disable the handles and pin button.
        if self.shown && !moving && !blocks.is_empty() && !always_show {
            render_hover_translations(
                ui,
                selection,
                blocks,
                pointer,
                &mut self.expanded_anchor,
                &mut regions,
            );
        } else {
            self.expanded_anchor = None;
        }

        match action {
            FrameAction::None => {}
            FrameAction::ToggleFullscreen => {
                self.invalidate();
                self.expanded_anchor = None;
                let target = if self.fullscreen {
                    self.fullscreen = false;
                    self.saved_region_geometry.take().unwrap_or(initial)
                } else {
                    let region = actual.map_or(desired, |rect| rect * scale);
                    self.saved_region_geometry = Some(region);
                    self.fullscreen = true;
                    platform::monitor_for_region(window, region).unwrap_or(work_area)
                };
                self.geometry = Some(target);
                self.shown = false;
                self.input.as_ref().unwrap().set_window_rect(target);
                // The next frame places or confirms the new rectangle before
                // reporting a stable capture region.
                ui.ctx().request_repaint();
                return Ok(());
            }
            FrameAction::ToggleAlwaysShow => {
                self.expanded_anchor = None;
                send_event(OverlayEvent::OcrAlwaysShow(!always_show));
            }
            FrameAction::Close => {
                self.hide();
                send_event(OverlayEvent::OcrEnabled(false));
                return Ok(());
            }
        }
        self.input.as_mut().unwrap().update(&regions, scale)?;
        place_viewport(ui.ctx(), desired, &mut self.shown);
        if self.shown
            && let Some(actual) = actual
        {
            self.stacking.update(ui.ctx());
            self.geometry = Some(actual * scale);
            if moving {
                self.invalidate();
            }
            self.observe(capture_region(
                selection.translate(actual.min.to_vec2()) * scale,
            ));
        }
        Ok(())
    }

    fn observe(&mut self, region: OverlayRegion) {
        let now = Instant::now();
        if self.pending.is_none_or(|(previous, _)| previous != region) {
            self.invalidate();
            self.pending = Some((region, now));
        }
        if self.reported != Some(region)
            && self.pending.is_some_and(|(_, changed)| {
                now.duration_since(changed) >= Duration::from_millis(300)
            })
        {
            self.reported = Some(region);
            send_event(OverlayEvent::RegionChanged(region));
        }
    }
}

fn frame_rect(window: Rect, fullscreen: bool) -> Rect {
    if fullscreen {
        window.shrink(2.0)
    } else {
        let mut rect = window.shrink(4.0);
        rect.min.y += 24.0;
        rect
    }
}

fn capture_region(rect: Rect) -> OverlayRegion {
    OverlayRegion {
        x: rect.left().ceil() as i32,
        y: rect.top().ceil() as i32,
        width: (rect.right().floor() - rect.left().ceil()).max(1.0) as u32,
        height: (rect.bottom().floor() - rect.top().ceil()).max(1.0) as u32,
    }
}

// Monochrome hairline viewfinder: crisp on both light and dark screens,
// with a quiet 3-action capsule (Fullscreen/Region + Pin Always-Show + Close).
fn recognition_area(
    ui: &mut egui::Ui,
    regions: &mut Vec<(Rect, f32)>,
    language: UiLanguage,
    fullscreen: bool,
    always_show: bool,
) -> (Rect, bool, FrameAction) {
    let rect = frame_rect(ui.max_rect(), fullscreen);
    let mut moving = false;
    let mut action = FrameAction::None;
    let painter = ui.painter();

    // Clean, bold monochrome frame drawn strictly inside `rect` so Windows
    // `SetWindowRgn` never clips the outer contrast stroke.
    let (frame_w, outer_alpha, inner_w, inner_alpha) = if fullscreen {
        (2.5, 135, 1.0, 180)
    } else {
        (3.5, 210, 1.5, 240)
    };
    painter.rect_stroke(
        rect,
        2.0,
        Stroke::new(frame_w, Color32::from_rgba_unmultiplied(20, 24, 32, outer_alpha)),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect.shrink(1.0),
        1.5,
        Stroke::new(inner_w, Color32::from_rgba_unmultiplied(255, 255, 255, inner_alpha)),
        egui::StrokeKind::Inside,
    );

    if !fullscreen {
        use egui::viewport::ResizeDirection::*;
        for (edge, direction) in [
            (
                Rect::from_min_max(rect.left_top(), rect.right_top() + egui::vec2(0.0, GAP)),
                North,
            ),
            (
                Rect::from_min_max(
                    rect.left_bottom() - egui::vec2(0.0, GAP),
                    rect.right_bottom(),
                ),
                South,
            ),
            (
                Rect::from_min_max(rect.left_top(), rect.left_bottom() + egui::vec2(GAP, 0.0)),
                West,
            ),
            (
                Rect::from_min_max(rect.right_top() - egui::vec2(GAP, 0.0), rect.right_bottom()),
                East,
            ),
            (
                Rect::from_min_size(rect.left_top(), Vec2::splat(12.0)),
                NorthWest,
            ),
            (
                Rect::from_min_size(rect.right_top() - egui::vec2(12.0, 0.0), Vec2::splat(12.0)),
                NorthEast,
            ),
            (
                Rect::from_min_size(
                    rect.left_bottom() - egui::vec2(0.0, 12.0),
                    Vec2::splat(12.0),
                ),
                SouthWest,
            ),
            (
                Rect::from_min_size(rect.right_bottom() - Vec2::splat(12.0), Vec2::splat(12.0)),
                SouthEast,
            ),
        ] {
            let edge = edge.expand(3.0).intersect(ui.max_rect());
            moving |= resize(ui, edge, direction);
            regions.push((edge, 0.0));
        }
    } else {
        let edge_w = 3.0;
        regions.push((
            Rect::from_min_max(rect.left_top(), rect.right_top() + egui::vec2(0.0, edge_w)),
            0.0,
        ));
        regions.push((
            Rect::from_min_max(
                rect.left_bottom() - egui::vec2(0.0, edge_w),
                rect.right_bottom(),
            ),
            0.0,
        ));
        regions.push((
            Rect::from_min_max(rect.left_top(), rect.left_bottom() + egui::vec2(edge_w, 0.0)),
            0.0,
        ));
        regions.push((
            Rect::from_min_max(rect.right_top() - egui::vec2(edge_w, 0.0), rect.right_bottom()),
            0.0,
        ));
    }

    // Minimal monochrome top capsule: drag bar (region mode) + Fullscreen/Region + Pin + Close.
    let bar_w = if fullscreen { 90.0 } else { 128.0 };
    let bar_h = 22.0;
    let bar_y = if fullscreen {
        rect.top() + bar_h * 0.5 + 4.0
    } else {
        (rect.top() - 12.0).max(bar_h * 0.5 + 1.0)
    };
    let bar = Rect::from_center_size(egui::pos2(rect.center().x, bar_y), egui::vec2(bar_w, bar_h));
    ui.painter().rect_filled(
        bar,
        11,
        Color32::from_rgb(248, 248, 250),
    );
    ui.painter().rect_stroke(
        bar,
        11,
        Stroke::new(0.8, theme::border().gamma_multiply(0.35)),
        egui::StrokeKind::Inside,
    );

    let btn_sz = egui::vec2(25.0, 20.0);
    let btn_gap = 2.0;
    if !fullscreen {
        let controls_w = btn_sz.x * 3.0 + btn_gap * 2.0 + 6.0;
        let drag_rect = Rect::from_min_max(
            bar.min + egui::vec2(4.0, 1.0),
            egui::pos2((bar.right() - controls_w).max(bar.left() + 20.0), bar.bottom() - 1.0),
        );
        let drag = ui
            .interact(
                drag_rect,
                ui.make_persistent_id("drag_ocr"),
                egui::Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::Grab);
        let pill_color = if drag.hovered() || drag.dragged() {
            theme::text_normal()
        } else {
            theme::text_weak().gamma_multiply(0.65)
        };
        ui.painter().rect_filled(
            Rect::from_center_size(drag_rect.center(), egui::vec2(16.0, 2.5)),
            1.25,
            pill_color,
        );
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            moving = true;
        }
    }

    let mut x = bar.right() - 4.0 - btn_sz.x;
    let close_rect = Rect::from_min_size(egui::pos2(x, bar.center().y - btn_sz.y * 0.5), btn_sz);
    x -= btn_sz.x + btn_gap;
    let pin_rect = Rect::from_min_size(egui::pos2(x, bar.center().y - btn_sz.y * 0.5), btn_sz);
    x -= btn_sz.x + btn_gap;
    let fs_rect = Rect::from_min_size(egui::pos2(x, bar.center().y - btn_sz.y * 0.5), btn_sz);

    let fs_resp = frame_capsule_button(
        ui,
        fs_rect,
        "ocr_fullscreen",
        false,
        if fullscreen {
            tr(language, "Region translation")
        } else {
            tr(language, "Full screen translation")
        },
        if fullscreen {
            egui::include_image!(
                "../../../crates/xrtranslate-client-core/resources/icons/media-collapse.svg"
            )
        } else {
            egui::include_image!(
                "../../../crates/xrtranslate-client-core/resources/icons/media-expand.svg"
            )
        },
    );
    if fs_resp.clicked() {
        action = FrameAction::ToggleFullscreen;
    }

    let pin_resp = frame_capsule_button(
        ui,
        pin_rect,
        "ocr_always_show",
        always_show,
        if always_show {
            tr(language, "Hover to show translations")
        } else {
            tr(language, "Pin translations")
        },
        egui::include_image!("../../../crates/xrtranslate-client-core/resources/icons/pin.svg"),
    );
    if pin_resp.clicked() {
        action = FrameAction::ToggleAlwaysShow;
    }

    let close_resp = frame_capsule_button(
        ui,
        close_rect,
        "ocr_close",
        false,
        tr(language, "Close"),
        egui::include_image!("../../../crates/xrtranslate-client-core/resources/icons/x.svg"),
    );
    if close_resp.clicked() {
        action = FrameAction::Close;
    }

    regions.push((bar, 11.0));
    let capture_inset = if fullscreen { 3.0 } else { 10.0 };
    (rect.shrink(capture_inset), moving, action)
}

/// Hover display: draw ultra-thin monochrome hairline frames on all translated
/// blocks. Hovering thickens the frame and expands a selectable translation
/// card; moving out retracts it.
fn render_hover_translations(
    ui: &mut egui::Ui,
    selection: Rect,
    blocks: &[ScreenTextBlock],
    pointer: Option<egui::Pos2>,
    expanded_anchor: &mut Option<Rect>,
    regions: &mut Vec<(Rect, f32)>,
) {
    let bounds = selection.shrink(2.0);
    if !bounds.is_positive() {
        *expanded_anchor = None;
        return;
    }

    let translated_indices: Vec<usize> = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.translated.trim().is_empty())
        .map(|(i, _)| i)
        .collect();

    if translated_indices.is_empty() {
        *expanded_anchor = None;
        return;
    }

    let norm_rect = |b: &ScreenTextBlock| {
        Rect::from_min_size(egui::pos2(b.x, b.y), egui::vec2(b.width, b.height))
    };
    let screen_rect = |b: &ScreenTextBlock| {
        Rect::from_min_size(
            egui::pos2(
                selection.left() + b.x * selection.width(),
                selection.top() + b.y * selection.height(),
            ),
            egui::vec2(
                (b.width * selection.width()).max(10.0),
                (b.height * selection.height()).max(10.0),
            ),
        )
    };

    // Match existing expanded anchor to the closest spatially overlapping block so
    // re-translated content in the same location stays expanded seamlessly.
    let mut expanded_idx = expanded_anchor.and_then(|anchor| {
        translated_indices
            .iter()
            .copied()
            .filter_map(|idx| {
                let candidate = norm_rect(&blocks[idx]);
                spatial_match_score(anchor, candidate).map(|score| (idx, score))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(idx, _)| idx)
    });

    let hovered_idx = pointer.and_then(|pos| {
        translated_indices
            .iter()
            .copied()
            .filter(|&idx| screen_rect(&blocks[idx]).expand(4.0).contains(pos))
            .min_by(|&a, &b| {
                screen_rect(&blocks[a])
                    .area()
                    .total_cmp(&screen_rect(&blocks[b]).area())
            })
    });

    // Hovering any translated block automatically expands it (unless the user is
    // currently dragging to select text inside an already-expanded card).
    let dragging = ui.ctx().input(|i| i.pointer.primary_down());
    if !dragging && let Some(idx) = hovered_idx {
        expanded_idx = Some(idx);
    }
    *expanded_anchor = expanded_idx.map(|idx| norm_rect(&blocks[idx]));

    // 1. Draw dynamic monochrome hairline boxes for all translated regions.
    // Only thin perimeter strips enter `regions`, so clicks on original text
    // always pass straight through to the underlying application.
    let thin_outer = Color32::from_rgba_unmultiplied(0, 0, 0, 80);
    let thin_inner = Color32::from_rgba_unmultiplied(255, 255, 255, 195);
    let thick_outer = Color32::from_rgba_unmultiplied(0, 0, 0, 150);
    let thick_inner = Color32::from_rgba_unmultiplied(255, 255, 255, 245);

    for &idx in &translated_indices {
        let rect = screen_rect(&blocks[idx]);
        let active = expanded_idx == Some(idx) || hovered_idx == Some(idx);
        if active {
            ui.painter().rect_stroke(
                rect,
                2.0,
                Stroke::new(2.2, thick_outer),
                egui::StrokeKind::Inside,
            );
            ui.painter().rect_stroke(
                rect.shrink(0.75),
                1.5,
                Stroke::new(1.2, thick_inner),
                egui::StrokeKind::Inside,
            );
            push_perimeter_regions(rect, 2.5, regions);
        } else {
            ui.painter().rect_stroke(
                rect,
                1.5,
                Stroke::new(1.2, thin_outer),
                egui::StrokeKind::Inside,
            );
            ui.painter().rect_stroke(
                rect.shrink(0.5),
                1.0,
                Stroke::new(0.7, thin_inner),
                egui::StrokeKind::Inside,
            );
            push_perimeter_regions(rect, 1.8, regions);
        }
    }

    // 2. Render selectable translation popover for the active hovered/expanded block.
    if let Some(idx) = expanded_idx {
        let src_rect = screen_rect(&blocks[idx]);
        let text = &blocks[idx].translated;
        let ink = Color32::from_rgb(24, 28, 36);
        let max_w = (bounds.width() * 0.55).clamp(160.0, 380.0);
        let font_id = egui::FontId::proportional(13.5);
        let galley = ui.painter().layout(text.clone(), font_id.clone(), ink, max_w);
        let pad = egui::vec2(10.0, 6.5);
        let card_sz = egui::vec2(galley.size().x + pad.x * 2.0 + 4.0, galley.size().y + pad.y * 2.0);
        let gap = 5.0;

        let candidates = [
            egui::pos2(src_rect.left(), src_rect.bottom() + gap),
            egui::pos2(src_rect.left(), src_rect.top() - gap - card_sz.y),
            egui::pos2(src_rect.right() + gap, src_rect.top()),
            egui::pos2(src_rect.left() - gap - card_sz.x, src_rect.top()),
        ];
        let chosen_min = candidates
            .into_iter()
            .find(|pos| bounds.contains_rect(Rect::from_min_size(*pos, card_sz)))
            .unwrap_or_else(|| {
                egui::pos2(
                    src_rect
                        .left()
                        .clamp(bounds.left(), (bounds.right() - card_sz.x).max(bounds.left())),
                    (src_rect.bottom() + gap)
                        .clamp(bounds.top(), (bounds.bottom() - card_sz.y).max(bounds.top())),
                )
            });
        let card_rect = Rect::from_min_size(chosen_min, card_sz);

        ui.painter().rect_filled(
            card_rect,
            8.0,
            Color32::from_rgba_unmultiplied(252, 250, 247, 246),
        );
        ui.painter().rect_stroke(
            card_rect,
            8.0,
            Stroke::new(0.85, Color32::from_rgba_unmultiplied(24, 28, 36, 75)),
            egui::StrokeKind::Inside,
        );

        let inner_rect = card_rect.shrink2(pad);
        ui.scope_builder(
            egui::UiBuilder::new()
                .id_salt(("ocr_expanded_text", idx))
                .max_rect(inner_rect),
            |ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(text).font(font_id).color(ink))
                        .wrap()
                        .selectable(true),
                );
            },
        );
        regions.push((card_rect, 8.0));

        // Retract when the cursor leaves both the block, the card, and the bridge
        // between them (never retract while actively drag-selecting text).
        if !dragging {
            let bridge = bridge_rect(src_rect, card_rect);
            let inside = pointer.is_some_and(|p| {
                src_rect.expand(8.0).contains(p)
                    || card_rect.expand(10.0).contains(p)
                    || bridge.contains(p)
            });
            if !inside {
                *expanded_anchor = None;
            }
        }
    }
}

fn push_perimeter_regions(rect: Rect, thickness: f32, regions: &mut Vec<(Rect, f32)>) {
    regions.push((
        Rect::from_min_max(rect.left_top(), egui::pos2(rect.right(), rect.top() + thickness)),
        0.0,
    ));
    regions.push((
        Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - thickness), rect.right_bottom()),
        0.0,
    ));
    regions.push((
        Rect::from_min_max(rect.left_top(), egui::pos2(rect.left() + thickness, rect.bottom())),
        0.0,
    ));
    regions.push((
        Rect::from_min_max(egui::pos2(rect.right() - thickness, rect.top()), rect.right_bottom()),
        0.0,
    ));
}

/// Forgiving corridor between a source block and its adjacent translation card
/// so moving the cursor from the block into the card to select text never retracts it.
fn bridge_rect(a: Rect, b: Rect) -> Rect {
    let h_overlap_min = a.left().max(b.left());
    let h_overlap_max = a.right().min(b.right());
    if h_overlap_max > h_overlap_min {
        return Rect::from_min_max(
            egui::pos2(h_overlap_min - 6.0, a.top().min(b.top())),
            egui::pos2(h_overlap_max + 6.0, a.bottom().max(b.bottom())),
        );
    }
    let v_overlap_min = a.top().max(b.top());
    let v_overlap_max = a.bottom().min(b.bottom());
    if v_overlap_max > v_overlap_min {
        return Rect::from_min_max(
            egui::pos2(a.left().min(b.left()), v_overlap_min - 6.0),
            egui::pos2(a.right().max(b.right()), v_overlap_max + 6.0),
        );
    }
    a.union(b)
}

/// Returns a similarity score when two normalized text block rects occupy
/// essentially the same spot on screen (tolerating small width/height shifts
/// when a subtitle or label updates in place).
fn spatial_match_score(a: Rect, b: Rect) -> Option<f32> {
    let inter = a.intersect(b);
    let inter_area = if inter.is_positive() { inter.area() } else { 0.0 };
    let union_area = (a.area() + b.area() - inter_area).max(1e-6);
    let iou = inter_area / union_area;
    let center_dist = a.center().distance(b.center());
    let y_close = (a.center().y - b.center().y).abs() <= a.height().max(b.height()) * 0.65;
    if iou >= 0.25 || (center_dist <= 0.07 && y_close) {
        Some(iou + (0.1 - center_dist).max(0.0))
    } else {
        None
    }
}

fn frame_capsule_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: &str,
    active: bool,
    label: &str,
    icon: egui::ImageSource<'static>,
) -> egui::Response {
    let response = ui
        .interact(rect, ui.make_persistent_id(id), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    if active {
        ui.painter().rect_filled(rect, 7, theme::primary());
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 7, theme::text_strong().gamma_multiply(0.08));
    }
    let tint = if active {
        Color32::WHITE
    } else if response.hovered() {
        theme::text_strong()
    } else {
        theme::text_weak()
    };
    egui::Image::new(icon)
        .tint(tint)
        .paint_at(ui, Rect::from_center_size(rect.center(), Vec2::splat(14.0)));
    response.on_hover_text(label)
}

/// Group by a fixed row midpoint so small OCR coordinate jitter doesn't
/// reorder neighboring labels or chain adjacent rows together.
pub(super) fn reading_order(blocks: &[ScreenTextBlock]) -> Vec<&ScreenTextBlock> {
    let mut ordered: Vec<_> = blocks.iter().collect();
    ordered.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut rest = ordered.as_mut_slice();
    while let Some(first) = rest.first() {
        let mid = first.y + first.height * 0.5;
        let end = rest.partition_point(|b| b.y <= mid).max(1);
        let (row, next) = rest.split_at_mut(end);
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        rest = next;
    }
    ordered
}
