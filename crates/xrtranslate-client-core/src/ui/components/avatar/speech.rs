//! Screen-space speech, independent of the model's pose and the page's behavior.
use crate::ui::theme;
use eframe::egui::{self, Color32, FontId, Painter, Pos2, Rect, Vec2};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;

/// Comfortable single-utterance budget for a floating speech bubble (~140 Latin
/// characters or ~70 CJK characters, at most 4 lines). Overlong messages such as
/// raw error dumps are shortened with an ellipsis instead of paginating.
const MAX_SPEECH_UNITS: usize = 140;
const MAX_SPEECH_LINES: usize = 4;
const ELLIPSIS: &str = "…";
const ELLIPSIS_UNITS: usize = 2;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Speech {
    text: Cow<'static, str>,
    end: usize,
    next_letter: f64,
    last_letter: Option<f64>,
    dismiss_at: Option<f64>,
    #[serde(default)]
    held: bool,
    #[serde(default)]
    min_dismiss_at: Option<f64>,
    #[serde(skip)]
    position: Option<Pos2>,
    #[serde(skip)]
    direction: Option<Vec2>,
    #[serde(skip)]
    settled_for: f32,
    #[serde(skip)]
    size: Vec2,
    #[serde(skip)]
    opacity: f32,
}

impl Speech {
    /// Reuse dialogue timing on another surface without its desktop position.
    pub fn on_surface(&self, previous: &Self) -> Self {
        Self {
            position: previous.position,
            direction: previous.direction,
            settled_for: previous.settled_for,
            size: previous.size,
            opacity: previous.opacity,
            ..self.clone()
        }
    }

    pub fn say(&mut self, text: impl Into<Cow<'static, str>>, now: f64) {
        self.text = truncate_speech(text.into());
        self.end = 0;
        self.next_letter = now;
        self.last_letter = None;
        self.dismiss_at = None;
        self.held = false;
        self.min_dismiss_at = None;
        self.settled_for = 0.0;
    }

    /// Reveal a narrated line at its natural typing speed while keeping the bubble
    /// visible for at least `seconds` so bundled voice playback is not cut short.
    pub fn say_timed(&mut self, text: impl Into<Cow<'static, str>>, now: f64, seconds: f64) {
        self.say(text, now);
        if seconds.is_finite() && seconds > 0.0 {
            self.min_dismiss_at = Some(now + seconds);
        }
    }

    pub fn finished(&self, now: f64) -> bool {
        self.text.is_empty() || (!self.held && self.dismiss_at.is_some_and(|at| now >= at))
    }

    /// Keep the last page readable until the owner changes or dismisses it.
    pub fn hold(&mut self) {
        self.held = true;
    }

    /// Typing and the final reading interval have both completed.
    pub fn completed(&self, now: f64) -> bool {
        self.end == self.text.len() && now >= self.next_letter
    }

    /// Stop typing and let the existing bubble fade from its current position.
    pub fn dismiss(&mut self, now: f64) {
        self.held = false;
        self.dismiss_at = Some(now);
        self.last_letter = None;
    }

    /// Optional interaction owned by the caller; decorative speech stays passive.
    pub fn dismiss_on_click(&mut self, ctx: &egui::Context, id: egui::Id, now: f64) {
        if self.finished(now) {
            return;
        }
        let Some(bounds) = self.bounds() else { return };
        // Hit only the bubble body, not its tail or shadow.
        let hit = bounds.shrink(17.0).intersect(ctx.viewport_rect());
        let response = egui::Area::new(id)
            .order(egui::Order::Foreground)
            .fixed_pos(hit.min)
            .default_size(hit.size())
            .constrain(false)
            .fade_in(false)
            .sense(egui::Sense::click())
            .show(ctx, |ui| {
                ui.allocate_space(hit.size());
            })
            .response
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() {
            self.dismiss(now);
            ctx.request_repaint();
        }
    }

    /// Use a caller-owned clock so dialogue pauses with its scene.
    pub fn advance(&mut self, now: f64) -> f32 {
        if self.finished(now) {
            return 0.0;
        }
        while self.end < self.text.len() && now >= self.next_letter {
            let letter = self.text[self.end..].graphemes(true).next().unwrap();
            self.end += letter.len();
            let delay = letter_delay(letter);
            self.last_letter =
                (delay < 0.15 && !letter.trim().is_empty()).then_some(self.next_letter);
            self.next_letter += delay;
            if self.end == self.text.len() {
                let count = self.text.graphemes(true).count() as f64;
                let reading_time = (count * 0.028).clamp(1.6, 3.0);
                // Keep the finished message readable even after a delayed frame.
                let next_at = self.next_letter.max(now) + reading_time;
                let dismiss = self
                    .min_dismiss_at
                    .map_or(next_at, |min_at| next_at.max(min_at));
                self.next_letter = dismiss;
                self.dismiss_at = Some(dismiss);
            }
        }
        self.last_letter.map_or(0.0, |at| {
            let age = ((now - at) / 0.12).clamp(0.0, 1.0) as f32;
            (age * std::f32::consts::PI).sin().max(0.0) * 0.65
        })
    }

