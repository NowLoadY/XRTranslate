use crate::audio::InputDevice;
use crate::i18n::UiLanguage;
use crate::ui::{Page, theme::UiTheme};
use serde::{Deserialize, Serialize};
use std::path::Path;
use xrtranslate_prompt::PromptTemplateLibrary;

pub use xrtranslate_client_core::recognition::{
    CaptureSource, DEFAULT_PAUSE_TOLERANCE, RecognitionSettings, default_background_noise,
    default_pause_tolerance,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ClientSettings {
    #[serde(default)]
    pub capture_source: CaptureSource,
    #[serde(default)]
    pub selected_device_id: String,
    #[serde(default)]
    pub selected_loopback_device_id: String,
    #[serde(default = "default_background_noise")]
    pub background_noise: f32,
    #[serde(default = "default_pause_tolerance")]
    pub pause_tolerance: f32,
    #[serde(default)]
    pub continuous_recognition: bool,
    #[serde(default)]
    pub microphone_recognition: RecognitionSettings,
    #[serde(default)]
    pub loopback_recognition: RecognitionSettings,
    #[serde(default = "default_source_lang")]
    pub source_lang: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_target_lang: Option<String>,
    #[serde(default)]
    pub asr_only: bool,
    #[serde(default)]
    pub save_translation_history: bool,
    #[serde(default)]
    pub quick_translation: crate::desktop_shortcut::Settings,
    #[serde(default)]
    pub history_display: crate::ui::pages::translation::history::HistoryDisplay,
    #[serde(default = "default_true")]
    pub denoise_enabled: bool,
    #[serde(default)]
    pub tts_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microphone_clone_state: Option<xrtranslate_protocol::VoiceCloneState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loopback_clone_state: Option<xrtranslate_protocol::VoiceCloneState>,
    #[serde(default, alias = "mute_self_pauses_translation")]
    pub microphone_sync_enabled: bool,
    #[serde(default = "default_ui_language")]
    pub ui_language: UiLanguage,
    #[serde(default)]
    pub ui_theme: UiTheme,
    #[serde(default = "default_true")]
    pub window_transparency: bool,
    #[serde(default)]
    pub background_settings: crate::ui::background::BackgroundSettings,
    #[serde(default)]
    pub avatar_appearance: crate::ui::components::avatar::Appearance,
    #[serde(default = "default_true")]
    pub first_run: bool,
    #[serde(default)]
    pub model_defaults_initialized: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub onboarding_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboarding_target_lang: Option<String>,
    #[serde(default = "default_server_url")]
    pub server_url: String,
    #[serde(default)]
    pub download_proxy_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_use_mirror: Option<bool>,
    #[serde(default)]
    pub update_channel: UpdateChannel,
    #[serde(default)]
    pub active_page: Page,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default)]
    pub usage_guidelines_accepted: bool,
    #[serde(default = "default_true")]
    pub floating_subtitles_enabled: bool,
    #[serde(default)]
    pub floating_opacity: crate::overlay_ipc::OverlayOpacity,
    #[serde(default = "default_floating_max_count")]
    pub floating_subtitles_max_count: usize,
    #[serde(default = "default_floating_font_size")]
    pub floating_subtitles_font_size: f64,
    #[serde(default)]
    pub ocr_always_show: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_gpu: Option<String>,
    #[serde(skip)]
    pub prompt_library: PromptTemplateLibrary,
}

fn default_source_lang() -> String {
    "auto".into()
}

fn default_target_lang() -> String {
    "zh,en".into()
}

const fn default_true() -> bool {
    true
}

fn default_server_url() -> String {
    "ws://127.0.0.1:7654/ws".into()
}

fn default_ui_language() -> UiLanguage {
    UiLanguage::detect_system_language()
}

fn default_floating_max_count() -> usize {
    5
}

