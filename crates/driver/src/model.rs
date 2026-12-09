// SPDX-License-Identifier: GPL-3.0-or-later
use serde::{Deserialize, Serialize};
pub const LABELS: [&str; 5] = [
    "Power limit",
    "Core offset",
    "Memory offset",
    "Minimum clock",
    "Maximum clock",
];

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core_offset: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_offset: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_min: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_max: Option<i32>,
}

impl Settings {
    pub fn values(&self) -> [Option<i32>; 5] {
        [
            self.power_w,
            self.core_offset,
            self.mem_offset,
            self.clock_min,
            self.clock_max,
        ]
    }

    pub fn from_values(
        [power_w, core_offset, mem_offset, clock_min, clock_max]: [Option<i32>; 5],
    ) -> Self {
        Self {
            power_w,
            core_offset,
            mem_offset,
            clock_min,
            clock_max,
        }
    }

    pub fn validate(&self, gpu: &Gpu) -> Result<(), String> {
        if self == &Self::default() {
            return Err("Select a profile or enter a setting.".into());
        }
        for ((value, range), name) in self.values().into_iter().zip(gpu.ranges()).zip(LABELS) {
            if let Some(value) = value {
                let [lo, hi] =
                    range.ok_or_else(|| format!("{name} is unavailable on this card."))?;
                if !(lo..=hi).contains(&value) {
                    return Err(format!("{name} must be between {lo} and {hi}."));
                }
            }
        }
        if let (Some(lo), Some(hi)) = (self.clock_min, self.clock_max)
            && lo > hi
        {
            return Err("Minimum clock exceeds maximum clock.".into());
        }
        Ok(())
    }

