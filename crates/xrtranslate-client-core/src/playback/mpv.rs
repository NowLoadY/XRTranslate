#![cfg(feature = "mpv")]

use super::{MediaBackend, PlaybackStatus};
use std::ffi::{CStr, CString};
use std::path::PathBuf;
mod encoding;
mod inspection;
mod tracks;
pub use encoding::{
    VideoAudio, VideoEncoding, decode_rgb_samples, decode_video_samples, encode_audio,
    encode_audio_review, encode_audio_volume, encode_material_audio, encode_material_picture,
    encode_still_tile, encode_video, encode_video_edit, encode_video_edit_range,
};
pub use inspection::{
    VideoProbe, capture_displayed_frame, extract_filtered_frame, extract_video_frame,
    inspect_media, inspect_media as inspect_video,
};
#[cfg(test)]
pub mod tests;

struct MpvHandle {
    handle: *mut libmpv_sys::mpv_handle,
}

unsafe impl Send for MpvHandle {}
unsafe impl Sync for MpvHandle {}

impl Drop for MpvHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                libmpv_sys::mpv_terminate_destroy(self.handle);
            }
        }
    }
}

impl MpvHandle {
    fn create() -> Result<Self, String> {
        let handle = unsafe { libmpv_sys::mpv_create() };
        if handle.is_null() {
            return Err("Failed to create MPV handle".into());
        }

        Ok(Self { handle })
    }

    fn initialize(&self) -> Result<(), String> {
        let error = unsafe { libmpv_sys::mpv_initialize(self.handle) };
        if error < 0 {
            Err(format!("mpv_initialize failed: {error}"))
        } else {
            Ok(())
        }
    }

    fn new() -> Result<Self, String> {
        let instance = Self::create()?;
        #[cfg(any(windows, target_os = "linux"))]
        instance.set_option_string("vo", "libmpv")?;
        instance.set_option_string("hwdec", "auto-safe")?;
        instance.set_option_string("keep-open", "always")?;
        instance.set_option_string("msg-level", "all=error")?;
        instance.set_option_string("input-default-bindings", "no")?;
        instance.set_option_string("input-vo-keyboard", "no")?;
        instance.set_option_string("audio-channels", "stereo")?;
        instance.set_option_string("audio-normalize-downmix", "yes")?;
        // The media timeline owns subtitles; sidecar/embedded tracks must not
        // render a second copy beneath its overlay.
        instance.set_option_string("sub-auto", "no")?;
        instance.set_option_string("sid", "no")?;
        let subtitle_style = super::SubtitleStyle::default();
        instance.set_option_string("osd-font", &subtitle_style.font)?;
        instance.set_option_string("osd-scale-by-window", "yes")?;
        instance.set_option_string("osd-font-size", &subtitle_style.size.to_string())?;
        instance.set_option_string("osd-color", &subtitle_style.rgb())?;
        instance.set_option_string("osd-border-color", "#000000")?;
        instance.set_option_string("osd-border-size", "1.5")?;
        instance.set_option_string("osd-shadow-offset", "1")?;
        instance.set_option_string("osd-align-y", "bottom")?;
        instance.set_option_string("osd-align-x", "center")?;
        instance.set_option_string("osd-margin-y", "24")?;
        instance.set_option_string("osd-margin-x", "24")?;

        // The render API never waits on the UI's graphics context for an audio
        // clock deadline. Let mpv schedule callbacks at the actual display time.
        instance.set_option_string("video-timing-offset", "0")?;
        instance.initialize()?;
        instance.observe_properties()?;

        Ok(instance)
    }

    // Export owns a separate worker/core and needs the synchronous result.
    fn command(&self, args: &[&str]) -> Result<(), String> {
        self.submit_command(args, false)
    }

    fn command_async(&self, args: &[&str]) -> Result<(), String> {
        self.submit_command(args, true)
    }

