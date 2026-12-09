// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{App, VfChoice, reset_summary};
use cmp_driver::{Gpu, LABELS, Request, VfLock, VfRequest, WriteRequest};
use eframe::egui::{
    self, Align, Button, Color32, ComboBox, Context, Frame, Layout, Margin, RichText, Stroke,
    TextEdit, Ui, vec2,
};

const PAGE: Color32 = Color32::from_rgb(237, 241, 237);
const CARD: Color32 = Color32::from_rgb(251, 252, 249);
const INK: Color32 = Color32::from_rgb(23, 47, 37);
const MUTED: Color32 = Color32::from_rgb(82, 101, 91);
const BORDER: Color32 = Color32::from_rgb(202, 215, 205);
const GREEN: Color32 = Color32::from_rgb(36, 97, 65);
const HERO: Color32 = Color32::from_rgb(23, 46, 39);
const PALE: Color32 = Color32::from_rgb(220, 249, 198);
const MIST: Color32 = Color32::from_rgb(184, 205, 191);
pub(crate) const ERROR: Color32 = Color32::from_rgb(148, 53, 35);
pub(super) const LOCK: Color32 = Color32::from_rgb(57, 85, 143);
pub(super) const LIVE: Color32 = Color32::from_rgb(166, 82, 22);

pub fn style(ctx: &Context) {
    ctx.set_theme(egui::Theme::Light);
    let mut v = egui::Visuals::light();
    v.panel_fill = PAGE;
    v.window_fill = CARD;
    v.extreme_bg_color = Color32::WHITE;
    v.override_text_color = Some(INK);
    v.selection.bg_fill = Color32::from_rgb(164, 207, 176);
    v.selection.stroke = Stroke::new(1.0_f32, INK);
    v.widgets.inactive.weak_bg_fill = Color32::WHITE;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(230, 241, 231);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GREEN);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(9.0, 6.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 29.0;
    });
}

fn card(padding: i8) -> Frame {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(12)
        .inner_margin(padding)
}
fn hint(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).size(12.0).color(MUTED));
}
pub(super) fn vf_readouts(ui: &mut Ui, gpu: &Gpu) {
    let lock = gpu.vf_lock.map_or_else(|| "—".into(), |v| v.to_string());
    ui.colored_label(LOCK, format!("Requested V/F lock  {lock}"))
        .on_hover_text("Current lock setting read back from the driver");
    let voltage = gpu
        .voltage_mv
        .map_or_else(|| "—".into(), |v| format!("{v} mV"));
    ui.colored_label(LIVE, format!("Live core voltage  {voltage}"))
        .on_hover_text(&gpu.voltage_source);
}
fn primary(label: &str) -> Button<'static> {
    Button::new(RichText::new(label).color(Color32::WHITE).strong())
        .fill(GREEN)
        .corner_radius(6)
        .min_size(vec2(112.0, 32.0))
}

