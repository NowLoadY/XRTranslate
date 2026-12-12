//! Fullscreen onboarding wizard and initial setup steps.
//!
//! Provides the step-by-step setup flow for model provider configuration,
//! optional Agent, TTS and OCR, and centralized resource download / runtime installation.

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use xrtranslate_assets::remote::ConnectionChannel;
use xrtranslate_assets::{ModelAssetId, ModelCapability, ModelLevel};

mod model_import;
pub(crate) mod recommendations;

use crate::{
    i18n,
    model_install::{
        NativeModelPackage, NativeModelTaskState, catalog_model_packages,
        configured_model_packages, default_model_for_vram, model_asset_is_present,
        model_packages_for_provider, set_model_asset,
    },
    onboarding::{STEP_ASR, STEP_LANGUAGES, STEP_OPTIONAL, STEP_TRANSLATION, STEP_WELCOME},
    ui::{animation::AnimationSystem, components, model_comparison, theme},
};

pub(crate) const STEPS: [&str; 6] = [
    "Welcome",
    "Languages",
    "Speech recognition",
    "Translation model",
    "Optional features",
    "Download",
];
const QQ_GROUP_NUMBER: &str = "1009732148";
const WELCOME_SHOWCASE_DELAY: f32 = 10.0;
const WELCOME_SHOWCASE_FADE: f32 = 0.55;

pub fn render_onboarding_fullscreen(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
) -> crate::ui::companion::OnboardingLayout {
    let total_pages = STEPS.len();
    let narrow = ui.available_width() < 680.0;
    let compact_height = ui.available_height() < 480.0;
    let compact = narrow || compact_height;
    let margin = if compact { 16 } else { 36 };
    let footer_margin_y = if compact_height { 8 } else { 10 };
    let footer_gap = if compact_height { 8.0 } else { 12.0 };
    let page_rect = ui.available_rect_before_wrap();
    let content_margin_y = if compact_height { 8 } else { 20 };
    if app.onboarding_page >= total_pages {
        app.onboarding_page = total_pages - 1;
    }
    let requirement = crate::onboarding::evaluate_step_requirement(
        app.onboarding_page,
        &app.project_root(),
        &app.service_config,
        &app.backend_manager,
        &app.model_task_manager,
        &app.runtime_installer,
    );

    let viewport_focused = ui.input(|input| input.viewport().focused.unwrap_or(true));
    let custom_background = app.background_image.is_loaded();
    let welcome = app.onboarding_page == 0;
    let mut companion = crate::ui::companion::OnboardingLayout {
        requirement,
        ..Default::default()
    };

    let footer = egui::Area::new(egui::Id::unique(("onboarding_bottom_nav", welcome)))
        .order(egui::Order::Middle)
        .constrain_to(page_rect)
        .anchor(
            if welcome {
                egui::Align2::RIGHT_BOTTOM
            } else {
                egui::Align2::CENTER_BOTTOM
            },
            [if welcome { -margin as f32 } else { 0.0 }, -footer_gap],
        )
        .fade_in(false)
        .show(ui.ctx(), |ui| {
            if welcome {
                // The anchored area can remember a narrower size from another
                // language. Let this single-line action measure its own width.
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                let next = components::primary_button_enabled(
                    ui,
                    i18n::tr(app.ui_language, "Continue"),
                    requirement.is_none(),
                );
                companion.next = next.rect;
                if next.clicked() {
                    app.onboarding_page += 1;
                }
                return;
            }
            ui.set_width((page_rect.width() - 2.0 * margin as f32).min(720.0));
            theme::floating_frame(theme::container_radius(18))
                .inner_margin(Margin::symmetric(16, footer_margin_y))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let final_page = app.onboarding_page + 1 == total_pages;
                    let tts_configured = app.service_config.tts_is_configured();
                    let agreement_satisfied = !tts_configured || app.usage_guidelines_accepted;
                    if final_page {
                        ui.horizontal_wrapped(|ui| {
                            if tts_configured
                                && components::checkbox(
                                    ui,
                                    &mut app.usage_guidelines_accepted,
                                    i18n::tr(app.ui_language, "I have read and agree"),
                                )
                                .changed()
                            {
                                app.save_settings();
                            }
                            if ui
                                .link(
                                    RichText::new(i18n::tr(app.ui_language, "Usage Guidelines"))
                                        .size(12.5),
                                )
                                .clicked()
                            {
                                app.modal_dialog = crate::ui::modal::ModalDialog::usage_guidelines(
                                    app.ui_language,
                                );
                            }
                        });
                    }
                    let hint = requirement.or_else(|| {
                        (final_page && !agreement_satisfied)
                            .then_some("Please agree to the Usage Guidelines to continue.")
                    });
                    companion.requirement = hint;
                    ui.horizontal(|ui| {
                        if app.onboarding_page > 0
                            && components::animated_button(ui, i18n::tr(app.ui_language, "Back"))
                                .clicked()
                        {
                            app.onboarding_page -= 1;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let next = components::primary_button_enabled(
                                ui,
                                i18n::tr(
                                    app.ui_language,
                                    if final_page {
                                        "Open Translation"
                                    } else {
                                        "Continue"
                                    },
                                ),
                                requirement.is_none() && (!final_page || agreement_satisfied),
                            );
                            companion.next = next.rect;
                            let next = if let Some(hint) = hint {
                                next.on_disabled_hover_text(i18n::tr(app.ui_language, hint))
                            } else {
                                next
                            };
                            if next.clicked() {
                                if final_page {
                                    app.finish_onboarding();
                                } else {
                                    app.onboarding_page += 1;
                                }
                            }
                        });
                    });
                });
        });

    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(if custom_background {
                    Color32::TRANSPARENT
                } else {
                    theme::content_backdrop(viewport_focused)
                })
                .inner_margin(Margin::symmetric(margin, content_margin_y))
                .stroke(Stroke::NONE),
        )
        .show(ui, |ui| {
            let content_width = ui.available_width();
            ui.set_max_width(content_width);
            ui.vertical(|ui| {
                ui.set_max_width(content_width);
                if narrow {
                    ui.horizontal(|ui| render_onboarding_brand(ui, app.ui_language));
                    ui.horizontal(|ui| render_onboarding_preferences(app, ui));
                } else {
                    ui.horizontal(|ui| {
                        render_onboarding_brand(ui, app.ui_language);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            render_onboarding_preferences(app, ui);
                        });
                    });
                }
                ui.add_space(if compact_height { 4.0 } else { 8.0 });
                let header_top = ui.cursor().top();
                let mut clicked_step = None;
                let steps = render_onboarding_steps(
                    ui,
                    app.ui_language,
                    &STEPS,
                    app.onboarding_page,
                    &mut clicked_step,
                );
                if let Some(target_step) = clicked_step {
                    app.onboarding_page = target_step;
                }
                let inline_guide = ui.max_rect().right() - steps.right() >= 280.0;
                ui.add_space(if inline_guide { 20.0 } else { 56.0 });
                companion.header = egui::Rect::from_min_max(
                    if inline_guide {
                        egui::pos2(steps.right() + 18.0, header_top - 8.0)
                    } else {
                        egui::pos2(ui.max_rect().left(), steps.bottom() + 8.0)
                    },
                    egui::pos2(ui.max_rect().right(), ui.cursor().top() - 4.0),
                );

                // Keep compute-resource headroom and language/import context docked across
                // model-selection and download pages when vertical space permits.
                let show_persistent_bar = app.onboarding_page >= STEP_ASR;
                if show_persistent_bar && !compact_height {
                    render_persistent_onboarding_bar(app, ui);
                    ui.add_space(10.0);
                }

                let scroll_height = if welcome {
                    (footer.response.rect.top() - footer_gap - ui.cursor().top()).max(0.0)
                } else {
                    ui.available_height()
                };
                // Keep content visible behind the floating navigation without an opaque edge fade.
                ui.spacing_mut().scroll.fade.strength = 0.0;
                egui::ScrollArea::vertical()
                    .max_height(scroll_height)
                    .auto_shrink([false, false])
                    .id_salt(("onboarding_content_scroll", app.onboarding_page))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if show_persistent_bar && compact_height {
                            render_persistent_onboarding_bar(app, ui);
                            ui.add_space(8.0);
                        }
                        let cur = app.onboarding_page;
                        crate::ui::animation::AnimationSystem::render_page_flip_transition(
                            ui,
                            cur,
                            |ui| match cur {
                                STEP_WELCOME => {
                                    companion.features =
                                        Some(render_onboarding_welcome(app.ui_language, ui));
                                    companion.welcome_bottom = Some(ui.min_rect().bottom());
                                }
                                STEP_LANGUAGES => recommendations::render_onboarding_languages(app, ui),
                                STEP_ASR => render_onboarding_primary_model(
                                    app,
                                    ui,
                                    "asr",
                                    ModelCapability::Asr,
                                    "Speech Recognition Model",
                                    Color32::from_rgb(59, 130, 246),
                                ),
                                STEP_TRANSLATION => render_onboarding_primary_model(
                                    app,
                                    ui,
                                    "translation",
                                    ModelCapability::Translation,
                                    "Translation Model",
                                    Color32::from_rgb(16, 185, 129),
                                ),
                                STEP_OPTIONAL => render_onboarding_optional(app, ui),
                                _ => render_onboarding_download(app, ui),
                            },
                        );
                        if !welcome {
                            // Let the last item scroll completely above the floating navigation.
                            ui.add_space(footer.response.rect.height() + footer_gap);
                        }
                    });
            });
        });

    render_qq_group_dialog(ui.ctx(), app.ui_language);
    companion.footer = footer.response.rect;
    companion
}

fn render_onboarding_social_icons(ui: &mut egui::Ui, language: i18n::UiLanguage) {
    for (icon, tooltip, url) in [
        (
            egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/github.svg"
            ),
            "GitHub: NowLoadY/XRTranslate",
            "https://github.com/NowLoadY/XRTranslate",
        ),
        (
            egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/globe.svg"
            ),
            "chatgpt.site: https://xrtranslate.nowloady.chatgpt.site",
            "https://xrtranslate.nowloady.chatgpt.site",
        ),
    ] {
        if onboarding_icon_button(ui, egui::Image::new(icon), tooltip) {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        ui.add_space(4.0);
    }
    if language == i18n::UiLanguage::Chinese
        && onboarding_icon_button(
            ui,
            egui::Image::new(egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/qq.svg"
            )),
            &i18n::tr(language, "QQ group"),
        )
    {
        ui.ctx()
            .data_mut(|data| data.insert_temp(egui::Id::unique("onboarding_qq_group"), true));
    }
}

fn render_onboarding_brand(ui: &mut egui::Ui, language: i18n::UiLanguage) {
    ui.label(
        RichText::new("XRTranslate")
            .size(15.0)
            .color(theme::primary())
            .strong(),
    );
    ui.add_space(6.0);
    render_onboarding_social_icons(ui, language);
}

fn render_onboarding_preferences(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let mut language = app.ui_language;
    if components::language_selector(ui, "onboarding_ui_language", &mut language) {
        app.set_ui_language(language);
    }
    ui.add_space(8.0);
    ui.menu_button("…", |ui| {
        render_onboarding_download_controls(app, ui);
    });
    if crate::app_update::AppUpdateManager::is_supported() && app.app_update_state().is_prominent()
    {
        ui.add_space(8.0);
        crate::ui::pages::settings::render_prominent_update_button(app, ui);
    }
}

fn render_onboarding_download_controls(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let mut proxy = app.download_proxy_url.clone();
    let proxy_response = components::singleline_input(
        ui,
        &mut proxy,
        i18n::tr(app.ui_language, "Proxy, e.g. http://127.0.0.1:7890"),
        220.0,
        false,
    );
    if proxy_response.lost_focus() || proxy_response.changed() {
        app.set_download_proxy_url(proxy);
    }
    if proxy_response.lost_focus()
        && matches!(
            app.app_update_state(),
            crate::app_update::AppUpdateState::Failed(_)
        )
    {
        app.check_for_updates();
    }
    if !app.app_update_state().is_prominent() {
        ui.add_space(8.0);
        crate::ui::pages::settings::render_update_action_button(app, ui);
    }
}