    /// Paint without a widget or hit region; the bubble never steals page input.
    pub fn paint(
        &mut self,
        painter: &Painter,
        bounds: Rect,
        anchor: Pos2,
        radius: f32,
        now: f64,
        dt: f32,
    ) -> bool {
        self.paint_avoiding(painter, bounds, anchor, radius, now, dt, &[], true)
    }

    pub fn paint_avoiding(
        &mut self,
        painter: &Painter,
        bounds: Rect,
        anchor: Pos2,
        radius: f32,
        now: f64,
        dt: f32,
        occupied: &[Rect],
        settled: bool,
    ) -> bool {
        // A delayed frame or a resumed window should not skip the gentle reveal.
        let dt = dt.clamp(0.0, 0.05);
        let visible = !self.finished(now);
        let target_opacity = if visible { 1.0 } else { 0.0 };
        let fade_time = if visible { 0.22 } else { 0.35 };
        self.opacity += (target_opacity - self.opacity) * (1.0 - (-dt / fade_time).exp());
        if self.opacity < 0.005 && !visible {
            self.position = None;
            self.direction = None;
            self.size = Vec2::ZERO;
            return false;
        }

        let width_limit = if bounds.height() < 72.0 { 340.0 } else { 260.0 };
        let max_width = (bounds.width() - radius * 3.0 - 44.0).clamp(80.0, width_limit);
        let galley = painter.layout(
            self.text[..self.end].to_owned(),
            FontId::proportional(14.0),
            theme::text_strong(),
            max_width,
        );
        let desired_size = (galley.size() + egui::vec2(28.0, 22.0))
            .max(egui::vec2(38.0, 40.0))
            .min(bounds.size());
        if self.size == Vec2::ZERO {
            self.size = egui::vec2(38.0, 40.0).min(bounds.size());
        }
        // Keep the bubble's gentle expansion as letters arrive, including a
        // smooth contraction when a shorter sentence replaces the current one.
        self.size += (desired_size - self.size) * (1.0 - (-dt / 0.12).exp());
        self.size = self.size.min(bounds.size());
        // Use the full utterance to choose a stable side ahead of typing.
        let full_size = (painter
            .layout(
                self.text.as_ref().to_owned(),
                FontId::proportional(14.0),
                theme::text_strong(),
                max_width,
            )
            .size()
            + egui::vec2(28.0, 22.0))
        .max(egui::vec2(38.0, 40.0))
        .min(bounds.size());
        let body = body_bounds(anchor, radius);
        self.settled_for = if settled {
            (self.settled_for + dt).min(1.0)
        } else {
            0.0
        };
        // Keep a readable sentence on the same side even when nearby page
        // elements change. Only a substantially clipped or body-covering bubble
        // may relocate, after the avatar has rested for a full second.
        let direction = match self.direction {
            Some(direction)
                if !visible
                    || self.settled_for < 1.0
                    || bubble_placement_usable(
                        bounds, body, anchor, radius, full_size, direction,
                    ) =>
            {
                direction
            }
            _ => bubble_direction(
                bounds,
                body,
                anchor,
                radius,
                full_size,
                occupied,
                self.direction,
            ),
        };
        self.direction = Some(direction);
        let target = bubble_center(anchor, radius, self.size, direction);
        let position = self.position.get_or_insert(target);
        *position += (target - *position) * (1.0 - (-dt / 0.32).exp());
        // The chosen side and final position use the same visible bounds.
        *position = bounds.shrink2(self.size * 0.5).clamp(*position);
        let rect = Rect::from_center_size(*position, self.size);
        let mut painter = painter.with_clip_rect(bounds);
        painter.multiply_opacity(self.opacity);
        let backdrop = theme::backdrop_opacity(painter.ctx());
        let fill = Color32::from_rgba_unmultiplied(252, 252, 253, 245).gamma_multiply(backdrop);
        painter.add(
            egui::epaint::Shadow {
                offset: [0, 3],
                blur: 14,
                spread: 0,
                color: Color32::from_black_alpha(16).gamma_multiply(backdrop),
            }
            .as_shape(rect, egui::CornerRadius::same(16)),
        );
        if !rect.contains(anchor) {
            let toward = anchor - rect.center();
            let horizontal = toward.x.abs() / rect.width() > toward.y.abs() / rect.height();
            let normal = if horizontal {
                egui::vec2(toward.x.signum(), 0.0)
            } else {
                egui::vec2(0.0, toward.y.signum())
            };
            let edge =
                rect.center() + egui::vec2(normal.x * rect.width(), normal.y * rect.height()) * 0.5;
            let tangent = egui::vec2(-normal.y, normal.x) * 5.0;
            painter.add(egui::Shape::convex_polygon(
                vec![
                    edge - tangent,
                    edge + toward.normalized() * 10.0,
                    edge + tangent,
                ],
                fill,
                egui::Stroke::NONE,
            ));
        }
        painter.rect_filled(rect, 16.0, fill);
        painter
            .with_clip_rect(rect.shrink2(egui::vec2(12.0, 9.0)))
            .galley(
                rect.min + egui::vec2(14.0, 11.0),
                galley,
                theme::text_strong(),
            );
        visible || (self.opacity - target_opacity).abs() > 0.005
    }

