// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    history::History,
    view::{error_color, live_color, lock_color, vf_readouts},
};
use cmp_driver::{CurveEdit, CurvePoint, CurveRequest, Gpu, TrialRequest, VfLock};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, pos2, vec2};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    time::Instant,
};

const CURRENT: Color32 = Color32::from_rgb(93, 113, 104);
const STOCK: Color32 = Color32::from_rgb(154, 165, 160);
const HISTORY: Color32 = Color32::from_rgb(120, 60, 165);
const DRAFT: Color32 = Color32::from_rgb(32, 110, 73);
const EDITED: Color32 = Color32::from_rgb(209, 122, 24);
const RANGE_FILL: Color32 = Color32::from_rgba_premultiplied(32, 110, 73, 24);
const MAX_UNDO: usize = 64;
const TRIAL_PRESETS_SECS: [u64; 3] = [15, 30, 60];

enum Submission {
    Writing,
    AwaitingSnapshot(Instant),
}

pub(crate) enum EditRequest {
    Apply(CurveRequest),
    Test(TrialRequest),
}

pub(crate) struct Editor {
    opening: Vec<CurvePoint>,
    base: Vec<CurvePoint>,
    draft: Vec<u32>,
    selected: usize,
    range_anchor: Option<usize>,
    undo_stack: Vec<Vec<u32>>,
    redo_stack: Vec<Vec<u32>>,
    drag_snapshot: Option<Vec<u32>>,
    drag_start_khz: Option<u32>,
    base_core_offset_mhz: Option<i32>,
    submission: Option<Submission>,
    show_history: bool,
    show_stock: bool,
    lock_for_test: bool,
    trial_secs: u64,
    readback_notice: bool,
    preset_path: String,
    file_message: String,
}

impl Editor {
    pub(crate) fn new(g: &Gpu) -> Self {
        let points = Self::points(g);
        let selected = points
            .iter()
            .position(|p| p.voltage_uv.get() >= 725000)
            .unwrap_or(0);
        Self {
            draft: points.iter().map(|p| p.clock_khz).collect(),
            opening: g
                .editor_points
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .cloned()
                .unwrap_or_default(),
            base: points,
            selected,
            range_anchor: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            drag_snapshot: None,
            drag_start_khz: None,
            base_core_offset_mhz: g.core_offset.as_ref().map(|o| o.current),
            submission: None,
            show_history: false,
            show_stock: false,
            lock_for_test: false,
            trial_secs: cmp_driver::DEFAULT_TRIAL_SECS,
            readback_notice: false,
            preset_path: "curve.json".into(),
            file_message: String::new(),
        }
    }

    fn points(g: &Gpu) -> Vec<CurvePoint> {
        if let Some(Ok(points)) = &g.editor_points {
            return points.clone();
        }
        // V1 still provides a graph when the boost table is unavailable.
        g.vf_points
            .iter()
            .enumerate()
            .map(|(i, p)| CurvePoint {
                slot: i as u8,
                voltage_uv: p.voltage_uv,
                clock_khz: p.clock_khz,
                delta_khz: 0,
            })
            .collect()
    }

    fn reload(&mut self, points: &[CurvePoint], core: Option<i32>) {
        self.base = points.to_vec();
        self.draft = points.iter().map(|p| p.clock_khz).collect();
        self.selected = self.selected.min(points.len().saturating_sub(1));
        self.range_anchor = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.drag_snapshot = None;
        self.drag_start_khz = None;
        self.base_core_offset_mhz = core;
        self.submission = None;
        self.readback_notice = false;
    }

