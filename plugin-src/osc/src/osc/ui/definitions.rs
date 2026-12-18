use super::super::{
    pet::ROW_PITCH_EM,
    runtime::{BannerConfig, BannerContentType, ChatboxPreview, IdleContent, OscSettings},
};
use crate::{
    i18n::{UiLanguage, tr},
    ui::components,
};
use eframe::egui;

#[cfg(test)]
#[path = "definition_tests.rs"]
mod tests;

/// Definitions follow measured preview rows. Editors stay inside the dropdowns.
pub(super) fn render(
    ui: &mut egui::Ui,
    settings: &mut OscSettings,
    preview: &ChatboxPreview,
    language: UiLanguage,
    lyrics_available: bool,
) -> bool {
    let mut changed = false;
    egui::ScrollArea::horizontal()
        .id_salt("osc_preview_definitions")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let width = ui.available_width().max(360.0);
            let definition_width = (width * 0.38).clamp(160.0, 220.0);
            let gap = 16.0;
            let preview_width = width - definition_width - gap;
            let color = egui::Color32::from_rgb(241, 245, 249);
            let regions = [
                &preview.regions.header,
                &preview.regions.body,
                &preview.regions.footer,
            ];
            let labels = ["Header:", "Message area:", "Footer:"];
            let visuals = regions
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    if let Some(grid) = SketchGrid::from_text(text, (preview_width - 28.0).max(48.0))
                    {
                        return RegionVisual::Sketch(grid);
                    }
                    let display = if text.is_empty() {
                        tr(language, if index == 1 { "Empty" } else { labels[index] })
                    } else {
                        text.as_str()
                    };
                    let stage = preview.regions.pet_stage && index == 1;
                    let mut job = egui::text::LayoutJob::simple(
                        display.to_owned(),
                        egui::FontId::monospace(13.5),
                        if text.is_empty() {
                            egui::Color32::from_rgb(100, 116, 139)
                        } else {
                            color
                        },
                        if stage {
                            f32::INFINITY
                        } else {
                            preview_width - 28.0
                        },
                    );
                    job.halign = egui::Align::Center;
                    if stage {
                        let measured = ui.painter().layout_job(job.clone()).size().x;
                        if measured > preview_width - 28.0 {
                            for section in &mut job.sections {
                                section.format.font_id.size *= (preview_width - 28.0) / measured;
                            }
                        }
                    }
                    RegionVisual::Text(ui.painter().layout_job(job))
                })
                .collect::<Vec<_>>();
            let controls_height = 2.0 * ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
            let merged = preview.regions.unified_lyrics.then(|| {
                let text = regions
                    .iter()
                    .filter(|text| !text.is_empty())
                    .map(|text| text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut job = egui::text::LayoutJob::simple(
                    text,
                    egui::FontId::monospace(13.5),
                    color,
                    preview_width - 28.0,
                );
                job.halign = egui::Align::Center;
                ui.painter().layout_job(job)
            });
            let mut heights = visuals
                .iter()
                .enumerate()
                .map(|(index, visual)| {
                    (visual.size().y + 16.0).max(if index == 1 {
                        controls_height + 12.0
                    } else {
                        ui.spacing().interact_size.y + 12.0
                    })
                })
                .collect::<Vec<_>>();
            if let Some(galley) = &merged {
                let edge = ui.spacing().interact_size.y + 12.0;
                let height = (galley.size().y + 16.0).max(edge * 2.0 + controls_height + 12.0);
                heights = vec![edge, height - edge * 2.0, edge];
            }
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(width, heights.iter().sum()),
                egui::Sense::hover(),
            );
            let bubble =
                egui::Rect::from_min_size(rect.min, egui::vec2(preview_width, rect.height()));
            ui.painter().rect(
                bubble,
                egui::CornerRadius::same(16),
                egui::Color32::from_rgb(15, 23, 42),
                egui::Stroke::new(1.0, egui::Color32::from_rgb(51, 65, 85)),
                egui::StrokeKind::Inside,
            );
            if let Some(galley) = &merged {
                ui.painter().galley(
                    egui::pos2(
                        bubble.center().x,
                        bubble.center().y - galley.rect.center().y,
                    ),
                    galley.clone(),
                    color,
                );
            }
            let mut top = rect.top();
            for (index, (visual, height)) in visuals.into_iter().zip(heights).enumerate() {
                let row = egui::Rect::from_min_size(
                    egui::pos2(rect.left(), top),
                    egui::vec2(width, height),
                );
                if merged.is_none() {
                    match visual {
                        RegionVisual::Text(galley) => {
                            ui.painter().galley(
                                egui::pos2(
                                    bubble.center().x,
                                    row.center().y - galley.rect.center().y,
                                ),
                                galley,
                                color,
                            );
                        }
                        RegionVisual::Sketch(grid) => {
                            grid.paint(
                                ui.painter(),
                                egui::pos2(bubble.center().x, row.center().y),
                                color,
                            );
                        }
                    }
                }
                let definition_rect = egui::Rect::from_min_size(
                    egui::pos2(bubble.right() + gap, top),
                    egui::vec2(definition_width, height),
                );
                ui.painter().line_segment(
                    [
                        egui::pos2(bubble.right() + 3.0, row.center().y),
                        egui::pos2(definition_rect.left() - 3.0, row.center().y),
                    ],
                    egui::Stroke::new(1.0, crate::ui::theme::border()),
                );
                let definition_rect = if index == 1 {
                    egui::Rect::from_min_size(
                        egui::pos2(
                            definition_rect.left(),
                            row.center().y - controls_height / 2.0,
                        ),
                        egui::vec2(definition_width, controls_height),
                    )
                } else {
                    definition_rect
                };
                let mut definition_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("osc_definition", index))
                        .max_rect(definition_rect)
                        .layout(if index == 1 {
                            egui::Layout::top_down(egui::Align::Min)
                        } else {
                            egui::Layout::left_to_right(egui::Align::Center)
                        }),
                );
                match index {
                    0 => {
                        changed |= banner_definition(
                            &mut definition_ui,
                            "header_type_combo",
                            labels[index],
                            &mut settings.header_config,
                            language,
                            lyrics_available,
                            definition_width,
                        )
                    }
                    1 => {
                        changed |= body_definition(
                            &mut definition_ui,
                            settings,
                            language,
                            lyrics_available,
                            definition_width,
                        );
                        changed |= suffix_definition(
                            &mut definition_ui,
                            settings,
                            language,
                            definition_width,
                        )
                    }
                    _ => {
                        changed |= banner_definition(
                            &mut definition_ui,
                            "footer_type_combo",
                            labels[index],
                            &mut settings.footer_config,
                            language,
                            lyrics_available,
                            definition_width,
                        )
                    }
                }
                top += height;
            }
        });
    changed
}

