//! Time-resolved counterpart to meter() for 48 kHz mastering.
//! A path keeps the loudest channel per millisecond. Separate diagnostics
//! may reduce that list, but the limiter always sees the complete trace.
use crate::db;
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};
use std::f64::consts::{PI, TAU};

pub const BLOCK: usize = io::RATE as usize / 1000;
#[derive(Debug, Clone, Copy, Default)]
pub struct Peak {
    pub sample: usize,
    pub phase: u8,
    pub channel: usize,
    pub linear: f32,
}
impl Peak {
    pub fn dbtp(self) -> Option<f64> {
        db(f64::from(self.linear))
    }
}

// Match the locked ebur128 48-tap Hann-windowed sinc. The filter centre
// is at oversampled index 24. Keep sample peaks on the unshifted clock.
fn kernel<const TAPS: usize, const FACTOR: usize>() -> [[f32; FACTOR]; TAPS] {
    debug_assert_eq!(TAPS * FACTOR, 48);
    std::array::from_fn(|i| {
        std::array::from_fn(|p| {
            let k = (FACTOR * i + p) as f64;
            let x = (k - 24.) * PI / FACTOR as f64;
            if x == 0. {
                1.
            } else {
                (0.5 * (1. - (TAU * k / 48.).cos()) * x.sin() / x) as f32
            }
        })
    })
}

pub fn scan_ms<'a>(
    channels: impl IntoIterator<Item = &'a [f32]>,
    n: usize,
    rate: u32,
) -> Result<Vec<Peak>> {
    ensure!(n > 0 && io::project_rate(rate), "invalid peak clock");
    scan_bins::<12, 4>(channels, n, io::ms_ends(n, rate).into_iter())
}

pub fn scan<'a>(channels: impl IntoIterator<Item = &'a [f32]>, n: usize) -> Result<Vec<Peak>> {
    ensure!(n > 0, "empty peak scan");
    let ends = (0..n.div_ceil(BLOCK)).map(|i| ((i + 1) * BLOCK).min(n));
    scan_bins::<12, 4>(channels, n, ends)
}

// The timeline splits at both ends of each sliding window. Interpolate the
// continuous signal once, including the FIR flush, then bin on the input clock.
pub(crate) fn interval_peaks(a: &Audio, ends: &[usize]) -> Result<Vec<Peak>> {
    ensure!(
        ends.last() == Some(&a.frames()) && ends.windows(2).all(|w| w[0] < w[1]),
        "invalid peak intervals"
    );
    let channels = a.data.iter().map(Vec::as_slice);
    let ends = ends.iter().copied();
    match a.rate {
        ..96000 => scan_bins::<12, 4>(channels, a.frames(), ends),
        96000..192000 => scan_bins::<24, 2>(channels, a.frames(), ends),
        _ => {
            // At 192 kHz and above ebur128 uses sample peaks.
            let mut start = 0;
            let mut out = vec![];
            for end in ends {
                io::check()?;
                let mut peak = Peak::default();
                for (channel, x) in a.data.iter().enumerate() {
                    for (i, v) in x[start..end].iter().enumerate() {
                        if v.abs() > peak.linear {
                            peak = Peak {
                                sample: start + i,
                                phase: 0,
                                channel,
                                linear: v.abs(),
                            };
                        }
                    }
                }
                out.push(peak);
                start = end;
            }
            Ok(out)
        }
    }
}

fn scan_bins<'a, const TAPS: usize, const FACTOR: usize>(
    channels: impl IntoIterator<Item = &'a [f32]>,
    n: usize,
    ends: impl ExactSizeIterator<Item = usize> + Clone,
) -> Result<Vec<Peak>> {
    let mut out = vec![Peak::default(); ends.len()];
    let h = kernel::<TAPS, FACTOR>();
    let delay = TAPS / 2;
    for (channel, ch) in channels.into_iter().enumerate() {
        ensure!(ch.len() == n, "peak scan length mismatch");
        if ch.iter().all(|x| *x == 0.) {
            continue;
        }
        let mut bins = ends.clone().zip(&mut out);
        let (mut end, mut block) = bins.next().expect("non-empty peak intervals");
        let mut history = [0f32; 48];
        for i in 0..n + TAPS - 1 {
            if i % 16384 == 0 {
                io::check()?;
            }
            let v = ch.get(i).copied().unwrap_or(0.);
            ensure!(v.is_finite(), "non-finite peak input");
            let pos = TAPS - 1 - i % TAPS;
            history[pos] = v;
            history[pos + TAPS] = v;
            let mut y = [0f32; FACTOR];
            for (&z, taps) in history[pos..].iter().zip(&h) {
                for (sum, &c) in y.iter_mut().zip(taps) {
                    *sum += z * c;
                }
            }
            let sample = i.saturating_sub(delay).min(n - 1);
            if sample >= end {
                (end, block) = bins.next().expect("intervals cover input");
            }
            let raw = if (delay..n + delay).contains(&i) {
                ch[sample].abs()
            } else {
                0.
            };
            for (phase, z) in y.into_iter().enumerate() {
                let linear = if phase == 0 {
                    z.abs().max(raw)
                } else {
                    z.abs()
                };
                if linear > block.linear {
                    *block = Peak {
                        sample,
                        phase: phase as u8,
                        channel,
                        linear,
                    };
                }
            }
        }
    }
    Ok(out)
}