impl App {
    pub fn window(&mut self, ctx: &Context) {
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(PAGE)
                    .inner_margin(Margin::symmetric(20, 14)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Graphics card").color(MUTED));
                            ui.add_enabled_ui(
                                !self.cards.is_empty() && self.write.is_none(),
                                |ui| {
                                    let mut selection = self.selected.clone();
                                    let response = ComboBox::from_id_salt("gpu")
                                        .width(168.0)
                                        .selected_text(self.current().map_or_else(
                                            || "No card selected".into(),
                                            |g| format!("CMP 40HX  ·  GPU {}", g.index),
                                        ))
                                        .show_ui(ui, |ui| {
                                            for g in &self.cards {
                                                ui.selectable_value(
                                                    &mut selection,
                                                    Some(g.pci.clone()),
                                                    format!("CMP 40HX  ·  GPU {}", g.index),
                                                );
                                            }
                                        })
                                        .response;
                                    if let Some(g) = self.current() {
                                        response.on_hover_text(format!("PCI {}", g.pci));
                                    }
                                    if let Some(pci) = selection {
                                        self.select(pci);
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);
                        let gpu = self.current().cloned();
                        self.hero(ui, gpu.as_ref());
                        ui.add_space(4.0);
                        metrics(ui, gpu.as_ref());
                        ui.add_space(4.0);
                        card(15).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add_enabled_ui(gpu.is_some() && self.write.is_none(), |ui| {
                                self.editor(ui, gpu.as_ref());
                            });
                            ui.add_enabled_ui(self.write.is_none(), |ui| {
                                if let Some(req) = self.named_profiles.show(ui, gpu.as_ref()) {
                                    self.start_worker(
                                        crate::backend::save_profile(ctx.clone(), req),
                                        "Reading the current GPU settings…",
                                    );
                                }
                            });
                        });
                        if let Some(g) = &gpu {
                            ui.add_space(4.0);
                            card(12).show(ui, |ui| self.vf_controls(ui, g));
                        }
                        if !self.monitor_status.is_empty() {
                            ui.colored_label(MUTED, &self.monitor_status);
                        }
                        match &self.feedback {
                            Ok(msg) if !msg.is_empty() => {
                                ui.colored_label(GREEN, msg);
                            }
                            Err(msg) => {
                                ui.colored_label(ERROR, msg);
                            }
                            _ => {}
                        }
                    });
            });
        if let Some(g) = self.current().cloned()
            && let Some(mut editor) = self.curve_editor.take()
        {
            let (open, request) =
                editor.show(ctx, &g, &self.history, self.write.is_some(), &self.feedback);
            if open {
                self.curve_editor = Some(editor);
            }
            match request {
                Some(crate::curve_editor::EditRequest::Apply(r)) => {
                    self.start_write(ctx, WriteRequest::Curve(r))
                }
                Some(crate::curve_editor::EditRequest::Test(r)) => self.start_trial(ctx, r),
                None => (),
            }
        }
        let gpu = self.current().cloned();
        if self.write.is_none() {
            match self.named_profiles.confirm(ctx, gpu.as_ref()) {
                Some(crate::profile_view::Action::Apply(request)) => {
                    self.start_write(ctx, WriteRequest::Named(request));
                }
                Some(crate::profile_view::Action::Save(request)) => {
                    self.start_worker(
                        crate::backend::save_profile(ctx.clone(), request),
                        "Reading the current GPU settings…",
                    );
                }
                Some(crate::profile_view::Action::Startup(request)) => {
                    self.start_worker(
                        crate::backend::configure_startup(ctx.clone(), request),
                        "Waiting for administrator authorization to configure startup…",
                    );
                }
                None => (),
            }
        }
        if let Some(trial) = &mut self.trial {
            use std::time::{Duration, Instant};
            let remaining = trial.deadline.saturating_duration_since(Instant::now());
            let keep = egui::Window::new("Curve test")
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::RIGHT_TOP, [-18.0, 18.0])
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    if remaining.is_zero() {
                        ui.label("Restoring previous settings…");
                    } else {
                        ui.label(format!(
                            "Restores in {} s",
                            remaining.as_millis().div_ceil(1000)
                        ));
                    }
                    ui.add_enabled(!remaining.is_zero(), primary("Keep"))
                        .clicked()
                })
                .and_then(|window| window.inner)
                .unwrap_or(false);
            if keep {
                if let Err(e) = trial.keep() {
                    self.feedback = Err(format!("Could not confirm Keep: {e}"));
                } else {
                    self.feedback = Ok("Keep requested. Waiting for the test helper…".into());
                }
                self.trial = None;
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(request) = self.confirmation.as_ref()
            && let Some(gpu) = self.current()
        {
            let modal = egui::Modal::new("restore-defaults".into()).show(ctx, |ui| {
                ui.set_max_width(340.0);
                ui.heading(format!(
                    "Restore GPU {} to factory defaults?",
                    request.index
                ));
                ui.label(reset_summary(gpu));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        ui.close();
                    }
                    ui.add(primary("Restore defaults")).clicked()
                })
                .inner
            });
            if modal.inner {
                if let Some(request) = self.confirmation.take() {
                    self.start_write(ctx, WriteRequest::Settings(request));
                }
            } else if modal.should_close() {
                self.confirmation = None;
            }
        }
    }

    fn vf_controls(&mut self, ui: &mut Ui, g: &Gpu) {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Graphics V/F point").size(17.0).strong());
            if ui.button("Curve editor…").clicked() {
                self.curve_editor
                    .get_or_insert_with(|| crate::curve_editor::Editor::new(g));
            }
        });
        ui.horizontal_wrapped(|ui| vf_readouts(ui, g));
        let editable = g.vf_lock.is_some() && g.vf_writable && self.write.is_none();
        ui.add_enabled_ui(editable, |ui| {
            ui.horizontal(|ui| {
                let text = match self.vf_choice {
                    Some(VfChoice::Auto) => "Auto".into(),
                    Some(VfChoice::Point(p)) => p.to_string(),
                    None => "Select a point".into(),
                };
                ComboBox::from_id_salt("graphics-vf")
                    .width(205.0)
                    .selected_text(text)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.vf_choice, Some(VfChoice::Auto), "Auto");
                        for p in &g.vf_points {
                            ui.selectable_value(
                                &mut self.vf_choice,
                                Some(VfChoice::Point(*p)),
                                p.to_string(),
                            );
                        }
                    });
                let selected = match self.vf_choice {
                    Some(VfChoice::Auto) => Some((VfLock::Auto, None)),
                    Some(VfChoice::Point(p)) if g.vf_points.contains(&p) => {
                        Some((VfLock::Manual(p.voltage_uv), Some(p.clock_khz)))
                    }
                    _ => None,
                };
                if ui
                    .add_enabled(
                        selected.is_some_and(|(mode, _)| Some(mode) != g.vf_lock),
                        primary("Apply V/F point"),
                    )
                    .clicked()
                    && let Some((vf_lock, expected_khz)) = selected
                {
                    self.start_write(
                        ui.ctx(),
                        WriteRequest::Vf(VfRequest {
                            index: g.index,
                            pci: g.pci.clone(),
                            vf_lock,
                            expected_khz,
                        }),
                    );
                }
            })
        });
        if let Some(err) = &g.vf_error {
            hint(ui, err);
        }
    }

    fn hero(&self, ui: &mut Ui, gpu: Option<&Gpu>) {
        Frame::new()
            .fill(HERO)
            .corner_radius(14)
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        vec2(159.0, 94.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.label(RichText::new("Live core voltage").size(14.0).color(MIST));
                            ui.horizontal(|ui| {
                                let mv = gpu
                                    .and_then(|g| g.voltage_mv)
                                    .map_or_else(|| "—".into(), |v| format!("{v:.2}"));
                                ui.label(RichText::new(mv).size(32.0).color(PALE));
                                ui.label(RichText::new("mV").color(MIST));
                            });
                            let source = gpu.map_or("Waiting for GPU", |g| {
                                if g.voltage_mv.is_some() {
                                    g.voltage_source.as_str()
                                } else {
                                    "Unavailable"
                                }
                            });
                            let reason =
                                gpu.map_or(self.monitor_status.as_str(), |g| &g.voltage_source);
                            ui.label(RichText::new(source).size(12.0).color(MIST))
                                .on_hover_text(reason);
                        },
                    );
                    ui.vertical(|ui| {
                        self.history.chart(ui);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Last 60 seconds").size(12.0).color(MIST));
                            if let Some(p) = gpu.and_then(|g| g.pstate).filter(|&p| p < 16) {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new(format!("P{p}")).size(12.0).color(MIST));
                                });
                            }
                        });
                    });
                });
            });
    }

    fn editor(&mut self, ui: &mut Ui, gpu: Option<&Gpu>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Tuning profile").size(19.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut name = self.preset.clone();
                ComboBox::from_id_salt("preset")
                    .width(150.0)
                    .selected_text(name.as_deref().unwrap_or("Custom settings"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut name, None, "Custom settings");
                        for p in self.profiles.keys() {
                            ui.selectable_value(&mut name, Some(p.clone()), p);
                        }
                    });
                if name != self.preset {
                    self.choose_preset(name);
                }
            });
        });
        ui.add_space(3.0);
        let ranges = gpu.map(Gpu::ranges).unwrap_or_default();
        let ncols = if ui.available_width() < 560.0 { 2 } else { 3 };
        for first in (0..LABELS.len()).step_by(ncols) {
            ui.columns(ncols, |cols| {
                for (i, ui) in (first..LABELS.len()).zip(cols) {
                    let unit = if i == 0 { "W" } else { "MHz" };
                    let title = ui.label(RichText::new(format!("{} ({unit})", LABELS[i])).strong());
                    let field = &mut self.fields[i];
                    let editable = ranges[i].is_some() || !field.is_empty();
                    let input = TextEdit::singleline(field)
                        .id_salt(("field", i))
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(8, 5))
                        .hint_text(if i < 3 { "Keep current" } else { "Automatic" });
                    let response = ui.add_enabled(editable, input).labelled_by(title.id);
                    if response.changed() {
                        self.preset = None;
                    }
                    hint(
                        ui,
                        ranges[i].map_or_else(
                            || "Unavailable".into(),
                            |[lo, hi]| format!("{lo} … {hi}"),
                        ),
                    );
                }
            });
            ui.add_space(3.0);
        }
        let Some(g) = gpu else {
            hint(ui, "Waiting for the GPU…");
            return;
        };
        let operation = self.operation(g);
        let preview = match &operation {
            Ok(Some(settings)) => settings.preview(g),
            Ok(None) => reset_summary(g),
            Err(err) => err.clone(),
        };
        hint(ui, preview);
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let reset = matches!(operation, Ok(None));
                let clicked = ui
                    .add_enabled(
                        operation.is_ok(),
                        primary(if reset {
                            "Apply factory defaults…"
                        } else {
                            "Apply settings"
                        }),
                    )
                    .clicked();
                let restore = ui.button("Restore defaults…").clicked();
                if clicked || restore {
                    let request = Request {
                        index: g.index,
                        pci: g.pci.clone(),
                        settings: if restore {
                            None
                        } else {
                            operation.ok().flatten()
                        },
                    };
                    if request.settings.is_none() {
                        self.confirmation = Some(request);
                    } else {
                        self.start_write(ui.ctx(), WriteRequest::Settings(request));
                    }
                }
            })
        });
    }
}

