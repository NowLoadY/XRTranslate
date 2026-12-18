//! The pet's style and mood live inside the banner definition dropdown.
use super::super::pet::{AvatarPreset, PetMood, PetSettings, PetStyle};
use crate::{
    i18n::{UiLanguage, tr},
    ui::components,
};
use eframe::egui;

pub(super) fn render(ui: &mut egui::Ui, settings: &mut PetSettings, language: UiLanguage) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(language, "Style:"));
        for style in [PetStyle::Theater, PetStyle::Sketch] {
            changed |= components::selectable_value(
                ui,
                &mut settings.style,
                style,
                tr(language, style.label()),
            )
            .changed();
        }
    });
    if settings.style == PetStyle::Sketch {
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(language, "Avatar:"));
            for preset in [
                AvatarPreset::Octopus,
                AvatarPreset::Cat,
                AvatarPreset::Bunny,
            ] {
                changed |= components::selectable_value(
                    ui,
                    &mut settings.avatar,
                    preset,
                    tr(language, preset.label()),
                )
                .changed();
            }
        });
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(language, "Mood:"));
        for mood in [
            PetMood::Natural,
            PetMood::Happy,
            PetMood::Shy,
            PetMood::Sleepy,
        ] {
            changed |= components::selectable_value(
                ui,
                &mut settings.mood,
                mood,
                tr(language, mood.label()),
            )
            .changed();
        }
    });
    changed
}
