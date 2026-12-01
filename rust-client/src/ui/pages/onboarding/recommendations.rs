//! Spoken-language selection and language-aware model ranking for onboarding.

use std::path::Path;

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use xrtranslate_assets::{ModelAssetId, ModelCapability, ModelLevel, manifest_for};
use xrtranslate_engine::language::{LANGUAGES, LanguageSet, SupportedLanguage};

use crate::{
    i18n::{self, UiLanguage},
    language_label,
    model_install::{NativeModelPackage, model_asset_is_present},
    runtime_install::LocalModelAvailability,
    ui::{components, theme},
};

const GIB: u64 = 1024 * 1024 * 1024;

pub(super) const COMMON_SPOKEN_LANGUAGES: &[&str] = &[
    "en", "ja", "zh", "yue", "ko", "ru", "es", "fr", "de", "pt", "ar", "th", "vi", "id",
];

pub(super) fn default_target_language(ui_language: UiLanguage) -> &'static str {
    match ui_language {
        UiLanguage::Chinese => "zh",
        UiLanguage::English => "en",
        UiLanguage::Japanese => "ja",
        UiLanguage::Korean => "ko",
        UiLanguage::Russian => "ru",
    }
}

pub(super) fn effective_target_language(app: &crate::XRTranslateApp) -> String {
    app.onboarding_target_lang
        .as_deref()
        .filter(|code| SupportedLanguage::parse(code).is_some())
        .unwrap_or_else(|| default_target_language(app.ui_language))
        .to_owned()
}

fn extra_spoken_languages() -> Vec<&'static str> {
    let mut supported_by_models = Vec::new();
    for capability in [ModelCapability::Asr, ModelCapability::Translation] {
        for manifest in xrtranslate_assets::manifests_for_capability(capability) {
            for &code in manifest.languages {
                if let Some(lang) = SupportedLanguage::parse(code) {
                    let canonical = lang.code();
                    if !COMMON_SPOKEN_LANGUAGES.contains(&canonical)
                        && !supported_by_models.contains(&canonical)
                    {
                        supported_by_models.push(canonical);
                    }
                }
            }
        }
    }
    LANGUAGES
        .iter()
        .map(|lang| lang.code())
        .filter(|code| supported_by_models.contains(code) && *code != "tl")
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum MemoryFit {
    /// Total estimated memory exceeds total device capacity.
    Exceeds = 0,
    /// Fits within total capacity, but leaves limited headroom for games or VR.
    Tight = 1,
    /// Leaves comfortable headroom for games or VR alongside XRTranslate.
    Comfortable = 2,
}

/// Reserves memory headroom for concurrent games, VR runtimes, and desktop compositors
/// so onboarding recommendations avoid starving VRAM on 8–16 GiB GPUs.
pub(crate) fn reserved_game_headroom_bytes(capacity: u64, is_cpu: bool) -> u64 {
    if capacity == 0 {
        return 0;
    }
    if is_cpu {
        return (capacity / 2).min(8 * GIB);
    }
    if capacity >= 10 * GIB {
        // Reserve ~50% of GPU VRAM (capped at 10 GiB):
        // - 12 GiB GPU -> ~6 GiB reserved for games
        // - 16 GiB GPU -> ~8 GiB reserved for games
        // - 20+ GiB GPU -> 10 GiB reserved for games (allows 7B/8B + ASR comfortably)
        (capacity / 2).min(10 * GIB)
    } else {
        // 6–8 GiB GPUs: reserve ~28% (~2.2 GiB on 8 GiB) so standard 1.8B–2B models
        // remain comfortable while heavy 4–6+ GiB models are demoted as tight/exceeding.
        capacity.saturating_mul(28) / 100
    }
}

pub(crate) fn evaluate_memory_fit(capacity: u64, projected_used: u64, is_cpu: bool) -> MemoryFit {
    if capacity == 0 {
        return MemoryFit::Comfortable;
    }
    if projected_used > capacity {
        return MemoryFit::Exceeds;
    }
    let comfortable_budget = capacity.saturating_sub(reserved_game_headroom_bytes(capacity, is_cpu));
    if projected_used <= comfortable_budget {
        MemoryFit::Comfortable
    } else {
        MemoryFit::Tight
    }
}

#[derive(Clone, Debug)]
pub(super) struct RankedModel {
    pub package: NativeModelPackage,
    pub hardware_supported: bool,
    pub memory_fit: MemoryFit,
    pub composite_score: Option<u8>,
    pub covered_languages: Vec<(SupportedLanguage, Option<u8>)>,
    pub missing_languages: Vec<SupportedLanguage>,
    pub recommended: bool,
}

impl RankedModel {
    pub fn full_coverage(&self) -> bool {
        self.missing_languages.is_empty()
    }
}