fn body_definition(
    ui: &mut egui::Ui,
    settings: &mut OscSettings,
    language: UiLanguage,
    lyrics_available: bool,
    width: f32,
) -> bool {
    components::combobox_ui_with_close_behavior(
        ui, "osc_idle_content",
        format!("{} · {}", tr(language, "Message area:"), settings.idle_content.label(language)),
        Some(width), egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            const POPUP_WIDTH: f32 = 250.0;
            ui.set_width(POPUP_WIDTH);
            let mut changed = false;
            for kind in [IdleContent::None, IdleContent::Lyrics] {
                if kind == IdleContent::Lyrics && !lyrics_available { continue; }
                changed |= components::selectable_value(ui, &mut settings.idle_content, kind, kind.label(language)).changed();
            }
            ui.separator();
            ui.small(tr(language, "Show lyrics when there are no messages. All three lyric regions combine into one display."));
            if settings.idle_content == IdleContent::Lyrics && !lyrics_available {
                ui.label(tr(language, "Lyrics unavailable. Check the plugin in Settings."));
            }
            changed
        },
    ).inner.unwrap_or(false)
}

fn banner_definition(
    ui: &mut egui::Ui,
    id: &str,
    label: &'static str,
    banner: &mut BannerConfig,
    language: UiLanguage,
    lyrics_available: bool,
    width: f32,
) -> bool {
    let label = tr(language, label);
    ui.scope(|ui| {
        ui.spacing_mut().combo_height = 360.0;
        components::combobox_ui_with_close_behavior(
            ui,
            id,
            format!("{label} · {}", banner.content_type.label(language)),
            Some(width),
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_min_width(270.0);
                let mut changed = false;
                for kind in [
                    BannerContentType::None,
                    BannerContentType::CustomText,
                    BannerContentType::SystemTime,
                    BannerContentType::CpuStatus,
                    BannerContentType::GpuStatus,
                    BannerContentType::Lyrics,
                    BannerContentType::TextPet,
                ] {
                    if kind == BannerContentType::Lyrics && !lyrics_available {
                        continue;
                    }
                    changed |= components::selectable_value(
                        ui,
                        &mut banner.content_type,
                        kind,
                        kind.label(language),
                    )
                    .changed();
                }
                ui.separator();
                // Reserve the detail area in all modes so switching to a pet or a
                // custom editor cannot leave the dropdown's scroll viewport too short.
                changed |= ui
                    .allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), 112.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_min_height(112.0);
                            if banner.content_type == BannerContentType::TextPet {
                                return super::pet::render(ui, &mut banner.pet, language);
                            }
                            let mut changed = ui
                                .add_enabled_ui(
                                    banner.content_type == BannerContentType::CustomText,
                                    |ui| {
                                        text_editor(
                                            ui,
                                            id,
                                            label,
                                            &mut banner.custom_text,
                                            tr(language, "Custom Text"),
                                        )
                                    },
                                )
                                .inner;
                            changed |= ui
                                .add_enabled_ui(
                                    matches!(
                                        banner.content_type,
                                        BannerContentType::CpuStatus | BannerContentType::GpuStatus
                                    ),
                                    |ui| {
                                        components::checkbox(
                                            ui,
                                            &mut banner.show_device_name,
                                            tr(language, "Full Name"),
                                        )
                                        .changed()
                                    },
                                )
                                .inner;
                            changed
                        },
                    )
                    .inner;
                if banner.content_type == BannerContentType::Lyrics && !lyrics_available {
                    ui.label(tr(
                        language,
                        "Lyrics unavailable. Check the plugin in Settings.",
                    ));
                }
                changed
            },
        )
        .inner
        .unwrap_or(false)
    })
    .inner
}