fn onboarding_icon_button(ui: &mut egui::Ui, icon: egui::Image<'_>, tooltip: &str) -> bool {
    let icon = icon
        .fit_to_exact_size(egui::vec2(20.0, 20.0))
        .tint(theme::text_weak());
    ui.add(
        egui::Button::image(icon)
            .frame(false)
            .min_size(egui::vec2(28.0, 28.0)),
    )
    .on_hover_text(tooltip)
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

fn render_qq_group_dialog(ctx: &egui::Context, language: i18n::UiLanguage) {
    let id = egui::Id::unique("onboarding_qq_group");
    if language != i18n::UiLanguage::Chinese {
        ctx.data_mut(|data| data.remove::<bool>(id));
        return;
    }
    if !ctx.data(|data| data.get_temp::<bool>(id).unwrap_or(false)) {
        return;
    }

    let mut close = false;
    let copied_id = id.with("copied_at");
    let now = ctx.input(|i| i.time);
    let copied = ctx
        .data(|data| data.get_temp::<f64>(copied_id))
        .is_some_and(|at| now - at < 1.2);
    let dismissed = crate::ui::modal::dialog_with_width(
        ctx,
        id,
        language,
        i18n::tr(language, "QQ group"),
        320.0,
        |ui| {
            let card = egui::Frame::new()
                .fill(theme::surface_control())
                .stroke(egui::Stroke::new(
                    1.0,
                    if copied {
                        theme::primary().gamma_multiply(0.75)
                    } else {
                        theme::border()
                    },
                ))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                RichText::new(i18n::tr(language, "Group number"))
                                    .small()
                                    .color(theme::text_weak()),
                            );
                            ui.label(
                                RichText::new(QQ_GROUP_NUMBER)
                                    .size(20.0)
                                    .strong()
                                    .color(theme::text_strong()),
                            );
                        });
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if components::copy_button(
                                    ui,
                                    i18n::tr(language, if copied { "Copied" } else { "Copy number" }),
                                )
                                .clicked()
                                {
                                    ctx.copy_text(QQ_GROUP_NUMBER.to_owned());
                                    ctx.data_mut(|data| data.insert_temp(copied_id, now));
                                }
                            },
                        );
                    });
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if card.clicked() {
                ctx.copy_text(QQ_GROUP_NUMBER.to_owned());
                ctx.data_mut(|data| data.insert_temp(copied_id, now));
            }
        },
        |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = components::primary_button(ui, i18n::tr(language, "Close")).clicked();
            });
        },
    );
    if close || dismissed {
        ctx.data_mut(|data| data.insert_temp(id, false));
    }
}

fn render_persistent_onboarding_bar(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    ensure_initial_model_defaults(app);
    let local_availability = app.runtime_installer.local_model_availability();
    if let Some(new_gpu) = model_comparison::vram_budget(
        ui,
        app.ui_language,
        &local_availability,
        &app.service_config.selected_model_asset_ids(),
    ) {
        app.set_preferred_gpu(&new_gpu);
    }

    ui.add_space(4.0);
    if ui.available_width() >= 760.0 {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                model_import::controls(app, ui);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    recommendations::render_persistent_language_summary(app, ui);
                });
            });
        });
    } else {
        recommendations::render_persistent_language_summary(app, ui);
        ui.add_space(4.0);
        model_import::controls(app, ui);
    }

    render_model_task_state(ui, app.ui_language, app.model_task_manager.state());
}

fn render_onboarding_steps(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    steps: &[&'static str],
    current: usize,
    clicked_step: &mut Option<usize>,
) -> egui::Rect {
    let compact = ui.available_width() < 680.0 || ui.available_height() < 480.0;
    let mut bounds = egui::Rect::NOTHING;
    let padding = ui.spacing().button_padding;
    ui.spacing_mut().button_padding = if compact {
        egui::vec2(10.0, 6.0)
    } else {
        egui::vec2(14.0, 8.0)
    };
    ui.horizontal_wrapped(|ui| {
        for (i, title) in steps.iter().enumerate() {
            let active = i == current;
            let visited = i < current;
            let fill = if active {
                theme::primary()
            } else if visited {
                Color32::from_rgb(219, 234, 254)
            } else {
                Color32::from_rgb(241, 245, 249)
            };
            let text_color = if active {
                Color32::WHITE
            } else if visited {
                theme::primary_dark()
            } else {
                theme::text_weak()
            };
            let label = i18n::tr(language, *title);
            let text = if compact || !active {
                (i + 1).to_string()
            } else {
                format!("{} {}", i + 1, label)
            };
            let step = ui.add(
                egui::Button::new(RichText::new(text).size(13.0).color(text_color).strong())
                    .min_size(if compact {
                        egui::vec2(36.0, 32.0)
                    } else {
                        egui::Vec2::ZERO
                    })
                    .fill(fill)
                    .stroke(Stroke::NONE)
                    .corner_radius(12)
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .sense(egui::Sense::click()),
            );
            let step = step
                .on_hover_text(label)
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if step.clicked() && !active {
                *clicked_step = Some(i);
            }
            bounds = bounds.union(step.rect);

            if i + 1 < steps.len() {
                ui.add_space(if compact { 10.0 } else { 4.0 });
            }
        }
    });
    ui.spacing_mut().button_padding = padding;
    bounds
}

fn onboarding_feature(
    ui: &mut egui::Ui,
    title: &'static str,
    description: &'static str,
    color: Color32,
    icon: egui::ImageSource<'static>,
    language: crate::i18n::UiLanguage,
) -> egui::Rect {
    let response = Frame::new()
        .inner_margin(Margin::symmetric(2, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(rect.center(), 20.0, color.gamma_multiply(0.35));
                egui::Image::new(icon)
                    .tint(theme::text_strong())
                    .paint_at(ui, rect.shrink(9.0));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(i18n::tr(language, title))
                            .size(14.0)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(i18n::tr(language, description))
                                .size(12.0)
                                .color(theme::text_normal()),
                        )
                        .wrap(),
                    );
                });
            });
        });
    ui.ctx()
        .layer_transform_to_global(ui.layer_id())
        .unwrap_or_default()
        * response.response.rect
}

fn render_onboarding_welcome(
    language: crate::i18n::UiLanguage,
    ui: &mut egui::Ui,
) -> [egui::Rect; 3] {
    let id = ui.make_persistent_id("welcome_entrance");
    let frame = ui.ctx().cumulative_frame_nr();
    let now = ui.input(|input| input.time);
    let started = ui.data_mut(|data| {
        let state = data.get_temp_mut_or_insert_with(id, || (frame, now));
        if frame > state.0 + 1 {
            state.1 = now;
        }
        state.0 = frame;
        state.1
    });
    let elapsed = (now - started) as f32;
    AnimationSystem::render_staggered(ui, id.with("title"), elapsed, 0, |ui| {
        ui.label(
            RichText::new(i18n::tr(language, "Welcome to XRTranslate"))
                .size(26.0)
                .color(theme::text_strong())
                .strong(),
        );
    });
    ui.add_space(16.0);
    let cards = [
        (
            "Audio Input",
            "Microphone or desktop audio.",
            Color32::from_rgb(59, 130, 246),
            egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/microphone.svg"
            ),
        ),
        (
            "Recognition & Translation",
            "Speak across languages.",
            Color32::from_rgb(16, 185, 129),
            egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/translation.svg"
            ),
        ),
        (
            "Plugins & Integrations",
            "Subtitles, voice, VRChat & ChilloutVR.",
            Color32::from_rgb(245, 158, 11),
            egui::include_image!("../../../resources/plugins/game_plugins/icon.svg"),
        ),
    ];
    let mut bounds = [egui::Rect::NOTHING; 3];
    crate::ui::layout::responsive_columns(ui, cards.len(), 220.0, |ui, index| {
        let (title, description, color, icon) = &cards[index];
        bounds[index] =
            AnimationSystem::render_staggered(ui, id.with(index), elapsed, index + 1, |ui| {
                onboarding_feature(ui, title, description, *color, icon.clone(), language)
            });
    });

    ui.add_space(20.0);
    let showcase_elapsed = elapsed - WELCOME_SHOWCASE_DELAY;
    ui.scope(|ui| {
        if showcase_elapsed <= 0.0 {
            // Keep the layout and image loading ready while hiding all controls.
            ui.set_invisible();
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f32(
                    (-showcase_elapsed).max(0.0),
                ));
        } else {
            let progress = (showcase_elapsed / WELCOME_SHOWCASE_FADE).clamp(0.0, 1.0);
            ui.multiply_opacity(AnimationSystem::ease_out_cubic(progress));
            if progress < 1.0 {
                ui.ctx().request_repaint();
            }
        }
        components::showcase(ui, language, &crate::ui::previews::welcome());
    });
    bounds
}

// ---------------------------------------------------------------------------
// Steps 2 & 3: Dedicated ASR and Translation Model Selection Pages
// ---------------------------------------------------------------------------

fn ensure_initial_model_defaults(app: &mut crate::XRTranslateApp) {
    let project_root = app.project_root();
    let local_availability = app.runtime_installer.local_model_availability();
    if app.model_defaults_initialized {
        return;
    }
    let Some(memory_bytes) = local_availability.available_memory_bytes() else {
        return;
    };
    let mut changed = false;
    let mut failed = false;
    if let Ok(current) = configured_model_packages(&project_root) {
        let primary_assets: Vec<_> = ["asr", "translation"]
            .into_iter()
            .filter_map(|category| app.service_config.onboarding_provider_state(category))
            .filter_map(|state| {
                state
                    .choices
                    .into_iter()
                    .find(|choice| choice.name == state.selected)?
                    .model_asset
            })
            .collect();

        let target_lang = recommendations::effective_target_language(app);
        let mut used_vram = 0_u64;
        for capability in [ModelCapability::Asr, ModelCapability::Translation] {
            let Some(package) = current.iter().find(|pkg| {
                pkg.capability == capability
                    && primary_assets.iter().any(|id| id == pkg.id.as_str())
            }) else {
                continue;
            };
            let already_installed =
                model_asset_is_present(&project_root, package.id).unwrap_or(false);
            let candidates = model_packages_for_provider(package.provider, capability);
            let ranked = recommendations::rank_local_models(
                &candidates,
                capability,
                &app.onboarding_languages,
                &target_lang,
                &local_availability,
                used_vram,
            );
            let current_entry = ranked.iter().find(|item| item.package.id == package.id);
            let needs_hardware_downgrade = package.level == ModelLevel::Normal
                && memory_bytes < xrtranslate_assets::MANAGED_LOCAL_MODEL_MINIMUM_VRAM_BYTES;
            let lacks_selected_language = !already_installed
                && !app.onboarding_languages.is_empty()
                && current_entry.is_some_and(|entry| !entry.full_coverage());
            let next_asset = if needs_hardware_downgrade || lacks_selected_language {
                ranked
                    .first()
                    .filter(|top| top.hardware_supported)
                    .map(|top| top.package.id)
                    .or_else(|| default_model_for_vram(package.provider, capability, memory_bytes))
            } else {
                None
            };
            if let Some(asset_id) = next_asset
                && asset_id != package.id
            {
                match set_model_asset(&project_root, capability, asset_id) {
                    Ok(()) => {
                        used_vram = used_vram.saturating_add(
                            xrtranslate_assets::manifest_for(asset_id).estimated_vram_bytes,
                        );
                        changed = true;
                    }
                    Err(error) => {
                        app.last_error = Some(error);
                        failed = true;
                    }
                }
            } else {
                used_vram = used_vram.saturating_add(
                    xrtranslate_assets::manifest_for(package.id).estimated_vram_bytes,
                );
            }
        }
    }
    if changed {
        if let Err(error) = app.service_config.reload() {
            app.last_error = Some(error);
            failed = true;
        }
        app.model_task_manager.invalidate_discovery();
        let requirements = app.runtime_requirements();
        if let Err(error) = app
            .runtime_installer
            .prepare_for(project_root, requirements)
        {
            app.last_error = Some(error);
            failed = true;
        }
    }
    if !failed {
        app.model_defaults_initialized = true;
        app.save_settings();
    }
}

fn render_onboarding_primary_model(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    category: &'static str,
    capability: ModelCapability,
    title: &'static str,
    stroke_color: Color32,
) {
    ensure_initial_model_defaults(app);
    let language = app.ui_language;
    let project_root = app.project_root();
    let local_availability = app.runtime_installer.local_model_availability();
    let packages = match configured_model_packages(&project_root) {
        Ok(packages) => packages,
        Err(error) => {
            app.last_error = Some(error);
            Vec::new()
        }
    };
    let provider = app.service_config.onboarding_provider_state(category);
    let package = packages.iter().find(|pkg| pkg.capability == capability);
    let levels = package.map_or_else(Vec::new, |pkg| {
        model_packages_for_provider(pkg.provider, pkg.capability)
    });
    let other_vram: u64 = app
        .service_config
        .selected_model_asset_ids()
        .into_iter()
        .map(xrtranslate_assets::manifest_for)
        .filter(|m| m.capability != capability)
        .map(|m| m.estimated_vram_bytes)
        .sum();
    let target_lang = recommendations::effective_target_language(app);
    let ranked = recommendations::rank_local_models(
        &levels,
        capability,
        &app.onboarding_languages,
        &target_lang,
        &local_availability,
        other_vram,
    );

    let result = onboarding_primary_capability_card(
        ui,
        language,
        category,
        capability,
        title,
        &project_root,
        provider,
        package.map(|pkg| pkg.id),
        &ranked,
        &app.model_task_manager,
        &local_availability,
        &app.account_connections,
        &mut app.api_models,
        &app.service_config,
        stroke_color,
        local_availability.available_memory_bytes().is_some(),
    );
    apply_model_card_actions(app, category, capability, result, language, ui);
}

