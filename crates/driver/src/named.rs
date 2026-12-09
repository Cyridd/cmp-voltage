// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Gpu, Monitor, Target, VfLock};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
};

/// Offsets are persisted on the exact editable voltage grid, independent of boost drift.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NamedProfile {
    version: u32,
    pub(crate) power_mw: u32,
    pub(crate) core_offset_mhz: i32,
    pub(crate) memory_offset_mhz: i32,
    pub(crate) vf_lock: VfLock,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) clock_min_mhz: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) clock_max_mhz: Option<i32>,
    pub(crate) curve: Vec<SavedOffset>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct SavedOffset(pub u8, pub NonZeroU32, pub i32);

impl NamedProfile {
    pub fn capture(gpu: &Gpu) -> Result<Self, String> {
        Self::capture_with_clocks(gpu, None, None)
    }

    pub fn capture_with_clocks(
        gpu: &Gpu,
        clock_min_mhz: Option<i32>,
        clock_max_mhz: Option<i32>,
    ) -> Result<Self, String> {
        if clock_min_mhz.is_some() || clock_max_mhz.is_some() {
            let [lo, hi] = gpu
                .clock_range
                .ok_or("Graphics clock range unavailable on this GPU")?;
            let min = clock_min_mhz.unwrap_or(lo);
            let max = clock_max_mhz.unwrap_or(hi);
            if !(lo..=hi).contains(&min) || !(lo..=hi).contains(&max) {
                return Err(format!("Clock bounds must be between {lo} and {hi} MHz"));
            }
            if min > max {
                return Err("Minimum clock exceeds maximum clock".into());
            }
        }
        let version = if clock_min_mhz.is_some() || clock_max_mhz.is_some() {
            2
        } else {
            1
        };
        let profile = Self {
            version,
            power_mw: gpu.limit_mw.ok_or("Power limit unavailable")?,
            core_offset_mhz: gpu
                .core_offset
                .as_ref()
                .ok_or("Core offset unavailable")?
                .current,
            memory_offset_mhz: gpu
                .mem_offset
                .as_ref()
                .ok_or("Memory offset unavailable")?
                .current,
            vf_lock: gpu.vf_lock.ok_or("Graphics V/F lock unavailable")?,
            clock_min_mhz,
            clock_max_mhz,
            curve: editable(gpu)?
                .iter()
                .map(|p| SavedOffset(p.slot, p.voltage_uv, p.delta_khz))
                .collect(),
        };
        profile.validate()?;
        Ok(profile)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if !matches!(self.version, 1 | 2) {
            return Err(format!(
                "Unsupported named profile version {}",
                self.version
            ));
        }
        if self.version == 1 && (self.clock_min_mhz.is_some() || self.clock_max_mhz.is_some()) {
            return Err("Clock bounds require named profile version 2".into());
        }
        if self.clock_min_mhz.is_some_and(|v| v <= 0) || self.clock_max_mhz.is_some_and(|v| v <= 0)
        {
            return Err("Clock bounds in named profile must be positive".into());
        }
        if let (Some(lo), Some(hi)) = (self.clock_min_mhz, self.clock_max_mhz)
            && lo > hi
        {
            return Err("Minimum clock exceeds maximum clock in named profile".into());
        }
        if self.power_mw == 0
            || self.curve.is_empty()
            || self.curve.len() > 128
            || self.curve.iter().any(|p| p.0 >= 128)
            || !self
                .curve
                .windows(2)
                .all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1)
        {
            return Err("Invalid power limit or voltage grid in named profile".into());
        }
        Ok(())
    }

    pub fn preview(&self, gpu: &Gpu) -> Result<String, String> {
        self.validate()?;
        if !gpu.table_setter || !gpu.vf_writable {
            return Err("This GPU cannot write both the curve and the graphics V/F lock".into());
        }
        let current = Self::capture(gpu)?;
        let [_, core, memory, ..] = gpu.ranges();
        let power_mw = i32::try_from(self.power_mw).map_err(|_| "Invalid power limit")?;
        for (label, value, bounds) in [
            ("Power limit (mW)", power_mw, gpu.power_range_mw),
            ("Core offset (MHz)", self.core_offset_mhz, core),
            ("Memory offset (MHz)", self.memory_offset_mhz, memory),
        ] {
            if !bounds.is_some_and(|[lo, hi]| (lo..=hi).contains(&value)) {
                return Err(format!("{label} is outside the supported range"));
            }
        }
        if let VfLock::Manual(voltage) = self.vf_lock
            && !gpu.vf_points.iter().any(|p| p.voltage_uv == voltage)
        {
            return Err("The profile's V/F lock voltage is unavailable on this GPU".into());
        }
        let points = self.changed_points(&current.curve)?;
        let mut changes = Vec::new();
        if current.power_mw != self.power_mw {
            changes.push(format!(
                "Power limit {} → {} W",
                f64::from(current.power_mw) / 1000.0,
                f64::from(self.power_mw) / 1000.0
            ));
        }
        if current.core_offset_mhz != self.core_offset_mhz {
            changes.push(format!(
                "Core offset {:+} → {:+} MHz",
                current.core_offset_mhz, self.core_offset_mhz
            ));
        }
        if current.memory_offset_mhz != self.memory_offset_mhz {
            changes.push(format!(
                "Memory offset {:+} → {:+} MHz",
                current.memory_offset_mhz, self.memory_offset_mhz
            ));
        }
        if current.vf_lock != self.vf_lock {
            changes.push(format!(
                "Graphics V/F lock {} → {}",
                current.vf_lock, self.vf_lock
            ));
        }
        if self.clock_min_mhz.is_some() || self.clock_max_mhz.is_some() {
            let [lo, hi] = gpu
                .clock_range
                .ok_or("Graphics clock range unavailable on this GPU")?;
            let min = self.clock_min_mhz.unwrap_or(lo);
            let max = self.clock_max_mhz.unwrap_or(hi);
            if !(lo..=hi).contains(&min) || !(lo..=hi).contains(&max) {
                return Err(format!(
                    "Clock bounds ({min}–{max} MHz) are outside the supported range ({lo}–{hi} MHz)"
                ));
            }
            if min > max {
                return Err("Minimum clock exceeds maximum clock".into());
            }
            changes.push(format!("Clock lock {min}–{max} MHz"));
        }
        changes.push(format!(
            "Curve offsets change at {points} of {} points",
            self.curve.len()
        ));
        Ok(changes.join(
            "
",
        ))
    }

    fn changed_points(&self, current: &[SavedOffset]) -> Result<usize, String> {
        if self.curve.len() != current.len()
            || self
                .curve
                .iter()
                .zip(current)
                .any(|(a, b)| (a.0, a.1) != (b.0, b.1))
        {
            return Err("The named profile has a different voltage grid".into());
        }
        Ok(self
            .curve
            .iter()
            .zip(current)
            .filter(|(a, b)| a.2 != b.2)
            .count())
    }
}