pub(super) fn rank_local_models(
    packages: &[NativeModelPackage],
    capability: ModelCapability,
    spoken_codes: &[String],
    target_code: &str,
    availability: &LocalModelAvailability,
    other_selected_vram_bytes: u64,
) -> Vec<RankedModel> {
    let mut required_languages: Vec<SupportedLanguage> = Vec::new();
    for code in spoken_codes {
        if let Some(lang) = SupportedLanguage::parse(code)
            && !required_languages.contains(&lang)
        {
            required_languages.push(lang);
        }
    }
    if capability == ModelCapability::Translation
        && !required_languages.is_empty()
        && let Some(target_lang) = SupportedLanguage::parse(target_code)
        && !required_languages.contains(&target_lang)
    {
        required_languages.push(target_lang);
    }

    let capacity = availability.available_memory_bytes().unwrap_or(0);
    let is_cpu = availability.is_cpu();
    let high_memory_host = !is_cpu && capacity >= 20 * GIB;

    struct ScoredEntry {
        item: RankedModel,
        avg_score_bp: u32,
        composite_score_bp: u32,
        tier_rank: u8,
        tier_default: bool,
        language_count: usize,
    }

    let mut entries: Vec<ScoredEntry> = packages
        .iter()
        .map(|package| {
            let manifest = manifest_for(package.id);
            let hardware_supported = availability.supports(package.hardware);
            let projected_used =
                other_selected_vram_bytes.saturating_add(manifest.estimated_vram_bytes);
            let memory_fit = if manifest.estimated_vram_bytes == 0 {
                MemoryFit::Comfortable
            } else {
                evaluate_memory_fit(capacity, projected_used, is_cpu)
            };
            let supported_set =
                LanguageSet::from_codes(manifest.languages, capability == ModelCapability::Asr);

            let mut covered_languages = Vec::new();
            let mut missing_languages = Vec::new();
            for &lang in &required_languages {
                if supported_set.contains(lang) {
                    let score = match capability {
                        ModelCapability::Asr => manifest
                            .asr_language_score(lang)
                            .map(|s| (f32::from(s) * 100.0).round() as u8),
                        ModelCapability::Translation => manifest
                            .translation_language_score(lang)
                            .map(|s| s.as_percent()),
                        _ => None,
                    };
                    covered_languages.push((lang, score));
                } else {
                    missing_languages.push(lang);
                }
            }

            let composite_score = (capability == ModelCapability::Translation)
                .then(|| manifest.translation_score().map(|s| s.as_percent()))
                .flatten();
            let composite_score_bp = composite_score.map_or(0, |v| u32::from(v) * 100);

            let scored_values: Vec<u32> = covered_languages
                .iter()
                .filter_map(|(_, s)| s.map(|v| u32::from(v) * 100))
                .collect();
            let avg_score_bp = if !scored_values.is_empty() {
                scored_values.iter().sum::<u32>() / scored_values.len() as u32
            } else {
                composite_score_bp
            };

            let ample_headroom = high_memory_host && memory_fit == MemoryFit::Comfortable;
            let tier_rank = match (ample_headroom, package.level) {
                (true, ModelLevel::Big | ModelLevel::Ultra) => 3,
                (true, ModelLevel::Normal) => 2,
                (true, ModelLevel::Small) => 1,
                (false, ModelLevel::Normal) => 3,
                (false, ModelLevel::Small) => 2,
                (false, ModelLevel::Big | ModelLevel::Ultra) => 1,
            };

            ScoredEntry {
                item: RankedModel {
                    package: package.clone(),
                    hardware_supported,
                    memory_fit,
                    composite_score,
                    covered_languages,
                    missing_languages,
                    recommended: false,
                },
                avg_score_bp,
                composite_score_bp,
                tier_rank,
                tier_default: manifest.tier_default,
                language_count: manifest.languages.len(),
            }
        })
        .collect();

    entries.sort_by(|a, b| {
        let a_full = required_languages.is_empty() || a.item.full_coverage();
        let b_full = required_languages.is_empty() || b.item.full_coverage();
        b.item
            .hardware_supported
            .cmp(&a.item.hardware_supported)
            .then_with(|| b_full.cmp(&a_full))
            .then_with(|| {
                b.item
                    .covered_languages
                    .len()
                    .cmp(&a.item.covered_languages.len())
            })
            .then_with(|| b.item.memory_fit.cmp(&a.item.memory_fit))
            .then_with(|| b.avg_score_bp.cmp(&a.avg_score_bp))
            .then_with(|| b.composite_score_bp.cmp(&a.composite_score_bp))
            .then_with(|| b.tier_rank.cmp(&a.tier_rank))
            .then_with(|| b.tier_default.cmp(&a.tier_default))
            .then_with(|| b.language_count.cmp(&a.language_count))
    });

    let mut ranked: Vec<RankedModel> = entries.into_iter().map(|entry| entry.item).collect();
    if let Some(first) = ranked.first_mut()
        && first.hardware_supported
        && (required_languages.is_empty() || !first.covered_languages.is_empty())
    {
        first.recommended = true;
    }
    ranked
}