    /// Visible pixels, including the tail and soft shadow, for native surfaces.
    pub fn bounds(&self) -> Option<Rect> {
        self.position
            .filter(|_| self.opacity >= 0.005)
            .map(|center| Rect::from_center_size(center, self.size).expand(17.0))
    }
}

/// Place interactive content using the same space/occlusion policy as speech.
pub fn popup_rect(bounds: Rect, anchor: Pos2, radius: f32, size: Vec2, occupied: &[Rect]) -> Rect {
    let size = size.min(bounds.size());
    let direction = bubble_direction(
        bounds,
        body_bounds(anchor, radius),
        anchor,
        radius,
        size,
        occupied,
        Some(Vec2::DOWN),
    );
    let center = bounds
        .shrink2(size * 0.5)
        .clamp(bubble_center(anchor, radius, size, direction));
    Rect::from_center_size(center, size)
}

fn body_bounds(anchor: Pos2, radius: f32) -> Rect {
    Rect::from_min_max(
        anchor - egui::vec2(radius * 1.3, radius * 1.7),
        anchor + egui::vec2(radius * 1.3, radius * 1.1),
    )
    .expand(4.0)
}

fn bubble_center(anchor: Pos2, radius: f32, size: Vec2, direction: Vec2) -> Pos2 {
    anchor
        + egui::vec2(
            direction.x * (radius * 1.3 + 20.0 + size.x * 0.5),
            direction.y
                * (radius * if direction.y < 0.0 { 1.7 } else { 1.1 } + 20.0 + size.y * 0.5),
        )
}

fn bubble_placement_usable(
    bounds: Rect,
    body: Rect,
    anchor: Pos2,
    radius: f32,
    size: Vec2,
    direction: Vec2,
) -> bool {
    let target = Rect::from_center_size(bubble_center(anchor, radius, size, direction), size);
    let center = bounds.shrink2(size * 0.5).clamp(target.center());
    let rect = Rect::from_center_size(center, size);
    target.intersect(bounds).area() >= target.area() * 0.6
        && rect.intersect(body).area() <= body.area() * 0.4
}

fn bubble_direction(
    bounds: Rect,
    body: Rect,
    anchor: Pos2,
    radius: f32,
    size: Vec2,
    occupied: &[Rect],
    previous: Option<Vec2>,
) -> Vec2 {
    let score = |direction| {
        let target = Rect::from_center_size(bubble_center(anchor, radius, size, direction), size);
        let center = bounds.shrink2(size * 0.5).clamp(target.center());
        let rect = Rect::from_center_size(center, size);
        occupied
            .iter()
            .map(|obstacle| rect.intersect(*obstacle).area())
            .sum::<f32>()
            + rect.intersect(body).area() * 8.0
            + (target.area() - target.intersect(bounds).area()) * 4.0
            - if previous == Some(direction) {
                rect.area() * 0.1
            } else {
                0.0
            }
    };
    [
        egui::vec2(-1.0, 0.0),
        egui::vec2(1.0, 0.0),
        egui::vec2(0.0, -1.0),
        egui::vec2(0.0, 1.0),
    ]
    .into_iter()
    .min_by(|a, b| score(*a).total_cmp(&score(*b)))
    .unwrap()
}

