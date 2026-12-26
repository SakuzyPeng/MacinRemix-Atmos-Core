//! Crossover banks return time-aligned bands. FIR delay is removed locally,
//! while earlier LR bands acquire the phase of all later splits.
use crate::process::filter;
use anyhow::{Result, ensure};
use std::f64::consts::FRAC_1_SQRT_2;
pub const HALF: usize = 4096;
pub fn lr(rate: u32, x: &mut [f32], kind: &str, hz: f64) -> Result<()> {
    for _ in 0..2 {
        filter(rate, x, kind, hz, FRAC_1_SQRT_2, 0.)?;
    }
    Ok(())
}
pub fn split(rate: u32, x: &[f32], hz: f64, linear: bool) -> Result<(Vec<f32>, Vec<f32>)> {
    ensure!(hz > 0. && hz < rate as f64 / 2., "invalid crossover");
    let mut lo = x.to_vec();
    if linear {
        lo.resize(x.len() + HALF, 0.);
        crate::eq::fir(std::slice::from_mut(&mut lo), HALF, |v| {
            lr(rate, v, "lowpass", hz)
        })?;
        lo.copy_within(HALF.., 0);
        lo.truncate(x.len());
        let hi = x.iter().zip(&lo).map(|(v, l)| v - l).collect();
        Ok((lo, hi))
    } else {
        let mut hi = x.to_vec();
        lr(rate, &mut lo, "lowpass", hz)?;
        lr(rate, &mut hi, "highpass", hz)?;
        Ok((lo, hi))
    }
}
pub fn bands(rate: u32, x: &[f32], cuts: &[f64], linear: bool) -> Result<Vec<Vec<f32>>> {
    ensure!(
        (1..=3).contains(&cuts.len()) && cuts.windows(2).all(|v| v[0] < v[1]),
        "need 1-3 ordered crossovers"
    );
    let mut bands: Vec<Vec<f32>> = vec![];
    let mut rest = x.to_vec();
    for &hz in cuts {
        let (lo, hi) = split(rate, &rest, hz, linear)?;
        if !linear {
            for earlier in &mut bands {
                filter(rate, earlier, "allpass", hz, FRAC_1_SQRT_2, 0.)?;
            }
        }
        bands.push(lo);
        rest = hi;
    }
    bands.push(rest);
    Ok(bands)
}
pub(crate) fn multiband(
    rate: u32,
    lanes: &mut [Vec<f32>],
    fx: &mr_spec::scene::Effect,
    b: &mr_spec::scene::MultiBand,
) -> Result<()> {
    b.validate(rate)?;
    let mut channels = vec![Vec::with_capacity(lanes.len()); b.bands.len()];
    for x in lanes.iter_mut() {
        let parts = bands(
            rate,
            x,
            &b.cuts_hz,
            fx.phase_mode.as_deref() == Some("linear"),
        )?;
        for (dest, p) in channels.iter_mut().zip(parts) {
            dest.push(p);
        }
        x.fill(0.);
    }
    // The bank has removed its FIR delay. Each dynamics path now removes
    // its own lookahead before the aligned bands are summed.
    for (mut band, cfg) in channels.into_iter().zip(&b.bands) {
        let mut f = fx.clone();
        f.kind = cfg.kind.clone();
        f.multiband = None;
        f.phase_mode = None;
        f.threshold = cfg.threshold;
        f.ratio = cfg.ratio;
        f.attack_ms = cfg.attack_ms;
        f.release_ms = cfg.release_ms;
        f.mix = Some(cfg.mix);
        f.lookahead_ms = Some(cfg.lookahead_ms);
        f.gain_db = cfg.gain_db;
        crate::process::process(rate, &mut band, &f, None)?;
        for (out, src) in lanes.iter_mut().zip(band) {
            for (v, x) in out.iter_mut().zip(src) {
                *v += x;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crossover_bank() -> Result<()> {
        let x: Vec<_> = (0..24000)
            .map(|i| (std::f64::consts::TAU * 1000. * i as f64 / 48000.).sin() as f32)
            .collect();
        for linear in [true, false] {
            for cuts in [&[1000.][..], &[120., 1500., 8000.]] {
                let parts = bands(48000, &x, cuts, linear)?;
                let mut reference = x.clone();
                if !linear {
                    for &hz in cuts {
                        filter(48000, &mut reference, "allpass", hz, FRAC_1_SQRT_2, 0.)?;
                    }
                }
                for (i, v) in reference.iter().enumerate() {
                    assert!((parts.iter().map(|b| b[i]).sum::<f32>() - v).abs() < 1e-5);
                }
                if cuts.len() == 1 {
                    for p in parts {
                        let rms =
                            (p[6000..18000].iter().map(|v| v * v).sum::<f32>() / 6000.).sqrt();
                        assert!((rms - 0.5).abs() < 0.002);
                    }
                }
            }
        }
        assert!(bands(48000, &x, &[1000., 120.], false).is_err());
        Ok(())
    }
}
