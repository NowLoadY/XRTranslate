use crate::CaptureSource;
use crate::ui::components::{self, StatusIcon, danger_button};
use eframe::egui;
use std::time::{Duration, Instant};

mod archive;
pub(crate) mod history;
pub(crate) mod presentation;
use history::{render_fullscreen_history, render_history_feed};

const MIC_SILENCE_THRESHOLD: f32 = 0.0018;
const MIC_SILENCE_DELAY: Duration = Duration::from_secs(3);
const MIC_SILENCE_HIGHLIGHT: egui::Color32 = egui::Color32::from_rgb(217, 119, 6);

/// Detects when microphone capture stays silent after starting translation so
/// the translation page can surface and highlight the microphone device selector.
#[derive(Debug, Default)]
pub(crate) struct MicrophoneSilenceMonitor {
    monitoring_since: Option<Instant>,
    heard_sound: bool,
    alert_started_at: Option<Instant>,
}

impl MicrophoneSilenceMonitor {
    pub(crate) fn reset(&mut self) {
        self.monitoring_since = None;
        self.heard_sound = false;
        self.alert_started_at = None;
    }

    pub(crate) fn on_device_changed(&mut self) {
        self.monitoring_since = None;
        self.heard_sound = false;
    }

    pub(crate) fn update(
        &mut self,
        now: Instant,
        active: bool,
        level: f32,
        vad_active: bool,
    ) -> Option<Duration> {
        if !active {
            self.reset();
            return None;
        }
        if vad_active || level >= MIC_SILENCE_THRESHOLD {
            self.heard_sound = true;
            self.monitoring_since = None;
            self.alert_started_at = None;
            return None;
        }
        if self.heard_sound {
            return None;
        }
        if self.alert_started_at.is_some() {
            return Some(Duration::from_millis(100));
        }
        let since = *self.monitoring_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= MIC_SILENCE_DELAY {
            self.alert_started_at = Some(now);
            Some(Duration::from_millis(100))
        } else {
            Some((MIC_SILENCE_DELAY - elapsed).min(Duration::from_millis(200)))
        }
    }

    pub(crate) fn alert_age(&self, now: Instant) -> Option<f32> {
        self.alert_started_at
            .map(|started| now.saturating_duration_since(started).as_secs_f32())
    }
}

pub fn render(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    if app.history_archive.open {
        archive::render(app, ui);
        return;
    }
    if app.fullscreen_history {
        render_fullscreen_history(app, ui);
        return;
    }

    egui::Panel::bottom("translation_text_composer")
        .show_separator_line(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin {
            bottom: 8,
            ..egui::Margin::ZERO
        }))
        .show(ui, |ui| {
            ui.add_space(10.0);
            app.render_text_composer(ui);
        });

    egui::ScrollArea::vertical()
        .id_salt("translation_page_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| render_content(app, ui));
}

