use super::{
    clip::nonlinear,
    process::{filter, gain},
};
use anyhow::{Result, ensure};
use mr_spec::scene::Effect;
use std::f64::consts::FRAC_1_SQRT_2;

fn band(rate: u32, x: &mut [f32], fx: &Effect) -> Result<()> {
    // The dry path stays intact. Band-limit the input and the added
    // distortion in both directions to avoid introducing a relative delay.
    for (kind, hz) in [("highpass", fx.band_low_hz), ("lowpass", fx.band_high_hz)] {
        if let Some(f) = hz {
            for _ in 0..2 {
                filter(rate, x, kind, f, FRAC_1_SQRT_2, 0.)?;
                x.reverse();
            }
        }
    }
    Ok(())
}

fn power(x: &[Vec<f32>]) -> f64 {
    x.iter()
        .flatten()
        .map(|&v| f64::from(v).powi(2))
        .sum::<f64>()
        / (x.len() * x[0].len()).max(1) as f64
}

pub fn apply(rate: u32, lanes: &mut [Vec<f32>], fx: &Effect) -> Result<()> {
    let amount = fx.mix.unwrap_or(1.) as f32;
    let mix = crate::process::curve(fx, "mix", lanes[0].len());
    if amount == 0. && mix.is_none() {
        return Ok(());
    }
    let drive = gain(fx.amount);
    let kind = fx.topology.as_deref().unwrap_or("tanh");
    let before = if fx.match_level == Some(true) {
        power(lanes)
    } else {
        0.
    };
    for lane in &mut *lanes {
        let mut dry = lane.clone();
        band(rate, &mut dry, fx)?;
        let mut wet = dry.clone();
        nonlinear(&mut wet, |v| {
            let z = v * drive;
            let out = match kind {
                "tube" if fx.replay_dsp_version == Some(2) => {
                    ((z + 0.35).tanh() - 0.35f32.tanh()) / (1. - 0.35f32.tanh().powi(2))
                }
                "tube" => {
                    // tanh addition identity avoids subtracting nearly equal
                    // values before dividing by a potentially tiny drive.
                    let t = z.tanh();
                    t / (1. + 0.35f32.tanh() * t)
                }
                "soft_clip" if z.abs() <= 0.5 => return 0.,
                "soft_clip" => z.signum() * (0.5 + 0.5 * ((z.abs() - 0.5) * 2.).tanh()),
                _ => z.tanh(),
            };
            out / drive - v
        })?;
        if kind == "tape" {
            for _ in 0..2 {
                filter(rate, &mut wet, "lowpass", 16500., FRAC_1_SQRT_2, 0.)?;
                wet.reverse();
            }
        }
        for (v, d) in wet.iter_mut().zip(dry) {
            *v -= d;
        }
        if kind == "tube" {
            filter(rate, &mut wet, "highpass", 18., FRAC_1_SQRT_2, 0.)?;
        }
        band(rate, &mut wet, fx)?;
        for (i, (v, d)) in lane.iter_mut().zip(wet).enumerate() {
            *v += mix.as_ref().map_or(amount, |m| m[i] as f32) * d;
        }
    }
    if before > 1e-12 {
        let after = power(lanes);
        if after > 1e-12 {
            let g = (before / after).sqrt().clamp(0.25, 4.) as f32;
            for v in lanes.iter_mut().flatten() {
                *v *= g;
            }
        }
    }
    ensure!(
        lanes.iter().flatten().all(|v| v.is_finite()),
        "non-finite saturation"
    );
    Ok(())
}
