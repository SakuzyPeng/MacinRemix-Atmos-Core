//! Oversampled nonlinear residual. The original path stays unfiltered.
use anyhow::{Result, ensure};
use std::f64::consts::PI;

fn taps() -> [f32; 65] {
    std::array::from_fn(|j| {
        let t = j as f64 - 32.;
        let x = PI * t / 4.;
        let w = 0.42 + 0.5 * (PI * t / 32.).cos() + 0.08 * (PI * t / 16.).cos();
        if t == 0. {
            1.
        } else {
            (w * x.sin() / x) as f32
        }
    })
}

pub(crate) fn nonlinear(input: &mut [f32], mut change: impl FnMut(f32) -> f32) -> Result<Vec<f32>> {
    let h = taps();
    // Retain the 8-frame support on each side of each stage. Never allocate
    // a whole 192 kHz song or chain the processed tail into the next block.
    let src = input.to_vec();
    const BLOCK: usize = 4096;
    let mut high = vec![0.; 4 * BLOCK + 64];
    for (k, chunk) in input.chunks_mut(BLOCK).enumerate() {
        mr_io::check()?;
        let start = k * BLOCK;
        let hi = &mut high[..4 * chunk.len() + 64];
        hi.fill(0.);
        for (i, &value) in src
            .iter()
            .enumerate()
            .take(start + chunk.len() + 16)
            .skip(start.saturating_sub(16))
        {
            let j = 4 * i;
            let from = (4 * start).saturating_sub(j);
            let to = j.saturating_sub(4 * start);
            for (v, &c) in hi[to..].iter_mut().zip(&h[from..]) {
                *v += c * value;
            }
        }
        for v in &mut *hi {
            *v = change(*v);
        }
        for (i, y) in chunk.iter_mut().enumerate() {
            let d = hi[4 * i..].iter().zip(h).map(|(a, b)| a * b).sum::<f32>() * 0.25;
            if d != 0. {
                *y += d;
            }
        }
    }
    ensure!(
        input.iter().all(|x| x.is_finite()),
        "non-finite nonlinear output"
    );
    Ok(src)
}

/// Return the unmodified lane for callers measuring pre-master levels.
/// The oversampler already holds it, so attribution needs no second clone.
pub fn soft_clip(input: &mut [f32], threshold: f64, knee: f64, amount: f64) -> Result<Vec<f32>> {
    ensure!(
        threshold.is_finite() && knee >= 0. && amount > 0.,
        "invalid clipper"
    );
    let onset = 10f64.powf(threshold / 20.);
    nonlinear(input, |v| {
        let x = f64::from(v.abs());
        if x <= onset {
            return 0.;
        }
        let above = 20. * (x / onset).log10();
        let cut = if above < knee {
            above * above / (2. * knee)
        } else {
            above - knee / 2.
        };
        let db = amount * (cut / amount).tanh();
        (f64::from(v) * (10f64.powf(-db / 20.) - 1.)) as f32
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn residual_is_transparent_and_aligned() -> Result<()> {
        let mut x = vec![0.; 8200];
        x[1] = 0.1;
        let quiet = x.clone();
        soft_clip(&mut x, -6., 1., 3.)?;
        assert_eq!(quiet, x);
        for i in [0, 4095, 8199] {
            x[i] = 1.;
        }
        soft_clip(&mut x, -6., 1., 3.)?;
        for i in [0, 4095, 8199] {
            assert!(x[i] > 0.6 && x[i] < 0.99);
        }
        let mut y = vec![0.; 100];
        y[50] = 1.;
        soft_clip(&mut y, -6., 1., 3.)?;
        assert_eq!(y[50], x[4095]);
        assert_eq!(x.len(), 8200);
        Ok(())
    }
}
