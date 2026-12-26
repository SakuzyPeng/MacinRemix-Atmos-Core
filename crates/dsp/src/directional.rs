//! Recover an amplitude-panned source in the front L/R reference plane.
//! Source geometry stays fixed when an editor changes the destination.
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};
use mr_spec::scene::{PanRamp, SourcePan};
use serde_json::{Value, json};
use std::f64::consts::{FRAC_2_PI, FRAC_PI_4};

const GRID: usize = 512;
const HOP: usize = 2 * GRID;
const MIN_PRIMARY: f64 = 0.85;
const MIN_COVERAGE: f64 = 0.60;
const STATIC_RMS_X: f64 = 0.08;
const LOCAL_PAN_SHIFT: f64 = 0.15;
const STRONG_LOCAL_SHIFT: f64 = 0.25;
const SMOOTHING_RADIUS: f64 = 0.25;
const PAN_TOLERANCE: f64 = 0.025;
const MAX_X_STEP: f64 = 0.04;

#[derive(Default, Clone, Copy)]
struct Cov {
    l: f64,
    r: f64,
    lr: f64,
}
impl Cov {
    fn energy(self) -> f64 {
        self.l + self.r
    }

    fn coherent(self) -> bool {
        // An isolated hard-panned channel has no defined correlation.
        let scale = (self.l * self.r).sqrt();
        self.lr >= 0.5 * scale
            || (self.l.min(self.r) <= 0.01 * self.l.max(self.r) && self.lr >= -0.25 * scale)
    }

    fn direction(self) -> Option<f64> {
        let d = self.l - self.r;
        let cross = 2. * self.lr;
        let primary = 0.5 * (1. + d.hypot(cross) / self.energy());
        // PCA eigenvector angle is half atan2(2LR, LL-RR). Invert the
        // equal-power law, constraining both channel gains to be nonnegative.
        (self.coherent() && primary >= MIN_PRIMARY).then(|| FRAC_2_PI * cross.max(0.).atan2(d) - 1.)
    }

    fn weight(self, x: f64) -> f64 {
        if !self.coherent() || self.energy() == 0. {
            return 0.;
        }
        let [l, r] = gains(x);
        let explained = (l * l * self.l + 2. * l * r * self.lr + r * r * self.r) / self.energy();
        // Attenuate ambiguous passages and leave their complement in stereo.
        ((explained - 0.7) / 0.2).clamp(0., 1.)
    }
}

// Triangular 4096-sample neighbourhood, evaluated on the ADM clock.
// Accumulate each PCM sample only once.
fn windows(a: &Audio) -> Result<Vec<(usize, Cov)>> {
    a.project_stereo()?;
    let mut blocks = Vec::with_capacity(a.frames().div_ceil(GRID));
    for (l, r) in a.data[0].chunks(GRID).zip(a.data[1].chunks(GRID)) {
        io::check()?;
        let mut c = Cov::default();
        for (&u, &v) in l.iter().zip(r) {
            let (u, v) = (f64::from(u), f64::from(v));
            c.l += u * u;
            c.r += v * v;
            c.lr += u * v;
        }
        blocks.push(c);
    }
    let mut result = Vec::new();
    for t in (1..=(a.frames() / GRID).max(1)).step_by(2) {
        let mut c = Cov::default();
        for (i, block) in blocks
            .iter()
            .enumerate()
            .take(t + 4)
            .skip(t.saturating_sub(4))
        {
            let w = [1., 2., 3., 4., 4., 3., 2., 1.][i + 4 - t];
            c.l += w * block.l;
            c.r += w * block.r;
            c.lr += w * block.lr;
        }
        result.push((t * GRID, c));
    }
    Ok(result)
}

pub struct Estimate {
    pub pan: Option<SourcePan>,
    pub reliable_energy_fraction: f64,
}
impl Estimate {
    pub fn summary(&self) -> Value {
        json!({
            "eligible": self.pan.is_some(),
            "reliable_energy_fraction": self.reliable_energy_fraction,
            "initial_x": self.pan.as_ref().map(|p| p.initial_x),
            "ramps": self.pan.as_ref().map(|p| p.ramps.len()),
        })
    }
}

pub fn estimate(a: &Audio) -> Result<Estimate> {
    let windows = windows(a)?;
    let peak = windows.iter().map(|(_, c)| c.energy()).fold(0., f64::max);
    let floor = (peak * 1e-6).max(1e-12);
    let (mut total, mut reliable) = (0., 0.);
    let mut points = vec![];
    for (sample, c) in windows {
        let energy = c.energy();
        if energy <= floor {
            continue;
        }
        total += energy;
        if let Some(x) = c.direction() {
            reliable += energy;
            points.push((sample, x, energy));
        }
    }
    let coverage = if total > 0. { reliable / total } else { 0. };
    let pan = (coverage >= MIN_COVERAGE).then(|| trajectory(&points, HOP, SMOOTHING_RADIUS));
    Ok(Estimate {
        pan,
        reliable_energy_fraction: coverage,
    })
}

