use crate::process::filter;
use anyhow::Result;
use mr_spec::scene::Effect;
use std::f64::consts::{FRAC_1_SQRT_2, PI};

fn cascade(
    rate: u32,
    x: &mut [f32],
    kind: &str,
    hz: f64,
    slope: u32,
    lr: bool,
    sweep: Option<&Effect>,
) -> Result<()> {
    let mut section = |q: f64| {
        if let Some(f) = sweep {
            crate::process::sweep(rate, x, f, kind, q, 0.)
        } else {
            filter(rate, x, kind, hz, q, 0.)
        }
    };
    // LR2 is a pair of coincident real poles. Higher LR orders repeat
    // the complete half-order Butterworth cascade, including every Q.
    if lr && slope == 12 {
        return section(0.5);
    }
    let repeats = if lr { 2 } else { 1 };
    let order = slope / (6 * repeats);
    for _ in 0..repeats {
        for j in 0..order / 2 {
            let q = 0.5 / (PI * f64::from(2 * j + 1) / (2. * f64::from(order))).cos();
            section(q)?;
        }
    }
    Ok(())
}
pub fn minimum(rate: u32, x: &mut [f32], fx: &Effect) -> Result<()> {
    if fx.slope_db.is_some() || fx.filter_family.is_some() {
        cascade(
            rate,
            x,
            &fx.filter,
            fx.frequency,
            fx.slope_db.unwrap_or(12),
            fx.filter_family.as_deref() == Some("lr"),
            fx.automation.contains_key("frequency").then_some(fx),
        )
    } else if fx.automation.contains_key("frequency") || fx.automation.contains_key("gain_db") {
        if fx.filter == "tilt" {
            crate::process::sweep(rate, x, fx, "low_shelf", FRAC_1_SQRT_2, -0.5)?;
            crate::process::sweep(rate, x, fx, "high_shelf", FRAC_1_SQRT_2, 0.5)
        } else {
            crate::process::sweep(rate, x, fx, &fx.filter, fx.q, 1.)
        }
    } else if fx.filter == "tilt" {
        filter(
            rate,
            x,
            "low_shelf",
            fx.frequency,
            FRAC_1_SQRT_2,
            -0.5 * fx.gain_db,
        )?;
        filter(
            rate,
            x,
            "high_shelf",
            fx.frequency,
            FRAC_1_SQRT_2,
            0.5 * fx.gain_db,
        )
    } else {
        filter(rate, x, &fx.filter, fx.frequency, fx.q, fx.gain_db)
    }
}

