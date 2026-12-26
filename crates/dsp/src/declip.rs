//! Source repair. No rescaling, limiting or edits outside verified plateaus.
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};

pub const ORDER: usize = 16;
const CONTEXT: usize = 192;
const MAX_RUN: usize = 512;
const MAX_GAIN: f32 = 1.412_537_6; // 3 dB above the local clipping level
type Run = [usize; 3];

#[derive(Clone, Copy, PartialEq)]
pub enum Method {
    Hermite,
    Ar,
}

#[derive(Default)]
pub struct Repair {
    pub applied: Vec<Run>,
    pub ar_count: usize,
    pub fallback: Vec<Run>,
    pub skipped: Vec<Run>,
}

// Keep the original f32 operation order for existing full-scale repairs.
fn hermite(x: &[f32], l: usize, h: usize, out: &mut [f32]) {
    let (x0, x1) = (x[l - 1], x[h]);
    let width = (h - l + 1) as f32;
    let m0 = (x0 - x[l.saturating_sub(2)]) * width;
    let m1 = (x[(h + 1).min(x.len() - 1)] - x1) * width;
    for (k, v) in out.iter_mut().enumerate() {
        let t = (k + 1) as f32 / width;
        let u = 1. - t;
        *v = u * u * ((1. + 2. * t) * x0 + t * m0) + t * t * ((1. + 2. * u) * x1 - u * m1)
    }
}

// Burg recursion. Backward errors are indexed by the right end of the
// prediction window. Descend so b[i-1] still belongs to the previous order.
fn predict(history: &[f64], out: &mut [f64]) -> bool {
    let n = history.len();
    if n <= ORDER {
        return false;
    }
    let energy = history.iter().map(|v| v * v).sum::<f64>();
    if energy < 1e-12 {
        return false;
    }
    let mut f = history.to_vec();
    let mut b = f.clone();
    let mut a = [0.; ORDER];
    for m in 1..=ORDER {
        let mut cross = 0.;
        let mut power = 0.;
        for i in m..n {
            cross += f[i] * b[i - 1];
            power += f[i] * f[i] + b[i - 1] * b[i - 1];
        }
        // The energy floor damps nearly singular (e.g. pure tone) fits.
        let k = -2. * cross / (power + energy * 1e-12);
        let prev = a;
        for j in 0..m - 1 {
            a[j] += k * prev[m - 2 - j];
        }
        a[m - 1] = k;
        for i in (m..n).rev() {
            let (u, v) = (f[i], b[i - 1]);
            f[i] = u + k * v;
            b[i] = v + k * u;
        }
    }
    let mut state = [0.; ORDER];
    state.copy_from_slice(&history[n - ORDER..]);
    for y in out {
        *y = -a
            .iter()
            .zip(state.iter().rev())
            .map(|(k, x)| k * x)
            .sum::<f64>();
        state.rotate_left(1);
        state[ORDER - 1] = *y;
    }
    true
}

fn bidirectional(left: &[f32], right: &[f32], out: &mut [f32]) -> bool {
    let n = out.len();
    let mut f = vec![0.; n];
    let mut b = vec![0.; n];
    let left: Vec<_> = left.iter().map(|&x| f64::from(x)).collect();
    let right: Vec<_> = right.iter().rev().map(|&x| f64::from(x)).collect();
    if !predict(&left, &mut f) || !predict(&right, &mut b) {
        return false;
    }
    for (i, y) in out.iter_mut().enumerate() {
        let t = (i + 1) as f64 / (n + 1) as f64;
        let w = t * t * (3. - 2. * t);
        *y = ((1. - w) * f[i] + w * b[n - 1 - i]) as f32;
    }
    true
}

fn safe(original: &[f32], candidate: &[f32]) -> bool {
    // The original plateau gives a signed lower bound on the missing peaks.
    // Reject the entire proposal instead of re-clipping individual samples.
    original
        .iter()
        .zip(candidate)
        .all(|(&x, &y)| y.is_finite() && (x.abs()..=x.abs() * MAX_GAIN).contains(&(y * x.signum())))
}