fn default_floating_font_size() -> f64 {
    14.0
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            capture_source: CaptureSource::Microphone,
            selected_device_id: String::new(),
            selected_loopback_device_id: String::new(),
            background_noise: default_background_noise(),
            pause_tolerance: default_pause_tolerance(),
            continuous_recognition: false,
            microphone_recognition: RecognitionSettings::default(),
            loopback_recognition: RecognitionSettings::default(),
            source_lang: default_source_lang(),
            target_lang: default_target_lang(),
            additional_target_lang: None,
            asr_only: false,
            history_display: Default::default(),
            save_translation_history: false,
            quick_translation: Default::default(),
            denoise_enabled: true,
            tts_enabled: false,
            microphone_clone_state: None,
            loopback_clone_state: None,
            microphone_sync_enabled: false,
            ui_language: default_ui_language(),
            ui_theme: UiTheme::default(),
            window_transparency: true,
            background_settings: crate::ui::background::BackgroundSettings::default(),
            avatar_appearance: crate::ui::components::avatar::Appearance::default(),
            first_run: true,
            model_defaults_initialized: false,
            onboarding_languages: Vec::new(),
            onboarding_target_lang: None,
            server_url: default_server_url(),
            download_proxy_url: String::new(),
            download_use_mirror: None,
            update_channel: UpdateChannel::Stable,
            active_page: Page::default(),
            sidebar_collapsed: false,
            usage_guidelines_accepted: false,
            floating_subtitles_enabled: true,
            floating_opacity: Default::default(),
            floating_subtitles_max_count: default_floating_max_count(),
            floating_subtitles_font_size: default_floating_font_size(),
            ocr_always_show: false,
            preferred_gpu: None,
            prompt_library: PromptTemplateLibrary::default(),
        }
    }
}

impl ClientSettings {
    #[must_use]
    pub fn mirror_region_for(ui_language: UiLanguage) -> xrtranslate_download::MirrorRegion {
        if ui_language == UiLanguage::Chinese
            || UiLanguage::detect_system_language() == UiLanguage::Chinese
        {
            xrtranslate_download::MirrorRegion::ChinaMainland
        } else {
            xrtranslate_download::MirrorRegion::Global
        }
    }

    #[must_use]
    pub fn effective_download_use_mirror_for(
        override_value: Option<bool>,
        ui_language: UiLanguage,
    ) -> bool {
        override_value.unwrap_or_else(|| {
            Self::mirror_region_for(ui_language)
                == xrtranslate_download::MirrorRegion::ChinaMainland
        })
    }

    #[must_use]
    pub fn effective_download_use_mirror(&self) -> bool {
        Self::effective_download_use_mirror_for(self.download_use_mirror, self.ui_language)
    }

    pub fn load(project_root: &Path) -> Self {
        let runtime_dir = xrtranslate_config::data_root(project_root).join("runtime");
        let settings_path = runtime_dir.join("rust-client-settings.json");
        let mut settings = std::fs::read_to_string(&settings_path)
            .ok()
            .and_then(|contents| serde_json::from_str::<ClientSettings>(&contents).ok())
            .unwrap_or_default();
        settings.prompt_library = PromptTemplateLibrary::load_from_dir(&runtime_dir);
        settings.migrate_recognition_settings();
        // Keep lifecycle state authoritative across development and packaged launches.
        settings.apply_app_state(project_root);
        settings.normalize_feature_dependencies();
        settings
    }

    fn apply_app_state(&mut self, project_root: &Path) {
        #[derive(Deserialize)]
        struct AppState {
            first_run: Option<bool>,
            ui_language: Option<UiLanguage>,
            usage_guidelines_accepted: Option<bool>,
            usage_guidelines_agreed: Option<bool>,
        }
        let path = xrtranslate_config::data_root(project_root)
            .join("runtime")
            .join("app_state.json");
        let Ok(contents) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(state) = serde_json::from_str::<AppState>(&contents) else {
            return;
        };
        if let Some(first_run) = state.first_run {
            self.first_run = first_run;
        }
        if self.first_run {
            self.ui_language = state
                .ui_language
                .unwrap_or_else(UiLanguage::detect_system_language);
        } else if let Some(ui_language) = state.ui_language {
            self.ui_language = ui_language;
        }
        if let Some(accepted) = state
            .usage_guidelines_accepted
            .or(state.usage_guidelines_agreed)
        {
            self.usage_guidelines_accepted = accepted;
        }
    }