fn suffix_definition(
    ui: &mut egui::Ui,
    settings: &mut OscSettings,
    language: UiLanguage,
    width: f32,
) -> bool {
    let label = tr(language, "Microphone tail:");
    let mode = tr(
        language,
        if settings.microphone_suffix_enabled {
            "Custom Text"
        } else {
            "None"
        },
    );
    ui.scope(|ui| {
        ui.spacing_mut().combo_height = 440.0;
        components::combobox_ui_with_close_behavior(
            ui,
            "osc_microphone_suffix",
            format!("{label} · {mode}"),
            Some(width),
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                const POPUP_WIDTH: f32 = 256.0;
                ui.set_width(POPUP_WIDTH);
                let more_open_id = ui.make_persistent_id("osc_suffix_more_open");
                let filter_id = ui.make_persistent_id("osc_suffix_lang_filter");
                let mut more_open =
                    ui.data(|d| d.get_temp::<bool>(more_open_id).unwrap_or(false));
                let mut changed = false;

                // Dedicated inline language-picker view (zero nested scrollbars, full height).
                if more_open && settings.microphone_suffix_enabled {
                    ui.horizontal(|ui| {
                        if components::animated_button(ui, "←").clicked() {
                            more_open = false;
                            ui.data_mut(|d| {
                                d.insert_temp(more_open_id, false);
                                d.insert_temp(filter_id, String::new());
                            });
                        }
                        let mut query = ui
                            .data(|d| d.get_temp::<String>(filter_id))
                            .unwrap_or_default();
                        let resp = components::text_edit_ui(
                            ui,
                            "osc_suffix_lang_search",
                            egui::TextEdit::singleline(&mut query)
                                .hint_text(tr(language, "Search"))
                                .desired_width(POPUP_WIDTH - 46.0),
                        );
                        if resp.changed() {
                            ui.data_mut(|d| d.insert_temp(filter_id, query.clone()));
                        }
                    });
                    ui.add_space(4.0);
                    let query = ui
                        .data(|d| d.get_temp::<String>(filter_id))
                        .unwrap_or_default();
                    let needle = query.trim().to_lowercase();
                    for lang in xrtranslate_engine::language::LANGUAGES {
                        let code = lang.code();
                        if settings.microphone_language_suffixes.contains_key(code) {
                            continue;
                        }
                        let display = tr(language, lang.name());
                        if !needle.is_empty()
                            && !display.to_lowercase().contains(&needle)
                            && !lang.name().to_lowercase().contains(&needle)
                            && !code.to_lowercase().contains(&needle)
                        {
                            continue;
                        }
                        if ui
                            .add_sized(
                                [POPUP_WIDTH - 8.0, 26.0],
                                egui::Button::selectable(false, display),
                            )
                            .clicked()
                        {
                            settings
                                .microphone_language_suffixes
                                .entry(code.to_owned())
                                .or_default();
                            settings.microphone_suffix.clear();
                            changed = true;
                            ui.data_mut(|d| {
                                d.insert_temp(more_open_id, false);
                                d.insert_temp(filter_id, String::new());
                            });
                            break;
                        }
                    }
                    return changed;
                }

                for (enabled, name) in [(false, "None"), (true, "Custom Text")] {
                    changed |= components::selectable_value(
                        ui,
                        &mut settings.microphone_suffix_enabled,
                        enabled,
                        tr(language, name),
                    )
                    .changed();
                }
                ui.separator();
                changed |= ui
                    .add_enabled_ui(settings.microphone_suffix_enabled, |ui| {
                        let mut edited = false;
                        // Migrate any legacy single suffix once the user opens per-language editing.
                        if settings.microphone_language_suffixes.is_empty()
                            && !settings.microphone_suffix.is_empty()
                        {
                            let legacy = std::mem::take(&mut settings.microphone_suffix);
                            let lang =
                                xrtranslate_engine::language::detect_text_language(&legacy)
                                    .unwrap_or("zh");
                            settings
                                .microphone_language_suffixes
                                .insert(lang.to_owned(), legacy);
                            edited = true;
                        }

                        let mut remove_code = None;
                        let codes: Vec<String> = settings
                            .microphone_language_suffixes
                            .keys()
                            .cloned()
                            .collect();
                        for code in &codes {
                            let lang_label =
                                xrtranslate_engine::language::SupportedLanguage::parse(code)
                                    .map(|l| tr(language, l.name()))
                                    .unwrap_or(code.as_str());
                            ui.push_id(("osc_lang_suffix", code), |ui| {
                                ui.horizontal(|ui| {
                                    ui.add_sized(
                                        [68.0, ui.spacing().interact_size.y],
                                        egui::Label::new(
                                            egui::RichText::new(lang_label)
                                                .size(12.0)
                                                .color(crate::ui::theme::text_normal()),
                                        )
                                        .truncate(),
                                    );
                                    if let Some(value) =
                                        settings.microphone_language_suffixes.get_mut(code)
                                    {
                                        let response = components::text_edit_ui(
                                            ui,
                                            ("osc_microphone_lang_suffix", code),
                                            egui::TextEdit::singleline(value)
                                                .hint_text(if code == "zh" {
                                                    " 喵"
                                                } else {
                                                    " nya"
                                                })
                                                .desired_width(142.0),
                                        );
                                        if response.changed() {
                                            settings.microphone_suffix.clear();
                                            edited = true;
                                        }
                                    }
                                    if components::icon_button(
                                        ui,
                                        tr(language, "Remove"),
                                        xrtranslate_client_core::ui::icon!("x.svg"),
                                    )
                                    .clicked()
                                    {
                                        remove_code = Some(code.clone());
                                    }
                                });
                            });
                        }
                        if let Some(code) = remove_code {
                            settings.microphone_language_suffixes.remove(&code);
                            settings.microphone_suffix.clear();
                            edited = true;
                        }

                        // One-click quick chips + full-height inline language picker.
                        ui.add_space(6.0);
                        let quick_codes = ["zh", "en", "ja", "ko", "zh-TW"];
                        let mut added_code: Option<String> = None;
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                            for code in quick_codes {
                                if settings.microphone_language_suffixes.contains_key(code) {
                                    continue;
                                }
                                let name =
                                    xrtranslate_engine::language::SupportedLanguage::parse(code)
                                        .map(|l| tr(language, l.name()))
                                        .unwrap_or(code);
                                if components::animated_button(ui, &format!("+ {name}")).clicked() {
                                    added_code = Some(code.to_owned());
                                }
                            }
                            if components::animated_button(ui, "+ …")
                                .on_hover_text(tr(language, "Add"))
                                .clicked()
                            {
                                ui.data_mut(|d| d.insert_temp(more_open_id, true));
                            }
                        });

                        if let Some(code) = added_code {
                            settings
                                .microphone_language_suffixes
                                .entry(code)
                                .or_default();
                            settings.microphone_suffix.clear();
                            edited = true;
                        }
                        edited
                    })
                    .inner;

                let preview_lines: Vec<String> = settings
                    .microphone_language_suffixes
                    .iter()
                    .filter(|(_, suffix)| !suffix.is_empty())
                    .map(|(code, suffix)| {
                        let sample = match code.as_str() {
                            "zh" | "zh-TW" => "你好",
                            "ja" => "こんにちは",
                            "ko" => "안녕하세요",
                            _ => "Hello",
                        };
                        format!("{sample}{suffix}")
                    })
                    .collect();
                if !preview_lines.is_empty() {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(crate::ui::theme::surface_control())
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.set_width(POPUP_WIDTH - 16.0);
                            ui.weak(preview_lines.join("\n"));
                        });
                }
                changed
            },
        )
        .inner
        .unwrap_or(false)
    })
    .inner
}

