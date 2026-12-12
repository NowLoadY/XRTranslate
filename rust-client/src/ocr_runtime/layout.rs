//! Spatial normalization shared by ONNX and VLM OCR runtimes.
use xrtranslate_client_core::screen_text::ScreenTextBlock;

#[derive(Debug, Clone)]
pub(super) struct RawTextBlock {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
    pub text: String,
}

/// Convert pixel-space blocks into normalized `ScreenTextBlock`s (`0.0..=1.0`).
pub(super) fn finalize_spatial_blocks(
    raw: Vec<RawTextBlock>,
    w: u32,
    h: u32,
) -> Vec<ScreenTextBlock> {
    if raw.is_empty() || w == 0 || h == 0 {
        return Vec::new();
    }
    let wf = w as f32;
    let hf = h as f32;
    raw.into_iter()
        .map(|b| {
            let x0 = b.x_min.clamp(0.0, wf - 1.0);
            let y0 = b.y_min.clamp(0.0, hf - 1.0);
            let x1 = b.x_max.clamp(x0 + 1.0, wf);
            let y1 = b.y_max.clamp(y0 + 1.0, hf);
            ScreenTextBlock {
                x: (x0 / wf).clamp(0.0, 1.0),
                y: (y0 / hf).clamp(0.0, 1.0),
                width: ((x1 - x0) / wf).clamp(0.001, 1.0),
                height: ((y1 - y0) / hf).clamp(0.001, 1.0),
                source: b.text,
                translated: String::new(),
            }
        })
        .collect()
}

/// PaddleOCR Spotting emits text followed by four normalized (x, y) corners.
pub(super) fn parse_vlm_spatial_blocks(raw: &str, w: u32, h: u32) -> Vec<RawTextBlock> {
    raw.lines()
        .filter_map(|line| {
            let (text, coords) = line.split_once("<|LOC_")?;
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            let mut values = coords.split("<|LOC_");
            let mut point = |scale: u32| {
                let value = values.next()?.split_once("|>")?.0.parse::<u16>().ok()?;
                Some(f32::from(value.min(1000)) * scale as f32 / 1000.0)
            };
            let mut block = RawTextBlock {
                x_min: w as f32,
                y_min: h as f32,
                x_max: 0.0,
                y_max: 0.0,
                text: text.to_owned(),
            };
            for _ in 0..4 {
                let x = point(w)?;
                let y = point(h)?;
                block.x_min = block.x_min.min(x);
                block.x_max = block.x_max.max(x);
                block.y_min = block.y_min.min(y);
                block.y_max = block.y_max.max(y);
            }
            (block.x_min < block.x_max && block.y_min < block.y_max).then_some(block)
        })
        .collect()
}