    fn migrate_recognition_settings(&mut self) {
        let defaults = RecognitionSettings::default();
        if self.microphone_recognition == defaults && self.loopback_recognition == defaults {
            let legacy = RecognitionSettings {
                preprocessing: None,
                background_noise: self.background_noise,
                pause_tolerance: self.pause_tolerance,
                continuous_recognition: self.continuous_recognition,
                speaker_separation: xrtranslate_protocol::SpeakerSeparation::default(),
            };
            self.microphone_recognition = legacy.clone();
            self.loopback_recognition = legacy;
        }
    }

    /// Normalizes settings that share one user-facing feature.
    pub fn normalize_feature_dependencies(&mut self) {
        self.background_settings.normalize();
        self.background_noise = self.background_noise.clamp(0.2, 0.8);
        self.pause_tolerance = self.pause_tolerance.clamp(0.0, 1.0);
        for settings in [
            &mut self.microphone_recognition,
            &mut self.loopback_recognition,
        ] {
            settings.background_noise = settings.background_noise.clamp(0.2, 0.8);
            settings.pause_tolerance = settings.pause_tolerance.clamp(0.0, 1.0);
        }
        // Persisted preferences remain subject to feature availability.
        self.tts_enabled &=
            crate::feature_access::is_available(crate::feature_access::Feature::TtsPlayback);
        self.floating_subtitles_enabled &=
            crate::feature_access::is_available(crate::feature_access::Feature::FloatingSubtitles);
        self.microphone_sync_enabled &=
            crate::feature_access::is_available(crate::feature_access::Feature::MuteSync);
    }

    pub fn sanitize_devices(
        &mut self,
        available_mics: &[InputDevice],
        available_loopbacks: &[InputDevice],
    ) {
        self.floating_subtitles_max_count = self.floating_subtitles_max_count.clamp(1, 10);
        self.floating_subtitles_font_size = self.floating_subtitles_font_size.clamp(10.0, 24.0);

        if !self.selected_device_id.is_empty() {
            match crate::audio::matching_available_input_id(
                &self.selected_device_id,
                available_mics,
            ) {
                Some(id) => self.selected_device_id = id.to_owned(),
                None => {
                    log::warn!(
                        "Saved microphone ID '{}' is no longer available. Falling back to default.",
                        self.selected_device_id
                    );
                    self.selected_device_id.clear();
                }
            }
        }

        if !self.selected_loopback_device_id.is_empty()
            && !available_loopbacks
                .iter()
                .any(|d| d.id == self.selected_loopback_device_id)
        {
            log::warn!(
                "Saved loopback device ID '{}' is no longer available. Falling back to default.",
                self.selected_loopback_device_id
            );
            self.selected_loopback_device_id.clear();
        }

        // Loopback is a host capability. Do not leave a persisted session in a
        // source mode that this host cannot provide (Linux currently exposes
        // microphone capture but no system-audio loopback).
        if available_loopbacks.is_empty()
            && matches!(
                self.capture_source,
                CaptureSource::SystemAudio | CaptureSource::Both
            )
        {
            if !available_mics.is_empty() || self.selected_device_id.is_empty() {
                log::warn!(
                    "System-audio loopback is unavailable; falling back to microphone capture."
                );
                self.capture_source = CaptureSource::Microphone;
                self.selected_loopback_device_id.clear();
            }
        }
    }

    pub fn save(&self, project_root: &Path) -> Result<(), String> {
        let directory = xrtranslate_config::data_root(project_root).join("runtime");
        let _ = std::fs::create_dir_all(&directory);
        let path = directory.join("rust-client-settings.json");
        let normalized = self;
        // Preserve settings owned by independently installed extensions, while
        // clearing optional host-owned keys omitted by `skip_serializing_if`.
        let mut value: serde_json::Map<String, serde_json::Value> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        for key in [
            "additional_target_lang",
            "microphone_clone_state",
            "loopback_clone_state",
            "onboarding_languages",
            "onboarding_target_lang",
            "preferred_gpu",
        ] {
            value.remove(key);
        }
        let current = serde_json::to_value(&normalized).map_err(|e| e.to_string())?;
        value.extend(current.as_object().unwrap().clone());
        let contents = format!(
            "{}\n",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
        write_atomic_if_changed(&path, contents.as_bytes())?;

        self.prompt_library.save_to_dir(&directory)?;

        let app_state_path = directory.join("app_state.json");
        let mut app_state = std::fs::read_to_string(&app_state_path)
            .ok()
            .and_then(|contents| serde_json::from_str::<serde_json::Value>(&contents).ok())
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        app_state.insert("first_run".into(), serde_json::Value::Bool(self.first_run));
        app_state.insert(
            "ui_language".into(),
            serde_json::to_value(self.ui_language).map_err(|e| e.to_string())?,
        );
        app_state.insert(
            "usage_guidelines_accepted".into(),
            serde_json::Value::Bool(self.usage_guidelines_accepted),
        );
        let contents = format!(
            "{}\n",
            serde_json::to_string_pretty(&app_state).map_err(|e| e.to_string())?
        );
        write_atomic_if_changed(&app_state_path, contents.as_bytes())
    }
}

fn write_atomic_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    let staged = path.with_file_name(format!("{file_name}.tmp"));
    std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&staged, path).map_err(|e| e.to_string())
}

