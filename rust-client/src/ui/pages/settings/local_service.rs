use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eframe::egui;
use parking_lot::Mutex;
use xrtranslate_client_core::{
    lan_discovery::{DiscoveredServer, LanDiscoveryHandle, local_lan_ipv4_addresses},
    saved_servers::SavedServersRegistry,
};
use xrtranslate_config::{
    ServerIdentity, is_server_lan_sharing_enabled, set_server_lan_sharing,
};
use xrtranslate_protocol::{ConnectedDeviceSummary, ServerIdentityUpdate};

use crate::{
    i18n::tr,
    ui::{components, layout, theme},
};

type PendingDevices = Arc<Mutex<Option<Result<Vec<ConnectedDeviceSummary>, String>>>>;
type PendingAction = Arc<Mutex<Option<Result<String, String>>>>;

#[derive(Default)]
struct LocalServiceState {
    initialized: bool,
    instance_id: String,
    display_name: String,
    saved_display_name: String,
    lan_sharing: bool,
    lan_port: u16,
    lan_ips: Vec<String>,
    devices: Vec<ConnectedDeviceSummary>,
    last_devices_poll: Option<Instant>,
    pending_devices: Option<PendingDevices>,
    pending_action: Option<PendingAction>,
    discovery: Option<LanDiscoveryHandle>,
    discovered: Vec<DiscoveredServer>,
    last_discovery_refresh: Option<Instant>,
    saved_servers: SavedServersRegistry,
    show_advanced_url: bool,
    status_note: Option<String>,
    error_note: Option<String>,
}