// ---------------------------------------------------------------------------
// Step 1: Select Spoken Languages You Want to Understand
// ---------------------------------------------------------------------------

pub(super) fn render_onboarding_languages(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let language = app.ui_language;
    ui.heading(i18n::tr(language, "What languages do you want to understand?"));
    ui.add_space(4.0);
    ui.label(
        RichText::new(i18n::tr(
            language,
            "Select one or more spoken languages. Models will be ranked by recognition accuracy and language support.",
        ))
        .size(12.5)
        .color(theme::text_weak()),
    );
    ui.add_space(14.0);

    let mut changed = false;
    let current_target = effective_target_language(app);
    let mut next_target = current_target.clone();
    let border_id = ui.make_persistent_id("onboarding_languages_border");

    crate::ui::organic_border::show(
        ui,
        border_id,
        Frame::new()
            .fill(theme::surface_control())
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(18)),
        16.0,
        Color32::from_rgb(59, 130, 246),
        |ui| {
            ui.set_width(ui.available_width());
            let wide_header = ui.available_width() >= 480.0;
            if wide_header {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::tr(language, "Common spoken languages"))
                            .size(14.0)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    if app.onboarding_languages.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "· {}",
                                i18n::tr(language, "All languages balanced")
                            ))
                            .size(12.0)
                            .color(theme::text_weak()),
                        );
                    } else {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .link(
                                    RichText::new(i18n::tr(language, "Clear selection")).size(12.0),
                                )
                                .clicked()
                            {
                                app.onboarding_languages.clear();
                                changed = true;
                            }
                        });
                    }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(i18n::tr(language, "Common spoken languages"))
                            .size(14.0)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    if app.onboarding_languages.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "· {}",
                                i18n::tr(language, "All languages balanced")
                            ))
                            .size(12.0)
                            .color(theme::text_weak()),
                        );
                    } else if ui
                        .link(RichText::new(i18n::tr(language, "Clear selection")).size(12.0))
                        .clicked()
                    {
                        app.onboarding_languages.clear();
                        changed = true;
                    }
                });
            }
            ui.add_space(10.0);

            changed |= render_language_chip_grid(
                ui,
                language,
                "common_langs",
                &mut app.onboarding_languages,
                COMMON_SPOKEN_LANGUAGES,
            );

            let extras = extra_spoken_languages();
            if !extras.is_empty() {
                ui.add_space(10.0);
                let any_extra_selected = extras
                    .iter()
                    .any(|code| app.onboarding_languages.iter().any(|c| c == code));
                components::CollapsingHeader::new(
                    RichText::new(format!(
                        "{} ({})",
                        i18n::tr(language, "More languages"),
                        extras.len()
                    ))
                    .size(12.5)
                    .color(theme::text_normal()),
                )
                .id_salt("onboarding_more_languages")
                .default_open(any_extra_selected)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    changed |= render_language_chip_grid(
                        ui,
                        language,
                        "extra_langs",
                        &mut app.onboarding_languages,
                        &extras,
                    );
                });
            }

            ui.add_space(12.0);
            let divider_y = ui.cursor().top();
            ui.painter().hline(
                ui.max_rect().x_range(),
                divider_y,
                Stroke::new(1.0, theme::border().gamma_multiply(0.35)),
            );
            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new(i18n::tr(language, "Translate into"))
                        .size(13.0)
                        .strong()
                        .color(theme::text_strong()),
                );
                ui.add(
                    egui::Image::new(components::language_flag_image(&next_target))
                        .fit_to_exact_size(egui::vec2(20.0, 20.0)),
                );
                let selected_label = language_label(language, &next_target).to_owned();
                let options: Vec<(String, String)> = LANGUAGES
                    .iter()
                    .filter(|item| item.code() != "tl")
                    .map(|item| {
                        let code = item.code();
                        (code.to_owned(), language_label(language, code).to_owned())
                    })
                    .collect();
                let search_id = ui.make_persistent_id("onboarding_target_lang_search");
                components::combobox_ui_with_close_behavior(
                    ui,
                    "onboarding_target_language",
                    selected_label,
                    None,
                    egui::PopupCloseBehavior::CloseOnClickOutside,
                    |ui| {
                        if components::searchable_options(
                            ui,
                            search_id,
                            &mut next_target,
                            &options,
                        ) {
                            ui.close();
                        }
                    },
                );
            });
        },
    );

    if next_target != current_target {
        app.onboarding_target_lang = Some(next_target);
        changed = true;
    }

    if changed {
        app.sync_onboarding_language_preferences();
    }
}