#[allow(clippy::too_many_arguments)]
fn onboarding_primary_capability_card(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    category: &'static str,
    capability: ModelCapability,
    title: &'static str,
    project_root: &std::path::Path,
    mut provider: Option<crate::service_config::OnboardingProviderState>,
    selected_asset: Option<ModelAssetId>,
    ranked: &[recommendations::RankedModel],
    model_tasks: &crate::model_install::NativeModelTaskManager,
    local_availability: &crate::runtime_install::LocalModelAvailability,
    accounts: &crate::account_connections::AccountConnections,
    api_models: &mut crate::api_models::ApiModelCatalog,
    service_config: &crate::service_config::ServiceConfigEditor,
    stroke_color: Color32,
    show_remaining_fit: bool,
) -> ModelConfigCardResult {
    let mut result = ModelConfigCardResult::default();
    let border_id = ui.make_persistent_id(("onboarding_primary_model_border", category));
    crate::ui::organic_border::show(
        ui,
        border_id,
        Frame::new()
            .fill(theme::surface_control())
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(18)),
        16.0,
        stroke_color,
        |ui| {
            ui.set_width(ui.available_width());
            let guide_url = provider.as_ref().and_then(|p| {
                if p.channel == ConnectionChannel::Api {
                    p.choices
                        .iter()
                        .find(|c| c.name == p.selected)
                        .and_then(|c| c.guide_url.as_deref())
                } else {
                    None
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(i18n::tr(language, title))
                        .size(17.0)
                        .color(theme::text_strong())
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "· {}",
                        i18n::tr(
                            language,
                            if capability == ModelCapability::Asr {
                                "Speech → text"
                            } else {
                                "Text → translation"
                            },
                        )
                    ))
                    .size(12.5)
                    .color(theme::text_weak()),
                );
                if let Some(guide_url) = guide_url {
                    let guide_btn = ui.hyperlink_to(
                        RichText::new(format!("{} ↗", i18n::tr(language, "API Key Guide")))
                            .size(12.5)
                            .color(theme::primary()),
                        guide_url,
                    );
                    guide_btn.on_hover_text(format!(
                        "{}\n{}",
                        i18n::tr(language, "Open official documentation to get an API key"),
                        guide_url
                    ));
                }
            });
            ui.add_space(12.0);

            let Some(provider) = provider.as_mut() else {
                ui.label(i18n::tr(language, "No providers configured"));
                return;
            };

            let mut channel = provider.channel;
            let local_choice = provider.choices.iter().find(|choice| {
                choice.channel == ConnectionChannel::Local
                    && xrtranslate_assets::manifests_for_capability(capability).any(|manifest| {
                        manifest.provider == choice.name
                            && local_availability.supports(manifest.hardware)
                    })
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(i18n::tr(language, "Mode"))
                        .size(12.5)
                        .color(theme::text_weak()),
                );
                ui.add_space(4.0);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                for (value, label) in [
                    (ConnectionChannel::Local, "Local model"),
                    (ConnectionChannel::Account, "Account login"),
                    (ConnectionChannel::Api, "Online API"),
                ] {
                    let available = if value == ConnectionChannel::Local {
                        local_choice.is_some()
                    } else {
                        provider
                            .choices
                            .iter()
                            .any(|choice| choice.channel == value)
                    };
                    ui.add_enabled_ui(available, |ui| {
                        components::selectable_value(
                            ui,
                            &mut channel,
                            value,
                            i18n::tr(language, label),
                        );
                    });
                }
                if local_choice.is_none()
                    && provider
                        .choices
                        .iter()
                        .any(|choice| choice.channel == ConnectionChannel::Local)
                {
                    local_model_warning_icon(ui, language, local_availability);
                }
            });
            if channel != provider.channel {
                let choice = if channel == ConnectionChannel::Local {
                    local_choice
                } else {
                    provider
                        .choices
                        .iter()
                        .find(|choice| choice.channel == channel)
                };
                result.selected_provider = choice.map(|choice| choice.name.clone());
            }
            ui.add_space(12.0);

            if !provider.remote {
                let Some(current_asset) = selected_asset else {
                    return;
                };
                let wide = ui.available_width() >= 820.0;
                if wide {
                    let total_w = ui.available_width();
                    let gap = 20.0;
                    let usable = (total_w - gap - 1.0).max(0.0);
                    let left_w = (usable * 0.58).floor();
                    let right_w = (usable - left_w).floor();
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.allocate_ui_with_layout(
                            egui::vec2(left_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(left_w);
                                let outcome = recommendations::render_ranked_local_models(
                                    ui,
                                    language,
                                    project_root,
                                    current_asset,
                                    ranked,
                                    !model_tasks.is_busy(),
                                    local_availability,
                                    show_remaining_fit,
                                );
                                result.selected_asset = outcome.selected_asset;
                                result.delete_asset = outcome.delete_asset;
                            },
                        );
                        ui.allocate_ui_with_layout(
                            egui::vec2(right_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(right_w);
                                render_selected_local_model_sidebar(
                                    ui,
                                    language,
                                    capability,
                                    result.selected_asset.unwrap_or(current_asset),
                                );
                            },
                        );
                    });
                } else {
                    let outcome = recommendations::render_ranked_local_models(
                        ui,
                        language,
                        project_root,
                        current_asset,
                        ranked,
                        !model_tasks.is_busy(),
                        local_availability,
                        show_remaining_fit,
                    );
                    result.selected_asset = outcome.selected_asset;
                    result.delete_asset = outcome.delete_asset;
                    ui.add_space(14.0);
                    render_selected_local_model_sidebar(
                        ui,
                        language,
                        capability,
                        result.selected_asset.unwrap_or(current_asset),
                    );
                }
            } else {
                ui.label(i18n::tr(language, "Provider:"));
                let selected_label =
                    crate::service_config::provider_display_label(&provider.selected, language);
                components::combobox_ui(ui, (category, "online_provider"), selected_label, |ui| {
                    for choice in &provider.choices {
                        if choice.channel == provider.channel {
                            let label = crate::service_config::provider_display_label(
                                &choice.name,
                                language,
                            );
                            if components::selectable_label(
                                ui,
                                provider.selected == choice.name,
                                label,
                            )
                            .clicked()
                            {
                                result.selected_provider = Some(choice.name.clone());
                            }
                        }
                    }
                });
                if let Some(account) = provider.account {
                    result.account_action =
                        components::account_capsule(ui, account, accounts, language);
                    result.remote_fields = account_model_fields(
                        ui,
                        category,
                        provider,
                        accounts,
                        language,
                        &mut result.account_action,
                    );
                    if let Some(choice) = provider
                        .choices
                        .iter()
                        .find(|choice| choice.name == provider.selected)
                    {
                        ui.add_space(8.0);
                        components::language_flags(
                            ui,
                            language,
                            &choice
                                .supported_languages
                                .iter()
                                .map(String::as_str)
                                .collect::<Vec<_>>(),
                        );
                    }
                } else {
                    result.remote_fields = remote_provider_fields(
                        ui,
                        category,
                        capability,
                        project_root,
                        provider,
                        api_models,
                        service_config,
                        language,
                    );
                }
            }
        },
    );
    result
}

fn render_selected_local_model_sidebar(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    capability: ModelCapability,
    selected: ModelAssetId,
) {
    model_comparison::model_chart(ui, language, capability, Some(selected));
    ui.add_space(12.0);
    let manifest = xrtranslate_assets::manifest_for(selected);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "{} ({})",
                i18n::tr(language, "Supported languages"),
                manifest.languages.len()
            ))
            .size(12.0)
            .strong()
            .color(theme::text_strong()),
        );
        if let Some(license) = manifest
            .required_files
            .iter()
            .find(|file| file.role == xrtranslate_assets::ModelFileRole::License)
        {
            ui.hyperlink_to(
                RichText::new(i18n::tr(language, "Model license")).size(11.5),
                manifest.source.file_url(license.relative_path),
            );
        }
    });
    ui.add_space(6.0);
    components::language_flags(ui, language, manifest.languages);
}

fn apply_model_card_actions(
    app: &mut crate::XRTranslateApp,
    category: &'static str,
    capability: ModelCapability,
    result: ModelConfigCardResult,
    language: i18n::UiLanguage,
    ui: &mut egui::Ui,
) {
    let project_root = app.project_root();
    if let Some(action) = result.account_action {
        if action.changes_account(&app.account_connections) {
            app.backend_manager.invalidate_runtime();
        }
        if let Err(error) = app.account_connections.perform(action, &project_root) {
            app.notifications.error("", error);
        }
    }
    if let Some(asset_id) = result.delete_asset {
        app.request_model_resource_deletion(asset_id);
    }
    if let Some(follow) = result.follow_translation {
        app.service_config.set_agent_follows_translation(follow);
        let save_res = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, save_res);
    }
    if let Some(provider) = result.selected_provider {
        app.service_config
            .select_onboarding_provider(category, &provider);
        let save_res = app.service_config.save_onboarding_configuration();
        let saved = matches!(
            &save_res,
            Ok(crate::service_config::OnboardingSaveOutcome::Saved { .. })
        );
        handle_onboarding_save(app, save_res);
        let mapped_capability = match category {
            "asr" => Some(ModelCapability::Asr),
            "translation" => Some(ModelCapability::Translation),
            _ => None,
        };
        if saved
            && mapped_capability.is_some_and(|cap| !model_packages_for_provider(&provider, cap).is_empty())
        {
            app.model_defaults_initialized = false;
            app.save_settings();
        }
    }
    if let Some(fields) = result.remote_fields {
        app.service_config.set_onboarding_remote_fields(
            category,
            fields.model,
            fields.api_key,
            fields.workspace_id,
        );
        let save_res = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, save_res);
    }
    if let Some(message) = app.service_config.onboarding_message() {
        ui.add_space(10.0);
        components::error_notice(ui, language, message);
    }
    if let Some(asset_id) = result.selected_asset {
        if category == "agent" {
            app.service_config
                .select_agent_model(asset_id.as_str().to_owned());
            let save_res = app.service_config.save_onboarding_configuration();
            handle_onboarding_save(app, save_res);
        } else {
            match set_model_asset(&project_root, capability, asset_id) {
                Ok(()) => {
                    if let Err(error) = app.service_config.reload() {
                        app.last_error = Some(error);
                    }
                    app.model_task_manager.invalidate_discovery();
                    app.backend_manager.invalidate_runtime();
                    let requirements = app.runtime_requirements();
                    if let Err(error) = app
                        .runtime_installer
                        .prepare_for(project_root, requirements)
                    {
                        app.last_error = Some(error);
                    }
                    app.model_defaults_initialized = true;
                    app.save_settings();
                }
                Err(error) => app.last_error = Some(error),
            }
        }
    }
}

fn render_onboarding_model_cards(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    capabilities: &[(&'static str, ModelCapability, &'static str)],
) {
    let language = app.ui_language;
    let project_root = app.project_root();
    let local_availability = app.runtime_installer.local_model_availability();
    let packages = match configured_model_packages(&project_root) {
        Ok(packages) => packages,
        Err(error) => {
            app.last_error = Some(error);
            Vec::new()
        }
    };
    let mut model_change = None;
    let mut provider_change = None;
    let mut remote_fields = None;
    let mut account_action = None;
    let mut delete_model = None;
    let mut follow_translation = None;
    crate::ui::layout::responsive_columns(ui, capabilities.len(), 300.0, |ui, index| {
        let (category, capability, title) = &capabilities[index];
        let provider = app.service_config.onboarding_provider_state(category);
        let package = packages.iter().find(|package| {
            if *category == "agent" {
                provider
                    .as_ref()
                    .is_some_and(|state| state.model == package.id.as_str())
            } else {
                package.capability == *capability
            }
        });
        let mut levels = package.map_or_else(Vec::new, |package| {
            model_packages_for_provider(package.provider, package.capability)
        });
        if *category == "agent" {
            levels.retain(|package| {
                provider.as_ref().is_some_and(|state| {
                    state
                        .models
                        .iter()
                        .any(|model| model == package.id.as_str())
                })
            });
        }
        let result = onboarding_model_config_card(
            ui,
            language,
            category,
            *capability,
            title,
            &project_root,
            provider,
            package.map(|package| package.id),
            &levels,
            &app.model_task_manager,
            &local_availability,
            &app.account_connections,
            &mut app.api_models,
            &app.service_config,
            if index % 2 == 0 {
                Color32::from_rgb(59, 130, 246)
            } else {
                Color32::from_rgb(16, 185, 129)
            },
        );
        ui.add_space(12.0);
        if *category != "agent" {
            model_comparison::model_chart(
                ui,
                language,
                *capability,
                package.map(|package| package.id),
            );
        }
        if let Some(asset_id) = result.selected_asset {
            model_change = Some((*category, *capability, asset_id));
        }
        follow_translation = follow_translation.or(result.follow_translation);
        if let Some(provider) = result.selected_provider {
            provider_change = Some((*category, provider));
        }
        if result.account_action.is_some() {
            account_action = result.account_action;
        }
        if let Some(fields) = result.remote_fields {
            remote_fields = Some((*category, fields));
        }
        if let Some(asset_id) = result.delete_asset {
            delete_model = Some(asset_id);
        }
    });
    if let Some(action) = account_action {
        if action.changes_account(&app.account_connections) {
            app.backend_manager.invalidate_runtime();
        }
        if let Err(error) = app.account_connections.perform(action, &project_root) {
            app.notifications.error("", error);
        }
    }
    if let Some(asset_id) = delete_model {
        app.request_model_resource_deletion(asset_id);
    }
    if let Some(follow) = follow_translation {
        app.service_config.set_agent_follows_translation(follow);
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    }
    if let Some((category, provider)) = provider_change {
        app.service_config
            .select_onboarding_provider(category, &provider);
        let result = app.service_config.save_onboarding_configuration();
        let saved = matches!(
            &result,
            Ok(crate::service_config::OnboardingSaveOutcome::Saved { .. })
        );
        handle_onboarding_save(app, result);
        let capability = match category {
            "asr" => Some(ModelCapability::Asr),
            "translation" => Some(ModelCapability::Translation),
            _ => None,
        };
        if saved
            && capability.is_some_and(|capability| {
                !model_packages_for_provider(&provider, capability).is_empty()
            })
        {
            app.model_defaults_initialized = false;
            app.save_settings();
        }
    }
    if let Some((category, fields)) = remote_fields {
        app.service_config.set_onboarding_remote_fields(
            category,
            fields.model,
            fields.api_key,
            fields.workspace_id,
        );
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    }
    if let Some(message) = app.service_config.onboarding_message() {
        ui.add_space(10.0);
        components::error_notice(ui, language, message);
    }
    if let Some(("agent", _, asset_id)) = model_change {
        app.service_config
            .select_agent_model(asset_id.as_str().to_owned());
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    } else if let Some((_, capability, asset_id)) = model_change {
        match set_model_asset(&project_root, capability, asset_id) {
            Ok(()) => {
                if let Err(error) = app.service_config.reload() {
                    app.last_error = Some(error);
                }
                app.model_task_manager.invalidate_discovery();
                app.backend_manager.invalidate_runtime();
                let requirements = app.runtime_requirements();
                if let Err(error) = app
                    .runtime_installer
                    .prepare_for(project_root.clone(), requirements)
                {
                    app.last_error = Some(error);
                }
                app.model_defaults_initialized = true;
                app.save_settings();
            }
            Err(error) => app.last_error = Some(error),
        }
    }
}

