// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    Offset, Target, VfLock,
    nvml::{CORE, MEM, Metric, Nvml, cmp_model_name, format_pci_id, optional},
    voltage::Nvapi,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvapiInterfaces {
    pub voltage_v1: bool,
    pub clock_boost_mask_v1: bool,
    pub vfp_curve_v1: bool,
    pub vfp_curve_v3: bool,
    pub clock_boost_table_v2_get: bool,
    pub clock_boost_table_v2_set: bool,
    pub clock_boost_lock_v2_get: bool,
    pub clock_boost_lock_v2_set: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GpuProbe {
    pub index: u32,
    pub pci: String,
    pub pci_id: String,
    pub model: String,
    pub supported: bool,
    pub core_voltage_mv: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core_voltage_error: Option<String>,
    pub pstate: Option<u32>,
    pub temperature_c: Option<u32>,
    pub fan_percent: Option<u32>,
    pub power_limit_mw: Option<u32>,
    pub factory_power_mw: Option<u32>,
    pub power_range_mw: Option<[i32; 2]>,
    pub clock_range_mhz: Option<[i32; 2]>,
    pub core_offset: Option<Offset>,
    pub mem_offset: Option<Offset>,
    pub throttle_reasons: Option<u64>,
    pub vf_lock: Option<VfLock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vf_lock_error: Option<String>,
    pub vf_point_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vf_points_error: Option<String>,
    pub editable_curve_points: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editable_curve_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbeReport {
    pub os: String,
    pub arch: String,
    pub driver_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_version_error: Option<String>,
    pub nvapi_loaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nvapi_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nvapi_interfaces: Option<NvapiInterfaces>,
    pub gpus: Vec<GpuProbe>,
}

fn reading(value: Result<String, String>) -> String {
    value.unwrap_or_else(|reason| format!("n/a ({reason})"))
}

fn split_result<T>(res: Result<T, String>) -> (Option<T>, Option<String>) {
    match res {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    }
}

/// Read each control independently: a board can provide voltage even when a
/// different NVML query is unsupported or restricted by the driver.
pub fn probe_report(target: Target<'_>, include_all: bool) -> Result<ProbeReport, String> {
    let nvml = Nvml::open()?;
    let (driver_version, driver_version_error) =
        split_result(nvml.driver_version().map_err(String::from));
    let devices = if include_all {
        nvml.enumerate_all()?
    } else {
        nvml.enumerate()?
    };
    let selected: Vec<_> = devices
        .iter()
        .filter(|d| target.index.is_none_or(|i| d.index == i))
        .collect();
    if selected.is_empty() {
        let ver = driver_version.as_deref().unwrap_or("unknown");
        return Err(if include_all {
            format!("NVIDIA driver {ver}: no selected NVIDIA GPU")
        } else {
            format!(
                "NVIDIA driver {ver}: no selected supported CMP HX GPU (use --all to inspect any NVIDIA GPU)"
            )
        });
    }
    let nvapi = Nvapi::open();
    let (nvapi_loaded, nvapi_error, nvapi_interfaces) = match &nvapi {
        Ok(api) => (true, None, Some(api.interfaces())),
        Err(e) => (false, Some(e.clone()), None),
    };
    let mut gpus = Vec::new();
    for d in selected {
        if target.pci.is_some_and(|p| !p.eq_ignore_ascii_case(&d.pci)) {
            return Err("Selected GPU address changed".into());
        }
        let bound = nvapi
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|api| api.bind(d, &devices).map(|rail| (api, rail)));
        let (core_voltage_mv, core_voltage_error) =
            split_result(bound.clone().and_then(|(api, rail)| api.millivolts(rail)));
        let (vf_lock, vf_lock_error) =
            split_result(bound.clone().and_then(|(api, rail)| api.vf_lock(rail)));
        let (vf_point_count, vf_points_error) = split_result(
            bound
                .clone()
                .and_then(|(api, rail)| api.vf_points(rail).map(|pts| pts.len())),
        );
        let (editable_curve_points, editable_curve_error) = split_result(
            bound.and_then(|(api, rail)| api.editable_points(rail).map(|pts| pts.len())),
        );
        let core_offset = nvml
            .offset_spec(d.h, CORE)
            .and_then(|spec| nvml.offset(d.h, CORE, spec))
            .ok();
        let mem_offset = nvml
            .offset_spec(d.h, MEM)
            .and_then(|spec| nvml.offset(d.h, MEM, spec))
            .ok();
        gpus.push(GpuProbe {
            index: d.index,
            pci: d.pci.clone(),
            pci_id: format_pci_id(d.id),
            model: d.model.clone(),
            supported: cmp_model_name(d.id).is_some(),
            core_voltage_mv,
            core_voltage_error,
            pstate: optional(nvml.scalar(d.h, Metric::State)).ok().flatten(),
            temperature_c: nvml.temperature(d.h),
            fan_percent: nvml.fan_speed(d.h),
            power_limit_mw: optional(nvml.scalar(d.h, Metric::Limit)).ok().flatten(),
            factory_power_mw: optional(nvml.scalar(d.h, Metric::Factory)).ok().flatten(),
            power_range_mw: optional(nvml.power_bounds(d.h)).ok().flatten(),
            clock_range_mhz: optional(nvml.clock_bounds(d.h)).ok().flatten().flatten(),
            core_offset,
            mem_offset,
            throttle_reasons: nvml.throttle_reasons(d.h),
            vf_lock,
            vf_lock_error,
            vf_point_count,
            vf_points_error,
            editable_curve_points,
            editable_curve_error,
        });
    }
    Ok(ProbeReport {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        driver_version,
        driver_version_error,
        nvapi_loaded,
        nvapi_error,
        nvapi_interfaces,
        gpus,
    })
}

pub fn probe(target: Target<'_>) -> Result<String, String> {
    probe_text(target, false)
}

pub fn probe_text(target: Target<'_>, include_all: bool) -> Result<String, String> {
    let report = probe_report(target, include_all)?;
    let ver = reading(
        report
            .driver_version
            .ok_or_else(|| report.driver_version_error.unwrap_or_else(|| "n/a".into())),
    );
    let mut lines = vec![format!(
        "NVIDIA driver: {ver} (NVML · {}/{})",
        report.os, report.arch
    )];
    if let Some(ifaces) = &report.nvapi_interfaces {
        let yn = |ok: bool| if ok { "yes" } else { "no" };
        lines.push(format!(
            "NVAPI interfaces: voltage={}, mask={}, curve_v1={}, curve_v3={}, table_get={}, table_set={}, lock_get={}, lock_set={}",
            yn(ifaces.voltage_v1),
            yn(ifaces.clock_boost_mask_v1),
            yn(ifaces.vfp_curve_v1),
            yn(ifaces.vfp_curve_v3),
            yn(ifaces.clock_boost_table_v2_get),
            yn(ifaces.clock_boost_table_v2_set),
            yn(ifaces.clock_boost_lock_v2_get),
            yn(ifaces.clock_boost_lock_v2_set),
        ));
    } else if let Some(err) = &report.nvapi_error {
        lines.push(format!("NVAPI: unavailable ({err})"));
    }
    for g in &report.gpus {
        let support = if g.supported {
            "supported"
        } else {
            "read-only / unsupported"
        };
        lines.push(format!(
            "GPU {}: {} ({}, {}, PCI {})",
            g.index, g.model, g.pci_id, support, g.pci
        ));
        lines.push(format!(
            "  Core voltage: {}",
            match (g.core_voltage_mv, &g.core_voltage_error) {
                (Some(v), _) => format!("{v} mV (NVAPI)"),
                (None, Some(e)) => format!("n/a ({e})"),
                (None, None) => "n/a".into(),
            }
        ));
        lines.push(format!(
            "  P-state: {}",
            g.pstate
                .filter(|&p| p < 16)
                .map_or_else(|| "n/a".into(), |p| format!("P{p}"))
        ));
        lines.push(format!(
            "  Power limit: {}",
            g.power_limit_mw.map_or_else(
                || "n/a".into(),
                |mw| format!("{} W", f64::from(mw) / 1000.0)
            )
        ));
        for (name, offset) in [("Core", &g.core_offset), ("Memory", &g.mem_offset)] {
            let text = offset.as_ref().map_or_else(
                || "n/a".into(),
                |o| {
                    format!(
                        "{:+} MHz (range {:+}..{:+} MHz)",
                        o.current, o.minimum, o.maximum
                    )
                },
            );
            lines.push(format!("  {name} VF offset: {text}"));
        }
        lines.push(format!(
            "  Graphics V/F lock: {}",
            match (g.vf_lock, &g.vf_lock_error) {
                (Some(l), _) => l.to_string(),
                (None, Some(e)) => format!("n/a ({e})"),
                (None, None) => "n/a".into(),
            }
        ));
        lines.push(format!(
            "  V/F curve grid: {} V1 points / {} editable V3 points",
            g.vf_point_count
                .map_or_else(|| "n/a".into(), |n| n.to_string()),
            g.editable_curve_points
                .map_or_else(|| "n/a".into(), |n| n.to_string()),
        ));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_cmp_hx_ids_map_to_expected_models() {
        assert_eq!(cmp_model_name(0x2189_10de), Some("CMP 30HX"));
        assert_eq!(cmp_model_name(0x1f0b_10de), Some("CMP 40HX"));
        assert_eq!(cmp_model_name(0x1e09_10de), Some("CMP 50HX"));
        assert_eq!(cmp_model_name(0x248a_10de), Some("CMP 70HX"));
        assert_eq!(cmp_model_name(0x220d_10de), Some("CMP 90HX"));
        assert_eq!(cmp_model_name(0x2082_10de), Some("CMP 170HX"));
        assert_eq!(cmp_model_name(0x20c2_10de), Some("CMP 170HX"));
        assert_eq!(cmp_model_name(0x2684_10de), None);
        assert_eq!(format_pci_id(0x1f0b_10de), "10de:1f0b");
    }
}