impl LocalServiceState {
    fn ensure_initialized(&mut self, project_root: &PathBuf, runtime_root: &PathBuf) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        match ServerIdentity::load_or_create(runtime_root) {
            Ok(identity) => {
                self.instance_id = identity.instance_id;
                self.display_name = identity.display_name.clone();
                self.saved_display_name = identity.display_name;
            }
            Err(error) => {
                self.error_note = Some(error.to_string());
            }
        }
        if let Ok((lan, _host, port)) =
            is_server_lan_sharing_enabled(&project_root.join("config.json"), project_root)
        {
            self.lan_sharing = lan;
            self.lan_port = port;
        } else {
            self.lan_port = 7654;
        }
        self.lan_ips = local_lan_ipv4_addresses()
            .into_iter()
            .map(|ip| ip.to_string())
            .collect();
        self.saved_servers = SavedServersRegistry::load(runtime_root);
        self.discovery = Some(LanDiscoveryHandle::start());
    }

    fn is_self_server(&self, server: &DiscoveredServer) -> bool {
        if server.instance_id == self.instance_id {
            return true;
        }
        server.port == self.lan_port
            && (crate::backend::is_local_server(&server.ws_url())
                || self.lan_ips.iter().any(|ip| ip == &server.host))
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.pending_devices.as_ref().and_then(|p| p.lock().take()) {
            self.pending_devices = None;
            self.last_devices_poll = Some(Instant::now());
            match result {
                Ok(list) => self.devices = list,
                Err(_) => self.devices.clear(),
            }
        }
        if let Some(result) = self.pending_action.as_ref().and_then(|p| p.lock().take()) {
            self.pending_action = None;
            match result {
                Ok(note) => {
                    self.status_note = Some(note);
                    self.error_note = None;
                }
                Err(error) => {
                    self.error_note = Some(error);
                }
            }
        }
        if self.pending_devices.is_none()
            && self
                .last_devices_poll
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(2))
        {
            self.refresh_devices(ctx);
        }
        if let Some(discovery) = &self.discovery
            && self
                .last_discovery_refresh
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(800))
        {
            self.last_discovery_refresh = Some(Instant::now());
            self.discovered = discovery.snapshot();
        }
        ctx.request_repaint_after(Duration::from_millis(800));
    }

    fn refresh_devices(&mut self, ctx: &egui::Context) {
        let slot: PendingDevices = Arc::new(Mutex::new(None));
        self.pending_devices = Some(Arc::clone(&slot));
        let port = self.lan_port;
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("xrt-poll-devices".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())
                    .and_then(|rt| {
                        rt.block_on(async move {
                            let client = reqwest::Client::builder()
                                .no_proxy()
                                .timeout(Duration::from_millis(800))
                                .build()
                                .map_err(|e| e.to_string())?;
                            let resp = client
                                .get(format!("http://127.0.0.1:{port}/devices"))
                                .send()
                                .await
                                .map_err(|e| e.to_string())?;
                            resp.error_for_status()
                                .map_err(|e| e.to_string())?
                                .json::<Vec<ConnectedDeviceSummary>>()
                                .await
                                .map_err(|e| e.to_string())
                        })
                    });
                *slot.lock() = Some(result);
                ctx.request_repaint();
            })
            .ok();
    }

    fn disconnect_remote_device(&mut self, session_id: u64, ctx: &egui::Context) {
        let slot: PendingAction = Arc::new(Mutex::new(None));
        self.pending_action = Some(Arc::clone(&slot));
        let port = self.lan_port;
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("xrt-kick-device".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())
                    .and_then(|rt| {
                        rt.block_on(async move {
                            let client = reqwest::Client::builder()
                                .no_proxy()
                                .timeout(Duration::from_secs(2))
                                .build()
                                .map_err(|e| e.to_string())?;
                            let resp = client
                                .delete(format!("http://127.0.0.1:{port}/devices/{session_id}"))
                                .send()
                                .await
                                .map_err(|e| e.to_string())?;
                            resp.error_for_status()
                                .map(|_| "Device disconnected".to_owned())
                                .map_err(|e| e.to_string())
                        })
                    });
                *slot.lock() = Some(result);
                ctx.request_repaint();
            })
            .ok();
        self.devices.retain(|d| d.session_id != session_id);
    }

    fn save_display_name(&mut self, runtime_root: &PathBuf, ctx: &egui::Context) {
        let trimmed = self.display_name.trim().to_owned();
        if trimmed.is_empty() {
            self.error_note = Some("Display name cannot be empty".to_owned());
            return;
        }
        let identity = ServerIdentity {
            instance_id: self.instance_id.clone(),
            display_name: trimmed.clone(),
        };
        if let Err(error) = identity.save(runtime_root) {
            self.error_note = Some(error.to_string());
            return;
        }
        self.saved_display_name = trimmed.clone();
        self.status_note = Some("Display name saved".to_owned());
        self.error_note = None;

        let port = self.lan_port;
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("xrt-update-identity".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(async move {
                        if let Ok(client) = reqwest::Client::builder()
                            .no_proxy()
                            .timeout(Duration::from_secs(2))
                            .build()
                        {
                            let _ = client
                                .put(format!("http://127.0.0.1:{port}/server/identity"))
                                .json(&ServerIdentityUpdate {
                                    display_name: trimmed,
                                })
                                .send()
                                .await;
                        }
                    });
                }
                ctx.request_repaint();
            })
            .ok();
    }
}

