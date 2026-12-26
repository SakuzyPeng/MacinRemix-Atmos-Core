//! Stereo evidence, independent of ADM placement. A positive lag always
//! means the R channel leads (the delayed channel is L).
use crate::decompose::Cov;
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};
use rustfft::{Fft, FftPlanner, num_complex::Complex64 as Z};
use serde::Serialize;
use std::{f64::consts::TAU, sync::Arc};

const SHORT: usize = 1024;
const LONG: usize = 4096;
fn delay_limit(rate: u32) -> i32 {
    io::ms_frames(1., rate) as i32
}
const EDGES: [usize; 9] = [20, 150, 300, 600, 1200, 2400, 4800, 9600, 20000];

#[derive(Debug, Serialize)]
pub struct Band {
    pub hz: [usize; 2],
    pub right_minus_left_db: Option<f64>,
    pub phase_lr_rad: Option<f64>,
    pub aligned_coherence: Option<f64>,
}
#[derive(Debug, Serialize)]
pub struct Cues {
    pub right_lead_samples: Option<f64>,
    pub right_minus_left_db: Option<f64>,
    pub aligned_correlation: Option<f64>,
    pub phase_agreement: Option<f64>,
    pub delay_confidence: f64,
    pub reason: Option<&'static str>,
    pub bands: Vec<Band>,
    #[serde(skip)]
    pub energy: f64,
    pub level_pan: Option<f64>,
    pub zero_lag_correlation: Option<f64>,
}

fn level(l: f64, r: f64) -> Option<f64> {
    (l.min(r) > 1e-24).then(|| 10. * (r / l).log10())
}
fn phase(k: usize, n: usize, delay: f64) -> Z {
    Z::from_polar(1., TAU * k as f64 * delay / n as f64)
}
fn bounds(hz: usize, n: usize, rate: u32) -> usize {
    (hz * n).div_ceil(rate as usize)
}

/// A zero-padded cross spectrum gives linear correlation at the edges.
/// Reuse FFT plans throughout a scan; keep only the current window.
struct Meter {
    fft: Arc<dyn Fft<f64>>,
    inv: Arc<dyn Fft<f64>>,
}
impl Meter {
    fn new(size: usize) -> Self {
        let mut p = FftPlanner::new();
        Self {
            fft: p.plan_fft_forward(size * 2),
            inv: p.plan_fft_inverse(size * 2),
        }
    }
    fn read(&self, a: &Audio, start: isize, attack: bool) -> Cues {
        let n = self.fft.len();
        let mut channels = [vec![Z::default(); n], vec![Z::default(); n]];
        let mut full = Cov::default();
        for i in 0..n / 2 {
            let t = (start + i as isize) as usize;
            // Retain the leading edge on triggered windows.
            let w = if attack {
                1.
            } else {
                (TAU * i as f64 / n as f64).sin()
            };
            for (dst, src) in channels.iter_mut().zip(&a.data) {
                dst[i].re = w * f64::from(src.get(t).copied().unwrap_or(0.));
            }
            full.add([channels[0][i], channels[1][i]]);
        }
        let [mut l, mut r] = channels;
        self.fft.process(&mut l);
        self.fft.process(&mut r);
        let energy = full.l + full.r;
        let zero_corr = full.b.re / (full.l * full.r).sqrt().max(1e-30);
        let limit = delay_limit(a.rate);
        let range = bounds(150, n, a.rate)..bounds(6000, n, a.rate);
        let mut power = Cov::default();
        let mut peak = 0f64;
        let mut fft_power = 0.;
        let mut fft_peak = 0f64;
        for k in 1..n / 2 {
            let e = l[k].norm_sqr() + r[k].norm_sqr();
            fft_power += e;
            fft_peak = fft_peak.max(e);
            if range.contains(&k) {
                power.add([l[k], r[k]]);
                peak = peak.max(l[k].norm() * r[k].norm());
            }
        }
        let common = (power.l * power.r).sqrt();
        let mut out = Cues {
            right_lead_samples: None,
            right_minus_left_db: level(full.l, full.r),
            aligned_correlation: None,
            phase_agreement: None,
            delay_confidence: 0.,
            reason: None,
            bands: vec![],
            energy,
            level_pan: (energy >= 1e-12).then(|| {
                std::f64::consts::FRAC_2_PI * 2. * full.r.sqrt().atan2(full.l.sqrt()) - 1.
            }),
            zero_lag_correlation: (full.l.min(full.r) > 1e-24).then_some(zero_corr.clamp(-1., 1.)),
        };
        out.reason = if energy < 1e-12 {
            Some("silent")
        } else if full.r.min(full.l) < energy * 1e-6 {
            Some("weak_channel")
        } else if common < 1e-8 * fft_power || peak < 1e-20 {
            Some("no_common_band")
        } else if fft_power < 4. * fft_peak {
            Some("narrowband")
        } else if zero_corr < -0.95 {
            Some("inverted")
        } else {
            None
        };
        if out.reason.is_none() {
            // Blend normalized correlation, partial whitening and GCC-PHAT.
            // A relative floor prevents silent bins from voting for a delay.
            let mut cross = vec![Z::default(); n];
            let mut weights = [0.; 2];
            for k in range.clone() {
                cross[k] = l[k] * r[k].conj();
                let mag = cross[k].norm();
                let den = mag + peak * 1e-5;
                weights[0] += mag / den.sqrt();
                weights[1] += mag / den;
            }
            for z in &mut cross[range.clone()] {
                let den = z.norm() + peak * 1e-5;
                *z *= 0.32 / common + 0.56 / (weights[0] * den.sqrt()) + 0.12 / (weights[1] * den);
            }
            self.inv.process(&mut cross);
            let at = |d: i32| cross[d.rem_euclid(n as i32) as usize].re;
            let best = (-limit..=limit)
                .max_by(|&i, &j| at(i).total_cmp(&at(j)))
                .unwrap();
            let rival = (-limit..=limit)
                .filter(|&i| (i - best).abs() >= 9)
                .map(at)
                .fold(0., f64::max);
            let v = at(best);
            let d = best as f64
                + ((at(best + 1) - at(best - 1))
                    / (2. * (2. * v - at(best - 1) - at(best + 1)).max(1e-20)))
                .clamp(-0.5, 0.5);
            let mut aligned = 0.;
            let mut agreement = 0.;
            for k in range {
                let z = l[k] * r[k].conj();
                let projected = (z * phase(k, n, d)).re;
                aligned += projected;
                agreement += projected / (z.norm() + peak * 1e-5).sqrt();
            }
            let corr = (aligned / common).clamp(-1., 1.);
            let agree = (agreement / weights[0]).clamp(-1., 1.);
            out.phase_agreement = Some(agree);
            out.aligned_correlation = Some(corr);
            let margin = (v - rival) / v.max(1e-10);
            out.reason = if best.abs() == limit {
                Some("search_boundary")
            } else if corr < 0.4 || agree < 0.32 || v < 0.36 {
                Some("incoherent")
            } else if margin < 0.08 {
                Some("ambiguous_peak")
            } else {
                None
            };
            if out.reason.is_none() {
                out.right_lead_samples = Some(if d.abs() < 0.05 { 0. } else { d });
                out.delay_confidence = (v * (margin / 0.35).min(1.)).clamp(0., 1.);
            }
        }
        for pair in EDGES.windows(2) {
            let mut band = Cov::default();
            let mut aligned = 0.;
            for k in bounds(pair[0], n, a.rate)..bounds(pair[1], n, a.rate) {
                band.add([l[k], r[k]]);
                if let Some(d) = out.right_lead_samples {
                    aligned += (l[k] * r[k].conj() * phase(k, n, d)).re;
                }
            }
            let valid = band.l.min(band.r) > (fft_power * 1e-10).max(1e-24);
            out.bands.push(Band {
                hz: [pair[0], pair[1]],
                right_minus_left_db: level(band.l, band.r).filter(|_| valid),
                phase_lr_rad: (valid && band.b.norm_sqr() > 1e-24).then(|| band.b.arg()),
                aligned_coherence: out
                    .right_lead_samples
                    .filter(|_| valid)
                    .map(|_| (aligned / (band.l * band.r).sqrt()).clamp(-1., 1.)),
            });
        }
        out
    }
}

