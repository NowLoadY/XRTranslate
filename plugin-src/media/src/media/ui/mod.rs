mod create;
mod detail;
mod export;
mod library;
mod subtitle_edit;
mod subtitles;
mod timeline;
mod voices;

use super::{
    MediaAction, MediaPlugin, MediaUiSnapshot,
    controller::{MediaController, MediaRoute},
    i18n::tr,
};
use crate::ui::components;
use eframe::egui;

pub(super) fn subtitle_target(task: &str, cue: &str) -> egui::Id {
    subtitles_target(task).with(cue)
}

pub(super) fn subtitles_target(task: &str) -> egui::Id {
    egui::Id::unique("media_subtitles").with(task)
}

pub(super) fn settings_target(task: &str) -> egui::Id {
    egui::Id::unique("media_settings").with(task)
}

pub(super) fn render(
    plugin: &mut MediaPlugin,
    snapshot: &MediaUiSnapshot,
    ui: &mut egui::Ui,
) -> MediaAction {
    let language = snapshot.language;
    if let Some(job) = &plugin.controller.video_export {
        let progress = job.progress();
        let mut cancel_export = false;
        components::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(20.0));
                ui.strong(tr(language, "Exporting video"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    cancel_export =
                        components::secondary_button(ui, tr(language, "Cancel")).clicked();
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .desired_width((ui.available_width() - 8.0).clamp(120.0, 280.0))
                            .show_percentage(),
                    );
                });
            });
        });
        if cancel_export {
            job.cancel();
        }
        ui.add_space(8.0);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    } else if let Some(path) = plugin.controller.exported_video.clone() {
        let mut dismiss = false;
        let mut open_folder = false;
        let filename = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        components::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(
                    egui::Image::new(xrtranslate_client_core::ui::icon!("state-complete.svg"))
                        .fit_to_exact_size(egui::Vec2::splat(18.0))
                        .tint(crate::ui::theme::primary()),
                );
                ui.strong(tr(language, "Video exported"))
                    .on_hover_text(path.display().to_string());
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&filename)
                            .size(12.5)
                            .color(crate::ui::theme::text_weak()),
                    )
                    .truncate(),
                )
                .on_hover_text(path.display().to_string());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    dismiss = components::icon_button(
                        ui,
                        crate::i18n::tr(language, "Close"),
                        xrtranslate_client_core::ui::icon!("x.svg"),
                    )
                    .clicked();
                    #[cfg(any(windows, target_os = "linux"))]
                    if path.parent().is_some() {
                        open_folder =
                            components::open_button(ui, tr(language, "Open folder")).clicked();
                    }
                });
            });
        });
        ui.add_space(8.0);
        #[cfg(any(windows, target_os = "linux"))]
        if open_folder && let Some(parent) = path.parent() {
            if let Err(error) = crate::file_dialog::open_directory(parent) {
                plugin.controller.error = Some(error.to_string());
            }
        }
        if dismiss {
            plugin.controller.exported_video = None;
        }
    }

    let modal_blocked = plugin.controller.video_export.is_some()
        || plugin.controller.pending_delete_task.is_some()
        || plugin.controller.pending_rename_task.is_some();
    let action = ui
        .add_enabled_ui(!modal_blocked, |ui| match plugin.controller.route {
            MediaRoute::Library => library::render_library(&mut plugin.controller, snapshot, ui),
            MediaRoute::Create => create::render_create(&mut plugin.controller, snapshot, ui),
            MediaRoute::Detail => detail::render_detail(&mut plugin.controller, snapshot, ui),
        })
        .inner;
    library::task_modals(&mut plugin.controller, language, ui.ctx());
    export::settings(&mut plugin.controller, language, ui.ctx());
    crate::ui::notifications::observe_error(
        ui.ctx(),
        egui::Id::unique("media_task_error"),
        tr(language, "Could not complete the media task."),
        plugin.controller.error.take().as_deref(),
    );
    action
}

fn render_runtime_install_banner(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
) {
    let install_error = match controller.mpv_installer.state() {
        super::installer::MpvInstallState::Failed(error) => Some(error.as_str()),
        _ => None,
    };
    crate::ui::notifications::observe_error(
        ui.ctx(),
        egui::Id::unique("player_runtime_download"),
        crate::i18n::tr(
            language,
            "Could not download the player runtime. Please retry.",
        ),
        install_error,
    );
    if controller
        .backend
        .as_ref()
        .is_some_and(|backend| backend.supports_video())
    {
        return;
    }

    if !cfg!(all(windows, feature = "mpv")) {
        return;
    }
    crate::ui::components::CollapsingHeader::new(tr(language, "Optional playback support")).show(
        ui,
        |ui| match controller.mpv_installer.state() {
            super::installer::MpvInstallState::Downloading { downloaded, total } => {
                let fraction = if *total == 0 {
                    0.0
                } else {
                    *downloaded as f32 / *total as f32
                };
                ui.add(egui::ProgressBar::new(fraction).show_percentage());
            }
            super::installer::MpvInstallState::Extracting => {
                ui.spinner();
            }
            _ => {
                if components::secondary_button(ui, tr(language, "Install playback support"))
                    .clicked()
                    && let Err(error) = controller.mpv_installer.start_download()
                {
                    controller.error = Some(error);
                }
            }
        },
    );
}

fn export_controls(
    ui: &mut egui::Ui,
    language: crate::i18n::UiLanguage,
    title: &str,
    subtitles: &super::subtitles::SubtitleTimeline,
    video_available: bool,
) -> bool {
    let stem = std::path::Path::new(title)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitles");
    for (label, format) in [
        ("Export SRT", crate::export::Format::Srt),
        ("Export VTT", crate::export::Format::Vtt),
        ("Export LRC", crate::export::Format::Lrc),
    ]
    .into_iter()
    .filter(|_| subtitles.count() > 0)
    {
        if components::button(ui, tr(language, label)).clicked() {
            crate::ui::notifications::observe_error(
                ui.ctx(),
                ui.make_persistent_id("export"),
                "",
                None,
            );
            let content = match format {
                crate::export::Format::Vtt => subtitles.export_vtt(),
                crate::export::Format::Lrc => subtitles.export_lrc(Some(stem)),
                _ => subtitles.export_srt(),
            };
            if let Err(error) = crate::export::save(stem, format, content) {
                crate::ui::notifications::observe_error(
                    ui.ctx(),
                    ui.make_persistent_id("export"),
                    crate::i18n::tr(language, "Could not complete the file operation."),
                    Some(&error),
                );
            }
            ui.close();
        }
    }
    if video_available && components::button(ui, tr(language, "Export video")).clicked() {
        ui.close();
        return true;
    }
    false
}

fn format_time_ms(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;
    if hours > 0 {
        format!("{:02}:{:02}:{:02}", hours, mins, s)
    } else {
        format!("{:02}:{:02}", mins, s)
    }
}

fn format_cue_time(ms: i64) -> String {
    format!("{}.{:03}", format_time_ms(ms), ms.max(0) % 1000)
}