    fn submit_command(&self, args: &[&str], asynchronous: bool) -> Result<(), String> {
        let cstrings: Result<Vec<CString>, _> = args.iter().map(|s| CString::new(*s)).collect();
        let cstrings = cstrings.map_err(|e| e.to_string())?;
        let mut ptrs: Vec<*const std::os::raw::c_char> =
            cstrings.iter().map(|cs| cs.as_ptr()).collect();
        ptrs.push(std::ptr::null());

        let err = unsafe {
            if asynchronous {
                libmpv_sys::mpv_command_async(
                    self.handle,
                    match args.first() {
                        Some(&"loadfile") => 1,
                        Some(&"audio-reload") => 2,
                        _ => 0,
                    },
                    ptrs.as_mut_ptr(),
                )
            } else {
                libmpv_sys::mpv_command(self.handle, ptrs.as_mut_ptr())
            }
        };
        if err < 0 {
            let err_str = unsafe {
                let s = libmpv_sys::mpv_error_string(err);
                if s.is_null() {
                    format!("MPV error {}", err)
                } else {
                    CStr::from_ptr(s).to_string_lossy().into_owned()
                }
            };
            return Err(err_str);
        }
        Ok(())
    }

    fn set_option_string(&self, name: &str, val: &str) -> Result<(), String> {
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let value = CString::new(val).map_err(|e| e.to_string())?;
        let error = unsafe {
            libmpv_sys::mpv_set_option_string(self.handle, name.as_ptr(), value.as_ptr())
        };
        if error < 0 {
            Err(format!("Failed to configure MPV: {error}"))
        } else {
            Ok(())
        }
    }

    fn set_property_string(&self, name: &str, val: &str) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let c_val = CString::new(val).map_err(|e| e.to_string())?;
        let err = unsafe {
            let mut value = c_val.as_ptr();
            libmpv_sys::mpv_set_property_async(
                self.handle,
                0,
                c_name.as_ptr(),
                libmpv_sys::mpv_format_MPV_FORMAT_STRING,
                &mut value as *mut _ as *mut _,
            )
        };
        if err < 0 {
            Err(format!("Failed to set property {}", name))
        } else {
            Ok(())
        }
    }

    fn set_property_bool(&self, name: &str, val: bool) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let mut flag: std::os::raw::c_int = if val { 1 } else { 0 };
        let err = unsafe {
            libmpv_sys::mpv_set_property_async(
                self.handle,
                0,
                c_name.as_ptr(),
                libmpv_sys::mpv_format_MPV_FORMAT_FLAG,
                &mut flag as *mut _ as *mut std::ffi::c_void,
            )
        };
        if err < 0 {
            Err(format!("Failed to set property {}", name))
        } else {
            Ok(())
        }
    }

    fn set_property_f64(&self, name: &str, val: f64) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let mut v = val;
        let err = unsafe {
            libmpv_sys::mpv_set_property_async(
                self.handle,
                0,
                c_name.as_ptr(),
                libmpv_sys::mpv_format_MPV_FORMAT_DOUBLE,
                &mut v as *mut _ as *mut std::ffi::c_void,
            )
        };
        if err < 0 {
            Err(format!("Failed to set property {}", name))
        } else {
            Ok(())
        }
    }

    // Only the offline export worker polls synchronously; playback uses events.
    fn get_property_f64(&self, name: &str) -> Option<f64> {
        let name = CString::new(name).ok()?;
        let mut value = 0.0;
        let error = unsafe {
            libmpv_sys::mpv_get_property(
                self.handle,
                name.as_ptr(),
                libmpv_sys::mpv_format_MPV_FORMAT_DOUBLE,
                &mut value as *mut _ as *mut _,
            )
        };
        (error >= 0).then_some(value)
    }

    fn observed_properties() -> [(&'static CStr, libmpv_sys::mpv_format); 14] {
        use libmpv_sys::*;
        [
            (c"track-list", mpv_format_MPV_FORMAT_NODE),
            (c"time-pos", mpv_format_MPV_FORMAT_DOUBLE),
            (c"duration", mpv_format_MPV_FORMAT_DOUBLE),
            (c"eof-reached", mpv_format_MPV_FORMAT_FLAG),
            (c"pause", mpv_format_MPV_FORMAT_FLAG),
            (c"audio-params/channel-count", mpv_format_MPV_FORMAT_INT64),
            (c"audio-params/hr-channels", mpv_format_MPV_FORMAT_STRING),
            (c"hwdec-current", mpv_format_MPV_FORMAT_STRING),
            (c"video-format", mpv_format_MPV_FORMAT_STRING),
            (c"dwidth", mpv_format_MPV_FORMAT_INT64),
            (c"dheight", mpv_format_MPV_FORMAT_INT64),
            (c"estimated-vf-fps", mpv_format_MPV_FORMAT_DOUBLE),
            (c"container-fps", mpv_format_MPV_FORMAT_DOUBLE),
            (c"vo-drop-frame-count", mpv_format_MPV_FORMAT_INT64),
        ]
    }

    fn observe_properties(&self) -> Result<(), String> {
        for (name, format) in Self::observed_properties() {
            let error =
                unsafe { libmpv_sys::mpv_observe_property(self.handle, 0, name.as_ptr(), format) };
            if error < 0 {
                return Err(format!("Cannot observe MPV state: {error}"));
            }
        }
        Ok(())
    }

    fn refresh_properties(&self) {
        // Some nested properties (notably audio-params/*) do not notify when
        // restored after a reload. Reconfiguration requests a fresh snapshot,
        // asynchronously and once per event batch, never once per UI getter.
        for (name, format) in Self::observed_properties() {
            let error = unsafe {
                libmpv_sys::mpv_get_property_async(self.handle, 0, name.as_ptr(), format)
            };
            if error < 0 {
                log::warn!(
                    "Cannot request MPV state {}: {error}",
                    name.to_string_lossy()
                );
            }
        }
    }
}

