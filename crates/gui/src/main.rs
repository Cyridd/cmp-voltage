// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg_attr(windows, windows_subsystem = "windows")]
mod backend;
mod curve_editor;
mod history;
mod profile_view;
mod startup;
mod trial;
mod view;
#[cfg(windows)]
mod windows;

use cmp_driver::{Gpu, LABELS, Request, Settings, VfPoint, WriteRequest};
use eframe::egui::{self, Context};
use history::History;
use std::{
    collections::BTreeMap,
    process::ExitCode,
    sync::mpsc::{Receiver, TryRecvError},
    time::Instant,
};

#[derive(Clone, Copy, PartialEq)]
enum VfChoice {
    Auto,
    Point(VfPoint),
}

struct App {
    curve_editor: Option<curve_editor::Editor>,
    vf_choice: Option<VfChoice>,
    cards: Vec<Gpu>,
    selected: Option<String>,
    samples: Option<Receiver<backend::Sample>>,
    monitor_status: String,
    history: History,
    profiles: BTreeMap<String, Settings>,
    preset: Option<String>,
    fields: [String; 5],
    confirmation: Option<Request>,
    write: Option<Receiver<backend::WriteEvent>>,
    trial: Option<trial::TrialControl>,
    named_profiles: profile_view::Profiles,
    feedback: Result<String, String>,
    theme: view::ThemeMode,
    applied_dark: Option<bool>,
}

impl App {
    fn new(ctx: &Context) -> Self {
        let theme = view::ThemeMode::load();
        let dark = theme.is_dark(ctx);
        view::apply_theme(ctx, dark);
        let (samples, status) = match backend::monitor(ctx.clone()) {
            Ok(samples) => (Some(samples), "Connecting…".into()),
            Err(error) => (None, error),
        };
        let (profiles, feedback) = match cmp_driver::profiles(None) {
            Ok(p) => (p, Ok(String::new())),
            Err(e) => (
                BTreeMap::new(),
                Err(format!("Could not load profiles: {e}")),
            ),
        };
        Self {
            cards: vec![],
            selected: None,
            curve_editor: None,
            vf_choice: None,
            samples,
            monitor_status: status,
            history: History::default(),
            profiles,
            preset: None,
            fields: Default::default(),
            confirmation: None,
            write: None,
            trial: None,
            named_profiles: profile_view::Profiles::new(),
            feedback,
            theme,
            applied_dark: Some(dark),
        }
    }
    fn current(&self) -> Option<&Gpu> {
        self.cards
            .iter()
            .find(|g| Some(&g.pci) == self.selected.as_ref())
    }
    fn select(&mut self, pci: String) {
        if self.selected.as_ref() != Some(&pci) {
            self.curve_editor = None;
            self.selected = Some(pci);
            self.vf_choice = None;
            self.history = History::default();
            self.choose_preset(None);
            self.confirmation = None;
        }
    }
    fn choose_preset(&mut self, name: Option<String>) {
        let settings = name
            .as_ref()
            .and_then(|n| self.profiles.get(n))
            .cloned()
            .unwrap_or_default();
        self.fields = settings
            .values()
            .map(|v| v.map(|v| v.to_string()).unwrap_or_default());
        self.preset = name;
    }
    fn operation(&self, gpu: &Gpu) -> Result<Option<Settings>, String> {
        if self.preset.as_ref().and_then(|n| self.profiles.get(n)) == Some(&Settings::default()) {
            return Ok(None);
        }
        let mut values = [None; 5];
        for (i, field) in self.fields.iter().enumerate() {
            let value = field.trim();
            if !value.is_empty() {
                values[i] = Some(
                    value
                        .parse()
                        .map_err(|_| format!("{} requires a whole number.", LABELS[i]))?,
                );
            }
        }
        let settings = Settings::from_values(values);
        settings.validate(gpu)?;
        Ok(Some(settings))
    }
    fn receive(&mut self, now: Instant, result: Result<Vec<Gpu>, String>) {
        match result {
            Ok(cards) if !cards.is_empty() => {
                self.cards = cards;
                if self.current().is_none() {
                    self.select(self.cards[0].pci.clone());
                }
                if self
                    .confirmation
                    .as_ref()
                    .is_some_and(|r| !self.target_present(r.index, &r.pci))
                {
                    self.confirmation = None;
                }
                self.monitor_status.clear();
            }
            other => {
                self.monitor_status = other
                    .err()
                    .unwrap_or_else(|| "No supported NVIDIA CMP HX GPU detected.".into());
                self.cards.clear();
                self.vf_choice = None;
                self.confirmation = None;
            }
        }
        let (mv, mhz, mw) = self
            .current()
            .map(|g| (g.voltage_mv, g.core_mhz, g.draw_mw))
            .unwrap_or_default();
        self.history.push(now, mv, mhz, mw);
    }
    fn poll(&mut self) {
        loop {
            match self.samples.as_ref().map(Receiver::try_recv) {
                Some(Ok((time, sample))) => self.receive(time, sample),
                Some(Err(TryRecvError::Disconnected)) => {
                    self.samples = None;
                    self.receive(Instant::now(), Err("GPU monitoring stopped.".into()));
                    break;
                }
                _ => break,
            }
        }
        while let Some(rx) = &self.write {
            use backend::{Completion, WriteEvent};
            match rx.try_recv() {
                Ok(WriteEvent::TrialStarted(control)) => {
                    self.trial = Some(control);
                    self.feedback = Ok("Curve test running.".into());
                }
                Ok(WriteEvent::Finished(result)) => {
                    self.write = None;
                    self.trial = None;
                    self.feedback = match result {
                        Ok(Completion::Applied(message)) => Ok(message),
                        Ok(Completion::Restored) => {
                            if let Some(editor) = &mut self.curve_editor {
                                editor.trial_restored();
                            }
                            Ok("Curve test ended. Previous offsets and V/F lock restored.".into())
                        }
                        Ok(Completion::SavedProfile(name)) => {
                            self.named_profiles.saved(&name);
                            Ok(format!("Saved profile {name}."))
                        }
                        Ok(Completion::StartupChanged) => self.named_profiles.startup_changed(),
                        Err(error) => {
                            self.named_profiles.refresh_startup();
                            Err(error)
                        }
                    };
                }
                Err(TryRecvError::Disconnected) => {
                    self.write = None;
                    self.trial = None;
                    self.feedback = Err("The tuning worker stopped.".into());
                }
                Err(TryRecvError::Empty) => break,
            }
        }
    }

