// SPDX-License-Identifier: GPL-3.0-or-later
mod curve;
pub use curve::{
    CurveEdit, CurvePoint, CurveRequest, apply_saved_curve, curve_points, edit_curve,
    saved_frequencies, set_curve_point, test_curve_point,
};
mod model;
mod named;
pub use named::{
    NamedProfile, delete_named_profile, load_named_profile, named_profile_dir,
    named_profile_exists, named_profiles, profile_gpu, rename_named_profile, save_named_profile,
    save_named_profile_overwrite,
};
mod nvml;
#[cfg(target_os = "linux")]
#[path = "platform/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "platform/windows.rs"]
mod platform;
mod probe;
mod profiles;
mod transaction;
mod tuning;
pub use transaction::{
    DEFAULT_TRIAL_SECS, MAX_TRIAL_SECS, MIN_TRIAL_SECS, NamedRequest, TrialOutcome, TrialRequest,
    apply_named_profile, apply_named_profile_if, trial_curve,
};
mod vf;
mod voltage;
pub use vf::{VfLock, VfPoint, list_vf_points};

pub use model::{
    Gpu, LABELS, Offset, Request, Settings, VfRequest, WriteRequest, throttle_reason_labels,
};
use nvml::{CORE, Device, MEM, Metric, Nvml, OffsetSpec, optional};
pub use nvml::{cmp_model_name, format_pci_id};
pub use probe::{GpuProbe, NvapiInterfaces, ProbeReport, probe, probe_report, probe_text};
pub use profiles::{profiles, read_profiles};
use std::time::{Duration, Instant};
pub use tuning::{Operation, Target, change, description, write_request};
use voltage::{Nvapi, Rail};

/// Serialize changes to the installed startup profile with GPU writes.
pub fn with_tuning_lock<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _lock = platform::writer_lock()?;
    f()
}