fn render_content(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(crate::i18n::tr(app.ui_language, "Translation"))
                .size(22.0)
                .color(crate::ui::theme::text_strong())
                .strong(),
        );
        if components::search_button(
            ui,
            crate::i18n::tr(app.ui_language, "Search translation history"),
        )
        .clicked()
        {
            app.history_archive.open = true;
            app.history_archive.refresh(false);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.max_rect().width() < 680.0 {
                ui.add_space(56.0);
            }
            let raw_status = app.connection_status.to_lowercase();
            let is_error = raw_status.contains("error")
                || raw_status.contains("failed")
                || raw_status.contains("timed out");
            let icon = if is_error {
                StatusIcon::Warning
            } else if raw_status.contains("disconnected") || raw_status.contains("not connected") {
                StatusIcon::Disconnected
            } else if raw_status.contains("connected") {
                StatusIcon::Connected
            } else if raw_status.contains("connecting")
                || raw_status.contains("starting")
                || raw_status.contains("processing")
                || raw_status.contains("translat")
                || raw_status.contains("waiting")
            {
                StatusIcon::Working
            } else {
                StatusIcon::Idle
            };
            let status = crate::i18n::tr_dynamic(app.ui_language, &app.connection_status).into_owned();
            if !matches!(icon, StatusIcon::Idle) {
                components::status_icon(ui, icon, &status);
            }
            app.render_inference_mode_button(ui);
            if is_error {
                ui.colored_label(crate::ui::theme::danger(), &status);
            }
        });
    });

    ui.add_space(14.0);

    let is_wide = (ui.available_width() > ui.available_height() && ui.available_width() >= 540.0)
        || ui.available_width() >= 800.0;

    if is_wide {
        let avail_w = ui.available_width();
        let avail_h = ui.available_height();
        let left_target_w = (avail_w * 0.42).clamp(300.0, 360.0);
        ui.horizontal_top(|ui| {
            let left_resp = ui.allocate_ui_with_layout(
                egui::vec2(left_target_w, avail_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("translation_controls_scroll")
                        .show(ui, |ui| {
                            render_translation_controls(app, ui);
                        });
                },
            );
            let actual_left_w = left_resp.response.rect.width();
            let remaining_w =
                (avail_w - actual_left_w - ui.spacing().item_spacing.x - 4.0).max(100.0);
            ui.allocate_ui_with_layout(
                egui::vec2(remaining_w, avail_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    render_history_feed(app, ui, remaining_w, avail_h);
                },
            );
        });
    } else {
        render_translation_controls(app, ui);
        ui.add_space(10.0);
        let avail_h = ui.available_height();
        let avail_w = ui.available_width();
        render_history_feed(app, ui, avail_w, avail_h);
    }
}