fn truncate_speech(text: Cow<'static, str>) -> Cow<'static, str> {
    let mut units = 0usize;
    let mut lines = 1usize;
    let mut cut_offset = None;
    let mut boundary_at_cut = 0usize;
    let mut last_boundary = 0usize;
    let mut exceeded = false;

    for (offset, letter) in text.grapheme_indices(true) {
        if letter.contains('\n') {
            if lines >= MAX_SPEECH_LINES {
                if !text[offset..].trim().is_empty() {
                    if cut_offset.is_none() {
                        cut_offset = Some(offset);
                        boundary_at_cut = offset;
                    }
                    exceeded = true;
                }
                break;
            }
            lines += 1;
        }

        let w = grapheme_units(letter);
        if units + w > MAX_SPEECH_UNITS - ELLIPSIS_UNITS && cut_offset.is_none() {
            cut_offset = Some(offset);
            boundary_at_cut = last_boundary;
        }
        units += w;
        if units > MAX_SPEECH_UNITS {
            exceeded = true;
            break;
        }

        if letter.chars().next().is_some_and(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '.' | '!' | '?' | '。' | '！' | '？' | '，' | ',' | ';' | '；' | ':' | '：'
                )
        }) {
            last_boundary = offset + letter.len();
        }
    }

    if !exceeded {
        return text;
    }

    let raw_cut = cut_offset.unwrap_or(text.len());
    let cut = if boundary_at_cut >= raw_cut / 2
        && boundary_at_cut <= raw_cut
        && !text[..boundary_at_cut].trim().is_empty()
    {
        boundary_at_cut
    } else {
        raw_cut
    };
    let prefix = text[..cut].trim_end_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '。' | ',' | '，' | '、' | ';' | '；' | ':' | '：' | '…'
            )
    });
    let mut out = String::with_capacity(prefix.len() + ELLIPSIS.len());
    out.push_str(prefix);
    out.push_str(ELLIPSIS);
    Cow::Owned(out)
}

fn grapheme_units(letter: &str) -> usize {
    match letter.chars().next() {
        Some(c) if is_wide_char(c) => 2,
        _ => 1,
    }
}

fn is_wide_char(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x2FFFD
    )
}