    fn target_present(&self, index: u32, pci: &str) -> bool {
        self.current()
            .is_some_and(|g| g.index == index && g.pci == pci)
    }
    fn start_write(&mut self, ctx: &Context, request: WriteRequest) {
        let (index, pci) = match &request {
            WriteRequest::Settings(r) => (r.index, &r.pci),
            WriteRequest::Vf(r) => (r.index, &r.pci),
            WriteRequest::Curve(r) => (r.index, &r.pci),
            WriteRequest::Named(r) => (r.index, &r.pci),
        };
        if self.write.is_some() || !self.target_present(index, pci) {
            return;
        }
        self.start_worker(
            backend::apply(ctx.clone(), request),
            "Waiting for administrator authorization and driver response…",
        );
    }

    fn start_trial(&mut self, ctx: &Context, request: cmp_driver::TrialRequest) {
        let curve = &request.curve;
        if self.write.is_none() && self.target_present(curve.index, &curve.pci) {
            self.start_worker(
                backend::trial(ctx.clone(), request),
                "Waiting for administrator authorization to start the curve test…",
            );
        }
    }

    fn start_worker(
        &mut self,
        worker: Result<Receiver<backend::WriteEvent>, String>,
        message: &str,
    ) {
        match worker {
            Ok(rx) => {
                self.write = Some(rx);
                self.feedback = Ok(message.into());
            }
            Err(e) => self.feedback = Err(e),
        }
    }
}

fn reset_summary(g: &Gpu) -> String {
    let watts = g
        .factory_mw
        .map(|v| format!(" ({:.1} W)", f64::from(v) / 1000.0))
        .unwrap_or_default();
    format!(
        "Restore the factory power limit{watts}, zero supported global and per-point offsets and release the clock and V/F locks."
    )
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll();
        if self.write.is_some()
            && self.trial.is_none()
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.feedback = Ok("Finish or cancel the pending write before closing.".into());
        }
        self.window(ctx);
    }
}

