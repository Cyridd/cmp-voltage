// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    CurveEdit, CurveRequest, NamedProfile, Target, VfLock,
    curve::{self, Snapshot},
    nvml::{CORE, MEM},
    platform::writer_lock,
    tuning::{Clock, Control, Controls, Hardware, range, verify},
    voltage::{Nvapi, Rail},
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NamedRequest {
    pub index: u32,
    pub pci: String,
    pub profile: NamedProfile,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrialRequest {
    pub curve: CurveRequest,
    pub vf_lock: Option<VfLock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TrialOutcome {
    Kept,
    Restored,
}

pub const MIN_TRIAL_SECS: u64 = 5;
pub const DEFAULT_TRIAL_SECS: u64 = 30;
pub const MAX_TRIAL_SECS: u64 = 120;
const OFFSETS_ONLY: [u32; 4] = [0; 4];

fn trial_duration(seconds: Option<u64>) -> Result<Duration, String> {
    let secs = seconds.unwrap_or(DEFAULT_TRIAL_SECS);
    if !(MIN_TRIAL_SECS..=MAX_TRIAL_SECS).contains(&secs) {
        return Err(format!(
            "Trial duration must be between {MIN_TRIAL_SECS} and {MAX_TRIAL_SECS} seconds"
        ));
    }
    Ok(Duration::from_secs(secs))
}

fn validate_lock(api: &Nvapi, rail: Rail, mode: VfLock) -> Result<i32, String> {
    if !api.vf_writable() {
        return Err("Graphics V/F lock setter unavailable".into());
    }
    if let VfLock::Manual(voltage) = mode
        && !api.vf_points(rail)?.iter().any(|p| p.voltage_uv == voltage)
    {
        return Err("The selected V/F lock voltage is unavailable on this GPU".into());
    }
    i32::try_from(mode.uv()).map_err(|_| "V/F lock voltage out of range".into())
}

type Edit = (Control, i32, i32);

fn set_control(hw: &impl Controls, control: Control, value: i32) -> Result<(), String> {
    if hw.get(control).is_ok_and(|current| current == value) {
        return Ok(());
    }
    hw.set(control, value)?;
    verify(hw, control, value)
}

fn plan_control(hw: &impl Controls, control: Control, wanted: i32) -> Result<Edit, String> {
    Ok((control, hw.get(control)?, wanted))
}

fn rollback(
    hw: &impl Controls,
    controls: &[Edit],
    curve: impl FnOnce() -> Result<(), String>,
    lock_before: i32,
) -> Result<(), String> {
    let mut failures = Vec::new();
    for &(control, old, _) in controls.iter().rev() {
        if let Err(e) = set_control(hw, control, old) {
            failures.push(format!("{}: {e}", control.name()));
        }
    }
    if let Err(e) = curve() {
        failures.push(format!("curve offsets: {e}"));
    }
    if let Err(e) = set_control(hw, Control::Vf, lock_before) {
        failures.push(format!("graphics V/F lock: {e}"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("Failed to restore {}", failures.join(", ")))
    }
}

fn finish<T>(
    result: Result<T, String>,
    keep: bool,
    restore: impl FnOnce() -> Result<(), String>,
) -> Result<T, String> {
    if result.is_ok() && keep {
        return result;
    }
    match (result, restore()) {
        (result, Ok(())) => result,
        (Ok(_), Err(err)) => Err(err),
        (Err(cause), Err(err)) => Err(format!("{cause}\n{err}")),
    }
}

fn named_edits(before: &Snapshot, profile: &NamedProfile) -> Result<Vec<CurveEdit>, String> {
    if before.points.len() != profile.curve.len() {
        return Err("The named profile has a different voltage grid".into());
    }
    let mut edits = Vec::new();
    for (&point, saved) in before.points.iter().zip(&profile.curve) {
        if (point.slot, point.voltage_uv) != (saved.0, saved.1) {
            return Err("The named profile has a different voltage grid".into());
        }
        if point.delta_khz != saved.2 {
            let target_khz = u32::try_from(
                i64::from(point.clock_khz) - i64::from(point.delta_khz) + i64::from(saved.2),
            )
            .map_err(|_| "Invalid named profile curve offset")?;
            edits.push(CurveEdit {
                before: point,
                target_khz,
            });
        }
    }
    Ok(edits)
}

fn write_table(
    api: &Nvapi,
    rail: Rail,
    desired: &Snapshot,
    mask: [u32; 4],
    clocks: [u32; 4],
) -> Result<(), String> {
    api.send_table(rail, &desired.table, mask)?;
    curve::verify(&api.curve_snapshot(rail)?, desired, clocks)
}

pub fn apply_named_profile(target: Target<'_>, profile: &NamedProfile) -> Result<String, String> {
    apply_named_profile_if(target, profile, || Ok(true))
}

/// Recheck the source of a scheduled write while holding the GPU writer lock.
pub fn apply_named_profile_if(
    target: Target<'_>,
    profile: &NamedProfile,
    still_selected: impl FnOnce() -> Result<bool, String>,
) -> Result<String, String> {
    profile.validate()?;
    let _writer = writer_lock()?;
    if !still_selected()? {
        return Ok(String::new());
    }
    curve::with_card(target, |api, rail, n, d| {
        if api.set_table.is_none() {
            return Err("V2 boost table setter unavailable".into());
        }
        let hw = Hardware {
            n,
            d,
            vf: Ok((api, rail)),
        };
        let power = i32::try_from(profile.power_mw).map_err(|_| "Invalid power limit")?;
        let core = n.offset_spec(d.h, CORE)?;
        let memory = n.offset_spec(d.h, MEM)?;
        range("power limit (mW)", power, Some(n.power_bounds(d.h)?))?;
        range(
            "core offset",
            profile.core_offset_mhz,
            Some([core.min, core.max]),
        )?;
        range(
            "memory offset",
            profile.memory_offset_mhz,
            Some([memory.min, memory.max]),
        )?;
        let controls = [
            plan_control(&hw, Control::Power, power)?,
            plan_control(&hw, Control::Offset(MEM, memory), profile.memory_offset_mhz)?,
            plan_control(&hw, Control::Offset(CORE, core), profile.core_offset_mhz)?,
        ];
        let lock_before = hw.get(Control::Vf)?;
        let lock_wanted = validate_lock(api, rail, profile.vf_lock)?;
        let clock_lock = if profile.clock_min_mhz.is_some() || profile.clock_max_mhz.is_some() {
            let bounds = crate::nvml::optional(n.clock_bounds(d.h))?
                .flatten()
                .ok_or("Graphics clock range unavailable")?;
            let lo = profile.clock_min_mhz.unwrap_or(bounds[0]);
            let hi = profile.clock_max_mhz.unwrap_or(bounds[1]);
            range("minimum clock", lo, Some(bounds))?;
            range("maximum clock", hi, Some(bounds))?;
            if lo > hi {
                return Err("Minimum clock exceeds maximum clock".into());
            }
            Clock::Lock(
                lo.try_into().map_err(|_| "Invalid lower clock")?,
                hi.try_into().map_err(|_| "Invalid upper clock")?,
            )
        } else {
            Clock::Keep
        };
        let before = api.curve_snapshot(rail)?;
        let bounds = [core.min, core.max];
        let edits = named_edits(&before, profile)?;
        if !edits.is_empty() {
            curve::prepare(&before, &edits, bounds)?;
        }
        let result = (|| {
            for &(control, _, wanted) in &controls {
                set_control(&hw, control, wanted)?;
            }
            // Global offsets can change effective frequencies. Build the table
            // against fresh readback and keep the saved per-point deltas.
            let current = api.curve_snapshot(rail)?;
            let edits = named_edits(&current, profile)?;
            let desired = if edits.is_empty() {
                current
            } else {
                let (desired, mask) = curve::prepare(&current, &edits, bounds)?;
                write_table(api, rail, &desired, mask, OFFSETS_ONLY)?;
                desired
            };
            set_control(&hw, Control::Vf, lock_wanted)?;
            for &(control, _, wanted) in &controls {
                verify(&hw, control, wanted)?;
            }
            curve::verify(&api.curve_snapshot(rail)?, &desired, OFFSETS_ONLY)?;
            hw.clock(clock_lock)?;
            Ok(format!(
                "GPU {}: profile applied and verified ({} curve offsets written).",
                d.index,
                edits.len()
            ))
        })();
        finish(result, true, || {
            rollback(
                &hw,
                &controls,
                || curve::restore_snapshot(api, rail, &before),
                lock_before,
            )
        })
    })
}

/// The caller remains in the elevated process and supplies Keep before the
/// deadline. The writer lock covers the snapshot, trial and any rollback.
pub fn trial_curve(
    request: TrialRequest,
    wait_for_keep: impl FnOnce(Instant) -> bool,
) -> Result<TrialOutcome, String> {
    let duration = trial_duration(request.duration_secs)?;
    let r = request.curve;
    let _writer = writer_lock()?;
    curve::with_card(
        Target {
            index: Some(r.index),
            pci: Some(&r.pci),
        },
        |api, rail, n, d| {
            if api.set_table.is_none() {
                return Err("V2 boost table setter unavailable".into());
            }
            let hw = Hardware {
                n,
                d,
                vf: Ok((api, rail)),
            };
            let offset = n.offset_spec(d.h, CORE)?;
            let core = Control::Offset(CORE, offset);
            let current = hw.get(core)?;
            if let Some(expected) = r.expected_core_offset_mhz
                && current != expected
            {
                return Err(format!(
                    "Core offset changed from {expected:+} to {current:+} MHz. Review the draft before testing."
                ));
            }
            let mut controls = vec![(core, current, current)];
            if let Some(spec) = crate::nvml::optional(n.offset_spec(d.h, MEM))? {
                let control = Control::Offset(MEM, spec);
                let current = hw.get(control)?;
                controls.push((control, current, current));
            }
            let lock_before = hw.get(Control::Vf)?;
            if !api.vf_writable() {
                return Err("Graphics V/F lock setter unavailable".into());
            }
            let lock_wanted = request
                .vf_lock
                .map(|mode| validate_lock(api, rail, mode))
                .transpose()?
                .unwrap_or(lock_before);
            let before = api.curve_snapshot(rail)?;
            let (desired, mask) = curve::prepare(&before, &r.edits, [offset.min, offset.max])?;
            let applied = write_table(api, rail, &desired, mask, mask)
                .and_then(|()| set_control(&hw, Control::Vf, lock_wanted))
                .and_then(|()| {
                    for &(control, old, _) in &controls {
                        verify(&hw, control, old)?;
                    }
                    curve::verify(&api.curve_snapshot(rail)?, &desired, OFFSETS_ONLY)
                });
            let restore = || {
                rollback(
                    &hw,
                    &controls,
                    || curve::restore_snapshot(api, rail, &before),
                    lock_before,
                )
            };
            complete_trial(applied, duration, wait_for_keep, restore)
        },
    )
}

fn complete_trial(
    applied: Result<(), String>,
    duration: Duration,
    wait_for_keep: impl FnOnce(Instant) -> bool,
    restore: impl FnOnce() -> Result<(), String>,
) -> Result<TrialOutcome, String> {
    let result = applied.map(|()| {
        let deadline = Instant::now() + duration;
        if wait_for_keep(deadline) && Instant::now() < deadline {
            TrialOutcome::Kept
        } else {
            TrialOutcome::Restored
        }
    });
    let keep = matches!(result, Ok(TrialOutcome::Kept));
    finish(result, keep, restore)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn keep_before_deadline_preserves_changes_and_timeout_restores() {
        let restores = Cell::new(0);
        let restore = || {
            restores.set(restores.get() + 1);
            Ok(())
        };
        assert_eq!(
            complete_trial(Ok(()), Duration::from_secs(1), |_| true, restore),
            Ok(TrialOutcome::Kept)
        );
        assert_eq!(
            complete_trial(Ok(()), Duration::ZERO, |_| true, restore),
            Ok(TrialOutcome::Restored)
        );
        assert_eq!(
            complete_trial(Ok(()), Duration::from_secs(1), |_| false, restore),
            Ok(TrialOutcome::Restored)
        );
        assert_eq!(restores.get(), 2);
    }

    #[test]
    fn a_partial_apply_restores_before_returning_both_errors() {
        let result = complete_trial(
            Err("lock write failed".into()),
            Duration::from_secs(1),
            |_| panic!("Cannot offer Keep after a failed write"),
            || Err("curve rollback failed".into()),
        );
        assert_eq!(
            result,
            Err("lock write failed\ncurve rollback failed".to_owned())
        );
    }

    #[test]
    fn trial_duration_defaults_to_thirty_and_validates_bounds() {
        assert_eq!(trial_duration(None), Ok(Duration::from_secs(30)));
        assert_eq!(trial_duration(Some(15)), Ok(Duration::from_secs(15)));
        assert_eq!(trial_duration(Some(60)), Ok(Duration::from_secs(60)));
        assert!(trial_duration(Some(0)).is_err());
        assert!(trial_duration(Some(4)).is_err());
        assert!(trial_duration(Some(121)).is_err());
    }
}