fn letter_delay(letter: &str) -> f64 {
    match letter.chars().next().unwrap_or(' ') {
        '.' | '!' | '?' | '。' | '！' | '？' | '؟' | '।' | '॥' | '\n' => 0.17,
        '…' | '—' => 0.20,
        ',' | ';' | ':' | '，' | '、' | '；' | '：' | '،' | '؛' => 0.095,
        c if c.is_whitespace() => 0.025,
        c if c.is_ascii_punctuation()
            || matches!(c, '\u{2000}'..='\u{206f}' | '\u{3001}'..='\u{303f}'
                | '\u{ff01}'..='\u{ff0f}' | '\u{ff1a}'..='\u{ff20}'
                | '\u{ff3b}'..='\u{ff40}' | '\u{ff5b}'..='\u{ff65}') =>
        {
            0.065
        }
        // CJK syllables/ideographs carry more information per character.
        '\u{3040}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' => 0.075,
        _ => 0.042,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrated_greeting_reveals_at_natural_speed_while_staying_open_for_audio() {
        let mut speech = Speech::default();
        speech.say_timed("A short greeting.", 0.0, 6.0);
        for frame in 0..=20 {
            speech.advance(frame as f64 / 10.0);
        }
        // Natural reveal finishes well before the 6s audio clip ends.
        assert_eq!(speech.end, speech.text.len());
        // Bubble stays visible through the narration duration so playback is not cut short.
        assert!(!speech.finished(5.9));
        assert!(speech.finished(6.1));
        speech.say("An ordinary message", 10.0);
        assert!(speech.min_dismiss_at.is_none());
    }

    #[test]
    fn tutorial_speech_finishes_reading_but_waits_for_explicit_dismissal() {
        let mut speech = Speech::default();
        speech.say("Read at your own pace.", 0.0);
        speech.hold();
        assert!(!speech.completed(0.0));
        for frame in 0..300 {
            speech.advance(frame as f64 / 30.0);
        }
        assert!(speech.completed(10.0));
        assert!(!speech.finished(100.0));
        let restored: Speech =
            serde_json::from_str(&serde_json::to_string(&speech).unwrap()).unwrap();
        assert!(!restored.finished(100.0));
        speech.dismiss(11.0);
        assert!(speech.finished(11.0));
        speech.say("Next", 12.0);
        for frame in 0..300 {
            speech.advance(12.0 + frame as f64 / 30.0);
        }
        assert!(
            speech.finished(22.0),
            "ordinary speech must not inherit the hold"
        );
    }

    #[test]
    fn long_speech_truncates_with_ellipsis_without_paginating() {
        let text = format!(
            "Something went wrong: {}",
            "中文 e\u{301} 👩🏽‍💻 failed to connect to upstream endpoint with verbose trace. "
                .repeat(6)
        );
        let mut speech = Speech::default();
        speech.say(text.clone(), 0.0);
        assert!(speech.text.ends_with(ELLIPSIS));
        let units: usize = speech.text.graphemes(true).map(grapheme_units).sum();
        assert!(units <= MAX_SPEECH_UNITS);

        // Cut lands on a grapheme cluster boundary of the original string.
        let prefix = speech.text.strip_suffix(ELLIPSIS).unwrap();
        let boundaries: Vec<_> = text
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .chain(std::iter::once(text.len()))
            .collect();
        assert!(
            boundaries.contains(&prefix.len()),
            "do not split emoji or combining accents"
        );

        // Reveal grows monotonically in a single bubble without clearing/paginating.
        let mut previous_end = 0;
        let mut now = 0.0;
        while !speech.finished(now) && now < 60.0 {
            speech.advance(now);
            assert!(speech.end >= previous_end);
            previous_end = speech.end;
            now += 0.05;
        }
        assert!(speech.finished(now));
        assert_eq!(speech.end, speech.text.len());

        // Serialization and surface transfer preserve the truncated utterance.
        let restored: Speech =
            serde_json::from_str(&serde_json::to_string(&speech).unwrap()).unwrap();
        assert_eq!(restored.text, speech.text);
        assert_eq!(restored.on_surface(&Speech::default()).text, speech.text);
    }

    #[test]
    fn speech_truncates_excess_lines_and_preserves_normal_messages() {
        let normal = "Choose languages, enable an audio source, then start translation.";
        let mut speech = Speech::default();
        speech.say(normal, 0.0);
        assert_eq!(speech.text, normal);
        assert!(matches!(speech.text, Cow::Borrowed(_)));

        let multiline = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6";
        speech.say(multiline, 0.0);
        assert_eq!(speech.text, "Line 1\nLine 2\nLine 3\nLine 4…");
        assert!(speech.text.lines().count() <= MAX_SPEECH_LINES);
    }

    #[test]
    fn input_popup_prefers_clear_space_and_stays_inside_the_viewport() {
        let bounds = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let size = egui::vec2(340.0, 54.0);
        let anchor = egui::pos2(400.0, 300.0);
        let below = popup_rect(bounds, anchor, 30.0, size, &[]);
        assert!(below.top() > anchor.y);
        let alternate = popup_rect(bounds, anchor, 30.0, size, &[below]);
        assert_eq!(alternate.intersect(below).area(), 0.0);
        for anchor in [
            egui::pos2(50.0, 60.0),
            egui::pos2(750.0, 60.0),
            egui::pos2(50.0, 550.0),
            egui::pos2(750.0, 550.0),
        ] {
            let rect = popup_rect(bounds, anchor, 30.0, size, &[]);
            assert!(bounds.contains_rect(rect));
            assert_eq!(rect.intersect(body_bounds(anchor, 30.0)).area(), 0.0);
        }
    }

    #[test]
    fn clicking_bubble_stops_remaining_text_but_allows_new_speech() {
        let ctx = egui::Context::default();
        let mut speech = Speech::default();
        speech.say("An error message with more text still to reveal", 0.0);
        speech.advance(0.0);
        speech.position = Some(egui::pos2(200.0, 100.0));
        speech.size = egui::vec2(160.0, 60.0);
        speech.opacity = 1.0;
        let revealed = speech.end;
        let point = speech.position.unwrap();
        for pressed in [None, None, Some(true), Some(false)] {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0)));
            input.events.push(egui::Event::PointerMoved(point));
            if let Some(pressed) = pressed {
                input.events.push(egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut output = ctx.run_pass(input, |ctx| {
                speech.dismiss_on_click(ctx, egui::Id::unique("error-bubble"), 0.1);
            });
            // This interaction test has no renderer to consume texture updates.
            output.textures_delta.clear();
        }
        assert!(speech.finished(0.1));
        assert_eq!(speech.advance(100.0), 0.0);
        assert_eq!(speech.end, revealed);
        speech.say("A different error", 101.0);
        assert!(!speech.finished(101.0));
        speech.advance(101.0);
        assert!(speech.end > 0);
    }
}
