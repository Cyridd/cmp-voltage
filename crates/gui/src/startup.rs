// SPDX-License-Identifier: GPL-3.0-or-later
use cmp_driver::{Gpu, Monitor, NamedProfile, Target, apply_named_profile_if};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(any(windows, test))]
mod task;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

pub const WHEN: &str = if cfg!(windows) {
    "at sign-in and resume"
} else {
    "at boot and resume"
};
const SNAPSHOT: &str = "profile.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub name: String,
    pub pci: String,
    pub profile: NamedProfile,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupConfig {
    version: u32,
    entries: Vec<Selection>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredStartup {
    Multi(StartupConfig),
    Legacy(Selection),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum StartupOp {
    Set(Selection),
    RemovePci(String),
    DisableAll,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    #[cfg(windows)]
    account: String,
    op: StartupOp,
}

pub struct Startup {
    directory: PathBuf,
    #[cfg(windows)]
    account: String,
}

impl Startup {
    pub fn current() -> Result<Self, String> {
        platform::location()
    }

    pub fn load(&self) -> Result<Vec<Selection>, String> {
        let file = match File::open(self.directory.join(SNAPSHOT)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("Cannot read startup profile: {e}")),
        };
        parse_startup(io::BufReader::new(file))
    }

    pub fn change(&self, op: StartupOp) -> Change {
        Change {
            #[cfg(windows)]
            account: self.account.clone(),
            op,
        }
    }
}

fn parse_startup(reader: impl Read) -> Result<Vec<Selection>, String> {
    let stored: StoredStartup =
        serde_json::from_reader(reader).map_err(|e| format!("Invalid startup profile: {e}"))?;
    match stored {
        StoredStartup::Legacy(selection) => Ok(vec![selection]),
        StoredStartup::Multi(config) => {
            if config.version != 2 {
                return Err(format!(
                    "Unsupported startup profile version {}",
                    config.version
                ));
            }
            let mut seen = Vec::<String>::new();
            for entry in &config.entries {
                let lower = entry.pci.to_ascii_lowercase();
                if seen.contains(&lower) {
                    return Err(format!("Duplicate startup entry for PCI {}", entry.pci));
                }
                seen.push(lower);
            }
            Ok(config.entries)
        }
    }
}

fn serialize_startup(entries: &[Selection]) -> Result<Vec<u8>, String> {
    let config = StartupConfig {
        version: 2,
        entries: entries.to_vec(),
    };
    serde_json::to_vec_pretty(&config).map_err(|e| e.to_string())
}

pub fn configure(json: &str) -> Result<String, String> {
    let change: Change = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let startup = Startup::current()?;
    #[cfg(windows)]
    if change.account != startup.account {
        return Err(
            "Authorize startup using the same Windows account that launched CMP Voltage.".into(),
        );
    }
    cmp_driver::with_tuning_lock(|| {
        let snapshot = startup.directory.join(SNAPSHOT);
        match change.op {
            StartupOp::Set(selection) => {
                let cards = Monitor::default().sample()?;
                let gpu = matching_gpu(&cards, &selection.pci)?;
                selection.profile.preview(gpu)?;
                platform::prepare_directory(&startup)?;
                let mut entries = startup.load().unwrap_or_default();
                if let Some(existing) = entries
                    .iter_mut()
                    .find(|e| e.pci.eq_ignore_ascii_case(&selection.pci))
                {
                    *existing = selection.clone();
                } else {
                    entries.push(selection.clone());
                }
                let data = serialize_startup(&entries)?;
                let executable = startup.directory.join(platform::EXECUTABLE);
                let mut running = File::open(platform::running_executable()?)
                    .map_err(|e| format!("Cannot read the running CMP Voltage executable: {e}"))?;
                replace_file(&executable, &mut running, 0o755)?;
                platform::enable(&startup, &executable)?;
                // Publish the new profile only after the OS accepted the startup registration.
                replace_file(&snapshot, &mut data.as_slice(), 0o644)?;
                Ok(format!("{} will apply {WHEN}.", selection.name))
            }
            StartupOp::RemovePci(pci) => {
                platform::check_directory(&startup)?;
                let mut entries = startup.load()?;
                let before = entries.len();
                entries.retain(|e| !e.pci.eq_ignore_ascii_case(&pci));
                if entries.len() == before {
                    return Ok("No startup profile was configured for this GPU.".into());
                }
                if entries.is_empty() {
                    if remove_file(&snapshot)? {
                        platform::disable(&startup).map_err(|e| {
                            format!(
                                "Startup profile cleared. Could not remove its startup entry: {e}"
                            )
                        })?;
                    }
                    Ok("Startup profile disabled.".into())
                } else {
                    let data = serialize_startup(&entries)?;
                    replace_file(&snapshot, &mut data.as_slice(), 0o644)?;
                    Ok(format!(
                        "Removed startup profile for PCI {pci} ({} remaining).",
                        entries.len()
                    ))
                }
            }
            StartupOp::DisableAll => {
                platform::check_directory(&startup)?;
                if remove_file(&snapshot)? {
                    platform::disable(&startup).map_err(|e| {
                        format!("Startup profile cleared. Could not remove its startup entry: {e}")
                    })?;
                }
                Ok("Startup profile disabled.".into())
            }
        }
    })
}

pub fn apply() -> Result<String, String> {
    let startup = Startup::current()?;
    platform::check_directory(&startup)?;
    let entries = startup.load()?;
    if entries.is_empty() {
        return Ok(String::new());
    }
    let mut monitor = Monitor::default();
    let mut sample = || monitor.sample();
    let ready = wait_for_gpus(&entries, &mut sample, Duration::from_secs(45));
    let mut messages = Vec::new();
    let mut errors = Vec::new();
    for (selection, status) in entries.iter().zip(ready) {
        match status {
            Ok(index) => {
                // Hold no configuration lock while waiting for the NVIDIA driver. Recheck
                // the installed snapshot before writing so a disable or replacement wins.
                match apply_named_profile_if(
                    Target {
                        index: Some(index),
                        pci: Some(&selection.pci),
                    },
                    &selection.profile,
                    || Ok(startup.load()?.iter().any(|latest| latest == selection)),
                ) {
                    Ok(msg) if !msg.is_empty() => messages.push(msg),
                    Ok(_) => (),
                    Err(e) => {
                        errors.push(format!("PCI {} ({}): {e}", selection.pci, selection.name))
                    }
                }
            }
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(messages.join("\n"))
    } else {
        Err(errors.join("\n"))
    }
}

fn matching_gpu<'a>(cards: &'a [Gpu], pci: &str) -> Result<&'a Gpu, String> {
    cards
        .iter()
        .find(|g| g.pci.eq_ignore_ascii_case(pci))
        .ok_or_else(|| "The GPU selected for the startup profile is missing".into())
}

