use anyhow::{Result, ensure};

// Eight prime delay lengths. Each mixing stage is orthogonal, so the
// damping filter and per-line decay determine the feedback energy.
pub fn fdn(
    rate: u32,
    src: &[f32],
    channels: usize,
    pre_ms: f64,
    decay_ms: f64,
    diffusion: f64,
    damping: f64,
) -> Result<Vec<Vec<f32>>> {
    ensure!((1..=8).contains(&channels) && decay_ms > 0., "invalid FDN");
    let lengths =
        [887, 1031, 1151, 1327, 1429, 1597, 1789, 1999].map(|n| mr_io::frames_at(n, 48000, rate));
    let mut lines = lengths.map(|n| vec![0f32; n]);
    let feedback =
        lengths.map(|n| 10f32.powf((-3. * n as f64 / (rate as f64 / 1000. * decay_ms)) as f32));
    let mut state = [0f32; 8];
    let (s, c) = (std::f32::consts::FRAC_PI_4 * diffusion as f32).sin_cos();
    let pre = (pre_ms * (rate as f64 / 1000.)).round() as usize;
    let mut y = vec![vec![0.; src.len()]; channels];
    for t in pre..src.len() {
        if t % 16384 == 0 {
            mr_io::check()?;
        }
        let mut f = [0.; 8];
        for j in 0..8 {
            let value = lines[j][t % lengths[j]];
            y[j % channels][t] += value;
            state[j] += (value - state[j]) * (1. - damping as f32);
            f[j] = state[j] * feedback[j];
        }
        for stride in [1, 2, 4] {
            for chunk in f.chunks_exact_mut(2 * stride) {
                for k in 0..stride {
                    let (a, b) = (chunk[k], chunk[k + stride]);
                    chunk[k] = c * a - s * b;
                    chunk[k + stride] = s * a + c * b;
                }
            }
        }
        for j in 0..8 {
            lines[j][t % lengths[j]] = src[t - pre] * 0.25 + f[j];
        }
    }
    Ok(y)
}
#[test]
fn impulse() -> Result<()> {
    let mut x = vec![0.; 48000];
    x[0] = 1.;
    let f = || fdn(48000, &x, 4, 10., 350., 0.8, 0.4);
    let a = f()?;
    assert!(a == f()?);
    assert!(a[0] != a[1]);
    assert_eq!(a[0].iter().position(|v| *v != 0.), Some(887 + 480));
    assert!(a[0][36000..].iter().all(|v| v.abs() < 1e-5));
    Ok(())
}
