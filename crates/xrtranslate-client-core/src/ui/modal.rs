use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};

#[derive(Clone, Debug)]
pub struct ModalPage {
    pub title: String,
    pub content: String,
    pub footnote: Option<String>,
    pub error_details: Option<String>,
    pub error_log: Option<String>,
}

impl ModalPage {
    pub fn new(title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            content: content.into(),
            footnote: None,
            error_details: None,
            error_log: None,
        }
    }

    pub fn footnote(mut self, footnote: impl Into<String>) -> Self {
        self.footnote = Some(footnote.into());
        self
    }
}

pub struct ModalDialog {
    pub open: bool,
    pub pages: Vec<ModalPage>,
    pub current_page: usize,
    pub show_ok_button: bool,
    pub ok_label: String,
    pub show_cancel_button: bool,
    pub cancel_label: String,
    action: Option<ModalAction>,
    ok_action: Option<ModalAction>,
    destructive_ok: bool,
    update_version: Option<String>,
    subject_badge: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalAction {
    DownloadUpdate,
    InstallUpdate,
    RestartApplication,
    MoveUserData,
    ConfirmResourceDeletion,
    ConfigureOcr,
}

impl Default for ModalDialog {
    fn default() -> Self {
        Self {
            open: false,
            pages: Vec::new(),
            current_page: 0,
            show_ok_button: true,
            ok_label: "OK".into(),
            show_cancel_button: false,
            cancel_label: "Cancel".into(),
            action: None,
            ok_action: None,
            destructive_ok: false,
            update_version: None,
            subject_badge: None,
        }
    }
}

impl ModalDialog {
    pub fn move_user_data(path: &std::path::Path, language: crate::i18n::UiLanguage) -> Self {
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "Move user data"),
                crate::i18n::tr(language, "XRTranslate will restart to move your data."),
            )],
            subject_badge: Some(path.display().to_string()),
            ok_label: crate::i18n::tr(language, "Move and restart").into(),
            show_cancel_button: true,
            cancel_label: crate::i18n::tr(language, "Cancel").into(),
            ok_action: Some(ModalAction::MoveUserData),
            ..Self::default()
        }
    }

    pub fn restart_required(language: crate::i18n::UiLanguage) -> Self {
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "Saved"),
                crate::i18n::tr(language, "Restart XRTranslate to apply changes."),
            )],
            ok_label: crate::i18n::tr(language, "Restart now").into(),
            show_cancel_button: true,
            cancel_label: crate::i18n::tr(language, "Later").into(),
            ok_action: Some(ModalAction::RestartApplication),
            ..Self::default()
        }
    }

    pub fn update_available(version: &str, language: crate::i18n::UiLanguage) -> Self {
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "A new version is here"),
                "",
            )],
            update_version: Some(format!("v{version}")),
            ok_label: crate::i18n::tr(language, "Update").into(),
            show_cancel_button: true,
            cancel_label: crate::i18n::tr(language, "Later").into(),
            ok_action: Some(ModalAction::DownloadUpdate),
            ..Self::default()
        }
    }

    pub fn update_ready(version: &str, language: crate::i18n::UiLanguage) -> Self {
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "Update ready"),
                crate::i18n::tr(language, "Install the update now?"),
            )],
            update_version: Some(format!("v{version}")),
            ok_label: crate::i18n::tr(
                language,
                if cfg!(target_os = "android") {
                    "Install"
                } else {
                    "Install and restart"
                },
            )
            .into(),
            show_cancel_button: true,
            cancel_label: crate::i18n::tr(language, "Later").into(),
            ok_action: Some(ModalAction::InstallUpdate),
            ..Self::default()
        }
    }

    pub fn confirm_resource_deletion(
        resource_label: &str,
        language: crate::i18n::UiLanguage,
    ) -> Self {
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "Delete downloaded resource?"),
                "",
            )],
            subject_badge: Some(resource_label.to_owned()),
            ok_label: crate::i18n::tr(language, "Delete").into(),
            show_cancel_button: true,
            cancel_label: crate::i18n::tr(language, "Cancel").into(),
            ok_action: Some(ModalAction::ConfirmResourceDeletion),
            destructive_ok: true,
            ..Self::default()
        }
    }

    pub fn configure_ocr(language: crate::i18n::UiLanguage) -> Self {
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "Screen Translation"),
                crate::i18n::tr(
                    language,
                    "OCR model is not configured yet. Go to the Welcome page to configure an OCR model?",
                ),
            )],
            ok_label: crate::i18n::tr(language, "Go to setup").into(),
            show_cancel_button: true,
            cancel_label: crate::i18n::tr(language, "Cancel").into(),
            ok_action: Some(ModalAction::ConfigureOcr),
            ..Self::default()
        }
    }

    pub fn usage_guidelines(language: crate::i18n::UiLanguage) -> Self {
        let content = crate::usage_guidelines::full_guidelines_text(language);
        Self {
            open: true,
            pages: vec![ModalPage::new(
                crate::i18n::tr(language, "Usage Guidelines"),
                content,
            )],
            ok_label: crate::i18n::tr(language, "Close").into(),
            ..Self::default()
        }
    }

    pub fn take_action(&mut self) -> Option<ModalAction> {
        self.action.take()
    }

    pub fn error(language: crate::i18n::UiLanguage, error: &str, log: Option<&str>) -> Self {
        let trimmed = error.trim();
        let summary = crate::ui::notifications::diagnostic_summary(trimmed, language)
            .unwrap_or_default();
        let mut page = ModalPage::new(
            crate::i18n::tr(language, "Something went wrong"),
            summary,
        );
        page.error_details = Some(trimmed.to_owned());
        page.error_log = log.filter(|log| !log.trim().is_empty()).map(str::to_owned);
        Self {
            open: true,
            pages: vec![page],
            ok_label: crate::i18n::tr(language, "Close").into(),
            ..Self::default()
        }
    }

    pub fn carousel(pages: Vec<ModalPage>) -> Self {
        Self {
            open: true,
            pages,
            ok_label: "Finish".into(),
            ..Self::default()
        }
    }

    pub fn render(&mut self, ctx: &egui::Context, language: crate::i18n::UiLanguage) {
        self.render_with_id(ctx, language, egui::Id::unique("modal_dialog"));
    }

    pub(super) fn render_with_id(
        &mut self,
        ctx: &egui::Context,
        language: crate::i18n::UiLanguage,
        id: egui::Id,
    ) {
        if !self.open || self.pages.is_empty() {
            return;
        }
        self.current_page = self.current_page.min(self.pages.len() - 1);
        let page = self.pages[self.current_page].clone();
        let total_pages = self.pages.len();
        let mut close = false;
        let dialog_width = if self.update_version.is_some() {
            360.0
        } else if self.subject_badge.is_some() && page.error_details.is_none() {
            420.0
        } else {
            500.0
        };
        let response = dialog_with_width(
            ctx,
            id,
            language,
            &page.title,
            dialog_width,
            |ui| {
                if let Some(version) = &self.update_version {
                    ui.label(
                        RichText::new(version)
                            .size(13.0)
                            .strong()
                            .color(crate::ui::theme::primary_dark()),
                    );
                    if !page.content.is_empty() {
                        ui.add_space(8.0);
                    }
                }
                if let Some(subject) = &self.subject_badge {
                    Frame::new()
                        .fill(crate::ui::theme::surface_control())
                        .stroke(Stroke::new(1.0, crate::ui::theme::border()))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(subject)
                                        .size(13.0)
                                        .strong()
                                        .color(crate::ui::theme::text_strong()),
                                )
                                .wrap(),
                            );
                        });
                    if !page.content.is_empty() {
                        ui.add_space(8.0);
                    }
                }
                if !page.content.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&page.content)
                                .size(13.5)
                                .color(crate::ui::theme::text_normal()),
                        )
                        .wrap(),
                    );
                }
                if let Some(details) = &page.error_details {
                    if !page.content.is_empty() {
                        ui.add_space(8.0);
                    }
                    crate::ui::components::dark_container_frame(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(details)
                                    .monospace()
                                    .size(12.0)
                                    .color(Color32::from_rgb(240, 244, 255)),
                            )
                            .wrap()
                            .selectable(true),
                        );
                    });
                }
                if let Some(footnote) = &page.footnote {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(footnote)
                            .small()
                            .color(crate::ui::theme::text_weak()),
                    );
                }
            },
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if let Some(details) = &page.error_details {
                        crate::ui::components::error_actions_with_log(
                            ui,
                            language,
                            details,
                            page.error_log.as_deref(),
                        );
                    } else if total_pages > 1 {
                        ui.label(
                            RichText::new(format!("{}/{}", self.current_page + 1, total_pages))
                                .size(12.0)
                                .color(crate::ui::theme::text_weak()),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.show_ok_button {
                            let final_page = self.current_page + 1 == total_pages;
                            let text = if final_page {
                                &self.ok_label
                            } else {
                                crate::i18n::tr(language, "Close")
                            };
                            let button = if self.destructive_ok {
                                crate::ui::components::danger_button(ui, text)
                            } else {
                                crate::ui::components::primary_button(ui, text)
                            };
                            if button.clicked() {
                                if final_page {
                                    self.action = self.ok_action;
                                }
                                close = true;
                            }
                        }
                        if self.show_cancel_button
                            && crate::ui::components::secondary_button(ui, &self.cancel_label)
                                .clicked()
                        {
                            close = true;
                        }
                        if total_pages > 1 {
                            if self.current_page + 1 < total_pages
                                && crate::ui::components::primary_button(
                                    ui,
                                    crate::i18n::tr(language, "Next"),
                                )
                                .clicked()
                            {
                                self.current_page += 1;
                            }
                            if self.current_page > 0
                                && crate::ui::components::secondary_button(
                                    ui,
                                    crate::i18n::tr(language, "Prev"),
                                )
                                .clicked()
                            {
                                self.current_page -= 1;
                            }
                        }
                    });
                });
            },
        );
        if close || response {
            self.open = false;
        }
    }
}