fn render_translation_controls(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    components::card(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let capabilities = app.language_capabilities();
        if components::translation_language_selector_with_options(
            ui,
            "translation_page",
            &mut app.source_lang,
            &mut app.target_lang,
            &mut app.additional_target_lang,
            &mut app.asr_only,
            capabilities,
            app.ui_language,
        ) {
            app.apply_language_route();
        }
        ui_director::egui::record_output(
            ui,
            "Translation languages",
            ui_director::egui::ElementValue::Text(format!(
                "{} → {}",
                app.source_lang, app.target_lang
            )),
            ui.min_rect(),
        );
        let tts_configured = app.service_config.tts_is_configured();
        let compact = ui.available_width() < 600.0;
        let mut details = crate::ui::layout::flow_row(ui, |ui| {
            let details = ui
                .horizontal(|ui| {
                    if app.translation_enabled {
                        if danger_button(ui, crate::i18n::tr(app.ui_language, "Stop Translation"))
                            .clicked()
                        {
                            app.stop_translation();
                        }
                    } else if components::primary_button(
                        ui,
                        crate::i18n::tr(app.ui_language, "Start Translation"),
                    )
                    .clicked()
                    {
                        app.start(Some(ui.ctx().clone()));
                    }
                    components::responsive_settings_button(
                        ui,
                        "translation_settings",
                        compact,
                        app.ui_language,
                    )
                })
                .inner;
            let mut tts_enabled = app.tts_enabled;
            let tts_response = ui.add_enabled_ui(tts_configured, |ui| {
                if components::feature_checkbox(
                    ui,
                    crate::feature_access::Feature::TtsPlayback,
                    app.ui_language,
                    &mut tts_enabled,
                    crate::i18n::tr(app.ui_language, "TTS"),
                )
                .changed()
                {
                    app.set_tts_enabled(tts_enabled);
                }
            });
            if !tts_configured {
                tts_response
                    .response
                    .on_disabled_hover_text(crate::i18n::tr(
                        app.ui_language,
                        "Configure a TTS provider on the Welcome page to enable TTS playback.",
                    ));
            }
            app.render_speech_output_status(ui);

            if crate::feature_access::is_available(
                crate::feature_access::Feature::FloatingSubtitles,
            ) {
                let mut floating_enabled = app.floating_subtitles_enabled;
                if components::feature_checkbox(
                    ui,
                    crate::feature_access::Feature::FloatingSubtitles,
                    app.ui_language,
                    &mut floating_enabled,
                    crate::i18n::tr(app.ui_language, "Subtitles"),
                )
                .on_hover_text(crate::i18n::tr(app.ui_language, "Floating subtitles"))
                .changed()
                {
                    app.set_floating_subtitles_enabled(floating_enabled);
                }
            }

            details
        });
        crate::ui::layout::flow_row(ui, |ui| {
            for source in CaptureSource::Both.routes() {
                if app.input_control_visible(*source, true) {
                    render_capture_control(app, ui, *source);
                }
            }
        });
        let mic_silence_age = app.microphone_silence.alert_age(Instant::now());
        if !details.is_open() && mic_silence_age.is_some() {
            ui.add_space(8.0);
            render_capture_device_selector(app, ui, CaptureSource::Microphone, mic_silence_age);
        }
        details.show_body_unindented(ui, |ui| {
            ui.add_space(14.0);
            crate::ui::layout::flow_row(ui, |ui| {
                ui.label(
                    egui::RichText::new(crate::i18n::tr(app.ui_language, "Source:"))
                        .color(crate::ui::theme::text_strong())
                        .strong(),
                );
                let previous_source = app.capture_source;
                let selected_source_text = match (&app.capture_source, &app.system_audio_input) {
                    (
                        CaptureSource::SystemAudio,
                        crate::SystemAudioInputSelection::Application { application },
                    ) => format!(
                        "{} · {}",
                        crate::i18n::tr(app.ui_language, "Application audio"),
                        application.display_name
                    ),
                    (
                        CaptureSource::Both,
                        crate::SystemAudioInputSelection::Application { application },
                    ) => format!(
                        "{} · {}",
                        crate::i18n::tr(app.ui_language, "Both"),
                        application.display_name
                    ),
                    (CaptureSource::Microphone, _) => {
                        crate::i18n::tr(app.ui_language, "Microphone").to_owned()
                    }
                    (CaptureSource::SystemAudio, _) => {
                        crate::i18n::tr(app.ui_language, "System Audio").to_owned()
                    }
                    (CaptureSource::Both, _) => crate::i18n::tr(app.ui_language, "Both").to_owned(),
                };
                components::combobox_ui(ui, "capture_source", selected_source_text, |ui| {
                    components::selectable_value(
                        ui,
                        &mut app.capture_source,
                        CaptureSource::Microphone,
                        crate::i18n::tr(app.ui_language, "Microphone"),
                    );
                    let system_audio_available = !app.loopback_devices.is_empty()
                        || !app.audio_applications.is_empty()
                        || matches!(
                            &app.system_audio_input,
                            crate::SystemAudioInputSelection::Application { .. }
                        );
                    ui.add_enabled_ui(system_audio_available, |ui| {
                        components::selectable_value(
                            ui,
                            &mut app.capture_source,
                            CaptureSource::SystemAudio,
                            crate::i18n::tr(app.ui_language, "System Audio"),
                        );
                        components::selectable_value(
                            ui,
                            &mut app.capture_source,
                            CaptureSource::Both,
                            crate::i18n::tr(app.ui_language, "Both"),
                        );
                    });
                });
                if app.capture_source != previous_source {
                    app.switch_capture_source(previous_source);
                }
            });
            ui.add_space(8.0);
            render_input_channels(app, ui, |app, ui, source| {
                let alert_age = (source == CaptureSource::Microphone)
                    .then_some(mic_silence_age)
                    .flatten();
                render_capture_device_selector(app, ui, source, alert_age);
            });

            ui.add_space(8.0);
            crate::ui::components::CollapsingHeader::new(crate::i18n::tr(
                app.ui_language,
                "Recognition settings",
            ))
            .id_salt("recognition_settings")
            .show(ui, |ui| {
                render_input_channels(app, ui, render_input_adaptation);
                if let Some(config) = &app.selected_input_config {
                    ui.weak(format!(
                        "{} Hz, {} ch ({})",
                        config.sample_rate, config.channels, config.sample_format
                    ));
                }
            });
            ui.add_space(12.0);

            if app.service_config.tts_supports_cloning() {
                crate::ui::layout::flow_row(ui, |ui| {
                    ui.add_space(8.0);
                    let mic_capturing = matches!(
                        app.capture_source,
                        CaptureSource::Microphone | CaptureSource::Both
                    );
                    let status = app.voice_clone_state().cloned();
                    let busy = status.as_ref().is_some_and(|status| {
                        matches!(
                            status.state,
                            xrtranslate_protocol::VoiceClonePhase::Collecting
                                | xrtranslate_protocol::VoiceClonePhase::Registering
                        )
                    });
                    let label = match status.as_ref().map(|status| status.state) {
                        Some(xrtranslate_protocol::VoiceClonePhase::Collecting) => status
                            .as_ref()
                            .map(|status| {
                                format!(
                                    "{} {:.1}/{:.1}s",
                                    crate::i18n::tr(app.ui_language, "Collecting voice…"),
                                    status.collected_seconds,
                                    status.required_seconds
                                )
                            })
                            .unwrap(),
                        Some(xrtranslate_protocol::VoiceClonePhase::Registering) => {
                            crate::i18n::tr(app.ui_language, "Creating voice…").into()
                        }
                        _ => crate::i18n::tr(app.ui_language, "Clone voice").into(),
                    };
                    let enabled = app.host_channels().any(|channel| {
                        channel.source == CaptureSource::Microphone && channel.capturing
                    }) && mic_capturing
                        && !busy
                        && tts_configured;
                    let response = components::animated_button_enabled(ui, &label, enabled);
                    let clicked = response.clicked();
                    if let Some(message) =
                        status.as_ref().and_then(|status| status.message.as_deref())
                    {
                        response.on_hover_text(message);
                    } else if !tts_configured {
                        response.on_disabled_hover_text(crate::i18n::tr(
                            app.ui_language,
                            "Configure a TTS provider on the Welcome page to enable voice cloning.",
                        ));
                    } else if !mic_capturing {
                        response.on_disabled_hover_text(crate::i18n::tr(
                            app.ui_language,
                            "Start microphone translation to clone your voice.",
                        ));
                    }
                    if clicked {
                        app.begin_voice_clone();
                    }
                    if status.as_ref().is_some_and(|status| {
                        status.state == xrtranslate_protocol::VoiceClonePhase::Ready
                    }) {
                        ui.label(
                            egui::RichText::new("OK").color(egui::Color32::from_rgb(5, 150, 105)),
                        );
                    }
                });
            }
        });
        if let Some(message) = app.voice_clone_state().and_then(|status| {
            (status.state == xrtranslate_protocol::VoiceClonePhase::Failed)
                .then_some(status.message.as_deref())
                .flatten()
        }) {
            ui.add_space(8.0);
            components::error_notice(ui, app.ui_language, message);
        }
    });
}

