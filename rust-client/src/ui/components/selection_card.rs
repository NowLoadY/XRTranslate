use crate::ui::{
    animation::AnimationSystem,
    components::avatar::{self, Expression, Gaze, Pose},
    theme,
};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};

pub use xrtranslate_client_core::ui::layout::{
    selection_grid as grid, selection_grid_contents as grid_contents,
};

pub struct SelectionCard<'a> {
    pub id: egui::Id,
    pub title: &'a str,
    pub avatar: &'a str,
    pub width: f32,
    pub height: f32,
    pub selected: bool,
    pub enabled: bool,
    pub action: &'a str,
}

pub fn show(
    ui: &mut egui::Ui,
    card: SelectionCard<'_>,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let SelectionCard {
        id,
        title: name,
        avatar: character,
        width,
        height,
        selected,
        enabled,
        action,
    } = card;
    let (space, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if !ui.is_rect_visible(space) {
        return false;
    }
    let hovered = ui.rect_contains_pointer(space);
    let hover = AnimationSystem::hover(ui.ctx(), id.with("hover"), hovered && enabled);
    let chosen = AnimationSystem::selection(ui.ctx(), id.with("selected"), selected);
    let rect = space
        .shrink2(Vec2::new(0.0, 8.0))
        .translate(Vec2::new(0.0, -4.0 * hover));
    let stroke_color = Color32::from_gray(207)
        .lerp_to_gamma(theme::primary().gamma_multiply(0.45), hover * 0.6)
        .lerp_to_gamma(theme::primary(), chosen);
    ui.painter().add(
        egui::Frame::new()
            .fill(
                Color32::from_rgba_unmultiplied(244, 245, 246, 228)
                    .lerp_to_gamma(Color32::from_rgba_unmultiplied(248, 250, 255, 242), chosen),
            )
            .stroke(Stroke::new(1.0 + 0.5 * chosen, stroke_color))
            .corner_radius(CornerRadius::same(22))
            .shadow(egui::Shadow {
                offset: [0, 7 + (hover * 2.0) as i8],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(18 + (hover * 6.0) as u8),
            })
            .paint(rect),
    );

    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let center = Pos2::new(rect.left() + 43.0, rect.top() + 39.0);
    if avatar::visible(ui, center, 20.0) {
        let character = avatar::companion(character);
        let gaze = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|_| hovered)
            .map_or(Gaze::default(), |pointer| {
                Gaze::toward(pointer - center, 260.0)
            });
        let expression = if selected {
            Expression::Happy
        } else if hovered {
            Expression::Curious
        } else {
            Expression::Calm
        };
        character.paint(
            &painter,
            id.with("model"),
            center,
            20.0,
            Pose::animated(ui.ctx(), id.with("avatar"), expression, gaze),
        );
    }
    if selected {
        let badge = Pos2::new(rect.right() - 28.0, center.y);
        painter.circle_filled(badge, 10.5, theme::primary());
        painter.text(
            badge,
            Align2::CENTER_CENTER,
            "✓",
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    }
    let mut title = egui::text::LayoutJob::simple(
        name.to_string(),
        FontId::proportional(19.0),
        theme::text_strong(),
        (width - 126.0).max(1.0),
    );
    title.wrap.max_rows = 1;
    let title = painter.layout_job(title);
    painter.galley(
        Pos2::new(rect.left() + 78.0, center.y - title.size().y * 0.5),
        title,
        theme::text_strong(),
    );

    let header_rect = Rect::from_min_max(
        rect.min,
        Pos2::new(rect.right(), rect.top() + 76.0),
    );
    let header_response = ui.interact(
        header_rect,
        id.with("header_select"),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let text_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 22.0, rect.top() + 82.0),
        Pos2::new(rect.right() - 22.0, rect.bottom() - 57.0),
    );
    let mut body = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(id.with("text"))
            .max_rect(text_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    body.set_clip_rect(text_rect.intersect(ui.clip_rect()));
    add_contents(&mut body);

    // Keep the reading area independent from selection, including touch/drag scrolling.
    let footer = Rect::from_min_max(
        Pos2::new(rect.left() + 14.0, rect.bottom() - 46.0),
        rect.right_bottom() - Vec2::new(14.0, 10.0),
    );
    let response = ui.interact(
        footer,
        id,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, &name));
    let pill_fill = if selected {
        theme::primary().gamma_multiply(0.10)
    } else if hover > 0.01 && enabled {
        theme::primary().gamma_multiply(0.06 * hover)
    } else {
        Color32::from_black_alpha(6)
    };
    painter.rect_filled(footer, 12.0, pill_fill);
    let action_color = if selected {
        theme::primary_dark()
    } else if hover > 0.25 && enabled {
        theme::primary()
    } else {
        Color32::from_gray(84)
    };
    painter.text(
        Pos2::new(footer.left() + 14.0, footer.center().y),
        Align2::LEFT_CENTER,
        action,
        FontId::proportional(12.5),
        action_color,
    );
    if !selected && enabled {
        painter.text(
            Pos2::new(footer.right() - 16.0 + hover * 2.5, footer.center().y),
            Align2::CENTER_CENTER,
            "→",
            FontId::proportional(16.0),
            action_color,
        );
    }
    if response.has_focus() {
        painter.rect_stroke(
            footer,
            12.0,
            Stroke::new(1.2, theme::primary()),
            egui::StrokeKind::Inside,
        );
    }
    let automated = ui_director::egui::record_button(ui, id, name, enabled, footer);
    let _ = ui_director::egui::Control::button(action).response(ui, response.clone());
    let clicked = enabled && (response.clicked() || header_response.clicked() || automated);
    if enabled {
        header_response.on_hover_cursor(egui::CursorIcon::PointingHand);
        response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    clicked
}