const SETTINGS_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(180);
const SETTINGS_MAX_DEFERRAL: std::time::Duration = std::time::Duration::from_millis(750);
const WORKER_IDLE_EXIT: std::time::Duration = std::time::Duration::from_secs(5);
const VAD_SYNC_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(120);

#[derive(Default)]
struct PersistenceState {
    pending: Option<(std::path::PathBuf, ClientSettings)>,
    first_dirty_at: Option<std::time::Instant>,
    last_dirty_at: Option<std::time::Instant>,
    scheduled_generation: u64,
    flushed_generation: u64,
    flush_now: bool,
    worker_running: bool,
}

/// Coalesces rapid UI setting mutations off the render thread and guarantees
/// atomic disk persistence on flush or shutdown without keeping an idle thread.
#[derive(Clone, Default)]
pub(crate) struct SettingsPersistence {
    inner: std::sync::Arc<(parking_lot::Mutex<PersistenceState>, parking_lot::Condvar)>,
}

impl SettingsPersistence {
    pub fn schedule(&self, project_root: std::path::PathBuf, settings: ClientSettings) {
        let now = std::time::Instant::now();
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock();
        state.pending = Some((project_root, settings));
        state.first_dirty_at.get_or_insert(now);
        state.last_dirty_at = Some(now);
        state.scheduled_generation += 1;
        if state.worker_running {
            cvar.notify_all();
            return;
        }
        state.worker_running = true;
        drop(state);

        let shared = std::sync::Arc::clone(&self.inner);
        if let Err(error) = std::thread::Builder::new()
            .name("client-settings-io".into())
            .spawn(move || run_settings_worker(shared))
        {
            log::warn!("Cannot spawn settings persistence worker ({error}); saving synchronously");
            let mut state = lock.lock();
            state.worker_running = false;
            if let Some((root, pending)) = state.pending.take() {
                state.first_dirty_at = None;
                state.last_dirty_at = None;
                let generation = state.scheduled_generation;
                drop(state);
                if let Err(err) = pending.save(&root) {
                    log::error!("Failed to save client settings: {err}");
                }
                let mut state = lock.lock();
                state.flushed_generation = state.flushed_generation.max(generation);
                cvar.notify_all();
            }
        }
    }

    pub fn flush(&self) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock();
        let target = state.scheduled_generation;
        if state.flushed_generation >= target && state.pending.is_none() {
            return;
        }
        if !state.worker_running {
            if let Some((root, pending)) = state.pending.take() {
                state.first_dirty_at = None;
                state.last_dirty_at = None;
                drop(state);
                if let Err(err) = pending.save(&root) {
                    log::error!("Failed to save client settings: {err}");
                }
                let mut state = lock.lock();
                state.flushed_generation = state.flushed_generation.max(target);
                cvar.notify_all();
            }
            return;
        }
        state.flush_now = true;
        cvar.notify_all();
        while state.flushed_generation < target && state.worker_running {
            cvar.wait(&mut state);
        }
    }
}

impl Drop for SettingsPersistence {
    fn drop(&mut self) {
        self.flush();
    }
}

