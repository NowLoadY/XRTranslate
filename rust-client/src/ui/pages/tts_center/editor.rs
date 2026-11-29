use crate::{
    i18n::{UiLanguage, tr},
    ui::components,
};
use eframe::egui;
use std::path::PathBuf;
use xrtranslate_engine::language::LanguageSet;

#[derive(Clone)]
pub struct VoiceDraft {
    pub name: String,
    pub description: String,
    pub transcript: String,
    pub path: Option<PathBuf>,
    pub manual_transcript: bool,
    pub source_language: String,
}

impl Default for VoiceDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            transcript: String::new(),
            path: None,
            manual_transcript: false,
            source_language: "auto".into(),
        }
    }
}

/// The form only collects reference source data; it never handles clone formats.
pub fn show(
    ui: &egui::Ui,
    draft: &mut VoiceDraft,
    language: UiLanguage,
    asr_languages: LanguageSet,
    busy: bool,
) -> (bool, bool) {
    let mut save = false;
    let mut cancel = false;
    let can_save = std::cell::Cell::new(false);
    let closed = crate::ui::modal::dialog_with_width(
        ui.ctx(),
        egui::Id::unique("new_voice_card"),
        language,
        tr(language, "Add voice"),
        440.0,
        |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                ui.strong(tr(language, "Name"));
                if draft.name.chars().count() > 100 {
                    draft.name = draft.name.chars().take(100).collect();
                }
                components::input_field(ui, &mut draft.name, tr(language, "Name"));
                ui.add_space(10.0);

                let audio_exts = ["wav", "mp3", "flac", "ogg", "m4a", "aac"];
                let hovering_file = ui.input(|i| !i.raw.hovered_files.is_empty());
                let dropped_path = ui.input(|i| {
                    i.raw.dropped_files.iter().find_map(|file| {
                        let path = file.path();
                        let ext = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.to_ascii_lowercase())?;
                        audio_exts
                            .contains(&ext.as_str())
                            .then(|| path.to_path_buf())
                    })
                });

                let mut clear_audio = false;
                let drop_fill = if hovering_file {
                    crate::ui::theme::primary().gamma_multiply(0.10)
                } else {
                    crate::ui::theme::surface_control()
                };
                let drop_stroke = if hovering_file || draft.path.is_some() {
                    egui::Stroke::new(1.2, crate::ui::theme::primary().gamma_multiply(0.65))
                } else {
                    egui::Stroke::new(1.0, crate::ui::theme::border())
                };
                let card_resp = egui::Frame::new()
                    .fill(drop_fill)
                    .stroke(drop_stroke)
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Image::new(xrtranslate_client_core::ui::icon!(
                                    "file-audio.svg"
                                ))
                                .fit_to_exact_size(egui::vec2(22.0, 22.0))
                                .tint(if draft.path.is_some() || hovering_file {
                                    crate::ui::theme::primary_dark()
                                } else {
                                    crate::ui::theme::text_weak()
                                }),
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if let Some(path) = &draft.path {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(
                                                path.file_name()
                                                    .unwrap_or_default()
                                                    .to_string_lossy(),
                                            )
                                            .strong()
                                            .color(crate::ui::theme::text_strong()),
                                        )
                                        .truncate(),
                                    );
                                } else {
                                    ui.label(
                                        egui::RichText::new(tr(language, "Drop or choose audio"))
                                            .strong()
                                            .color(crate::ui::theme::text_strong()),
                                    );
                                }
                                ui.weak("0.5–60 s · WAV / MP3 / FLAC / M4A / OGG");
                            });
                            if draft.path.is_some() {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        clear_audio = components::icon_button(
                                            ui,
                                            tr(language, "Clear"),
                                            xrtranslate_client_core::ui::icon!("x.svg"),
                                        )
                                        .clicked();
                                    },
                                );
                            }
                        });
                    })
                    .response;

                let browse_resp = card_resp
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let choose_reference =
                    ui_director::egui::Control::button(tr(language, "Choose reference audio"))
                        .response(ui, browse_resp)
                        .clicked()
                        && !clear_audio;
                if clear_audio {
                    draft.path = None;
                }
                if let Some(path) = dropped_path.or_else(|| {
                    crate::file_dialog::FileDialog::new()
                        .add_filter("Audio", &audio_exts)
                        .pick_file(ui.ctx(), "tts_reference_audio", choose_reference)
                }) {
                    if draft.name.trim().is_empty() {
                        draft.name = path
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .chars()
                            .take(100)
                            .collect();
                    }
                    draft.path = Some(path);
                }

                ui.add_space(10.0);
                ui.strong(tr(language, "Reference transcript"));
                egui::Frame::new()
                    .fill(crate::ui::theme::history_viewport())
                    .stroke(egui::Stroke::new(
                        1.0,
                        crate::ui::theme::border().gamma_multiply(0.45),
                    ))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            components::selectable_value(
                                ui,
                                &mut draft.manual_transcript,
                                false,
                                tr(language, "Automatic (ASR)"),
                            );
                            components::selectable_value(
                                ui,
                                &mut draft.manual_transcript,
                                true,
                                tr(language, "Specify text"),
                            );
                        });
                    });
                ui.add_space(4.0);
                if draft.manual_transcript {
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.transcript)
                            .hint_text(tr(language, "Exact words spoken in the audio"))
                            .desired_width(f32::INFINITY)
                            .desired_rows(4)
                            .char_limit(20_000),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.label(tr(language, "Audio language"));
                        components::source_language_selector(
                            ui,
                            "voice_reference_language",
                            &mut draft.source_language,
                            asr_languages,
                            false,
                            language,
                        );
                    });
                }

                ui.add_space(10.0);
                ui.strong(tr(language, "Description (optional)"));
                if draft.description.chars().count() > 500 {
                    draft.description = draft.description.chars().take(500).collect();
                }
                components::input_field(
                    ui,
                    &mut draft.description,
                    tr(language, "Description (optional)"),
                );
            });
            can_save.set(
                !busy
                    && draft.path.is_some()
                    && !draft.name.trim().is_empty()
                    && (!draft.manual_transcript || !draft.transcript.trim().is_empty()),
            );
        },
        |ui| {
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    save = components::primary_button_enabled(
                        ui,
                        tr(language, "Add"),
                        can_save.get(),
                    )
                    .clicked();
                    cancel = components::secondary_button_enabled(
                        ui,
                        tr(language, "Cancel"),
                        !busy,
                    )
                    .clicked();
                });
            });
        },
    );
    (!closed && !cancel, save)
}
