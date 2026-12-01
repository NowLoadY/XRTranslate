//! Shared, catalog-driven model comparison widgets for onboarding.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, RichText, Stroke, StrokeKind, Vec2,
};
use xrtranslate_assets::{
    ModelAssetId, ModelAssetManifest, ModelBenchmark, ModelCapability, manifest_for,
    manifests_for_capability,
};

use crate::{
    i18n,
    runtime_install::LocalModelAvailability,
    ui::{components, theme},
};

const GIB: f64 = (1024 * 1024 * 1024) as f64;
const BLUE: Color32 = Color32::from_rgb(48, 113, 210);
const MODEL_COLORS: [Color32; 6] = [
    BLUE,
    Color32::from_rgb(13, 142, 108),
    Color32::from_rgb(137, 91, 183),
    Color32::from_rgb(196, 112, 41),
    Color32::from_rgb(178, 72, 108),
    Color32::from_rgb(28, 132, 159),
];

fn capability_segment_color(capability: ModelCapability, fallback_index: usize) -> Color32 {
    match capability {
        ModelCapability::Asr => Color32::from_rgb(59, 130, 246),
        ModelCapability::Translation => Color32::from_rgb(16, 185, 129),
        ModelCapability::Tts => Color32::from_rgb(244, 63, 94),
        ModelCapability::Ocr => Color32::from_rgb(139, 92, 246),
        _ => MODEL_COLORS[fallback_index % MODEL_COLORS.len()],
    }
}

#[derive(Clone, Copy)]
enum ChartKind {
    Benchmark {
        benchmark: &'static str,
        source_metric: &'static str,
        display_metric: &'static str,
        score: fn(f32) -> f32,
    },
    TranslationComposite,
}

#[derive(Clone, Copy)]
struct ChartSpec {
    kind: ChartKind,
}

impl ChartSpec {
    fn for_capability(capability: ModelCapability) -> Option<Self> {
        match capability {
            ModelCapability::Asr => Some(Self {
                kind: ChartKind::Benchmark {
                    benchmark: "AMI",
                    source_metric: "WER",
                    display_metric: "100 − WER (%)",
                    score: |value| 100.0 - value,
                },
            }),
            ModelCapability::Translation => Some(Self {
                kind: ChartKind::TranslationComposite,
            }),
            ModelCapability::Tts
            | ModelCapability::Ocr
            | ModelCapability::SourceSeparation
            | ModelCapability::NoiseSuppression => None,
        }
    }

    fn display_metric(self, language: i18n::UiLanguage) -> &'static str {
        match self.kind {
            ChartKind::Benchmark { display_metric, .. } => display_metric,
            ChartKind::TranslationComposite => i18n::tr(language, "Composite score"),
        }
    }

    fn subtitle(self, language: i18n::UiLanguage) -> &'static str {
        match self.kind {
            ChartKind::Benchmark { benchmark, .. } => benchmark,
            ChartKind::TranslationComposite => i18n::tr(language, "Composite score"),
        }
    }

    fn is_asr(self) -> bool {
        matches!(self.kind, ChartKind::Benchmark { source_metric: "WER", .. })
    }

    fn benchmark(self, model: &ModelAssetManifest) -> Option<ModelBenchmark> {
        match self.kind {
            ChartKind::Benchmark {
                benchmark,
                source_metric,
                ..
            } => model.benchmark.filter(|result| {
                result.benchmark == benchmark && result.metric == source_metric
            }),
            ChartKind::TranslationComposite => model.benchmark,
        }
    }

    fn value(self, model: &ModelAssetManifest) -> Option<f32> {
        match self.kind {
            ChartKind::Benchmark { score, .. } => self
                .benchmark(model)
                .map(|result| score(result.score_centipercent as f32 / 100.0)),
            ChartKind::TranslationComposite => model
                .translation_score()
                .map(|score| f32::from(score.as_percent())),
        }
    }
}