fn text_editor(ui: &mut egui::Ui, id: &str, label: &str, text: &mut String, hint: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let response = components::text_edit_ui(
            ui,
            id,
            egui::TextEdit::singleline(text)
                .hint_text(hint)
                .desired_width((ui.available_width() - 36.0).max(120.0)),
        );
        changed |= ui_director::egui::text_response(ui, label, text, response).changed();
        if components::reset_button(ui, id).clicked() {
            text.clear();
            changed = true;
        }
    });
    changed
}

enum RegionVisual {
    Text(std::sync::Arc<egui::Galley>),
    Sketch(SketchGrid),
}

impl RegionVisual {
    fn size(&self) -> egui::Vec2 {
        match self {
            Self::Text(galley) => galley.size(),
            Self::Sketch(grid) => grid.size,
        }
    }
}

/// Renders VRChat `Noto Sans CJK` `2x2` quadrant block grids (`1.000 em` square cells
/// on `ROW_PITCH_EM` line spacing) directly in vector space so desktop system fallback
/// font width differences (`msyh.ttc` `1.00 em` vs `CascadiaCode.ttf` `0.586 em`) cannot
/// distort preview proportions relative to VRChat's in-game Chatbox.
struct SketchGrid {
    rows: Vec<Vec<u8>>,
    cell_em: f32,
    row_pitch: f32,
    size: egui::Vec2,
}

