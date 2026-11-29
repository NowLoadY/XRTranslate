//! Another view of the same companion; behavior and dialogue stay with its owner.
use super::{Gaze, Presentation, PresentationSampler, Speech};
use eframe::egui::{self, Id, Pos2, Rect};
use std::time::Duration;

#[derive(Default)]
pub struct Surface {
    presentation: Presentation,
    sampler: PresentationSampler,
    speech: Speech,
    local_gaze: Gaze,
}

impl Surface {
    pub fn visible(&self) -> bool {
        self.presentation.visible
    }

    pub fn update(&mut self, mut presentation: Presentation) {
        if !presentation.visible {
            // The toolbar handle remains, but hidden dialogue must not retain
            // stale text, placement, opacity, or a native bubble hit region.
            presentation.speech = Speech::default();
            self.speech = Speech::default();
        }
        // Record receipt even if the surface is currently hidden and not painted.
        self.sampler.sample(&presentation);
        self.presentation = presentation;
    }

    pub fn paint(&mut self, ui: &egui::Ui, body: Rect, pointer: Option<Pos2>) -> Option<Rect> {
        if !self.visible() {
            return None;
        }
        let frame = self.sampler.sample(&self.presentation);
        self.speech = frame.speech.on_surface(&self.speech);
        let id = Id::unique("desktop_companion");
        let dt = ui.ctx().input(|input| input.stable_dt.clamp(0.0, 0.05));
        let center = body.center() + egui::vec2(0.0, 3.0);
        // Keep the existing toolbar hit target while reducing the visible model.
        let radius = body.height() * 0.24;
        let raw_gaze =
            pointer.map_or(Gaze::default(), |point| Gaze::toward(point - center, 180.0));
        // Quantize tiny distant cursor tremors so an idle cursor keeps the 3D cache warm.
        let quantize = |angle: f32| (angle / 0.004).round() * 0.004;
        let gaze = Gaze {
            yaw: quantize(raw_gaze.yaw),
            pitch: quantize(raw_gaze.pitch),
        };
        let alpha = if dt > 0.0 {
            1.0 - (-dt / 0.14).exp()
        } else {
            0.0
        };
        let mut gaze_moving = false;
        for (current, target) in [
            (&mut self.local_gaze.yaw, gaze.yaw),
            (&mut self.local_gaze.pitch, gaze.pitch),
        ] {
            if (*current - target).abs() <= 0.0015 {
                *current = target;
            } else {
                *current += (target - *current) * alpha;
                if (*current - target).abs() <= 0.0015 {
                    *current = target;
                } else {
                    gaze_moving = true;
                }
            }
        }
        let mut pose = frame.pose;
        // Local attention adds to the owner's nods and expressive head motion.
        pose.gaze.yaw += self.local_gaze.yaw;
        pose.gaze.pitch += self.local_gaze.pitch;
        let painter = ui
            .ctx()
            .layer_painter(egui::LayerId::new(egui::Order::Foreground, id));
        frame
            .appearance
            .model()
            .paint(&painter, id, center, radius, pose);
        let bubble_active = self.speech.paint(
            &painter,
            ui.ctx().viewport_rect().shrink(4.0),
            center,
            radius,
            frame.clock,
            dt,
        );
        let speech_animating = bubble_active
            && (!self.speech.completed(frame.clock) || self.speech.finished(frame.clock));
        let motion_delay = frame
            .motion
            .as_ref()
            .map_or(Duration::from_millis(80), |motion| {
                motion.repaint_after(frame.clock)
            });
        let repaint_after = if gaze_moving || speech_animating {
            Duration::from_millis(16)
        } else {
            motion_delay.clamp(Duration::from_millis(16), Duration::from_millis(80))
        };
        ui.ctx().request_repaint_after(repaint_after);
        self.speech.bounds()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::avatar::{Expression, Motion};

    #[test]
    fn surface_paces_active_gaze_at_60fps_then_relaxes_when_settled() {
        let ctx = egui::Context::default();
        let mut surface = Surface::default();
        let mut motion = Motion::default();
        let pose = motion.advance(0.2, Expression::Calm, Gaze::default(), 0.0);
        surface.update(Presentation {
            pose,
            clock: 0.2,
            visible: true,
            motion: Some(motion),
            ..Presentation::default()
        });
        let body = Rect::from_min_size(Pos2::new(20.0, 20.0), egui::vec2(50.0, 50.0));
        let cursor = Some(Pos2::new(220.0, 80.0));

        let mut first_repaint = Duration::MAX;
        for step in 0..40 {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(460.0, 360.0)));
            input.time = Some(step as f64 * 0.03);
            input.predicted_dt = 0.03;
            let mut output = ctx.run_ui(input, |ui| {
                surface.paint(ui, body, cursor);
            });
            output.textures_delta.clear();
            if step == 0 {
                first_repaint = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            }
        }
        assert!(
            first_repaint <= Duration::from_millis(16),
            "active head turn must request 60 FPS frame pacing, got {first_repaint:?}"
        );

        let mut input = egui::RawInput::default();
        input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(460.0, 360.0)));
        input.time = Some(1.5);
        input.predicted_dt = 0.03;
        let mut output = ctx.run_ui(input, |ui| {
            surface.paint(ui, body, cursor);
        });
        output.textures_delta.clear();
        let settled_repaint = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(
            settled_repaint >= Duration::from_millis(75),
            "settled idle avatar should relax polling to ~80ms, got {settled_repaint:?}"
        );
    }
}