#[derive(Clone)]
struct Capabilities {
    factory: Option<u32>,
    power: Option<[i32; 2]>,
    clocks: Option<[i32; 2]>,
    offsets: [Option<OffsetSpec>; 2],
}
impl Capabilities {
    fn read(n: &Nvml, d: &Device) -> Result<Self, String> {
        Ok(Self {
            factory: optional(n.scalar(d.h, Metric::Factory))?,
            power: optional(n.power_bounds(d.h))?,
            clocks: optional(n.clock_bounds(d.h))?.flatten(),
            offsets: [
                optional(n.offset_spec(d.h, CORE))?,
                optional(n.offset_spec(d.h, MEM))?,
            ],
        })
    }
    fn offset(&self, n: &Nvml, d: &Device, i: usize) -> Result<Option<Offset>, String> {
        match self.offsets[i] {
            Some(spec) => Ok(optional(n.offset(d.h, [CORE, MEM][i], spec))?),
            None => Ok(None),
        }
    }
}
struct Board {
    device: Device,
    caps: Capabilities,
    rail: Result<Rail, String>,
    fallback_after: Option<Instant>,
    curve: Result<Vec<VfPoint>, String>,
    editor_points: Option<Result<Vec<CurvePoint>, String>>,
    curve_sampled_at: Option<Instant>,
    curve_core_offset_mhz: Option<i32>,
}
struct Session {
    nvml: Nvml,
    nvapi: Result<Nvapi, String>,
    boards: Vec<Board>,
    topology: Vec<Device>,
    rebind_after: Option<Instant>,
}
impl Session {
    fn open() -> Result<Self, String> {
        Ok(Self {
            nvml: Nvml::open()?,
            nvapi: Nvapi::open(),
            boards: vec![],
            topology: vec![],
            rebind_after: None,
        })
    }
    fn sample(&mut self) -> Result<Vec<Gpu>, String> {
        let devices = self.nvml.enumerate()?;
        if devices.is_empty() {
            return Err("No supported NVIDIA CMP HX GPU detected.".into());
        }
        if self.topology != devices || self.rebind_after.is_some_and(|t| Instant::now() >= t) {
            if self.rebind_after.is_some() {
                self.nvapi = Err("Reconnecting NVAPI".into());
                self.nvapi = Nvapi::open();
            }
            self.rebind_after = None;
            let mut boards = Vec::new();
            for d in &devices {
                let caps = Capabilities::read(&self.nvml, d)?;
                let rail = self
                    .nvapi
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|n| n.bind(d, &devices));
                boards.push(Board {
                    device: d.clone(),
                    caps,
                    rail,
                    fallback_after: None,
                    curve: Ok(Vec::new()),
                    editor_points: None,
                    curve_sampled_at: None,
                    curve_core_offset_mhz: None,
                });
            }
            self.boards = boards;
            self.topology = devices;
        }
        let n = &self.nvml;
        let mut out = Vec::new();
        for b in &mut self.boards {
            let d = &b.device;
            let v = match (&self.nvapi, &b.rail) {
                (Ok(a), Ok(r)) => a.millivolts(*r),
                (_, Err(e)) | (Err(e), _) => Err(e.clone()),
            };
            let (voltage_mv, voltage_source) = match v {
                Ok(mv) => (Some(mv), "NVAPI".into()),
                Err(reason) => {
                    self.rebind_after
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(30));
                    let fallback = if b.fallback_after.is_none_or(|t| Instant::now() >= t) {
                        let read = platform::display_voltage(d.uuid.as_deref());
                        b.fallback_after = read
                            .is_none()
                            .then(|| Instant::now() + Duration::from_secs(30));
                        read
                    } else {
                        None
                    };
                    (
                        fallback,
                        if fallback.is_some() {
                            "NV-CONTROL".into()
                        } else {
                            reason
                        },
                    )
                }
            };
            let bound = self.nvapi.as_ref().map_err(Clone::clone).and_then(|api| {
                b.rail
                    .as_ref()
                    .map(|rail| (api, *rail))
                    .map_err(Clone::clone)
            });
            let core_offset = b.caps.offset(n, d, 0)?;
            let core_offset_mhz = core_offset.as_ref().map(|o| o.current);
            if b.curve_sampled_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
                || core_offset_mhz != b.curve_core_offset_mhz
            {
                b.curve_sampled_at = Some(Instant::now());
                b.curve_core_offset_mhz = core_offset_mhz;
                b.curve = bound.clone().and_then(|(api, rail)| api.vf_points(rail));
                b.editor_points = Some(bound.clone().and_then(|(a, r)| a.editable_points(r)));
            }
            let writable = bound.as_ref().is_ok_and(|(api, _)| api.vf_writable());
            let table_setter = bound.as_ref().is_ok_and(|(a, _)| a.set_table.is_some());
            let lock = bound.and_then(|(api, rail)| api.vf_lock(rail));
            let vf_error = lock
                .as_ref()
                .err()
                .or(b.curve.as_ref().err())
                .cloned()
                .or_else(|| (!writable).then(|| "NVAPI graphics lock setter unavailable".into()));
            let util = n.utilization(d.h);
            out.push(Gpu {
                editor_points: b.editor_points.clone(),
                curve_sampled_at: b.curve_sampled_at,
                table_setter,
                vf_lock: lock.ok(),
                vf_writable: writable,
                vf_error,
                vf_points: b.curve.as_ref().cloned().unwrap_or_default(),
                index: d.index,
                pci: d.pci.clone(),
                model: d.model.clone(),
                pstate: optional(n.scalar(d.h, Metric::State))?,
                temperature_c: n.temperature(d.h),
                fan_percent: n.fan_speed(d.h),
                gpu_util_percent: util.map(|(gpu, _)| gpu),
                mem_util_percent: util.map(|(_, mem)| mem),
                throttle_reasons: n.throttle_reasons(d.h),
                draw_mw: optional(n.scalar(d.h, Metric::Power))?,
                limit_mw: optional(n.scalar(d.h, Metric::Limit))?,
                core_mhz: optional(n.clock(d.h, CORE))?,
                mem_mhz: optional(n.clock(d.h, MEM))?,
                voltage_mv,
                voltage_source,
                factory_mw: b.caps.factory,
                power_range_mw: b.caps.power,
                clock_range: b.caps.clocks,
                core_offset,
                mem_offset: b.caps.offset(n, d, 1)?,
            });
        }
        Ok(out)
    }
}

/// Own on a single sampling thread. A failed sample drops its session so that
/// the next tick can rediscover devices after a driver restart or GPU loss.
#[derive(Default)]
pub struct Monitor(Option<Session>);
impl Monitor {
    pub fn sample(&mut self) -> Result<Vec<Gpu>, String> {
        if self.0.is_none() {
            self.0 = Some(Session::open()?);
        }
        let result = self
            .0
            .as_mut()
            .ok_or("Driver session unavailable")?
            .sample();
        if result.is_err() {
            self.0 = None;
        }
        result
    }
}
