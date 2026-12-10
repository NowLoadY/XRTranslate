use crate::ui::components::card;
use eframe::egui;

pub fn render_canvas(
    plugin: &mut super::super::OscPlugin,
    ui: &mut egui::Ui,
    language: crate::i18n::UiLanguage,
    lyrics_available: bool,
    actions: &mut Vec<super::OscUiAction>,
) {
    card(ui, |ui| {
        ui.set_min_height(140.0);

        let preview = plugin.manager().chatbox_preview();
        ui_director::egui::record_output(
            ui,
            "OSC preview",
            ui_director::egui::ElementValue::Text(preview.text.clone()),
            ui.max_rect(),
        );
        ui_director::egui::record_output(
            ui,
            "OSC typing",
            ui_director::egui::ElementValue::Bool(preview.typing),
            ui.max_rect(),
        );
        let char_count = preview.text.chars().count();
        let limit = plugin.draft().text_limit().max(1);
        let ratio = (char_count as f32 / limit as f32).clamp(0.0, 1.0);
        let fill_color = if char_count > limit {
            egui::Color32::from_rgb(220, 38, 38)
        } else {
            crate::ui::theme::primary()
        };

        let total_width = ui.available_width().max(360.0);
        let definition_width = (total_width * 0.38).clamp(160.0, 220.0);
        let preview_width = (total_width - definition_width - 16.0).max(120.0);

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.allocate_ui_with_layout(
                egui::vec2(preview_width, 16.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    let text_color = if char_count > limit {
                        egui::Color32::from_rgb(220, 38, 38)
                    } else {
                        crate::ui::theme::text_weak()
                    };
                    let lifecycle = if preview.typing {
                        Some(crate::i18n::tr(language, "Live").to_owned())
                    } else {
                        preview
                            .next_message_expires_in
                            .map(|remaining| format!("{:.1}s", remaining.as_secs_f64()))
                    };
                    let status = lifecycle.map_or_else(
                        || format!("{char_count}/{limit}"),
                        |lifecycle| format!("{char_count}/{limit} · {lifecycle}"),
                    );

                    ui.label(
                        egui::RichText::new(status)
                            .font(egui::FontId::monospace(11.0))
                            .color(text_color)
                            .strong(),
                    );

                    ui.add_space(6.0);

                    let bar_width = 72.0_f32.min((ui.available_width() - 4.0).max(36.0));
                    let bar_height = 4.0;
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(bar_width, bar_height),
                        egui::Sense::hover(),
                    );

                    let animated_ratio = ui.ctx().animate_value_with_time(
                        ui.scope_id().with("osc_char_budget_ratio"),
                        ratio,
                        0.14,
                    );
                    let radius = egui::CornerRadius::same(2);
                    let track_color = egui::Color32::from_rgba_unmultiplied(47, 124, 246, 32);
                    ui.painter().rect_filled(rect, radius, track_color);
                    if animated_ratio > 0.001 {
                        let fill_w =
                            (rect.width() * animated_ratio).max(bar_height.min(rect.width()));
                        let fill_rect =
                            egui::Rect::from_min_size(rect.min, egui::vec2(fill_w, rect.height()));
                        ui.painter().rect_filled(fill_rect, radius, fill_color);
                    }
                    let pct = (ratio * 100.0).round() as usize;
                    response.on_hover_text(format!("{char_count}/{limit} ({pct}%)"));
                },
            );

            if super::definitions::render(
                ui,
                plugin.draft_mut(),
                &preview,
                language,
                lyrics_available,
            ) {
                actions.push(super::OscUiAction::ApplySettings);
            }
        });

        ui.add_space(4.0);
    });
}

pub fn render_bottom_input_bar(
    plugin: &mut super::super::OscPlugin,
    ui: &mut egui::Ui,
    context: super::OscPageContext<'_>,
    actions: &mut Vec<super::OscUiAction>,
) {
    use crate::ui::components::text_composer::{ComposerContext, TextAction, TextMode};
    let mut source = context.source_lang.to_owned();
    let mut target = context.target_lang.to_owned();
    let mut asr_only = context.asr_only;
    if plugin.composer.mode == TextMode::Translate
        && crate::ui::components::translation_primary_language_selector(
            ui,
            "osc_primary_languages",
            &mut source,
            &mut target,
            context.additional_target_lang,
            &mut asr_only,
            context.languages,
            context.language,
        )
    {
        actions.push(super::OscUiAction::SetLanguageRoute {
            source_lang: source.clone(),
            target_lang: target.clone(),
            asr_only,
        });
    }
    let action = plugin.composer.render(
        ui,
        "osc_text_composer",
        (&mut source, &mut target),
        ComposerContext {
            language: context.language,
            capabilities: context.languages,
            preparing: context.preparing_text,
            input_budget: context.text_input_budget,
            can_copy: context.can_copy_text,
            recognition: context.recognition_input,
            translation_enabled: true,
            allow_direct: true,
            direct_enabled: plugin.draft.enabled,
            show_languages: false,
        },
    );
    match action {
        Some(TextAction::ContextSettings) => actions.push(super::OscUiAction::ContextSettings),
        Some(TextAction::Translate { text, .. }) => {
            // Route changes precede submission in the same frame. The host is
            // the source of truth for both this composer and Translation.
            actions.push(super::OscUiAction::TranslateInput { text });
        }
        Some(TextAction::Direct(text)) => actions.push(super::OscUiAction::DirectInput(text)),
        Some(TextAction::Copy) => actions.push(super::OscUiAction::CopyTranslation),
        Some(TextAction::DismissCopy) => actions.push(super::OscUiAction::DismissTranslationCopy),
        Some(TextAction::CopyRecognition) => actions.push(super::OscUiAction::CopyRecognition),
        Some(TextAction::CollectRecognition { enabled, text }) => {
            actions.push(super::OscUiAction::CollectRecognition { enabled, text });
        }
        None => {}
    }
}
