use crate::process::{detector, filter, gain};
use anyhow::{Result, ensure};
use mr_spec::scene::Effect;
use std::f64::consts::FRAC_1_SQRT_2;

fn over(db: f64, knee: f64) -> f64 {
    if db <= -knee / 2. {
        0.
    } else if db >= knee / 2. {
        db
    } else {
        (db + knee / 2.).powi(2) / (2. * knee)
    }
}

fn control(rate: u32, input: &[Vec<f32>], fx: &Effect) -> Result<Vec<f32>> {
    let rms = fx.detector.as_deref() == Some("rms");
    let mut src = input.to_owned();
    for x in &mut src {
        if let Some(f) = fx.sc_highpass_hz {
            filter(rate, x, "highpass", f, FRAC_1_SQRT_2, 0.)?;
        }
        if let Some(f) = fx.sc_lowpass_hz {
            filter(rate, x, "lowpass", f, FRAC_1_SQRT_2, 0.)?;
        }
        if rms {
            for v in x {
                *v *= *v;
            }
        }
    }
    let mut env = if fx.auto_release == Some(true) {
        let mut fast = detector(rate, &src, fx.attack_ms, fx.release_ms / 4.);
        // Equal attack times make the slower release dominate every sample.
        // Charge the sustained follower more slowly even on long attacks.
        let slow_attack = if fx.replay_dsp_version == Some(2) {
            fx.attack_ms.max(30.)
        } else {
            (2. * fx.attack_ms).max(30.)
        };
        let slow = detector(rate, &src, slow_attack, fx.release_ms);
        for (v, w) in fast.iter_mut().zip(slow) {
            *v = v.max(w);
        }
        fast
    } else {
        detector(rate, &src, fx.attack_ms, fx.release_ms)
    };
    if rms {
        for v in &mut env {
            *v = v.sqrt();
        }
    }
    Ok(env)
}

pub fn process(
    rate: u32,
    lanes: &mut [Vec<f32>],
    fx: &Effect,
    external: Option<&[Vec<f32>]>,
) -> Result<()> {
    let mut env = control(rate, external.unwrap_or(lanes), fx)?;
    ensure!(env.len() == lanes[0].len(), "side-chain length mismatch");
    let knee = fx.knee_db.unwrap_or(0.);
    let thresholds = crate::process::curve(fx, "threshold", env.len());
    let latency = crate::process::latency_samples(rate, fx);
    for (i, v) in env.iter_mut().enumerate() {
        let db = 20. * f64::from(*v).max(1e-12).log10()
            - thresholds
                .as_ref()
                .map_or(fx.threshold, |v| v[i.saturating_sub(latency)]);
        let cut = if fx.kind == "compressor" {
            over(db, knee) * (1. - 1. / fx.ratio)
        } else {
            (over(-db, knee) * (fx.ratio - 1.)).min(90.)
        };
        *v = gain(fx.gain_db - cut);
    }
    let delay = crate::process::latency_samples(rate, fx);
    let mix = fx.mix.unwrap_or(1.) as f32;
    for x in lanes {
        // Controller time leads the dry sample. Delay both paths before
        // mixing, then aligned() removes this node's delay exactly once.
        for i in (delay..x.len()).rev() {
            x[i] = x[i - delay] * (1. - mix + mix * env[i]);
        }
        x[..delay].fill(0.);
        ensure!(
            x.iter().all(|v| v.is_finite()),
            "non-finite dynamics output"
        );
    }
    Ok(())
}

pub(crate) fn gate(
    rate: u32,
    lanes: &mut [Vec<f32>],
    fx: &Effect,
    side: Option<&[Vec<f32>]>,
    g: &mr_spec::scene::Gate,
) -> Result<()> {
    let mut key = side.unwrap_or(lanes).to_owned();
    let n = lanes[0].len();
    let delay = crate::process::latency_samples(rate, fx);
    let mut trigger = vec![0f32; n];
    for x in &mut key {
        ensure!(x.len() == n, "gate key length mismatch");
        if let Some(hz) = fx.sc_highpass_hz {
            filter(rate, x, "highpass", hz, FRAC_1_SQRT_2, 0.)?;
        }
        if let Some(hz) = fx.sc_lowpass_hz {
            filter(rate, x, "lowpass", hz, FRAC_1_SQRT_2, 0.)?;
        }
        for (v, s) in trigger.iter_mut().zip(x) {
            *v = v.max(s.abs());
        }
    }
    let (open, close) = (gain(g.open_db), gain(g.close_db));
    let hold = (g.hold_ms * (rate as f64 / 1000.)).round() as usize;
    let floor = gain(-g.range_db);
    let coeff = |ms: f64| (1. - (-1. / (rate as f64 / 1000. * ms)).exp()) as f32;
    let (up, down) = (coeff(fx.attack_ms), coeff(fx.release_ms));
    let (mut active, mut until, mut value) = (false, 0, floor);
    for (i, x) in trigger.iter_mut().enumerate() {
        if *x >= open {
            active = true;
        }
        if active && *x >= close {
            until = i + hold + 1;
        }
        if i >= until {
            active = false;
        }
        value += if active {
            up * (1. - value)
        } else {
            down * (floor - value)
        };
        *x = value;
    }
    for x in lanes {
        for i in (delay..n).rev() {
            x[i] = x[i - delay] * trigger[i];
        }
        x[..delay].fill(0.);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuous_knee() {
        for (x, y) in [(-3., 0.), (0., 0.75), (3., 3.)] {
            assert_eq!(over(x, 6.), y);
            assert!((over(x + 1e-7, 6.) - over(x - 1e-7, 6.)).abs() < 3e-7);
            assert_eq!(over(x, 0.), x.max(0.));
        }
    }
}
