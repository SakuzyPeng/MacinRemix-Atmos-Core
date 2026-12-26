//! Numeric mastering decisions. No renderer or mutable scene is needed to
//! expand a saved sequence of gain reductions.
use anyhow::{Result, ensure};
use mr_analysis::peaks::BLOCK;
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct Dynamics {
    pub attack: usize,
    pub fast: usize,
    pub slow: usize,
    pub limit: f64,
}

impl Dynamics {
    pub fn envelope(self, frames: usize, blocks: &[(usize, f64)]) -> Result<Option<Vec<f32>>> {
        ensure!(
            (1..=100 * BLOCK).contains(&self.attack)
                && (1..=96000).contains(&self.fast)
                && (self.fast..=96000).contains(&self.slow)
                && (0.0..=12.).contains(&self.limit),
            "invalid limiter dynamics"
        );
        if blocks.is_empty() {
            return Ok(None);
        }
        let mut y = vec![1f32; frames];
        let attack: Vec<_> = (1..=self.attack)
            .map(|j| 0.5 + 0.5 * (PI * j as f64 / self.attack as f64).cos())
            .collect();
        let mut end = 0;
        for &(t, db) in blocks {
            ensure!(
                t >= end
                    && t < frames
                    && t.is_multiple_of(BLOCK)
                    && (0.0..=self.limit).contains(&db),
                "invalid true-peak envelope block"
            );
            end = (t + BLOCK).min(frames);
            let target = 10f64.powf(-db / 20.);
            for (v, &w) in y[..t].iter_mut().rev().zip(&attack) {
                *v = v.min((1. - (1. - target) * w) as f32);
            }
            y[t..end].fill(target as f32);
        }
        // Only actual overload (not lookahead) charges the slow follower.
        // Two identical followers differing only in release would always
        // select the slow one, even for a single narrow transient.
        let fast_decay = (-5. / self.fast as f64).exp();
        let slow_decay = (-5. / self.slow as f64).exp();
        let charge = (-1f64 / (12. * BLOCK as f64)).exp();
        let (mut fast, mut slow) = (0f64, 0f64);
        let mut next = blocks.iter().peekable();
        let mut hold = 0.;
        for (i, v) in y.iter_mut().enumerate() {
            if i.is_multiple_of(BLOCK) {
                hold = if let Some(&(_, db)) = next.next_if(|&&(t, _)| t == i) {
                    1. - 10f64.powf(-db / 20.)
                } else {
                    0.
                };
            }
            fast = (fast * fast_decay).max(hold);
            slow = if hold > slow {
                hold + (slow - hold) * charge
            } else {
                (slow * slow_decay).max(hold)
            };
            *v = v.min((1. - fast.max(slow)) as f32);
        }
        Ok(Some(y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_tracks_density_and_respects_bounds() -> Result<()> {
        let cfg = Dynamics {
            attack: 240,
            fast: 1200,
            slow: 7680,
            limit: 2.5,
        };
        let isolated = cfg.envelope(8192, &[(2880, 2.5)])?.unwrap();
        let dense = cfg
            .envelope(8192, &(0..=60).map(|i| (i * 48, 2.5)).collect::<Vec<_>>())?
            .unwrap();
        assert_eq!(isolated[2640], 1.);
        assert!(isolated[2760] < 1. && isolated[2760] > isolated[2880]);
        assert!(isolated[4128] > dense[4128] + 0.06);
        assert!(
            dense
                .iter()
                .all(|&x| x >= 10f32.powf(-2.5 / 20.) && x <= 1.)
        );
        assert!(cfg.envelope(49, &[(48, 2.5)])?.unwrap()[48] < 1.);
        assert!(cfg.envelope(48, &[(0, 1.), (0, 1.)]).is_err());
        assert!(cfg.envelope(48, &[(0, 2.51)]).is_err());
        assert!(Dynamics { limit: 0., ..cfg }.envelope(1, &[])?.is_none());
        Ok(())
    }
}

use crate::timing::Calibration;
use mr_analysis::peaks::Peak;
use std::collections::BTreeMap;

pub const ROUNDS: usize = 4;
const MARGIN: f64 = 0.15;

pub struct Solution {
    pub db: f64,
    frames: usize,
    limit: f64,
    ceiling: f64,
    reductions: Vec<f64>,
}

impl Solution {
    pub fn new(frames: usize, desired_db: f64, ceiling: f64, limit: f64) -> Result<Self> {
        ensure!(
            frames > 0
                && desired_db.is_finite()
                && (-48.0..=-1.).contains(&ceiling)
                && (0.0..=12.).contains(&limit),
            "invalid mastering request"
        );
        Ok(Self {
            db: desired_db,
            frames,
            limit,
            ceiling,
            reductions: vec![0.; frames.div_ceil(BLOCK)],
        })
    }

    pub fn blocks(&self) -> Vec<(usize, f64)> {
        self.reductions
            .iter()
            .enumerate()
            .filter(|(_, db)| **db > 0.)
            .map(|(i, &db)| (i * BLOCK, db))
            .collect()
    }

    // One call per measurement, never once per channel. Deduplicate before
    // adding to the previous pass, so coincident paths cannot stack cuts.
    pub fn correct(
        &mut self,
        paths: &BTreeMap<String, Vec<Peak>>,
        timing: &Calibration,
        offset: f64,
    ) -> f64 {
        let mut delta = vec![0f64; self.reductions.len()];
        let mut global = 0f64;
        for (path, trace) in paths {
            for p in trace {
                let Some(level) = p.dbtp() else { continue };
                let excess = level + offset - self.ceiling;
                if excess <= 0. {
                    continue;
                }
                let need = excess + MARGIN;
                if let Some(w) = timing.window(path, p.channel, p.sample, self.frames) {
                    for block in &mut delta[w.start / BLOCK..=(w.end - 1) / BLOCK] {
                        *block = block.max(need);
                    }
                } else {
                    // No reliable source interval for this peak (e.g. late
                    // room return). A local correction could hit the wrong note.
                    global = global.max(need);
                }
            }
        }
        for (old, more) in self.reductions.iter_mut().zip(delta) {
            let total = *old + more;
            global = global.max(total - self.limit);
            *old = total.min(self.limit);
        }
        self.db -= global;
        global
    }
}

#[cfg(test)]
mod solver_tests {
    use super::*;
    fn trace(t: usize, db: f64) -> Vec<Peak> {
        vec![Peak {
            sample: t,
            linear: 10f32.powf(db as f32 / 20.),
            ..Default::default()
        }]
    }
    #[test]
    fn retain_local_gain_and_pay_only_excess() -> Result<()> {
        let timing = Calibration {
            resources_sha256: String::new(),
            delays: BTreeMap::from([("ear".into(), vec![Some(255)])]),
        };
        let peaks = BTreeMap::from([
            ("ear".into(), trace(303, 2.5)),
            ("adm".into(), trace(48, 0.)),
        ]);
        for (limit, expected) in [(4., 0.), (2.5, 1.35), (0., 3.85)] {
            let mut s = Solution::new(192, 3., -1.2, limit)?;
            let change = s.correct(&peaks, &timing, 0.);
            assert!((change - expected).abs() < 1e-5);
            assert!((s.reductions[1] - limit.min(3.85)).abs() < 1e-5);
            let before = s.blocks();
            assert_eq!(s.correct(&peaks, &timing, -5.), 0.);
            assert_eq!(s.blocks(), before);
            assert!(
                s.correct(
                    &BTreeMap::from([("ear".into(), trace(550, 0.))]),
                    &timing,
                    0.
                ) > 1.3
            );
            assert_eq!(s.blocks(), before);
        }
        Ok(())
    }
}