fn render_input_adaptation(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    source: CaptureSource,
) {
    if app.capture_source == CaptureSource::Both {
        let title = match source {
            CaptureSource::Microphone => crate::i18n::tr(app.ui_language, "Microphone").to_string(),
            CaptureSource::SystemAudio => {
                crate::i18n::tr(app.ui_language, "System Audio").to_string()
            }
            CaptureSource::Both => unreachable!(),
        };
        ui.label(
            egui::RichText::new(title)
                .color(crate::ui::theme::text_strong())
                .size(13.5)
                .strong(),
        );
        ui.add_space(4.0);
    }
    let language = app.ui_language;
    let recognition_mode = crate::i18n::tr(language, "Recognition mode:");
    let automatic = crate::i18n::tr(language, "Automatic");
    let automatic_mode = app
        .service_config
        .asr_streaming()
        .map(|streaming| {
            format!(
                "{} ({automatic})",
                crate::i18n::tr(
                    language,
                    if streaming {
                        "Native streaming"
                    } else {
                        "Whole utterance"
                    }
                )
            )
        })
        .unwrap_or_else(|| automatic.to_owned());
    let pseudo_streaming = crate::i18n::tr(language, "Pseudo-streaming");
    let filter_strength = crate::i18n::tr(language, "Filter strength");
    let pause_tolerance = crate::i18n::tr(language, "Pause tolerance");
    let default_preprocessing = app.service_config.default_audio_preprocessing();
    let preprocessing_models = app.audio_preprocessing_models();
    let preprocessing_action;
    let changed = {
        let recognition = app.recognition_settings_mut(source);
        let preprocessing_response = components::audio_preprocessing_selector(
            ui,
            ("audio_preprocessing", source),
            &mut recognition.preprocessing,
            default_preprocessing,
            false,
            &preprocessing_models,
            language,
        );
        let preprocessing_changed = preprocessing_response.response.changed();
        ui_director::egui::record_output(
            ui,
            "Audio preprocessing",
            ui_director::egui::ElementValue::None,
            preprocessing_response.response.rect,
        );
        preprocessing_action = preprocessing_response.action;
        let mode = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            components::setting_label_icon(ui, components::recognition_mode_icon());
            ui.label(
                egui::RichText::new(crate::i18n::tr(language, "Mode"))
                    .color(crate::ui::theme::text_strong())
                    .strong(),
            )
            .on_hover_text(recognition_mode);
            let previous = recognition.continuous_recognition;
            let selected_mode = if recognition.continuous_recognition {
                pseudo_streaming
            } else {
                &automatic_mode
            };
            components::combobox_ui(ui, ("recognition_mode", source), selected_mode, |ui| {
                components::selectable_value(
                    ui,
                    &mut recognition.continuous_recognition,
                    false,
                    &automatic_mode,
                );
                components::selectable_value(
                    ui,
                    &mut recognition.continuous_recognition,
                    true,
                    pseudo_streaming,
                );
            });
            recognition.continuous_recognition != previous
        });
        let mode_changed = mode.inner;
        ui_director::egui::record_output(
            ui,
            "Recognition mode",
            ui_director::egui::ElementValue::Text(if recognition.continuous_recognition {
                pseudo_streaming.to_owned()
            } else {
                automatic_mode.clone()
            }),
            mode.response.rect,
        );
        let speaker_label = |mode: xrtranslate_protocol::SpeakerSeparation| match mode {
            xrtranslate_protocol::SpeakerSeparation::Off => crate::i18n::tr(language, "Off"),
            xrtranslate_protocol::SpeakerSeparation::Conservative => {
                crate::i18n::tr(language, "Gentle")
            }
            xrtranslate_protocol::SpeakerSeparation::Balanced => {
                crate::i18n::tr(language, "Standard")
            }
            xrtranslate_protocol::SpeakerSeparation::Sensitive => {
                crate::i18n::tr(language, "Sensitive")
            }
        };
        let speaker_hint = |mode: xrtranslate_protocol::SpeakerSeparation| match mode {
            xrtranslate_protocol::SpeakerSeparation::Off => {
                crate::i18n::tr(language, "Off (Single speaker)")
            }
            xrtranslate_protocol::SpeakerSeparation::Conservative => {
                crate::i18n::tr(language, "Gentle (No mid-sentence cuts)")
            }
            xrtranslate_protocol::SpeakerSeparation::Balanced => {
                crate::i18n::tr(language, "Standard")
            }
            xrtranslate_protocol::SpeakerSeparation::Sensitive => {
                crate::i18n::tr(language, "Sensitive (Fast multi-speaker)")
            }
        };
        let speaker_separation_changed = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                components::setting_label_icon(ui, components::speaker_separation_icon());
                ui.label(
                    egui::RichText::new(crate::i18n::tr(language, "Speakers"))
                        .color(crate::ui::theme::text_strong())
                        .strong(),
                )
                .on_hover_text(crate::i18n::tr(language, "Speaker separation:"));
                let previous = recognition.speaker_separation;
                let selected_text = speaker_label(recognition.speaker_separation);
                components::combobox_ui(ui, ("speaker_separation", source), selected_text, |ui| {
                    for option in [
                        xrtranslate_protocol::SpeakerSeparation::Off,
                        xrtranslate_protocol::SpeakerSeparation::Conservative,
                        xrtranslate_protocol::SpeakerSeparation::Balanced,
                        xrtranslate_protocol::SpeakerSeparation::Sensitive,
                    ] {
                        components::selectable_value(
                            ui,
                            &mut recognition.speaker_separation,
                            option,
                            speaker_label(option),
                        )
                        .on_hover_text(speaker_hint(option));
                    }
                });
                recognition.speaker_separation != previous
            })
            .inner;
        let filter_percent = (recognition.background_noise * 100.0).round() as u32;
        let filter_tooltip = if matches!(language, crate::i18n::UiLanguage::Chinese) {
            format!("环境底噪过滤强度 ({filter_percent}%)：越高越不容易被环境杂音误触发，过低可能录入背景噪声")
        } else {
            format!("Background noise rejection ({filter_percent}%): higher filters out more ambient noise")
        };
        let background_response = components::ModernSlider::new(
            crate::i18n::tr(language, "Filter"),
            &mut recognition.background_noise,
            0.05..=0.8,
            0.30,
        )
        .record_label(filter_strength)
        .tooltip(&filter_tooltip)
        .icon(components::filter_strength_icon())
        .step(0.01)
        .percentage(true)
        .show(ui);
        let background_changed = background_response.drag_stopped()
            || (background_response.changed() && !background_response.dragged());
        let pause_changed = if recognition.continuous_recognition {
            false
        } else {
            let raw_pause_ms = crate::pause_tolerance_to_ms(recognition.pause_tolerance);
            let rounded_pause_ms = ((raw_pause_ms + 5) / 10) * 10;
            let pause_tooltip = if matches!(language, crate::i18n::UiLanguage::Chinese) {
                format!(
                    "停顿断句等待 ({rounded_pause_ms} ms)：说话停顿达到该时长即刻送交翻译（向左更积极迅速，向右等待更完整长句）"
                )
            } else {
                format!(
                    "Pause threshold ({rounded_pause_ms} ms): speech pauses reaching this duration trigger translation immediately"
                )
            };
            let response = components::ModernSlider::new(
                crate::i18n::tr(language, "Silence"),
                &mut recognition.pause_tolerance,
                0.0..=1.0,
                crate::client_settings::DEFAULT_PAUSE_TOLERANCE,
            )
            .record_label(pause_tolerance)
            .tooltip(&pause_tooltip)
            .icon(components::pause_tolerance_icon())
            .step(0.0125)
            .display_value(format!("{rounded_pause_ms} ms"))
            .show(ui);
            response.drag_stopped() || (response.changed() && !response.dragged())
        };
        preprocessing_changed
            || mode_changed
            || speaker_separation_changed
            || background_changed
            || pause_changed
    };
    if changed {
        app.set_audio_adaptation(source);
    }
    if let Some(action) = preprocessing_action {
        app.apply_audio_preprocessing_action(action);
    }
}

