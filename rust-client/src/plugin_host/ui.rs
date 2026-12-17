use super::*;
use crate::{i18n::tr, ui::components};
use xrtranslate_plugin::Widget;
mod scene;

#[derive(Default)]
pub(super) struct PageState {
    composer: components::text_composer::TextComposer,
    pub(super) surface: xrtranslate_plugin::surface::Renderer,
    inputs: BTreeMap<String, (String, String)>,
    scenes: BTreeMap<String, (u64, scene::Scene)>,
}
impl Host {
    pub fn page_content_bounds(
        &self,
        id: PluginId,
    ) -> Option<&xrtranslate_plugin::surface::ContentBounds> {
        self.installed
            .get(id.as_str())?
            .page
            .surface
            .content_bounds()
    }

    pub fn composer(&mut self, id: PluginId) -> &mut components::text_composer::TextComposer {
        &mut self
            .installed
            .get_mut(id.as_str())
            .expect("installed page")
            .page
            .composer
    }
    pub fn ui_action(&self, id: PluginId, value: Value) -> Result<(), String> {
        self.installed
            .get(id.as_str())
            .and_then(|p| p.process.as_ref())
            .ok_or("Plugin unavailable")?
            .send(Message::Event {
                name: "ui".into(),
                value,
            })
    }
    pub fn page(
        &mut self,
        ui: &mut egui::Ui,
        id: PluginId,
        language: UiLanguage,
    ) -> Vec<(String, bool)> {
        let Some(entry) = self.installed.get_mut(id.as_str()) else {
            ui.label(tr(language, "Plugin is not installed"));
            return Vec::new();
        };
        if entry.settings.enabled && entry.error.is_none() && !entry.demand {
            entry.demand = true;
            ui.ctx().request_repaint();
        }
        if let Some(process) = &mut entry.process
            && process
                .view()
                .iter()
                .any(|widget| matches!(widget, Widget::Surface))
        {
            if let Err(error) = entry.page.surface.show(
                ui,
                id.as_str(),
                &format!("plugin:{id}"),
                process,
                json!({"theme":crate::ui::theme::context_theme(ui.ctx())}),
                |paint| xrtranslate_client_core::ui::surface::paint(id.as_str(), paint),
                |resource| self.playback.texture(id.as_str(), resource),
            ) {
                entry.error = Some(error);
            }
            plugin_error_notice(ui, language, entry);
            return Vec::new();
        }
        ui.heading(entry.manifest.title.get(locale(language)));
        ui.add_space(12.0);
        let mut actions = Vec::new();
        let mut contributions = Vec::new();
        if let Some(process) = &entry.process {
            let widgets = process.view();
            ui.push_id(id, |ui| {
                render(
                    ui,
                    &widgets,
                    &mut entry.page,
                    language,
                    &mut actions,
                    &mut contributions,
                )
            });
            for value in actions {
                if let Err(error) = process.send(Message::Event {
                    name: "ui".into(),
                    value,
                }) {
                    entry.error = Some(error);
                }
            }
        }
        plugin_error_notice(ui, language, entry);
        contributions
    }
    pub fn settings(&mut self, ui: &mut egui::Ui, language: UiLanguage) {
        let open = ui
            .horizontal(|ui| {
                #[cfg(not(target_os = "android"))]
                self.import_control(ui, language);
                components::open_button(ui, tr(language, "Plugin folder")).clicked()
            })
            .inner;
        if open {
            self.scan_stamp = None;
            self.next_scan = std::time::Instant::now();
            match std::fs::create_dir_all(&self.directory) {
                Ok(()) => {
                    #[cfg(any(windows, target_os = "linux"))]
                    if let Err(error) = crate::file_dialog::open_directory(&self.directory) {
                        self.error = Some(error.to_string());
                    }
                    #[cfg(not(any(windows, target_os = "linux")))]
                    if let Ok(url) = reqwest::Url::from_directory_path(&self.directory) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(url.to_string()));
                    }
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        let mut enable = None;
        let mut edition = None;
        for (id, entry) in &mut self.installed {
            components::card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let lang = locale(language);
                    if let Some(packages) = self.catalog.providers.get(id).filter(|p| p.len() > 1) {
                        for package in packages {
                            let manifest = &package.manifest;
                            let title = manifest.title.get(lang);
                            let label = if packages
                                .iter()
                                .filter(|p| p.manifest.title.get(lang) == title)
                                .count()
                                > 1
                            {
                                format!("{title} ({})", manifest.id)
                            } else {
                                title.to_owned()
                            };
                            let active = manifest.id == entry.manifest.id;
                            if components::selectable_label(ui, active, label)
                                .on_hover_text(&manifest.id)
                                .clicked()
                                && !active
                            {
                                edition = Some((id.clone(), manifest.id.clone()));
                            }
                        }
                    } else {
                        ui.label(entry.manifest.title.get(lang));
                    }
                    let mut enabled = entry.settings.enabled;
                    if components::toggle_with_label(ui, &mut enabled, tr(language, "Enable"))
                        .changed()
                    {
                        enable = Some((id.clone(), enabled));
                    }
                });
                plugin_error_notice(ui, language, entry);
                if !entry.manifest.page
                    && let Some(process) = &entry.process
                {
                    let mut actions = Vec::new();
                    ui.push_id(id, |ui| {
                        render(
                            ui,
                            &process.view(),
                            &mut entry.page,
                            language,
                            &mut actions,
                            &mut Vec::new(),
                        )
                    });
                    for value in actions {
                        if let Err(error) = process.send(Message::Event {
                            name: "ui".into(),
                            value,
                        }) {
                            entry.error = Some(error);
                        }
                    }
                }
            });
        }
        if let Some((id, choice)) = edition
            && let Err(error) = self.select_package(&id, &choice)
        {
            self.error = Some(error);
        }
        if let Some((id, enabled)) = enable
            && let Err(error) = self.set_enabled(&id, enabled)
        {
            self.error = Some(error);
        }
        if let Some(error) = &self.error {
            components::error_notice(ui, language, error);
        }
    }
}

