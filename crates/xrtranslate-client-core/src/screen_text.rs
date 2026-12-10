//! Shared screen observation and presentation values.
use serde::{Deserialize, Serialize};

/// A recognized text block with normalized coordinates (`0.0..=1.0`) inside the
/// captured OCR region and its cached translation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenTextBlock {
    /// Normalized left coordinate `[0.0, 1.0]` within the captured region.
    pub x: f32,
    /// Normalized top coordinate `[0.0, 1.0]` within the captured region.
    pub y: f32,
    /// Normalized width `(0.0, 1.0]` within the captured region.
    pub width: f32,
    /// Normalized height `(0.0, 1.0]` within the captured region.
    pub height: f32,
    pub source: String,
    #[serde(default)]
    pub translated: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenTextState {
    pub source: String,
    pub status: Option<String>,
    pub busy: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub blocks: Vec<ScreenTextBlock>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum CaptureEvent {
    Busy(u64),
    Text(u64, String),
    Blocks(u64, Vec<ScreenTextBlock>),
    Idle(u64),
    Failed {
        revision: u64,
        error: String,
        fatal: bool,
    },
}

impl CaptureEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Busy(revision)
            | Self::Text(revision, _)
            | Self::Blocks(revision, _)
            | Self::Idle(revision)
            | Self::Failed { revision, .. } => *revision,
        }
    }
}
