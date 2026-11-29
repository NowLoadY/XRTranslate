use crate::{
    media::{MediaAction, controller::MediaController, i18n::tr},
    ui::components,
};
use eframe::egui;

pub(super) fn render_library(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
) -> MediaAction {
    let mut action = MediaAction::None;
    let mut choose_file = false;
    components::page_header(ui, tr(language, "Media"), |_| {});
    components::library_start(
        ui,
        &[
            components::LibraryHint {
                icon: xrtranslate_client_core::ui::icon!("file-audio.svg"),
                caption: "MP3 · WAV · FLAC",
                tooltip: &format!(
                    "{} · {}",
                    tr(language, "Audio"),
                    super::super::task::AUDIO_EXTENSIONS.join(" · ")
                ),
            },
            components::LibraryHint {
                icon: xrtranslate_client_core::ui::icon!("file-video.svg"),
                caption: "MP4 · MKV · WEBM",
                tooltip: &format!(
                    "{} · MP4 · MKV · WEBM · AVI · MOV · FLV · TS · M4V · MPEG · MPG · WMV",
                    tr(language, "Video")
                ),
            },
            components::LibraryHint {
                icon: xrtranslate_client_core::ui::icon!("file-subtitles.svg"),
                caption: "SRT · VTT",
                tooltip: tr(language, "Subtitles"),
            },
            components::LibraryHint {
                icon: xrtranslate_client_core::ui::icon!("stream.svg"),
                caption: "URL",
                tooltip: tr(language, "File path or stream URL"),
            },
        ],
        |ui| {
            ui.horizontal(|ui| {
                ui.set_max_width(100.0);
                #[cfg(target_os = "android")]
                let import = components::primary_button(ui, tr(language, "Import media"));
                #[cfg(not(target_os = "android"))]
                let import = components::round_icon_button(
                    ui,
                    tr(language, "Import media"),
                    xrtranslate_client_core::ui::icon!("import.svg"),
                    40.0,
                );
                choose_file = import.clicked();
                if components::round_icon_button(
                    ui,
                    tr(language, "Open link"),
                    xrtranslate_client_core::ui::icon!("stream.svg"),
                    40.0,
                )
                .clicked()
                {
                    controller.open_create();
                    action = MediaAction::StopTranslation;
                }
            });
        },
    );
    let selected = crate::file_dialog::FileDialog::new()
        .add_filter("Media and subtitles", super::super::task::MEDIA_EXTENSIONS)
        .add_filter("Subtitles", super::super::task::SUBTITLE_EXTENSIONS)
        .add_filter("All files", &["*"])
        .pick_file(ui.ctx(), "media_library_import", choose_file);
    let paths = selected.map(|path| vec![path]).unwrap_or_else(|| {
        ui.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        })
    });
    if !paths.is_empty() {
        if let Err(error) = controller.open_files(paths) {
            controller.error = Some(error);
        }
        return MediaAction::StopTranslation;
    }
    super::render_runtime_install_banner(controller, language, ui);
    if controller.store.tasks.is_empty() {
        return action;
    }
    let limit = components::library_navigation(
        ui,
        language,
        &mut controller.browse_all,
        &mut controller.search_query,
        controller.store.tasks.len(),
        tr(language, "Search media tasks"),
    );
    let query = controller.search_query.trim().to_lowercase();
    let mut open = None;
    let mut rename = None;
    let mut delete = None;
    let mut export_video = None;
    let mut visible = 0;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for task in controller
                .store
                .tasks
                .iter()
                .filter(|task| query.is_empty() || task.title.to_lowercase().contains(&query))
                .take(limit)
            {
                visible += 1;
                let type_icon = match (&task.source, task.media_type) {
                    (super::super::backend::MediaSource::NetworkStream(_), _) => {
                        xrtranslate_client_core::ui::icon!("stream.svg")
                    }
                    (_, super::super::task::MediaType::AudioOnly) => {
                        xrtranslate_client_core::ui::icon!("file-audio.svg")
                    }
                    (_, super::super::task::MediaType::Subtitles) => {
                        xrtranslate_client_core::ui::icon!("file-subtitles.svg")
                    }
                    (_, super::super::task::MediaType::Video) => {
                        xrtranslate_client_core::ui::icon!("file-video.svg")
                    }
                };
                let cue_total = task.subtitles.count();
                let cue_translated = task
                    .subtitles
                    .cues()
                    .iter()
                    .filter(|cue| {
                        cue.translated_text
                            .as_deref()
                            .is_some_and(|text| !text.trim().is_empty())
                    })
                    .count();
                let has_speech = task
                    .speech_track
                    .as_ref()
                    .is_some_and(|track| !track.clips.is_empty());
                ui.push_id(&task.id, |ui| {
                    components::card(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    components::icon_menu(
                                        ui,
                                        tr(language, "Task actions"),
                                        xrtranslate_client_core::ui::icon!("more.svg"),
                                        |ui| {
                                            if components::button(ui, tr(language, "Rename task"))
                                                .clicked()
                                            {
                                                rename =
                                                    Some((task.id.clone(), task.title.clone()));
                                                ui.close();
                                            }
                                            if super::export_controls(
                                                ui,
                                                language,
                                                &task.title,
                                                &task.subtitles,
                                                controller.video_export.is_none()
                                                    && super::super::video_export::VideoExport::supported(task),
                                            ) {
                                                export_video = Some(task.id.clone());
                                            }
                                            if components::button(ui, tr(language, "Delete"))
                                                .clicked()
                                            {
                                                delete = Some(task.id.clone());
                                                ui.close();
                                            }
                                        },
                                    );
                                    if components::open_button(
                                        ui,
                                        &format!("{} · {}", tr(language, "Open task"), task.title),
                                    )
                                    .clicked()
                                    {
                                        open = Some(task.id.clone());
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Image::new(type_icon)
                                                    .fit_to_exact_size(egui::Vec2::splat(16.0))
                                                    .tint(crate::ui::theme::text_normal()),
                                            );
                                            let title_resp = ui
                                                .add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&task.title)
                                                            .strong()
                                                            .color(crate::ui::theme::text_strong()),
                                                    )
                                                    .truncate()
                                                    .sense(egui::Sense::click()),
                                                )
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .on_hover_text(&task.title);
                                            if title_resp.clicked() {
                                                open = Some(task.id.clone());
                                            }
                                        },
                                    );
                                },
                            );
                        });
                        let subtitles_summary = if cue_total > 0 && cue_translated > 0 {
                            format!(
                                "{}: {cue_translated}/{cue_total}",
                                tr(language, "Subtitles Count")
                            )
                        } else {
                            format!("{}: {cue_total}", tr(language, "Subtitles Count"))
                        };
                        let mut meta = format!(
                            "{} · {} · {}",
                            components::format_timestamp(
                                task.created_at_sec
                                    .saturating_mul(1000)
                                    .min(i64::MAX as u64) as i64
                            ),
                            super::format_time_ms(task.duration_ms),
                            subtitles_summary,
                        );
                        if has_speech {
                            meta.push_str(" · ");
                            meta.push_str(tr(language, "Speech track"));
                        }
                        ui.label(
                            egui::RichText::new(meta)
                                .size(12.0)
                                .color(crate::ui::theme::text_weak()),
                        );
                    })
                });
                ui.add_space(8.0);
            }
            if visible == 0 {
                components::card(ui, |ui| {
                    ui.label(tr(language, "No matching media tasks"));
                });
            }
        });
    if let Some(id) = open
        && let Err(error) = controller.open_task(&id)
    {
        controller.error = Some(error);
    }
    if let Some(target) = rename {
        controller.pending_rename_task = Some(target);
    }
    if let Some(id) = delete {
        controller.pending_delete_task = Some(id);
    }
    if let Some(id) = export_video {
        controller.pending_video_export = Some(id);
    }
    action
}