fn wait_for_gpus(
    entries: &[Selection],
    sample: &mut impl FnMut() -> Result<Vec<Gpu>, String>,
    timeout: Duration,
) -> Vec<Result<u32, String>> {
    let deadline = Instant::now() + timeout;
    loop {
        let sampled = sample();
        let results: Vec<Result<u32, String>> = entries
            .iter()
            .map(|selection| {
                sampled
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|cards| {
                        let gpu = matching_gpu(cards, &selection.pci)?;
                        selection.profile.preview(gpu)?;
                        Ok(gpu.index)
                    })
                    .map_err(|e| format!("Cannot apply startup profile {}: {e}", selection.name))
            })
            .collect();
        if results.iter().all(Result::is_ok) || Instant::now() >= deadline {
            return results;
        }
        thread::sleep(
            Duration::from_secs(1).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn replace_file(path: &Path, content: &mut impl Read, mode: u32) -> Result<(), String> {
    let name = path
        .file_name()
        .ok_or("Missing startup filename")?
        .to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(windows)]
    let _ = mode;
    let mut file = options
        .open(&temporary)
        .map_err(|e| format!("Cannot prepare startup file {name}: {e}"))?;
    let result = (|| {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        io::copy(content, &mut file)?;
        file.flush()?;
        file.sync_all()
    })();
    drop(file);
    let result = result.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(|e| format!("Cannot install startup file {name}: {e}"))
}

fn remove_file(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Cannot remove startup file: {e}")),
    }
}