// The ADM writer serializes Cartesian coordinates to 12 decimal places.
// Use that same precision for both the projection and strict metadata readback.
fn coordinate(x: f64) -> f64 {
    let units = (x.clamp(-1., 1.) * 1e12).round() as i64;
    units as f64 / 1e12
}

pub(crate) fn trajectory(
    points: &[(usize, f64, f64)],
    hop: usize,
    smoothing_radius: f64,
) -> SourcePan {
    // A small drift or a few outlying release tails should not make a
    // nominally stationary instrument move on every note.
    let energy = points.iter().map(|p| p.2).sum::<f64>();
    let mean = points.iter().map(|&(_, x, e)| x * e).sum::<f64>() / energy;
    let variance = points
        .iter()
        .map(|&(_, x, e)| e * (x - mean).powi(2))
        .sum::<f64>()
        / energy;
    let mut pan = SourcePan {
        initial_x: coordinate(mean),
        ramps: vec![],
        follow: true,
    };
    let peak = points.iter().map(|p| p.2).fold(0., f64::max);
    let floor = 0.001 * peak;
    let points: Vec<_> = points.iter().copied().filter(|p| p.2 >= floor).collect();
    // Loud centered sections must not mask audible off-center passages or
    // strong off-center transients in quieter sections.
    let local_motion = !points.is_empty()
        && (points.windows(2).any(|w| {
            w[1].0.saturating_sub(w[0].0) <= 2 * hop
                && (w[0].1 - mean).abs() >= LOCAL_PAN_SHIFT
                && (w[1].1 - mean).abs() >= LOCAL_PAN_SHIFT
                && (w[0].1 - mean).signum() == (w[1].1 - mean).signum()
        }) || points
            .iter()
            .any(|&(_, x, e)| e >= 0.01 * peak && (x - mean).abs() >= STRONG_LOCAL_SHIFT));
    if (variance <= STATIC_RMS_X.powi(2) && !local_motion) || points.is_empty() {
        return pan;
    }

    let mut path = vec![];
    for (i, &(sample, center, _)) in points.iter().enumerate() {
        let (mut sum, mut weight) = (0., 0.);
        for &(t, x, energy) in &points[i.saturating_sub(2)..(i + 3).min(points.len())] {
            let dt = sample.abs_diff(t) / hop;
            // Averaging distinct spectral peaks can put the path outside
            // both extraction masks when notes alternate faster than 5 hops.
            if dt <= 2 && (x - center).abs() < smoothing_radius {
                let w = (3 - dt) as f64 * energy;
                weight += w;
                sum += w * x;
            }
        }
        // Hold through quiet or diffuse sections and arrive at the next
        // reliable direction by the time the source returns.
        if let Some(&(prev, x)) = path.last()
            && sample - prev > hop
        {
            path.push((sample - hop, x));
        }
        path.push((sample, coordinate(sum / weight)));
    }
    pan.initial_x = path[0].1;

    // Simplify in time order, bounding the horizontal error at every knot.
    let mut pending = vec![(0, path.len() - 1)];
    while let Some((start, end)) = pending.pop() {
        let (sample, from) = path[start];
        let (until, x) = path[end];
        let ramp = until - sample;
        let mut worst = PAN_TOLERANCE;
        let mut split = None;
        for (i, &(t, actual)) in path.iter().enumerate().take(end).skip(start + 1) {
            let error = (actual - (from + (x - from) * (t - sample) as f64 / ramp as f64)).abs();
            if error > worst {
                worst = error;
                split = Some(i);
            }
        }
        if let Some(i) = split {
            pending.extend([(i, end), (start, i)]);
        } else if x != from {
            // Some renderers reach the target at the start of a long ADM
            // ramp. Bound that lead by adding collinear targets on the grid.
            let blocks = ramp / GRID;
            let stride =
                ((MAX_X_STEP * blocks as f64 / (x - from).abs()) as usize).clamp(1, blocks);
            for i in (0..blocks).step_by(stride) {
                let j = (i + stride).min(blocks);
                pan.ramps.push(PanRamp {
                    sample: sample + i * GRID,
                    ramp: (j - i) * GRID,
                    x: coordinate(from + (x - from) * j as f64 / blocks as f64),
                });
            }
        }
    }
    pan
}

pub(crate) fn gains(x: f64) -> [f64; 2] {
    if x == 1. {
        return [0., 1.];
    }
    let (r, l) = ((x + 1.) * FRAC_PI_4).sin_cos();
    [l, r]
}