fn editable(gpu: &Gpu) -> Result<&[crate::CurvePoint], String> {
    gpu.editor_points
        .as_ref()
        .ok_or("Graphics curve unavailable")?
        .as_deref()
        .map_err(Clone::clone)
}

pub fn profile_gpu(target: Target<'_>) -> Result<Gpu, String> {
    let index = target
        .index
        .ok_or("Select a GPU with -i for a named profile")?;
    let gpu = Monitor::default()
        .sample()?
        .into_iter()
        .find(|g| g.index == index)
        .ok_or("No selected CMP HX GPU")?;
    if target
        .pci
        .is_some_and(|p| !p.eq_ignore_ascii_case(&gpu.pci))
    {
        return Err("Selected GPU address changed".into());
    }
    Ok(gpu)
}

pub fn named_profile_dir() -> Result<PathBuf, String> {
    use std::env::var_os;
    #[cfg(target_os = "linux")]
    let base = var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| var_os("HOME").map(PathBuf::from).map(|p| p.join(".config")));
    #[cfg(windows)]
    let base = var_os("LOCALAPPDATA").map(PathBuf::from);
    Ok(base
        .filter(|p| p.is_absolute())
        .ok_or("Cannot locate the user profile directory")?
        .join("cmp-voltage")
        .join("profiles"))
}

fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && !matches!(name, "con" | "prn" | "aux" | "nul")
        && !(name.len() == 4
            && (&name[..3] == "com" || &name[..3] == "lpt")
            && bytes[3].is_ascii_digit())
}

fn profile_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err("Use 1–64 lowercase letters, digits, hyphens or underscores. Start with a letter or digit and avoid reserved device names.".into());
    }
    Ok(dir.join(format!("{name}.json")))
}

pub fn named_profiles(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Cannot list named profiles: {e}")),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().map_err(|e| e.to_string())?.is_file()
            && let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
            && valid_name(name)
        {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

pub fn load_named_profile(dir: &Path, name: &str) -> Result<NamedProfile, String> {
    let file = File::open(profile_path(dir, name)?)
        .map_err(|e| format!("Cannot open named profile {name}: {e}"))?;
    let profile: NamedProfile = serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|e| format!("Invalid named profile {name}: {e}"))?;
    profile.validate()?;
    Ok(profile)
}

pub fn named_profile_exists(dir: &Path, name: &str) -> Result<bool, String> {
    let path = profile_path(dir, name)?;
    match fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Cannot inspect named profile {name}: {e}")),
    }
}

