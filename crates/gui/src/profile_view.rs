// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    backend::SaveProfileRequest,
    startup::{self, Change, Selection, Startup, StartupOp},
};
use cmp_driver::{
    Gpu, NamedRequest, delete_named_profile, load_named_profile, named_profile_dir,
    named_profile_exists, named_profiles, rename_named_profile,
};
use eframe::egui::{self, Context, Ui};
use std::path::PathBuf;

enum Pending {
    Apply(Selection, u32),
    Overwrite {
        directory: PathBuf,
        name: String,
        index: u32,
        pci: String,
        clock_min_mhz: Option<i32>,
        clock_max_mhz: Option<i32>,
    },
    Rename {
        old_name: String,
        new_name: String,
    },
    Delete(String),
    Startup(StartupOp),
}

pub enum Action {
    Apply(NamedRequest),
    Save(SaveProfileRequest),
    Startup(Change),
}

#[derive(Default)]
pub struct Profiles {
    directory: Option<PathBuf>,
    names: Vec<String>,
    selected: Option<String>,
    name: String,
    clock_min: String,
    clock_max: String,
    pending: Option<Pending>,
    error: Option<String>,
    startup: Option<Startup>,
    active: Vec<Selection>,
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
        Ok(match self.active.as_slice() {
            [] => "Startup profile disabled.".into(),
            [only] => format!("{} will apply {}.", only.name, startup::WHEN),
            many => format!(
                "{} startup profiles active ({}).",
                many.len(),
                startup::WHEN
            ),
        })
    }

    fn active_for(&self, gpu: Option<&Gpu>) -> Option<&Selection> {
        let gpu = gpu?;
        self.active
            .iter()
            .find(|s| s.pci.eq_ignore_ascii_case(&gpu.pci))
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

    fn parse_clock_bounds(&self) -> Result<(Option<i32>, Option<i32>), String> {
        let parse = |text: &str, label: &str| -> Result<Option<i32>, String> {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .parse::<i32>()
                .map(Some)
                .map_err(|_| format!("{label} must be a whole number in MHz."))
        };
        let min = parse(&self.clock_min, "Minimum clock")?;
        let max = parse(&self.clock_max, "Maximum clock")?;
        if let (Some(lo), Some(hi)) = (min, max)
            && lo > hi
        {
            return Err("Minimum clock exceeds maximum clock.".into());
        }
        Ok((min, max))
    }

    pub fn show(&mut self, ui: &mut Ui, gpu: Option<&Gpu>) -> Option<SaveProfileRequest> {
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
                    .add_enabled(
                        self.selected.is_some() && gpu.is_some() && self.directory.is_some(),
                        egui::Button::new("Update…"),
                    )
                    .on_hover_text("Overwrite the selected profile with the GPU's current settings")
                    .clicked()
                    && let (Some(name), Some(gpu), Some(dir)) =
                        (&self.selected, gpu, &self.directory)
                {
                    match self.parse_clock_bounds() {
                        Ok((clock_min_mhz, clock_max_mhz)) => {
                            self.error = None;
                            self.pending = Some(Pending::Overwrite {
                                directory: dir.clone(),
                                name: name.clone(),
                                index: gpu.index,
                                pci: gpu.pci.clone(),
                                clock_min_mhz,
                                clock_max_mhz,
                            });
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                if ui
                    .add_enabled(self.selected.is_some(), egui::Button::new("Rename…"))
                    .clicked()
                    && let Some(name) = &self.selected
                {
                    self.pending = Some(Pending::Rename {
                        old_name: name.clone(),
                        new_name: name.clone(),
                    });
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
                        "Save the GPU's current settings, including its curve, V/F lock and optional clock bounds",
                    )
                    .clicked()
                    && let (Some(dir), Some(gpu)) = (&self.directory, gpu)
                {
                    let name = self.name.trim().to_owned();
                    match self
                        .parse_clock_bounds()
                        .and_then(|bounds| Ok((bounds, named_profile_exists(dir, &name)?)))
                    {
                        Ok(((clock_min_mhz, clock_max_mhz), true)) => {
                            self.error = None;
                            self.pending = Some(Pending::Overwrite {
                                directory: dir.clone(),
                                name,
                                index: gpu.index,
                                pci: gpu.pci.clone(),
                                clock_min_mhz,
                                clock_max_mhz,
                            });
                        }
                        Ok(((clock_min_mhz, clock_max_mhz), false)) => {
                            self.error = None;
                            save = Some(SaveProfileRequest {
                                directory: dir.clone(),
                                name,
                                index: gpu.index,
                                pci: gpu.pci.clone(),
                                overwrite: false,
                                clock_min_mhz,
                                clock_max_mhz,
                            });
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Optional clock lock (MHz)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.clock_min)
                        .desired_width(72.0)
                        .hint_text("Min"),
                );
                ui.label("–");
                ui.add(
                    egui::TextEdit::singleline(&mut self.clock_max)
                        .desired_width(72.0)
                        .hint_text("Max"),
                );
            });
            ui.horizontal_wrapped(|ui| {
                let current_active = self.active_for(gpu).cloned();
                ui.label(current_active.as_ref().map_or_else(
                    || {
                        if self.active.is_empty() {
                            "Startup profile disabled".into()
                        } else {
                            format!(
                                "No startup profile for this GPU ({} configured)",
                                self.active.len()
                            )
                        }
                    },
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
                        Ok(selection) => {
                            self.pending = Some(Pending::Startup(StartupOp::Set(selection)));
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                if let Some(sel) = current_active
                    && ui
                        .add_enabled(
                            self.startup.is_some(),
                            egui::Button::new("Disable for GPU…"),
                        )
                        .clicked()
                {
                    self.pending = Some(Pending::Startup(StartupOp::RemovePci(sel.pci.clone())));
                }
                if ui
                    .add_enabled(
                        self.startup.is_some()
                            && (!self.active.is_empty() || self.startup_error.is_some()),
                        egui::Button::new(if self.active.len() > 1 {
                            "Disable all startup…"
                        } else {
                            "Disable startup…"
                        }),
                    )
                    .clicked()
                {
                    self.pending = Some(Pending::Startup(StartupOp::DisableAll));
                }
            });
            if self.active.len() > 1 {
                let summary = self
                    .active
                    .iter()
                    .map(|s| format!("{} ({})", s.name, s.pci))
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                ui.weak(format!("Configured GPUs: {summary}"));
            }
            for error in [&self.error, &self.startup_error].into_iter().flatten() {
                ui.colored_label(crate::view::error_color(ui.visuals().dark_mode), error);
            }
        });
        save
    }

    pub fn confirm(&mut self, ctx: &Context, gpu: Option<&Gpu>) -> Option<Action> {
        if let Some(Pending::Rename { old_name, new_name }) = &mut self.pending {
            let old = old_name.clone();
            let modal = egui::Modal::new("named-profile-rename".into()).show(ctx, |ui| {
                ui.set_max_width(360.0);
                ui.heading(format!("Rename {old}?"));
                ui.label(
                    "Enter a new profile name (lowercase letters, digits, hyphens or underscores).",
                );
                ui.add(
                    egui::TextEdit::singleline(new_name)
                        .desired_width(240.0)
                        .char_limit(64),
                );
                let valid = !new_name.trim().is_empty() && new_name.trim() != old;
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        ui.close();
                    }
                    ui.add_enabled(valid, egui::Button::new("Rename")).clicked()
                })
                .inner
            });
            if modal.inner {
                if let Some(Pending::Rename { old_name, new_name }) = self.pending.take() {
                    let trimmed = new_name.trim().to_owned();
                    if let Some(dir) = &self.directory {
                        match rename_named_profile(dir, &old_name, &trimmed) {
                            Ok(()) => {
                                self.refresh();
                                self.selected = Some(trimmed);
                                self.error = None;
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                }
            } else if modal.should_close() {
                self.pending = None;
            }
            return None;
        }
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
            Pending::Overwrite {
                name,
                index,
                pci,
                clock_min_mhz,
                clock_max_mhz,
                ..
            } => {
                if !gpu.is_some_and(|g| g.pci == *pci && g.index == *index) {
                    self.pending = None;
                    return None;
                }
                let mut text = format!(
                    "Replace the saved profile {name} with the current settings of GPU {index}."
                );
                if clock_min_mhz.is_some() || clock_max_mhz.is_some() {
                    text.push_str("\nIncludes the specified graphics clock lock bounds.");
                }
                if self.active.iter().any(|p| p.name == *name) {
                    text.push_str(
                        "\nThe installed startup copy is not updated automatically; run Set startup profile again if needed.",
                    );
                }
                (format!("Overwrite {name}?"), Ok(text), "Overwrite profile")
            }
            Pending::Rename { .. } => unreachable!(),
            Pending::Delete(name) => {
                let text = if self.active.iter().any(|p| p.name == *name) {
                    "The installed startup copy remains active. Use Disable startup to remove it."
                } else {
                    "This removes the saved profile from disk."
                };
                (format!("Delete {name}?"), Ok(text.into()), "Delete profile")
            }
            Pending::Startup(StartupOp::Set(selection)) => {
                let Some(gpu) = gpu.filter(|g| g.pci == selection.pci) else {
                    self.pending = None;
                    return None;
                };
                let details = selection.profile.preview(gpu).map(|preview| {
                    format!(
                        "Install a copy for GPU {} (PCI {}). Administrator approval is required.\n\n{preview}",
                        gpu.index, gpu.pci
                    )
                });
                (
                    format!("Apply {} {}?", selection.name, startup::WHEN),
                    details,
                    "Set startup profile",
                )
            }
            Pending::Startup(StartupOp::RemovePci(pci)) => (
                format!("Disable startup profile for PCI {pci}?"),
                Ok("Remove the installed startup copy for this GPU. Other configured GPUs remain active.".into()),
                "Disable for GPU",
            ),
            Pending::Startup(StartupOp::DisableAll) => (
                "Disable all startup profiles?".into(),
                Ok(format!(
                    "Remove all installed startup copies and stop applying them {}.",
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
                    ui.colored_label(crate::view::error_color(ui.visuals().dark_mode), e);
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
            Pending::Overwrite {
                directory,
                name,
                index,
                pci,
                clock_min_mhz,
                clock_max_mhz,
            } => Some(Action::Save(SaveProfileRequest {
                directory,
                name,
                index,
                pci,
                overwrite: true,
                clock_min_mhz,
                clock_max_mhz,
            })),
            Pending::Rename { .. } => None,
            Pending::Startup(op) => Some(Action::Startup(self.startup.as_ref()?.change(op))),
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
