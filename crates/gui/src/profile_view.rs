// SPDX-License-Identifier: GPL-3.0-or-later
use crate::startup::{self, Change, Selection, Startup};
use cmp_driver::{
    Gpu, NamedRequest, delete_named_profile, load_named_profile, named_profile_dir, named_profiles,
};
use eframe::egui::{self, Context, Ui};
use std::path::PathBuf;

enum Pending {
    Apply(Selection, u32),
    Delete(String),
    Startup(Option<Selection>),
}

pub enum Action {
    Apply(NamedRequest),
    Startup(Change),
}

#[derive(Default)]
pub struct Profiles {
    directory: Option<PathBuf>,
    names: Vec<String>,
    selected: Option<String>,
    name: String,
    pending: Option<Pending>,
    error: Option<String>,
    startup: Option<Startup>,
    active: Option<Selection>,
    startup_error: Option<String>,
}

impl Profiles {
    pub fn new() -> Self {
        let mut profiles = Self::default();
        match named_profile_dir() {
            Ok(dir) => {
                profiles.directory = Some(dir);
                profiles.refresh();
            }
            Err(e) => profiles.error = Some(e),
        }
        match Startup::current() {
            Ok(startup) => {
                profiles.startup = Some(startup);
                profiles.refresh_startup();
            }
            Err(e) => profiles.startup_error = Some(e),
        }
        profiles
    }

    pub fn saved(&mut self, name: &str) {
        self.name.clear();
        self.refresh();
        if self.names.iter().any(|n| n == name) {
            self.selected = Some(name.into());
        }
    }

    pub fn refresh_startup(&mut self) {
        let Some(startup) = &self.startup else { return };
        match startup.load() {
            Ok(active) => {
                self.active = active;
                self.startup_error = None;
            }
            Err(e) => self.startup_error = Some(e),
        }
    }

    pub fn startup_changed(&mut self) -> Result<String, String> {
        self.refresh_startup();
        if let Some(e) = &self.startup_error {
            return Err(e.clone());
        }
        Ok(match &self.active {
            Some(selection) => format!("{} will apply {}.", selection.name, startup::WHEN),
            None => "Startup profile disabled.".into(),
        })
    }

    fn refresh(&mut self) {
        let Some(dir) = &self.directory else { return };
        match named_profiles(dir) {
            Ok(names) => {
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|name| !names.contains(name))
                {
                    self.selected = None;
                }
                self.names = names;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn select_for(&self, gpu: &Gpu) -> Result<Selection, String> {
        let (Some(name), Some(dir)) = (&self.selected, &self.directory) else {
            return Err("Select a named profile".into());
        };
        Ok(Selection {
            name: name.clone(),
            pci: gpu.pci.clone(),
            profile: load_named_profile(dir, name)?,
        })
    }

    pub fn show(&mut self, ui: &mut Ui, gpu: Option<&Gpu>) -> Option<(PathBuf, String)> {
        let mut save = None;
        ui.collapsing("Named profiles", |ui| {
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("named-profile")
                    .width(150.0)
                    .selected_text(self.selected.as_deref().unwrap_or("Select a profile"))
                    .show_ui(ui, |ui| {
                        for name in &self.names {
                            ui.selectable_value(&mut self.selected, Some(name.clone()), name);
                        }
                    });
                if ui
                    .add_enabled(
                        self.selected.is_some() && gpu.is_some(),
                        egui::Button::new("Preview / apply…"),
                    )
                    .clicked()
                    && let Some(gpu) = gpu
                {
                    match self.select_for(gpu) {
                        Ok(selection) => self.pending = Some(Pending::Apply(selection, gpu.index)),
                        Err(e) => self.error = Some(e),
                    }
                }
                if ui
                    .add_enabled(self.selected.is_some(), egui::Button::new("Delete…"))
                    .clicked()
                    && let Some(name) = &self.selected
                {
                    self.pending = Some(Pending::Delete(name.clone()));
                }
                if ui
                    .button("Refresh")
                    .on_hover_text("Reload profiles from disk")
                    .clicked()
                {
                    self.refresh();
                    self.refresh_startup();
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.name)
                        .desired_width(150.0)
                        .hint_text("New profile name")
                        .char_limit(64),
                );
                if ui
                    .add_enabled(
                        !self.name.trim().is_empty() && gpu.is_some() && self.directory.is_some(),
                        egui::Button::new("Save current"),
                    )
                    .on_hover_text(
                        "Save the GPU's current settings, including its curve and V/F lock",
                    )
                    .clicked()
                    && let Some(dir) = &self.directory
                {
                    save = Some((dir.clone(), self.name.trim().into()));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(self.active.as_ref().map_or_else(
                    || "Startup profile disabled".into(),
                    |selection| {
                        format!(
                            "{} applies {} · PCI {}",
                            selection.name,
                            startup::WHEN,
                            selection.pci
                        )
                    },
                ));
                if ui
                    .add_enabled(
                        self.startup.is_some() && self.selected.is_some() && gpu.is_some(),
                        egui::Button::new("Set startup profile…"),
                    )
                    .clicked()
                    && let Some(gpu) = gpu
                {
                    match self.select_for(gpu) {
                        Ok(selection) => self.pending = Some(Pending::Startup(Some(selection))),
                        Err(e) => self.error = Some(e),
                    }
                }
                if ui
                    .add_enabled(
                        self.startup.is_some()
                            && (self.active.is_some() || self.startup_error.is_some()),
                        egui::Button::new("Disable startup…"),
                    )
                    .clicked()
                {
                    self.pending = Some(Pending::Startup(None));
                }
            });
            for error in [&self.error, &self.startup_error].into_iter().flatten() {
                ui.colored_label(crate::view::ERROR, error);
            }
        });
        save
    }