pub fn delete_named_profile(dir: &Path, name: &str) -> Result<(), String> {
    fs::remove_file(profile_path(dir, name)?)
        .map_err(|e| format!("Cannot delete named profile {name}: {e}"))
}

pub fn rename_named_profile(dir: &Path, old_name: &str, new_name: &str) -> Result<(), String> {
    let old_path = profile_path(dir, old_name)?;
    let new_path = profile_path(dir, new_name)?;
    if old_name == new_name {
        return Err("New profile name must differ from the current name".into());
    }
    if !old_path.exists() {
        return Err(format!("Named profile {old_name} does not exist"));
    }
    match fs::hard_link(&old_path, &new_path) {
        Ok(()) => fs::remove_file(&old_path).map_err(|e| {
            let _ = fs::remove_file(&new_path);
            format!("Cannot finish renaming profile {old_name} to {new_name}: {e}")
        }),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            Err(format!("Named profile {new_name} already exists"))
        }
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            if new_path.exists() {
                return Err(format!("Named profile {new_name} already exists"));
            }
            fs::rename(&old_path, &new_path)
                .map_err(|e| format!("Cannot rename named profile {old_name} to {new_name}: {e}"))
        }
        Err(e) => Err(format!(
            "Cannot rename named profile {old_name} to {new_name}: {e}"
        )),
    }
}

pub fn save_named_profile(dir: &Path, name: &str, profile: &NamedProfile) -> Result<(), String> {
    save_named_profile_inner(dir, name, profile, false)
}

pub fn save_named_profile_overwrite(
    dir: &Path,
    name: &str,
    profile: &NamedProfile,
) -> Result<(), String> {
    save_named_profile_inner(dir, name, profile, true)
}