// Owned snapshots of property events. Getters used by layout, subtitles and
// scrolling never synchronously wait for the player core or video renderer.
#[derive(Default)]
struct PlaybackSnapshot {
    audio_tracks: Vec<super::AudioTrack>,
    time_ms: i64,
    duration_ms: i64,
    eof: bool,
    paused: Option<bool>,
    channels: Option<usize>,
    layout: Option<String>,
    diagnostics: super::PlayerDiagnostics,
    estimated_fps: Option<f64>,
    container_fps: Option<f64>,
}

impl PlaybackSnapshot {
    /// The event and its payload are valid only until the next mpv_wait_event.
    unsafe fn update(&mut self, property: &libmpv_sys::mpv_event_property) {
        use libmpv_sys::*;
        if property.name.is_null() {
            return;
        }
        let name = unsafe { CStr::from_ptr(property.name) }.to_bytes();
        let flag = (!property.data.is_null() && property.format == mpv_format_MPV_FORMAT_FLAG)
            .then(|| unsafe { *(property.data as *const i32) != 0 });
        let number = (!property.data.is_null() && property.format == mpv_format_MPV_FORMAT_DOUBLE)
            .then(|| unsafe { *(property.data as *const f64) })
            .filter(|value| value.is_finite());
        let integer = (!property.data.is_null() && property.format == mpv_format_MPV_FORMAT_INT64)
            .then(|| unsafe { *(property.data as *const i64) });
        let string = || {
            if property.data.is_null() || property.format != mpv_format_MPV_FORMAT_STRING {
                return None;
            }
            let value = unsafe { *(property.data as *const *const std::ffi::c_char) };
            (!value.is_null()).then(|| {
                unsafe { CStr::from_ptr(value) }
                    .to_string_lossy()
                    .into_owned()
            })
        };
        match name {
            b"track-list"
                if !property.data.is_null() && property.format == mpv_format_MPV_FORMAT_NODE =>
            {
                self.audio_tracks = unsafe { tracks::read(&*(property.data as *const mpv_node)) };
            }
            b"time-pos" => {
                self.time_ms = number.map(|seconds| (seconds * 1000.0) as i64).unwrap_or(0)
            }
            b"duration" => {
                self.duration_ms = number.map(|seconds| (seconds * 1000.0) as i64).unwrap_or(0)
            }
            b"eof-reached" => self.eof = flag.unwrap_or(false),
            b"pause" => self.paused = flag,
            b"audio-params/channel-count" => {
                self.channels = integer
                    .filter(|&count| count > 0)
                    .map(|count| count as usize)
            }
            b"audio-params/hr-channels" => self.layout = string(),
            b"hwdec-current" => {
                self.diagnostics.hwdec_current = string().unwrap_or_else(|| "no".into())
            }
            b"video-format" => self.diagnostics.video_codec = string().unwrap_or_default(),
            b"dwidth" => self.diagnostics.width = integer.unwrap_or(0),
            b"dheight" => self.diagnostics.height = integer.unwrap_or(0),
            b"estimated-vf-fps" => self.estimated_fps = number.filter(|&fps| fps > 0.0),
            b"container-fps" => self.container_fps = number.filter(|&fps| fps > 0.0),
            b"vo-drop-frame-count" => self.diagnostics.dropped_frames = integer.unwrap_or(0),
            _ => {}
        }
        self.diagnostics.fps = self.estimated_fps.or(self.container_fps).unwrap_or(0.0);
    }
}