pub(crate) fn source_x(pan: &SourcePan, t: usize) -> f64 {
    let i = pan.ramps.partition_point(|v| v.sample + v.ramp <= t);
    let from = if i == 0 {
        pan.initial_x
    } else {
        pan.ramps[i - 1].x
    };
    match pan.ramps.get(i) {
        Some(v) if t > v.sample => from + (v.x - from) * (t - v.sample) as f64 / v.ramp as f64,
        _ => from,
    }
}

/// Replace the input with the exact stereo complement of the extracted mono
/// track under the reference pan law, before any destination move or bus DSP.
pub fn extract(a: &mut Audio, pan: &SourcePan) -> Result<(Vec<f32>, Value)> {
    pan.validate(a.frames())?;
    let weights: Vec<_> = windows(a)?
        .into_iter()
        .map(|(t, c)| c.weight(source_x(pan, t)))
        .collect();
    let mut mono = Vec::with_capacity(a.frames());
    let mut error = 0f64;
    let (mut input, mut residual, mut direct) = (0., 0., 0.);
    for start in (0..a.frames()).step_by(GRID) {
        io::check()?;
        let from = source_x(pan, start);
        let to = source_x(pan, start + GRID);
        let fixed = gains(from);
        let i = start.saturating_sub(GRID) / HOP;
        let w = weights[i];
        let next = weights.get(i + 1).copied().unwrap_or(w);
        for t in start..(start + GRID).min(a.frames()) {
            let g = if from == to {
                fixed
            } else {
                gains(from + (to - from) * (t - start) as f64 / GRID as f64)
            };
            let mix = (t.saturating_sub(GRID) % HOP) as f64 / HOP as f64;
            let level = w + (next - w) * mix;
            let y =
                ((g[0] * f64::from(a.data[0][t]) + g[1] * f64::from(a.data[1][t])) * level) as f32;
            mono.push(y);
            direct += f64::from(y).powi(2);
            for (channel, gain) in a.data.iter_mut().zip(g) {
                let x = f64::from(channel[t]);
                let dry = f64::from(y) * gain;
                channel[t] = (x - dry) as f32;
                input += x * x;
                residual += f64::from(channel[t]).powi(2);
                error = error.max((x - dry - f64::from(channel[t])).abs());
            }
        }
    }
    ensure!(
        error < 1e-6 && direct.is_finite() && residual.is_finite(),
        "directional reconstruction error"
    );
    Ok((
        mono,
        json!({
            "reference": "stereo_equal_power",
            "follow": pan.follow,
            "source_ramps": pan.ramps.len(),
            "mono_energy_fraction": (input > 0.).then(|| direct / input),
            "residual_energy_fraction": (input > 0.).then(|| residual / input),
            "max_reconstruction_error": error
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(n: usize, signal: impl Fn(usize) -> [f64; 2]) -> Audio {
        let (l, r) = (0..n)
            .map(|t| {
                let [l, r] = signal(t);
                (l as f32, r as f32)
            })
            .unzip();
        Audio::new(vec![l, r])
    }

    fn tone(t: usize) -> f64 {
        (t as f64 * std::f64::consts::PI / 32.).cos() * 0.4
    }

    fn round_trip(a: &Audio, pan: &SourcePan) -> Result<(Vec<f32>, Audio)> {
        let mut remainder = a.clone();
        let (mono, stats) = extract(&mut remainder, pan)?;
        assert!(stats["max_reconstruction_error"].as_f64().unwrap() < 1e-6);
        for (t, &v) in mono.iter().enumerate() {
            for (c, g) in gains(source_x(pan, t)).into_iter().enumerate() {
                let y = f64::from(v) * g + f64::from(remainder.data[c][t]);
                assert!((f64::from(a.data[c][t]) - y).abs() < 1e-6);
            }
        }
        Ok((mono, remainder))
    }

    #[test]
    fn static_pan_and_grid_edges() -> Result<()> {
        for n in [1, 511, 512, 513, 1025, 1535, 1536, 8193] {
            for (lr, x) in [
                ([1., 0.], -1.),
                ([0., 1.], 1.),
                ([0.8, 0.6], -0.18066894120346622),
                ([0.6, 0.8], 0.18066894120346622),
                ([std::f64::consts::FRAC_1_SQRT_2; 2], 0.),
            ] {
                let a = stereo(n, |t| lr.map(|g| g * tone(t)));
                let pan = estimate(&a)?.pan.unwrap();
                assert!(pan.ramps.is_empty() && (pan.initial_x - x).abs() < 1e-6);
                let (y, residual) = round_trip(&a, &pan)?;
                assert!(
                    y.iter()
                        .enumerate()
                        .all(|(t, &v)| (f64::from(v) - tone(t)).abs() < 1e-6)
                );
                assert!(residual.data.iter().flatten().all(|v| v.abs() < 1e-6));
            }
        }
        Ok(())
    }

    #[test]
    fn track_sweep_and_preserve_ambience() -> Result<()> {
        let x = |t: usize| -0.75 + (t as f64 / 96000.).min(1.) * 1.5;
        let a = stereo(96019, |t| {
            let [l, r] = gains(x(t));
            let wet = 0.12 * tone(t + 16);
            [l * tone(t) - r * wet, r * tone(t) + l * wet]
        });
        let pan = estimate(&a)?.pan.unwrap();
        assert!(!pan.ramps.is_empty() && pan.ramps.len() < 64);
        let mut last = pan.initial_x;
        for v in &pan.ramps {
            assert!((v.x - last).abs() <= MAX_X_STEP + 1e-9);
            last = v.x;
        }
        pan.validate(a.frames())?;
        for t in 0..a.frames() {
            assert!((x(t) - source_x(&pan, t)).abs() < 0.05);
        }
        let (mono, residual) = round_trip(&a, &pan)?;
        assert!(
            mono.iter()
                .enumerate()
                .all(|(t, &y)| (f64::from(y) - tone(t)).abs() < 0.005)
        );
        assert!(residual.data.iter().flatten().any(|v| v.abs() > 0.03));
        Ok(())
    }

    #[test]
    fn reject_silence_antiphase_and_unrelated_channels() -> Result<()> {
        for a in [
            stereo(1024, |_| [0., 0.]),
            stereo(24000, |t| [tone(t), -0.2 * tone(t)]),
            stereo(24000, |t| [tone(t), 0.25 * tone(t + 16)]),
        ] {
            assert!(estimate(&a)?.pan.is_none());
        }
        Ok(())
    }

    #[test]
    fn quiet_leakage_and_small_pan_changes_do_not_generate_motion() -> Result<()> {
        let a = stereo(72000, |t| {
            if !(12000..64000).contains(&t) {
                [0., 0.003 * tone(t)]
            } else {
                let x = -0.42 + 0.04 * (t as f64 / 2000.).sin();
                gains(x).map(|g| g * tone(t))
            }
        });
        let p = estimate(&a)?.pan.unwrap();
        assert!(p.ramps.is_empty() && (p.initial_x + 0.42).abs() < 0.01);
        Ok(())
    }

    #[test]
    fn diffuse_section_stays_in_front_and_silence_does_not_pull_to_center() -> Result<()> {
        let a = stereo(96017, |t| match t {
            0..24000 => [0., 0.],
            24000..72000 => [tone(t), 0.5 * tone(t)],
            72000..84000 => [tone(t), tone(t + 16)],
            _ => [0., 0.],
        });
        let p = estimate(&a)?.pan.unwrap();
        assert!(p.initial_x < -0.3);
        let (y, residual) = round_trip(&a, &p)?;
        assert!(y[76000..80000].iter().all(|&v| v == 0.));
        for (input, output) in a.data.iter().zip(residual.data) {
            assert_eq!(input[76000..80000], output[76000..80000]);
        }
        Ok(())
    }

    #[test]
    fn quiet_intro_pan_survives_loud_centered_chorus() -> Result<()> {
        // Intro is ~20 dB quieter than the loud centered chorus, so global
        // energy-weighted variance stays well below STATIC_RMS_X^2.
        let n = 192000;
        let a = stereo(n, |t| {
            let (x, amp) = if t < 16000 {
                (-0.85, 0.10)
            } else if t < 32000 {
                (0.85, 0.10)
            } else {
                (0.0, 1.0)
            };
            gains(x).map(|g| g * amp * tone(t))
        });
        let p = estimate(&a)?.pan.unwrap();
        assert!(
            !p.ramps.is_empty(),
            "quiet off-center intro collapsed to static center"
        );
        assert!(
            source_x(&p, 8000) < -0.75,
            "left intro lost: {}",
            source_x(&p, 8000)
        );
        assert!(
            source_x(&p, 24000) > 0.75,
            "right intro lost: {}",
            source_x(&p, 24000)
        );
        assert!(
            source_x(&p, 120000).abs() < 0.05,
            "center chorus drifted: {}",
            source_x(&p, 120000)
        );
        round_trip(&a, &p)?;
        Ok(())
    }

    #[test]
    fn fast_alternating_pan_does_not_average_to_center() -> Result<()> {
        let block = 8 * HOP;
        let n = 12 * block;
        let a = stereo(n, |t| {
            let x = if (t / block).is_multiple_of(2) {
                -0.8
            } else {
                0.8
            };
            gains(x).map(|g| g * tone(t))
        });
        let p = estimate(&a)?.pan.unwrap();
        assert!(!p.ramps.is_empty());
        assert!(source_x(&p, block / 2) < -0.65);
        assert!(source_x(&p, block + block / 2) > 0.65);
        round_trip(&a, &p)?;
        Ok(())
    }
}
