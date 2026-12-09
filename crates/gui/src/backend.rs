// SPDX-License-Identifier: GPL-3.0-or-later
use cmp_driver::{Gpu, Monitor, WriteRequest};
use eframe::egui::Context;
use std::{
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

pub enum WriteEvent {
    TrialStarted(crate::trial::TrialControl),
    Finished(Result<Completion, String>),
}

pub enum Completion {
    Applied(String),
    Restored,
    SavedProfile(String),
    StartupChanged,
}

pub type Sample = (Instant, Result<Vec<Gpu>, String>);

pub fn monitor(ctx: Context) -> Result<Receiver<Sample>, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("cmp-monitor".into())
        .spawn(move || {
            let mut driver = Monitor::default();
            loop {
                let result = driver.sample();
                if tx.send((Instant::now(), result)).is_err() {
                    break;
                }
                ctx.request_repaint();
                thread::sleep(Duration::from_secs(1));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

pub fn apply(ctx: Context, request: WriteRequest) -> Result<Receiver<WriteEvent>, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("cmp-write".into())
        .spawn(move || {
            let result = serde_json::to_string(&request)
                .map_err(|e| e.to_string())
                .and_then(|json| authorize("--write", &json));
            let _ = tx.send(WriteEvent::Finished(result.map(Completion::Applied)));
            ctx.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

#[cfg(windows)]
use crate::windows::authorize;

#[cfg(target_os = "linux")]
fn authorize(flag: &str, json: &str) -> Result<String, String> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = Command::new("/usr/bin/pkexec")
        .arg("--disable-internal-agent")
        .arg(exe)
        .args([flag, json])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(if err.trim().is_empty() {
            format!("Authorization or write failed: {}", out.status)
        } else {
            err.trim().into()
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}

pub fn configure_startup(
    ctx: Context,
    request: crate::startup::Change,
) -> Result<Receiver<WriteEvent>, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("cmp-startup".into())
        .spawn(move || {
            let result = serde_json::to_string(&request)
                .map_err(|e| e.to_string())
                .and_then(|json| authorize("--configure-startup", &json))
                .map(|_| Completion::StartupChanged);
            let _ = tx.send(WriteEvent::Finished(result));
            ctx.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

pub fn trial(
    ctx: Context,
    request: cmp_driver::TrialRequest,
) -> Result<Receiver<WriteEvent>, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("cmp-trial".into())
        .spawn(move || {
            let result = crate::trial::start(request, |control| {
                let delivered = tx.send(WriteEvent::TrialStarted(control)).is_ok();
                ctx.request_repaint();
                delivered
            });
            let _ = tx.send(WriteEvent::Finished(result));
            ctx.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

pub struct SaveProfileRequest {
    pub directory: std::path::PathBuf,
    pub name: String,
    pub index: u32,
    pub pci: String,
    pub overwrite: bool,
    pub clock_min_mhz: Option<i32>,
    pub clock_max_mhz: Option<i32>,
}

pub fn save_profile(ctx: Context, req: SaveProfileRequest) -> Result<Receiver<WriteEvent>, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("cmp-profile-save".into())
        .spawn(move || {
            let result = cmp_driver::profile_gpu(cmp_driver::Target {
                index: Some(req.index),
                pci: Some(&req.pci),
            })
            .and_then(|gpu| {
                cmp_driver::NamedProfile::capture_with_clocks(
                    &gpu,
                    req.clock_min_mhz,
                    req.clock_max_mhz,
                )
            })
            .and_then(|profile| {
                if req.overwrite {
                    cmp_driver::save_named_profile_overwrite(&req.directory, &req.name, &profile)
                } else {
                    cmp_driver::save_named_profile(&req.directory, &req.name, &profile)
                }
            })
            .map(|()| Completion::SavedProfile(req.name));
            let _ = tx.send(WriteEvent::Finished(result));
            ctx.request_repaint();
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}
