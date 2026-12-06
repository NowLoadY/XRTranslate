//! Hardware-agnostic HTTP contract for spatial region & sign/poster vision translation.

use serde::{Deserialize, Serialize};

pub const MAX_VISION_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_VISION_ENCODED_CHARS: usize = MAX_VISION_IMAGE_BYTES.div_ceil(3) * 4 + 64;
pub const MAX_VISION_OCR_BLOCKS: usize = 64;

/// Normalized 2D rectangle inside an image or camera frame (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl NormalizedRect {
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.x >= 0.0
            && self.y >= 0.0
            && self.width > 0.0
            && self.height > 0.0
            && (self.x + self.width) <= 1.001
            && (self.y + self.height) <= 1.001
    }

    pub fn clamped(self) -> Self {
        let x = self.x.clamp(0.0, 0.999);
        let y = self.y.clamp(0.0, 0.999);
        let max_w = (1.0 - x).max(0.001);
        let max_h = (1.0 - y).max(0.001);
        Self {
            x,
            y,
            width: self.width.clamp(0.001, max_w),
            height: self.height.clamp(0.001, max_h),
        }
    }
}

/// Optional device-side OCR block sent as fallback or pre-extracted text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisionSourceBlock {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<NormalizedRect>,
}

/// Request payload for `POST /vision/translate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisionTranslateRequest {
    #[serde(default)]
    pub source_lang: String,
    #[serde(default)]
    pub target_lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_data_url: Option<String>,
    #[serde(default)]
    pub ocr_blocks: Vec<VisionSourceBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_hint: Option<String>,
}

impl VisionTranslateRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        let has_image = match self.image_data_url.as_deref() {
            Some(url) => {
                let (prefix, data) = url
                    .split_once(',')
                    .ok_or("image_data_url must be a valid base64 data URL")?;
                if !matches!(
                    prefix,
                    "data:image/jpeg;base64" | "data:image/png;base64" | "data:image/webp;base64"
                ) || data.is_empty()
                {
                    return Err("image_data_url must supply non-empty JPEG, PNG, or WebP base64");
                }
                if data.len() > MAX_VISION_ENCODED_CHARS {
                    return Err("image_data_url exceeds 8 MiB encoded limit");
                }
                true
            }
            None => false,
        };

        if self.ocr_blocks.len() > MAX_VISION_OCR_BLOCKS {
            return Err("Too many OCR blocks in request");
        }
        for block in &self.ocr_blocks {
            if let Some(bbox) = block.bbox
                && !bbox.is_valid()
            {
                return Err("OCR block bbox must stay within normalized 0..1 coordinates");
            }
        }
        let has_ocr = self
            .ocr_blocks
            .iter()
            .any(|block| !block.text.trim().is_empty());

        if !has_image && !has_ocr {
            return Err("Supply image_data_url or at least one non-empty ocr_blocks entry");
        }
        Ok(())
    }
}

/// One translated line or region returned for spatial sign/poster cards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisionTranslatedBlock {
    pub source_text: String,
    pub translated_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<NormalizedRect>,
}

/// Response payload returned by `POST /vision/translate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisionTranslateResponse {
    pub title: String,
    pub translated_summary: String,
    #[serde(default)]
    pub blocks: Vec<VisionTranslatedBlock>,
    pub mode_used: String,
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_image_or_ocr_blocks_requirement() {
        let empty = VisionTranslateRequest {
            source_lang: "auto".into(),
            target_lang: "zh".into(),
            image_data_url: None,
            ocr_blocks: Vec::new(),
            context_hint: None,
        };
        assert!(empty.validate().is_err());

        let with_image = VisionTranslateRequest {
            source_lang: "en".into(),
            target_lang: "zh".into(),
            image_data_url: Some("data:image/jpeg;base64,/9j/4AAQ".into()),
            ocr_blocks: Vec::new(),
            context_hint: Some("Exit sign".into()),
        };
        assert!(with_image.validate().is_ok());

        let with_ocr = VisionTranslateRequest {
            source_lang: "ja".into(),
            target_lang: "zh".into(),
            image_data_url: None,
            ocr_blocks: vec![VisionSourceBlock {
                text: "非常口".into(),
                bbox: Some(NormalizedRect {
                    x: 0.1,
                    y: 0.2,
                    width: 0.4,
                    height: 0.15,
                }),
            }],
            context_hint: None,
        };
        assert!(with_ocr.validate().is_ok());
    }

    #[test]
    fn vision_response_round_trips_json() {
        let resp = VisionTranslateResponse {
            title: "安全出口".into(),
            translated_summary: "紧急出口方向：向右前方 15 米".into(),
            blocks: vec![VisionTranslatedBlock {
                source_text: "EMERGENCY EXIT".into(),
                translated_text: "安全出口".into(),
                bbox: Some(NormalizedRect {
                    x: 0.05,
                    y: 0.1,
                    width: 0.8,
                    height: 0.25,
                }),
            }],
            mode_used: "vlm_image".into(),
            elapsed_ms: 145,
        };
        let encoded = serde_json::to_string(&resp).unwrap();
        let decoded: VisionTranslateResponse = serde_json::from_str(&encoded).unwrap();
        assert_eq!(resp, decoded);
    }
}
