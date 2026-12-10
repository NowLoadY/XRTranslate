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
            let x0 = b.x_min.clamp(0.0, wf);
            let y0 = b.y_min.clamp(0.0, hf);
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

/// Parse VLM output in `[x1,y1,x2,y2] text` format (coordinates in 0..1000).
/// Gracefully falls back to evenly spaced vertical blocks if the model returned
/// plain text without coordinates.
pub(super) fn parse_vlm_spatial_blocks(raw: &str, w: u32, h: u32) -> Vec<RawTextBlock> {
    let cleaned = strip_code_fences(raw);
    if cleaned.is_empty() {
        return Vec::new();
    }
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;

    let mut grounded = Vec::new();
    let mut plain_lines = Vec::new();

    for line in cleaned.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((coords, text)) = parse_bracket_coords(line) {
            let text = text.trim();
            if !text.is_empty() {
                let (x1, y1, x2, y2) = coords;
                let (lx, rx) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
                let (ty, by) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
                grounded.push(RawTextBlock {
                    x_min: (lx / 1000.0).clamp(0.0, 1.0) * wf,
                    y_min: (ty / 1000.0).clamp(0.0, 1.0) * hf,
                    x_max: (rx / 1000.0).clamp(0.0, 1.0) * wf,
                    y_max: (by / 1000.0).clamp(0.0, 1.0) * hf,
                    text: text.to_owned(),
                });
                continue;
            }
        }
        plain_lines.push(line.to_owned());
    }

    if !grounded.is_empty() {
        return grounded;
    }

    let count = plain_lines.len().max(1) as f32;
    let slot_h = (hf / count).min(hf);
    plain_lines
        .into_iter()
        .enumerate()
        .map(|(idx, text)| {
            let y0 = (idx as f32 * slot_h).clamp(0.0, hf - 1.0);
            let y1 = ((idx as f32 + 1.0) * slot_h - 4.0).clamp(y0 + 1.0, hf);
            RawTextBlock {
                x_min: wf * 0.04,
                y_min: y0,
                x_max: wf * 0.96,
                y_max: y1,
                text,
            }
        })
        .collect()
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let body = rest.find('\n').map_or(rest, |idx| &rest[idx + 1..]);
        if let Some(inner) = body.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

fn parse_bracket_coords(line: &str) -> Option<((f32, f32, f32, f32), &str)> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    let inside = &rest[..end];
    let after = &rest[end + 1..];
    let nums: Vec<f32> = inside
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() != 4 {
        return None;
    }
    let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
    if [x1, y1, x2, y2].iter().any(|v| !v.is_finite() || *v < 0.0 || *v > 1000.0) {
        return None;
    }
    Some(((x1, y1, x2, y2), after))
}