pub struct MpvBackend {
    // Render context must be freed (and its worker joined) before the mpv core.
    #[cfg(any(windows, target_os = "linux"))]
    video: Option<super::gpu::VideoRenderer>,
    mpv: MpvHandle,
    status: PlaybackStatus,
    snapshot: PlaybackSnapshot,
    error: Option<String>,
    active_channels: Vec<super::AudioChannelItem>,
    audio_selection: super::PlaybackAudio,
    audio_loading: std::collections::HashSet<String>,
    applied_audio: Option<Vec<(i64, super::AudioMixSettings)>>,
    audio_reloads: usize,
    audio_resume: Option<(i64, PlaybackStatus)>,
    loading: bool,
    subtitle_style: super::SubtitleStyle,
    subtitle_text: String,
}

fn reconcile_playback_status(
    current: PlaybackStatus,
    end_file_event: bool,
    eof_reached: bool,
    paused: Option<bool>,
) -> PlaybackStatus {
    if end_file_event || eof_reached {
        return PlaybackStatus::Stopped;
    }
    match (current, paused) {
        (PlaybackStatus::Playing, Some(true)) => PlaybackStatus::Paused,
        (PlaybackStatus::Paused, Some(false)) => PlaybackStatus::Playing,
        _ => current,
    }
}

#[cfg(windows)]
fn is_mpv_dll_available() -> bool {
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::core::w;
    // Encoding can be the first local MPV use in an independently started plugin.
    super::configure_dll_search_paths();
    unsafe {
        if let Ok(handle) = LoadLibraryW(w!("mpv-2.dll")) {
            let _ = windows::Win32::Foundation::FreeLibrary(handle);
            true
        } else if let Ok(handle) = LoadLibraryW(w!("libmpv-2.dll")) {
            let _ = windows::Win32::Foundation::FreeLibrary(handle);
            true
        } else {
            false
        }
    }
}

#[cfg(not(windows))]
fn is_mpv_dll_available() -> bool {
    true
}

impl MpvBackend {
    pub fn new() -> Result<Self, String> {
        if !is_mpv_dll_available() {
            return Err("libmpv runtime (mpv-2.dll) not found".into());
        }

        let mpv = MpvHandle::new()?;

        Ok(Self {
            #[cfg(any(windows, target_os = "linux"))]
            video: None,
            mpv,
            status: PlaybackStatus::Stopped,
            snapshot: PlaybackSnapshot::default(),
            error: None,
            active_channels: Vec::new(),
            audio_selection: Default::default(),
            audio_loading: Default::default(),
            applied_audio: None,
            audio_reloads: 0,
            audio_resume: None,
            loading: false,
            subtitle_style: Default::default(),
            subtitle_text: String::new(),
        })
    }