pub fn dialog(
    ctx: &egui::Context,
    id: egui::Id,
    language: crate::i18n::UiLanguage,
    title: &str,
    body: impl FnOnce(&mut egui::Ui),
    actions: impl FnOnce(&mut egui::Ui),
) -> bool {
    dialog_with_width(ctx, id, language, title, 500.0, body, actions)
}

pub fn dialog_with_width(
    ctx: &egui::Context,
    id: egui::Id,
    language: crate::i18n::UiLanguage,
    title: &str,
    max_width: f32,
    body: impl FnOnce(&mut egui::Ui),
    actions: impl FnOnce(&mut egui::Ui),
) -> bool {
    let available = ctx.content_rect().size();
    let width = (available.x - 48.0).clamp(120.0, max_width);
    let mut close = false;
    let frame_nr = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let (opened_at, _) = ctx.data_mut(|data| {
        let key = id.with("modal_anim");
        let prev = data.get_temp::<(f64, u64)>(key);
        let state = match prev {
            Some((started, last_seen)) if frame_nr <= last_seen + 1 => (started, frame_nr),
            _ => (now, frame_nr),
        };
        data.insert_temp(key, state);
        state
    });
    let anim_t = ((now - opened_at) as f32 / 0.14).clamp(0.0, 1.0);
    if anim_t < 1.0 {
        ctx.request_repaint();
    }
    let opacity = 0.82 + 0.18 * crate::ui::animation::AnimationSystem::ease_out_cubic(anim_t);

    let response = egui::Modal::new(id)
        .backdrop_color(Color32::from_black_alpha(68))
        .frame(Frame::NONE)
        .show(ctx, |ui| {
            ui.set_opacity(opacity);
            crate::ui::organic_border::show(
                ui,
                id.with("border"),
                Frame::new()
                    .fill(crate::ui::theme::modal_backdrop())
                    .corner_radius(crate::ui::theme::container_radius(16))
                    .inner_margin(Margin::symmetric(20, 18))
                    .shadow(egui::Shadow {
                        offset: [0, 10],
                        blur: 32,
                        spread: 0,
                        color: Color32::from_black_alpha(28),
                    }),
                crate::ui::theme::container_radius_f32(16.0),
                crate::ui::theme::border_strong().gamma_multiply(0.55),
                |ui| {
                    ui.set_width(width);
                    ui.set_max_height((available.y - 64.0).max(96.0));
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            close = crate::ui::components::icon_button(
                                ui,
                                crate::i18n::tr(language, "Close"),
                                egui::include_image!("../../resources/icons/x.svg"),
                            )
                            .clicked();
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(title)
                                            .size(17.5)
                                            .color(crate::ui::theme::text_strong())
                                            .strong(),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                    });
                    ui.add_space(10.0);
                    egui::ScrollArea::vertical()
                        .id_salt(id.with("body"))
                        .max_height((available.y - 196.0).clamp(48.0, 440.0))
                        .min_scrolled_height(0.0)
                        .show(ui, |ui| {
                            ui.set_width(width);
                            body(ui);
                        });
                    ui.add_space(14.0);
                    let sep_y = ui.cursor().top();
                    ui.painter().line_segment(
                        [
                            egui::pos2(ui.min_rect().left(), sep_y),
                            egui::pos2(ui.min_rect().left() + width, sep_y),
                        ],
                        Stroke::new(1.0, crate::ui::theme::border().gamma_multiply(0.32)),
                    );
                    ui.add_space(12.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, 0.0),
                        Layout::top_down(Align::Min),
                        actions,
                    );
                },
            );
        });
    close || response.should_close()
}