    pub fn confirm(&mut self, ctx: &Context, gpu: Option<&Gpu>) -> Option<Action> {
        let pending = self.pending.as_ref()?;
        let (heading, details, button) = match pending {
            Pending::Apply(selection, index) => {
                let Some(gpu) = gpu.filter(|g| g.pci == selection.pci && g.index == *index) else {
                    self.pending = None;
                    return None;
                };
                (
                    format!("Apply {} to GPU {index}?", selection.name),
                    selection.profile.preview(gpu),
                    "Apply profile",
                )
            }
            Pending::Delete(name) => {
                let text = if self.active.as_ref().is_some_and(|p| p.name == *name) {
                    "The installed startup copy remains active. Use Disable startup to remove it."
                } else {
                    "This removes the saved profile from disk."
                };
                (format!("Delete {name}?"), Ok(text.into()), "Delete profile")
            }
            Pending::Startup(Some(selection)) => {
                let Some(gpu) = gpu.filter(|g| g.pci == selection.pci) else {
                    self.pending = None;
                    return None;
                };
                let details = selection.profile.preview(gpu).map(|preview| format!(
                    "Install a copy for GPU {}. Administrator approval is required.\n\n{preview}",
                    gpu.index
                ));
                (
                    format!("Apply {} {}?", selection.name, startup::WHEN),
                    details,
                    "Set startup profile",
                )
            }
            Pending::Startup(None) => (
                "Disable the startup profile?".into(),
                Ok(format!(
                    "Remove the installed copy and stop applying it {}.",
                    startup::WHEN
                )),
                "Disable startup",
            ),
        };
        let modal = egui::Modal::new("named-profile-confirmation".into()).show(ctx, |ui| {
            ui.set_max_width(400.0);
            ui.heading(heading);
            match &details {
                Ok(summary) => {
                    ui.label(summary);
                }
                Err(e) => {
                    ui.colored_label(crate::view::ERROR, e);
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    ui.close();
                }
                ui.add_enabled(details.is_ok(), egui::Button::new(button))
                    .clicked()
            })
            .inner
        });
        if !modal.inner {
            if modal.should_close() {
                self.pending = None;
            }
            return None;
        }
        match self.pending.take()? {
            Pending::Apply(selection, index) => Some(Action::Apply(NamedRequest {
                index,
                pci: selection.pci,
                profile: selection.profile,
            })),
            Pending::Startup(selection) => {
                Some(Action::Startup(self.startup.as_ref()?.change(selection)))
            }
            Pending::Delete(name) => {
                let result = delete_named_profile(self.directory.as_ref()?, &name);
                self.refresh();
                if let Err(e) = result {
                    self.error = Some(e);
                }
                None
            }
        }
    }
}