pub(crate) fn render_capture_control(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    source: CaptureSource,
) {
    let microphone = source == CaptureSource::Microphone;
    let enabled = app.input_enabled(source);
    let (id, label) = match (microphone, enabled) {
        (true, true) => (
            "microphone_input",
            "Turn off microphone input (including meetings)",
        ),
        (true, false) => (
            "microphone_input",
            "Turn on microphone input (including meetings)",
        ),
        (false, true) => ("system_audio_input", "Turn off system audio translation"),
        (false, false) => ("system_audio_input", "Turn on system audio translation"),
    };
    let size = egui::vec2(
        components::INPUT_TOGGLE_SIZE + ui.spacing().item_spacing.x + components::AUDIO_METER_WIDTH,
        components::INPUT_TOGGLE_SIZE,
    );
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            if components::input_toggle(
                ui,
                id,
                enabled,
                microphone,
                crate::i18n::tr(app.ui_language, label),
            )
            .clicked()
            {
                if microphone {
                    app.set_microphone_enabled(!enabled, Some(ui.ctx().clone()));
                } else {
                    app.set_system_audio_enabled(!enabled, Some(ui.ctx().clone()));
                }
            }
            render_audio_level(app, ui, source);
        },
    );
}

fn render_audio_level(app: &crate::XRTranslateApp, ui: &mut egui::Ui, source: CaptureSource) {
    let (id, level, vad_active) = match source {
        CaptureSource::Microphone => ("microphone", &app.input_level, &app.microphone_vad_active),
        CaptureSource::SystemAudio => (
            "system_audio",
            &app.loopback_level,
            &app.loopback_vad_active,
        ),
        CaptureSource::Both => return,
    };
    let level = f32::from_bits(level.load(std::sync::atomic::Ordering::Relaxed)).clamp(0.0, 1.0);
    let decibels = 20.0 * level.max(0.000_001).log10();
    let raw_fraction = ((decibels + 60.0) / 60.0).clamp(0.0, 1.0);
    let active = vad_active.load(std::sync::atomic::Ordering::Relaxed);

    components::segmented_audio_meter(ui, id, raw_fraction, active, app.input_capturing(source));
}