#[derive(Default)]
struct ModelConfigCardResult {
    follow_translation: Option<bool>,
    selected_asset: Option<ModelAssetId>,
    selected_provider: Option<String>,
    remote_fields: Option<RemoteProviderFields>,
    account_action: Option<crate::account_connections::AccountAction>,
    delete_asset: Option<xrtranslate_assets::ModelAssetId>,
}

struct RemoteProviderFields {
    model: String,
    api_key: String,
    workspace_id: Option<String>,
}

fn local_model_warning_icon(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    availability: &crate::runtime_install::LocalModelAvailability,
) {
    let tooltip = match availability {
        crate::runtime_install::LocalModelAvailability::InsufficientVram {
            gpu,
            memory_bytes,
            required_bytes,
            ..
        } => format!(
            "{}\n\n{gpu}: {:.1} GiB / {:.0} GiB",
            i18n::tr(
                language,
                "Your GPU has less than 1 GiB of VRAM. GPU models require at least 1 GiB, so this option is disabled."
            ),
            *memory_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            *required_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        ),
        crate::runtime_install::LocalModelAvailability::Unavailable(reason) => format!(
            "{}\n\n{}",
            i18n::tr(
                language,
                "Local models are unavailable on this device. You can continue with an online API, or update the graphics driver or GPU and try again."
            ),
            reason
        ),
        crate::runtime_install::LocalModelAvailability::Detecting
        | crate::runtime_install::LocalModelAvailability::Available { .. } => return,
        crate::runtime_install::LocalModelAvailability::Cpu { .. } => return,
    };
    let icon = egui::Image::new(egui::include_image!(
        "../../../../crates/xrtranslate-client-core/resources/icons/alert-triangle.svg"
    ))
    .fit_to_exact_size(egui::vec2(18.0, 18.0))
    .tint(Color32::from_rgb(217, 119, 6))
    .sense(egui::Sense::hover());
    ui.add(icon).on_hover_text(tooltip);
}

fn model_hardware_hint(
    language: i18n::UiLanguage,
    hardware: xrtranslate_assets::ModelHardwareRequirements,
    availability: &crate::runtime_install::LocalModelAvailability,
) -> String {
    let uses_ram = hardware.accelerator == xrtranslate_assets::ModelAccelerator::Cpu
        || (availability.is_cpu()
            && hardware.accelerator == xrtranslate_assets::ModelAccelerator::LlamaGpu);
    let (device, memory) = if uses_ram {
        ("CPU", "RAM")
    } else {
        (hardware.accelerator.label(), "VRAM")
    };
    format!(
        "{} {} · {:.0} GiB {memory}",
        i18n::tr(language, "Requires at least"),
        device,
        hardware.minimum_memory_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
    )
}

fn local_model_choices(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    project_root: &std::path::Path,
    selected: &mut ModelAssetId,
    packages: &[NativeModelPackage],
    delete_enabled: bool,
    availability: &crate::runtime_install::LocalModelAvailability,
) -> Option<ModelAssetId> {
    let groups: Vec<_> = [
        ModelLevel::Small,
        ModelLevel::Normal,
        ModelLevel::Big,
        ModelLevel::Ultra,
    ]
    .into_iter()
    .filter(|level| packages.iter().any(|package| package.level == *level))
    .collect();
    if groups.is_empty() {
        return None;
    }
    let width = (groups.len() as f32 * 240.0).min(ui.ctx().content_rect().width() - 40.0);
    let columns = ((width / 210.0) as usize).clamp(1, groups.len());
    ui.set_width(width);
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
    ui.spacing_mut().item_spacing.x = 24.0;
    let mut delete = None;
    for row in groups.chunks(columns) {
        let rects = ui.columns(columns, |columns| {
            columns
                .iter_mut()
                .zip(row)
                .map(|(ui, level)| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(i18n::tr(language, level.as_str()))
                            .strong()
                            .color(theme::primary()),
                    );
                    ui.add_space(8.0);
                    for package in packages.iter().filter(|package| package.level == *level) {
                        let manifest = xrtranslate_assets::manifest_for(package.id);
                        let present =
                            model_asset_is_present(project_root, package.id).unwrap_or(false);
                        let available = availability.supports(package.hardware);
                        let choice = ui.add_enabled(
                            available,
                            egui::Button::selectable(
                                *selected == package.id,
                                RichText::new(package.label).size(12.0),
                            )
                            .wrap()
                            .min_size(egui::vec2(ui.available_width(), 32.0)),
                        );
                        if choice.clicked() {
                            *selected = package.id;
                            ui.close();
                        }
                        choice.on_disabled_hover_text(model_hardware_hint(
                            language,
                            package.hardware,
                            availability,
                        ));
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(format!(
                                    "≈ {:.1} GiB",
                                    manifest.estimated_vram_bytes as f64
                                        / (1024.0 * 1024.0 * 1024.0)
                                ))
                                .size(10.5)
                                .weak(),
                            );
                            if present {
                                ui.label(
                                    RichText::new(i18n::tr(language, "Installed"))
                                        .size(10.5)
                                        .color(Color32::from_rgb(16, 150, 110)),
                                );
                            }
                            if let Some(license) = manifest.required_files.iter().find(|file| {
                                file.role == xrtranslate_assets::ModelFileRole::License
                            }) {
                                ui.hyperlink_to(
                                    RichText::new(i18n::tr(language, "Model license")).size(10.5),
                                    manifest.source.file_url(license.relative_path),
                                );
                            }
                            if present
                                && ui
                                    .add_enabled_ui(delete_enabled, |ui| {
                                        components::resource_delete_button(ui, package.id, language)
                                    })
                                    .inner
                                    .clicked()
                            {
                                delete = Some(package.id);
                                ui.close();
                            }
                        });
                        ui.add_space(12.0);
                    }
                    ui.min_rect()
                })
                .collect::<Vec<_>>()
        });
        let bottom = rects.iter().map(egui::Rect::bottom).fold(0.0, f32::max);
        for pair in rects.windows(2) {
            let x = (pair[0].right() + pair[1].left()) * 0.5;
            let height = bottom - pair[0].top();
            let dashes = ((height * 0.65).min(96.0) / 14.0) as usize;
            let top = pair[0].top() + (height - (dashes as f32 * 14.0 - 6.0)) * 0.5;
            for dash in 0..dashes {
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(x - 2.0, top + dash as f32 * 14.0),
                        egui::vec2(4.0, 8.0),
                    ),
                    2.0,
                    theme::border().gamma_multiply(0.7),
                );
            }
        }
    }
    delete
}

#[allow(clippy::too_many_arguments)]
fn onboarding_model_config_card(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    category: &'static str,
    capability: ModelCapability,
    title: &'static str,
    project_root: &std::path::Path,
    mut provider: Option<crate::service_config::OnboardingProviderState>,
    selected_asset: Option<ModelAssetId>,
    levels: &[NativeModelPackage],
    model_tasks: &crate::model_install::NativeModelTaskManager,
    local_availability: &crate::runtime_install::LocalModelAvailability,
    accounts: &crate::account_connections::AccountConnections,
    api_models: &mut crate::api_models::ApiModelCatalog,
    service_config: &crate::service_config::ServiceConfigEditor,
    stroke_color: Color32,
) -> ModelConfigCardResult {
    let mut result = ModelConfigCardResult::default();
    let border_id = ui.make_persistent_id(("onboarding_model_config_border", category));
    crate::ui::organic_border::show(
        ui,
        border_id,
        Frame::new()
            .fill(theme::surface_control())
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(18)),
        16.0,
        stroke_color,
        |ui| {
            ui.set_width(ui.available_width());
            let guide_url = provider.as_ref().and_then(|p| {
                if p.channel == ConnectionChannel::Api && p.follow_translation != Some(true) {
                    p.choices
                        .iter()
                        .find(|c| c.name == p.selected)
                        .and_then(|c| c.guide_url.as_deref())
                } else {
                    None
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(i18n::tr(language, title))
                        .size(16.0)
                        .color(theme::text_strong())
                        .strong(),
                );
                if let Some(guide_url) = guide_url {
                    let guide_btn = ui.hyperlink_to(
                        RichText::new(format!("{} ↗", i18n::tr(language, "API Key Guide")))
                            .size(12.5)
                            .color(theme::primary()),
                        guide_url,
                    );
                    guide_btn.on_hover_text(format!(
                        "{}\n{}",
                        i18n::tr(language, "Open official documentation to get an API key"),
                        guide_url
                    ));
                }
            });
            if category != "agent" {
                ui.label(
                    RichText::new(i18n::tr(
                        language,
                        if capability == ModelCapability::Asr {
                            "Speech → text"
                        } else {
                            "Text → translation"
                        },
                    ))
                    .size(12.0)
                    .color(theme::text_weak()),
                );
            }
            ui.add_space(10.0);
            let Some(provider) = provider.as_mut() else {
                ui.label(i18n::tr(language, "No providers configured"));
                return;
            };

            if let Some(follow) = provider.follow_translation {
                let mut selected = follow;
                ui.horizontal_wrapped(|ui| {
                    components::selectable_value(
                        ui,
                        &mut selected,
                        true,
                        i18n::tr(language, "Follow translation model"),
                    );
                    ui.add_enabled_ui(!provider.choices.is_empty(), |ui| {
                        components::selectable_value(
                            ui,
                            &mut selected,
                            false,
                            i18n::tr(language, "Choose another model"),
                        );
                    });
                });
                if selected != follow {
                    result.follow_translation = Some(selected);
                    return;
                }
                if follow {
                    ui.add_space(8.0);
                    let display = if let Some(id) = ModelAssetId::from_config_key(&provider.model) {
                        xrtranslate_assets::manifest_for(id).label.to_owned()
                    } else if let Some(label) = provider
                        .account
                        .and_then(|account| accounts.snapshot(account))
                        .and_then(|snapshot| snapshot.models.as_ref())
                        .and_then(|models| models.iter().find(|m| m.id == provider.model))
                        .map(|model| model.label.clone())
                    {
                        label
                    } else if let Some(label) = api_models
                        .models(&provider.selected)
                        .and_then(|models| models.iter().find(|m| m.id == provider.model))
                        .map(|model| model.label.clone())
                    {
                        label
                    } else if !provider.model.is_empty() {
                        provider.model.clone()
                    } else {
                        crate::service_config::provider_display_label(&provider.selected, language)
                    };
                    ui.label(display);
                    if !provider.models.contains(&provider.model) {
                        ui.label(
                            RichText::new(i18n::tr(
                                language,
                                "Agent is unavailable for this model",
                            ))
                            .color(theme::text_weak()),
                        );
                    }
                    return;
                }
                ui.add_space(10.0);
            }

            ui.label(i18n::tr(language, "Mode"));
            let mut channel = provider.channel;
            let local_choice = provider.choices.iter().find(|choice| {
                choice.channel == ConnectionChannel::Local
                    && xrtranslate_assets::manifests_for_capability(capability).any(|manifest| {
                        manifest.provider == choice.name
                            && local_availability.supports(manifest.hardware)
                    })
            });
            ui.horizontal_wrapped(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                for (value, label) in [
                    (ConnectionChannel::Local, "Local model"),
                    (ConnectionChannel::Account, "Account login"),
                    (ConnectionChannel::Api, "Online API"),
                ] {
                    let available = if value == ConnectionChannel::Local {
                        local_choice.is_some()
                    } else {
                        provider
                            .choices
                            .iter()
                            .any(|choice| choice.channel == value)
                    };
                    ui.add_enabled_ui(available, |ui| {
                        components::selectable_value(
                            ui,
                            &mut channel,
                            value,
                            i18n::tr(language, label),
                        );
                    });
                }
            });
            if local_choice.is_none()
                && provider
                    .choices
                    .iter()
                    .any(|choice| choice.channel == ConnectionChannel::Local)
            {
                local_model_warning_icon(ui, language, local_availability);
            }
            if channel != provider.channel {
                let choice = if channel == ConnectionChannel::Local {
                    local_choice
                } else {
                    provider
                        .choices
                        .iter()
                        .find(|choice| choice.channel == channel)
                };
                result.selected_provider = choice.map(|choice| choice.name.clone());
            }
            ui.add_space(8.0);
            if !provider.remote {
                let Some(mut asset_id) = selected_asset else {
                    return;
                };
                ui.label(i18n::tr(language, "Model"));
                let selected_package = levels.iter().find(|package| package.id == asset_id);
                let selected_present = selected_package.is_some_and(|package| {
                    model_asset_is_present(project_root, package.id).unwrap_or(false)
                });
                let selected_name = selected_package.map_or_else(
                    || asset_id.as_str().to_owned(),
                    |package| {
                        format!(
                            "{} · {}",
                            i18n::tr(language, package.level.as_str()),
                            package.label
                        )
                    },
                );
                let selected_label = if selected_present {
                    format!("{} · {}", selected_name, i18n::tr(language, "Installed"))
                } else {
                    selected_name
                };
                let local_available = levels
                    .iter()
                    .any(|package| local_availability.supports(package.hardware));
                ui.horizontal(|ui| {
                    let width = ui.available_width().max(80.0);
                    ui.add_enabled_ui(local_available, |ui| {
                        components::combobox_ui_with_width(
                            ui,
                            (category, "model_level"),
                            selected_label,
                            Some(width),
                            |ui| {
                                result.delete_asset = local_model_choices(
                                    ui,
                                    language,
                                    project_root,
                                    &mut asset_id,
                                    levels,
                                    !model_tasks.is_busy(),
                                    local_availability,
                                );
                            },
                        );
                    });
                });
                if Some(asset_id) != selected_asset {
                    result.selected_asset = Some(asset_id);
                }
            } else {
                ui.label(i18n::tr(language, "Provider:"));
                let selected_label =
                    crate::service_config::provider_display_label(&provider.selected, language);
                components::combobox_ui(ui, (category, "online_provider"), selected_label, |ui| {
                    for choice in &provider.choices {
                        if choice.channel == provider.channel {
                            let label = crate::service_config::provider_display_label(
                                &choice.name,
                                language,
                            );
                            if components::selectable_label(
                                ui,
                                provider.selected == choice.name,
                                label,
                            )
                            .clicked()
                            {
                                result.selected_provider = Some(choice.name.clone());
                            }
                        }
                    }
                });
            }

            if !provider.remote {
                let asset_id = result.selected_asset.or(selected_asset);
                if let Some(asset_id) = asset_id {
                    let manifest = xrtranslate_assets::manifest_for(asset_id);
                    ui.add_space(9.0);
                    components::language_flags(ui, language, manifest.languages);
                }
            }

            if let Some(account) = provider.account {
                result.account_action =
                    components::account_capsule(ui, account, accounts, language);
                result.remote_fields = account_model_fields(
                    ui,
                    category,
                    provider,
                    accounts,
                    language,
                    &mut result.account_action,
                );
                if let Some(choice) = provider
                    .choices
                    .iter()
                    .find(|choice| choice.name == provider.selected)
                {
                    components::language_flags(
                        ui,
                        language,
                        &choice
                            .supported_languages
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>(),
                    );
                }
            } else if provider.remote {
                result.remote_fields = remote_provider_fields(
                    ui,
                    category,
                    capability,
                    project_root,
                    provider,
                    api_models,
                    service_config,
                    language,
                );
            } else {
                match local_availability {
                    crate::runtime_install::LocalModelAvailability::InsufficientVram { .. } => {}
                    crate::runtime_install::LocalModelAvailability::Unavailable(_) => {}
                    crate::runtime_install::LocalModelAvailability::Detecting => {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(i18n::tr(language, "Detecting GPU…"))
                                .size(11.5)
                                .color(theme::text_weak()),
                        );
                    }
                    crate::runtime_install::LocalModelAvailability::Available { .. } => {}
                    crate::runtime_install::LocalModelAvailability::Cpu { .. } => {}
                }
            }
        },
    );
    result
}