pub fn repair(a: &mut Audio, runs: &[Run], method: Method) -> Result<Repair> {
    let mut report = Repair::default();
    let mut last = vec![0; a.channels()];
    let mut proposal = Vec::new();
    for (i, &run @ [ch, l, h]) in runs.iter().enumerate() {
        io::check()?;
        ensure!(
            ch < a.channels() && last[ch] < l && l < h && h < a.data[ch].len(),
            "invalid declip interval"
        );
        let x = &mut a.data[ch];
        let prev = last[ch];
        last[ch] = h;
        let next = runs
            .get(i + 1)
            .filter(|next| next[0] == ch)
            .map_or(x.len(), |next| next[1]);
        ensure!(h < next && next <= x.len(), "overlapping declip intervals");
        let legacy = method == Method::Hermite
            && x[l].abs() >= 0.99996
            && x[l..h].iter().all(|&v| v == x[l]);
        if !legacy && h - l > MAX_RUN {
            report.skipped.push(run);
            continue;
        }
        proposal.resize(h - l, 0.);
        if legacy {
            hermite(x, l, h, &mut proposal);
        } else {
            // Restrict both predictors (and their fallback) to intact flanks.
            let start = prev.max(l.saturating_sub(CONTEXT));
            let end = next.min(h + CONTEXT);
            if method == Method::Ar
                && bidirectional(&x[start..l], &x[h..end], &mut proposal)
                && safe(&x[l..h], &proposal)
            {
                report.ar_count += 1;
            } else {
                hermite(&x[start..end], l - start, h - start, &mut proposal);
                if !safe(&x[l..h], &proposal) {
                    report.skipped.push(run);
                    continue;
                }
                if method == Method::Ar {
                    report.fallback.push(run);
                }
            }
        }
        x[l..h].copy_from_slice(&proposal);
        report.applied.push(run);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reconstruct_both_polarities() -> Result<()> {
        for (sign, plateau) in [(1., 0.85), (-1., 1.)] {
            let original: Vec<_> = (-256..=256)
                .map(|i| sign * plateau * 1.18 * (i as f64 * 0.073).cos() as f32)
                .collect();
            let mut y = original.clone();
            let (l, h) = (249, 264);
            y[l..h].fill(sign * plateau);
            let mut a = Audio::new(vec![y.clone(), original.clone()]);
            let report = repair(&mut a, &[[0, l, h]], Method::Ar)?;
            assert_eq!(report.ar_count, 1);
            assert_eq!(a.data[1], original);
            assert_eq!(a.data[0][..l], y[..l]);
            assert_eq!(a.data[0][h..], y[h..]);
            let error = |v: &[f32]| (l..h).map(|i| (original[i] - v[i]).powi(2)).sum::<f32>();
            assert!(error(&a.data[0]) < error(&y) * 0.01);
        }
        Ok(())
    }

    #[test]
    fn short_flanks_and_unsafe_predictions() -> Result<()> {
        let x = vec![0.5, 0.75, 0.8, 0.8, 0.8, 0.75, 0.5];
        let mut a = Audio::new(vec![x]);
        let r = repair(&mut a, &[[0, 2, 5]], Method::Ar)?;
        assert_eq!(r.fallback, [[0, 2, 5]]);
        assert_eq!(a.data[0][3], 1.);
        for v in [0.7, -0.9, 1.2, f32::NAN, f32::INFINITY] {
            assert!(!safe(&[0.8], &[v]));
        }
        for n in [8, MAX_RUN + 1] {
            let mut y = vec![0.9; n + 4];
            y[..2].copy_from_slice(&[-0.1, 0.8]);
            y[n + 2..].copy_from_slice(&[0.8, -0.1]);
            let mut a = Audio::new(vec![y.clone()]);
            let r = repair(&mut a, &[[0, 2, n + 2]], Method::Ar)?;
            assert_eq!(r.skipped, [[0, 2, n + 2]]);
            assert!(r.applied.is_empty());
            assert_eq!(a.data[0], y);
        }
        Ok(())
    }
}
