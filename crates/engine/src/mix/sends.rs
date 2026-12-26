//! Read-only observation of contributions at the LFE summing point. These
//! diagnostics must stay out of the processing record bound into v2 recipes.
use anyhow::Result;
use mr_analysis::bands::SendBand;
use mr_dsp::process::low;
use mr_spec::{
    scene::{Scene, Send},
    spatial::BassRoute,
};
use serde_json::Value;
use std::ops::Range;

pub(super) fn active(t: &Send) -> bool {
    t.db.is_some() || t.levels.iter().any(|p| p.db.is_some())
}

fn complementary(t: &Send) -> bool {
    matches!(
        t.crossover_mode.as_deref(),
        Some("lr4_complementary" | "linear_phase")
    ) && t.crossover.is_some()
        && active(t)
}

fn lr4(t: &Send) -> bool {
    t.crossover_mode.as_deref() == Some("lr4_complementary") && active(t)
}

pub(super) struct Probe<'a> {
    range: Range<usize>,
    rate: u32,
    lowpass: f64,
    legacy: bool,
    presence: &'a [f32],
    crossed: Vec<(String, String, f64, SendBand)>,
    direct: Vec<(String, SendBand)>,
}

impl<'a> Probe<'a> {
    pub(super) fn new(s: &Scene, range: Range<usize>, presence: &'a [f32]) -> Option<Self> {
        let l = &s.low_end;
        let legacy = s.replay_legacy_lfe_crossover;
        let has_crossed = if legacy {
            l.sends.iter().any(lr4)
        } else {
            l.sends.iter().any(complementary)
        };
        if l.mode == "off" || s.muted.iter().any(|k| k == "lfe") || !has_crossed {
            return None;
        }
        let direct = l.sends.iter().any(|t| t.crossover.is_none() && active(t))
            || s.spatial
                .iter()
                .flat_map(|g| &g.targets)
                .any(|t| matches!(t.bass, BassRoute::Send { .. }));
        direct.then(|| Self {
            range,
            rate: s.sample_rate,
            lowpass: l.lowpass,
            legacy,
            presence,
            crossed: vec![],
            direct: vec![],
        })
    }

    pub(super) fn record(
        &mut self,
        source: &str,
        crossover: Option<(&str, f64)>,
        sample: impl Fn(usize) -> f32,
    ) -> Result<()> {
        let needs_bus_lowpass = !self.legacy && crossover.is_none_or(|(_, hz)| hz > self.lowpass);
        let band = if needs_bus_lowpass {
            let start = self.range.start.saturating_sub(self.rate as usize / 2);
            let raw: Vec<f32> = (start..self.range.end).map(&sample).collect();
            let filtered = low(self.rate, &raw, self.lowpass)?;
            let offset = self.range.start - start;
            SendBand::measure(self.rate, self.range.len(), |j| {
                self.presence[self.range.start + j] * filtered[offset + j]
            })?
        } else {
            SendBand::measure(self.rate, self.range.len(), |j| {
                let i = self.range.start + j;
                self.presence[i] * sample(i)
            })?
        };
        if let Some((mode, hz)) = crossover {
            self.crossed.push((source.into(), mode.into(), hz, band));
        } else {
            self.direct.push((source.into(), band));
        }
        Ok(())
    }

    pub(super) fn warnings(&self) -> Vec<Value> {
        let mut warnings = vec![];
        for (source, mode, hz, a) in &self.crossed {
            for (send, b) in &self.direct {
                if let Some(mut v) = a.compare(b) {
                    if !self.legacy {
                        let cancels = v["complete_cancellation"] == true
                            || v["sum_delta_db"].as_f64().is_some_and(|db| db < -0.5);
                        if !cancels {
                            continue;
                        }
                    }
                    v["code"] = "lfe_mixed_send_phase".into();
                    v["crossover_source"] = source.as_str().into();
                    v["crossover_mode"] = mode.as_str().into();
                    if mode == "lr4_complementary" {
                        v["lr4_source"] = source.as_str().into();
                    }
                    v["crossover_hz"] = (*hz).into();
                    v["send_source"] = send.as_str().into();
                    v["interval"] = [self.range.start, self.range.end].into();
                    v["sample_rate"] = self.rate.into();
                    warnings.push(v);
                }
            }
        }
        warnings
    }
}