pub(super) fn render(app: &mut crate::XRTranslateApp, ui: &mut egui::Ui) {
    let language = app.ui_language;
    let project_root = app.project_root();
    let runtime_root = app.backend_manager.runtime_layout().runtime_root().to_path_buf();
    let state_handle = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<LocalServiceState>>>(egui::Id::unique(
            "settings_local_service_state",
        ))
        .clone()
    });
    let mut state = state_handle.lock();
    state.ensure_initialized(&project_root, &runtime_root);
    state.poll(ui.ctx());

    // Card 1: Local Service & LAN Sharing
    components::section(ui, tr(language, "Backend"), |ui| {
        ui.label(format!("{}:", tr(language, "Runtime Directory")));
        ui.add(
            egui::Label::new(
                egui::RichText::new(runtime_root.display().to_string())
                    .color(theme::text_weak()),
            )
            .wrap(),
        );
        ui.add_space(10.0);

        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(tr(language, "Device name:"))
                    .color(theme::text_strong())
                    .strong(),
            );
            components::text_edit_ui(
                ui,
                "local_service_display_name",
                egui::TextEdit::singleline(&mut state.display_name).desired_width(220.0),
            );
            let dirty = state.display_name.trim() != state.saved_display_name
                && !state.display_name.trim().is_empty();
            if components::secondary_button_enabled(ui, tr(language, "Save"), dirty).clicked() {
                state.save_display_name(&runtime_root, ui.ctx());
            }
        });
        ui.add_space(8.0);

        let mut allow_lan = state.lan_sharing;
        if components::checkbox(
            ui,
            &mut allow_lan,
            tr(language, "Allow LAN devices (PICO / Mobile)"),
        )
        .changed()
        {
            match set_server_lan_sharing(&project_root.join("config.json"), &project_root, allow_lan)
            {
                Ok(()) => {
                    state.lan_sharing = allow_lan;
                    state.status_note = Some(
                        tr(
                            language,
                            "Saved. Restart local service to apply network binding.",
                        )
                        .to_owned(),
                    );
                    state.error_note = None;
                }
                Err(error) => {
                    state.error_note = Some(error);
                }
            }
        }

        if state.lan_sharing && !state.lan_ips.is_empty() {
            ui.add_space(6.0);
            ui.weak(tr(language, "LAN addresses:"));
            let port = state.lan_port;
            for ip in &state.lan_ips {
                let endpoint = format!("{ip}:{port}");
                ui.horizontal(|ui| {
                    ui.monospace(&endpoint);
                    if components::copy_button(ui, tr(language, "Copy")).clicked() {
                        ui.ctx().copy_text(endpoint);
                    }
                });
            }
        }

        if let Some(note) = &state.status_note {
            ui.add_space(4.0);
            ui.weak(note);
        }
        if let Some(error) = &state.error_note {
            ui.add_space(4.0);
            ui.colored_label(theme::danger(), error);
        }
    });

    ui.add_space(14.0);

    // Card 2: Connected Devices
    components::section(ui, tr(language, "Connected Devices"), |ui| {
        if state.devices.is_empty() {
            ui.weak(tr(language, "No external devices connected"));
        } else {
            let mut kick_id = None;
            for device in &state.devices {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&device.client_name);
                    ui.weak(format!("[{}]", device.client_platform));
                    ui.weak(&device.peer_ip);
                    ui.weak(format!("{} -> {}", device.source_lang, device.target_lang));
                    ui.weak(if device.active_capture {
                        tr(language, "Listening")
                    } else {
                        tr(language, "Paused")
                    });
                    if components::secondary_button(ui, tr(language, "Disconnect")).clicked() {
                        kick_id = Some(device.session_id);
                    }
                });
                ui.add_space(4.0);
            }
            if let Some(session_id) = kick_id {
                state.disconnect_remote_device(session_id, ui.ctx());
            }
        }
    });

    ui.add_space(14.0);

    // Card 3: Connection Target (This PC vs Remembered / Discovered LAN PCs)
    components::section(ui, tr(language, "Server"), |ui| {
        let local_ws = format!("ws://127.0.0.1:{}/ws", state.lan_port);
        let is_local = crate::backend::is_local_server(&app.server_url);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(tr(language, "Current target:"))
                    .color(theme::text_strong())
                    .strong(),
            );
            ui.monospace(&app.server_url);
            if !is_local
                && components::secondary_button(ui, tr(language, "Use This PC")).clicked()
            {
                app.server_url = local_ws;
                app.save_settings();
            }
        });

        let mut target_url_to_apply: Option<(String, Option<DiscoveredServer>)> = None;
        let mut forget_id: Option<String> = None;
        let mut save_registry = false;

        if !state.saved_servers.servers.is_empty() {
            ui.add_space(8.0);
            ui.weak(tr(language, "Remembered PCs"));
            for server in &mut state.saved_servers.servers {
                let candidate_ws = server.ws_url();
                let active = app.server_url == candidate_ws;
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&server.display_name);
                    ui.weak(format!("{}:{}", server.last_known_host, server.port));
                    if components::checkbox(
                        ui,
                        &mut server.auto_connect,
                        tr(language, "Auto"),
                    )
                    .changed()
                    {
                        save_registry = true;
                    }
                    if components::secondary_button_enabled(
                        ui,
                        if active {
                            tr(language, "Active")
                        } else {
                            tr(language, "Switch")
                        },
                        !active,
                    )
                    .clicked()
                    {
                        target_url_to_apply = Some((candidate_ws, None));
                    }
                    if components::secondary_button(ui, tr(language, "Forget")).clicked() {
                        forget_id = Some(server.instance_id.clone());
                    }
                });
            }
        }

        let remote_discovered: Vec<_> = state
            .discovered
            .iter()
            .filter(|s| !state.is_self_server(s))
            .cloned()
            .collect();
        if !remote_discovered.is_empty() {
            ui.add_space(8.0);
            ui.weak(tr(language, "Discovered LAN PCs"));
            for server in remote_discovered {
                let ws_url = server.ws_url();
                let active = app.server_url == ws_url;
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&server.display_name);
                    ui.weak(format!("{}:{} ({} ms)", server.host, server.port, server.rtt_ms));
                    if components::secondary_button_enabled(
                        ui,
                        if active {
                            tr(language, "Active")
                        } else {
                            tr(language, "Connect")
                        },
                        !active,
                    )
                    .clicked()
                    {
                        target_url_to_apply = Some((ws_url, Some(server)));
                    }
                });
            }
        }

        if let Some(id) = forget_id
            && state.saved_servers.forget(&id)
        {
            save_registry = true;
        }
        if let Some((url, maybe_discovered)) = target_url_to_apply {
            if let Some(server) = maybe_discovered {
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                state.saved_servers.upsert_connected(
                    &server.instance_id,
                    &server.display_name,
                    &server.host,
                    server.port,
                    now_ms,
                );
                save_registry = true;
            }
            app.server_url = url;
            app.save_settings();
        }
        if save_registry {
            let _ = state.saved_servers.save(&runtime_root);
        }

        ui.add_space(8.0);
        components::checkbox(
            ui,
            &mut state.show_advanced_url,
            tr(language, "Advanced URL"),
        );
        if state.show_advanced_url {
            ui.add_space(4.0);
            let compact = ui.available_width() < 480.0;
            if compact {
                ui.vertical(|ui| {
                    ui.label("URL:");
                    ui.add_space(4.0);
                    let response = components::text_edit_ui(
                        ui,
                        "settings_server_url",
                        egui::TextEdit::singleline(&mut app.server_url)
                            .desired_width(ui.available_width()),
                    );
                    if ui_director::egui::text_response(
                        ui,
                        "Backend WebSocket URL",
                        &mut app.server_url,
                        response,
                    )
                    .changed()
                    {
                        app.save_settings();
                    }
                });
            } else {
                layout::flow_row(ui, |ui| {
                    ui.label("URL:");
                    let response = components::text_edit_ui(
                        ui,
                        "settings_server_url",
                        egui::TextEdit::singleline(&mut app.server_url)
                            .desired_width((ui.available_width() - 100.0).clamp(240.0, 360.0)),
                    );
                    if ui_director::egui::text_response(
                        ui,
                        "Backend WebSocket URL",
                        &mut app.server_url,
                        response,
                    )
                    .changed()
                    {
                        app.save_settings();
                    }
                });
            }
        }
    });
}