pub fn trace(a: &Audio) -> Result<Vec<Peak>> {
    ensure!(a.rate == io::RATE, "timed peak scan requires 48 kHz");
    let frames = a.frames();
    let scratch = frames.div_ceil(BLOCK).saturating_mul(size_of::<Peak>());
    let plan = io::parallel::Plan::cpu(a.channels(), frames, scratch);
    if plan.jobs() == 1 {
        return scan(a.data.iter().map(Vec::as_slice), frames);
    }
    // At most one time series per lane, independent of the track count.
    let stride = a.channels().div_ceil(plan.jobs());
    let parts = plan.map(
        "analysis:peak_traces",
        a.data.chunks(stride).collect(),
        |part| scan(part.iter().map(Vec::as_slice), frames),
    )?;
    let mut parts = parts.into_iter().enumerate();
    let (_, mut out) = parts.next().unwrap();
    for (index, part) in parts {
        for (dst, mut peak) in out.iter_mut().zip(part) {
            // As in scan_bins, the first channel wins exact ties.
            if peak.linear > dst.linear {
                peak.channel += index * stride;
                *dst = peak;
            }
        }
    }
    Ok(out)
}

/// Select in descending level order with a 50 ms exclusion around each
/// reported event. An equal level at an earlier sample wins.
pub fn hotspots(trace: &[Peak], threshold: f64, top_n: usize) -> Vec<Peak> {
    const SPACING_4X: usize = 50 * BLOCK * 4;
    let mut peaks: Vec<_> = trace
        .iter()
        .copied()
        .filter(|p| p.dbtp().is_some_and(|v| v > threshold))
        .collect();
    peaks.sort_by(|a, b| {
        b.linear
            .total_cmp(&a.linear)
            .then((a.sample, a.phase).cmp(&(b.sample, b.phase)))
    });
    let mut used = std::collections::BTreeSet::new();
    peaks
        .into_iter()
        .filter(|p| {
            let t = 4 * p.sample + usize::from(p.phase);
            let lo = t.saturating_sub(SPACING_4X - 1);
            let hi = t.saturating_add(SPACING_4X - 1);
            if used.range(lo..=hi).next().is_some() {
                return false;
            }
            used.insert(t)
        })
        .take(top_n)
        .collect()
}
pub fn peak_hotspots(a: &Audio, threshold_dbtp: f64, top_n: usize) -> Result<Vec<Peak>> {
    Ok(hotspots(&trace(a)?, threshold_dbtp, top_n))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn track_batches_keep_peak_ties_and_individual_meters() -> Result<()> {
        let n = 96_017;
        let mut a = Audio::new(vec![vec![0.; n]; 13]);
        for k in [1, 3, 5, 8, 12] {
            for (i, v) in a.data[k].iter_mut().enumerate() {
                *v = ((i * 31 % 103) as f32 - 51.) * (k as f32 / 800.);
            }
        }
        a.data[3][n - 1] = 1.75;
        a.data[9] = a.data[3].clone();
        let evaluate = || -> Result<_> {
            let peaks = trace(&a)?
                .into_iter()
                .map(|p| (p.linear.to_bits(), p.sample, p.phase, p.channel))
                .collect::<Vec<_>>();
            Ok((crate::meter(&a, true)?, peaks))
        };
        let serial = io::parallel::with_limit(Some(1), evaluate)?;
        assert_eq!(serial.1.last().unwrap().3, 3);
        for jobs in [2, 3, 8] {
            assert_eq!(serial, io::parallel::with_limit(Some(jobs), evaluate)?);
        }
        Ok(())
    }
    #[test]
    fn hotspot_spacing_uses_quarter_samples() -> Result<()> {
        let mut x = vec![0.; 2600];
        x[99..=100].fill(0.9);
        x[2499] = 1.;
        let peaks = peak_hotspots(&Audio::new(vec![x]), -1., 2)?;
        assert_eq!((peaks[0].sample, peaks[0].phase), (99, 2));
        assert_eq!(peaks.len(), 1);

        // Check both sides of the exclusion window with the later peak louder.
        let early = Peak {
            sample: 99,
            phase: 2,
            linear: 1.,
            ..Default::default()
        };
        for phase in 0..4 {
            let late = Peak {
                sample: 2499,
                phase,
                linear: 1.1,
                ..Default::default()
            };
            let hot = hotspots(&[early, late], -1., 2);
            assert_eq!(hot[0].sample, late.sample);
            assert_eq!(hot.len(), if phase < 2 { 1 } else { 2 });
        }
        Ok(())
    }

    #[test]
    fn meter_parity_and_clock() -> Result<()> {
        for n in [1, 47, 48, 49, 16391] {
            let mut x = vec![0.; n];
            x[n - 1] = 0.7;
            let a = Audio::new(vec![vec![0.; n], x]);
            let p = trace(&a)?;
            assert_eq!(p.last().unwrap().sample, n - 1);
            assert_eq!(p.last().unwrap().channel, 1);
            assert_eq!(p.last().unwrap().phase, 0);
            assert_eq!(
                p.last().unwrap().dbtp(),
                crate::meter(&a, false)?["true_peak_dbtp"].as_f64()
            );
        }
        let mut x = vec![0.; 16501];
        for j in [47, 100, 16383] {
            x[j] = 0.9;
            x[j + 1] = 0.9;
        }
        let a = Audio::new(vec![x]);
        let hot = peak_hotspots(&a, 0., 10)?;
        assert_eq!(hot.len(), 2);
        assert_eq!((hot[0].sample, hot[0].phase), (47, 2));
        assert_eq!(
            hot[0].dbtp(),
            crate::meter(&a, false)?["true_peak_dbtp"].as_f64()
        );
        assert!(peak_hotspots(&Audio::new(vec![vec![0.; 100]]), -60., 1)?.is_empty());
        Ok(())
    }
}
