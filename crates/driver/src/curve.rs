// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    Target, VfLock,
    nvml::{CORE, Device, Nvml},
    platform::writer_lock,
    voltage::{Nvapi, Rail, vf_status},
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

// ColorControl/NvAPIWrapper PrivateVFPCurveV3 and PrivateClockBoostTableV2.
// The 4-word mask addresses 128 slots. The ABI reserves space for 255.
#[repr(C)]
pub(crate) struct CurveV3 {
    version: u32,
    mask: [u32; 4],
    reserved: [u32; 21],
    rows: [[u32; 87]; 255],
}
#[repr(C)]
#[derive(Clone, PartialEq)]
pub(crate) struct BoostTable {
    version: u32,
    pub(crate) mask: [u32; 4],
    reserved: [u32; 12],
    rows: [[u32; 9]; 255],
}
const _: () = assert!(size_of::<CurveV3>() == 88844 && size_of::<BoostTable>() == 9248);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurvePoint {
    pub slot: u8,
    pub voltage_uv: NonZeroU32,
    pub clock_khz: u32,
    pub delta_khz: i32,
}
impl CurvePoint {
    pub fn at_frequency(self, target_khz: u32) -> Result<Self, String> {
        if target_khz == 0 {
            return Err("Frequency must be positive".into());
        }
        let delta = i64::from(self.delta_khz) + i64::from(target_khz) - i64::from(self.clock_khz);
        Ok(Self {
            clock_khz: target_khz,
            delta_khz: i32::try_from(delta).map_err(|_| "Curve delta overflow")?,
            ..self
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurveEdit {
    pub before: CurvePoint,
    pub target_khz: u32,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurveRequest {
    pub index: u32,
    pub pci: String,
    pub edits: Vec<CurveEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_core_offset_mhz: Option<i32>,
}

pub(crate) struct Snapshot {
    pub(crate) table: BoostTable,
    pub(crate) points: Vec<CurvePoint>,
}

impl Nvapi {
    pub(crate) fn curve_snapshot(&self, rail: Rail) -> Result<Snapshot, String> {
        let mask = self.vf_mask(rail)?;
        let mut curve = CurveV3 {
            version: 3 << 16 | size_of::<CurveV3>() as u32,
            mask,
            reserved: [0; 21],
            rows: [[0; 87]; 255],
        };
        let mut table = BoostTable {
            version: 2 << 16 | size_of::<BoostTable>() as u32,
            mask,
            reserved: [0; 12],
            rows: [[0; 9]; 255],
        };
        let get = self.curve_v3.ok_or("V3 graphics curve unavailable")?;
        vf_status("GetVFPCurve V3", get(rail.0, &mut curve))?;
        let get = self.get_table.ok_or("V2 boost table unavailable")?;
        vf_status("GetClockBoostTable V2", get(rail.0, &mut table))?;
        let mut points = Vec::new();
        for (i, row) in curve.rows[..128].iter().enumerate() {
            let bit = 1 << (i % 32);
            if mask[i / 32] & curve.mask[i / 32] & table.mask[i / 32] & bit == 0
                || row[0] != 0
                || table.rows[i][0] != 0
            {
                continue;
            }
            if let Some(voltage_uv) = NonZeroU32::new(row[2])
                && row[1] > 0
            {
                points.push(CurvePoint {
                    slot: i as u8,
                    voltage_uv,
                    clock_khz: row[1],
                    delta_khz: table.rows[i][5] as i32,
                });
            }
        }
        if points.is_empty() || !points.windows(2).all(|w| w[0].voltage_uv < w[1].voltage_uv) {
            return Err("No unambiguous graphics V/F curve in the boost table".into());
        }
        Ok(Snapshot { table, points })
    }
    pub(crate) fn editable_points(&self, rail: Rail) -> Result<Vec<CurvePoint>, String> {
        Ok(self.curve_snapshot(rail)?.points)
    }
    pub(crate) fn send_table(
        &self,
        rail: Rail,
        table: &BoostTable,
        mask: [u32; 4],
    ) -> Result<(), String> {
        let set = self.set_table.ok_or("V2 boost table setter unavailable")?;
        let mut payload = table.clone();
        payload.mask = mask;
        vf_status("SetClockBoostTable V2", set(rail.0, &mut payload))
    }
}

pub(crate) fn with_card<T>(
    target: Target<'_>,
    f: impl FnOnce(&Nvapi, Rail, &Nvml, &Device) -> Result<T, String>,
) -> Result<T, String> {
    let index = target
        .index
        .ok_or("Select a GPU with -i for the curve editor")?;
    let n = Nvml::open()?;
    let devices = n.enumerate()?;
    let d = devices
        .iter()
        .find(|d| d.index == index)
        .ok_or("No selected CMP HX GPU")?;
    if target.pci.is_some_and(|p| !p.eq_ignore_ascii_case(&d.pci)) {
        return Err("Selected GPU address changed".into());
    }
    let api = Nvapi::open()?;
    f(&api, api.bind(d, &devices)?, &n, d)
}

pub fn curve_points(target: Target<'_>) -> Result<Vec<CurvePoint>, String> {
    with_card(target, |api, rail, _, _| api.editable_points(rail))
}

pub(crate) fn prepare(
    before: &Snapshot,
    edits: &[CurveEdit],
    bounds_mhz: [i32; 2],
) -> Result<(Snapshot, [u32; 4]), String> {
    if edits.is_empty() || edits.len() > before.points.len() {
        return Err("Invalid number of curve edits".into());
    }
    let mut table = before.table.clone();
    let mut points = before.points.clone();
    let mut mask = [0; 4];
    for e in edits {
        let p = points
            .iter_mut()
            .find(|p| p.slot == e.before.slot)
            .ok_or("Unknown curve slot")?;
        let slot = usize::from(p.slot);
        let bit = 1 << (slot % 32);
        if mask[slot / 32] & bit != 0 {
            return Err("Duplicate curve edit".into());
        }
        if *p != e.before {
            return Err("The curve changed. Reload it before applying.".into());
        }
        *p = p.at_frequency(e.target_khz)?;
        if !(i64::from(bounds_mhz[0]) * 1000..=i64::from(bounds_mhz[1]) * 1000)
            .contains(&i64::from(p.delta_khz))
        {
            return Err(format!(
                "Requested delta at {} mV exceeds the graphics offset range",
                f64::from(p.voltage_uv.get()) / 1000.0
            ));
        }
        table.rows[slot][5] = p.delta_khz as u32;
        mask[slot / 32] |= bit;
    }
    Ok((Snapshot { table, points }, mask))
}

pub(crate) fn verify(
    actual: &Snapshot,
    expected: &Snapshot,
    clock_mask: [u32; 4],
) -> Result<(), String> {
    for (observed, wanted) in actual.points.iter().zip(&expected.points) {
        let slot = usize::from(wanted.slot);
        let check_clock = clock_mask[slot / 32] & (1 << (slot % 32)) != 0;
        if observed.slot != wanted.slot
            || observed.voltage_uv != wanted.voltage_uv
            || observed.delta_khz != wanted.delta_khz
            || (check_clock && observed.clock_khz != wanted.clock_khz)
        {
            return Err(format!(
                "Slot {} expected {} kHz (delta {}), read {} kHz (delta {})",
                wanted.slot,
                wanted.clock_khz,
                wanted.delta_khz,
                observed.clock_khz,
                observed.delta_khz
            ));
        }
    }
    if actual.points.len() != expected.points.len() || actual.table != expected.table {
        return Err("Boost table readback differs from the requested snapshot".into());
    }
    Ok(())
}

pub(crate) fn restore_snapshot(api: &Nvapi, rail: Rail, before: &Snapshot) -> Result<(), String> {
    let matches = || verify(&api.curve_snapshot(rail)?, before, [0; 4]);
    if matches().is_err() {
        api.send_table(rail, &before.table, before.table.mask)?;
        matches()?;
    }
    Ok(())
}

fn apply_snapshot(
    api: &Nvapi,
    rail: Rail,
    before: &Snapshot,
    desired: &Snapshot,
    mask: [u32; 4],
    clock_mask: [u32; 4],
    temporary: bool,
) -> Result<(), String> {
    let result = api
        .send_table(rail, &desired.table, mask)
        .and_then(|()| verify(&api.curve_snapshot(rail)?, desired, clock_mask));
    if result.is_err() || temporary {
        let observed = api.curve_snapshot(rail);
        if !observed
            .as_ref()
            .is_ok_and(|actual| verify(actual, before, clock_mask).is_ok())
        {
            // Restore the original payload including any collateral changes.
            api.send_table(rail, &before.table, before.table.mask)
                .and_then(|()| verify(&api.curve_snapshot(rail)?, before, clock_mask))
                .map_err(|e| {
                    format!(
                        "{}; failed to restore original curve: {e}",
                        result
                            .as_ref()
                            .err()
                            .map(String::as_str)
                            .unwrap_or("Test edit verified")
                    )
                })?;
        }
    }
    result
}

pub(crate) struct CurveReset {
    before: Snapshot,
    cleared: Snapshot,
    mask: [u32; 4],
}
impl CurveReset {
    pub(crate) fn read(api: &Nvapi, rail: Rail) -> Result<Option<Self>, String> {
        let before = api.curve_snapshot(rail)?;
        let edits: Vec<_> = before
            .points
            .iter()
            .filter(|p| p.delta_khz != 0)
            .map(|&p| {
                let target_khz = u32::try_from(i64::from(p.clock_khz) - i64::from(p.delta_khz))
                    .map_err(|_| "Invalid boost-table offset")?;
                Ok::<_, String>(CurveEdit {
                    before: p,
                    target_khz,
                })
            })
            .collect::<Result<_, _>>()?;
        if edits.is_empty() {
            return Ok(None);
        }
        let (cleared, mask) = prepare(&before, &edits, [0, 0])?;
        Ok(Some(Self {
            before,
            cleared,
            mask,
        }))
    }
    pub(crate) fn clear(&self, api: &Nvapi, rail: Rail) -> Result<(), String> {
        verify(&api.curve_snapshot(rail)?, &self.before, [u32::MAX; 4])?;
        apply_snapshot(
            api,
            rail,
            &self.before,
            &self.cleared,
            self.mask,
            [u32::MAX; 4],
            false,
        )
    }
    pub(crate) fn restore(&self, api: &Nvapi, rail: Rail) -> Result<(), String> {
        api.send_table(rail, &self.before.table, self.mask)?;
        verify(&api.curve_snapshot(rail)?, &self.before, [u32::MAX; 4])
    }
}

fn write_curve(
    target: Target<'_>,
    expected_core_offset_mhz: Option<i32>,
    edits: impl FnOnce(&Snapshot) -> Result<Vec<CurveEdit>, String>,
    temporary: bool,
) -> Result<String, String> {
    let _lock = writer_lock()?;
    with_card(target, |api, rail, n, d| {
        let before = api.curve_snapshot(rail)?;
        let edits = edits(&before)?;
        if edits.is_empty() {
            return Ok(format!("GPU {}: curve already matches.", d.index));
        }
        let spec = n.offset_spec(d.h, CORE)?;
        if let Some(expected) = expected_core_offset_mhz {
            let current = n.offset(d.h, CORE, spec)?.current;
            if current != expected {
                return Err(format!(
                    "Core offset changed from {expected:+} to {current:+} MHz. Review the draft before applying."
                ));
            }
        }
        let (desired, mask) = prepare(&before, &edits, [spec.min, spec.max])?;
        // The editor tracks drift in untouched rows. Legacy writes and the diagnostic
        // retain their full frequency check; every path verifies the entire boost table.
        let clock_mask = if expected_core_offset_mhz.is_some() {
            mask
        } else {
            [u32::MAX; 4]
        };
        apply_snapshot(api, rail, &before, &desired, mask, clock_mask, temporary)?;
        if temporary {
            let e = &edits[0];
            Ok(format!(
                "GPU {}: slot {}, {} mV: {} -> {} -> {} kHz. Verified the edited point, other rows and restoration.",
                d.index,
                e.before.slot,
                f64::from(e.before.voltage_uv.get()) / 1000.0,
                e.before.clock_khz,
                e.target_khz,
                e.before.clock_khz
            ))
        } else {
            Ok(format!(
                "GPU {}: applied and verified {} curve edits.",
                d.index,
                edits.len()
            ))
        }
    })
}

pub fn edit_curve(target: Target<'_>, edits: Vec<CurveEdit>) -> Result<String, String> {
    write_curve(target, None, |_| Ok(edits), false)
}
pub(crate) fn apply_curve_request(request: CurveRequest) -> Result<String, String> {
    write_curve(
        Target {
            index: Some(request.index),
            pci: Some(&request.pci),
        },
        request.expected_core_offset_mhz,
        |_| Ok(request.edits),
        false,
    )
}

pub fn set_curve_point(target: Target<'_>, voltage: VfLock, mhz: u32) -> Result<String, String> {
    write_curve(
        target,
        None,
        |s| {
            let before = s.point(voltage)?;
            Ok(vec![CurveEdit {
                before,
                target_khz: mhz.checked_mul(1000).ok_or("Frequency overflow")?,
            }])
        },
        false,
    )
}

impl Snapshot {
    fn point(&self, voltage: VfLock) -> Result<CurvePoint, String> {
        self.points
            .iter()
            .find(|p| p.voltage_uv.get() == voltage.uv())
            .copied()
            .ok_or_else(|| "Select an available voltage in mV".into())
    }
}

/// Recreate saved per-slot offsets on the current curve, including its global core offset.
pub fn saved_frequencies(current: &[CurvePoint], saved: &[CurvePoint]) -> Result<Vec<u32>, String> {
    if current.len() != saved.len() || current.is_empty() {
        return Err("The saved curve has a different voltage grid".into());
    }
    current
        .iter()
        .zip(saved)
        .map(|(now, old)| {
            if (now.slot, now.voltage_uv) != (old.slot, old.voltage_uv) {
                return Err("The saved curve has a different voltage grid".into());
            }
            let khz =
                i64::from(now.clock_khz) - i64::from(now.delta_khz) + i64::from(old.delta_khz);
            u32::try_from(khz)
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(|| "Invalid saved frequency".into())
        })
        .collect()
}
pub fn apply_saved_curve(target: Target<'_>, saved: &[CurvePoint]) -> Result<String, String> {
    write_curve(
        target,
        None,
        |s| {
            Ok(s.points
                .iter()
                .copied()
                .zip(saved_frequencies(&s.points, saved)?)
                .filter(|(p, khz)| p.clock_khz != *khz)
                .map(|(before, target_khz)| CurveEdit { before, target_khz })
                .collect())
        },
        false,
    )
}
pub fn test_curve_point(target: Target<'_>, voltage: VfLock) -> Result<String, String> {
    write_curve(
        target,
        None,
        |snapshot| {
            let before = snapshot.point(voltage)?;
            let target_khz = before
                .clock_khz
                .checked_sub(15_000)
                .ok_or("Frequency too low for the test")?;
            Ok(vec![CurveEdit { before, target_khz }])
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        let mut table = BoostTable {
            version: 2 << 16 | size_of::<BoostTable>() as u32,
            mask: [u32::MAX; 4],
            reserved: [0; 12],
            rows: [[0; 9]; 255],
        };
        let points: Vec<_> = (0..3u8)
            .map(|i| CurvePoint {
                slot: 31 + i,
                voltage_uv: NonZeroU32::new(718750 + u32::from(i) * 6250).unwrap(),
                clock_khz: 1350000 + u32::from(i) * 15000,
                delta_khz: -15000,
            })
            .collect();
        for p in &points {
            table.rows[usize::from(p.slot)][5] = p.delta_khz as u32;
        }
        table.rows[200][4] = 321;
        Snapshot { table, points }
    }

    #[test]
    fn signed_deltas_and_sparse_masks_preserve_other_domains() {
        let snap = snapshot();
        let edits = vec![
            CurveEdit {
                before: snap.points[0],
                target_khz: 1335000,
            },
            CurveEdit {
                before: snap.points[2],
                target_khz: 1365000,
            },
        ];
        let (mut changed, mask) = prepare(&snap, &edits, [-100, 100]).unwrap();
        assert_eq!(mask, [1 << 31, 2, 0, 0]);
        assert_eq!(changed.points[0].delta_khz, -30000);
        assert_eq!(changed.table.rows[33][5] as i32, -30000);
        assert_eq!(changed.table.rows[32], snap.table.rows[32]);
        assert_eq!(changed.table.rows[200], snap.table.rows[200]);
        changed.table.rows[32][1] = 1;
        let (expected, _) = prepare(&snap, &edits, [-100, 100]).unwrap();
        assert!(verify(&changed, &expected, mask).is_err());
    }

    #[test]
    fn editor_readback_checks_the_table_and_edited_frequencies_during_boost_drift() {
        let expected = snapshot();
        let mut actual = snapshot();
        let mask = [0, 1, 0, 0]; // Only slot 32 was edited.
        actual.points[0].clock_khz += 15000;
        assert!(verify(&actual, &expected, mask).is_ok());
        assert!(verify(&actual, &expected, [u32::MAX; 4]).is_err());
        actual.table.rows[200][4] += 1;
        assert!(verify(&actual, &expected, mask).is_err());
        actual.table = expected.table.clone();
        actual.points[1].clock_khz -= 15000;
        assert!(verify(&actual, &expected, mask).is_err());
        actual.points[1] = expected.points[1];
        actual.points[0].delta_khz += 15000;
        assert!(verify(&actual, &expected, mask).is_err());
    }

    #[test]
    fn reject_stale_drafts_duplicates_and_out_of_range_writes() {
        let snap = snapshot();
        let e = CurveEdit {
            before: snap.points[1],
            target_khz: 1350000,
        };
        assert!(prepare(&snap, &[e.clone(), e.clone()], [-100, 100]).is_err());
        assert!(prepare(&snap, std::slice::from_ref(&e), [-15, 15]).is_err());
        let mut stale = e;
        stale.before.delta_khz = 0;
        assert!(prepare(&snap, &[stale], [-100, 100]).is_err());
    }

    #[test]
    fn restoring_offsets_preserves_a_new_global_frequency_and_checks_the_grid() {
        let snap = snapshot();
        let mut saved = snap.points.clone();
        saved[1].delta_khz = 0;
        saved[1].clock_khz = 1000000;
        assert_eq!(saved_frequencies(&snap.points, &saved).unwrap()[1], 1380000);
        saved.swap(0, 1);
        assert!(saved_frequencies(&snap.points, &saved).is_err());
    }

    #[test]
    fn curve_message_requires_explicit_edits() {
        assert!(matches!(
            serde_json::from_str::<crate::WriteRequest>(r#"{"index":0,"pci":"card","edits":[]}"#)
                .unwrap(),
            crate::WriteRequest::Curve(_)
        ));
        assert!(
            serde_json::from_str::<crate::WriteRequest>(
                r#"{"index":0,"pci":"card","edits":[],"settings":null}"#
            )
            .is_err()
        );
    }
}