impl SketchGrid {
    fn from_text(text: &str, max_width: f32) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let mut has_block = false;
        let mut rows = Vec::new();
        for line in text.lines() {
            let mut cells = Vec::new();
            for ch in line.chars() {
                if ch == '\u{2069}' {
                    continue;
                }
                let mask = quadrant_mask(ch)?;
                if mask != 0 {
                    has_block = true;
                }
                cells.push(mask);
            }
            rows.push(cells);
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if !has_block || cols == 0 {
            return None;
        }
        let cell_em = (11.5_f32).min((max_width / cols as f32).max(4.0));
        let row_pitch = cell_em * ROW_PITCH_EM;
        let size = egui::vec2(
            cols as f32 * cell_em,
            rows.len().saturating_sub(1) as f32 * row_pitch + cell_em,
        );
        Some(Self {
            rows,
            cell_em,
            row_pitch,
            size,
        })
    }

    fn paint(&self, painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
        let origin = center - self.size * 0.5;
        let c = self.cell_em;
        let h = c * 0.5;
        let fill = |rect: egui::Rect| {
            painter.rect_filled(rect, 0.0, color);
        };
        for (r, row) in self.rows.iter().enumerate() {
            let y0 = origin.y + r as f32 * self.row_pitch;
            for (col, &mask) in row.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                let x0 = origin.x + col as f32 * c;
                match mask {
                    0x0F => fill(egui::Rect::from_min_size(egui::pos2(x0, y0), egui::vec2(c, c))),
                    0x03 => fill(egui::Rect::from_min_size(egui::pos2(x0, y0), egui::vec2(c, h))),
                    0x0C => {
                        fill(egui::Rect::from_min_size(egui::pos2(x0, y0 + h), egui::vec2(c, h)))
                    }
                    0x05 => fill(egui::Rect::from_min_size(egui::pos2(x0, y0), egui::vec2(h, c))),
                    0x0A => {
                        fill(egui::Rect::from_min_size(egui::pos2(x0 + h, y0), egui::vec2(h, c)))
                    }
                    _ => {
                        if mask & 0x01 != 0 {
                            fill(egui::Rect::from_min_size(egui::pos2(x0, y0), egui::vec2(h, h)));
                        }
                        if mask & 0x02 != 0 {
                            fill(egui::Rect::from_min_size(
                                egui::pos2(x0 + h, y0),
                                egui::vec2(h, h),
                            ));
                        }
                        if mask & 0x04 != 0 {
                            fill(egui::Rect::from_min_size(
                                egui::pos2(x0, y0 + h),
                                egui::vec2(h, h),
                            ));
                        }
                        if mask & 0x08 != 0 {
                            fill(egui::Rect::from_min_size(
                                egui::pos2(x0 + h, y0 + h),
                                egui::vec2(h, h),
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn quadrant_mask(ch: char) -> Option<u8> {
    Some(match ch {
        '\u{3000}' => 0x00,
        '▘' => 0x01,
        '▝' => 0x02,
        '▀' => 0x03,
        '▖' => 0x04,
        '▌' => 0x05,
        '▞' => 0x06,
        '▛' => 0x07,
        '▗' => 0x08,
        '▚' => 0x09,
        '▐' => 0x0A,
        '▜' => 0x0B,
        '▄' => 0x0C,
        '▙' => 0x0D,
        '▟' => 0x0E,
        '█' => 0x0F,
        _ => return None,
    })
}
