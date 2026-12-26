//! Positive lags delay the sub. Rank non-silent windows by common band
//! energy, then combine the unnormalised cross spectra (energy weighting).
use crate::{Z, window};
use anyhow::{Result, ensure};
use rustfft::FftPlanner;
use serde_json::{Value, json};
use std::f64::consts::TAU;
const N: usize = 32768;
pub fn estimate(
    rate: u32,
    front: &[f32],
    lfe: &[f32],
    bound: usize,
    band: [f64; 2],
    start: usize,
) -> Result<Value> {
    ensure!(
        front.len() == lfe.len()
            && bound <= rate as usize / 10
            && band[0] >= 1.
            && band[1] > band[0]
            && band[1] <= 200.,
        "invalid alignment band or search"
    );
    let lo = (band[0] * N as f64 / rate as f64).ceil() as usize;
    let hi = (band[1] * N as f64 / rate as f64).floor() as usize;
    ensure!(lo < hi, "band too narrow");
    let mut p = FftPlanner::new();
    let fft = p.plan_fft_forward(N);
    let inverse = p.plan_fft_inverse(N);
    let n = front.len().min(N / 2);
    let w = window(n);
    let mut active = vec![];
    if n >= rate as usize / 10 {
        for pos in (0..=front.len() - n)
            .step_by(n / 2)
            .chain([front.len() - n])
            .collect::<std::collections::BTreeSet<_>>()
        {
            mr_io::check()?;
            let analyze = |x: &[f32]| {
                let mut z = vec![Z::default(); N];
                for ((s, v), a) in z.iter_mut().zip(&x[pos..]).zip(&w) {
                    s.re = f64::from(*v) * a;
                }
                fft.process(&mut z);
                let power = z[lo..=hi].iter().map(|v| v.norm_sqr()).sum::<f64>();
                (z, power)
            };
            let (a, x) = analyze(front);
            let (b, y) = analyze(lfe);
            if x.min(y) < 1e-10 * n as f64 {
                continue;
            }
            let cross: Vec<_> = (lo..=hi).map(|k| a[k] * b[k].conj()).collect();
            active.push(((x * y).sqrt(), start + pos, cross));
        }
    }
    active.sort_by(|a, b| b.0.total_cmp(&a.0));
    let count = active.len();
    active.truncate((count * 3).div_ceil(10));
    if active.is_empty() {
        return Ok(
            json!({"band_hz":band,"reliable":false,"reason":"insufficient common energy or duration","delay_delta_samples":null,"invert":null}),
        );
    }
    let peak = |bins: &[Z], weight: f64| {
        let mut v = vec![Z::default(); N];
        v[lo..=hi].copy_from_slice(bins);
        inverse.process(&mut v);
        let mut best = (0, 0f64);
        for i in -(bound as i64)..=bound as i64 {
            let corr = v[i.rem_euclid(N as i64) as usize].re / weight;
            if corr.abs() > best.1.abs() {
                best = (i, corr);
            }
        }
        best
    };
    let mut sums = vec![Z::default(); hi - lo + 1];
    let mut weight = 0.;
    for (e, _, c) in &active {
        weight += e;
        for (s, v) in sums.iter_mut().zip(c) {
            *s += v;
        }
    }
    let (lag, corr) = peak(&sums, weight);
    let mut agreeing = 0.;
    let mut rows = vec![];
    for (e, s, c) in &active {
        let (t, r) = peak(c, *e);
        if r * corr > 0. && (t - lag).abs() <= mr_io::ms_frames(1., rate) as i64 && r.abs() >= 0.5 {
            agreeing += e;
        }
        rows.push(json!({"start_sample":s,"lag":t,"correlation":r}));
    }
    let slope: Z = sums.windows(2).map(|z| z[1] * z[0].conj()).sum();
    let reliable = corr.abs() >= 0.6 && agreeing / weight >= 0.7;
    Ok(
        json!({"band_hz":band,"reliable":reliable,"active_windows":count,"selected":rows,"agreement":agreeing/weight,"correlation":corr,"delay_delta_samples":reliable.then_some(lag),"invert":reliable.then_some(corr<0.),"group_delay_samples":(reliable&&slope.norm_sqr()>1e-15).then(||-slope.arg()*N as f64/TAU)}),
    )
}
#[test]
fn delayed_window() -> Result<()> {
    let mut a = vec![0.; 170000];
    let mut b = a.clone();
    assert_eq!(
        estimate(48000, &a, &b, 480, [30., 100.], 0)?["reliable"],
        false
    );
    for i in (100000..169000).step_by(1963) {
        a[i + 137] = 1.;
        b[i] = -1.;
    }
    let report = estimate(48000, &a, &b, 480, [30., 100.], 0)?;
    assert_eq!(report["delay_delta_samples"], 137, "{report}");
    assert_eq!(report["invert"], true);
    Ok(())
}
