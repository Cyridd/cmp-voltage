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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub name: String,
    pub pci: String,
    pub profile: NamedProfile,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    #[cfg(windows)]
    account: String,
    selection: Option<Selection>,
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

    pub fn load(&self) -> Result<Option<Selection>, String> {
        let file = match File::open(self.directory.join(SNAPSHOT)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Cannot read startup profile: {e}")),
        };
        serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(|e| format!("Invalid startup profile: {e}"))
    }

    pub fn change(&self, selection: Option<Selection>) -> Change {
        Change {
            #[cfg(windows)]
            account: self.account.clone(),
            selection,
        }
    }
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
        match change.selection {
            Some(selection) => {
                let cards = Monitor::default().sample()?;
                let gpu = matching_gpu(&cards, &selection.pci)?;
                selection.profile.preview(gpu)?;
                let data = serde_json::to_vec_pretty(&selection).map_err(|e| e.to_string())?;
                platform::prepare_directory(&startup)?;
                let executable = startup.directory.join(platform::EXECUTABLE);
                let mut running = File::open(platform::running_executable()?)
                    .map_err(|e| format!("Cannot read the running CMP Voltage executable: {e}"))?;
                replace_file(&executable, &mut running, 0o755)?;
                platform::enable(&startup, &executable)?;
                // Publish the new profile only after the OS accepted the startup registration.
                replace_file(&snapshot, &mut data.as_slice(), 0o644)?;
                Ok(format!("{} will apply {WHEN}.", selection.name))
            }
            None => {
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
    let Some(selection) = startup.load()? else {
        return Ok(String::new());
    };
    let mut monitor = Monitor::default();
    let mut sample = || monitor.sample();
    let index = wait_for_gpu(&selection, &mut sample, Duration::from_secs(45))?;
    // Hold no configuration lock while waiting for the NVIDIA driver. Recheck
    // the installed snapshot before writing so a disable or replacement wins.
    apply_named_profile_if(
        Target {
            index: Some(index),
            pci: Some(&selection.pci),
        },
        &selection.profile,
        || {
            Ok(startup.load()?.is_some_and(|latest| {
                latest.name == selection.name
                    && latest.pci == selection.pci
                    && latest.profile == selection.profile
            }))
        },
    )
}

fn matching_gpu<'a>(cards: &'a [Gpu], pci: &str) -> Result<&'a Gpu, String> {
    cards
        .iter()
        .find(|g| g.pci.eq_ignore_ascii_case(pci))
        .ok_or_else(|| "The GPU selected for the startup profile is missing".into())
}

fn wait_for_gpu(
    selection: &Selection,
    sample: &mut impl FnMut() -> Result<Vec<Gpu>, String>,
    timeout: Duration,
) -> Result<u32, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let result = sample().and_then(|cards| {
            let gpu = matching_gpu(&cards, &selection.pci)?;
            selection.profile.preview(gpu)?;
            Ok(gpu.index)
        });
        if result.is_ok() || Instant::now() >= deadline {
            return result
                .map_err(|e| format!("Cannot apply startup profile {}: {e}", selection.name));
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
            wait_for_gpu(&selection, &mut || Ok(cards.clone()), Duration::ZERO),
            Ok(1)
        );
        assert!(
            wait_for_gpu(&selection, &mut || Ok(cards[..1].to_vec()), Duration::ZERO)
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
            wait_for_gpu(
                &selection,
                &mut || samples.next().unwrap(),
                Duration::from_secs(5)
            ),
            Ok(3)
        );
    }
}