/// Persistent compute-resource indicator bar showing device selector, per-model
/// segmented usage, and remaining memory headroom across onboarding steps.
pub(super) fn vram_budget(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    availability: &LocalModelAvailability,
    selected_assets: &[ModelAssetId],
) -> Option<String> {
    let (gpu, capacity) = match availability {
        LocalModelAvailability::Available {
            gpu, memory_bytes, ..
        }
        | LocalModelAvailability::InsufficientVram {
            gpu, memory_bytes, ..
        } => (gpu.as_str(), *memory_bytes),
        LocalModelAvailability::Cpu {
            available_memory_bytes,
            ..
        } => ("CPU · RAM", *available_memory_bytes),
        LocalModelAvailability::Detecting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(i18n::tr(language, "Detecting GPU…"))
                        .size(11.5)
                        .color(theme::text_weak()),
                );
            });
            return None;
        }
        LocalModelAvailability::Unavailable(_) => return None,
    };
    let mut models = Vec::new();
    for id in selected_assets {
        if !models
            .iter()
            .any(|model: &&ModelAssetManifest| model.id == *id)
        {
            models.push(manifest_for(*id));
        }
    }
    let estimated: u64 = models.iter().map(|model| model.estimated_vram_bytes).sum();
    let memory_fit = crate::ui::pages::onboarding::recommendations::evaluate_memory_fit(
        capacity,
        estimated,
        availability.is_cpu(),
    );
    let over = memory_fit == crate::ui::pages::onboarding::recommendations::MemoryFit::Exceeds;
    let tight = memory_fit == crate::ui::pages::onboarding::recommendations::MemoryFit::Tight;
    let remaining = capacity.saturating_sub(estimated);
    let excess = estimated.saturating_sub(capacity);
    let dark = ui.visuals().dark_mode;
    let track_fill = if dark {
        Color32::from_rgb(42, 52, 65)
    } else {
        Color32::from_rgb(221, 228, 238)
    };
    let track_stroke = if over {
        Color32::from_rgb(185, 54, 48)
    } else if tight {
        Color32::from_rgb(205, 112, 32)
    } else if dark {
        theme::border()
    } else {
        Color32::from_rgb(100, 116, 139)
    };
    let primary_text = if over {
        format!(
            "{} {:.1} GiB",
            i18n::tr(language, "Over budget by ≈"),
            excess as f64 / GIB
        )
    } else {
        format!(
            "{} {:.1} GiB",
            i18n::tr(language, "Remaining ≈"),
            remaining as f64 / GIB
        )
    };
    let ratio_text = format!(
        "· {:.1} / {:.1} GiB",
        estimated as f64 / GIB,
        capacity as f64 / GIB
    );
    let summary_width = egui::WidgetText::from(RichText::new(&primary_text).size(11.5).strong())
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Body,
        )
        .size()
        .x
        + egui::WidgetText::from(RichText::new(&ratio_text).size(11.5))
            .into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                f32::INFINITY,
                egui::TextStyle::Body,
            )
            .size()
            .x
        + 24.0;

    let mut selected_gpu_changed = None;
    let mut bar_drawn_inline = false;
    let mut summary_drawn_inline = false;
    let row_width = ui.available_width();

    let draw_bar = |ui: &mut egui::Ui, bar_width: f32| {
        let (bar, bar_resp) =
            ui.allocate_exact_size(Vec2::new(bar_width, 16.0), egui::Sense::hover());
        let painter = ui.painter_at(bar);
        let radius = CornerRadius::same(5);
        painter.rect_filled(bar, radius, track_fill);

        let mut left = bar.left();
        for (index, model) in models.iter().enumerate() {
            if capacity == 0 || model.estimated_vram_bytes == 0 || left >= bar.right() {
                continue;
            }
            let width = bar.width() * model.estimated_vram_bytes as f32 / capacity as f32;
            let segment = egui::Rect::from_min_max(
                egui::pos2(left, bar.top()),
                egui::pos2((left + width).min(bar.right()), bar.bottom()),
            );
            let seg_color = capability_segment_color(model.capability, index);
            painter.rect_filled(segment, 0.0, seg_color);
            if index > 0 && segment.left() > bar.left() {
                painter.line_segment(
                    [
                        egui::pos2(segment.left(), bar.top()),
                        egui::pos2(segment.left(), bar.bottom()),
                    ],
                    Stroke::new(1.0, track_fill),
                );
            }
            if segment.width() >= 20.0 {
                painter.text(
                    segment.center(),
                    Align2::CENTER_CENTER,
                    compact_gib(model.estimated_vram_bytes),
                    FontId::proportional(10.0),
                    Color32::WHITE,
                );
            }
            ui.interact(
                segment,
                ui.make_persistent_id(("vram_segment", model.id)),
                egui::Sense::hover(),
            )
            .on_hover_text(format!(
                "{} · {:.2} GiB\n{}",
                model.label,
                model.estimated_vram_bytes as f64 / GIB,
                i18n::tr(
                    language,
                    "Estimated model memory includes weights and runtime overhead; actual use varies with context and concurrent workloads."
                ),
            ));
            left = segment.right();
        }
        painter.rect_stroke(
            bar,
            radius,
            Stroke::new(1.0, track_stroke),
            StrokeKind::Inside,
        );
        bar_resp.on_hover_text(i18n::tr(
            language,
            "Estimated model memory includes weights and runtime overhead; actual use varies with context and concurrent workloads.",
        ));
    };

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let available_gpus = availability.available_gpus();
        let ram = availability.cpu_memory_bytes();
        if available_gpus.len() + usize::from(ram > 0) > 1 {
            components::combobox_ui(ui, "vram_budget_gpu_select", gpu, |ui| {
                for dev in available_gpus {
                    let text = format!("{} · {:.1} GiB", dev.name, dev.memory_bytes as f64 / GIB);
                    let is_selected = dev.name == gpu;
                    if components::selectable_label(ui, is_selected, text).clicked() && !is_selected
                    {
                        selected_gpu_changed = Some(dev.name.clone());
                    }
                }
                if ram > 0 {
                    let cpu_label = format!("CPU · RAM · {:.1} GiB", ram as f64 / GIB);
                    if components::selectable_label(ui, availability.is_cpu(), cpu_label).clicked()
                        && !availability.is_cpu()
                    {
                        selected_gpu_changed = Some(crate::runtime_install::CPU_DEVICE.to_owned());
                    }
                }
            });
        } else {
            ui.label(
                RichText::new(gpu)
                    .size(12.0)
                    .strong()
                    .color(theme::text_strong()),
            );
        }

        let after_device = ui.available_width();
        if after_device >= 140.0 {
            bar_drawn_inline = true;
            summary_drawn_inline = after_device >= summary_width + 150.0;
            let bar_width = if summary_drawn_inline {
                (after_device - summary_width - 10.0).clamp(140.0, 380.0)
            } else {
                after_device.min(380.0)
            };
            draw_bar(ui, bar_width);

            if summary_drawn_inline {
                render_vram_summary_labels(
                    ui,
                    language,
                    over,
                    tight,
                    &primary_text,
                    &ratio_text,
                );
            }
        }
    });

    if !bar_drawn_inline {
        ui.add_space(4.0);
        draw_bar(ui, row_width.clamp(120.0, 380.0));
    }

    if !summary_drawn_inline {
        ui.add_space(2.0);
        ui.with_layout(
            Layout::left_to_right(Align::Center).with_main_wrap(true),
            |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 2.0);
                render_vram_summary_labels(ui, language, over, tight, &primary_text, &ratio_text);
            },
        );
    }

    selected_gpu_changed
}

