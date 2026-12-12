use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "u8")]
pub struct OverlayOpacity(u8);
impl OverlayOpacity {
    pub fn percent(self) -> u8 {
        self.0
    }
}
impl From<u8> for OverlayOpacity {
    fn from(percent: u8) -> Self {
        Self(percent.clamp(10, 100))
    }
}
impl Default for OverlayOpacity {
    fn default() -> Self {
        Self(100)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayState {
    pub font_size: u32,
    pub max_items: usize,
    pub visible_entries: Vec<OverlayEntry>,
    pub partial_text: Option<String>,
    pub vad_active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayEntry {
    pub source: String,
    pub translated: String,
    pub live: bool,
    pub vad_active: bool,
}

pub use xrtranslate_client_core::screen_text::ScreenTextState as OcrOverlayState;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuickTranslationState {
    pub id: String,
    pub source: String,
    pub translated: String,
    pub source_lang: String,
    pub target_lang: String,
    pub targets: Vec<String>,
    pub busy: bool,
    pub error: Option<String>,
    pub can_save: bool,
    pub saving: bool,
    pub folders: Vec<crate::history::archive::vocabulary::Folder>,
    pub save_error: Option<String>,
    pub copy_count: u64,
    pub copy_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum QuickTranslationAction {
    Target(String),
    Folders,
    Save(i64),
    Copy,
    Retry,
    Close,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayControls {
    pub translation_enabled: bool,
    pub microphone_enabled: Option<bool>,
    pub system_audio_enabled: Option<bool>,
    pub ocr_enabled: Option<bool>,
    #[serde(default)]
    pub ocr_paused: bool,
    #[serde(default)]
    pub ocr_always_show: bool,
    #[serde(default)]
    pub auto_input_available: bool,
    #[serde(default)]
    pub auto_input_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposerState {
    pub text: xrtranslate_client_core::services::TextState,
    pub source_language: String,
    pub target_language: String,
    pub languages: xrtranslate_engine::language::LanguageCapabilities,
}

/// Screen coordinates use physical pixels, including negative monitor origins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OverlayCommand {
    Opacity(OverlayOpacity),
    Language(crate::i18n::UiLanguage),
    Controls(OverlayControls),
    Composer(ComposerState),
    Subtitles(OverlayState),
    Ocr(Option<OcrOverlayState>),
    Companion(crate::ui::components::avatar::Presentation),
    QuickTranslation(QuickTranslationState),
    Hide,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OverlayEvent {
    Opacity(OverlayOpacity),
    TranslationEnabled(bool),
    MicrophoneEnabled(bool),
    SystemAudioEnabled(bool),
    AutoInputEnabled(bool),
    Text(xrtranslate_client_core::services::TextAction),
    CloseRequested,
    Failed(String),
    OcrEnabled(bool),
    OcrPaused(bool),
    OcrAlwaysShow(bool),
    InlineRegions(Vec<OverlayRegion>),
    RegionChanging,
    RegionChanged(OverlayRegion),
    ResultChanging,
    ResultRegionChanged(Option<OverlayRegion>),
    CompanionDetached(bool),
    ControllerRegionChanged(Option<OverlayRegion>),
    CopyText(String),
    QuickTranslation {
        id: String,
        action: QuickTranslationAction,
    },
}