fn render_input_channels(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    mut render: impl FnMut(&mut crate::XRTranslateApp, &mut egui::Ui, CaptureSource),
) {
    let sources = app.capture_source.routes();
    let columns = if crate::ui::layout::should_stack(ui.available_width(), sources.len(), 360.0) {
        1
    } else {
        sources.len()
    };
    ui.columns(columns, |columns| {
        for (index, &source) in sources.iter().enumerate() {
            let column = index % columns.len();
            let ui = &mut columns[column];
            if index > 0 && column == 0 {
                ui.add_space(8.0);
            }
            ui.push_id(source, |ui| render(app, ui, source));
        }
    });
}

fn render_capture_device_selector(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    source: CaptureSource,
    highlight_age: Option<f32>,
) {
    let microphone = source == CaptureSource::Microphone;
    ui.label(crate::i18n::tr(
        app.ui_language,
        if microphone {
            "Microphone"
        } else {
            "System Audio"
        },
    ));
    if microphone {
        let previous_device = app.selected_device_id.clone();
        let current_name = app
            .devices
            .iter()
            .find(|device| device.id == app.selected_device_id)
            .map(|device| device.name.as_str())
            .unwrap_or(crate::i18n::tr(app.ui_language, "Default microphone"));
        let mut options = vec![(
            String::new(),
            crate::i18n::tr(app.ui_language, "Default microphone").to_string(),
        )];
        options.extend(
            app.devices
                .iter()
                .map(|device| (device.id.clone(), device.name.clone())),
        );
        let combo_id = ui.make_persistent_id("mic_device_selector");
        if components::searchable_combobox(
            ui,
            "mic_device_selector",
            current_name,
            &mut app.selected_device_id,
            &options,
        ) {
            app.switch_capture_device(source, previous_device);
        }
        if let Some(age) = highlight_age {
            ui_director::egui::feedback::paint_control_guidance(
                ui.painter(),
                combo_id,
                None,
                MIC_SILENCE_HIGHLIGHT,
                age,
                true,
            );
        }
    } else {
        render_system_audio_input_selector(app, ui, "loopback_device_selector");
    }
}