fn render_vram_summary_labels(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    over: bool,
    tight: bool,
    primary_text: &str,
    ratio_text: &str,
) {
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    if over {
        ui.label(
            RichText::new(primary_text)
                .size(11.5)
                .strong()
                .color(Color32::from_rgb(185, 54, 48)),
        );
    } else {
        let color = if tight {
            Color32::from_rgb(205, 112, 32)
        } else {
            Color32::from_rgb(16, 150, 110)
        };
        let label = ui.label(RichText::new(primary_text).size(11.5).strong().color(color));
        if tight {
            label.on_hover_text(i18n::tr(
                language,
                "Leaves limited headroom for games or VR alongside XRTranslate.",
            ));
        }
    }
    ui.label(
        RichText::new(ratio_text)
            .size(11.5)
            .color(theme::text_weak()),
    );
}

fn compact_gib(bytes: u64) -> String {
    let value = format!("{:.2}", bytes as f64 / GIB);
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub(super) fn model_chart(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    capability: ModelCapability,
    selected: Option<ModelAssetId>,
) {
    let models: Vec<_> = manifests_for_capability(capability).collect();
    if models.is_empty() {
        return;
    }
    let Some(spec) = ChartSpec::for_capability(capability) else {
        return;
    };
    ui.label(
        RichText::new(format!(
            "{} · {}",
            i18n::tr(language, "Local model reference"),
            spec.display_metric(language)
        ))
        .size(12.0)
        .strong()
        .color(theme::text_strong()),
    );
    ui.horizontal_wrapped(|ui| {
        if spec.is_asr() {
            ui.label(RichText::new(spec.subtitle(language)).size(10.5).weak());
        }
        ui.label(
            RichText::new(format!("↑ {}", i18n::tr(language, "Higher is better")))
                .size(10.5)
                .weak(),
        );
    });
    ui.add_space(4.0);
    draw_plot(ui, language, &models, selected, spec);
}

fn draw_plot(
    ui: &mut egui::Ui,
    language: i18n::UiLanguage,
    models: &[&ModelAssetManifest],
    selected: Option<ModelAssetId>,
    spec: ChartSpec,
) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 168.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let plot = egui::Rect::from_min_max(
        rect.min + Vec2::new(32.0, 8.0),
        rect.max - Vec2::new(16.0, 44.0),
    );
    let dark = ui.visuals().dark_mode;
    let ink = ui.visuals().weak_text_color();
    let fill = if dark {
        Color32::from_rgb(35, 45, 54)
    } else if spec.is_asr() {
        Color32::from_rgb(236, 243, 255)
    } else {
        Color32::from_rgb(234, 247, 240)
    };
    let guide = if dark {
        Color32::from_rgb(77, 91, 104)
    } else {
        Color32::from_rgb(198, 211, 222)
    };
    painter.rect_filled(plot.expand(7.0), 14.0, fill);
    let max_parameters = models
        .iter()
        .filter(|model| spec.value(model).is_some())
        .filter_map(|m| m.parameters_millions)
        .max()
        .unwrap_or(1000) as f32
        / 1000.0;
    let x_max = (max_parameters / 2.0).ceil().max(1.0) * 2.0;
    let scores: Vec<f32> = models
        .iter()
        .filter_map(|model| spec.value(model))
        .collect();
    let min_score = scores.iter().copied().reduce(f32::min).unwrap_or(70.0);
    let max_score = scores.iter().copied().reduce(f32::max).unwrap_or(90.0);
    let y_min = ((min_score - 3.0) / 5.0).floor() * 5.0;
    let y_max = ((max_score + 3.0) / 5.0).ceil() * 5.0;
    for i in 0..=2 {
        let y = egui::lerp(plot.bottom()..=plot.top(), i as f32 / 2.0);
        painter.extend(egui::Shape::dashed_line(
            &[egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)],
            Stroke::new(1.0, guide),
            3.0,
            5.0,
        ));
        painter.text(
            egui::pos2(plot.left() - 11.0, y),
            Align2::RIGHT_CENTER,
            format!("{:.0}", y_min + (y_max - y_min) * i as f32 / 2.0),
            FontId::proportional(10.0),
            ink,
        );
        let x = egui::lerp(plot.left()..=plot.right(), i as f32 / 2.0);
        painter.text(
            egui::pos2(x, plot.bottom() + 9.0),
            Align2::CENTER_TOP,
            format!("{:.0}", x_max * i as f32 / 2.0),
            FontId::proportional(10.0),
            ink,
        );
    }
    painter.text(
        egui::pos2(plot.center().x, rect.bottom() - 1.0),
        Align2::CENTER_BOTTOM,
        i18n::tr(language, "Parameters (B)"),
        FontId::proportional(10.0),
        ink,
    );
    for (index, model) in models.iter().enumerate() {
        let (Some(parameters), Some(percent)) = (model.parameters_millions, spec.value(model))
        else {
            continue;
        };
        let x = egui::lerp(
            plot.left()..=plot.right(),
            (parameters as f32 / 1000.0 / x_max).clamp(0.0, 1.0),
        );
        let y = egui::lerp(
            plot.bottom()..=plot.top(),
            ((percent - y_min) / (y_max - y_min)).clamp(0.0, 1.0),
        );
        let point = egui::pos2(x, y);
        let response = ui.interact(
            egui::Rect::from_center_size(point, Vec2::splat(20.0)),
            ui.make_persistent_id(("model_chart_point", model.id)),
            egui::Sense::hover(),
        );
        let active = selected == Some(model.id) || response.hovered();
        let color = MODEL_COLORS[index % MODEL_COLORS.len()];
        if active {
            painter.circle_filled(point, 11.0, color.gamma_multiply(0.16));
        }
        painter.circle_filled(point, if active { 6.0 } else { 4.5 }, color);
        if selected == Some(model.id) {
            painter.circle_stroke(point, 8.0, Stroke::new(1.5, color));
            painter.circle_filled(point, 2.0, Color32::WHITE);
        }
        response.on_hover_ui(|ui| {
            ui.set_max_width(300.0);
            ui.label(RichText::new(model.label).strong());
            ui.label(format!(
                "{}: {percent:.0}%",
                spec.display_metric(language)
            ));
            ui.label(format!(
                "{}: {:.2}",
                i18n::tr(language, "Parameters (B)"),
                parameters as f32 / 1000.0
            ));
            if let Some(result) = spec.benchmark(model) {
                if !spec.is_asr() {
                    ui.label(format!(
                        "{} ({}): {:.2}",
                        result.benchmark,
                        result.metric,
                        result.score_centipercent as f32 / 100.0
                    ));
                }
                ui.label(
                    RichText::new(i18n::tr(language, result.note))
                        .small()
                        .weak(),
                );
                ui.hyperlink_to(
                    i18n::tr(language, "View benchmark source"),
                    result.source_url,
                );
            }
        });
    }
}
