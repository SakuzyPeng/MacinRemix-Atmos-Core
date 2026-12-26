//! Four overlapping Hann windows sum to 1.5 after analysis and synthesis.
//! Zero-extend both edges so the first and last samples get the same weight.
use anyhow::{Result, ensure};
use rustfft::{FftPlanner, num_complex::Complex64 as Z};
use std::f64::consts::TAU;
const N: usize = 4096;
const H: usize = N / 4;
const B: usize = N / 2 + 1;
fn transform(
    inputs: &[&[f32]],
    outputs: usize,
    mut frame: impl FnMut(&mut [Vec<Z>]),
) -> Result<Vec<Vec<f32>>> {
    let len = inputs[0].len();
    ensure!(
        inputs.iter().all(|x| x.len() == len),
        "unaligned spectral input"
    );
    let w: Vec<_> = (0..N)
        .map(|j| 0.5 - 0.5 * (TAU * j as f64 / N as f64).cos())
        .collect();
    let mut plan = FftPlanner::new();
    let fft = plan.plan_fft_forward(N);
    let inv = plan.plan_fft_inverse(N);
    let mut spectra = vec![vec![Z::default(); N]; inputs.len()];
    // Do not materialise additional full-length tracks for detector-only spectra.
    let mut y = vec![vec![0f32; len]; outputs];
    for end in (H..len + N).step_by(H) {
        mr_io::check()?;
        let a = N.saturating_sub(end);
        let b = N - end.saturating_sub(len);
        for (x, f) in inputs.iter().zip(&mut spectra) {
            f.fill(Z::default());
            for j in a..b {
                f[j].re = x[end + j - N] as f64 * w[j];
            }
            fft.process(f);
        }
        frame(&mut spectra);
        for (out, f) in y.iter_mut().zip(&mut spectra) {
            for k in 1..B - 1 {
                f[N - k] = f[k].conj();
            }
            inv.process(f);
            for j in a..b {
                out[end + j - N] += (f[j].re * w[j] / (1.5 * N as f64)) as f32;
            }
        }
    }
    Ok(y)
}
fn smooth(f: &mut [Z], state: &mut [f64], db: &[f64]) {
    for k in 0..B {
        let target = (2. * db[k] + db[k.saturating_sub(1)] + db[(k + 1).min(B - 1)]) / 4.;
        state[k] += (target - state[k]) * if target < state[k] { 0.65 } else { 0.18 };
        f[k] *= 10f64.powf(state[k] / 20.);
    }
}
pub fn resonance(
    rate: u32,
    lanes: &mut [Vec<f32>],
    c: &mr_spec::scene::Resonance,
    threshold: f64,
    linked: bool,
) -> Result<()> {
    if c.max_cut_db == 0. || lanes.is_empty() {
        return Ok(());
    }
    if !linked && lanes.len() > 1 {
        for x in lanes {
            resonance(rate, std::slice::from_mut(x), c, threshold, false)?;
        }
        return Ok(());
    }
    let input: Vec<_> = lanes.iter().map(Vec::as_slice).collect();
    let count = lanes.len();
    let mut state = vec![0.; B];
    let mut prefix = vec![0.; B + 1];
    let mut cut = vec![0.; B];
    let result = transform(&input, count, |spectra| {
        for k in 0..B {
            let power = spectra.iter().map(|s| s[k].norm_sqr()).sum::<f64>() / count as f64;
            prefix[k + 1] = prefix[k] + 10. * (power + 1e-20).log10();
        }
        for (k, g) in cut.iter_mut().enumerate() {
            let hz = k as f64 * rate as f64 / N as f64;
            if !(c.min_hz..=c.max_hz).contains(&hz) {
                continue;
            }
            let radius = (k / 8).clamp(6, 90);
            let (l, r) = (k.saturating_sub(radius), (k + radius + 1).min(B));
            let prominence = prefix[k + 1] - prefix[k] - (prefix[r] - prefix[l]) / (r - l) as f64;
            *g = -((prominence - threshold) * c.sharpness).clamp(0., c.max_cut_db);
        }
        smooth(&mut spectra[0], &mut state, &cut);
        for f in &mut spectra[1..] {
            for (z, db) in f.iter_mut().zip(&state) {
                *z *= 10f64.powf(db / 20.);
            }
        }
    })?;
    for (x, y) in lanes.iter_mut().zip(result) {
        *x = y;
    }
    Ok(())
}
#[test]
fn linked_resonance_preserves_stereo_pan() -> Result<()> {
    let n = 32768;
    // Same 1 kHz peak panned 2:1, with a broader bed only on the right so
    // unlinked detection sees lower prominence on the right and tilts the image.
    let tone = |i: usize, hz: f64| (TAU * hz * i as f64 / 48000.).sin() as f32;
    let mut left = vec![0f32; n];
    let mut right = vec![0f32; n];
    for i in 0..n {
        let peak = 0.25 * tone(i, 1000.);
        let bed = (6..=18)
            .map(|k| 0.04 * tone(i, 600. + k as f64 * 45.))
            .sum::<f32>();
        left[i] = peak;
        right[i] = 0.5 * peak + bed;
    }
    let cfg = mr_spec::scene::Resonance {
        sharpness: 1.,
        max_cut_db: 12.,
        min_hz: 800.,
        max_hz: 1200.,
    };
    let amp1k = |x: &[f32]| {
        let (mut re, mut im) = (0., 0.);
        for (i, &v) in x[8192..24576].iter().enumerate() {
            let (s, c) = (TAU * 1000. * i as f64 / 48000.).sin_cos();
            re += c * f64::from(v);
            im += s * f64::from(v);
        }
        re.hypot(im) / 8192.
    };
    let before_ratio = amp1k(&left) / amp1k(&right);
    let mut linked = vec![left.clone(), right.clone()];
    resonance(48000, &mut linked, &cfg, 6., true)?;
    let mut unlinked = vec![left, right];
    resonance(48000, &mut unlinked, &cfg, 6., false)?;
    assert!(amp1k(&linked[0]) < 0.15);
    assert!((amp1k(&linked[0]) / amp1k(&linked[1]) - before_ratio).abs() < 0.01);
    assert!((amp1k(&unlinked[0]) / amp1k(&unlinked[1]) - before_ratio).abs() > 0.25);
    Ok(())
}

