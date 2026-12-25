// SPDX-License-Identifier: GPL-3.0-or-later
use eframe::egui::{Align2, Color32, FontId, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);
const LINE: Color32 = Color32::from_rgb(177, 240, 149);
const GRID: Color32 = Color32::from_rgb(59, 86, 73);

struct Sample {
    at: Instant,
    voltage_mv: Option<f64>,
    core_mhz: Option<u32>,
    power_mw: Option<u32>,
}

#[derive(Default)]
pub(crate) struct OperatingPointStats {
    pub count: usize,
    power_sum_mw: u64,
    power_count: usize,
}

impl OperatingPointStats {
    pub fn mean_watts(&self) -> Option<f64> {
        (self.power_count > 0).then_some((|| {
            self.power_sum_mw as f64 / self.power_count as f64 / 1000.
        })())
    }
}

#[derive(Default)]
pub struct History(VecDeque<Sample>);

impl History {
    pub fn push(
        &mut self,
        at: Instant,
        voltage_mv: Option<f64>,
        core_mhz: Option<u32>,
        power_mw: Option<u32>,
    ) {
        while self
            .0
            .front()
            .is_some_and(|s| at.duration_since(s.at) >= WINDOW)
        {
            self.0.pop_front();
        }
        self.0.push_back(Sample {
            at,
            voltage_mv,
            core_mhz,
            power_mw,
        });
    }

    fn recent(&self, now: Instant) -> impl Iterator<Item = &Sample> + Clone {
        self.0
            .iter()
            .filter(move |s| now.saturating_duration_since(s.at) < WINDOW)
    }

    pub fn operating_points(&self, now: Instant) -> BTreeMap<(u32, u32), OperatingPointStats> {
        let mut bins = BTreeMap::<_, OperatingPointStats>::new();
        for s in self.recent(now) {
            if let (Some(mv), Some(mhz)) = (s.voltage_mv, s.core_mhz) {
                let uv = (mv * 1000.).round();
                if !(1.0..=f64::from(u32::MAX)).contains(&uv) || mhz == 0 {
                    continue;
                }
                let uv = uv as u32;
                let bin = bins.entry((uv, mhz)).or_default();
                bin.count += 1;
                if let Some(mw) = s.power_mw {
                    bin.power_sum_mw += u64::from(mw);
                    bin.power_count += 1;
                }
            }
        }
        bins
    }

    pub fn chart(&self, ui: &mut Ui) {
        let now = Instant::now();
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 82.0), Sense::hover());
        let plot = Rect::from_min_max(area.min + vec2(2.0, 7.0), area.max - vec2(38.0, 7.0));
        if !plot.is_positive() {
            return;
        }
        let recent = self.recent(now);
        let values = recent.clone().filter_map(|s| s.voltage_mv);
        let bounds = values
            .clone()
            .reduce(f64::min)
            .zip(values.reduce(f64::max))
            .map(|(min, max)| {
                (
                    ((min - 10.0) / 25.0).floor() * 25.0,
                    ((max + 10.0) / 25.0).ceil() * 25.0,
                )
            });
        let p = ui.painter();
        for ratio in [0.0, 0.5, 1.0] {
            let y = plot.bottom() - plot.height() * ratio;
            p.line_segment(
                [pos2(plot.left(), y), pos2(plot.right(), y)],
                Stroke::new(0.8_f32, GRID),
            );
            if let Some((lo, hi)) = bounds {
                p.text(
                    pos2(plot.right() + 7.0, y),
                    Align2::LEFT_CENTER,
                    format!("{:.0}", lo + (hi - lo) * f64::from(ratio)),
                    FontId::monospace(10.0),
                    Color32::from_rgb(183, 204, 190),
                );
            }
        }
        let Some((lo, hi)) = bounds else {
            return;
        };
        let mut last = None;
        for s in recent {
            let t = s.at;
            let Some(value) = s.voltage_mv else {
                last = None;
                continue;
            };
            let x = plot.right()
                - plot.width() * now.duration_since(t).as_secs_f32() / WINDOW.as_secs_f32();
            let y = plot.bottom() - plot.height() * ((value - lo) / (hi - lo)) as f32;
            let point = pos2(x, y);
            if let Some((prev, when)) = last
                && t.duration_since(when) < Duration::from_secs(3)
            {
                p.line_segment([prev, point], Stroke::new(2.0_f32, LINE));
            }
            last = Some((point, t));
        }
        if let Some((end, _)) = last {
            p.circle_filled(end, 2.8, LINE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_groups_exact_pairs_over_the_last_minute_and_averages_available_power() {
        let t = Instant::now();
        let mut h = History::default();
        h.push(t, Some(725.), Some(1350), Some(184000));
        let now = t + WINDOW;
        h.push(
            now - Duration::from_secs(5),
            Some(718.75),
            Some(1350),
            Some(91000),
        );
        h.push(now - Duration::from_secs(4), Some(718.75), Some(1350), None);
        h.push(
            now - Duration::from_secs(3),
            Some(718.75),
            Some(1350),
            Some(93000),
        );
        h.push(now - Duration::from_secs(2), Some(718.75), Some(1365), None);
        h.push(now - Duration::from_secs(1), None, Some(1350), Some(90000));
        h.push(now, Some(731.25), None, Some(90000));
        let bins = h.operating_points(now);
        assert_eq!(bins.len(), 2);
        assert_eq!(bins.values().map(|b| b.count).sum::<usize>(), 4);
        assert_eq!(bins[&(718750, 1350)].count, 3);
        assert_eq!(bins[&(718750, 1350)].mean_watts(), Some(92.));
        assert_eq!(bins[&(718750, 1365)].mean_watts(), None);
        assert!(h.operating_points(now + WINDOW).is_empty());
    }
}