fn plugin_error_notice(ui: &mut egui::Ui, language: UiLanguage, entry: &Installed) {
    if let Some(error) = &entry.error {
        ui.push_id(&entry.manifest.id, |ui| {
            let title = entry.manifest.title.get(locale(language));
            components::error_notice(ui, language, &format!("{title}: {error}"));
        });
    }
}

fn render(
    ui: &mut egui::Ui,
    widgets: &[Widget],
    state: &mut PageState,
    language: UiLanguage,
    actions: &mut Vec<Value>,
    contributions: &mut Vec<(String, bool)>,
) {
    for widget in widgets {
        let lang = locale(language);
        match widget {
            Widget::Surface => {}
            Widget::Label { text } => {
                ui.label(text.get(lang));
            }
            Widget::Heading { text } => {
                ui.heading(text.get(lang));
            }
            Widget::Row { children } => {
                ui.horizontal_wrapped(|ui| {
                    render(ui, children, state, language, actions, contributions)
                });
            }
            Widget::Card { children } => {
                components::card(ui, |ui| {
                    render(ui, children, state, language, actions, contributions)
                });
            }
            Widget::Link { text, url } => {
                ui.hyperlink_to(text.get(lang), url);
            }
            Widget::Column { children } => {
                ui.vertical(|ui| render(ui, children, state, language, actions, contributions));
            }
            Widget::Button {
                id,
                label,
                enabled,
                primary,
            } => {
                ui.push_id(id, |ui| {
                    let clicked = if *primary {
                        components::primary_button_enabled(ui, label.get(lang), *enabled).clicked()
                    } else {
                        ui.add_enabled_ui(*enabled, |ui| components::button(ui, label.get(lang)))
                            .inner
                            .clicked()
                    };
                    if clicked {
                        actions.push(json!({"id":id}));
                    }
                });
            }
            Widget::Input {
                id,
                label,
                value,
                enabled,
            } => {
                ui.push_id(id, |ui| {
                    let (local, remote) = state
                        .inputs
                        .entry(id.clone())
                        .or_insert_with(|| (value.clone(), value.clone()));
                    if remote != value {
                        if local == remote {
                            *local = value.clone();
                        }
                        *remote = value.clone();
                    }
                    let response = ui
                        .add_enabled_ui(*enabled, |ui| {
                            components::singleline_input(
                                ui,
                                local,
                                label.get(lang),
                                ui.available_width().clamp(80.0, 520.0),
                                false,
                            )
                        })
                        .inner;
                    let submit =
                        response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if response.changed() || submit {
                        actions.push(json!({"id":id,"value":local,"submit":submit}));
                    }
                });
            }
            Widget::Toggle {
                id,
                label,
                value,
                enabled,
            } => {
                ui.push_id(id, |ui| {
                    let mut value = *value;
                    if ui
                        .add_enabled_ui(*enabled, |ui| {
                            components::toggle_with_label(ui, &mut value, label.get(lang))
                        })
                        .inner
                        .changed()
                    {
                        actions.push(json!({"id":id,"value":value}));
                    }
                });
            }
            Widget::Select {
                id,
                label: _,
                value,
                choices,
            } => {
                ui.push_id(id, |ui| {
                    let mut selected = value.clone();
                    let options: Vec<_> = choices
                        .iter()
                        .map(|(key, text)| (key.clone(), text.get(lang).to_owned()))
                        .collect();
                    let current = options
                        .iter()
                        .find(|(key, _)| key == value)
                        .map(|(_, text)| text.as_str())
                        .unwrap_or(value);
                    components::searchable_combobox(ui, id, current, &mut selected, &options);
                    if &selected != value {
                        actions.push(json!({"id":id,"value":selected}));
                    }
                });
            }
            Widget::Number {
                id,
                label,
                value,
                min,
                max,
            } => {
                ui.push_id(id, |ui| {
                    let mut number = *value;
                    if components::number_input(ui, &mut number, label.get(lang), *min..=*max)
                        .changed()
                    {
                        actions.push(json!({"id":id,"value":number}));
                    }
                });
            }
            Widget::Scene { id, scene: data } => {
                let (revision, scene) = state
                    .scenes
                    .entry(id.clone())
                    .or_insert_with(|| (data.revision, scene::Scene::default()));
                if *revision != data.revision {
                    *scene = scene::Scene::default();
                    *revision = data.revision;
                }
                scene.show(ui, data);
            }
            Widget::Host {
                capability,
                enabled,
            } => contributions.push((capability.clone(), *enabled)),
            Widget::Busy => {
                ui.spinner();
            }
            Widget::Error { message } => {
                components::error_notice(ui, language, message);
            }
        }
    }
}