    fn record_undo(&mut self, before: Vec<u32>) {
        if before == self.draft {
            return;
        }
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(before);
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            let current = std::mem::replace(&mut self.draft, prev);
            self.redo_stack.push(current);
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            let current = std::mem::replace(&mut self.draft, next);
            self.undo_stack.push(current);
        }
    }

    fn selected_range(&self) -> Option<(usize, usize)> {
        let anchor = self.range_anchor?;
        if anchor < self.base.len() && self.selected < self.base.len() {
            Some((anchor.min(self.selected), anchor.max(self.selected)))
        } else {
            None
        }
    }

    fn clamp_slot(&self, slot: usize, target_khz: i64, limit: Option<&cmp_driver::Offset>) -> u32 {
        let p = self.base[slot];
        if let Some(limit) = limit {
            let zero = i64::from(p.clock_khz) - i64::from(p.delta_khz);
            let lo = (zero + i64::from(limit.minimum) * 1000).max(1);
            let hi = (zero + i64::from(limit.maximum) * 1000).max(lo);
            target_khz.clamp(lo, hi) as u32
        } else {
            target_khz.clamp(1, i64::from(u32::MAX)) as u32
        }
    }

    fn shift_points(&mut self, delta_khz: i64, limit: Option<&cmp_driver::Offset>) {
        if self.draft.is_empty() {
            return;
        }
        let before = self.draft.clone();
        let (lo, hi) = self.selected_range().unwrap_or((0, self.draft.len() - 1));
        for i in lo..=hi {
            let next = i64::from(self.draft[i]) + delta_khz;
            self.draft[i] = self.clamp_slot(i, next, limit);
        }
        self.record_undo(before);
    }

    fn flatten_left(&mut self) {
        if self.draft.is_empty() {
            return;
        }
        let before = self.draft.clone();
        let level = self.draft[self.selected];
        self.draft[..=self.selected].fill(level);
        self.record_undo(before);
    }

    fn flatten_right(&mut self) {
        if self.draft.is_empty() {
            return;
        }
        let before = self.draft.clone();
        let level = self.draft[self.selected];
        self.draft[self.selected..].fill(level);
        self.record_undo(before);
    }

    fn interpolate_range(&mut self, limit: Option<&cmp_driver::Offset>) {
        let Some((lo, hi)) = self.selected_range() else {
            return;
        };
        if hi <= lo + 1 {
            return;
        }
        let before = self.draft.clone();
        let v_lo = f64::from(self.base[lo].voltage_uv.get());
        let v_hi = f64::from(self.base[hi].voltage_uv.get());
        let span = v_hi - v_lo;
        if span <= 0.0 {
            return;
        }
        let f_lo = f64::from(self.draft[lo]);
        let f_hi = f64::from(self.draft[hi]);
        for i in (lo + 1)..hi {
            let t = (f64::from(self.base[i].voltage_uv.get()) - v_lo) / span;
            let interp = f_lo + (f_hi - f_lo) * t;
            let snapped = ((interp / 15_000.0).round() * 15_000.0) as i64;
            self.draft[i] = self.clamp_slot(i, snapped, limit);
        }
        self.record_undo(before);
    }

    pub(crate) fn trial_restored(&mut self) {
        self.submission = None;
    }

    fn has_edits(&self) -> bool {
        self.base
            .iter()
            .zip(&self.draft)
            .any(|(p, target)| p.clock_khz != *target)
    }

    fn refresh_draft(&mut self, live: &[CurvePoint], core: Option<i32>) {
        if !self.has_edits() {
            if self.base != live {
                self.reload(live, core);
            }
            self.base_core_offset_mhz = core;
        } else if self.same_grid(live) {
            for ((base, draft), actual) in self.base.iter_mut().zip(&mut self.draft).zip(live) {
                if *draft == base.clock_khz {
                    *base = *actual;
                    *draft = actual.clock_khz;
                }
            }
        }
    }

    fn poll_submission(&mut self, g: &Gpu, live: &[CurvePoint], busy: bool, success: bool) {
        if self.submission.is_none() || busy {
            return;
        }
        if !success {
            self.submission = None;
            return;
        }
        let submitted_matches = matches!(g.editor_points, Some(Ok(_)))
            && self.same_grid(live)
            && self
                .base
                .iter()
                .zip(&self.draft)
                .zip(live)
                .all(|((base, &target), actual)| {
                    target == base.clock_khz
                        || base
                            .at_frequency(target)
                            .is_ok_and(|p| p.delta_khz == actual.delta_khz)
                });
        if submitted_matches {
            self.reload(live, g.core_offset.as_ref().map(|o| o.current));
        } else if let Some(Submission::AwaitingSnapshot(since)) = self.submission {
            if g.curve_sampled_at.is_some_and(|at| at > since) {
                self.submission = None;
                self.readback_notice = true;
            }
        } else {
            self.submission = Some(Submission::AwaitingSnapshot(Instant::now()));
        }
    }

    fn edits(&self) -> Vec<CurveEdit> {
        self.base
            .iter()
            .zip(&self.draft)
            .filter(|(p, v)| p.clock_khz != **v)
            .map(|(&before, &target_khz)| CurveEdit { before, target_khz })
            .collect()
    }

    fn same_grid(&self, points: &[CurvePoint]) -> bool {
        points.len() == self.base.len()
            && points
                .iter()
                .zip(&self.base)
                .all(|(a, b)| (a.slot, a.voltage_uv) == (b.slot, b.voltage_uv))
    }

    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        g: &Gpu,
        history: &History,
        busy: bool,
        feedback: &Result<String, String>,
    ) -> (bool, Option<EditRequest>) {
        let mut open = true;
        let mut request = None;
        let live = Self::points(g);
        let readable = matches!(&g.editor_points, Some(Ok(_)));
        let core = g.core_offset.as_ref().map(|o| o.current);
        self.poll_submission(g, &live, busy, feedback.is_ok());
        if self.submission.is_none() {
            if readable
                && (self.opening.is_empty() || (!self.same_grid(&live) && !self.has_edits()))
            {
                self.opening = live.clone();
            }
            if readable || self.opening.is_empty() {
                self.refresh_draft(&live, core);
            }
        }
        let same_grid = self.same_grid(&live);
        let core_changed = self.base_core_offset_mhz != core && self.has_edits();
        let stale = self.base != live || core_changed;
        let ready =
            readable && g.table_setter && core.is_some() && !busy && self.submission.is_none();
        let writable = ready && !stale;
        egui::Window::new(format!("V/F curve · GPU {}", g.index))
            .id("vf-curve-editor".into())
            .open(&mut open)
            .default_width(640.0)
            .default_height(560.0)
            .min_width(345.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    vf_readouts(ui, g);
                    if let Some(mhz) = g.core_mhz {
                        ui.label(format!("Core clock  {mhz} MHz"));
                    }
                });
                if self.base.is_empty() {
                    ui.label("No graphics curve available.");
                    if let Some(Err(e)) = &g.editor_points {
                        ui.label(e);
                    }
                    if !live.is_empty() && ui.button("Load curve").clicked() {
                        *self = Self::new(g);
                    }
                    return;
                }
                if writable && !ctx.wants_keyboard_input() {
                    if ctx.input_mut(|i| {
                        i.consume_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                            egui::Key::Z,
                        )) || i.consume_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND,
                            egui::Key::Y,
                        ))
                    }) {
                        self.redo();
                    } else if ctx.input_mut(|i| {
                        i.consume_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND,
                            egui::Key::Z,
                        ))
                    }) {
                        self.undo();
                    }
                }
                self.graph(ui, g, &live, history, writable);
                ui.horizontal_wrapped(|ui| {
                    if !self.opening.is_empty() && self.opening != live {
                        ui.weak("Opening curve");
                    }
                    ui.colored_label(CURRENT, "Current curve");
                    ui.colored_label(DRAFT, "Draft");
                    ui.colored_label(EDITED, "Edited");
                    ui.checkbox(&mut self.show_stock, egui::RichText::new("Show stock").color(STOCK))
                        .on_hover_text("Show zero-delta stock curve (current frequency minus per-point offset)");
                    ui.checkbox(&mut self.show_history, egui::RichText::new("Show history").color(HISTORY))
                        .on_hover_text("Hover over a purple point for sample counts and mean power over the last 60 seconds");
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(self.selected > 0, egui::Button::new("◀"))
                        .clicked()
                    {
                        self.selected -= 1;
                    }
                    let sel = self.base[self.selected];
                    let draft_delta_mhz = sel
                        .at_frequency(self.draft[self.selected])
                        .map(|p| f64::from(p.delta_khz) / 1000.0)
                        .unwrap_or(f64::from(sel.delta_khz) / 1000.0);
                    ui.label(format!(
                        "Edit point  {} mV ({draft_delta_mhz:+.0} MHz)",
                        f64::from(sel.voltage_uv.get()) / 1000.0
                    ));
                    if ui
                        .add_enabled(self.selected + 1 < self.base.len(), egui::Button::new("▶"))
                        .clicked()
                    {
                        self.selected += 1;
                    }
                    let mut mhz = f64::from(self.draft[self.selected]) / 1000.0;
                    let limit = g
                        .core_offset
                        .as_ref()
                        .map(|o| {
                            let zero = f64::from(self.base[self.selected].clock_khz) / 1000.0
                                - f64::from(self.base[self.selected].delta_khz) / 1000.0;
                            (zero + f64::from(o.minimum)).max(1.0)
                                ..=(zero + f64::from(o.maximum)).max(1.0)
                        })
                        .unwrap_or(1.0..=f64::from(u32::MAX) / 1000.0);
                    let drag_resp = ui.add_enabled(
                        writable,
                        egui::DragValue::new(&mut mhz)
                            .speed(15.0)
                            .clamp_existing_to_range(false)
                            .range(limit)
                            .suffix(" MHz"),
                    );
                    if drag_resp.changed() {
                        let next = (mhz * 1000.0).round() as u32;
                        if next != self.draft[self.selected] {
                            let before = self.draft.clone();
                            self.draft[self.selected] = next;
                            self.record_undo(before);
                        }
                    }
                    if ui
                        .add_enabled(writable, egui::Button::new("Flatten left"))
                        .clicked()
                    {
                        self.flatten_left();
                    }
                    if ui
                        .add_enabled(writable, egui::Button::new("Flatten right"))
                        .clicked()
                    {
                        self.flatten_right();
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    let scope = if let Some((lo, hi)) = self.selected_range() {
                        format!(
                            "Range {}–{} mV",
                            f64::from(self.base[lo].voltage_uv.get()) / 1000.0,
                            f64::from(self.base[hi].voltage_uv.get()) / 1000.0
                        )
                    } else {
                        "All points".into()
                    };
                    ui.weak(scope);
                    if ui
                        .add_enabled(writable, egui::Button::new("Shift -15"))
                        .on_hover_text("Shift the selected range (or entire curve) down by 15 MHz. You can also Shift+drag on the graph.")
                        .clicked()
                    {
                        self.shift_points(-15_000, g.core_offset.as_ref());
                    }
                    if ui
                        .add_enabled(writable, egui::Button::new("Shift +15"))
                        .on_hover_text("Shift the selected range (or entire curve) up by 15 MHz. You can also Shift+drag on the graph.")
                        .clicked()
                    {
                        self.shift_points(15_000, g.core_offset.as_ref());
                    }
                    if ui
                        .add_enabled(writable, egui::Button::new("Mark range"))
                        .on_hover_text("Anchor one end of a range at the selected point (or Ctrl+click on the graph)")
                        .clicked()
                    {
                        self.range_anchor = Some(self.selected);
                    }
                    let can_interp = self
                        .selected_range()
                        .is_some_and(|(lo, hi)| hi > lo + 1);
                    if ui
                        .add_enabled(writable && can_interp, egui::Button::new("Interpolate"))
                        .on_hover_text("Linearly interpolate frequencies between the two ends of the selected range")
                        .clicked()
                    {
                        self.interpolate_range(g.core_offset.as_ref());
                    }
                    if self.range_anchor.is_some() && ui.button("Clear range").clicked() {
                        self.range_anchor = None;
                    }
                    if ui
                        .add_enabled(writable && !self.undo_stack.is_empty(), egui::Button::new("Undo"))
                        .clicked()
                    {
                        self.undo();
                    }
                    if ui
                        .add_enabled(writable && !self.redo_stack.is_empty(), egui::Button::new("Redo"))
                        .clicked()
                    {
                        self.redo();
                    }
                });
                let edits = self.edits();
                let range_error = g.core_offset.as_ref().and_then(|o| {
                    edits.iter().find(|e| {
                        e.before.at_frequency(e.target_khz).map_or(true, |p| {
                            !(i64::from(o.minimum) * 1000..=i64::from(o.maximum) * 1000)
                                .contains(&i64::from(p.delta_khz))
                        })
                    })
                });
                if let Some(e) = range_error {
                    ui.colored_label(
                        error_color(ui.visuals().dark_mode),
                        format!(
                            "The draft exceeds the offset range at {} mV.",
                            f64::from(e.before.voltage_uv.get()) / 1000.0
                        ),
                    );
                }
                let valid = writable && range_error.is_none() && !edits.is_empty();
                let test_voltage = self.base[self.selected].voltage_uv;
                let test_lock_available = g.vf_points.iter().any(|p| p.voltage_uv == test_voltage);
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled_ui(
                        writable && g.vf_writable && (test_lock_available || self.lock_for_test),
                        |ui| {
                            ui.checkbox(
                                &mut self.lock_for_test,
                                format!(
                                    "Lock to {} mV during test",
                                    f64::from(test_voltage.get()) / 1000.0,
                                ),
                            );
                        },
                    );
                    ui.add_enabled_ui(writable, |ui| {
                        ui.label("Test duration");
                        for secs in TRIAL_PRESETS_SECS {
                            ui.selectable_value(&mut self.trial_secs, secs, format!("{secs} s"));
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    let apply = ui.add_enabled(
                        valid,
                        egui::Button::new(format!("Apply curve ({})", edits.len())),
                    ).clicked();
                    let trial = ui.add_enabled(
                        valid && g.vf_writable && g.vf_lock.is_some()
                            && (!self.lock_for_test || test_lock_available),
                        egui::Button::new(format!("Test for {} s", self.trial_secs)),
                    ).on_hover_text("Restore the previous curve and V/F lock unless you click Keep")
                    .clicked();
                    if apply || trial {
                        let curve = CurveRequest {
                            index: g.index,
                            pci: g.pci.clone(),
                            edits,
                            expected_core_offset_mhz: core,
                        };
                        request = Some(if trial {
                            EditRequest::Test(TrialRequest {
                                curve,
                                vf_lock: self.lock_for_test.then_some(VfLock::Manual(test_voltage)),
                                duration_secs: Some(self.trial_secs),
                            })
                        } else {
                            EditRequest::Apply(curve)
                        });
                        self.submission = Some(Submission::Writing);
                        self.readback_notice = false;
                    }
                    if ui
                        .add_enabled(
                            !busy && self.submission.is_none() && !live.is_empty() && (readable || !self.has_edits()),
                            egui::Button::new("Reload current"),
                        )
                        .clicked()
                    {
                        if readable && !same_grid { self.opening = live.clone(); }
                        self.reload(&live, core);
                    }
                    if ui
                        .add_enabled(
                            writable && self.same_grid(&self.opening),
                            egui::Button::new("Revert to opening curve"),
                        )
                        .clicked()
                    {
                        match cmp_driver::saved_frequencies(&live, &self.opening) {
                            Ok(targets) => {
                                let before = self.draft.clone();
                                self.draft = targets;
                                self.record_undo(before);
                            }
                            Err(e) => self.file_message = e,
                        }
                    }
                });
                ui.collapsing("Curve preset", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("JSON file");
                        ui.text_edit_singleline(&mut self.preset_path);
                        if ui
                            .add_enabled(readable && !stale, egui::Button::new("Save as…"))
                            .on_hover_text("Choose a file location and save the current draft")
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("Curve JSON", &["json"])
                                .set_file_name("curve.json")
                                .save_file()
                        {
                            self.preset_path = path.display().to_string();
                            self.file_message = self
                                .save_to(&path, true)
                                .map(|()| "Curve preset saved.".to_owned())
                                .unwrap_or_else(|e| e);
                        }
                        if ui
                            .add_enabled(writable, egui::Button::new("Open…"))
                            .on_hover_text("Choose a JSON curve file and load it into the draft")
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("Curve JSON", &["json"])
                                .pick_file()
                        {
                            self.preset_path = path.display().to_string();
                            self.file_message = self
                                .load_from(&path)
                                .map(|()| "Preset loaded into the draft.".to_owned())
                                .unwrap_or_else(|e| e);
                        }
                        if ui
                            .add_enabled(readable && !stale, egui::Button::new("Save draft"))
                            .on_hover_text("Save to a new file at the path above")
                            .clicked()
                        {
                            self.file_message = self
                                .save()
                                .map(|()| "Curve preset saved.".to_owned())
                                .unwrap_or_else(|e| e);
                        }
                        if ui
                            .add_enabled(writable, egui::Button::new("Load into draft"))
                            .clicked()
                        {
                            self.file_message = self
                                .load()
                                .map(|()| "Preset loaded into the draft.".to_owned())
                                .unwrap_or_else(|e| e);
                        }
                    });
                    if !self.file_message.is_empty() {
                        ui.label(&self.file_message);
                    }
                });
                if let Err(message) = feedback {
                    ui.colored_label(error_color(ui.visuals().dark_mode), message);
                }
                if self.readback_notice {
                    ui.label("The latest curve differs from the verified write. Review the draft before applying again.");
                }
                if self.submission.is_some() {
                    ui.label(if busy { "Applying curve…" } else { "Waiting for the refreshed curve…" });
                } else if readable && stale && same_grid {
                    self.review_conflicts(ui, &live, core, ready);
                } else if readable && !same_grid {
                    ui.label("The voltage grid changed. Reload current to start a draft on the new grid.");
                } else if !readable || !g.table_setter || g.core_offset.is_none() {
                    ui.label(
                        g.editor_points
                            .as_ref()
                            .and_then(|r| r.as_ref().err())
                            .map(String::as_str)
                            .unwrap_or("Curve writes unavailable on this driver."),
                    );
                }
            });
        (open, request)
    }

    fn review_conflicts(
        &mut self,
        ui: &mut egui::Ui,
        live: &[CurvePoint],
        core: Option<i32>,
        ready: bool,
    ) {
        ui.label("The card changed while editing. Review the new values.");
        if self.base_core_offset_mhz != core {
            let display = |v: Option<i32>| {
                v.map_or_else(|| "unavailable".to_owned(), |v| format!("{v:+} MHz"))
            };
            ui.label(format!(
                "Core offset   {} → {}",
                display(self.base_core_offset_mhz),
                display(core)
            ));
        }
        egui::ScrollArea::vertical()
            .min_scrolled_height(48.0)
            .max_height(115.0)
            .show(ui, |ui| {
                for ((old, now), &target) in self.base.iter().zip(live).zip(&self.draft) {
                    if old != now {
                        ui.label(format!(
                            "{} mV   {} → {} MHz   ·   offset {:+} → {:+} MHz   ·   draft {} MHz",
                            f64::from(old.voltage_uv.get()) / 1000.,
                            f64::from(old.clock_khz) / 1000.,
                            f64::from(now.clock_khz) / 1000.,
                            f64::from(old.delta_khz) / 1000.,
                            f64::from(now.delta_khz) / 1000.,
                            f64::from(target) / 1000.
                        ));
                    }
                }
            });
        if ui
            .add_enabled(ready, egui::Button::new("Keep draft targets"))
            .clicked()
        {
            self.base.copy_from_slice(live);
            self.base_core_offset_mhz = core;
            self.readback_notice = false;
        }
    }

    fn save(&self) -> Result<(), String> {
        self.save_to(std::path::Path::new(self.preset_path.trim()), false)
    }
    fn save_to(&self, path: &std::path::Path, overwrite: bool) -> Result<(), String> {
        let points = self
            .base
            .iter()
            .zip(&self.draft)
            .map(|(p, &target)| p.at_frequency(target))
            .collect::<Result<Vec<_>, _>>()?;
        let json = serde_json::to_vec_pretty(&points).map_err(|e| e.to_string())?;
        let mut options = OpenOptions::new();
        options.write(true);
        if overwrite {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let mut file = options
            .open(path)
            .map_err(|e| format!("Could not create preset: {e}"))?;
        file.write_all(&json).map_err(|e| e.to_string())
    }
    fn load(&mut self) -> Result<(), String> {
        let path = std::path::PathBuf::from(self.preset_path.trim());
        self.load_from(&path)
    }
    fn load_from(&mut self, path: &std::path::Path) -> Result<(), String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let saved: Vec<CurvePoint> = serde_json::from_reader(file).map_err(|e| e.to_string())?;
        let next = cmp_driver::saved_frequencies(&self.base, &saved)?;
        let before = self.draft.clone();
        self.draft = next;
        self.record_undo(before);
        Ok(())
    }

    fn graph(
        &mut self,
        ui: &mut egui::Ui,
        g: &Gpu,
        live: &[CurvePoint],
        history: &History,
        writable: bool,
    ) {
        let (outer, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 245.0), Sense::click_and_drag());
        let rect = Rect::from_min_max(outer.min + vec2(43., 17.), outer.max - vec2(16., 26.));
        let bins = if self.show_history {
            history.operating_points(Instant::now())
        } else {
            Default::default()
        };
        let lo = self.base[0].voltage_uv.get();
        let hi = self.base[self.base.len() - 1].voltage_uv.get();
        let xmin = bins
            .first_key_value()
            .map_or(lo, |(&(uv, _), _)| uv.min(lo)) as f32;
        let xmax =
            (bins.last_key_value().map_or(hi, |(&(uv, _), _)| uv.max(hi)) as f32).max(xmin + 1.);

        let max_clock = self
            .base
            .iter()
            .chain(&self.opening)
            .map(|p| {
                let available = g
                    .core_offset
                    .as_ref()
                    .map_or(0, |o| i64::from(o.maximum) * 1000 - i64::from(p.delta_khz));
                i64::from(p.clock_khz) + available.max(0)
            })
            .max()
            .unwrap_or(1) as f32;
        // Axis bounds depend on the hardware range, so dragging never rescales the plot.
        let sampled_max = bins.keys().map(|&(_, mhz)| mhz).max().unwrap_or(0) as f32 * 1000.;
        let ymax = (max_clock.max(sampled_max).max(300_000.) / 300_000.).ceil() * 300_000.;
        let xy = |uv: f32, khz: f32| {
            pos2(
                rect.left() + rect.width() * (uv - xmin) / (xmax - xmin),
                rect.bottom() - rect.height() * khz / ymax,
            )
        };
        let dark = ui.visuals().dark_mode;
        let axis_color = if dark {
            Color32::from_rgb(164, 184, 174)
        } else {
            CURRENT
        };
        let grid_color = if dark {
            Color32::from_rgb(56, 70, 63)
        } else {
            Color32::LIGHT_GRAY
        };
        let paint = ui.painter_at(outer);
        let font = FontId::proportional(11.0);
        paint.text(
            pos2(rect.left() - 4., outer.top()),
            Align2::RIGHT_TOP,
            "MHz",
            font.clone(),
            axis_color,
        );
        for i in 0..=4 {
            let freq = ymax * i as f32 / 4.;
            let y = xy(xmin, freq).y;
            paint.hline(rect.x_range(), y, Stroke::new(0.7_f32, grid_color));
            paint.text(
                pos2(rect.left() - 4., y),
                Align2::RIGHT_CENTER,
                format!("{:.0}", freq / 1000.),
                font.clone(),
                axis_color,
            );
            let uv = xmin + (xmax - xmin) * i as f32 / 4.;
            let x = xy(uv, 0.).x;
            paint.text(
                pos2(x, rect.bottom() + 3.),
                Align2::CENTER_TOP,
                format!("{:.0}", uv / 1000.),
                font.clone(),
                axis_color,
            );
        }
        paint.text(
            pos2(outer.right(), outer.bottom()),
            Align2::RIGHT_BOTTOM,
            "mV",
            font,
            axis_color,
        );
        let nearest = |pos: Pos2| {
            self.base
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    (xy(a.voltage_uv.get() as f32, 0.).x - pos.x)
                        .abs()
                        .total_cmp(&(xy(b.voltage_uv.get() as f32, 0.).x - pos.x).abs())
                })
                .map(|(i, _)| i)
        };
        let modifiers = ui.input(|i| i.modifiers);
        if response.clicked() || response.drag_started() {
            let pos = if response.drag_started() {
                ui.input(|i| i.pointer.press_origin())
            } else {
                response.interact_pointer_pos()
            };
            if let Some(pos) = pos
                && rect.contains(pos)
                && let Some(i) = nearest(pos)
            {
                if response.clicked() && modifiers.command {
                    self.range_anchor = Some(self.selected);
                }
                self.selected = i;
                if response.drag_started() && writable {
                    self.drag_snapshot = Some(self.draft.clone());
                    self.drag_start_khz = Some(self.draft[self.selected]);
                }
            }
        }
        if writable
            && response.dragged()
            && ui
                .input(|i| i.pointer.press_origin())
                .is_some_and(|p| rect.contains(p))
            && let Some(pos) = response.interact_pointer_pos()
            && let Some(limit) = &g.core_offset
        {
            let requested =
                ((rect.bottom() - pos.y) / rect.height() * ymax / 15000.).round() * 15000.;
            if modifiers.shift
                && let (Some(snapshot), Some(start_khz)) =
                    (&self.drag_snapshot, self.drag_start_khz)
            {
                let delta = requested as i64 - i64::from(start_khz);
                let (lo, hi) = self.selected_range().unwrap_or((0, self.draft.len() - 1));
                for i in lo..=hi {
                    self.draft[i] = self.clamp_slot(i, i64::from(snapshot[i]) + delta, Some(limit));
                }
            } else {
                self.draft[self.selected] =
                    self.clamp_slot(self.selected, requested as i64, Some(limit));
            }
        }
        if response.drag_stopped()
            && let Some(before) = self.drag_snapshot.take()
        {
            self.drag_start_khz = None;
            self.record_undo(before);
        }
        let lines = paint.with_clip_rect(rect.expand(4.));
        if let Some((lo, hi)) = self.selected_range() {
            let x0 = xy(self.base[lo].voltage_uv.get() as f32, 0.).x;
            let x1 = xy(self.base[hi].voltage_uv.get() as f32, 0.).x;
            let highlight = Rect::from_min_max(pos2(x0, rect.top()), pos2(x1, rect.bottom()));
            lines.rect_filled(highlight, 0.0, RANGE_FILL);
        }
        if let Some(VfLock::Manual(uv)) = g.vf_lock {
            let x = xy(uv.get() as f32, 0.).x;
            if rect.x_range().contains(x) {
                lines.vline(x, rect.y_range(), Stroke::new(1.5_f32, lock_color(dark)));
            }
        }
        if self.show_stock {
            lines.add(egui::Shape::line(
                self.base
                    .iter()
                    .map(|p| {
                        let stock = (i64::from(p.clock_khz) - i64::from(p.delta_khz)).max(0);
                        xy(p.voltage_uv.get() as f32, stock as f32)
                    })
                    .collect(),
                Stroke::new(1.5_f32, STOCK),
            ));
        }
        if !self.opening.is_empty() && self.opening != live {
            lines.add(egui::Shape::line(
                self.opening
                    .iter()
                    .map(|p| xy(p.voltage_uv.get() as f32, p.clock_khz as f32))
                    .collect(),
                Stroke::new(2.0_f32, Color32::LIGHT_GRAY),
            ));
        }
        lines.add(egui::Shape::line(
            live.iter()
                .map(|p| xy(p.voltage_uv.get() as f32, p.clock_khz as f32))
                .collect(),
            Stroke::new(3.0_f32, CURRENT),
        ));
        let draft: Vec<_> = self
            .base
            .iter()
            .zip(&self.draft)
            .map(|(p, v)| xy(p.voltage_uv.get() as f32, *v as f32))
            .collect();
        lines.add(egui::Shape::line(
            draft.clone(),
            Stroke::new(1.3_f32, DRAFT),
        ));
        for ((pos, base), &target) in draft.iter().zip(&self.base).zip(&self.draft) {
            if base.clock_khz != target {
                lines.circle_filled(*pos, 3.2, EDITED);
            } else {
                lines.circle_filled(*pos, 1.7, DRAFT);
            }
        }
        if !bins.is_empty() {
            let total: usize = bins.values().map(|bin| bin.count).sum();
            let pointer = response.hover_pos().filter(|pos| rect.contains(*pos));
            let mut nearest = None;
            let mut best_distance = 10.0;
            for (&(uv, mhz), bin) in &bins {
                let center = xy(uv as f32, mhz as f32 * 1000.);
                if !rect.contains(center) {
                    continue;
                }
                let share = bin.count as f32 / total as f32;
                let intensity = share.sqrt();
                let color = HISTORY.gamma_multiply(0.30 + 0.70 * intensity);
                lines.circle_filled(center, 5.0 + 3.0 * intensity, color);
                if let Some(pos) = pointer {
                    let distance = pos.distance(center);
                    if distance < best_distance {
                        best_distance = distance;
                        nearest = Some((uv, mhz, bin));
                    }
                }
            }
            if let Some((uv, mhz, bin)) = nearest {
                let power = bin
                    .mean_watts()
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.2} W"));
                response.on_hover_text_at_pointer(format!(
                    "{} mV · {mhz} MHz\n{} / {total} samples ({:.1}%)\nMean board power  {power}",
                    f64::from(uv) / 1000.,
                    bin.count,
                    100. * bin.count as f64 / total as f64
                ));
            }
        }
        lines.circle_stroke(draft[self.selected], 5.0, Stroke::new(2.0_f32, DRAFT));
        if let (Some(mv), Some(mhz)) = (g.voltage_mv, g.core_mhz) {
            let pos = xy(mv as f32 * 1000., mhz as f32 * 1000.);
            lines.circle_filled(pos, 4.0, live_color(dark));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, PointerButton, RawInput};

    #[test]
    fn graph_drag_edits_the_pressed_slot_only_and_waits_for_apply() {
        let mut gpu: Gpu = serde_json::from_value(serde_json::json!({
            "index": 0, "pci": "fixture", "voltage_source": "fixture",
            "core_offset": {"current": 0, "minimum": -300, "maximum": 300}
        }))
        .unwrap();
        let points: Vec<_> = (0..3u8)
            .map(|i| CurvePoint {
                slot: 43 + i,
                voltage_uv: (718750 + 6250 * u32::from(i)).try_into().unwrap(),
                clock_khz: 1350000 + 15000 * u32::from(i),
                delta_khz: 0,
            })
            .collect();
        gpu.editor_points = Some(Ok(points.clone()));
        let mut editor = Editor::new(&gpu);
        let ctx = Context::default();
        let mut top_left = Pos2::ZERO;
        let mut graph_width = 0.;
        let mut frame = |events: Vec<Event>| {
            let _ = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640., 400.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        top_left = ui.next_widget_position();
                        graph_width = ui.available_width();
                        editor.graph(ui, &gpu, &points, &History::default(), true);
                    });
                },
            );
            (top_left, graph_width)
        };
        let (start, width) = frame(vec![]);
        let press = start + vec2(44., 70.);
        let moved = start + vec2(width - 20., 100.);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![Event::PointerMoved(press), button(press, true)]);
        frame(vec![Event::PointerMoved(moved)]);
        frame(vec![button(moved, false)]);
        assert_eq!(editor.selected, 0);
        let edits = editor.edits();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].before, points[0]);
        assert_ne!(edits[0].target_khz, points[0].clock_khz);
        assert!(editor.submission.is_none());
        assert_eq!(editor.base, points);
        editor.reload(&points, Some(0));
        assert!(editor.edits().is_empty());
    }

    fn frame(
        ctx: &Context,
        editor: &mut Editor,
        gpu: &Gpu,
        events: Vec<Event>,
    ) -> (egui::FullOutput, Option<EditRequest>) {
        let mut request = None;
        let out = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000., 800.))),
                events,
                ..Default::default()
            },
            |ctx| {
                request = editor
                    .show(ctx, gpu, &History::default(), false, &Ok(String::new()))
                    .1;
            },
        );
        (out, request)
    }

    fn click(ctx: &Context, editor: &mut Editor, gpu: &Gpu, name: &str) -> Option<CurveRequest> {
        match click_request(ctx, editor, gpu, name) {
            Some(EditRequest::Apply(request)) => Some(request),
            None => None,
            Some(EditRequest::Test(_)) => panic!("Unexpected trial request"),
        }
    }

    fn click_request(
        ctx: &Context,
        editor: &mut Editor,
        gpu: &Gpu,
        name: &str,
    ) -> Option<EditRequest> {
        let (out, _) = frame(ctx, editor, gpu, vec![]);
        let pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == name => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Button missing: {name}"));
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(
            ctx,
            editor,
            gpu,
            vec![Event::PointerMoved(pos), button(true)],
        );
        frame(ctx, editor, gpu, vec![button(false)]).1
    }

    fn editable_gpu() -> Gpu {
        let mut gpu: Gpu = serde_json::from_value(serde_json::json!({
            "index":0, "pci":"fixture", "voltage_source":"fixture",
            "core_offset":{"current":0,"minimum":-300,"maximum":300}
        }))
        .unwrap();
        gpu.table_setter = true;
        let points: Vec<_> = (0..4u8)
            .map(|i| CurvePoint {
                slot: 43 + i,
                voltage_uv: (718750 + 6250 * u32::from(i)).try_into().unwrap(),
                clock_khz: 1350000 + 15000 * u32::from(i),
                delta_khz: 0,
            })
            .collect();
        gpu.editor_points = Some(Ok(points));
        gpu
    }

    #[test]
    fn untouched_rows_follow_boost_and_edited_rows_require_review() {
        let ctx = Context::default();
        let mut gpu = editable_gpu();
        let mut editor = Editor::new(&gpu);
        let opening = editor.opening.clone();
        editor.draft[1] -= 15000;
        let live = gpu.editor_points.as_mut().unwrap().as_mut().unwrap();
        live[0].clock_khz -= 30000;
        live[3].delta_khz += 15000;
        live[3].clock_khz += 15000;
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert_eq!(editor.base[0].clock_khz, 1320000);
        assert_eq!(editor.draft[3], 1410000);
        assert_eq!(editor.edits().len(), 1);
        assert_eq!(editor.opening, opening);
        let r = click(&ctx, &mut editor, &gpu, "Apply curve (1)").unwrap();
        assert_eq!(r.edits[0].before, opening[1]);
        assert_eq!(r.expected_core_offset_mhz, Some(0));

        // A verified write can be followed by thermal drift before the next poll.
        let live = gpu.editor_points.as_mut().unwrap().as_mut().unwrap();
        live[1] = live[1].at_frequency(1350000).unwrap();
        live[1].clock_khz -= 15000;
        live[2].clock_khz -= 15000;
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(editor.submission.is_none());
        assert!(editor.edits().is_empty());

        editor.draft[1] = 1365000;
        let live = gpu.editor_points.as_mut().unwrap().as_mut().unwrap();
        live[1].clock_khz = 1350000;
        gpu.core_offset.as_mut().unwrap().current = 80;
        let (out, _) = frame(&ctx, &mut editor, &gpu, vec![]);
        let contains = |needle: &str| {
            out.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains(needle)),
            )
        };
        assert!(contains("1335 → 1350 MHz") && contains("+0 MHz → +80 MHz"));
        assert!(click(&ctx, &mut editor, &gpu, "Apply curve (1)").is_none());
        assert!(click(&ctx, &mut editor, &gpu, "Keep draft targets").is_none());
        let r = click(&ctx, &mut editor, &gpu, "Apply curve (1)").unwrap();
        assert_eq!(r.edits[0].target_khz, 1365000);
        assert_eq!(r.edits[0].before.clock_khz, 1350000);
        assert_eq!(r.expected_core_offset_mhz, Some(80));
    }

    #[test]
    fn a_core_offset_change_alone_requires_review_and_grid_changes_keep_the_draft() {
        let ctx = Context::default();
        let mut gpu = editable_gpu();
        let mut editor = Editor::new(&gpu);
        editor.draft[1] = 1350000;
        gpu.core_offset.as_mut().unwrap().current = 80;
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(click(&ctx, &mut editor, &gpu, "Apply curve (1)").is_none());
        let live = gpu.editor_points.as_mut().unwrap().as_mut().unwrap();
        live.remove(0);
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert_eq!(editor.base.len(), 4);
        assert_eq!(editor.edits()[0].target_khz, 1350000);
        assert!(click(&ctx, &mut editor, &gpu, "Reload current").is_none());
        assert_eq!(editor.base.len(), 3);
        assert!(editor.edits().is_empty());
    }

    #[test]
    fn hovering_an_operating_point_shows_its_share_and_mean_power() {
        let ctx = Context::default();
        ctx.style_mut(|s| s.interaction.tooltip_delay = 0.0);
        let gpu = editable_gpu();
        let mut editor = Editor::new(&gpu);
        let points = Editor::points(&gpu);
        let mut history = History::default();
        let t = Instant::now();
        history.push(t, Some(718.75), Some(1350), Some(91000));
        history.push(t, Some(718.75), Some(1350), Some(93000));
        history.push(t, Some(725.), Some(1365), None);
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(click(&ctx, &mut editor, &gpu, "Show history").is_none());
        assert!(editor.show_history);

        let mut time = 10.;
        let mut render = |events: Vec<Event>| {
            time += 1.;
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 500.))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| editor.graph(ui, &gpu, &points, &history, true));
                },
            )
        };
        let out = render(vec![]);
        let mut circles: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.radius > 5.0 => Some(c),
                _ => None,
            })
            .collect();
        circles.sort_by(|a, b| b.radius.total_cmp(&a.radius));
        assert_eq!(circles.len(), 2);
        assert!(circles[0].fill.a() > circles[1].fill.a());
        let pos = circles[0].center + vec2(1., 0.);
        render(vec![Event::PointerMoved(pos)]);
        render(vec![]);
        let out = render(vec![]);
        assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)
            if t.galley.text().contains("718.75 mV · 1350 MHz\n2 / 3 samples (66.7%)\nMean board power  92.00 W"))));
        assert!(editor.edits().is_empty());
    }

    #[test]
    fn a_fresh_mismatching_readback_releases_the_editor_with_its_draft() {
        let mut gpu = editable_gpu();
        let mut editor = Editor::new(&gpu);
        editor.draft[1] -= 15000;
        editor.submission = Some(Submission::Writing);
        let live = Editor::points(&gpu);
        editor.poll_submission(&gpu, &live, false, true);
        assert!(matches!(
            editor.submission,
            Some(Submission::AwaitingSnapshot(_))
        ));
        gpu.curve_sampled_at = Some(Instant::now() + std::time::Duration::from_secs(1));
        editor.poll_submission(&gpu, &live, false, true);
        assert!(editor.submission.is_none());
        assert!(editor.readback_notice);
        assert_eq!(editor.edits()[0].target_khz, 1350000);
    }

    #[test]
    fn flatten_can_be_tested_with_an_optional_lock_and_keeps_the_draft_after_restore() {
        let ctx = Context::default();
        let mut gpu = editable_gpu();
        gpu.vf_writable = true;
        gpu.vf_lock = Some(VfLock::Auto);
        let mut editor = Editor::new(&gpu);
        let point = Editor::points(&gpu)[editor.selected];
        gpu.vf_points = vec![cmp_driver::VfPoint {
            voltage_uv: point.voltage_uv,
            clock_khz: point.clock_khz,
        }];
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(click(&ctx, &mut editor, &gpu, "Flatten right").is_none());
        assert!(click(&ctx, &mut editor, &gpu, "Lock to 725 mV during test").is_none());
        let Some(EditRequest::Test(request)) =
            click_request(&ctx, &mut editor, &gpu, "Test for 30 s")
        else {
            panic!("Test button did not submit the draft");
        };
        assert_eq!(request.vf_lock, Some(VfLock::Manual(point.voltage_uv)));
        assert_eq!(request.curve.edits.len(), 2);
        assert!(
            request
                .curve
                .edits
                .iter()
                .all(|edit| edit.target_khz == point.clock_khz)
        );
        editor.trial_restored();
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert_eq!(editor.edits().len(), 2);
    }

    #[test]
    fn flatten_apply_and_revert_through_the_editor_window() {
        let ctx = Context::default();
        let mut gpu = editable_gpu();
        let points = Editor::points(&gpu);
        let mut editor = Editor::new(&gpu);

        // Complete egui's first window sizing pass before hit-testing its buttons.
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(click(&ctx, &mut editor, &gpu, "Flatten right").is_none());
        assert_eq!(editor.draft, [1350000, 1365000, 1365000, 1365000]);
        let apply = click(&ctx, &mut editor, &gpu, "Apply curve (2)").unwrap();
        assert_eq!(
            apply
                .edits
                .iter()
                .map(|e| e.before.slot)
                .collect::<Vec<_>>(),
            [45, 46]
        );
        assert!(apply.edits.iter().all(|e| e.target_khz == 1365000));
        let mut changed = points.clone();
        for e in apply.edits {
            let p = changed
                .iter_mut()
                .find(|p| p.slot == e.before.slot)
                .unwrap();
            *p = p.at_frequency(e.target_khz).unwrap();
        }
        gpu.editor_points = Some(Ok(changed));
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(editor.submission.is_none());
        assert!(editor.edits().is_empty());
        assert!(click(&ctx, &mut editor, &gpu, "Revert to opening curve").is_none());
        let undo = click(&ctx, &mut editor, &gpu, "Apply curve (2)").unwrap();
        assert_eq!(
            undo.edits.iter().map(|e| e.target_khz).collect::<Vec<_>>(),
            [1380000, 1395000]
        );
    }

    #[test]
    fn group_operations_interpolate_undo_redo_and_trial_duration() {
        let ctx = Context::default();
        let mut gpu = editable_gpu();
        gpu.vf_writable = true;
        gpu.vf_lock = Some(VfLock::Auto);
        let mut editor = Editor::new(&gpu);

        // Shift entire curve up by 15 MHz, then undo and redo.
        editor.shift_points(15_000, gpu.core_offset.as_ref());
        assert_eq!(editor.draft, [1365000, 1380000, 1395000, 1410000]);
        editor.undo();
        assert_eq!(editor.draft, [1350000, 1365000, 1380000, 1395000]);
        editor.redo();
        assert_eq!(editor.draft, [1365000, 1380000, 1395000, 1410000]);

        // Flatten left from index 2.
        editor.selected = 2;
        editor.flatten_left();
        assert_eq!(editor.draft, [1395000, 1395000, 1395000, 1410000]);

        // Linear interpolation between index 0 (1350 MHz) and index 3 (1440 MHz).
        editor.draft = vec![1350000, 1350000, 1350000, 1440000];
        editor.range_anchor = Some(0);
        editor.selected = 3;
        editor.interpolate_range(gpu.core_offset.as_ref());
        assert_eq!(editor.draft, [1350000, 1380000, 1410000, 1440000]);

        // Shift only the selected range [1..=2].
        editor.range_anchor = Some(1);
        editor.selected = 2;
        editor.shift_points(-15_000, gpu.core_offset.as_ref());
        assert_eq!(editor.draft, [1350000, 1365000, 1395000, 1440000]);

        // Selecting 60 s updates the Test button and TrialRequest duration.
        frame(&ctx, &mut editor, &gpu, vec![]);
        assert!(click(&ctx, &mut editor, &gpu, "60 s").is_none());
        let Some(EditRequest::Test(request)) =
            click_request(&ctx, &mut editor, &gpu, "Test for 60 s")
        else {
            panic!("Test for 60 s did not submit the draft");
        };
        assert_eq!(request.duration_secs, Some(60));
    }
}