#[test]
fn spectral_identity() -> Result<()> {
    for n in [1, 1025, 4096, 48013] {
        let x = vec![0.7; n];
        let y = transform(&[&x], 1, |_| {})?;
        assert!(y[0].iter().all(|x| (*x - 0.7).abs() < 1e-6));
    }
    Ok(())
}

pub(crate) fn debleed(
    lanes: &mut [Vec<f32>],
    c: &mr_spec::scene::Debleed,
    key: &[Vec<f32>],
) -> Result<()> {
    ensure!(!key.is_empty(), "missing key channels");
    let floor = crate::process::gain(c.floor_db) as f64;
    if c.strength == 0. || c.floor_db == 0. {
        return Ok(());
    }
    let input: Vec<_> = lanes.iter().chain(key).map(Vec::as_slice).collect();
    let count = lanes.len();
    let mut state = vec![0.; B];
    let mut cut = vec![0.; B];
    let result = transform(&input, count, |spectra| {
        let (target, side) = spectra.split_at_mut(count);
        for (k, v) in cut.iter_mut().enumerate() {
            let p = target.iter().map(|x| x[k].norm_sqr()).sum::<f64>() / count as f64;
            let q = side.iter().map(|x| x[k].norm_sqr()).sum::<f64>() / side.len() as f64;
            *v = 20. * (1. - c.strength * q / (q + p + 1e-20)).max(floor).log10();
        }
        smooth(&mut target[0], &mut state, &cut);
        for x in &mut target[1..] {
            for (z, db) in x.iter_mut().zip(&state) {
                *z *= 10f64.powf(db / 20.);
            }
        }
    })?;
    for (x, y) in lanes.iter_mut().zip(result) {
        *x = y;
    }
    Ok(())
}

/// Estimate positive inter-channel coherence using smoothed cross power.
/// Subtraction in the time domain keeps the unassigned stereo image exact.
pub fn direct_ambience(x: &[Vec<f32>]) -> Result<Vec<Vec<f32>>> {
    ensure!(x.len() == 2, "expected stereo");
    let mut ps = vec![[0.; 3]; B];
    let mut out = transform(&[&x[0], &x[1]], 1, |s| {
        for (k, p) in ps.iter_mut().enumerate() {
            let (l, r) = (s[0][k], s[1][k]);
            for (v, now) in p
                .iter_mut()
                .zip([l.norm_sqr(), r.norm_sqr(), (l * r.conj()).re])
            {
                *v = 0.8 * *v + 0.2 * now;
            }
            let coherence = (2. * p[2] / (p[0] + p[1] + 1e-20)).clamp(0., 1.);
            s[0][k] = (l + r) * (0.5 * coherence);
        }
    })?;
    let mut direct = out.pop().expect("one synthesized output");
    let mut pair = x.to_vec();
    for a in &mut pair {
        for (v, d) in a.iter_mut().zip(&direct) {
            *v -= d;
        }
    }
    for d in &mut direct {
        *d *= std::f32::consts::SQRT_2;
    }
    pair.insert(0, direct);
    Ok(pair)
}
#[test]
fn direct_reconstruction() {
    let x: Vec<f32> = (0..11003).map(|i| (i as f32 * 0.12).sin()).collect();
    for sign in [1., -1., 0.] {
        let a = vec![x.clone(), x.iter().map(|v| v * sign).collect()];
        let y = direct_ambience(&a).unwrap();
        for i in 0..x.len() {
            assert!((x[i] - y[1][i] - y[0][i] * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        }
        if sign == 1. {
            assert!(y[1].iter().all(|x| x.abs() < 1e-6));
        } else {
            assert!(y[0].iter().all(|x| *x == 0.));
        }
    }
}
