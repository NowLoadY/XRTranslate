use crate::{
    media::{MediaAction, controller::MediaController, i18n::tr},
    ui::components,
};
use eframe::egui;

pub(super) fn render_library(
    controller: &mut MediaController,
    snapshot: &crate::media::MediaUiSnapshot,
    ui: &mut egui::Ui,
) -> MediaAction {
    let language = snapshot.language;
    if controller.resource_browser.choosing {
        controller.resource_browser.render_picker(
            ui,
            language,
            crate::media_import::discovery::MediaKind::Recorded,
        );
        return MediaAction::None;
    }
    let mut action = MediaAction::None;
    let mut choose_file = false;
    components::page_header(ui, tr(language, "Media"), |_| {});
    let online = crate::media_import::discovery::input_url(&controller.draft_source).is_some();
    let audio_tip = format!(
        "{} · {}",
        tr(language, "Audio"),
        super::super::task::AUDIO_EXTENSIONS.join(" · ")
    );
    let video_tip = format!(
        "{} · MP4 · MKV · WEBM · AVI · MOV · FLV · TS · M4V · MPEG · MPG · WMV",
        tr(language, "Video")
    );
    let hints = [
        (
            xrtranslate_client_core::ui::icon!("file-video.svg"),
            "MP4 · MKV · WEBM",
            video_tip.as_str(),
        ),
        (
            xrtranslate_client_core::ui::icon!("file-audio.svg"),
            "MP3 · WAV · FLAC",
            audio_tip.as_str(),
        ),
        (
            xrtranslate_client_core::ui::icon!("file-subtitles.svg"),
            "SRT · VTT",
            tr(language, "Subtitles"),
        ),
        (
            xrtranslate_client_core::ui::icon!("stream.svg"),
            "URL",
            tr(language, "File path or stream URL"),
        ),
    ];
    components::card(ui, |ui| {
        ui.set_width(ui.available_width());
        let mut open_draft = false;
        let has_draft = !controller.draft_source.trim().is_empty();
        let can_open = has_draft
            && (!online
                || controller
                    .resource_browser
                    .selected_resource()
                    .is_some_and(|episode| {
                        episode.kind == crate::media_import::discovery::MediaKind::Recorded
                    }));
        ui.horizontal(|ui| {
            let import_size = egui::vec2(148.0, 46.0);
            let (rect, resp) = ui.allocate_exact_size(import_size, egui::Sense::click());
            let hover = ui.ctx().animate_bool_with_time(
                resp.id.with("import_hover"),
                resp.hovered(),
                0.12,
            );
            let fill = crate::ui::theme::primary().lerp_to_gamma(
                crate::ui::theme::primary_dark(),
                if resp.is_pointer_button_down_on() {
                    0.85
                } else {
                    hover * 0.25
                },
            );
            let shadow = crate::ui::theme::shadow_accent(
                fill,
                hover,
                if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 },
            );
            let radius = egui::CornerRadius::same(11);
            ui.painter().add(shadow.as_shape(rect, radius));
            ui.painter().rect_filled(rect, radius, fill);
            let icon_size = 18.0;
            let text_galley = ui.painter().layout_no_wrap(
                tr(language, "Import media").to_owned(),
                egui::FontId::proportional(14.0),
                egui::Color32::WHITE,
            );
            let content_w = icon_size + 8.0 + text_galley.size().x;
            let start_x = rect.center().x - content_w * 0.5;
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(start_x + icon_size * 0.5, rect.center().y),
                egui::vec2(icon_size, icon_size),
            );
            egui::Image::new(xrtranslate_client_core::ui::icon!("import.svg"))
                .tint(egui::Color32::WHITE)
                .paint_at(ui, icon_rect);
            ui.painter().galley(
                egui::pos2(
                    start_x + icon_size + 8.0,
                    rect.center().y - text_galley.size().y * 0.5,
                ),
                text_galley,
                egui::Color32::WHITE,
            );
            choose_file = resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();

            ui.add_space(10.0);

            let button_reserve = if has_draft { 104.0 } else { 0.0 };
            let input_width = (ui.available_width() - button_reserve).max(120.0);
            let input_resp = ui
                .allocate_ui_with_layout(
                    egui::vec2(input_width, import_size.y),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        components::input_field(
                            ui,
                            &mut controller.draft_source,
                            tr(language, "File, link or share text"),
                        )
                    },
                )
                .inner;
            if input_resp.changed() {
                controller.resource_browser.invalidate();
                controller.resource_browser.url = controller.draft_source.clone();
                controller.error = None;
            }
            if input_resp.has_focus()
                && can_open
                && !egui::Popup::is_any_open(ui.ctx())
                && ui.input_mut(|input| {
                    input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                })
            {
                open_draft = true;
            }
            if has_draft
                && components::primary_button_enabled(ui, tr(language, "Open media"), can_open)
                    .clicked()
            {
                open_draft = true;
            }
        });
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(16.0, 4.0);
            for (icon, caption, tooltip) in hints {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let (icon_rect, icon_resp) =
                        ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    egui::Image::new(icon)
                        .tint(crate::ui::theme::text_weak())
                        .paint_at(ui, icon_rect);
                    let label_resp = ui.label(
                        egui::RichText::new(caption)
                            .size(11.5)
                            .color(crate::ui::theme::text_weak()),
                    );
                    icon_resp.on_hover_text(tooltip);
                    label_resp.on_hover_text(tooltip);
                });
            }
        });
        if open_draft {
            if let Err(error) = controller.start_draft_task() {
                controller.error = Some(error);
            } else {
                action = MediaAction::StopTranslation;
            }
        }
    });
    ui.add_space(12.0);
    if online {
        components::card(ui, |ui| {
            ui.set_width(ui.available_width());
            controller.resource_browser.url = controller.draft_source.clone();
            match controller.resource_browser.render_selection(
                ui,
                language,
                &snapshot.download_proxy_url,
            ) {
                Ok(true) => controller.error = None,
                Err(error) => controller.error = Some(error),
                _ => {}
            }
            if controller
                .resource_browser
                .selected_resource()
                .is_some_and(|episode| {
                    episode.kind != crate::media_import::discovery::MediaKind::Recorded
                })
            {
                components::validation_notice(
                    ui,
                    language,
                    tr(
                        language,
                        if controller
                            .resource_browser
                            .selected_resource()
                            .is_some_and(|episode| {
                                episode.kind == crate::media_import::discovery::MediaKind::Unknown
                            })
                        {
                            "Cannot determine whether this source is recorded"
                        } else {
                            "Live streams are not supported here"
                        },
                    ),
                );
            }
        });
        ui.add_space(6.0);
    }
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
    let mut open_folder: Option<std::path::PathBuf> = None;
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
                                    if components::open_button(ui, tr(language, "Open folder"))
                                        .clicked()
                                    {
                                        let dir = match &task.source {
                                            super::super::backend::MediaSource::LocalFile(path) => {
                                                path.parent()
                                                    .filter(|p| p.exists())
                                                    .map(std::path::Path::to_path_buf)
                                                    .unwrap_or_else(|| {
                                                        controller.storage_dir.clone()
                                                    })
                                            }
                                            _ => controller.storage_dir.clone(),
                                        };
                                        open_folder = Some(dir);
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
    if let Some(dir) = open_folder {
        #[cfg(any(windows, target_os = "linux"))]
        if let Err(error) = xrtranslate_client_core::file_dialog::open_directory(&dir) {
            controller.error = Some(error.to_string());
        }
    }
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
