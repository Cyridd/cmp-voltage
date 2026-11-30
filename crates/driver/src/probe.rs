// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    Target,
    nvml::{CORE, MEM, Metric, Nvml},
    voltage::Nvapi,
};

fn reading(value: Result<String, String>) -> String {
    value.unwrap_or_else(|reason| format!("n/a ({reason})"))
}

/// Read each control independently: a board can provide voltage even when a
/// different NVML query is unsupported or restricted by the driver.
pub fn probe(target: Target<'_>) -> Result<String, String> {
    let nvml = Nvml::open()?;
    let version = reading(nvml.driver_version().map_err(String::from));
    let devices = nvml.enumerate()?;
    let selected: Vec<_> = devices
        .iter()
        .filter(|d| target.index.is_none_or(|i| d.index == i))
        .collect();
    if selected.is_empty() {
        return Err(format!(
            "NVIDIA driver {version}: no selected CMP 40HX (10de:1f0b)"
        ));
    }
    let nvapi = Nvapi::open();
    let mut lines = vec![format!("NVIDIA driver: {version} (NVML)")];
    for d in selected {
        if target.pci.is_some_and(|p| !p.eq_ignore_ascii_case(&d.pci)) {
            return Err("Selected GPU address changed".into());
        }
        lines.push(format!("GPU {}: NVIDIA CMP 40HX (10de:1f0b)", d.index));
        let voltage = nvapi
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|api| api.bind(d, &devices).and_then(|rail| api.millivolts(rail)));
        lines.push(format!(
            "  Core voltage: {}",
            reading(voltage.map(|v| format!("{v} mV (NVAPI)")))
        ));
        let state = nvml.scalar(d.h, Metric::State).map(|p| {
            if p < 16 {
                format!("P{p}")
            } else {
                "unknown".into()
            }
        });
        lines.push(format!(
            "  P-state: {}",
            reading(state.map_err(String::from))
        ));
        let power = nvml
            .scalar(d.h, Metric::Limit)
            .map(|mw| format!("{} W", f64::from(mw) / 1000.0));
        lines.push(format!(
            "  Power limit: {}",
            reading(power.map_err(String::from))
        ));
        for (name, domain) in [("Core", CORE), ("Memory", MEM)] {
            let offset = nvml
                .offset_spec(d.h, domain)
                .and_then(|spec| nvml.offset(d.h, domain, spec));
            let text = offset.map(|o| {
                format!(
                    "{:+} MHz (range {:+}..{:+} MHz)",
                    o.current, o.minimum, o.maximum
                )
            });
            lines.push(format!(
                "  {name} VF offset: {}",
                reading(text.map_err(String::from))
            ));
        }
    }
    Ok(lines.join("\n"))
}
