// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Target, nvml::Nvml, voltage::Nvapi};
use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroU32, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VfPoint {
    pub voltage_uv: NonZeroU32,
    pub clock_khz: u32,
}

impl fmt::Display for VfPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} mV · {} MHz",
            f64::from(self.voltage_uv.get()) / 1000.0,
            f64::from(self.clock_khz) / 1000.0
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VfLock {
    Auto,
    Manual(NonZeroU32),
}
impl VfLock {
    pub(crate) fn uv(self) -> u32 {
        match self {
            Self::Auto => 0,
            Self::Manual(uv) => uv.get(),
        }
    }
    pub(crate) fn from_uv(uv: u32) -> Self {
        NonZeroU32::new(uv).map_or(Self::Auto, Self::Manual)
    }
}
impl fmt::Display for VfLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("Auto"),
            Self::Manual(uv) => write!(f, "{} mV", f64::from(uv.get()) / 1000.0),
        }
    }
}
impl FromStr for VfLock {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if s.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        let err =
            || "Use auto or a positive voltage in mV with up to three decimal places.".to_string();
        let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
        if whole.is_empty()
            || s.ends_with('.')
            || fraction.len() > 3
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(err());
        }
        let frac = fraction
            .bytes()
            .fold(0u32, |v, b| v * 10 + u32::from(b - b'0'))
            * 10u32.pow(3 - fraction.len() as u32);
        whole
            .parse::<u32>()
            .ok()
            .and_then(|v| v.checked_mul(1000))
            .and_then(|v| v.checked_add(frac))
            .and_then(NonZeroU32::new)
            .map(Self::Manual)
            .ok_or_else(err)
    }
}

pub fn list_vf_points(target: Target<'_>) -> Result<String, String> {
    let nvml = Nvml::open()?;
    let devices = nvml.enumerate()?;
    let api = Nvapi::open()?;
    let mut lines = Vec::new();
    for d in &devices {
        if target.index.is_some_and(|i| i != d.index) {
            continue;
        }
        if target.pci.is_some_and(|p| !p.eq_ignore_ascii_case(&d.pci)) {
            return Err("Selected GPU address changed".into());
        }
        let rail = api.bind(d, &devices)?;
        let state = api.vf_lock(rail)?;
        lines.push(format!("GPU {}: graphics V/F point: {state}", d.index));
        for point in api.vf_points(rail)? {
            lines.push(format!("  {point}"));
        }
    }
    if lines.is_empty() {
        return Err("No selected CMP HX GPU".into());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_voltage_is_exact_in_microvolts() {
        for (s, uv) in [
            ("auto", 0),
            ("725", 725000),
            ("718.75", 718750),
            ("0.001", 1),
        ] {
            assert_eq!(s.parse::<VfLock>().unwrap().uv(), uv);
        }
        for s in ["0", "-25", "NaN", "725.0001", "1e3", "725.", "4294968"] {
            assert!(s.parse::<VfLock>().is_err());
        }
    }
}
