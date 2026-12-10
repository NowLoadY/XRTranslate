use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use super::layout::{self, RawTextBlock};
use image::RgbImage;
use oar_ocr::{
    core::config::OrtSessionConfig,
    domain::tasks::{TextDetectionConfig, TextRecognitionConfig},
    oarocr::{OAROCR, OAROCRBuilder},
    processors::LimitType,
};
use serde::Deserialize;
use xrtranslate_client_core::screen_text::ScreenTextBlock;

pub(super) struct OnnxOcr(OAROCR);

impl OnnxOcr {
    pub(super) fn load(
        runtime: &Path,
        detection: &Path,
        recognition: &Path,
        model_config: &Path,
    ) -> Result<Self, String> {
        initialize_runtime(runtime)?;
        let config: RecognitionConfig = serde_yaml_ng::from_slice(
            &std::fs::read(model_config).map_err(|error| error.to_string())?,
        )
        .map_err(|error| format!("Cannot read OCR character dictionary: {error}"))?;
        if config.post_process.character_dict.is_empty() {
            return Err("OCR character dictionary is empty.".into());
        }
        let cores = std::thread::available_parallelism().map_or(2, usize::from);
        // Leave CPU capacity for live audio, translation, and the interface.
        let threads = (cores / 2).clamp(1, 4);
        OAROCRBuilder::new(detection, recognition, model_config)
            .character_dict_content(config.post_process.character_dict.join("\n"))
            .ort_session(OrtSessionConfig::new().with_intra_threads(threads))
            .text_detection_config(TextDetectionConfig {
                score_threshold: 0.2,
                box_threshold: 0.45,
                unclip_ratio: 1.4,
                max_candidates: 3000,
                limit_side_len: Some(1536),
                limit_type: Some(LimitType::Max),
                max_side_len: Some(4096),
            })
            .text_recognition_config(TextRecognitionConfig {
                score_threshold: 0.5,
            })
            .build()
            .map(Self)
            .map_err(|error| format!("Cannot load OCR model: {error}"))
    }

    pub(super) fn recognize(&self, image: RgbImage) -> Result<Vec<ScreenTextBlock>, String> {
        let (w, h) = image.dimensions();
        let (prepared, inv_scale) = prepare_image_for_ocr(image);
        let results = self
            .0
            .predict(vec![prepared])
            .map_err(|error| error.to_string())?;
        let mut blocks = Vec::new();
        for result in results {
            for region in result.text_regions {
                let Some(text) = region.text else { continue };
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                let (x_min, y_min, x_max, y_max) = bounding_rect(&region.bounding_box.points);
                blocks.push(TextBlock {
                    text: text.to_owned(),
                    x_min: x_min * inv_scale,
                    y_min: y_min * inv_scale,
                    x_max: x_max * inv_scale,
                    y_max: y_max * inv_scale,
                });
            }
        }
        let grouped = group_spatial_blocks(blocks);
        Ok(layout::finalize_spatial_blocks(grouped, w, h))
    }
}

struct TextBlock {
    text: String,
    x_min: f32,
    y_min: f32,
    x_max: f32,
    y_max: f32,
}

impl TextBlock {
    fn y_center(&self) -> f32 {
        (self.y_min + self.y_max) * 0.5
    }

    fn height(&self) -> f32 {
        (self.y_max - self.y_min).max(1.0)
    }
}

fn prepare_image_for_ocr(image: RgbImage) -> (RgbImage, f32) {
    let (w, h) = image.dimensions();
    // Upscale thin subtitle strips / small UI labels so small glyphs remain sharp
    // for text detection and recognition.
    if h > 0 && h < 96 && w > 0 && w <= 1600 {
        let scale = (112.0 / h as f32).clamp(1.25, 2.0);
        let new_w = ((w as f32) * scale).round() as u32;
        let new_h = ((h as f32) * scale).round() as u32;
        if u64::from(new_w) * u64::from(new_h) <= 4_194_304 {
            let resized = image::imageops::resize(
                &image,
                new_w.max(1),
                new_h.max(1),
                image::imageops::FilterType::Triangle,
            );
            return (resized, 1.0 / scale);
        }
    }
    (image, 1.0)
}

