use crate::process::{filter, gain};
use anyhow::Result;
use mr_spec::scene::DelayTap;
use std::f64::consts::FRAC_1_SQRT_2;

// Read the signal a fixed number of beats back. At both ends hold the
// nearest measured tempo without adding any beats to the score.
fn read_time(t: usize, i: usize, grid: &[usize], beats: f64) -> f64 {
    let beat = i as f64 + (t as f64 - grid[i] as f64) / (grid[i + 1] - grid[i]) as f64 - beats;
    let j = (beat.floor() as usize).min(grid.len() - 2);
    grid[j] as f64 + (beat - j as f64) * (grid[j + 1] - grid[j]) as f64
}
pub fn render(rate: u32, src: &[f32], tap: &DelayTap, grid: &[usize]) -> Result<Vec<f32>> {
    tap.validate(grid, rate)?;
    let beats = tap.beats()?;
    let offset = tap.ms.unwrap_or(0.) * (rate as f64 / 1000.);
    let mut i = 0;
    let mut out = vec![0.; src.len()];
    for (t, v) in out.iter_mut().enumerate() {
        let from = if let Some(b) = beats {
            while i + 2 < grid.len() && grid[i + 1] <= t {
                i += 1;
            }
            read_time(t, i, grid, b)
        } else {
            t as f64 - offset
        };
        let from = if (from - from.round()).abs() < 1e-7 {
            from.round()
        } else {
            from
        };
        let j = from.floor() as isize;
        let read = |k: isize| src.get(k as usize).copied().unwrap_or(0.);
        *v = read(j) + (from - j as f64) as f32 * (read(j + 1) - read(j));
    }
    if let Some(hz) = tap.highpass_hz {
        filter(rate, &mut out, "highpass", hz, FRAC_1_SQRT_2, 0.)?;
    }
    if let Some(hz) = tap.lowpass_hz {
        filter(rate, &mut out, "lowpass", hz, FRAC_1_SQRT_2, 0.)?;
    }
    let g = gain(tap.gain_db);
    for v in &mut out {
        *v *= g;
    }
    Ok(out)
}
#[test]
fn delay_grid() -> Result<()> {
    let mut src = vec![0.; 60001];
    src[24000] = 1.;
    let mut t = DelayTap {
        ms: Some(1.5),
        xyz: [1., 1., 0.],
        division: None,
        gain_db: 0.,
        highpass_hz: None,
        lowpass_hz: None,
    };
    assert_eq!(render(48000, &src, &t, &[])?[24072], 1.);
    t.ms = Some(10.);
    assert_eq!(render(44100, &src, &t, &[])?[24441], 1.);
    t.ms = None;
    t.division = Some("1/4D".into());
    assert_eq!(
        render(48000, &src, &t, &[0, 24000, 36000, 60000])?[48000],
        1.
    );
    assert!(render(48000, &src, &t, &[]).is_err());
    Ok(())
}
