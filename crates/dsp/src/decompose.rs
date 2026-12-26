//! Half-overlap WOLA on a shared stereo clock. Each time/frequency bin has
//! only one covariance solve regardless of how many sources are selected.
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};
use rustfft::{Fft, FftPlanner, num_complex::Complex64 as Z};
use std::{collections::VecDeque, f64::consts::PI};
pub(crate) const N: usize = 4096;
pub(crate) const H: usize = N / 2;
pub(crate) type Pair = [Z; 2];
type Frame = Vec<Vec<Pair>>;
pub use mr_spec::scene::{METHODS, TRANSIENT_WIENER};
mod hpss;

pub fn hpss_settings() -> serde_json::Value {
    hpss::settings()
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Cov {
    pub l: f64,
    pub r: f64,
    pub b: Z,
}
impl Cov {
    pub(crate) fn add(&mut self, v: Pair) {
        self.l += v[0].norm_sqr();
        self.r += v[1].norm_sqr();
        self.b += v[0] * v[1].conj()
    }
    fn mul(self, v: Pair) -> Pair {
        [
            self.l * v[0] + self.b * v[1],
            self.b.conj() * v[0] + self.r * v[1],
        ]
    }
}
pub(crate) fn window() -> Vec<f64> {
    sine_window(N)
}
fn sine_window(size: usize) -> Vec<f64> {
    (0..size)
        .map(|i| (PI * i as f64 / size as f64).sin())
        .collect()
}
pub(crate) fn stft(a: &Audio, start: usize, w: &[f64], f: &dyn Fft<f64>) -> Vec<Pair> {
    stft_centered(a, start * (w.len() / 2), w, f, 0..a.frames())
}
pub(crate) fn stft_centered(
    a: &Audio,
    center: usize,
    w: &[f64],
    f: &dyn Fft<f64>,
    span: std::ops::Range<usize>,
) -> Vec<Pair> {
    let size = w.len();
    let hop = size / 2;
    let mut y = vec![[Z::default(); 2]; hop + 1];
    let mut buf = vec![Z::default(); size];
    for (c, x) in a.data.iter().enumerate() {
        for i in 0..size {
            let t = center + i;
            buf[i] = Z::from(if t >= hop && span.contains(&(t - hop)) {
                w[i] * f64::from(x[t - hop])
            } else {
                0.
            })
        }
        f.process(&mut buf);
        for (p, b) in y.iter_mut().zip(&buf) {
            p[c] = *b
        }
    }
    y
}
pub(crate) fn pow(v: Pair) -> f64 {
    v[0].norm_sqr() + v[1].norm_sqr()
}
fn analyze(a: &Audio, s: &[Audio], frame: usize, w: &[f64], f: &dyn Fft<f64>) -> Frame {
    let mut row = Vec::with_capacity(s.len() + 2);
    row.push(stft(a, frame, w, f));
    let mut residue = row[0].clone();
    for p in s {
        let v = stft(p, frame, w, f);
        for (r, x) in residue.iter_mut().zip(&v) {
            r[0] -= x[0];
            r[1] -= x[1];
        }
        row.push(v)
    }
    row.push(residue);
    row
}
pub struct Split {
    pub stems: Vec<Audio>,
    pub residual: Audio,
    pub error: f64,
}
fn cosine(f: f64, lo: f64, hi: f64) -> f64 {
    0.5 - 0.5 * (PI * ((f - lo) / (hi - lo)).clamp(0., 1.)).cos()
}
// Only final object estimates receive the 19–20 kHz taper. The intermediate
// HPSS branches must retain all bands for the two covariance solves.
fn overlap_add<T: AsMut<[f64]>>(
    s: &[Pair],
    t: usize,
    w: &[f64],
    inv: &dyn Fft<f64>,
    buf: &mut [Z],
    y: &mut [T],
    taper_rate: Option<u32>,
) {
    let size = w.len();
    let hop = size / 2;
    for (c, x) in y.iter_mut().enumerate() {
        for k in 0..=hop {
            buf[k] = if let Some(rate) = taper_rate {
                let hz = k as f64 * rate as f64 / size as f64;
                s[k][c] * (1. - cosine(hz, 19000., 20000.))
            } else {
                s[k][c]
            };
            if k > 0 && k < hop {
                buf[size - k] = buf[k].conj()
            }
        }
        inv.process(buf);
        let x = x.as_mut();
        for i in 0..size {
            let j = t * hop + i;
            if j >= hop && j - hop < x.len() {
                x[j - hop] += buf[i].re * w[i] / size as f64
            }
        }
    }
}

fn accumulate(
    a: &Audio,
    priors: &[Audio],
    method: &str,
    size: usize,
    sums: &mut [Vec<Vec<f64>>],
) -> Result<()> {
    let _prof =
        io::profile::enabled().then(|| io::profile::span(format!("decompose:accumulate:{size}")));
    let hop = size / 2;
    let n = a.frames();
    let count = priors.len();
    let w = sine_window(size);
    let mut plan = FftPlanner::new();
    let f = plan.plan_fft_forward(size);
    let inv = plan.plan_fft_inverse(size);
    // Assign disjoint, hop-aligned sample ranges. A boundary frame is
    // evaluated by both neighbours, but each sample is written exactly once
    // per contributing frame, in the original frame and pass order.
    let hops = n.div_ceil(hop);
    let scratch = (count + 2).saturating_mul((hop + 1) * size_of::<Pair>() * 7);
    let plan = io::parallel::Plan::cpu(hops.div_ceil(16), n, scratch);
    let width = hops.div_ceil(plan.jobs()) * hop;
    let mut ranges = (0..n)
        .step_by(width)
        .map(|offset| (offset / hop, Vec::with_capacity(count)))
        .collect::<Vec<_>>();
    for pair in sums {
        let [left, right] = pair.as_mut_slice() else {
            unreachable!()
        };
        let chunks = left.chunks_mut(width).zip(right.chunks_mut(width));
        for ((_, parts), (l, r)) in ranges.iter_mut().zip(chunks) {
            parts.push([l, r]);
        }
    }
    plan.map("decompose:windows", ranges, |(start, mut sums)| {
        let frames = n.div_ceil(hop) + 1;
        let mut ring = VecDeque::new();
        let mut base = start.saturating_sub(2);
        let mut spec = vec![vec![[Z::default(); 2]; hop + 1]; count];
        let mut buf = vec![Z::default(); size];
        let mut cov = vec![Cov::default(); count + 1];
        let end = start + sums[0][0].len().div_ceil(hop);
        for t in start..=end {
            io::check()?;
            while base + ring.len() < frames.min(t + 3) {
                ring.push_back(analyze(a, priors, base + ring.len(), &w, f.as_ref()))
            }
            let row = &ring[t - base];
            for k in 0..=hop {
                let x = row[0][k];
                let e = row[count + 1][k];
                if method == METHODS[2] {
                    cov.fill(Cov::default());
                    for y in t..t + 5 {
                        let z = &ring[y.saturating_sub(2).min(frames - 1) - base];
                        for j in k..k + 3 {
                            let h = j.saturating_sub(1).min(hop);
                            for (c, v) in cov.iter_mut().zip(&z[1..]) {
                                c.add(v[h])
                            }
                        }
                    }
                    let mut m = Cov::default();
                    for c in &cov {
                        m.l += c.l;
                        m.r += c.r;
                        m.b += c.b
                    }
                    let lambda = 1e-4 * (m.l + m.r) + 15e-12;
                    m.l += lambda;
                    m.r += lambda;
                    let det = m.l * m.r - m.b.norm_sqr();
                    ensure!(
                        det > 0. && det.is_finite(),
                        "singular covariance at frame {t} bin {k}"
                    );
                    let v = [
                        (m.r * x[0] - m.b * x[1]) / det,
                        (m.l * x[1] - m.b.conj() * x[0]) / det,
                    ];
                    for (s, c) in spec.iter_mut().zip(&cov) {
                        s[k] = c.mul(v)
                    }
                } else {
                    let total = row[1..=count].iter().map(|v| pow(v[k])).sum::<f64>();
                    let u = (pow(x) - total).max(0.);
                    for (s, z) in spec.iter_mut().zip(&row[1..]) {
                        let p = pow(z[k]);
                        let dom =
                            (10. * (p.max(1e-16) / ((total - p).max(0.) + u + 1e-16)).log10() - 3.)
                                / 9.;
                        let g = dom.clamp(0., 1.) * p;
                        s[k] = if method == METHODS[0] {
                            x.map(|v| v * (g / (total + u + 1e-16)))
                        } else {
                            let r = g / (total + pow(e) + 1e-16);
                            [z[k][0] + r * e[0], z[k][1] + r * e[1]]
                        };
                    }
                }
            }
            for (s, y) in spec.iter().zip(sums.iter_mut()) {
                overlap_add(s, t - start, &w, inv.as_ref(), &mut buf, y, Some(a.rate));
            }
            if t >= 2 {
                ring.pop_front();
                base += 1
            }
        }
        Ok(())
    })?;
    Ok(())
}

pub fn split(a: &Audio, priors: &[Audio], method: &str) -> Result<Split> {
    let _prof = io::profile::span("decompose:split");
    a.project_stereo()?;
    let n = a.frames();
    let count = priors.len();
    ensure!(METHODS.contains(&method), "unknown decomposition method");
    for p in priors {
        p.project_stereo()?;
        ensure!(
            p.rate == a.rate && p.frames() == n,
            "prior alignment mismatch"
        )
    }
    if count == 0 {
        return Ok(Split {
            stems: vec![],
            residual: a.clone(),
            error: 0.,
        });
    }
    let mut sums = vec![vec![vec![0f64; n]; 2]; count];
    if method == TRANSIENT_WIENER {
        hpss::accumulate_both(a, priors, &mut sums)?;
    } else {
        accumulate(a, priors, method, N, &mut sums)?;
    }
    let stems: Vec<_> = sums
        .into_iter()
        .map(|y| {
            Audio::at_rate(
                y.into_iter()
                    .map(|x| x.into_iter().map(|v| v as f32).collect())
                    .collect(),
                a.rate,
            )
        })
        .collect();
    let mut residual = a.clone();
    let mut error = 0f64;
    for c in 0..2 {
        for n in 0..n {
            let total = stems.iter().map(|s| s.data[c][n] as f64).sum::<f64>();
            let x = a.data[c][n] as f64;
            let y = (x - total) as f32;
            residual.data[c][n] = y;
            error = error.max((x - total - f64::from(y)).abs())
        }
    }
    residual.valid()?;
    ensure!(error < 1e-6, "reconstruction error {error}");
    Ok(Split {
        stems,
        residual,
        error,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parallel_windows_preserve_frame_order_and_partial_edges() -> Result<()> {
        let n = 100_017;
        let tone = |step: usize| {
            (0..n)
                .map(|i| ((i * step % 101) as f32 - 50.) / 256.)
                .collect()
        };
        let a = Audio::new(vec![tone(7), tone(3)]);
        let b = Audio::new(vec![tone(13), tone(37)]);
        for method in METHODS {
            let run = || split(&a, std::slice::from_ref(&b), method);
            let old = io::parallel::with_limit(Some(1), run)?;
            let new = io::parallel::with_limit(Some(3), run)?;
            assert_eq!(old.error, new.error);
            assert_eq!(old.stems[0].data, new.stems[0].data);
            assert_eq!(old.residual.data, new.residual.data);
        }
        Ok(())
    }
    #[test]
    fn edge_samples() -> Result<()> {
        for n in [1, 97, 4103, 9961] {
            let mut a = Audio::new(vec![vec![0.; n]; 2]);
            a.data[0][0] = 0.6;
            a.data[1][n - 1] = 0.5;
            assert_eq!(split(&a, &[], METHODS[0])?.residual.data, a.data);
            for m in METHODS {
                let d = split(&a, std::slice::from_ref(&a), m)?;
                assert!(d.error < 1e-6);
                assert!(d.stems[0].data[0][0] > 0.4 && d.stems[0].data[1][n - 1] > 0.3);
                let b = split(&a, &[a.clone(), a.clone()], m)?;
                assert!(b.error < 1e-6)
            }
        }
        Ok(())
    }
}