/// Returns a decision only when the user confirms or dismisses the dialog.
pub fn confirm(
    ctx: &egui::Context,
    id: egui::Id,
    language: crate::i18n::UiLanguage,
    title: &str,
    message: &str,
    confirm_label: &str,
    enabled: bool,
) -> Option<bool> {
    let mut decision = None;
    let close = dialog_with_width(
        ctx,
        id,
        language,
        title,
        420.0,
        |ui| {
            let mut lines = message.splitn(2, "\n\n");
            if let (Some(subject), Some(rest)) = (lines.next(), lines.next()) {
                Frame::new()
                    .fill(crate::ui::theme::surface_control())
                    .stroke(Stroke::new(1.0, crate::ui::theme::border()))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(subject)
                                    .size(13.0)
                                    .strong()
                                    .color(crate::ui::theme::text_strong()),
                            )
                            .wrap(),
                        );
                    });
                if !rest.trim().is_empty() {
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(rest)
                                .size(13.0)
                                .color(crate::ui::theme::text_normal()),
                        )
                        .wrap(),
                    );
                }
            } else {
                ui.add(
                    egui::Label::new(
                        RichText::new(message)
                            .size(13.5)
                            .color(crate::ui::theme::text_normal()),
                    )
                    .wrap(),
                );
            }
        },
        |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::components::danger_button_enabled(ui, confirm_label, enabled)
                    .clicked()
                {
                    decision = Some(true);
                }
                if crate::ui::components::secondary_button(ui, crate::i18n::tr(language, "Cancel"))
                    .clicked()
                {
                    decision = Some(false);
                }
            });
        },
    );
    decision.or_else(|| close.then_some(false))
}