/// Short onset window or sustained window centred on the absolute sample.
pub fn measure(a: &Audio, sample: usize, attack: bool) -> Result<Cues> {
    a.project_stereo()?;
    ensure!(sample < a.frames(), "sample outside input");
    let (size, before) = if attack {
        (SHORT, io::ms_frames(2., a.rate))
    } else {
        (LONG, LONG / 2)
    };
    Ok(Meter::new(size).read(a, sample as isize - before as isize, attack))
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn noise(n: usize) -> Vec<f32> {
        let mut state = 97u32;
        (0..n)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                state as i32 as f32 / 2147483648.
            })
            .collect()
    }
    #[test]
    fn signed_delay_and_phase() -> Result<()> {
        let x = noise(9000);
        for lag in [0, 1, 12, 33, 44] {
            let mut a = Audio::new(vec![
                x[..8000].to_vec(),
                x[lag..lag + 8000].iter().map(|v| 0.6 * v).collect(),
            ]);
            for sign in [1., -1.] {
                for attack in [true, false] {
                    let c = measure(&a, 2000, attack)?;
                    assert!(
                        (c.right_lead_samples.unwrap() - sign * lag as f64).abs() < 1.,
                        "{c:?}"
                    );
                    assert!(
                        (c.right_minus_left_db.unwrap() + sign * 4.437).abs() < 0.2,
                        "{c:?}"
                    );
                    assert!(
                        c.delay_confidence > 0.8 && c.bands[5].aligned_coherence.unwrap() > 0.9
                    );
                }
                a.data.swap(0, 1);
            }
        }
        Ok(())
    }
    #[test]
    fn uncertain_lags_are_not_zero() -> Result<()> {
        let x = noise(12000);
        let tone: Vec<_> = (0..6000)
            .map(|i| (TAU * i as f64 / 48.).sin() as f32)
            .collect();
        for a in [
            vec![vec![0.; 6000]; 2],
            vec![x[..6000].to_vec(), vec![0.; 6000]],
            vec![x[..6000].to_vec(), x[6000..].to_vec()],
            vec![x[..6000].to_vec(), x[..6000].iter().map(|v| -v).collect()],
            vec![tone; 2],
        ] {
            for attack in [false, true] {
                let c = measure(&Audio::new(a.clone()), 2300, attack)?;
                assert!(c.right_lead_samples.is_none(), "{c:?}");
                assert!(c.reason.is_some());
            }
        }
        Ok(())
    }
}

mod scan;
pub use scan::report;

mod track;
pub use track::estimate;

mod extract;
pub use extract::{Extraction, extract, extract_routed, selection_fade};
