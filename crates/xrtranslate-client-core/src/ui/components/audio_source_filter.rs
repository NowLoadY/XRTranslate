use crate::i18n::{UiLanguage, tr};
use crate::session_coordinator::AudioSourceFilter;
use crate::ui::theme;
use eframe::egui;

/// Shared output controls; callers own applying and saving their plugin settings.
pub fn audio_source_filter(
    ui: &mut egui::Ui,
    filter: &mut AudioSourceFilter,
    language: UiLanguage,
) -> bool {
    let before = *filter;
    ui.push_id("audio_source_filter", |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                egui::RichText::new(tr(language, "Sources"))
                    .color(theme::text_strong())
                    .strong(),
            )
            .on_hover_text(tr(
                language,
                "Only affects this plugin. Text translations are always shown.",
            ));
            for (id, microphone, label, enabled) in [
                ("filter_microphone", true, "Microphone", &mut filter.microphone),
                (
                    "filter_system_audio",
                    false,
                    "System Audio",
                    &mut filter.system_audio,
                ),
            ] {
                let tooltip = tr(language, label);
                if super::input_toggle(ui, id, *enabled, microphone, tooltip)
                    .on_hover_text(tooltip)
                    .clicked()
                {
                    *enabled = !*enabled;
                }
            }
            if !filter.microphone && !filter.system_audio {
                ui.label(
                    egui::RichText::new(tr(language, "Hidden"))
                        .small()
                        .color(theme::text_weak()),
                )
                .on_hover_text(tr(language, "Audio translations hidden"));
            }
        });
    });
    *filter != before
}