fn render_language_chip_grid(
    ui: &mut egui::Ui,
    language: UiLanguage,
    grid_salt: &'static str,
    selected: &mut Vec<String>,
    codes: &[&str],
) -> bool {
    if codes.is_empty() {
        return false;
    }
    let mut changed = false;
    let gap_x = 10.0;
    let gap_y = 8.0;
    let min_card_width = 142.0;
    let available = ui.available_width().max(min_card_width);
    let cols = (((available + gap_x) / (min_card_width + gap_x)).floor() as usize)
        .clamp(1, 5)
        .min(codes.len());

    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(gap_x, gap_y);
        for (row_idx, row) in codes.chunks(cols).enumerate() {
            ui.push_id((grid_salt, row_idx), |ui| {
                ui.columns(cols, |columns| {
                    for (col_ui, &code) in columns.iter_mut().zip(row.iter()) {
                        let is_selected = selected.iter().any(|item| item == code);
                        if language_chip_card(col_ui, language, code, is_selected) {
                            if let Some(pos) = selected.iter().position(|item| item == code) {
                                selected.remove(pos);
                            } else {
                                selected.push(code.to_owned());
                            }
                            changed = true;
                        }
                    }
                });
            });
        }
    });
    changed
}

fn language_chip_card(
    ui: &mut egui::Ui,
    language: UiLanguage,
    code: &str,
    selected: bool,
) -> bool {
    let id = ui.make_persistent_id(("onboarding_lang_chip", code));
    let hovered_prev = ui.memory(|m| m.data.get_temp::<bool>(id).unwrap_or(false));
    let accent = theme::primary();
    let dark = ui.visuals().dark_mode;
    let fill = if selected {
        if dark {
            accent.gamma_multiply(0.24)
        } else {
            Color32::from_rgb(219, 234, 254)
        }
    } else if hovered_prev {
        if dark {
            theme::surface_control_hover()
        } else {
            Color32::from_white_alpha(235)
        }
    } else if dark {
        theme::surface_control()
    } else {
        Color32::from_white_alpha(180)
    };
    let stroke = if selected {
        Stroke::new(1.5, accent)
    } else if hovered_prev {
        Stroke::new(1.0, accent.gamma_multiply(0.65))
    } else {
        Stroke::new(1.0, theme::border().gamma_multiply(0.55))
    };
    let text_color = if selected {
        if dark {
            theme::text_strong()
        } else {
            theme::primary_dark()
        }
    } else if hovered_prev {
        accent
    } else {
        theme::text_strong()
    };

    let frame_resp = Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = false;
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                ui.add(
                    egui::Image::new(components::language_flag_image(code))
                        .fit_to_exact_size(egui::vec2(20.0, 20.0)),
                );
                let reserve = if selected { 20.0 } else { 0.0 };
                let label_w = (ui.available_width() - reserve).max(20.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(label_w, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(language_label(language, code))
                                    .size(12.5)
                                    .strong()
                                    .color(text_color),
                            )
                            .truncate(),
                        );
                    },
                );
                if selected {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        let c = dot_rect.center();
                        ui.painter().circle_filled(c, 6.5, accent);
                        ui.painter().line_segment(
                            [c + egui::vec2(-3.0, 0.2), c + egui::vec2(-0.8, 2.4)],
                            Stroke::new(1.5, Color32::WHITE),
                        );
                        ui.painter().line_segment(
                            [c + egui::vec2(-0.8, 2.4), c + egui::vec2(3.1, -2.1)],
                            Stroke::new(1.5, Color32::WHITE),
                        );
                    });
                }
            });
        });

    let resp = frame_resp
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered_now = resp.hovered();
    if hovered_now != hovered_prev {
        ui.memory_mut(|m| m.data.insert_temp(id, hovered_now));
        ui.ctx().request_repaint();
    }
    resp.clicked()
}

// ---------------------------------------------------------------------------
// Persistent Language Context Summary Strip (Docked on Steps 2..=5)
// ---------------------------------------------------------------------------

pub(super) fn render_persistent_language_summary(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
) {
    let language = app.ui_language;
    let target = effective_target_language(app);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        ui.label(
            RichText::new(i18n::tr(language, "Want to understand:"))
                .size(12.0)
                .color(theme::text_weak()),
        );
        if app.onboarding_languages.is_empty() {
            ui.label(
                RichText::new(i18n::tr(language, "All languages balanced"))
                    .size(12.0)
                    .color(theme::text_normal()),
            );
        } else {
            const MAX_INLINE: usize = 3;
            for (idx, code) in app.onboarding_languages.iter().take(MAX_INLINE).enumerate() {
                if idx > 0 {
                    ui.label(RichText::new("·").size(12.0).weak());
                }
                ui.add(
                    egui::Image::new(components::language_flag_image(code))
                        .fit_to_exact_size(egui::vec2(15.0, 15.0)),
                );
                ui.label(
                    RichText::new(language_label(language, code))
                        .size(12.0)
                        .strong()
                        .color(theme::text_strong()),
                );
            }
            if app.onboarding_languages.len() > MAX_INLINE {
                let all_names = app
                    .onboarding_languages
                    .iter()
                    .map(|c| language_label(language, c))
                    .collect::<Vec<_>>()
                    .join(", ");
                ui.label(
                    RichText::new(format!(
                        "+{}",
                        app.onboarding_languages.len() - MAX_INLINE
                    ))
                    .size(11.5)
                    .weak(),
                )
                .on_hover_text(all_names);
            }
        }
        ui.label(RichText::new("→").size(12.0).weak());
        ui.add(
            egui::Image::new(components::language_flag_image(&target))
                .fit_to_exact_size(egui::vec2(15.0, 15.0)),
        );
        ui.label(
            RichText::new(language_label(language, &target))
                .size(12.0)
                .color(theme::text_normal()),
        );
        if ui
            .link(RichText::new(i18n::tr(language, "Change languages")).size(12.0))
            .clicked()
        {
            app.onboarding_page = crate::onboarding::STEP_LANGUAGES;
        }
    });
}