fn report(text: &str, error: bool) {
    #[cfg(windows)]
    windows::message(text, error);
    #[cfg(target_os = "linux")]
    if error {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
}
fn helper_exit(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error, true);
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !args.is_empty() {
        let startup = match args.as_slice() {
            [flag] if flag == "--apply-startup" => Some(startup::apply()),
            [flag, json] if flag == "--configure-startup" => Some(
                json.to_str()
                    .ok_or_else(|| "Invalid startup request encoding".to_owned())
                    .and_then(startup::configure),
            ),
            _ => None,
        };
        if let Some(result) = startup {
            return helper_exit(result.map(|message| {
                #[cfg(target_os = "linux")]
                if !message.is_empty() {
                    println!("{message}");
                }
                #[cfg(windows)]
                let _ = message;
            }));
        }
        #[cfg(target_os = "linux")]
        if let [flag, request] = args.as_slice()
            && flag == "--trial"
        {
            let result = request
                .to_str()
                .ok_or_else(|| "Invalid curve test request".to_owned())
                .and_then(|json| trial::helper(json, std::io::stdin(), std::io::stdout()));
            return helper_exit(result);
        }
        #[cfg(windows)]
        if let [flag, port, nonce, request] = args.as_slice()
            && flag == "--trial"
        {
            let result = match (port.to_str(), nonce.to_str(), request.to_str()) {
                (Some(port), Some(nonce), Some(json)) => trial::run(port, nonce, json),
                _ => Err("Invalid curve test request".into()),
            };
            return helper_exit(result);
        }
        let result = match args.as_slice() {
            [flag, json] if flag == "--write" => json
                .to_str()
                .ok_or_else(|| "Invalid request encoding.".to_string())
                .and_then(cmp_driver::write_request),
            _ => Err("Expected --write followed by a tuning request.".into()),
        };
        return match result {
            Ok(msg) => {
                #[cfg(target_os = "linux")]
                println!("{msg}");
                #[cfg(windows)]
                if msg.contains("unavailable") {
                    report(&msg, false);
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                report(&err, true);
                ExitCode::FAILURE
            }
        };
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([820.0, 710.0])
            .with_min_inner_size([520.0, 420.0])
            .with_app_id("io.cmpvoltage.Monitor"),
        ..Default::default()
    };
    match eframe::run_native(
        "CMP Voltage",
        opts,
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report(&e.to_string(), true);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> App {
        App {
            cards: vec![],
            selected: None,
            curve_editor: None,
            vf_choice: None,
            samples: None,
            monitor_status: String::new(),
            history: History::default(),
            profiles: BTreeMap::from([("stock".into(), Settings::default())]),
            preset: None,
            fields: Default::default(),
            confirmation: None,
            write: None,
            trial: None,
            named_profiles: profile_view::Profiles::default(),
            feedback: Ok(String::new()),
            theme: view::ThemeMode::Light,
            applied_dark: None,
        }
    }

    fn gpu(addr: &str, index: u32) -> Gpu {
        serde_json::from_value(serde_json::json!({
            "index": index, "pci": addr, "voltage_source": "fixture", "power_range_mw": [110000,220000]
        })).unwrap()
    }

    #[test]
    fn main_panel_and_curve_editor_distinguish_the_lock_from_live_voltage() {
        let ctx = Context::default();
        let mut app = form();
        let mut g = gpu("card-a", 0);
        g.vf_points = serde_json::from_value(serde_json::json!([
            {"voltage_uv": 700000, "clock_khz": 1305000},
            {"voltage_uv": 750000, "clock_khz": 1365000}
        ]))
        .unwrap();
        app.select(g.pci.clone());
        app.vf_choice = Some(VfChoice::Auto);
        app.curve_editor = Some(curve_editor::Editor::new(&g));
        let manual = Some("731.25".parse().unwrap());
        let mut time = 0.0;
        for (lock, mv, mhz, lock_text, live_text) in [
            (manual, Some(718.75), Some(1350), "731.25 mV", "718.75 mV"),
            (
                Some(cmp_driver::VfLock::Auto),
                Some(643.75),
                None,
                "Auto",
                "643.75 mV",
            ),
            (None, Some(718.75), Some(1350), "—", "718.75 mV"),
            (manual, None, Some(1350), "731.25 mV", "—"),
        ] {
            g.vf_lock = lock;
            g.voltage_mv = mv;
            g.core_mhz = mhz;
            app.cards = vec![g.clone()];
            let mut frame = || {
                time += 1.0;
                ctx.run(
                    egui::RawInput {
                        time: Some(time),
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1050., 950.),
                        )),
                        ..Default::default()
                    },
                    |ctx| app.window(ctx),
                )
            };
            frame(); // Let the initial layout and window fade-in finish.
            let output = frame();
            for label in [
                format!("Requested V/F lock  {lock_text}"),
                format!("Live core voltage  {live_text}"),
            ] {
                let count = output
                    .shapes
                    .iter()
                    .filter(
                        |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == label),
                    )
                    .count();
                assert_eq!(count, 2, "{label} must appear in both views");
            }
            let lock_x = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::LineSegment { points, stroke } if stroke.color == view::LOCK => {
                    Some(points[0].x)
                }
                _ => None,
            });
            let live_x = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.fill == view::LIVE => Some(c.center.x),
                _ => None,
            });
            assert_eq!(lock_x.is_some(), lock == manual);
            assert_eq!(live_x.is_some(), mv.is_some() && mhz.is_some());
            if let (Some(request), Some(actual)) = (lock_x, live_x) {
                assert!(actual < request);
            }
        }
    }

    #[test]
    fn empty_custom_fields_never_request_a_factory_reset() {
        let mut app = form();
        let g = gpu("card-a", 0);
        assert!(app.operation(&g).is_err());
        app.choose_preset(Some("stock".into()));
        assert_eq!(app.operation(&g).unwrap(), None);
        app.choose_preset(None);
        app.fields[0] = "150".into();
        assert_eq!(app.operation(&g).unwrap().unwrap().power_w, Some(150));
        app.fields[0] = "1.2".into();
        assert!(app.operation(&g).is_err());
    }

    #[test]
    fn operating_history_switches_with_the_selected_gpu() {
        let mut app = form();
        let t = Instant::now();
        let mut a = gpu("card-a", 0);
        a.voltage_mv = Some(718.75);
        a.core_mhz = Some(1350);
        let mut b = gpu("card-b", 1);
        b.voltage_mv = Some(725.);
        b.core_mhz = Some(1365);
        app.receive(t, Ok(vec![a.clone(), b.clone()]));
        assert_eq!(app.history.operating_points(t)[&(718750, 1350)].count, 1);
        app.select(b.pci.clone());
        assert!(app.history.operating_points(t).is_empty());
        app.receive(t, Ok(vec![a, b]));
        assert_eq!(app.history.operating_points(t).len(), 1);
        assert_eq!(app.history.operating_points(t)[&(725000, 1365)].count, 1);
    }

    #[test]
    fn a_pending_reset_is_cancelled_if_the_gpu_moves_or_disappears() {
        let mut app = form();
        app.receive(Instant::now(), Ok(vec![gpu("card-a", 0)]));
        app.fields[0] = "150".into();
        app.confirmation = Some(Request {
            index: 0,
            pci: "card-a".into(),
            settings: None,
        });
        app.receive(Instant::now(), Ok(vec![gpu("card-b", 0), gpu("card-a", 1)]));
        assert!(app.confirmation.is_none());
        assert_eq!(app.current().unwrap().index, 1);
        assert_eq!(app.fields[0], "150");

        app.confirmation = Some(Request {
            index: 1,
            pci: "card-a".into(),
            settings: None,
        });
        app.receive(Instant::now(), Err("disconnected".into()));
        assert!(app.current().is_none());
        assert!(app.confirmation.is_none());
        app.receive(Instant::now(), Ok(vec![gpu("card-b", 0)]));
        assert_eq!(app.current().unwrap().pci, "card-b");
        assert!(app.fields.iter().all(String::is_empty));
    }
}