    fn sync_audio(&mut self) -> Result<(), String> {
        use super::PlaybackAudio;
        if self.loading || self.audio_reloads > 0 {
            return Ok(());
        }
        let mut ids = Vec::new();
        let mut ready = true;
        for (source, settings) in self.audio_selection.inputs() {
            if matches!(
                source,
                PlaybackAudio::Mix(_) | PlaybackAudio::Adjusted { .. }
            ) {
                return Err("Audio adjustments must refer to an individual source".into());
            }
            let track = tracks::resolve(source, &self.snapshot.audio_tracks);
            if let Some(track) = track {
                ids.push((track.id, settings.cloned().unwrap_or_default()));
            } else if let Some(uri) = source.external_uri() {
                ready = false;
                if self.audio_loading.insert(uri.to_string()) {
                    self.mpv.command_async(&["audio-add", &uri, "auto"])?;
                }
            } else if !matches!(source, PlaybackAudio::Original(None)) {
                ready = false;
            }
        }
        ids.sort_by_key(|(id, _)| *id);
        ids.dedup_by_key(|(id, _)| *id);
        if !ready {
            return Ok(());
        }
        if self.applied_audio.as_ref() != Some(&ids) {
            tracks::apply(&self.mpv, &ids)?;
            self.applied_audio = Some(ids);
        }
        // Moving a sound creates a different EDL. Release superseded external
        // decoders once the new mix is connected, including late audio-add replies.
        for track in &self.snapshot.audio_tracks {
            let Some(uri) = track.external.as_deref().and_then(|p| p.to_str()) else {
                continue;
            };
            if uri.starts_with("edl://")
                && self.audio_loading.contains(uri)
                && !self
                    .audio_selection
                    .sources()
                    .iter()
                    .any(|s| s.external_uri().as_deref() == Some(uri))
            {
                self.mpv
                    .command_async(&["audio-remove", &track.id.to_string()])?;
                self.audio_loading.remove(uri);
            }
        }
        if let Some((position, status)) = self.audio_resume.take() {
            self.seek(position);
            if status == PlaybackStatus::Playing {
                self.play();
            } else {
                self.pause();
            }
        }
        Ok(())
    }

    fn apply_osd_subtitle(&self, text: &str) -> bool {
        if text.is_empty() {
            self.mpv.command_async(&["show-text", "", "0", "1"]).is_ok()
        } else {
            let formatted = format_osd_subtitle_command_text(text);
            self.mpv
                .command_async(&["show-text", &formatted, "86400000", "1"])
                .is_ok()
        }
    }

    fn load(&mut self, source: &str) -> Result<(), String> {
        self.mpv.set_property_string("lavfi-complex", "")?;
        self.mpv.set_property_string("aid", "auto")?;
        self.mpv.command_async(&["loadfile", source])?;
        self.audio_loading.clear();
        self.audio_reloads = 0;
        self.audio_resume = None;
        self.applied_audio = None;
        self.loading = true;
        self.snapshot.audio_tracks.clear();
        self.snapshot.channels = None;
        // Observations only report changed values. Keep metadata and pause state
        // across loads, or an unchanged duration/channel count/pause value would
        // be lost when reopening the same file. New values arrive via events.
        self.snapshot.time_ms = 0;
        self.snapshot.eof = false;
        self.error = None;
        self.status = if self.snapshot.paused == Some(true) {
            PlaybackStatus::Paused
        } else {
            PlaybackStatus::Playing
        };
        Ok(())
    }
}

impl MediaBackend for MpvBackend {
    fn refresh_audio(&mut self) -> Result<(), String> {
        if !self.loading {
            for source in self.audio_selection.sources() {
                if source.external_uri().is_some()
                    && let Some(track) = tracks::resolve(source, &self.snapshot.audio_tracks)
                {
                    if self.audio_reloads == 0 {
                        self.audio_resume = Some((self.snapshot.time_ms, self.status));
                        // mpv cannot remove/reload tracks still connected to a complex graph.
                        self.mpv.set_property_string("lavfi-complex", "")?;
                        self.mpv.set_property_string("aid", "no")?;
                        self.applied_audio = None;
                    }
                    self.mpv
                        .command_async(&["audio-reload", &track.id.to_string()])?;
                    self.audio_reloads += 1;
                }
            }
        }
        Ok(())
    }