// ---------------------------------------------------------------------------
// Step 3: Optional capabilities (downloads are handled in the final step)
// ---------------------------------------------------------------------------

fn render_onboarding_optional(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    ui.heading(i18n::tr(app.ui_language, "Optional features"));
    ui.add_space(16.0);
    let builtin_count = if cfg!(target_os = "android") { 2 } else { 3 };
    let plugin_cards = app.plugin_host.model_cards();
    crate::ui::layout::responsive_grid(
        ui,
        builtin_count + plugin_cards.len(),
        2,
        340.0,
        |ui, index| match index {
            0 => render_onboarding_model_cards(
                app,
                ui,
                &[("agent", ModelCapability::Translation, "Agent Model")],
            ),
            1 => render_onboarding_tts(app, ui),
            #[cfg(not(target_os = "android"))]
            2 => render_onboarding_ocr(app, ui),
            _ => {
                if let Some(id) = plugin_cards.get(index - builtin_count) {
                    app.plugin_host.model_card(ui, id, app.ui_language, |res| {
                        app.model_task_manager.is_model_ready(res)
                    });
                }
            }
        },
    );
}

fn onboarding_surface(ui: &egui::Ui, color: Color32) -> Frame {
    Frame::new()
        .fill(theme::panel_fill(ui.ctx(), theme::surface_tinted(color)))
        .corner_radius(CornerRadius::same(20))
        .inner_margin(Margin::same(18))
}

#[allow(clippy::too_many_arguments)]
fn searchable_model_combobox(
    ui: &mut egui::Ui,
    combo_id: (&str, &str),
    search_salt: (&str, &str),
    selected_label: &str,
    selected: &mut String,
    models: &[xrtranslate_connections::AccountModel],
    language: i18n::UiLanguage,
    allow_custom_entry: Option<&dyn Fn(&str) -> bool>,
) {
    let search_id = ui.make_persistent_id(search_salt);
    components::combobox_ui_with_close_behavior(
        ui,
        combo_id,
        selected_label,
        None,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            let mut query = ui.memory(|m| m.data.get_temp::<String>(search_id).unwrap_or_default());
            ui.add_space(2.0);
            let edit = egui::TextEdit::singleline(&mut query)
                .hint_text(i18n::tr(language, "Search models…"))
                .desired_width(220.0)
                .margin(Margin::symmetric(6, 4));
            components::text_edit_ui(ui, search_id.with("edit"), edit);
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(2.0);
            ui.memory_mut(|m| m.data.insert_temp(search_id, query.clone()));

            let trimmed = query.trim();
            let needle = trimmed.to_ascii_lowercase();
            let mut matched = 0usize;
            let mut exact_match = false;
            egui::ScrollArea::vertical()
                .max_height(280.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for model in models {
                        if !trimmed.is_empty() && model.id.eq_ignore_ascii_case(trimmed) {
                            exact_match = true;
                        }
                        if !needle.is_empty()
                            && !model.label.to_ascii_lowercase().contains(&needle)
                            && !model.id.to_ascii_lowercase().contains(&needle)
                        {
                            continue;
                        }
                        matched += 1;
                        let resp =
                            components::selectable_value(ui, selected, model.id.clone(), &model.label);
                        let clicked = resp.clicked();
                        if model.label != model.id {
                            resp.on_hover_text(&model.id);
                        }
                        if clicked {
                            ui.close();
                            ui.memory_mut(|m| m.data.insert_temp(search_id, String::new()));
                        }
                    }
                    if !trimmed.is_empty()
                        && !exact_match
                        && xrtranslate_connections::api_models::is_valid_model_id(trimmed)
                        && allow_custom_entry.is_some_and(|allowed| allowed(trimmed))
                    {
                        if matched > 0 {
                            ui.separator();
                        }
                        let custom_label =
                            format!("{}: {trimmed}", i18n::tr(language, "Use model"));
                        if components::selectable_label(ui, *selected == trimmed, custom_label)
                            .clicked()
                        {
                            *selected = trimmed.to_owned();
                            ui.close();
                            ui.memory_mut(|m| m.data.insert_temp(search_id, String::new()));
                        }
                        matched += 1;
                    }
                    if matched == 0 {
                        ui.label(
                            RichText::new(i18n::tr(language, "No matching models"))
                                .size(12.0)
                                .color(theme::text_weak()),
                        );
                    }
                });
        },
    );
}