fn bounding_rect(points: &[oar_ocr::processors::Point]) -> (f32, f32, f32, f32) {
    let Some(first) = points.first() else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    let mut x_min = first.x;
    let mut x_max = first.x;
    let mut y_min = first.y;
    let mut y_max = first.y;
    for pt in points.iter().skip(1) {
        x_min = x_min.min(pt.x);
        x_max = x_max.max(pt.x);
        y_min = y_min.min(pt.y);
        y_max = y_max.max(pt.y);
    }
    (x_min, y_min, x_max, y_max)
}

fn is_cjk_or_fullwidth(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F // CJK symbols and punctuation
        | 0x3040..=0x309F // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0x31F0..=0x31FF // Katakana extensions
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xAC00..=0xD7AF // Hangul
        | 0xF900..=0xFAFF // CJK Compatibility
        | 0xFF00..=0xFFEF // Fullwidth forms
    )
}

/// Group OCR detections into reading-order lines, splitting widely separated
/// horizontal columns (e.g. separate UI buttons or menu columns) into distinct
/// spatial blocks, and merging closely stacked paragraph lines together.
fn group_spatial_blocks(mut blocks: Vec<TextBlock>) -> Vec<RawTextBlock> {
    if blocks.is_empty() {
        return Vec::new();
    }
    blocks.sort_by(|a, b| {
        a.y_center()
            .total_cmp(&b.y_center())
            .then_with(|| a.x_min.total_cmp(&b.x_min))
    });

    // Step 1: Cluster into visual horizontal rows.
    let mut rows: Vec<Vec<TextBlock>> = Vec::new();
    for block in blocks {
        let same_row = rows.last().is_some_and(|last_row| {
            let avg_y: f32 =
                last_row.iter().map(TextBlock::y_center).sum::<f32>() / last_row.len() as f32;
            let avg_h: f32 =
                last_row.iter().map(TextBlock::height).sum::<f32>() / last_row.len() as f32;
            let row_y_min = last_row.iter().map(|b| b.y_min).fold(f32::INFINITY, f32::min);
            let row_y_max = last_row
                .iter()
                .map(|b| b.y_max)
                .fold(f32::NEG_INFINITY, f32::max);
            let overlap = (block.y_max.min(row_y_max) - block.y_min.max(row_y_min)).max(0.0);
            let min_h = block.height().min(avg_h);
            (block.y_center() - avg_y).abs() <= avg_h * 0.55 || overlap >= min_h * 0.45
        });
        if same_row {
            rows.last_mut().unwrap().push(block);
        } else {
            rows.push(vec![block]);
        }
    }

    // Step 2: Within each row, split across large horizontal gaps so separate
    // UI labels/buttons remain independent blocks, while adjacent words join cleanly.
    let mut line_blocks: Vec<RawTextBlock> = Vec::new();
    for mut row in rows {
        row.sort_by(|a, b| a.x_min.total_cmp(&b.x_min));
        let avg_h = row.iter().map(TextBlock::height).sum::<f32>() / row.len() as f32;
        let mut current: Option<RawTextBlock> = None;
        for seg in row {
            match &mut current {
                Some(cur) if (seg.x_min - cur.x_max) <= avg_h * 2.2 => {
                    let gap = (seg.x_min - cur.x_max).max(0.0);
                    let last_ch = cur.text.chars().last();
                    let next_ch = seg.text.chars().next();
                    let needs_space = match (last_ch, next_ch) {
                        (Some(a), Some(b)) if is_cjk_or_fullwidth(a) && is_cjk_or_fullwidth(b) => {
                            gap > avg_h * 1.4
                        }
                        (Some(a), _) if matches!(a, '-' | '/' | '(' | '[') => false,
                        (_, Some(b))
                            if matches!(b, ',' | '.' | ':' | ';' | '!' | '?' | ')' | ']') =>
                        {
                            false
                        }
                        _ => true,
                    };
                    if needs_space {
                        cur.text.push(' ');
                    }
                    cur.text.push_str(&seg.text);
                    cur.x_min = cur.x_min.min(seg.x_min);
                    cur.y_min = cur.y_min.min(seg.y_min);
                    cur.x_max = cur.x_max.max(seg.x_max);
                    cur.y_max = cur.y_max.max(seg.y_max);
                }
                _ => {
                    if let Some(finished) = current.replace(RawTextBlock {
                        x_min: seg.x_min,
                        y_min: seg.y_min,
                        x_max: seg.x_max,
                        y_max: seg.y_max,
                        text: seg.text,
                    }) {
                        line_blocks.push(finished);
                    }
                }
            }
        }
        if let Some(finished) = current {
            line_blocks.push(finished);
        }
    }

    // Step 3: Merge vertically adjacent lines that clearly belong to the same
    // paragraph (similar line height, small vertical gap, horizontal overlap).
    let mut paragraphs: Vec<RawTextBlock> = Vec::new();
    for line in line_blocks {
        let lh = (line.y_max - line.y_min).max(1.0);
        let target = paragraphs.iter_mut().rev().find(|prev| {
            let ph = (prev.y_max - prev.y_min).max(1.0);
            let v_gap = line.y_min - prev.y_max;
            if v_gap < -lh * 0.3 || v_gap > lh.max(ph) * 0.85 {
                return false;
            }
            let h_overlap = (line.x_max.min(prev.x_max) - line.x_min.max(prev.x_min)).max(0.0);
            let min_w = (line.x_max - line.x_min).min(prev.x_max - prev.x_min).max(1.0);
            let left_aligned = (line.x_min - prev.x_min).abs() <= lh * 2.0;
            let height_similar = (lh / ph).clamp(0.0, 10.0) >= 0.65 && (ph / lh) >= 0.65;
            height_similar && (h_overlap >= min_w * 0.35 || left_aligned)
        });
        if let Some(prev) = target {
            let last_ch = prev.text.chars().last();
            let next_ch = line.text.chars().next();
            if let (Some(a), Some(b)) = (last_ch, next_ch) {
                if is_cjk_or_fullwidth(a) && is_cjk_or_fullwidth(b) {
                    // CJK wrapped lines join directly without breaking sentences.
                } else {
                    prev.text.push(' ');
                }
            }
            prev.text.push_str(&line.text);
            prev.x_min = prev.x_min.min(line.x_min);
            prev.y_min = prev.y_min.min(line.y_min);
            prev.x_max = prev.x_max.max(line.x_max);
            prev.y_max = prev.y_max.max(line.y_max);
        } else {
            paragraphs.push(line);
        }
    }

    paragraphs
}

#[derive(Deserialize)]
struct RecognitionConfig {
    #[serde(rename = "PostProcess")]
    post_process: CharacterDictionary,
}

#[derive(Deserialize)]
struct CharacterDictionary {
    character_dict: Vec<String>,
}

fn initialize_runtime(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("OCR runtime is missing. Complete the model setup first.".into());
    }
    static INITIALIZED: Mutex<Option<PathBuf>> = Mutex::new(None);
    let path = path.canonicalize().map_err(|error| error.to_string())?;
    let mut selected = INITIALIZED
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(selected) = selected.as_ref() {
        return if selected == &path {
            Ok(())
        } else {
            Err("Restart the application after changing the OCR runtime directory.".into())
        };
    }
    let builder = ort::init_from(&path).map_err(|error| error.to_string())?;
    if !builder.commit() {
        return Err("OCR runtime was initialized before its managed library was selected.".into());
    }
    // Only cache success, so repairing a missing/incompatible installation can
    // be retried. The packaged CPU library stays loaded for the process lifetime.
    *selected = Some(path);
    Ok(())
}