pub(super) fn task_modals(
    controller: &mut MediaController,
    language: crate::i18n::UiLanguage,
    ctx: &egui::Context,
) {
    if let Some(task_id) = controller.pending_delete_task.clone() {
        let title = controller
            .store
            .get(&task_id)
            .map(|task| task.title.clone())
            .unwrap_or_default();
        let message = if title.is_empty() {
            tr(
                language,
                "Deletes this task, its subtitles, separated audio, and dubbing.",
            )
            .to_owned()
        } else {
            format!(
                "{title}\n\n{}",
                tr(
                    language,
                    "Deletes this task, its subtitles, separated audio, and dubbing.",
                )
            )
        };
        match crate::ui::modal::confirm(
            ctx,
            egui::Id::unique("media_delete_task"),
            language,
            tr(language, "Delete media task?"),
            &message,
            tr(language, "Delete"),
            true,
        ) {
            Some(true) => {
                controller.pending_delete_task = None;
                controller.delete_task(&task_id);
            }
            Some(false) => {
                controller.pending_delete_task = None;
            }
            None => {}
        }
    }

    if let Some((task_id, mut draft_title)) = controller.pending_rename_task.clone() {
        let focus_id = egui::Id::unique(("media_rename_focus", &task_id));
        let can_save = std::cell::Cell::new(!draft_title.trim().is_empty());
        let mut enter_save = false;
        let mut click_save = false;
        let mut cancel = false;
        let close = crate::ui::modal::dialog_with_width(
            ctx,
            egui::Id::unique("media_rename_task"),
            language,
            tr(language, "Rename task"),
            400.0,
            |ui| {
                let response =
                    components::input_field(ui, &mut draft_title, tr(language, "Task title"));
                can_save.set(!draft_title.trim().is_empty());
                if !ui
                    .ctx()
                    .data(|data| data.get_temp::<bool>(focus_id).unwrap_or(false))
                {
                    response.request_focus();
                    ui.ctx().data_mut(|data| data.insert_temp(focus_id, true));
                }
                if can_save.get()
                    && ui.input_mut(|input| {
                        input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                    })
                {
                    enter_save = true;
                }
            },
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if components::primary_button_enabled(
                        ui,
                        tr(language, "Save"),
                        can_save.get(),
                    )
                    .clicked()
                    {
                        click_save = true;
                    }
                    if components::secondary_button(ui, tr(language, "Cancel")).clicked() {
                        cancel = true;
                    }
                });
            },
        );
        if enter_save || click_save {
            controller.rename_task(&task_id, &draft_title);
            controller.pending_rename_task = None;
            ctx.data_mut(|data| data.remove::<bool>(focus_id));
        } else if cancel || close {
            controller.pending_rename_task = None;
            ctx.data_mut(|data| data.remove::<bool>(focus_id));
        } else {
            controller.pending_rename_task = Some((task_id, draft_title));
        }
    }
}