fn account_model_fields(
    ui: &mut egui::Ui,
    category: &str,
    provider: &mut crate::service_config::OnboardingProviderState,
    connections: &crate::account_connections::AccountConnections,
    language: i18n::UiLanguage,
    action: &mut Option<crate::account_connections::AccountAction>,
) -> Option<RemoteProviderFields> {
    if provider.server_managed {
        return None;
    }
    let previous = provider.model.clone();
    let discovered = provider
        .account
        .and_then(|account| connections.snapshot(account))
        .and_then(|snapshot| snapshot.models.as_ref());
    if provider
        .account
        .is_some_and(|account| account.browser_oauth())
        && discovered.is_none_or(Vec::is_empty)
    {
        return None;
    }
    if let Some(models) = discovered {
        if !models.iter().any(|model| model.id == provider.model) {
            provider.model = models
                .first()
                .map(|model| model.id.clone())
                .unwrap_or_default();
        }
    }
    ui.label(i18n::tr(language, "Model"));
    let label = discovered
        .and_then(|models| models.iter().find(|m| m.id == provider.model))
        .map(|model| model.label.clone())
        .unwrap_or_else(|| provider.model.clone());
    ui.horizontal(|ui| {
        if let Some(models) = discovered.filter(|models| models.len() > 10) {
            searchable_model_combobox(
                ui,
                (category, "account_model"),
                (category, "account_model_search"),
                &label,
                &mut provider.model,
                models,
                language,
                None,
            );
        } else {
            components::combobox_ui(ui, (category, "account_model"), &label, |ui| {
                if let Some(models) = discovered {
                    for model in models {
                        let resp = components::selectable_value(
                            ui,
                            &mut provider.model,
                            model.id.clone(),
                            &model.label,
                        );
                        if model.label != model.id {
                            resp.on_hover_text(&model.id);
                        }
                    }
                } else {
                    for model in &provider.models {
                        components::selectable_value(ui, &mut provider.model, model.clone(), model);
                    }
                }
            });
        }
        if let Some(account) = provider.account.filter(|account| {
            connections
                .snapshot(*account)
                .is_some_and(|s| s.models.is_some())
        }) {
            ui.add_enabled_ui(!connections.is_busy(), |ui| {
                if components::refresh_button(ui, i18n::tr(language, "Refresh models")).clicked() {
                    *action = Some(crate::account_connections::AccountAction::RefreshModels(
                        account,
                    ));
                }
            });
        }
    });
    (provider.model != previous).then(|| RemoteProviderFields {
        model: provider.model.clone(),
        api_key: provider.api_key.clone(),
        workspace_id: provider.workspace_id.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
fn remote_provider_fields(
    ui: &mut egui::Ui,
    category: &str,
    capability: ModelCapability,
    project_root: &std::path::Path,
    provider: &mut crate::service_config::OnboardingProviderState,
    api_models: &mut crate::api_models::ApiModelCatalog,
    service_config: &crate::service_config::ServiceConfigEditor,
    language: i18n::UiLanguage,
) -> Option<RemoteProviderFields> {
    let previous_model = provider.model.clone();
    let discovery_query = crate::api_models::resolve_query(
        &provider.selected,
        capability,
        &provider.url,
        &provider.api_key,
        provider.workspace_id.as_deref(),
    );
    if let Some(query) = &discovery_query {
        api_models.maybe_auto_refresh(&provider.selected, query.clone(), project_root);
    }

    let is_agent = category == "agent";
    let model_allowed = |id: &str| {
        !is_agent || service_config.agent_accepts_model(&provider.selected, id)
    };
    let mut options: Vec<xrtranslate_connections::AccountModel> = Vec::new();
    let mut push_unique = |id: String, label: String| {
        if id.is_empty()
            || !model_allowed(&id)
            || options.iter().any(|existing| existing.id == id)
        {
            return;
        }
        options.push(xrtranslate_connections::AccountModel { id, label });
    };
    if discovery_query.is_some()
        && let Some(discovered) = api_models.models(&provider.selected)
    {
        for model in discovered {
            push_unique(model.id.clone(), model.label.clone());
        }
    }
    for model in &provider.models {
        push_unique(model.clone(), model.clone());
    }
    if !provider.model.is_empty() {
        push_unique(provider.model.clone(), provider.model.clone());
    }

    let selected_label = options
        .iter()
        .find(|model| model.id == provider.model)
        .map(|model| model.label.clone())
        .unwrap_or_else(|| provider.model.clone());

    ui.add_space(12.0);
    ui.label(i18n::tr(language, "Model"));
    ui.horizontal(|ui| {
        if discovery_query.is_some() || options.len() > 10 {
            searchable_model_combobox(
                ui,
                (category, "online_model"),
                (category, "online_model_search"),
                &selected_label,
                &mut provider.model,
                &options,
                language,
                discovery_query.is_some().then_some(&model_allowed as &dyn Fn(&str) -> bool),
            );
        } else {
            components::combobox_ui(ui, (category, "online_model"), &selected_label, |ui| {
                for model in &options {
                    components::selectable_value(
                        ui,
                        &mut provider.model,
                        model.id.clone(),
                        &model.label,
                    );
                }
            });
        }
        if let Some(query) = discovery_query.clone() {
            if api_models.is_busy_for(&provider.selected) {
                ui.add(egui::Spinner::new().size(16.0));
            } else {
                let can_refresh = !provider.api_key.trim().is_empty();
                let resp = ui
                    .add_enabled_ui(can_refresh, |ui| {
                        components::refresh_button(ui, i18n::tr(language, "Refresh models"))
                    })
                    .inner;
                if resp.clicked() {
                    api_models.refresh(provider.selected.clone(), query, project_root);
                } else if !can_refresh {
                    resp.on_disabled_hover_text(i18n::tr(
                        language,
                        "Enter an API key to fetch available models.",
                    ));
                }
            }
        }
    });
    if discovery_query.is_some()
        && let Some(error) = api_models.error_for(&provider.selected)
    {
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::tr_dynamic(language, error))
                .size(11.5)
                .color(Color32::from_rgb(180, 83, 9)),
        );
    }
    ui.add_space(8.0);
    ui.label(i18n::tr(language, "API key"));
    let key = components::singleline_input(
        ui,
        &mut provider.api_key,
        i18n::tr(language, "API key"),
        (ui.available_width() - 16.0).max(0.0),
        true,
    );
    let mut changed = key.changed() || provider.model != previous_model;
    if let Some(workspace) = &mut provider.workspace_id {
        ui.add_space(8.0);
        ui.label(i18n::tr(language, "Workspace ID"));
        changed |= components::singleline_input(
            ui,
            workspace,
            i18n::tr(language, "Workspace ID"),
            (ui.available_width() - 16.0).max(0.0),
            false,
        )
        .changed();
    }
    changed.then(|| RemoteProviderFields {
        model: provider.model.clone(),
        api_key: provider.api_key.clone(),
        workspace_id: provider.workspace_id.clone(),
    })
}

fn render_onboarding_tts(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let language = app.ui_language;
    let provider = app.service_config.onboarding_provider_state("tts");
    let mut selected_provider = None;
    let project_root = app.project_root();
    let mut delete_tts = None;
    let mut model_change = None;
    let mut voice_change = None;
    let mut remote_fields = None;
    let mut account_action = None;

    let color = Color32::from_rgb(244, 113, 136);
    onboarding_surface(ui, color).show(ui, |ui| {
        ui.set_width(ui.available_width());
        onboarding_feature(
            ui,
            "Voice Playback",
            "Read translations aloud.",
            color,
            egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/tts-center.svg"
            ),
            language,
        );
        ui.add_space(10.0);
        let Some(mut provider) = provider else {
            ui.label(i18n::tr(language, "No providers configured"));
            return;
        };
        selected_provider = optional_provider_selector(
            ui,
            "tts",
            &provider,
            &project_root,
            language,
            &app.runtime_installer.local_model_availability(),
        );
        ui.add_space(10.0);
        if let Some(account) = provider.account {
            account_action =
                components::account_capsule(ui, account, &app.account_connections, language);
            remote_fields = account_model_fields(
                ui,
                "tts",
                &mut provider,
                &app.account_connections,
                language,
                &mut account_action,
            );
        } else if provider.remote {
            if let Some(url) = provider
                .choices
                .iter()
                .find(|choice| choice.name == provider.selected)
                .and_then(|choice| choice.guide_url.as_deref())
            {
                ui.hyperlink_to(format!("{} ↗", i18n::tr(language, "API Key Guide")), url);
            }
            remote_fields = remote_provider_fields(
                ui,
                "tts",
                ModelCapability::Tts,
                &project_root,
                &mut provider,
                &mut app.api_models,
                &app.service_config,
                language,
            );
        } else if provider.selected != "none" {
            let selected_choice = provider
                .choices
                .iter()
                .find(|choice| choice.name == provider.selected);
            let packages = crate::model_install::model_packages_for_provider(
                &provider.selected,
                ModelCapability::Tts,
            );
            if !packages.is_empty() {
                ui.add_space(5.0);
                ui.label(
                    RichText::new(i18n::tr(language, "Languages"))
                        .size(12.5)
                        .color(theme::text_weak()),
                );
                let selected_assets = selected_choice
                    .map(|choice| choice.model_assets.as_slice())
                    .unwrap_or_default();
                let availability = app.runtime_installer.local_model_availability();
                for package in packages {
                    let checked = selected_assets
                        .iter()
                        .any(|asset| asset == package.id.as_str());
                    let package_enabled = availability.supports(package.hardware);
                    let may_toggle = package_enabled
                        && (!checked || selected_assets.len() > 1)
                        && !app.model_task_manager.is_busy();
                    ui.horizontal_wrapped(|ui| {
                        let mut next = checked;
                        let language_pack = if package.languages.is_empty() {
                            package.label.to_owned()
                        } else {
                            format!("{} — {}", package.languages.join(", "), package.label)
                        };
                        if ui
                            .add_enabled(may_toggle, egui::Checkbox::new(&mut next, language_pack))
                            .changed()
                        {
                            model_change = Some((
                                provider.selected.clone(),
                                package.id.as_str().to_owned(),
                                next,
                            ));
                        }
                        let present =
                            model_asset_is_present(&project_root, package.id).unwrap_or(false);
                        if present {
                            ui.label(
                                RichText::new(i18n::tr(language, "Installed"))
                                    .size(11.5)
                                    .color(theme::text_weak()),
                            );
                            if components::resource_delete_button(ui, package.id, language)
                                .clicked()
                            {
                                delete_tts = Some(package.id);
                            }
                        }
                    });
                }
                if let Some(choice) = selected_choice {
                    for asset in &choice.model_assets {
                        let Some(id) = xrtranslate_assets::ModelAssetId::from_config_key(asset)
                        else {
                            continue;
                        };
                        let manifest = xrtranslate_assets::manifest_for(id);
                        let mut voice_languages = manifest
                            .voice_presets
                            .iter()
                            .map(|preset| preset.language)
                            .collect::<Vec<_>>();
                        voice_languages.sort_unstable();
                        voice_languages.dedup();
                        for voice_language in voice_languages {
                            let choices = manifest
                                .voice_presets
                                .iter()
                                .filter(|preset| preset.language == voice_language)
                                .collect::<Vec<_>>();
                            let Some(default) = choices
                                .iter()
                                .copied()
                                .find(|preset| preset.is_default)
                                .or_else(|| choices.first().copied())
                            else {
                                continue;
                            };
                            let configured = choice
                                .voices
                                .get(voice_language)
                                .and_then(|key| {
                                    choices.iter().copied().find(|preset| preset.key == key)
                                })
                                .unwrap_or(default);
                            let mut selected_key = configured.key.to_owned();
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} ({voice_language}):",
                                        i18n::tr(language, "Base voice / accent")
                                    ))
                                    .size(12.0)
                                    .color(theme::text_weak()),
                                );
                                components::combobox_ui(
                                    ui,
                                    ("onboarding_tts_voice", &provider.selected, id),
                                    configured.label,
                                    |ui| {
                                        for preset in &choices {
                                            components::selectable_value(
                                                ui,
                                                &mut selected_key,
                                                preset.key.to_owned(),
                                                preset.label,
                                            );
                                        }
                                    },
                                );
                            });
                            if selected_key != configured.key {
                                voice_change = Some((
                                    provider.selected.clone(),
                                    voice_language.to_owned(),
                                    selected_key,
                                ));
                            }
                        }
                    }
                }
                match availability {
                    crate::runtime_install::LocalModelAvailability::InsufficientVram { .. } => {}
                    crate::runtime_install::LocalModelAvailability::Unavailable(_) => {}
                    crate::runtime_install::LocalModelAvailability::Detecting => {
                        ui.label(
                            RichText::new(i18n::tr(language, "Detecting GPU…"))
                                .size(11.5)
                                .color(theme::text_weak()),
                        );
                    }
                    crate::runtime_install::LocalModelAvailability::Available { .. } => {}
                    crate::runtime_install::LocalModelAvailability::Cpu { .. } => {}
                }
            } else if let Some(languages) = selected_choice
                .map(|choice| choice.supported_languages.as_slice())
                .filter(|languages| !languages.is_empty())
            {
                ui.add_space(5.0);
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        i18n::tr(language, "Supported synthesis languages:"),
                        languages.join(", ")
                    ))
                    .size(12.5)
                    .color(theme::text_weak()),
                );
            }
        }
    });

    if let Some(asset_id) = delete_tts {
        app.request_model_resource_deletion(asset_id);
    }

    if let Some((provider, asset, enabled)) = model_change {
        app.service_config
            .set_onboarding_model_enabled("tts", &provider, &asset, enabled);
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    }
    if let Some((provider, voice_language, preset)) = voice_change {
        app.service_config
            .set_onboarding_voice_preset(&provider, &voice_language, &preset);
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    }

    if let Some(action) = account_action {
        if action.changes_account(&app.account_connections) {
            app.backend_manager.invalidate_runtime();
        }
        if let Err(error) = app.account_connections.perform(action, &project_root) {
            app.notifications.error("", error);
        }
    }
    if let Some(fields) = remote_fields {
        app.service_config.set_onboarding_remote_fields(
            "tts",
            fields.model,
            fields.api_key,
            fields.workspace_id,
        );
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    }
    if let Some(selected) = selected_provider {
        app.service_config
            .select_onboarding_provider("tts", &selected);
        let result = app.service_config.save_onboarding_configuration();
        handle_onboarding_save(app, result);
    }
}

fn optional_provider_selector(
    ui: &mut egui::Ui,
    category: &str,
    provider: &crate::service_config::OnboardingProviderState,
    project_root: &std::path::Path,
    language: i18n::UiLanguage,
    availability: &crate::runtime_install::LocalModelAvailability,
) -> Option<String> {
    let mut selected_provider = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(i18n::tr(language, "Provider:"));

        let selected_label = provider
            .choices
            .iter()
            .find(|choice| choice.name == provider.selected)
            .map(|choice| provider_choice_resource(choice, project_root, language).0)
            .unwrap_or_else(|| provider.selected.clone());
        components::combobox_ui(ui, (category, "provider"), selected_label, |ui| {
            for choice in &provider.choices {
                let (label, _asset_id, _present) =
                    provider_choice_resource(choice, project_root, language);
                let local_available = !choice.model_assets.is_empty()
                    && choice.model_assets.iter().all(|key| {
                        ModelAssetId::from_config_key(key).is_some_and(|id| {
                            availability.supports(xrtranslate_assets::manifest_for(id).hardware)
                        })
                    });
                let response = ui.add_enabled_ui(
                    choice.name == "none" || choice.remote || local_available,
                    |ui| {
                        if components::selectable_label(ui, provider.selected == choice.name, label)
                            .clicked()
                        {
                            selected_provider = Some(choice.name.clone());
                        }
                    },
                );
                if let Some(model) = choice
                    .model_assets
                    .iter()
                    .filter_map(|key| ModelAssetId::from_config_key(key))
                    .map(xrtranslate_assets::manifest_for)
                    .find(|model| !availability.supports(model.hardware))
                {
                    response
                        .response
                        .on_disabled_hover_text(model_hardware_hint(
                            language,
                            model.hardware,
                            availability,
                        ));
                }
            }
        });
        if provider
            .choices
            .iter()
            .find(|choice| choice.name == provider.selected)
            .is_some_and(|choice| {
                choice
                    .model_assets
                    .iter()
                    .filter_map(|key| ModelAssetId::from_config_key(key))
                    .any(|id| !availability.supports(xrtranslate_assets::manifest_for(id).hardware))
            })
        {
            local_model_warning_icon(ui, language, availability);
        }
    });
    selected_provider
}