    pub fn preview(&self, gpu: &Gpu) -> String {
        let mut changes: Vec<String> = self.values()[..3]
            .iter()
            .zip(LABELS)
            .enumerate()
            .filter_map(|(i, (value, label))| {
                value.map(|v| {
                    if i == 0 {
                        format!("{label} {v} W")
                    } else {
                        format!("{label} {v:+} MHz")
                    }
                })
            })
            .collect();
        if let Some([lo, hi]) = gpu.clock_range
            && (self.clock_min.is_some() || self.clock_max.is_some())
        {
            changes.push(format!(
                "Clock lock {}–{} MHz",
                self.clock_min.unwrap_or(lo),
                self.clock_max.unwrap_or(hi)
            ));
        } else {
            changes.push("Release clock lock".into());
        }
        changes.join("  ·  ")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Offset {
    pub current: i32,
    pub minimum: i32,
    pub maximum: i32,
}

fn default_model() -> String {
    "CMP 40HX".into()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Gpu {
    pub index: u32,
    pub pci: String,
    #[serde(default = "default_model")]
    pub model: String,
    pub pstate: Option<u32>,
    pub draw_mw: Option<u32>,
    pub temperature_c: Option<u32>,
    #[serde(default)]
    pub fan_percent: Option<u32>,
    #[serde(default)]
    pub gpu_util_percent: Option<u32>,
    #[serde(default)]
    pub mem_util_percent: Option<u32>,
    #[serde(default)]
    pub throttle_reasons: Option<u64>,
    pub limit_mw: Option<u32>,
    pub factory_mw: Option<u32>,
    pub core_mhz: Option<u32>,
    pub mem_mhz: Option<u32>,
    pub voltage_mv: Option<f64>,
    pub voltage_source: String,
    #[serde(default)]
    pub vf_lock: Option<crate::VfLock>,
    #[serde(skip)]
    pub vf_points: Vec<crate::VfPoint>,
    #[serde(skip)]
    pub editor_points: Option<Result<Vec<crate::CurvePoint>, String>>,
    #[serde(skip)]
    pub table_setter: bool,
    #[serde(skip)]
    pub curve_sampled_at: Option<std::time::Instant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vf_error: Option<String>,
    #[serde(default)]
    pub vf_writable: bool,
    pub power_range_mw: Option<[i32; 2]>,
    pub clock_range: Option<[i32; 2]>,
    pub core_offset: Option<Offset>,
    pub mem_offset: Option<Offset>,
}

impl Gpu {
    pub fn ranges(&self) -> [Option<[i32; 2]>; 5] {
        [
            self.power_range_mw
                .map(|[lo, hi]| [lo / 1000 + i32::from(lo % 1000 > 0), hi / 1000]),
            self.core_offset.as_ref().map(|o| [o.minimum, o.maximum]),
            self.mem_offset.as_ref().map(|o| [o.minimum, o.maximum]),
            self.clock_range,
            self.clock_range,
        ]
    }

    pub fn active_throttle_labels(&self) -> Vec<&'static str> {
        self.throttle_reasons
            .map(throttle_reason_labels)
            .unwrap_or_default()
    }
}

/// Decode NVML `nvmlClocksEventReason*` / `nvmlClocksThrottleReason*` bitmasks
/// into short human-readable labels, excluding `GpuIdle` unless it is the only flag.
pub fn throttle_reason_labels(mask: u64) -> Vec<&'static str> {
    const REASONS: [(u64, &str); 8] = [
        (0x0000_0000_0000_0004, "Power cap"),
        (0x0000_0000_0000_0020, "SW thermal"),
        (0x0000_0000_0000_0040, "HW thermal"),
        (0x0000_0000_0000_0008, "HW slowdown"),
        (0x0000_0000_0000_0080, "Power brake"),
        (0x0000_0000_0000_0002, "App clocks"),
        (0x0000_0000_0000_0010, "Sync boost"),
        (0x0000_0000_0000_0100, "Display clock"),
    ];
    let mut labels: Vec<&'static str> = REASONS
        .iter()
        .filter_map(|&(bit, label)| (mask & bit != 0).then_some(label))
        .collect();
    if labels.is_empty() && mask & 0x1 != 0 {
        labels.push("Idle");
    }
    labels
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub index: u32,
    pub pci: String,
    // A reset must explicitly supply null. A missing field is a malformed request.
    #[serde(deserialize_with = "Option::deserialize")]
    pub settings: Option<Settings>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VfRequest {
    pub index: u32,
    pub pci: String,
    pub vf_lock: crate::VfLock,
    pub expected_khz: Option<u32>,
}

// Keep the existing settings/reset message compatible. A V/F request cannot
// also carry settings or accidentally deserialize as a factory reset.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum WriteRequest {
    Settings(Request),
    Vf(VfRequest),
    Curve(crate::CurveRequest),
    Named(crate::NamedRequest),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn form_uses_device_ranges_and_preserves_omitted_fields() {
        let gpu:Gpu = serde_json::from_str(r#"{"index":0,"pci":"example","voltage_source":"unavailable","power_range_mw":[110100,220000],"clock_range":[300,2100],"core_offset":{"current":0,"minimum":-100,"maximum":200}}"#).unwrap();
        let mut edit = Settings {
            power_w: Some(110),
            ..Default::default()
        };
        assert!(edit.validate(&gpu).is_err());
        edit.power_w = Some(111);
        edit.clock_max = Some(1500);
        assert!(edit.validate(&gpu).is_ok());
        assert!(edit.preview(&gpu).contains("300–1500"));
        edit.mem_offset = Some(0);
        assert!(edit.validate(&gpu).is_err());
        edit.mem_offset = None;
        edit.clock_min = Some(1600);
        assert!(edit.validate(&gpu).is_err());
    }

    #[test]
    fn throttle_reason_labels_decode_active_limits_and_idle() {
        assert!(throttle_reason_labels(0).is_empty());
        assert_eq!(throttle_reason_labels(0x1), ["Idle"]);
        assert_eq!(
            throttle_reason_labels(0x1 | 0x4 | 0x20),
            ["Power cap", "SW thermal"]
        );
        assert_eq!(
            throttle_reason_labels(0x40 | 0x80),
            ["HW thermal", "Power brake"]
        );
    }
}