fn run_settings_worker(
    shared: std::sync::Arc<(parking_lot::Mutex<PersistenceState>, parking_lot::Condvar)>,
) {
    let (lock, cvar) = &*shared;
    let mut state = lock.lock();
    loop {
        if state.pending.is_none() {
            state.flush_now = false;
            let timed_out = cvar.wait_for(&mut state, WORKER_IDLE_EXIT).timed_out();
            if state.pending.is_none() && timed_out {
                state.worker_running = false;
                cvar.notify_all();
                return;
            }
            continue;
        }

        if !state.flush_now {
            let now = std::time::Instant::now();
            let debounce_until = state.last_dirty_at.unwrap_or(now) + SETTINGS_DEBOUNCE;
            let max_until = state.first_dirty_at.unwrap_or(now) + SETTINGS_MAX_DEFERRAL;
            let deadline = debounce_until.min(max_until);
            if now < deadline {
                cvar.wait_for(&mut state, deadline - now);
                continue;
            }
        }

        let Some((root, settings)) = state.pending.take() else {
            continue;
        };
        let generation = state.scheduled_generation;
        state.first_dirty_at = None;
        state.last_dirty_at = None;
        state.flush_now = false;
        drop(state);

        if let Err(error) = settings.save(&root) {
            log::error!("Failed to save client settings: {error}");
        }

        state = lock.lock();
        state.flushed_generation = state.flushed_generation.max(generation);
        cvar.notify_all();
    }
}

#[derive(Default)]
struct VadSyncState {
    pending: Option<(u16, xrtranslate_protocol::HostVadDefaultsUpdate)>,
    last_updated_at: Option<std::time::Instant>,
    worker_running: bool,
}

/// Coalesces continuous slider drags into ordered latest-wins HTTP updates to
/// the local backend without spawning per-frame threads or Tokio runtimes.
#[derive(Default)]
pub(crate) struct VadDefaultsSync {
    inner: std::sync::Arc<(parking_lot::Mutex<VadSyncState>, parking_lot::Condvar)>,
}

impl VadDefaultsSync {
    pub fn schedule(&self, port: u16, payload: xrtranslate_protocol::HostVadDefaultsUpdate) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock();
        state.pending = Some((port, payload));
        state.last_updated_at = Some(std::time::Instant::now());
        if state.worker_running {
            cvar.notify_one();
            return;
        }
        state.worker_running = true;
        drop(state);

        let shared = std::sync::Arc::clone(&self.inner);
        if std::thread::Builder::new()
            .name("xrt-sync-vad-defaults".into())
            .spawn(move || run_vad_sync_worker(shared))
            .is_err()
        {
            lock.lock().worker_running = false;
        }
    }
}

fn run_vad_sync_worker(
    shared: std::sync::Arc<(parking_lot::Mutex<VadSyncState>, parking_lot::Condvar)>,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        shared.0.lock().worker_running = false;
        return;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(1200))
        .build()
    else {
        shared.0.lock().worker_running = false;
        return;
    };

    let (lock, cvar) = &*shared;
    let mut state = lock.lock();
    loop {
        if state.pending.is_none() {
            let timed_out = cvar.wait_for(&mut state, WORKER_IDLE_EXIT).timed_out();
            if state.pending.is_none() && timed_out {
                state.worker_running = false;
                return;
            }
            continue;
        }
        let now = std::time::Instant::now();
        let ready_at = state.last_updated_at.unwrap_or(now) + VAD_SYNC_DEBOUNCE;
        if now < ready_at {
            cvar.wait_for(&mut state, ready_at - now);
            continue;
        }
        let Some((port, payload)) = state.pending.take() else {
            continue;
        };
        drop(state);

        runtime.block_on(async {
            let _ = client
                .put(format!("http://127.0.0.1:{port}/audio/segmentation-defaults"))
                .json(&payload)
                .send()
                .await;
        });

        state = lock.lock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_persistence_coalesces_bursts_and_flushes_latest_snapshot_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let persistence = SettingsPersistence::default();
        for index in 0..20 {
            let mut settings = ClientSettings::default();
            settings.floating_subtitles_max_count = index + 1;
            settings.source_lang = format!("lang-{index}");
            persistence.schedule(dir.path().to_path_buf(), settings);
        }
        persistence.flush();

        let loaded = ClientSettings::load(dir.path());
        assert_eq!(loaded.floating_subtitles_max_count, 20);
        assert_eq!(loaded.source_lang, "lang-19");
        assert!(
            !dir.path()
                .join("runtime/rust-client-settings.json.tmp")
                .exists(),
            "atomic staging file must not remain after rename"
        );
    }
}