#[cfg(not(target_os = "android"))]
fn render_onboarding_ocr(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let language = app.ui_language;
    let project_root = app.project_root();
    let provider = app.service_config.onboarding_provider_state("ocr");
    let selected = app.service_config.ocr_model_asset_id();
    let mut next = selected;
    let mut delete_model = None;
    let color = Color32::from_rgb(155, 125, 239);
    let card = onboarding_surface(ui, color).show(ui, |ui| {
        ui.set_width(ui.available_width());
        onboarding_feature(
            ui,
            "Screen text recognition",
            "Translate text on your screen.",
            color,
            egui::include_image!(
                "../../../../crates/xrtranslate-client-core/resources/icons/eye.svg"
            ),
            language,
        );
        ui.add_space(10.0);
        let Some(provider) = provider else { return };
        let availability = app.runtime_installer.local_model_availability();
        let skip = i18n::tr(language, "Skip");
        let label = selected.map_or(skip, |id| xrtranslate_assets::manifest_for(id).label);
        components::combobox_ui(ui, ("ocr", "model"), label, |ui| {
            if components::selectable_label(ui, selected.is_none(), skip).clicked() {
                next = None;
            }
            for model in xrtranslate_assets::manifests_for_capability(ModelCapability::Ocr) {
                if !provider
                    .choices
                    .iter()
                    .any(|choice| choice.name == model.provider)
                {
                    continue;
                }
                let installed = model_asset_is_present(&project_root, model.id).unwrap_or(false);
                let status = if installed {
                    i18n::tr(language, "Installed").to_owned()
                } else {
                    components::format_file_size(model.download_bytes())
                };
                let label = format!("{} · {status}", model.label);
                ui.add_enabled_ui(availability.supports(model.hardware), |ui| {
                    if components::selectable_label(ui, selected == Some(model.id), label).clicked()
                    {
                        next = Some(model.id);
                    }
                })
                .response
                .on_disabled_hover_text(model_hardware_hint(
                    language,
                    model.hardware,
                    &availability,
                ));
            }
        });
        if let Some(id) = selected {
            let model = xrtranslate_assets::manifest_for(id);
            let installed = model_asset_is_present(&project_root, id).unwrap_or(false);
            ui.horizontal_wrapped(|ui| {
                let size = components::format_file_size(model.download_bytes());
                let status = if installed {
                    format!("{} · {size}", i18n::tr(language, "Installed"))
                } else {
                    size
                };
                ui.weak(status);
                if !availability.supports(model.hardware) {
                    local_model_warning_icon(ui, language, &availability);
                }
                if installed && components::resource_delete_button(ui, id, language).clicked() {
                    delete_model = Some(id);
                }
            });
        }
    });
    #[cfg(any(windows, target_os = "linux"))]
    if std::mem::take(&mut app.screen_text.focus_onboarding_ocr) {
        card.response.scroll_to_me(Some(Align::Center));
    }
    if let Some(asset) = delete_model {
        app.request_model_resource_deletion(asset);
    }
    if next != selected {
        if let Some(id) = next {
            select_imported_model(app, id);
        } else {
            app.service_config.select_onboarding_provider("ocr", "none");
            let result = app.service_config.save_onboarding_configuration();
            handle_onboarding_save(app, result);
        }
    }
}

pub(crate) fn select_imported_model(app: &mut crate::XRTranslateApp, id: ModelAssetId) {
    let manifest = xrtranslate_assets::manifest_for(id);
    let category = match manifest.capability {
        ModelCapability::Asr => "asr",
        ModelCapability::Translation => "translation",
        ModelCapability::Tts => "tts",
        ModelCapability::Ocr => "ocr",
        _ => return,
    };
    app.service_config
        .select_onboarding_provider(category, manifest.provider);
    let save_with_provider =
        manifest.capability.allows_multiple_assets() || manifest.capability == ModelCapability::Ocr;
    if save_with_provider {
        app.service_config.set_onboarding_model_enabled(
            category,
            manifest.provider,
            id.as_str(),
            true,
        );
    }
    let result = app.service_config.save_onboarding_configuration();
    let saved = result.is_ok();
    handle_onboarding_save(app, result);
    if !saved {
        return;
    }
    if !save_with_provider
        && let Err(error) = set_model_asset(&app.project_root(), manifest.capability, id)
            .and_then(|()| app.service_config.reload())
    {
        app.last_error = Some(error);
        return;
    }
    app.model_defaults_initialized = true;
    app.save_settings();
}

fn handle_onboarding_save(
    app: &mut crate::XRTranslateApp,
    result: Result<crate::service_config::OnboardingSaveOutcome, String>,
) {
    use crate::service_config::OnboardingSaveOutcome;

    match result {
        Ok(OnboardingSaveOutcome::Saved { resolved_error }) => {
            app.stop_agent("Model configuration changed");
            app.backend_manager.invalidate_runtime();
            app.model_task_manager.invalidate_discovery();
            if resolved_error.as_ref() == app.last_error.as_ref() {
                app.last_error = None;
            }
        }
        Ok(OnboardingSaveOutcome::IncompleteRemoteProvider) => {}
        Err(error) => app.last_error = Some(error),
    }
}

fn provider_choice_resource(
    choice: &crate::service_config::OnboardingProviderChoice,
    project_root: &std::path::Path,
    language: i18n::UiLanguage,
) -> (String, Option<xrtranslate_assets::ModelAssetId>, bool) {
    if choice.name == "none" {
        return (i18n::tr(language, "Skip").to_owned(), None, false);
    }
    let asset_id = choice
        .model_asset
        .as_deref()
        .and_then(xrtranslate_assets::ModelAssetId::from_config_key);
    let base = asset_id.map_or_else(
        || choice.name.clone(),
        |asset_id| xrtranslate_assets::manifest_for(asset_id).label.to_owned(),
    );
    let present = asset_id
        .is_some_and(|asset_id| model_asset_is_present(project_root, asset_id).unwrap_or(false));
    let label = if present {
        format!("{base} · {}", i18n::tr(language, "Installed"))
    } else {
        base
    };
    (label, asset_id, present)
}

// ---------------------------------------------------------------------------
// Step 4: Centralized Download (Dynamic model cards & runtime acceleration)
// ---------------------------------------------------------------------------

struct DownloadItem {
    id: crate::model_install::ResourceId,
    category_title: String,
    detail: String,
    download_bytes: u64,
    installed_bytes: u64,
    installed: bool,
    selected: bool,
    hardware_available: bool,
    stroke_color: Color32,
}

fn render_onboarding_download(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let language = app.ui_language;
    let project_root = app.project_root();
    ui.heading(i18n::tr(language, "Download required resources"));
    ui.add_space(16.0);

    if app.model_task_manager.needs_discovery()
        && let Err(error) = app
            .model_task_manager
            .discover_existing(project_root.clone())
    {
        app.last_error = Some(error);
    }

    let requirements = app.runtime_requirements();
    let model_assets = app.service_config.selected_model_asset_ids();
    if !app.runtime_installer.is_busy()
        && !app
            .runtime_installer
            .plan_matches(requirements, &model_assets)
        && let Err(error) = app
            .runtime_installer
            .prepare_for(project_root.clone(), requirements)
    {
        app.last_error = Some(error);
    }

    let busy = app.model_task_manager.is_busy();
    let mut installs = Vec::new();
    let mut pauses = Vec::new();
    let mut delete_model = None;

    let configured = configured_model_packages(&project_root);
    let configuration_loaded = configured.is_ok();
    let mut packages = match configured {
        Ok(packages) => packages,
        Err(error) => {
            app.last_error = Some(error);
            Vec::new()
        }
    };
    let selected_package_count = packages.len();
    if let Ok(catalog) = catalog_model_packages(&project_root) {
        for package in catalog {
            if packages.iter().any(|active| active.id == package.id) {
                continue;
            }
            let resource_id: crate::model_install::ResourceId = package.id.into();
            let active_or_tracked = matches!(
                app.model_task_manager.state(),
                NativeModelTaskState::Installing { asset_id, .. } if *asset_id == resource_id
            ) || app.model_task_manager.is_model_queued(package.id)
                || app.model_task_manager.is_model_paused(package.id)
                || app
                    .model_task_manager
                    .model_download_progress(package.id)
                    .is_some();
            if active_or_tracked
                || app.model_task_manager.is_model_ready(package.id)
                || model_asset_is_present(&project_root, package.id).unwrap_or(false)
            {
                packages.push(package);
            }
        }
    }

    let local_availability = app.runtime_installer.local_model_availability();
    let mut download_items = packages
        .iter()
        .enumerate()
        .map(|(index, package)| {
            let installed = app.model_task_manager.is_model_ready(package.id)
                || model_asset_is_present(&project_root, package.id).unwrap_or(false);
            let (category_title, stroke_color) = match package.capability {
                ModelCapability::Asr => {
                    ("Speech Recognition Model", Color32::from_rgb(59, 130, 246))
                }
                ModelCapability::Translation => {
                    ("Translation Model", Color32::from_rgb(16, 185, 129))
                }
                ModelCapability::Tts => {
                    ("Voice Cloning & TTS Model", Color32::from_rgb(244, 63, 94))
                }
                ModelCapability::Ocr => ("OCR Model", Color32::from_rgb(139, 92, 246)),
                ModelCapability::SourceSeparation => {
                    ("Vocal Separation Model", Color32::from_rgb(16, 185, 129))
                }
                ModelCapability::NoiseSuppression => {
                    ("Speech Denoising Model", Color32::from_rgb(59, 130, 246))
                }
            };
            DownloadItem {
                id: package.id.into(),
                category_title: i18n::tr(language, category_title).into(),
                detail: format!(
                    "{} · {}",
                    package.label,
                    i18n::tr(language, package.level.as_str())
                ),
                download_bytes: package.download_bytes,
                installed_bytes: package.installed_bytes,
                installed,
                selected: index < selected_package_count,
                hardware_available: local_availability.supports(package.hardware),
                stroke_color,
            }
        })
        .collect::<Vec<_>>();

    let mut selected_plugin_items = Vec::new();
    for model in app.plugin_host.model_resources(language) {
        let installed = app.model_task_manager.is_model_ready(&model.id);
        let is_active = matches!(
            app.model_task_manager.state(),
            NativeModelTaskState::Installing { asset_id, .. } if *asset_id == model.id
        );
        if model.selected
            || installed
            || is_active
            || app.model_task_manager.is_model_queued(&model.id)
            || app.model_task_manager.is_model_paused(&model.id)
            || app
                .model_task_manager
                .model_download_progress(&model.id)
                .is_some()
        {
            let item = DownloadItem {
                id: model.id,
                category_title: model.title,
                detail: model.label,
                download_bytes: model.resource.package.download_bytes(),
                installed_bytes: model
                    .resource
                    .package
                    .files
                    .iter()
                    .map(|file| file.bytes)
                    .sum(),
                installed,
                selected: model.selected,
                hardware_available: true,
                stroke_color: Color32::from_rgb(139, 92, 246),
            };
            if model.selected {
                selected_plugin_items.push(item);
            } else {
                download_items.push(item);
            }
        }
    }
    download_items.splice(
        selected_package_count..selected_package_count,
        selected_plugin_items,
    );

    if !download_items.is_empty() {
        let missing = download_items
            .iter()
            .filter(|item| item.selected && !item.installed && item.hardware_available)
            .collect::<Vec<_>>();
        let missing_installed_bytes = missing.iter().map(|item| item.installed_bytes).sum::<u64>();
        let active_downloads = download_items
            .iter()
            .filter(|item| {
                !item.installed
                    && !app.model_task_manager.is_model_paused(&item.id)
                    && !app.model_task_manager.is_importing_resource(&item.id)
                    && (app.model_task_manager.is_model_queued(&item.id)
                        || matches!(app.model_task_manager.state(),
                            NativeModelTaskState::Installing { asset_id, .. } if *asset_id == item.id))
            })
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        download_controls(ui, |ui| {
            ui.label(
                RichText::new(i18n::tr(language, "Model Packages"))
                    .size(15.0)
                    .color(theme::text_strong())
                    .strong(),
            );
            if !missing.is_empty() || !active_downloads.is_empty() {
                let batch_items: Vec<&DownloadItem> = if !active_downloads.is_empty() {
                    download_items
                        .iter()
                        .filter(|item| active_downloads.contains(&item.id))
                        .collect()
                } else {
                    missing.clone()
                };
                let batch_download_bytes = batch_items
                    .iter()
                    .map(|item| item.download_bytes)
                    .sum::<u64>();
                let action = if !active_downloads.is_empty() {
                    "Pause"
                } else if missing
                    .iter()
                    .any(|item| app.model_task_manager.is_model_paused(&item.id))
                {
                    "Resume"
                } else {
                    "Download"
                };
                let label = format!(
                    "{} ({}) · {}",
                    i18n::tr(language, action),
                    batch_items.len(),
                    components::format_file_size(batch_download_bytes),
                );
                let downloaded = batch_items
                    .iter()
                    .filter(|item| !app.model_task_manager.is_importing_resource(&item.id))
                    .filter_map(|item| {
                        app.model_task_manager
                            .model_download_progress(&item.id)
                            .map(|(bytes, _)| bytes)
                    })
                    .sum::<u64>();
                let progress = (batch_download_bytes > 0
                    && (!active_downloads.is_empty() || downloaded > 0))
                    .then(|| downloaded as f32 / batch_download_bytes as f32);
                let clicked = ui
                    .scope(|ui| {
                        ui.set_max_width(220.0);
                        components::download_progress_button(
                            ui,
                            &label,
                            false,
                            !app.runtime_installer.is_busy()
                                && !batch_items.iter().any(|item| {
                                    app.model_task_manager.is_importing_resource(&item.id)
                                }),
                            progress,
                        )
                        .clicked()
                    })
                    .inner;
                if clicked {
                    if active_downloads.is_empty() {
                        installs.extend(missing.iter().map(|item| item.id.clone()));
                    } else {
                        pauses.extend(active_downloads);
                    }
                }
            }
            let previous_source = app.model_task_manager.use_mirror();
            let mut use_mirror = previous_source;
            components::download_mirror_toggle(ui, language, &mut use_mirror);
            if use_mirror != previous_source
                && let Err(error) = app
                    .model_task_manager
                    .switch_download_source(project_root.clone(), use_mirror)
            {
                app.last_error = Some(error);
            }
        });
        if !missing.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    i18n::tr(language, "Installed size"),
                    components::format_file_size(missing_installed_bytes)
                ))
                .size(12.0)
                .color(theme::text_weak()),
            );
        }
        ui.add_space(8.0);

        for item in &download_items {
            let batch = app.model_task_manager.batch_snapshot();
            let is_active = matches!(app.model_task_manager.state(),
                NativeModelTaskState::Installing { asset_id, .. } if *asset_id == item.id);
            let importing = app.model_task_manager.is_importing_resource(&item.id);
            let queued_position = batch.as_ref().and_then(|batch| {
                batch
                    .queued_packages
                    .iter()
                    .position(|id| *id == item.id)
                    .map(|position| position + 1)
            });
            let failed = batch
                .as_ref()
                .and_then(|batch| batch.failed_asset_id.as_ref())
                == Some(&item.id);
            let paused = app.model_task_manager.is_model_paused(&item.id);
            let action = if item.installed {
                "Installed"
            } else if importing {
                "Importing"
            } else if paused {
                "Resume"
            } else if is_active {
                "Downloading"
            } else if queued_position.is_some() {
                "Queued"
            } else if failed {
                "Retry"
            } else {
                "Download"
            };
            let (clicked, delete_clicked) = render_download_card(
                ui,
                language,
                item,
                action,
                !item.installed && item.hardware_available && !app.runtime_installer.is_busy(),
                !busy,
                if paused { None } else { queued_position },
                app.model_task_manager.model_download_progress(&item.id),
            );
            if clicked {
                if !paused && (is_active || queued_position.is_some()) {
                    pauses.push(item.id.clone());
                } else {
                    installs.push(item.id.clone());
                }
            }
            if delete_clicked {
                delete_model = Some((item.id.clone(), item.detail.clone()));
            }
            ui.add_space(8.0);
        }
    }

    for asset_id in pauses {
        if let Err(error) = app.model_task_manager.pause(asset_id) {
            app.last_error = Some(error);
        }
    }
    if !installs.is_empty()
        && let Err(error) = app
            .model_task_manager
            .enqueue_many(project_root.clone(), installs)
    {
        app.last_error = Some(error);
    }
    if let Some((id, label)) = delete_model {
        app.request_resource_deletion(id, &label);
    }

    let requires_runtime = requirements.llama_cpp || requirements.onnx_cuda || requirements.onnx_cpu;
    if requires_runtime {
        ui.add_space(16.0);
        render_runtime_installation_section(app, ui, language, &project_root);
    } else if configuration_loaded
        && download_items.is_empty()
        && !requirements.missing_api_key
        && !app.service_config.missing_account_connections()
    {
        onboarding_surface(ui, Color32::from_rgb(16, 185, 129)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Image::new(egui::include_image!("../../../../crates/xrtranslate-client-core/resources/icons/check.svg"))
                    .fit_to_exact_size(egui::vec2(24.0, 24.0)));
                ui.label(i18n::tr(language, "Your selected online providers are ready. No local model packages are required."));
            });
        });
    }
}

