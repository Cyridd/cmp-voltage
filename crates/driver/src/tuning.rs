// SPDX-License-Identifier: GPL-3.0-or-later
use crate::platform::writer_lock;
use crate::{
    Capabilities, Settings, VfLock, WriteRequest,
    nvml::{CORE, Device, MEM, Metric, Nvml, OffsetSpec, optional},
    voltage::{Nvapi, Rail},
};

#[derive(Clone, Debug)]
pub enum Operation {
    Profile(Settings),
    Reset,
    Core(i32),
    Vf(VfLock, Option<u32>),
}
pub struct Target<'a> {
    pub index: Option<u32>,
    pub pci: Option<&'a str>,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Control {
    Power,
    Vf,
    Offset(i32, OffsetSpec),
}
impl Control {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Vf => "graphics V/F lock (µV)",
            Self::Power => "power limit (mW)",
            Self::Offset(CORE, _) => "core offset (MHz)",
            Self::Offset(_, _) => "memory offset (MHz)",
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) enum Clock {
    Keep,
    Release,
    Lock(u32, u32),
}
struct Plan {
    edits: Vec<(Control, i32, i32)>,
    clock: Clock,
    skipped: Vec<&'static str>,
}
impl Plan {
    fn summary(&self) -> String {
        let mut out: Vec<_> = self
            .edits
            .iter()
            .map(|(c, _, v)| match c {
                Control::Vf => format!("graphics V/F point {}", VfLock::from_uv(*v as u32)),
                Control::Power => format!("power limit {} W", f64::from(*v) / 1000.0),
                Control::Offset(CORE, _) => format!("core offset {v:+} MHz"),
                Control::Offset(_, _) => format!("memory offset {v:+} MHz"),
            })
            .collect();
        match self.clock {
            Clock::Release => out.push("release clock lock".into()),
            Clock::Lock(lo, hi) => out.push(format!("clock lock {lo}–{hi} MHz")),
            Clock::Keep => {}
        }
        if !self.skipped.is_empty() {
            out.push(format!("unavailable: {}", self.skipped.join(", ")));
        }
        out.join(", ")
    }
}
pub(crate) fn range(name: &str, value: i32, bounds: Option<[i32; 2]>) -> Result<(), String> {
    let [lo, hi] =
        bounds.ok_or_else(|| format!("{name}: driver did not report a supported range"))?;
    if !(lo..=hi).contains(&value) {
        return Err(format!("{name} {value} outside {lo}..{hi}"));
    }
    Ok(())
}
pub(crate) trait Controls {
    fn get(&self, c: Control) -> Result<i32, String>;
    fn set(&self, c: Control, v: i32) -> Result<(), String>;
    fn clock(&self, clock: Clock) -> Result<Option<String>, String>;
}
pub(crate) struct Hardware<'a> {
    pub(crate) n: &'a Nvml,
    pub(crate) d: &'a Device,
    pub(crate) vf: Result<(&'a Nvapi, Rail), String>,
}
impl Hardware<'_> {
    fn graphics(&self) -> Result<(&Nvapi, Rail), String> {
        self.vf.as_ref().copied().map_err(Clone::clone)
    }
}
impl Controls for Hardware<'_> {
    fn get(&self, c: Control) -> Result<i32, String> {
        match c {
            Control::Vf => {
                let (api, rail) = self.graphics()?;
                i32::try_from(api.vf_lock(rail)?.uv())
                    .map_err(|_| "NVAPI voltage out of range".into())
            }
            Control::Power => {
                i32::try_from(self.n.scalar(self.d.h, Metric::Limit)?).map_err(|e| e.to_string())
            }
            Control::Offset(kind, spec) => Ok(self.n.offset(self.d.h, kind, spec)?.current),
        }
    }
    fn set(&self, c: Control, v: i32) -> Result<(), String> {
        match c {
            Control::Vf => {
                let (api, rail) = self.graphics()?;
                api.set_vf_lock(
                    rail,
                    VfLock::from_uv(v.try_into().map_err(|_| "Negative lock voltage")?),
                )?;
            }
            Control::Power => self
                .n
                .set_limit(self.d.h, v.try_into().map_err(|_| "Negative power limit")?)?,
            Control::Offset(kind, spec) => self.n.set_offset(self.d.h, kind, spec, v)?,
        }
        Ok(())
    }
    fn clock(&self, clock: Clock) -> Result<Option<String>, String> {
        match clock {
            Clock::Keep => (),
            Clock::Release => {
                if optional(self.n.unlock(self.d.h))?.is_none() {
                    return Ok(Some("clock reset unavailable".into()));
                }
            }
            Clock::Lock(lo, hi) => self.n.lock(self.d.h, lo, hi)?,
        }
        Ok(None)
    }
}
fn plan(hw: &impl Controls, caps: &Capabilities, operation: &Operation) -> Result<Plan, String> {
    let reset = matches!(operation, Operation::Reset);
    let s = match operation {
        Operation::Vf(mode, _) => {
            return Ok(Plan {
                edits: vec![(
                    Control::Vf,
                    hw.get(Control::Vf)?,
                    i32::try_from(mode.uv()).map_err(|_| "V/F voltage out of range")?,
                )],
                skipped: vec![],
                clock: Clock::Keep,
            });
        }
        Operation::Profile(s) if *s == Settings::default() => {
            return Err("No settings to apply; use reset explicitly.".into());
        }
        Operation::Profile(s) => s.clone(),
        Operation::Core(v) => Settings {
            core_offset: Some(*v),
            ..Settings::default()
        },
        Operation::Reset => Settings::default(),
    };
    let mut edits = Vec::new();
    let mut skipped = Vec::new();
    if reset {
        match hw.get(Control::Vf) {
            Ok(old) if old != 0 => edits.push((Control::Vf, old, 0)),
            Ok(_) => (),
            Err(_) => skipped.push("graphics V/F lock"),
        }
    }
    let power = if let Some(w) = s.power_w {
        let v = w.checked_mul(1000).ok_or("Power limit overflow")?;
        range("power limit (mW)", v, caps.power)?;
        Some(v)
    } else if reset {
        if caps.factory.is_none() {
            skipped.push("factory power limit");
        }
        caps.factory
            .map(i32::try_from)
            .transpose()
            .map_err(|e| e.to_string())?
    } else {
        None
    };
    if let Some(v) = power {
        edits.push((Control::Power, hw.get(Control::Power)?, v));
    }
    for (i, (kind, field)) in [(CORE, s.core_offset), (MEM, s.mem_offset)]
        .into_iter()
        .enumerate()
    {
        if let Some(value) = field.or(reset.then_some(0)) {
            let name = if kind == CORE {
                "core offset"
            } else {
                "memory offset"
            };
            let Some(spec) = caps.offsets[i] else {
                if reset {
                    skipped.push(name);
                    continue;
                }
                return Err(format!("{name} unavailable"));
            };
            range(name, value, Some([spec.min, spec.max]))?;
            let c = Control::Offset(kind, spec);
            edits.push((c, hw.get(c)?, value));
        }
    }
    let clock = if matches!(operation, Operation::Core(_)) {
        Clock::Keep
    } else if s.clock_min.is_none() && s.clock_max.is_none() {
        Clock::Release
    } else {
        let [min, max] = caps.clocks.ok_or("Graphics clock range unavailable")?;
        let lo = s.clock_min.unwrap_or(min);
        let hi = s.clock_max.unwrap_or(max);
        range("minimum clock", lo, caps.clocks)?;
        range("maximum clock", hi, caps.clocks)?;
        if lo > hi {
            return Err("Minimum clock exceeds maximum clock".into());
        }
        Clock::Lock(
            lo.try_into().map_err(|_| "Invalid lower clock")?,
            hi.try_into().map_err(|_| "Invalid upper clock")?,
        )
    };
    Ok(Plan {
        edits,
        clock,
        skipped,
    })
}