    fn audio_tracks(&self) -> &[super::AudioTrack] {
        &self.snapshot.audio_tracks
    }

    fn select_audio(&mut self, selection: super::PlaybackAudio) -> Result<(), String> {
        if self.audio_selection != selection {
            self.snapshot.channels = None;
        }
        self.audio_selection = selection;
        self.sync_audio()
    }

    fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    fn load_local_file(&mut self, path: PathBuf) -> Result<(), String> {
        self.load(&path.to_string_lossy())
    }

    fn load_stream_url(&mut self, url: String) -> Result<(), String> {
        self.load(&url)
    }

    fn play(&mut self) {
        if let Some((_, status)) = &mut self.audio_resume {
            *status = PlaybackStatus::Playing;
            self.snapshot.paused = Some(false);
            self.status = PlaybackStatus::Playing;
            return;
        }
        if self.snapshot.eof || self.status == PlaybackStatus::Stopped {
            let _ = self.mpv.command_async(&["seek", "0", "absolute"]);
            self.snapshot.eof = false;
        }
        self.snapshot.paused = Some(false);
        let _ = self.mpv.set_property_bool("pause", false);
        self.status = PlaybackStatus::Playing;
    }

    fn pause(&mut self) {
        if let Some((_, status)) = &mut self.audio_resume {
            *status = PlaybackStatus::Paused;
        }
        self.snapshot.paused = Some(true);
        let _ = self.mpv.set_property_bool("pause", true);
        self.status = PlaybackStatus::Paused;
    }

    fn stop(&mut self) {
        self.audio_resume = None;
        let _ = self.mpv.command_async(&["stop"]);
        let _ = self.mpv.command_async(&["show-text", "", "0", "1"]);
        self.subtitle_text.clear();
        self.status = PlaybackStatus::Stopped;
    }

    fn seek(&mut self, ms: i64) {
        if self.loading {
            self.audio_resume = Some((ms.max(0), self.status));
            self.snapshot.time_ms = ms.max(0);
            return;
        }
        if let Some((position, _)) = &mut self.audio_resume {
            *position = ms.max(0);
            self.snapshot.time_ms = ms.max(0);
            return;
        }
        let was_stopped = self.status == PlaybackStatus::Stopped;
        if was_stopped {
            let _ = self.mpv.set_property_bool("pause", true);
        }
        self.snapshot.time_ms = ms.max(0);
        self.snapshot.eof = false;
        let secs = (ms.max(0) as f64) / 1000.0;
        let _ = self
            .mpv
            .command_async(&["seek", &secs.to_string(), "absolute"]);
        if was_stopped {
            self.status = PlaybackStatus::Paused;
        }
    }

    fn set_volume(&mut self, volume: f32) {
        let _ = self.mpv.set_property_f64("volume", (volume * 100.0) as f64);
    }

    fn set_mute(&mut self, mute: bool) {
        let _ = self.mpv.set_property_bool("mute", mute);
    }

    fn get_time_ms(&self) -> i64 {
        self.snapshot.time_ms
    }
    fn get_duration_ms(&self) -> i64 {
        self.snapshot.duration_ms
    }
    fn get_status(&self) -> PlaybackStatus {
        self.status
    }
    fn get_diagnostics(&self) -> super::PlayerDiagnostics {
        self.snapshot.diagnostics.clone()
    }