fn download_controls(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    let layout = if width < 680.0 {
        Layout::top_down(Align::Min)
    } else {
        Layout::left_to_right(Align::Center).with_main_wrap(true)
    };
    ui.allocate_ui_with_layout(egui::vec2(width, 0.0), layout, contents);
}

fn render_download_card(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    item: &DownloadItem,
    action: &'static str,
    enabled: bool,
    delete_enabled: bool,
    queued_position: Option<usize>,
    progress: Option<(u64, u64)>,
) -> (bool, bool) {
    let mut clicked = false;
    let mut delete_clicked = false;
    let importing = action == "Importing";
    onboarding_surface(ui, item.stroke_color)
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let compact = ui.available_width() < 680.0;
            let layout = if compact {
                Layout::top_down(Align::Min)
            } else {
                Layout::left_to_right(Align::Min)
            };
            // `with_layout` inherits the scroll area's remaining height. A centered
            // horizontal layout then pushes the first card's contents down into
            // that space. Start with no requested height and grow with the content.
            let row_size = egui::vec2(ui.available_width(), 0.0);
            ui.allocate_ui_with_layout(row_size, layout, |ui| {
                let details_width = if compact {
                    ui.available_width()
                } else {
                    ui.available_width() - 236.0 - ui.spacing().item_spacing.x
                };
                ui.allocate_ui_with_layout(
                    egui::vec2(details_width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        // Allocation alone only caps this column's width; reserve
                        // it so short descriptions keep actions in their own column.
                        ui.set_width(details_width);
                        ui.label(
                            RichText::new(&item.category_title)
                                .size(14.5)
                                .color(theme::text_strong())
                                .strong(),
                        );
                        ui.label(
                            RichText::new(&item.detail)
                                .size(13.0)
                                .color(theme::text_weak()),
                        )
                        .on_hover_text(format!(
                            "{}: {}",
                            i18n::tr(language, "Installed size"),
                            components::format_file_size(item.installed_bytes),
                        ));
                    },
                );
                ui.horizontal(|ui| {
                    if item.installed {
                        if ui
                            .add_enabled_ui(delete_enabled, |ui| {
                                components::resource_delete_button(ui, &item.id, language)
                            })
                            .inner
                            .clicked()
                        {
                            delete_clicked = true;
                        }
                        Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 20))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(14, 5))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(i18n::tr(language, "Installed"))
                                            .color(Color32::from_rgb(5, 150, 105))
                                            .size(12.5)
                                            .strong(),
                                    )
                                    .truncate(),
                                );
                            });
                    } else {
                        let action_label = queued_position.map_or_else(
                            || {
                                if importing {
                                    return format!(
                                        "{} · {:.0}%",
                                        i18n::tr(language, action),
                                        progress
                                            .filter(|(_, total)| *total > 0)
                                            .map_or(0.0, |(done, total)| done as f64 * 100.0
                                                / total as f64)
                                    );
                                }
                                format!(
                                    "{} · {}",
                                    i18n::tr(language, action),
                                    components::format_file_size(item.download_bytes),
                                )
                            },
                            |position| format!("{} #{}", i18n::tr(language, action), position),
                        );
                        let response = ui
                            .push_id(("download_card", &item.id), |ui| {
                                ui.set_max_width(200.0);
                                components::download_progress_button(
                                    ui,
                                    &action_label,
                                    false,
                                    enabled && !importing,
                                    progress
                                        .filter(|(_, total)| *total > 0)
                                        .map(|(bytes, total)| bytes as f32 / total as f32),
                                )
                            })
                            .inner;
                        let response = if matches!(action, "Downloading" | "Queued") {
                            response.on_hover_text(i18n::tr(language, "Pause"))
                        } else {
                            response
                        };
                        if response.clicked() {
                            clicked = true;
                        }
                    }
                });
            });
        });
    (clicked, delete_clicked)
}

fn render_runtime_installation_section(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    project_root: &std::path::Path,
) {
    use crate::runtime_install::RuntimeInstallState;

    let state = app.runtime_installer.state().clone();
    let paused = app.runtime_installer.is_paused();
    let downloading = matches!(state, RuntimeInstallState::Downloading { .. }) && !paused;
    let runtime_busy = app.runtime_installer.is_busy();
    let download_progress = app.runtime_installer.download_progress();
    let download_size = app.runtime_installer.download_size_bytes();
    let planned_downloads = app.runtime_installer.planned_downloads().to_vec();
    let backend_name = app
        .runtime_installer
        .backend_label()
        .unwrap_or("CPU")
        .to_owned();
    let cuda_version = app.runtime_installer.cuda_version_label();
    let backend = cuda_version.map_or(backend_name.clone(), |version| {
        format!("{backend_name} {version}")
    });

    let managed_runtime_present = app
        .runtime_installer
        .managed_resources_are_present(project_root);
    let is_updating_runtime = app.runtime_installer.is_updating_existing_runtime();

    onboarding_surface(ui, Color32::from_rgb(16, 185, 129)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let ready = app.runtime_installer.plan_is_ready() && !runtime_busy && !paused;
        ui.label(
            RichText::new(i18n::tr(language, "Runtime"))
                .size(14.5)
                .color(Color32::from_rgb(4, 120, 87))
                .strong(),
        );
        if is_updating_runtime && !ready {
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(i18n::tr(
                        language,
                        "An updated runtime is required for the selected models. Old files will be cleaned up automatically.",
                    ))
                    .size(12.0)
                    .color(theme::text_weak()),
                )
                .wrap(),
            );
        }
        ui.add_space(8.0);
        let mut use_mirror = app.runtime_installer.use_mirror();
        let previous_source = use_mirror;
        let mut delete_runtime = false;
        download_controls(ui, |ui| {
            if ready {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 20))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 5))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                i18n::tr(language, "Installed"),
                                backend
                            ))
                            .color(Color32::from_rgb(5, 150, 105))
                            .size(12.5)
                            .strong(),
                        );
                    });
            } else {
                let button_text = match (&state, download_size) {
                    _ if paused => i18n::tr(language, "Resume").to_owned(),
                    (RuntimeInstallState::Downloading { .. }, _) => i18n::tr(
                        language,
                        if is_updating_runtime {
                            "Updating"
                        } else {
                            "Downloading"
                        },
                    )
                    .to_owned(),
                    (RuntimeInstallState::Extracting, _) => {
                        i18n::tr(language, "Preparing…").to_owned()
                    }
                    (_, None) => i18n::tr(language, "Preparing download…").to_owned(),
                    (_, Some(0)) => i18n::tr(language, "Configure runtime").to_owned(),
                    (_, Some(bytes)) => format!(
                        "{} · {}",
                        i18n::tr(
                            language,
                            if is_updating_runtime {
                                "Update"
                            } else {
                                "Download"
                            }
                        ),
                        components::format_file_size(bytes)
                    ),
                };
                let response = ui
                    .scope(|ui| {
                        ui.set_max_width(200.0);
                        components::download_progress_button(
                            ui,
                            &button_text,
                            false,
                            downloading
                                || (download_size.is_some()
                                    && !runtime_busy
                                    && !app.model_task_manager.is_busy()),
                            download_progress
                                .filter(|(_, total)| *total > 0)
                                .map(|(bytes, total)| bytes as f32 / total as f32),
                        )
                    })
                    .inner;
                let response =
                    if downloading && let RuntimeInstallState::Downloading { asset, .. } = &state {
                        response.on_hover_text(format!("{}\n{asset}", i18n::tr(language, "Pause")))
                    } else if app.model_task_manager.is_busy() {
                        response.on_disabled_hover_text(i18n::tr(
                            language,
                            "Wait for or pause the active model download first.",
                        ))
                    } else {
                        response
                    };
                if response.clicked() {
                    let result = if downloading {
                        app.runtime_installer.pause()
                    } else {
                        app.backend_manager.invalidate_runtime();
                        app.runtime_installer
                            .install_recommended(project_root.to_path_buf())
                    };
                    if let Err(error) = result {
                        app.last_error = Some(error);
                    }
                }
            }
            if managed_runtime_present
                && ui
                    .add_enabled_ui(!runtime_busy && !app.model_task_manager.is_busy(), |ui| {
                        components::resource_delete_button(ui, "managed_runtime", language)
                    })
                    .inner
                    .clicked()
            {
                delete_runtime = true;
            }
            components::download_mirror_toggle(ui, language, &mut use_mirror);
            if matches!(
                state,
                RuntimeInstallState::Detecting | RuntimeInstallState::Extracting
            ) {
                ui.spinner();
            }
        });
        if use_mirror != previous_source
            && let Err(error) = app
                .runtime_installer
                .switch_download_source(project_root.to_path_buf(), use_mirror)
        {
            app.last_error = Some(error);
        }
        if delete_runtime {
            app.request_runtime_resource_deletion();
        }

        if !planned_downloads.is_empty() {
            ui.add_space(8.0);
            ui.collapsing(i18n::tr(language, "Details"), |ui| {
                render_runtime_download_plan(ui, &planned_downloads);
            });
        }

        components::render_runtime_fallback_notice(ui, language, &app.runtime_installer);

        if let RuntimeInstallState::Failed(error) = &state {
            ui.add_space(6.0);
            components::error_notice(ui, language, error);
        }
    });
}

fn render_runtime_download_plan(
    ui: &mut egui::Ui,
    downloads: &[crate::runtime_install::RuntimeDownload],
) {
    for download in downloads {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&download.label).size(12.0))
                .on_hover_text(&download.archive_name);
            ui.label(
                RichText::new(components::format_file_size(download.bytes))
                    .size(11.5)
                    .color(theme::text_weak()),
            );
        });
    }
}

fn render_model_task_state(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    state: &NativeModelTaskState,
) {
    if let NativeModelTaskState::Failed(error) = state {
        ui.add_space(6.0);
        components::error_notice(ui, language, i18n::tr_dynamic(language, error).as_ref());
    }
}