fn save_named_profile_inner(
    dir: &Path,
    name: &str,
    profile: &NamedProfile,
    overwrite: bool,
) -> Result<(), String> {
    let path = profile_path(dir, name)?;
    profile.validate()?;
    let mut contents = serde_json::to_vec_pretty(profile).map_err(|e| e.to_string())?;
    contents.push(b'\n');
    fs::create_dir_all(dir).map_err(|e| format!("Cannot create profile directory: {e}"))?;
    if !overwrite {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("Cannot create named profile {name}: {e}"))?;
        let result = file.write_all(&contents).and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = result {
            let cleanup = fs::remove_file(&path);
            return Err(match cleanup {
                Ok(()) => format!("Cannot save named profile {name}: {e}"),
                Err(cleanup) => format!(
                    "Cannot save named profile {name}: {e}; cannot remove incomplete file: {cleanup}"
                ),
            });
        }
        return Ok(());
    }
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("Cannot prepare named profile {name}: {e}"))?;
    let result = file.write_all(&contents).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&tmp, &path));
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Cannot save named profile {name}: {e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CurvePoint, VfPoint};

    #[test]
    fn snapshot_preview_counts_deltas_and_preserves_fractional_watts() {
        let mut gpu: Gpu = serde_json::from_value(serde_json::json!({
            "index": 0, "pci": "fixture", "voltage_source": "fixture",
            "limit_mw": 147200, "power_range_mw": [110000, 220000],
            "core_offset": {"current": 15, "minimum": -300, "maximum": 300},
            "mem_offset": {"current": 0, "minimum": -500, "maximum": 500},
            "vf_lock": "auto", "vf_writable": true
        }))
        .unwrap();
        gpu.table_setter = true;
        let voltage = NonZeroU32::new(725000).unwrap();
        gpu.vf_points = vec![VfPoint {
            voltage_uv: voltage,
            clock_khz: 1350000,
        }];
        gpu.editor_points = Some(Ok(vec![CurvePoint {
            slot: 4,
            voltage_uv: voltage,
            clock_khz: 1350000,
            delta_khz: -15000,
        }]));
        let saved = NamedProfile::capture(&gpu).unwrap();
        assert_eq!(saved.power_mw, 147200);
        assert_eq!(
            serde_json::from_str::<NamedProfile>(&serde_json::to_string(&saved).unwrap()).unwrap(),
            saved
        );
        gpu.editor_points.as_mut().unwrap().as_mut().unwrap()[0].clock_khz -= 30000;
        assert_eq!(
            saved.preview(&gpu).unwrap(),
            "Curve offsets change at 0 of 1 points"
        );

        gpu.limit_mw = Some(151750);
        gpu.vf_lock = Some(VfLock::Manual(voltage));
        gpu.editor_points.as_mut().unwrap().as_mut().unwrap()[0].delta_khz = 0;
        let preview = saved.preview(&gpu).unwrap();
        assert!(preview.contains("151.75 → 147.2 W"));
        assert!(preview.contains("725 mV → Auto"));
        assert!(preview.contains("Curve offsets change at 1 of 1 points"));
        gpu.editor_points.as_mut().unwrap().as_mut().unwrap()[0].slot += 1;
        assert!(
            saved
                .preview(&gpu)
                .unwrap_err()
                .contains("different voltage grid")
        );
    }

    #[test]
    fn profile_names_are_portable_and_cannot_escape_the_directory() {
        for name in ["quiet-gaming", "a", "1_plus"] {
            assert!(profile_path(Path::new("profiles"), name).is_ok());
        }
        for name in [
            "",
            "../quiet",
            "quiet.json",
            "Windows",
            ".hidden",
            "nul",
            "com1",
            "lpt9",
            "a/b",
            "a\\b",
            "é",
        ] {
            assert!(profile_path(Path::new("profiles"), name).is_err());
        }
    }

    #[test]
    fn v2_profile_supports_clock_bounds_and_keeps_v1_compatible() {
        let mut gpu: Gpu = serde_json::from_value(serde_json::json!({
            "index": 0, "pci": "fixture", "voltage_source": "fixture",
            "limit_mw": 150000, "power_range_mw": [110000, 220000],
            "clock_range": [300, 2100],
            "core_offset": {"current": 0, "minimum": -300, "maximum": 300},
            "mem_offset": {"current": 0, "minimum": -500, "maximum": 500},
            "vf_lock": "auto", "vf_writable": true
        }))
        .unwrap();
        gpu.table_setter = true;
        let voltage = NonZeroU32::new(725000).unwrap();
        gpu.vf_points = vec![VfPoint {
            voltage_uv: voltage,
            clock_khz: 1350000,
        }];
        gpu.editor_points = Some(Ok(vec![CurvePoint {
            slot: 4,
            voltage_uv: voltage,
            clock_khz: 1350000,
            delta_khz: 0,
        }]));
        let v2 = NamedProfile::capture_with_clocks(&gpu, None, Some(1500)).unwrap();
        assert_eq!(v2.version, 2);
        assert!(
            v2.preview(&gpu)
                .unwrap()
                .contains("Clock lock 300–1500 MHz")
        );
        assert!(NamedProfile::capture_with_clocks(&gpu, Some(1600), Some(1500)).is_err());
        assert!(NamedProfile::capture_with_clocks(&gpu, Some(2200), None).is_err());

        // Legacy v1 JSON without clock fields remains valid.
        let v1: NamedProfile = serde_json::from_value(serde_json::json!({
            "version": 1,
            "power_mw": 150000,
            "core_offset_mhz": 0,
            "memory_offset_mhz": 0,
            "vf_lock": "auto",
            "curve": [[4, 725000, 0]]
        }))
        .unwrap();
        assert!(v1.validate().is_ok());
        assert!(v1.preview(&gpu).is_ok());
    }

    #[test]
    fn overwrite_and_rename_preserve_profiles_safely() {
        let dir =
            std::env::temp_dir().join(format!("cmp-voltage-named-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let voltage = NonZeroU32::new(725000).unwrap();
        let mut p1 = NamedProfile {
            version: 1,
            power_mw: 150000,
            core_offset_mhz: 0,
            memory_offset_mhz: 0,
            vf_lock: VfLock::Auto,
            clock_min_mhz: None,
            clock_max_mhz: None,
            curve: vec![SavedOffset(4, voltage, 0)],
        };
        save_named_profile(&dir, "quiet", &p1).unwrap();
        assert!(named_profile_exists(&dir, "quiet").unwrap());
        assert!(save_named_profile(&dir, "quiet", &p1).is_err());
        p1.power_mw = 135000;
        save_named_profile_overwrite(&dir, "quiet", &p1).unwrap();
        assert_eq!(load_named_profile(&dir, "quiet").unwrap().power_mw, 135000);
        rename_named_profile(&dir, "quiet", "silent").unwrap();
        assert!(!named_profile_exists(&dir, "quiet").unwrap());
        assert_eq!(load_named_profile(&dir, "silent").unwrap().power_mw, 135000);
        assert!(rename_named_profile(&dir, "silent", "silent").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