fn i0(x: f64) -> f64 {
    let (mut term, mut sum) = (1., 1.);
    for k in 1..=30 {
        term *= (x / (2. * f64::from(k))).powi(2);
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

/// Sample the magnitude of the configured EQ, zero its phase and window
/// symmetrically. Apply the *causal* kernel here. aligned() owns the crop.
pub fn linear(rate: u32, lanes: &mut [Vec<f32>], fx: &Effect) -> Result<()> {
    fir(
        lanes,
        crate::process::latency_samples(rate, fx),
        |impulse| minimum(rate, impulse, fx),
    )
}

fn convolve_blocks(
    lanes: &mut [Vec<f32>],
    kernel: &[rustfft::num_complex::Complex64],
    block: usize,
    plan: &mut rustfft::FftPlanner<f64>,
) -> Result<()> {
    use rustfft::num_complex::Complex64 as Z;
    let n = block * 2;
    let forward = plan.plan_fft_forward(n);
    let inverse = plan.plan_fft_inverse(n);
    let mut y = vec![Z::default(); n];
    for lane in lanes {
        let mut tail = vec![0.; block];
        for chunk in lane.chunks_mut(block) {
            mr_io::check()?;
            y.fill(Z::default());
            for (v, &x) in y.iter_mut().zip(chunk.iter()) {
                v.re = f64::from(x);
            }
            forward.process(&mut y);
            for (v, k) in y.iter_mut().zip(kernel) {
                *v *= k;
            }
            inverse.process(&mut y);
            for (i, x) in chunk.iter_mut().enumerate() {
                *x = ((y[i].re + tail[i]) / n as f64) as f32;
                tail[i] = y[block + i].re;
            }
        }
        anyhow::ensure!(lane.iter().all(|x| x.is_finite()), "non-finite FIR output");
    }
    Ok(())
}

/// Zero-delay antisymmetric Kaiser-windowed Hilbert FIR for quadrature phase.
pub(crate) fn hilbert(x: &[f32]) -> Result<Vec<f32>> {
    use rustfft::{FftPlanner, num_complex::Complex64 as Z};
    const HALF: usize = 4096;
    const BLOCK: usize = 8192;
    const N: usize = BLOCK * 2;
    if x.is_empty() {
        return Ok(vec![]);
    }
    let mut kernel = vec![Z::default(); N];
    let norm = i0(6.0);
    for (j, slot) in kernel[..=2 * HALF].iter_mut().enumerate() {
        let k = j as isize - HALF as isize;
        if k % 2 != 0 {
            let w = i0(6.0 * (1. - (k as f64 / HALF as f64).powi(2)).sqrt()) / norm;
            slot.re = w * 2. / (PI * k as f64);
        }
    }
    let mut plan = FftPlanner::<f64>::new();
    plan.plan_fft_forward(N).process(&mut kernel);
    let mut out = x.to_vec();
    out.resize(x.len() + HALF, 0.);
    convolve_blocks(std::slice::from_mut(&mut out), &kernel, BLOCK, &mut plan)?;
    out.copy_within(HALF.., 0);
    out.truncate(x.len());
    Ok(out)
}

pub(crate) fn fir(
    lanes: &mut [Vec<f32>],
    half: usize,
    prototype: impl FnOnce(&mut [f32]) -> Result<()>,
) -> Result<()> {
    use rustfft::{FftPlanner, num_complex::Complex64 as Z};
    let block = (half * 2).next_power_of_two().max(1024);
    let n = block * 2;
    let mut plan = FftPlanner::<f64>::new();
    let size = (n * 4).max(65536);
    let mut impulse = vec![0f32; size];
    impulse[0] = 1.;
    prototype(&mut impulse)?;
    let mut spectrum: Vec<_> = impulse.into_iter().map(|v| Z::from(f64::from(v))).collect();
    plan.plan_fft_forward(size).process(&mut spectrum);
    for v in &mut spectrum {
        *v = Z::from(v.norm());
    }
    plan.plan_fft_inverse(size).process(&mut spectrum);
    let mut kernel = vec![Z::default(); n];
    let norm = i0(8.6) * size as f64;
    for (j, v) in kernel[..=2 * half].iter_mut().enumerate() {
        let lag = j.abs_diff(half);
        let w = i0(8.6 * (1. - (lag as f64 / half as f64).powi(2)).sqrt());
        v.re = spectrum[lag].re * w / norm;
    }
    plan.plan_fft_forward(n).process(&mut kernel);
    convolve_blocks(lanes, &kernel, block, &mut plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;
    fn response(f: f64, run: impl FnOnce(&mut [f32]) -> Result<()>) -> f64 {
        let mut x: Vec<_> = (0..9600)
            .map(|i| (TAU * i as f64 * f / 48000.).cos() as f32)
            .collect();
        run(&mut x).unwrap();
        (x[4800..].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / 2400.).sqrt()
    }
    #[test]
    fn cutoff_and_rolloff() {
        for kind in ["lowpass", "highpass"] {
            for lr in [false, true] {
                let mut last = 1.;
                for slope in [12, 24, 48] {
                    let run = |x: &mut [f32]| cascade(48000, x, kind, 1000., slope, lr, None);
                    let target = if lr { 0.5 } else { FRAC_1_SQRT_2 };
                    assert!((response(1000., run) - target).abs() < 1e-5);
                    let stop = response(if kind == "lowpass" { 4000. } else { 250. }, run);
                    assert!(stop < last);
                    last = stop;
                }
            }
        }
        for q in [0.5, 5.] {
            assert!(response(1000., |x| filter(48000, x, "notch", 1000., q, 0.)) < 1e-5);
            assert!(
                (response(1000., |x| filter(48000, x, "allpass", 1000., q, 0.)) - 1.).abs() < 1e-5
            );
        }
    }

    #[test]
    fn hilbert_quadrature_low_band() -> Result<()> {
        assert!(hilbert(&[])?.is_empty());
        for n in [1, 17, 4097] {
            let y = hilbert(&vec![0.; n])?;
            assert_eq!(y.len(), n);
            assert!(y.iter().all(|&v| v == 0.));
        }
        for hz in [30., 50., 120.] {
            let x: Vec<_> = (0..48000)
                .map(|i| (TAU * hz * i as f64 / 48000.).sin() as f32)
                .collect();
            let q = hilbert(&x)?;
            let (mut xx, mut qq, mut xq) = (0., 0., 0.);
            for (&a, &b) in x[16000..32000].iter().zip(&q[16000..32000]) {
                let (a, b) = (f64::from(a), f64::from(b));
                xx += a * a;
                qq += b * b;
                xq += a * b;
            }
            let ratio = (qq / xx).sqrt();
            let corr = xq / (xx * qq).sqrt();
            assert!((0.985..=1.02).contains(&ratio), "{hz} Hz ratio {ratio}");
            assert!(corr.abs() < 1e-3, "{hz} Hz ortho corr {corr}");
        }
        Ok(())
    }
}