fn run(command: &mut Command, label: &str) -> Result<(), String> {
    let output = command.output().map_err(|e| format!("{label}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    Err(if message.trim().is_empty() {
        format!("{label}: {}", output.status)
    } else {
        format!("{label}: {}", message.trim())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cmp_driver::{CurvePoint, VfPoint};

    fn ready_gpu() -> Gpu {
        let mut gpu: Gpu = serde_json::from_value(serde_json::json!({
            "index": 3, "pci": "target", "voltage_source": "fixture",
            "vf_writable": true, "vf_lock": "auto", "limit_mw": 150000,
            "power_range_mw": [110000, 220000],
            "core_offset": {"current": 0, "minimum": -300, "maximum": 300},
            "mem_offset": {"current": 0, "minimum": -500, "maximum": 500}
        }))
        .unwrap();
        gpu.table_setter = true;
        let voltage = 725000.try_into().unwrap();
        gpu.editor_points = Some(Ok(vec![CurvePoint {
            slot: 4,
            voltage_uv: voltage,
            clock_khz: 1350000,
            delta_khz: 0,
        }]));
        gpu.vf_points = vec![VfPoint {
            voltage_uv: voltage,
            clock_khz: 1350000,
        }];
        gpu
    }

    #[test]
    fn startup_finds_the_pci_target_at_its_current_index() {
        let mut gpu = ready_gpu();
        let selection = Selection {
            name: "quiet".into(),
            pci: "TARGET".into(),
            profile: NamedProfile::capture(&gpu).unwrap(),
        };
        gpu.index = 1;
        let cards = vec![
            Gpu {
                pci: "other".into(),
                index: 0,
                ..gpu.clone()
            },
            gpu,
        ];
        assert_eq!(
            wait_for_gpus(
                std::slice::from_ref(&selection),
                &mut || Ok(cards.clone()),
                Duration::ZERO
            ),
            vec![Ok(1)]
        );
        let missing = wait_for_gpus(
            &[selection],
            &mut || Ok(cards[..1].to_vec()),
            Duration::ZERO,
        );
        assert!(
            missing[0]
                .as_ref()
                .unwrap_err()
                .contains("GPU selected for the startup profile is missing")
        );
    }

    #[test]
    fn startup_waits_until_the_curve_and_lock_are_available() {
        let gpu = ready_gpu();
        let selection = Selection {
            name: "quiet".into(),
            pci: gpu.pci.clone(),
            profile: NamedProfile::capture(&gpu).unwrap(),
        };
        let mut samples = [
            Err("Driver initializing".into()),
            Ok(vec![Gpu {
                vf_writable: false,
                ..gpu.clone()
            }]),
            Ok(vec![gpu]),
        ]
        .into_iter();
        assert_eq!(
            wait_for_gpus(
                &[selection],
                &mut || samples.next().unwrap(),
                Duration::from_secs(5)
            ),
            vec![Ok(3)]
        );
    }

    #[test]
    fn startup_config_parses_v2_multi_gpu_and_legacy_single_gpu() {
        let gpu = ready_gpu();
        let a = Selection {
            name: "quiet".into(),
            pci: "0000:01:00.0".into(),
            profile: NamedProfile::capture(&gpu).unwrap(),
        };
        let b = Selection {
            name: "eco".into(),
            pci: "0000:02:00.0".into(),
            profile: NamedProfile::capture(&gpu).unwrap(),
        };
        // Legacy single Selection JSON remains supported.
        let legacy = serde_json::to_vec(&a).unwrap();
        assert_eq!(parse_startup(legacy.as_slice()).unwrap(), vec![a.clone()]);

        // Multi-GPU v2 JSON round-trips cleanly.
        let multi = serialize_startup(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(parse_startup(multi.as_slice()).unwrap(), vec![a.clone(), b]);

        // Duplicate PCI entries (case-insensitive) are rejected.
        let dup = serialize_startup(&[
            a.clone(),
            Selection {
                pci: "0000:01:00.0".to_uppercase(),
                ..a
            },
        ])
        .unwrap();
        assert!(parse_startup(dup.as_slice()).is_err());
    }
}
