pub mod canvas;
mod definitions;
mod pet;
mod settings;
pub mod toolbar;

use eframe::egui;

#[derive(Clone, Copy)]
pub struct OscPageContext<'a> {
    pub language: crate::i18n::UiLanguage,
    pub preparing_text: bool,
    pub text_input_budget: Option<usize>,
    pub can_copy_text: bool,
    pub recognition_input: Option<&'a xrtranslate_client_core::services::RecognitionInput>,
    pub microphone_sync_enabled: bool,
    pub speaker_separation_available: bool,
    pub lyrics_available: bool,
    pub languages: xrtranslate_engine::language::LanguageCapabilities,
    pub source_lang: &'a str,
    pub target_lang: &'a str,
    pub additional_target_lang: Option<&'a str>,
    pub asr_only: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OscUiAction {
    ContextSettings,
    ClearHostHistory,
    CopyTranslation,
    DismissTranslationCopy,
    CopyRecognition,
    CollectRecognition {
        enabled: bool,
        text: String,
    },
    SetMicrophoneSyncEnabled(bool),
    SetSpeakerNumberVisible(bool),
    ApplySettings,
    SetOutputEnabled(bool),
    DirectInput(String),
    SetLanguageRoute {
        source_lang: String,
        target_lang: String,
        asr_only: bool,
    },
    TranslateInput {
        text: String,
    },
}

pub fn render(
    plugin: &mut super::OscPlugin,
    ui: &mut egui::Ui,
    context: OscPageContext<'_>,
) -> Vec<OscUiAction> {
    ui.push_id(plugin.game(), |ui| render_page(plugin, ui, context))
        .inner
}

fn render_page(
    plugin: &mut super::OscPlugin,
    ui: &mut egui::Ui,
    context: OscPageContext<'_>,
) -> Vec<OscUiAction> {
    let mut actions = Vec::new();
    let dock_bg = ui.painter().add(egui::Shape::Noop);
    let bottom_panel = egui::Panel::bottom(ui.make_persistent_id("osc_bottom_input_bar"))
        .show_separator_line(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            top: 10,
            bottom: 10,
            ..egui::Margin::ZERO
        }))
        .show(ui, |ui| {
            canvas::render_bottom_input_bar(plugin, ui, context, &mut actions);
        });

    let full_x = ui.clip_rect().x_range();
    let dock_fill = crate::ui::theme::modal_backdrop();
    ui.painter().set(
        dock_bg,
        egui::Shape::rect_filled(
            egui::Rect::from_x_y_ranges(
                full_x,
                bottom_panel.response.rect.min.y..=ui.clip_rect().max.y,
            ),
            0.0,
            dock_fill,
        ),
    );

    egui::ScrollArea::vertical()
        .id_salt("osc_page_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(crate::i18n::tr(
                        context.language,
                        plugin.game().studio_title(),
                    ))
                    .size(22.0)
                    .color(crate::ui::theme::text_strong())
                    .strong(),
                );
                if plugin.game() == super::OscGame::VRChat
                    && let Some(receiver) = &plugin.receiver
                {
                    let normalized = receiver.listener.to_ascii_lowercase();
                    let icon = if normalized.contains("error") || normalized.contains("failed") {
                        crate::ui::components::StatusIcon::Warning
                    } else if normalized.contains("listening") || normalized.starts_with("active") {
                        crate::ui::components::StatusIcon::Connected
                    } else {
                        crate::ui::components::StatusIcon::Disconnected
                    };
                    crate::ui::components::status_icon(
                        ui,
                        icon,
                        &crate::i18n::tr_dynamic(context.language, &receiver.listener),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    actions.extend(settings::render_button(plugin, ui, context.language));
                });
            });
            ui.weak(crate::i18n::tr(
                context.language,
                match plugin.game() {
                    super::OscGame::VRChat => "In VRChat's Action Menu, turn on OSC → Enabled.",
                    super::OscGame::ChilloutVR => "Enable OSC in Settings → Implementation → OSC.",
                },
            ));

            ui.add_space(12.0);

            let is_wide = ui.available_width() >= 900.0;

            if is_wide {
                let total_width = ui.available_width();
                let left_width = (total_width * 0.30).clamp(260.0, 340.0);
                let right_width = total_width - left_width - ui.spacing().item_spacing.x;
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(left_width, ui.available_height()),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            toolbar::render_toolbar(
                                plugin,
                                ui,
                                context.language,
                                context.microphone_sync_enabled,
                                context.speaker_separation_available,
                                context.lyrics_available,
                                &mut actions,
                            );
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(right_width, ui.available_height()),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            canvas::render_canvas(
                                plugin,
                                ui,
                                context.language,
                                context.lyrics_available,
                                &mut actions,
                            );
                        },
                    );
                });
            } else {
                toolbar::render_toolbar(
                    plugin,
                    ui,
                    context.language,
                    context.microphone_sync_enabled,
                    context.speaker_separation_available,
                    context.lyrics_available,
                    &mut actions,
                );

                ui.add_space(12.0);

                canvas::render_canvas(
                    plugin,
                    ui,
                    context.language,
                    context.lyrics_available,
                    &mut actions,
                );
            }
        });

    crate::ui::components::paint_wavy_clip_divider(
        ui,
        full_x,
        bottom_panel.response.rect.min.y,
        dock_fill,
    );

    actions
}