fn render_system_audio_input_selector(
    app: &mut crate::XRTranslateApp,
    ui: &mut egui::Ui,
    combo_id: &'static str,
) {
    match app.system_audio_input.clone() {
        crate::SystemAudioInputSelection::Application { application } => {
            let available = app
                .audio_applications
                .iter()
                .any(|candidate| candidate.id == application.id.0);
            let status = if available {
                crate::i18n::tr(app.ui_language, "Application audio")
            } else {
                crate::i18n::tr(app.ui_language, "Not running")
            };
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("{} · {status}", application.display_name)).color(
                        if available {
                            crate::ui::theme::text_strong()
                        } else {
                            crate::ui::theme::danger()
                        },
                    ),
                )
                .truncate(),
            )
            .on_hover_text(format!(
                "{}\n{}",
                application.display_name,
                crate::i18n::tr(
                    app.ui_language,
                    "Configured by the applied Audio Studio route",
                )
            ));
            if components::edit_button(ui, crate::i18n::tr(app.ui_language, "Edit in Audio Studio"))
                .clicked()
            {
                app.open_audio_studio();
            }
        }
        crate::SystemAudioInputSelection::Endpoint { .. } => {
            if app.loopback_devices.is_empty() {
                ui.label(crate::i18n::tr(
                    app.ui_language,
                    "System audio capture is unavailable on this host",
                ));
                return;
            }
            let previous_device = app.selected_loopback_device_id.clone();
            let current_name = app
                .loopback_devices
                .iter()
                .find(|device| device.id == app.selected_loopback_device_id)
                .map(|device| device.name.as_str())
                .unwrap_or(crate::i18n::tr(
                    app.ui_language,
                    "Default render output (loopback)",
                ));
            let mut loopback_options = vec![(
                String::new(),
                crate::i18n::tr(app.ui_language, "Default render output (loopback)").to_string(),
            )];
            for device in &app.loopback_devices {
                loopback_options.push((device.id.clone(), device.name.clone()));
            }
            if components::searchable_combobox(
                ui,
                combo_id,
                current_name,
                &mut app.selected_loopback_device_id,
                &loopback_options,
            ) {
                app.switch_capture_device(CaptureSource::SystemAudio, previous_device);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_monitor_triggers_after_grace_period_and_clears_on_sound() {
        let mut monitor = MicrophoneSilenceMonitor::default();
        let t0 = Instant::now();

        assert!(monitor.update(t0, true, 0.0, false).is_some());
        assert_eq!(monitor.alert_age(t0), None);

        let t1 = t0 + Duration::from_secs(2);
        assert!(monitor.update(t1, true, 0.0005, false).is_some());
        assert_eq!(monitor.alert_age(t1), None);

        let t2 = t0 + Duration::from_secs(3);
        assert!(monitor.update(t2, true, 0.0, false).is_some());
        assert!(monitor.alert_age(t2).is_some());

        // Real microphone signal immediately clears the alert and proves mic works for this session
        let t3 = t2 + Duration::from_millis(500);
        assert_eq!(monitor.update(t3, true, 0.02, false), None);
        assert_eq!(monitor.alert_age(t3), None);

        // Staying quiet afterward while listening to others must never re-trigger the alert
        let t4 = t3 + Duration::from_secs(30);
        assert_eq!(monitor.update(t4, true, 0.0, false), None);
        assert_eq!(monitor.alert_age(t4), None);
    }

    #[test]
    fn switching_device_keeps_alert_open_until_new_microphone_hears_sound() {
        let mut monitor = MicrophoneSilenceMonitor::default();
        let t0 = Instant::now();
        monitor.update(t0, true, 0.0, false);
        let t1 = t0 + Duration::from_secs(3);
        monitor.update(t1, true, 0.0, false);
        assert!(monitor.alert_age(t1).is_some());

        // Switching mic keeps the surfaced selector visible while testing the new device
        monitor.on_device_changed();
        let t2 = t1 + Duration::from_millis(200);
        assert!(monitor.update(t2, true, 0.0, false).is_some());
        assert!(monitor.alert_age(t2).is_some());

        // Speaking into the new working mic dismisses it immediately
        let t3 = t2 + Duration::from_millis(200);
        assert_eq!(monitor.update(t3, true, 0.01, true), None);
        assert_eq!(monitor.alert_age(t3), None);

        // Stopping translation resets everything cleanly
        monitor.update(t3 + Duration::from_secs(1), false, 0.0, false);
        assert_eq!(monitor.alert_age(t3 + Duration::from_secs(1)), None);
    }
}