    fn tick(&mut self) {
        use libmpv_sys::{
            mpv_error_string, mpv_event_end_file,
            mpv_event_id_MPV_EVENT_AUDIO_RECONFIG as AUDIO_RECONFIG,
            mpv_event_id_MPV_EVENT_COMMAND_REPLY as COMMAND_REPLY,
            mpv_event_id_MPV_EVENT_END_FILE as END_FILE,
            mpv_event_id_MPV_EVENT_FILE_LOADED as FILE_LOADED,
            mpv_event_id_MPV_EVENT_GET_PROPERTY_REPLY as GET_PROPERTY_REPLY,
            mpv_event_id_MPV_EVENT_NONE as NONE,
            mpv_event_id_MPV_EVENT_PLAYBACK_RESTART as PLAYBACK_RESTART,
            mpv_event_id_MPV_EVENT_PROPERTY_CHANGE as PROPERTY_CHANGE,
            mpv_event_id_MPV_EVENT_VIDEO_RECONFIG as VIDEO_RECONFIG, mpv_event_property,
            mpv_wait_event,
        };
        let audio_transition = self.audio_resume.is_some();
        let mut end_file_event = false;
        let mut refresh = false;
        let mut tracks_changed = false;
        // A bounded, non-blocking drain keeps bursts of property events from
        // monopolizing a UI frame. mpv coalesces changes to observed properties.
        for _ in 0..256 {
            let event = unsafe { mpv_wait_event(self.mpv.handle, 0.0).as_ref() };
            let Some(event) = event else { break };
            if event.event_id == COMMAND_REPLY && event.reply_userdata == 2 {
                self.audio_reloads = self.audio_reloads.saturating_sub(1);
                if self.audio_reloads == 0 {
                    self.snapshot.audio_tracks.clear();
                    refresh = true;
                }
            }
            match event.event_id {
                NONE => break,
                PROPERTY_CHANGE | GET_PROPERTY_REPLY if !event.data.is_null() => {
                    unsafe {
                        let property = &*(event.data as *const mpv_event_property);
                        tracks_changed |= CStr::from_ptr(property.name).to_bytes() == b"track-list";
                        self.snapshot.update(property)
                    };
                }
                END_FILE => {
                    end_file_event = !audio_transition;
                    if let Some(end) = unsafe { (event.data as *const mpv_event_end_file).as_ref() }
                        && end.error < 0
                    {
                        self.error = Some(
                            unsafe { CStr::from_ptr(mpv_error_string(end.error)) }
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
                FILE_LOADED => {
                    self.loading = false;
                    if let Err(error) = self.select_audio(self.audio_selection.clone()) {
                        self.error = Some(error);
                    }
                    end_file_event = false;
                    refresh = true;
                    self.snapshot.eof = false;
                    self.status = if self.snapshot.paused == Some(true) {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    };
                    // Apply routing once per loaded file, not on PLAYBACK_RESTART:
                    // changing audio filters can itself restart playback.
                    if !self.active_channels.is_empty() {
                        self.set_channel_routing(&self.active_channels.clone());
                    }
                }
                PLAYBACK_RESTART => {
                    end_file_event = false;
                    refresh = true;
                }
                AUDIO_RECONFIG | VIDEO_RECONFIG => refresh = true,
                COMMAND_REPLY if event.error < 0 => {
                    self.audio_loading.clear();
                    self.error = Some(
                        unsafe { CStr::from_ptr(mpv_error_string(event.error)) }
                            .to_string_lossy()
                            .into_owned(),
                    );
                    self.status = PlaybackStatus::Stopped;
                }
                _ => {}
            }
        }
        if tracks_changed && let Err(error) = self.sync_audio() {
            self.error = Some(error);
        }
        if refresh {
            self.mpv.refresh_properties();
        }
        self.status = reconcile_playback_status(
            self.status,
            end_file_event,
            self.snapshot.eof && !audio_transition,
            self.snapshot.paused,
        );
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn initialize_video(
        &mut self,
        state: &eframe::egui_wgpu::RenderState,
        ctx: &eframe::egui::Context,
        display: Option<super::VideoDisplay>,
    ) -> Result<(), String> {
        if self.video.is_none() {
            self.video = Some(super::gpu::VideoRenderer::new(
                self.mpv.handle,
                state,
                ctx,
                display,
            )?);
        }
        Ok(())
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn video_frame(&mut self, size: [u32; 2]) -> Result<Option<eframe::egui::TextureId>, String> {
        self.video
            .as_mut()
            .map(|video| video.frame(size))
            .transpose()
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn set_video_visible(&mut self, visible: bool) {
        if let Some(video) = &self.video {
            video.set_visible(visible);
        }
    }

    fn set_osd_subtitle(&mut self, text: &str) {
        if self.subtitle_text != text {
            if self.apply_osd_subtitle(text) {
                self.subtitle_text = text.to_owned();
            }
        }
    }

    fn set_subtitle_style(&mut self, style: &super::SubtitleStyle) {
        if &self.subtitle_style != style {
            let _ = self.mpv.set_property_string("osd-font", &style.font);
            let _ = self
                .mpv
                .set_property_f64("osd-font-size", style.size as f64);
            let _ = self.mpv.set_property_string("osd-color", &style.rgb());
            self.subtitle_style = style.clone();
            if !self.subtitle_text.is_empty() {
                let current = self.subtitle_text.clone();
                let _ = self.apply_osd_subtitle(&current);
            }
        }
    }

    fn get_audio_channel_count(&self) -> Option<usize> {
        self.snapshot.channels
    }
    fn get_audio_layout(&self) -> Option<String> {
        self.snapshot.layout.clone()
    }

    fn set_channel_routing(&mut self, channels: &[super::AudioChannelItem]) {
        self.active_channels = channels.to_vec();

        if channels.is_empty() {
            let _ = self.mpv.set_property_string("af", "");
            return;
        }

        let all_enabled = channels.iter().all(|c| c.playback);
        if all_enabled {
            let _ = self.mpv.set_property_string("af", "");
            return;
        }

        let mut left_terms = Vec::new();
        let mut right_terms = Vec::new();

        for ch in channels {
            if !ch.playback {
                continue;
            }
            let idx = ch.index;
            if ch.is_left {
                left_terms.push(format!("1.0*c{}", idx));
            }
            if ch.is_right {
                right_terms.push(format!("1.0*c{}", idx));
            }
            if ch.is_center {
                if ch.id == "fc" {
                    left_terms.push(format!("0.707*c{}", idx));
                    right_terms.push(format!("0.707*c{}", idx));
                } else if ch.id == "lfe" {
                    left_terms.push(format!("0.2*c{}", idx));
                    right_terms.push(format!("0.2*c{}", idx));
                } else {
                    left_terms.push(format!("1.0*c{}", idx));
                    right_terms.push(format!("1.0*c{}", idx));
                }
            }
        }

        let c0_expr = if left_terms.is_empty() {
            "c0=0".to_string()
        } else {
            format!("c0={}", left_terms.join("+"))
        };

        let c1_expr = if right_terms.is_empty() {
            "c1=0".to_string()
        } else {
            format!("c1={}", right_terms.join("+"))
        };

        let filter = format!("lavfi=[pan=stereo|{}|{}]", c0_expr, c1_expr);
        let res = self.mpv.set_property_string("af", &filter);
        if let Err(e) = res {
            log::error!("Failed to apply MPV audio filter '{}': {}", filter, e);
        } else {
            log::info!("Applied MPV audio filter: {}", filter);
        }
    }

    fn set_audio_only_mode(&mut self, enabled: bool) {
        let _ = self
            .mpv
            .set_property_string("vid", if enabled { "no" } else { "auto" });
    }
}

/// Formats plain subtitle text for mpv's `show-text` command so libass uses
/// balanced multi-line wrapping (`\q0`) at the configured `osd-font-size`
/// without shrinking or mangling literal `$` / `{` / `}` characters.
fn format_osd_subtitle_command_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let escaped = normalized.replace('$', "$$");
    format!("${{osd-ass-cc/0}}{{\\q0\\fscx100\\fscy100}}${{osd-ass-cc/1}}{escaped}")
}

#[cfg(test)]
mod osd_subtitle_tests {
    use super::format_osd_subtitle_command_text;

    #[test]
    fn osd_subtitle_enables_ass_smart_wrapping_and_escapes_properties() {
        let formatted =
            format_osd_subtitle_command_text("Price is ${100}\r\nNext line with {braces}");
        assert_eq!(
            formatted,
            "${osd-ass-cc/0}{\\q0\\fscx100\\fscy100}${osd-ass-cc/1}Price is $${100}\nNext line with {braces}"
        );
    }
}