pub(crate) fn verify(hw: &impl Controls, c: Control, wanted: i32) -> Result<(), String> {
    let current = hw.get(c)?;
    if current != wanted {
        return Err(format!("{}: requested {wanted}, read {current}", c.name()));
    }
    Ok(())
}
fn execute(hw: &impl Controls, plan: &Plan) -> Result<Option<String>, String> {
    let mut applied = Vec::new();
    let result = (|| {
        for &(c, old, new) in &plan.edits {
            if old == new {
                continue;
            }
            if let Err(error) = hw.set(c, new) {
                // A rejected V/F request can be checked through the lock getter.
                // If it changed the hardware, include it in the rollback.
                if matches!(c, Control::Vf) && hw.get(c) != Ok(old) {
                    applied.push((c, old));
                }
                return Err(error);
            }
            applied.push((c, old));
            verify(hw, c, new)?;
        }
        // NVML cannot read the previous lock bounds, so this must be the last write.
        hw.clock(plan.clock)
    })();
    if let Err(mut reason) = result {
        for (c, old) in applied.into_iter().rev() {
            if let Err(e) = hw.set(c, old).and_then(|()| verify(hw, c, old)) {
                reason.push_str(&format!("; failed to restore {}: {e}", c.name()));
            }
        }
        return Err(reason);
    }
    result
}
// Read only capabilities needed by this operation. Some boards expose a
// setter even when an unrelated telemetry query returns a permission error.
fn write_capabilities(n: &Nvml, d: &Device, op: &Operation) -> Result<Capabilities, String> {
    let reset = matches!(op, Operation::Reset);
    let settings = match op {
        Operation::Vf(..) | Operation::Reset => Settings::default(),
        Operation::Core(v) => Settings {
            core_offset: Some(*v),
            ..Default::default()
        },
        Operation::Profile(s) => s.clone(),
    };
    let spec = |kind, needed| {
        if needed {
            optional(n.offset_spec(d.h, kind))
        } else {
            Ok(None)
        }
    };
    Ok(Capabilities {
        factory: if reset {
            optional(n.scalar(d.h, Metric::Factory))?
        } else {
            None
        },
        power: if settings.power_w.is_some() {
            optional(n.power_bounds(d.h))?
        } else {
            None
        },
        clocks: if settings.clock_min.is_some() || settings.clock_max.is_some() {
            optional(n.clock_bounds(d.h))?.flatten()
        } else {
            None
        },
        offsets: [
            spec(CORE, reset || settings.core_offset.is_some())?,
            spec(MEM, reset || settings.mem_offset.is_some())?,
        ],
    })
}
fn run(target: Target<'_>, op: Operation, write: bool) -> Result<String, String> {
    if target.pci.is_some() && target.index.is_none() {
        return Err("PCI guard requires a GPU index".into());
    }
    let _lock = if write { Some(writer_lock()?) } else { None };
    let n = Nvml::open()?;
    let mut plans = Vec::new();
    let devices = n.enumerate()?;
    let api = matches!(op, Operation::Vf(..) | Operation::Reset).then(Nvapi::open);
    for d in &devices {
        if target.index.is_some_and(|i| i != d.index) {
            continue;
        }
        if target.pci.is_some_and(|p| !p.eq_ignore_ascii_case(&d.pci)) {
            return Err("GPU address changed; refresh before applying settings".into());
        }
        let vf = api
            .as_ref()
            .ok_or_else(|| "V/F support not requested".to_string())
            .and_then(|r| r.as_ref().map_err(Clone::clone))
            .and_then(|a| a.bind(d, &devices).map(|rail| (a, rail)));
        let hw = Hardware { n: &n, d, vf };
        if let Operation::Vf(mode, expected) = op {
            let (a, rail) = hw.graphics()?;
            if !a.vf_writable() {
                return Err("NVAPI graphics lock setter unavailable".into());
            }
            match mode {
                VfLock::Manual(uv) => {
                    if !a.vf_points(rail)?.iter().any(|p| {
                        p.voltage_uv == uv && expected.is_none_or(|khz| khz == p.clock_khz)
                    }) {
                        return Err(format!(
                            "GPU {}: {mode} is not a matching point on the current graphics curve. Refresh vf-points.",
                            d.index
                        ));
                    }
                }
                VfLock::Auto if expected.is_some() => {
                    return Err("Auto cannot specify a curve frequency".into());
                }
                VfLock::Auto => (),
            }
        }
        let caps = write_capabilities(&n, d, &op)?;
        let mut p = plan(&hw, &caps, &op).map_err(|e| format!("GPU {}: {e}", d.index))?;
        let curve = if matches!(op, Operation::Reset) {
            match hw
                .graphics()
                .and_then(|(api, rail)| crate::curve::CurveReset::read(api, rail))
            {
                Ok(curve) => curve,
                Err(_) => {
                    p.skipped.push("graphics curve offsets");
                    None
                }
            }
        } else {
            None
        };
        plans.push((hw, p, curve));
    }
    if plans.is_empty() {
        return Err("No selected CMP HX GPU".into());
    }
    let mut messages = Vec::new();
    for (hw, p, curve) in plans {
        let d = hw.d;
        let mut msg = format!("GPU {}: {}", d.index, p.summary());
        if curve.is_some() {
            msg.push_str(", clear graphics curve offsets");
        }
        if write {
            if let Some(curve) = &curve {
                let (api, rail) = hw.graphics()?;
                curve.clear(api, rail)?;
            }
            match execute(&hw, &p) {
                Ok(Some(warning)) => msg.push_str(&format!(" ({warning})")),
                Ok(None) => (),
                Err(mut e) => {
                    if let Some(curve) = &curve
                        && let Err(reason) = hw
                            .graphics()
                            .and_then(|(api, rail)| curve.restore(api, rail))
                    {
                        e.push_str(&format!("; failed to restore curve offsets: {reason}"));
                    }
                    messages.push(format!("GPU {}: {e}", d.index));
                    return Err(messages.join("\n"));
                }
            }
        }
        messages.push(msg);
    }
    Ok(messages.join("\n"))
}
pub fn change(target: Target<'_>, op: Operation) -> Result<String, String> {
    run(target, op, true)
}
pub fn description(target: Target<'_>, op: Operation) -> Result<String, String> {
    run(target, op, false)
}
pub fn write_request(json: &str) -> Result<String, String> {
    let r: WriteRequest = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let (index, pci, op) = match r {
        WriteRequest::Settings(r) => (
            r.index,
            r.pci,
            r.settings.map_or(Operation::Reset, Operation::Profile),
        ),
        WriteRequest::Vf(r) => (r.index, r.pci, Operation::Vf(r.vf_lock, r.expected_khz)),
        WriteRequest::Curve(r) => return crate::curve::apply_curve_request(r),
        WriteRequest::Named(r) => {
            return crate::apply_named_profile(
                Target {
                    index: Some(r.index),
                    pci: Some(&r.pci),
                },
                &r.profile,
            );
        }
    };
    change(
        Target {
            index: Some(index),
            pci: Some(&pci),
        },
        op,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Request;
    use std::cell::{Cell, RefCell};

    struct Card {
        power: Cell<i32>,
        vf_uv: Cell<i32>,
        core: Cell<i32>,
        memory: Cell<i32>,
        calls: RefCell<Vec<&'static str>>,
        fail_clock: Cell<bool>,
        wrong_power: Cell<bool>,
    }
    impl Default for Card {
        fn default() -> Self {
            Self {
                power: 150000.into(),
                vf_uv: 0.into(),
                core: 80.into(),
                memory: 0.into(),
                calls: RefCell::default(),
                fail_clock: false.into(),
                wrong_power: false.into(),
            }
        }
    }
    impl Controls for Card {
        fn get(&self, c: Control) -> Result<i32, String> {
            let value = match c {
                Control::Power => self.power.get(),
                Control::Vf => self.vf_uv.get(),
                Control::Offset(CORE, _) => self.core.get(),
                Control::Offset(_, _) => self.memory.get(),
            };
            Ok(
                if matches!(c, Control::Power) && self.wrong_power.replace(false) {
                    value + 1
                } else {
                    value
                },
            )
        }
        fn set(&self, c: Control, v: i32) -> Result<(), String> {
            match c {
                Control::Power => self.power.set(v),
                Control::Vf => self.vf_uv.set(v),
                Control::Offset(CORE, _) => self.core.set(v),
                Control::Offset(_, _) => self.memory.set(v),
            }
            self.calls.borrow_mut().push(c.name());
            Ok(())
        }
        fn clock(&self, c: Clock) -> Result<Option<String>, String> {
            match c {
                Clock::Keep => (),
                Clock::Release => self.calls.borrow_mut().push("release"),
                Clock::Lock(..) => self.calls.borrow_mut().push("lock"),
            }
            if self.fail_clock.get() {
                Err("clock rejected".into())
            } else {
                Ok(None)
            }
        }
    }
    fn caps() -> Capabilities {
        Capabilities {
            factory: Some(184000),
            power: Some([110000, 220000]),
            clocks: Some([300, 2100]),
            offsets: [Some(OffsetSpec {
                min: -1000,
                max: 1000,
                modern: true,
            }); 2],
        }
    }
    #[test]
    fn reset_uses_factory_and_verifies_each_changed_control() {
        let card = Card::default();
        execute(&card, &plan(&card, &caps(), &Operation::Reset).unwrap()).unwrap();
        assert_eq!(
            (card.power.get(), card.core.get(), card.memory.get()),
            (184000, 0, 0)
        );
        assert_eq!(
            *card.calls.borrow(),
            ["power limit (mW)", "core offset (MHz)", "release"]
        );
    }
    #[test]
    fn specific_core_update_preserves_existing_clock_lock() {
        let card = Card::default();
        execute(&card, &plan(&card, &caps(), &Operation::Core(-15)).unwrap()).unwrap();
        assert_eq!(*card.calls.borrow(), ["core offset (MHz)"]);
        assert_eq!(card.power.get(), 150000);
    }
    #[test]
    fn failure_at_last_write_restores_earlier_edits_in_reverse() {
        let card = Card::default();
        card.fail_clock.set(true);
        let op = Operation::Profile(Settings::from_values([
            Some(149),
            Some(0),
            Some(-100),
            None,
            Some(1500),
        ]));
        let p = plan(&card, &caps(), &op).unwrap();
        assert!(matches!(p.clock, Clock::Lock(300, 1500)));
        assert!(execute(&card, &p).is_err());
        assert_eq!(
            (card.power.get(), card.core.get(), card.memory.get()),
            (150000, 80, 0)
        );
        assert_eq!(
            *card.calls.borrow(),
            [
                "power limit (mW)",
                "core offset (MHz)",
                "memory offset (MHz)",
                "lock",
                "memory offset (MHz)",
                "core offset (MHz)",
                "power limit (mW)"
            ]
        );
    }
    #[test]
    fn mismatch_restores_old_value_before_clock_operation() {
        let card = Card::default();
        let op = Operation::Profile(Settings {
            power_w: Some(140),
            ..Default::default()
        });
        let p = plan(&card, &caps(), &op).unwrap();
        card.wrong_power.set(true);
        assert!(execute(&card, &p).unwrap_err().contains("read"));
        assert_eq!(card.power.get(), 150000);
        assert_eq!(
            *card.calls.borrow(),
            ["power limit (mW)", "power limit (mW)"]
        );
    }
    #[test]
    fn invalid_bounds_do_not_write() {
        let card = Card::default();
        for s in [
            Settings::default(),
            Settings {
                power_w: Some(i32::MAX),
                ..Default::default()
            },
            Settings {
                clock_min: Some(1515),
                clock_max: Some(1500),
                ..Default::default()
            },
            Settings {
                mem_offset: Some(1001),
                ..Default::default()
            },
        ] {
            assert!(plan(&card, &caps(), &Operation::Profile(s)).is_err());
        }
        assert!(card.calls.borrow().is_empty());
    }
    #[test]
    fn vf_point_preserves_nvml_settings_and_reset_rolls_it_back_on_failure() {
        let card = Card::default();
        let mode = "718.75".parse().unwrap();
        let p = plan(&card, &caps(), &Operation::Vf(mode, None)).unwrap();
        execute(&card, &p).unwrap();
        assert_eq!(card.vf_uv.get(), 718750);
        assert_eq!(*card.calls.borrow(), ["graphics V/F lock (µV)"]);
        card.fail_clock.set(true);
        let reset = plan(&card, &caps(), &Operation::Reset).unwrap();
        assert!(execute(&card, &reset).is_err());
        assert_eq!(card.vf_uv.get(), 718750);
        card.fail_clock.set(false);
        execute(&card, &reset).unwrap();
        assert_eq!(card.vf_uv.get(), 0);
    }

    #[test]
    fn vf_message_cannot_be_confused_with_factory_reset() {
        let msg = r#"{"index":0,"pci":"fixture","vf_lock":"auto"}"#;
        assert!(matches!(
            serde_json::from_str::<WriteRequest>(msg).unwrap(),
            WriteRequest::Vf(_)
        ));
        for bad in [
            r#"{"index":0,"pci":"fixture","vf_lock":null}"#,
            r#"{"index":0,"pci":"fixture","vf_lock":"auto","settings":null}"#,
            r#"{"index":0,"pci":"fixture","vf_lock":{"manual":0}}"#,
        ] {
            assert!(serde_json::from_str::<WriteRequest>(bad).is_err());
        }
    }

    #[test]
    fn writable_request_requires_identity_and_explicit_operation() {
        for bad in [
            r#"{"index":0,"pci":"example"}"#,
            r#"{"index":0,"settings":null}"#,
            r#"{"pci":"example","settings":null}"#,
            r#"{"index":0,"pci":"example","settings":{"config":1}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err());
        }
        let reset: Request =
            serde_json::from_str(r#"{"index":1,"pci":"example","settings":null}"#).unwrap();
        assert_eq!(reset.index, 1);
        assert_eq!(reset.pci, "example");
        assert!(reset.settings.is_none());
        let edit: Request =
            serde_json::from_str(r#"{"index":1,"pci":"example","settings":{"core_offset":-15}}"#)
                .unwrap();
        assert_eq!(edit.settings.unwrap().core_offset, Some(-15));
    }
}