fn metrics(ui: &mut Ui, gpu: Option<&Gpu>) {
    let power = gpu
        .and_then(|g| g.draw_mw)
        .map(|v| format!("{:.1} W", f64::from(v) / 1000.0));
    let limit = gpu
        .and_then(|g| g.limit_mw)
        .map(|v| format!("{:.1} W limit", f64::from(v) / 1000.0));
    let clock = |mhz: Option<u32>| mhz.map(|v| format!("{v} MHz"));
    let offset = |o: &cmp_driver::Offset| format!("VF offset {:+} MHz", o.current);
    let temp = gpu.and_then(|g| g.temperature_c).map(|v| format!("{v} °C"));
    let fan = gpu
        .and_then(|g| g.fan_percent)
        .map(|v| format!("Fan {v}%"))
        .or_else(|| gpu.map(|_| "Fan —".into()));
    let metrics = [
        ("Board power", power, limit),
        (
            "Core clock",
            clock(gpu.and_then(|g| g.core_mhz)),
            gpu.and_then(|g| g.core_offset.as_ref()).map(offset),
        ),
        (
            "Memory clock",
            clock(gpu.and_then(|g| g.mem_mhz)),
            gpu.and_then(|g| g.mem_offset.as_ref()).map(offset),
        ),
        ("Temperature", temp, fan),
    ];
    let ncols = if ui.available_width() < 640.0 { 2 } else { 4 };
    for row in metrics.chunks(ncols) {
        ui.columns(ncols, |cols| {
            for (ui, (title, value, detail)) in cols.iter_mut().zip(row) {
                card(10).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new(*title).size(13.0).color(MUTED));
                    ui.label(
                        RichText::new(value.as_deref().unwrap_or("—"))
                            .size(21.0)
                            .strong(),
                    );
                    hint(ui, detail.as_deref().unwrap_or_default());
                });
            }
        });
        if ncols < metrics.len() {
            ui.add_space(4.0);
        }
    }
    if let Some(g) = gpu {
        ui.add_space(3.0);
        ui.horizontal_wrapped(|ui| {
            let gpu_util = g
                .gpu_util_percent
                .map_or_else(|| "—".into(), |v| format!("{v}%"));
            let mem_util = g
                .mem_util_percent
                .map_or_else(|| "—".into(), |v| format!("{v}%"));
            hint(ui, format!("Load  GPU {gpu_util} · Mem {mem_util}"));
            ui.add_space(10.0);
            let labels = g.active_throttle_labels();
            match g.throttle_reasons {
                None => hint(ui, "Clock limits  —"),
                Some(0) => hint(ui, "Clock limits  None"),
                Some(_) if labels.as_slice() == ["Idle"] => hint(ui, "Clock limits  Idle"),
                Some(_) if !labels.is_empty() => {
                    ui.colored_label(
                        LIVE,
                        RichText::new(format!("Clock limits  {}", labels.join(" · "))).size(12.0),
                    );
                }
                Some(mask) => hint(ui, format!("Clock limits  0x{mask:x}")),
            }
        });
    }
}