// ---------------------------------------------------------------------------
// Spacious Ranked Local Model Selection Cards (Steps 2 & 3)
// ---------------------------------------------------------------------------

pub(super) struct RankedListOutcome {
    pub selected_asset: Option<ModelAssetId>,
    pub delete_asset: Option<ModelAssetId>,
}

pub(super) fn render_ranked_local_models(
    ui: &mut egui::Ui,
    language: UiLanguage,
    project_root: &Path,
    selected: ModelAssetId,
    ranked: &[RankedModel],
    delete_enabled: bool,
    availability: &LocalModelAvailability,
    show_remaining_fit: bool,
) -> RankedListOutcome {
    let mut outcome = RankedListOutcome {
        selected_asset: None,
        delete_asset: None,
    };
    let dark = ui.visuals().dark_mode;
    let list_sep = if matches!(language, UiLanguage::Chinese | UiLanguage::Japanese) {
        "、"
    } else {
        ", "
    };
    ui.spacing_mut().item_spacing.y = 8.0;

    for entry in ranked {
        let package = &entry.package;
        let manifest = manifest_for(package.id);
        let is_selected = package.id == selected;
        let present = model_asset_is_present(project_root, package.id).unwrap_or(false);
        let enabled = entry.hardware_supported;
        let hover_id = ui.make_persistent_id(("ranked_model_hover", package.id));
        let hovered_prev = enabled
            && ui
                .memory(|m| m.data.get_temp::<bool>(hover_id).unwrap_or(false));

        let fill = if is_selected {
            if dark {
                theme::primary().gamma_multiply(0.22)
            } else {
                Color32::from_rgba_unmultiplied(222, 236, 255, 225)
            }
        } else if hovered_prev {
            if dark {
                theme::surface_control_hover()
            } else {
                Color32::from_white_alpha(235)
            }
        } else if dark {
            theme::surface_control()
        } else {
            Color32::from_white_alpha(180)
        };
        let stroke = if is_selected {
            Stroke::new(1.5, theme::primary())
        } else if hovered_prev {
            Stroke::new(1.0, theme::primary().gamma_multiply(0.65))
        } else if entry.recommended {
            Stroke::new(1.2, Color32::from_rgb(16, 150, 110).gamma_multiply(0.65))
        } else {
            Stroke::new(1.0, theme::border().gamma_multiply(0.5))
        };

        let mut clicked_card = false;
        let mut clicked_delete = false;

        let inner = ui.add_enabled_ui(enabled, |ui| {
            let frame_resp = Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.style_mut().interaction.selectable_labels = false;
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 4.0;

                    // Row 1: Radio + Label + Tier + Badges + Delete
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        let (radio_rect, _) =
                            ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
                        ui.painter().circle_stroke(
                            radio_rect.center(),
                            6.5,
                            Stroke::new(
                                1.5,
                                if is_selected {
                                    theme::primary()
                                } else {
                                    theme::text_weak()
                                },
                            ),
                        );
                        if is_selected {
                            ui.painter()
                                .circle_filled(radio_rect.center(), 3.5, theme::primary());
                        }

                        ui.label(
                            RichText::new(package.label)
                                .size(13.0)
                                .strong()
                                .color(if is_selected && !dark {
                                    theme::primary_dark()
                                } else {
                                    theme::text_strong()
                                }),
                        );

                        badge_pill(
                            ui,
                            i18n::tr(language, package.level.as_str()),
                            theme::primary(),
                        );

                        if let Some(score) = entry.composite_score {
                            badge_pill(
                                ui,
                                &format!("{} {score}%", i18n::tr(language, "Score")),
                                Color32::from_rgb(79, 70, 229),
                            );
                        }

                        if entry.recommended {
                            badge_pill(
                                ui,
                                i18n::tr(language, "Recommended"),
                                Color32::from_rgb(16, 150, 110),
                            );
                        }

                        if present {
                            badge_pill(
                                ui,
                                i18n::tr(language, "Installed"),
                                Color32::from_rgb(5, 150, 105),
                            );
                            if ui
                                .add_enabled_ui(delete_enabled, |ui| {
                                    components::resource_delete_button(ui, package.id, language)
                                })
                                .inner
                                .clicked()
                            {
                                clicked_delete = true;
                            }
                        }
                    });

                    // Row 2: Memory + Download size + Language count + Remaining memory fit
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let vram_label = if manifest.estimated_vram_bytes == 0 {
                            i18n::tr(language, "Zero VRAM (CPU)").to_owned()
                        } else {
                            format!(
                                "≈ {:.1} GiB",
                                manifest.estimated_vram_bytes as f64 / GIB as f64
                            )
                        };
                        ui.label(
                            RichText::new(vram_label)
                                .size(11.5)
                                .color(theme::text_normal()),
                        );
                        ui.label(
                            RichText::new(format!(
                                "↓ {}",
                                components::format_file_size(package.download_bytes)
                            ))
                            .size(11.5)
                            .color(theme::text_weak()),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} {}",
                                manifest.languages.len(),
                                i18n::tr(language, "languages supported")
                            ))
                            .size(11.5)
                            .color(theme::text_weak()),
                        );
                        if show_remaining_fit && enabled && manifest.estimated_vram_bytes > 0 {
                            let (fit_label, fit_color, fit_tooltip) = match entry.memory_fit {
                                MemoryFit::Comfortable => (
                                    i18n::tr(language, "Fits remaining memory"),
                                    Color32::from_rgb(16, 150, 110),
                                    None,
                                ),
                                MemoryFit::Tight => (
                                    i18n::tr(language, "Tight memory headroom"),
                                    Color32::from_rgb(205, 112, 32),
                                    Some(i18n::tr(
                                        language,
                                        "Leaves limited headroom for games or VR alongside XRTranslate.",
                                    )),
                                ),
                                MemoryFit::Exceeds => (
                                    i18n::tr(language, "Exceeds remaining memory"),
                                    Color32::from_rgb(185, 54, 48),
                                    None,
                                ),
                            };
                            let fit_resp =
                                ui.label(RichText::new(fit_label).size(11.5).color(fit_color));
                            if let Some(tip) = fit_tooltip {
                                fit_resp.on_hover_text(tip);
                            }
                        }
                    });

                    // Row 3: Personalized spoken-language match & score breakdown
                    if !entry.covered_languages.is_empty() || !entry.missing_languages.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if entry.full_coverage()
                                && entry
                                    .covered_languages
                                    .iter()
                                    .all(|(_, score)| score.is_none())
                            {
                                ui.label(
                                    RichText::new(i18n::tr(
                                        language,
                                        "Supports all selected languages",
                                    ))
                                    .size(11.5)
                                    .color(Color32::from_rgb(16, 150, 110)),
                                );
                            } else {
                                for (lang, score) in entry.covered_languages.iter().take(6) {
                                    let text = match score {
                                        Some(pct) => format!(
                                            "{} {pct}%",
                                            language_label(language, lang.code())
                                        ),
                                        None => language_label(language, lang.code()).to_owned(),
                                    };
                                    ui.label(
                                        RichText::new(text)
                                            .size(11.5)
                                            .color(Color32::from_rgb(16, 150, 110)),
                                    );
                                }
                            }
                            if !entry.missing_languages.is_empty() {
                                let missing_names = entry
                                    .missing_languages
                                    .iter()
                                    .take(4)
                                    .map(|lang| language_label(language, lang.code()))
                                    .collect::<Vec<_>>()
                                    .join(list_sep);
                                ui.label(
                                    RichText::new(format!(
                                        "{} {missing_names}",
                                        i18n::tr(language, "Unsupported:")
                                    ))
                                    .size(11.5)
                                    .color(Color32::from_rgb(205, 92, 58)),
                                );
                            }
                        });
                    }
                });

            if enabled {
                let card_resp = frame_resp
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let hovered_now = card_resp.hovered();
                if hovered_now != hovered_prev {
                    ui.memory_mut(|m| m.data.insert_temp(hover_id, hovered_now));
                    ui.ctx().request_repaint();
                }
                if card_resp.clicked() && !clicked_delete {
                    clicked_card = true;
                }
            }
        });

        if !enabled {
            inner.response.on_disabled_hover_text(super::model_hardware_hint(
                language,
                package.hardware,
                availability,
            ));
        }

        if clicked_delete {
            outcome.delete_asset = Some(package.id);
        } else if clicked_card && !is_selected {
            outcome.selected_asset = Some(package.id);
        }
    }

    outcome
}

