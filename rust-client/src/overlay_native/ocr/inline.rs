//! Click-through annotations use screen coordinates independently of the
//! movable capture frame and the scrollable translation history.
use super::{
    OverlayEvent, OverlayRegion, ScreenTextBlock, WindowStacking, capture_region, platform,
    reading_order, send_event,
};
use eframe::egui::{self, Color32, Rect, pos2, vec2};

const TITLE: &str = "XRTranslate OCR annotations";

#[derive(Default)]
pub(super) struct Inline {
    monitor: Option<Rect>,
    shown: bool,
    stacking: WindowStacking,
    masks: Vec<OverlayRegion>,
}

impl Inline {
    pub(super) fn clear(&mut self) {
        if !self.masks.is_empty() {
            send_event(OverlayEvent::InlineRegions(Vec::new()));
        }
        *self = Self::default();
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        monitor: Rect,
        selection: Rect,
        obstacles: [Option<Rect>; 2],
        blocks: &[ScreenTextBlock],
    ) -> Result<(), String> {
        if self.monitor != Some(monitor) {
            self.shown = false;
            self.monitor = Some(monitor);
        }
        let mut outcome = Ok(());
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("ocr_annotations"),
            egui::ViewportBuilder::default()
                .with_title(TITLE)
                .with_decorations(false)
                .with_transparent(true)
                .with_mouse_passthrough(true)
                .with_always_on_top()
                .with_active(false)
                .with_taskbar(false)
                .with_visible(false),
            |ui, _| {
                if !self.shown {
                    if let Err(error) = platform::prepare_annotation_viewport(TITLE) {
                        outcome = Err(error);
                        return;
                    }
                    super::place_viewport(ui.ctx(), monitor, &mut self.shown);
                }
                if !self.shown {
                    return;
                }
                self.stacking.update(ui.ctx());
                let scale = ui.ctx().pixels_per_point();
                let offset = monitor.min.to_vec2();
                let local = |r: Rect| r.translate(-offset) / scale;
                let mut occupied: Vec<_> = obstacles.into_iter().flatten().map(local).collect();
                let frame = local(selection);
                occupied.push(Rect::from_center_size(
                    frame.center_top() - vec2(0., 22.),
                    vec2(136., 30.),
                ));
                let cards = paint(ui, frame, occupied, blocks);
                let masks: Vec<_> = cards
                    .into_iter()
                    .map(|r| (r.expand(2.) * scale).translate(offset))
                    .filter(|r| r.intersects(selection))
                    .map(capture_region)
                    .collect();
                if masks != self.masks {
                    send_event(OverlayEvent::InlineRegions(masks.clone()));
                    self.masks = masks;
                }
            },
        );
        outcome
    }
}

fn paint(
    ui: &egui::Ui,
    frame: Rect,
    mut occupied: Vec<Rect>,
    blocks: &[ScreenTextBlock],
) -> Vec<Rect> {
    let bounds = ui.max_rect().shrink(8.);
    let ordered = reading_order(blocks);
    let sources: Vec<_> = ordered
        .iter()
        .map(|b| {
            Rect::from_min_size(
                frame.min + frame.size() * vec2(b.x, b.y),
                frame.size() * vec2(b.width, b.height),
            )
        })
        .collect();
    // Group neighboring rows once, including untranslated rows. Require a
    // shared horizontal span so a wide heading cannot join two columns.
    let mut columns: Vec<(Rect, Rect)> = Vec::new();
    let mut indices = Vec::with_capacity(sources.len());
    for &src in &sources {
        let index = columns.iter().rposition(|(area, common)| {
            let gap = src.top() - area.bottom();
            gap >= -src.height() * 0.25
                && gap <= 4. * src.height()
                && src.left() < common.right()
                && src.right() > common.left()
                && area.right().max(src.right()) - common.right().min(src.right()) <= 220.
                && common.left().max(src.left()) - area.left().min(src.left()) <= 220.
        });
        if let Some(i) = index {
            let (area, common) = &mut columns[i];
            *area = area.union(src);
            *common = common.intersect(src);
            indices.push(i);
        } else {
            indices.push(columns.len());
            columns.push((src, src));
        }
    }
    occupied.extend(sources.iter().copied());
    let mut cards = Vec::new();
    let pad = vec2(9., 5.);
    let ink = Color32::WHITE;
    for ((block, src), i) in ordered.iter().zip(&sources).zip(indices) {
        let text = block.translated.trim();
        if text.is_empty() {
            continue;
        }
        let galley =
            ui.painter()
                .layout(text.to_owned(), egui::FontId::proportional(15.), ink, 320.);
        let size = galley.size() + pad * 2.;
        let column = columns[i].0;
        let gap = 8.;
        let y = src.center().y - size.y * 0.5;
        let x = src
            .left()
            .clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
        // Keep the same side down the column, even for short translations.
        let mut right = column.right() + gap;
        let mut left = column.left() - gap;
        if frame.right() - column.right() < 64. && bounds.right() - frame.right() > 180. {
            right = frame.right() + 18.;
        }
        if column.left() - frame.left() < 64. && frame.left() - bounds.left() > 180. {
            left = frame.left() - 18.;
        }
        let mut starts = [
            pos2(right, y),
            pos2(left - size.x, y),
            pos2(src.right() + gap, y),
            pos2(src.left() - gap - size.x, y),
            pos2(x, src.bottom() + gap),
            pos2(x, src.top() - gap - size.y),
        ];
        if bounds.right() - right < 180. && left - bounds.left() > bounds.right() - right {
            starts.swap(0, 1);
        }
        let fits = |r: &Rect| {
            bounds.contains_rect(*r) && !occupied.iter().any(|b| b.expand(3.).intersects(*r))
        };
        let rect = [0., 0.5, -0.5, 1., -1.]
            .into_iter()
            .flat_map(|row| {
                starts.map(move |p| Rect::from_min_size(p + vec2(0., row * (size.y + 4.)), size))
            })
            .find(fits);
        let Some(rect) = rect else { continue };
        let (a, b) = if rect.left() > src.right() {
            (*src, rect)
        } else {
            (rect, *src)
        };
        if b.left() - a.right() > 32. && (a.center().y - b.center().y).abs() < 1. {
            let from = a.right_center() + vec2(6., 0.);
            let to = b.left_center() - vec2(4., 0.);
            if !occupied
                .iter()
                .any(|r| r.intersects(Rect::from_two_pos(from, to).expand(1.)))
            {
                cards.push(Rect::from_two_pos(from, to).expand(1.));
                for (width, ink) in [
                    (2., Color32::from_black_alpha(90)),
                    (1., Color32::from_white_alpha(155)),
                ] {
                    ui.painter()
                        .line_segment([from, to], egui::Stroke::new(width, ink));
                }
            }
        }
        ui.painter()
            .rect_filled(rect, 7, Color32::from_rgba_unmultiplied(22, 29, 43, 245));
        ui.painter().rect_stroke(
            rect,
            7,
            egui::Stroke::new(1., Color32::from_white_alpha(90)),
            egui::StrokeKind::Inside,
        );
        ui.painter().galley(rect.min + pad, galley, ink);
        occupied.push(rect);
        cards.push(rect);
    }
    cards
}