fn badge_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let galley = egui::WidgetText::from(RichText::new(text).size(10.5).strong().color(color))
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Body,
        );
    let padding = egui::vec2(7.0, 2.0);
    let size = galley.size() + padding * 2.0;
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), color.gamma_multiply(0.14));
        ui.painter().galley(rect.min + padding, galley, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_install::model_packages_for_provider;

    fn cuda_gpu(vram_gib: u64) -> LocalModelAvailability {
        LocalModelAvailability::Available {
            gpu: "RTX Test".into(),
            memory_bytes: vram_gib * GIB,
            cuda_memory_bytes: vram_gib * GIB,
            cpu_memory_bytes: 32 * GIB,
            all_gpus: Vec::new(),
        }
    }

    #[test]
    fn japanese_and_english_demote_chinese_only_asr_and_en_zh_only_translation() {
        let spoken = vec!["en".to_owned(), "ja".to_owned()];
        let gpu = cuda_gpu(8);

        let asr_packages = model_packages_for_provider("qwen3-gguf", ModelCapability::Asr);
        let ranked_asr = rank_local_models(&asr_packages, ModelCapability::Asr, &spoken, "zh", &gpu, 0);
        assert_eq!(ranked_asr[0].package.id, ModelAssetId::Qwen3AsrGguf);
        assert!(ranked_asr[0].recommended);
        assert!(ranked_asr[0].full_coverage());
        // FireRedASR2 and Bark3 do not support Japanese, so they rank after full-coverage models.
        let firered_pos = ranked_asr
            .iter()
            .position(|m| m.package.id == ModelAssetId::FireRedAsr2AedOnnx)
            .unwrap();
        let sensevoice_pos = ranked_asr
            .iter()
            .position(|m| m.package.id == ModelAssetId::SenseVoiceSmallInt8Onnx)
            .unwrap();
        assert!(sensevoice_pos < firered_pos);

        // On an 8 GiB GPU with 3 GiB already used by ASR (5 GiB remaining), PLaMo-3-Translate 2B
        // fits remaining memory and achieves the highest ja/en/zh composite score, ranking above
        // Hy-MT3 1.8B, Hy-MT2 1.8B, 7B/8B models (6+ GiB > 5 GiB), and Haidass (missing ja).
        let mt_packages = model_packages_for_provider("hunyuan", ModelCapability::Translation);
        let ranked_mt = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &spoken,
            "zh",
            &gpu,
            3 * GIB,
        );
        assert_eq!(ranked_mt[0].package.id, ModelAssetId::Plamo3Translate2bGguf);
        assert!(ranked_mt[0].recommended);
        assert_eq!(
            ranked_mt.last().unwrap().package.id,
            ModelAssetId::HaidassTranslate143mQ8Gguf
        );
    }

    #[test]
    fn translation_composite_scoring_ranks_hy_mt3_and_plamo3_by_language_and_vram() {
        let mt_packages = model_packages_for_provider("hunyuan", ModelCapability::Translation);
        let gpu_24 = cuda_gpu(24);
        let gpu_16 = cuda_gpu(16);
        let gpu_12 = cuda_gpu(12);
        let gpu_8 = cuda_gpu(8);

        // On a 24 GiB GPU with 3 GiB ASR used (14.5 GiB left for games after 7B/8B):
        // 7B/8B models are Comfortable and lead by composite / language-specific score.
        let balanced_24 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &[],
            "zh",
            &gpu_24,
            3 * GIB,
        );
        assert_eq!(balanced_24[0].package.id, ModelAssetId::HyMt37bGguf);
        assert_eq!(balanced_24[0].memory_fit, MemoryFit::Comfortable);
        assert_eq!(balanced_24[0].composite_score, Some(92));
        assert_eq!(balanced_24[1].package.id, ModelAssetId::Plamo3Translate8bGguf);
        assert_eq!(balanced_24[1].composite_score, Some(90));

        // Japanese + English on 24 GiB GPU: PLaMo-3-Translate 8B wins on ja/en specialization.
        let ja_en_24 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &["ja".to_owned()],
            "en",
            &gpu_24,
            3 * GIB,
        );
        assert_eq!(ja_en_24[0].package.id, ModelAssetId::Plamo3Translate8bGguf);
        assert_eq!(ja_en_24[0].memory_fit, MemoryFit::Comfortable);
        assert!(ja_en_24[0].recommended);

        // Chinese + Cantonese on 24 GiB GPU: Hy-MT3 7B covers yue and leads; PLaMo-3 is demoted.
        let zh_yue_24 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &["yue".to_owned()],
            "zh",
            &gpu_24,
            3 * GIB,
        );
        assert_eq!(zh_yue_24[0].package.id, ModelAssetId::HyMt37bGguf);
        let plamo8_pos = zh_yue_24
            .iter()
            .position(|m| m.package.id == ModelAssetId::Plamo3Translate8bGguf)
            .unwrap();
        let hymt3_small_pos = zh_yue_24
            .iter()
            .position(|m| m.package.id == ModelAssetId::HyMt318bGguf)
            .unwrap();
        assert!(hymt3_small_pos < plamo8_pos);

        // On a 16 GiB GPU with 3 GiB ASR used, 7B/8B models would leave only ~6.5 GiB for games,
        // so they are marked Tight and 1.8B/2B models with comfortable gaming headroom rank first.
        let en_ja_zh_16 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &["en".to_owned(), "ja".to_owned(), "zh".to_owned()],
            "zh",
            &gpu_16,
            3 * GIB,
        );
        assert_eq!(
            en_ja_zh_16[0].package.id,
            ModelAssetId::Plamo3Translate2bGguf
        );
        assert_eq!(en_ja_zh_16[0].memory_fit, MemoryFit::Comfortable);
        assert_eq!(en_ja_zh_16[1].package.id, ModelAssetId::HyMt318bGguf);
        assert_eq!(en_ja_zh_16[1].memory_fit, MemoryFit::Comfortable);
        let hymt3_7b_entry = en_ja_zh_16
            .iter()
            .find(|m| m.package.id == ModelAssetId::HyMt37bGguf)
            .unwrap();
        assert_eq!(hymt3_7b_entry.memory_fit, MemoryFit::Tight);

        // On the same 16 GiB GPU with 0 GiB CPU ASR (SenseVoice), 7B leaves ~9.5 GiB -> Comfortable.
        let cpu_asr_16 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &[],
            "zh",
            &gpu_16,
            0,
        );
        assert_eq!(cpu_asr_16[0].package.id, ModelAssetId::HyMt37bGguf);
        assert_eq!(cpu_asr_16[0].memory_fit, MemoryFit::Comfortable);

        // On a 12 GiB GPU with 3 GiB ASR used, 1.8B/2B models stay Comfortable while 7B/8B are Tight.
        let balanced_12 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &[],
            "zh",
            &gpu_12,
            3 * GIB,
        );
        assert_eq!(balanced_12[0].package.id, ModelAssetId::HyMt318bGguf);
        assert_eq!(balanced_12[0].memory_fit, MemoryFit::Comfortable);
        let hymt3_7b_12 = balanced_12
            .iter()
            .find(|m| m.package.id == ModelAssetId::HyMt37bGguf)
            .unwrap();
        assert_eq!(hymt3_7b_12.memory_fit, MemoryFit::Tight);

        // Balanced on 8 GiB GPU with 3 GiB ASR used: Hy-MT3 1.8B (100 langs, 85%) wins over PLaMo-3 2B (34 langs, 85%).
        let balanced_8 = rank_local_models(
            &mt_packages,
            ModelCapability::Translation,
            &[],
            "zh",
            &gpu_8,
            3 * GIB,
        );
        assert_eq!(balanced_8[0].package.id, ModelAssetId::HyMt318bGguf);
        assert_eq!(balanced_8[0].memory_fit, MemoryFit::Comfortable);
        let hymt3_7b_8 = balanced_8
            .iter()
            .find(|m| m.package.id == ModelAssetId::HyMt37bGguf)
            .unwrap();
        assert_eq!(hymt3_7b_8.memory_fit, MemoryFit::Exceeds);
    }

    #[test]
    fn mandarin_and_cantonese_promote_firered_on_high_vram_gpu() {
        let spoken = vec!["zh".to_owned(), "yue".to_owned()];
        let gpu_24 = cuda_gpu(24);
        let asr_packages = model_packages_for_provider("qwen3-gguf", ModelCapability::Asr);
        let ranked_asr =
            rank_local_models(&asr_packages, ModelCapability::Asr, &spoken, "en", &gpu_24, 2 * GIB);
        assert_eq!(ranked_asr[0].package.id, ModelAssetId::FireRedAsr2AedOnnx);
        assert_eq!(ranked_asr[0].memory_fit, MemoryFit::Comfortable);
        assert!(ranked_asr[0].recommended);

        // On a 16 GiB GPU when local translation already uses ~2.2 GiB, FireRedASR2 (6 GiB)
        // leaves <8 GiB for games and is marked Tight, so Qwen3-ASR 1.7B stays recommended.
        let gpu_16 = cuda_gpu(16);
        let ranked_16 = rank_local_models(
            &asr_packages,
            ModelCapability::Asr,
            &spoken,
            "en",
            &gpu_16,
            (2.2 * GIB as f64) as u64,
        );
        assert_eq!(ranked_16[0].package.id, ModelAssetId::Qwen3AsrGguf);
        assert_eq!(ranked_16[0].memory_fit, MemoryFit::Comfortable);
        let firered_16 = ranked_16
            .iter()
            .find(|m| m.package.id == ModelAssetId::FireRedAsr2AedOnnx)
            .unwrap();
        assert_eq!(firered_16.memory_fit, MemoryFit::Tight);
    }

    #[test]
    fn arabic_promotes_confucius4_asr_highest_score() {
        let spoken = vec!["ar".to_owned()];
        let gpu = cuda_gpu(12);
        let asr_packages = model_packages_for_provider("qwen3-gguf", ModelCapability::Asr);
        let ranked_asr = rank_local_models(&asr_packages, ModelCapability::Asr, &spoken, "zh", &gpu, 0);
        assert_eq!(ranked_asr[0].package.id, ModelAssetId::Confucius4R2t2Q8Gguf);
    }
}
