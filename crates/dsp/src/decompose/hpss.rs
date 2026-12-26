//! Stereo-linked median HPSS. Split each prior with its own evidence so a
//! drum attack cannot pull a coincident sustained prior into the short pass.
use super::{METHODS, N, Pair, accumulate, overlap_add, pow, sine_window, stft};
use anyhow::Result;
use mr_io::{self as io, Audio};
use rustfft::{FftPlanner, num_complex::Complex64 as Z};
use std::collections::VecDeque;

const SHORT: usize = 1024;
const HOP: usize = SHORT / 2;
const RADIUS: usize = 4;
const WIDTH: usize = 2 * RADIUS + 1;

fn median(mut v: [f64; WIDTH]) -> f64 {
    *v.select_nth_unstable_by(RADIUS, f64::total_cmp).1
}

struct Spectrum {
    bins: Vec<Pair>,
    power: Vec<f64>,
}

fn transients(a: &Audio) -> Result<Audio> {
    let _prof = io::profile::span("decompose:hpss_transients");
    let n = a.frames();
    let frames = n.div_ceil(HOP) + 1;
    let w = sine_window(SHORT);
    let mut plan = FftPlanner::new();
    let f = plan.plan_fft_forward(SHORT);
    let inv = plan.plan_fft_inverse(SHORT);
    let mut buf = vec![Z::default(); SHORT];
    let mut result = vec![vec![0.; n]; 2];
    let mut masked = vec![[Z::default(); 2]; HOP + 1];
    let mut ring = VecDeque::with_capacity(WIDTH);
    for t in 0..frames {
        io::check()?;
        let base = t.saturating_sub(RADIUS);
        while base + ring.len() < frames.min(t + RADIUS + 1) {
            let bins = stft(a, base + ring.len(), &w, f.as_ref());
            let power = bins.iter().copied().map(pow).collect();
            ring.push_back(Spectrum { bins, power });
        }
        let row = &ring[t - base];
        for (k, pair) in masked.iter_mut().enumerate() {
            // Time outside the file is silence. Replicate edge bins in
            // frequency, so a first/last-sample impulse still has full support.
            let h = median(std::array::from_fn(|i| {
                (t + i)
                    .checked_sub(RADIUS)
                    .filter(|&j| j < frames)
                    .map_or(0., |j| ring[j - base].power[k])
            }));
            let p = median(std::array::from_fn(|i| {
                row.power[(k + i).saturating_sub(RADIUS).min(HOP)]
            }));
            // Steady sidelobes can have similar horizontal and vertical
            // medians. Only route transient energy above the local baseline.
            // Both channels receive the same real gain, retaining phase.
            let excess = (row.power[k] - h).max(0.);
            let weight = if p > 0. && excess > 0. {
                (p / (p + h)) * (excess / row.power[k])
            } else {
                0.
            };
            *pair = row.bins[k].map(|x| x * weight);
        }
        overlap_add(&masked, t, &w, inv.as_ref(), &mut buf, &mut result, None);
        if t >= RADIUS {
            ring.pop_front();
        }
    }
    let transient = Audio::at_rate(
        result
            .into_iter()
            .map(|c| c.into_iter().map(|v| v as f32).collect())
            .collect(),
        a.rate,
    );
    transient.valid()?;
    Ok(transient)
}

fn add_stems(mix: &mut Audio, stems: &[Audio], sign: f64) -> Result<()> {
    for (c, channel) in mix.data.iter_mut().enumerate() {
        for (i, sample) in channel.iter_mut().enumerate() {
            if i % 65536 == 0 {
                io::check()?;
            }
            let assigned = stems.iter().map(|s| f64::from(s.data[c][i])).sum::<f64>();
            *sample = (f64::from(*sample) + sign * assigned) as f32;
        }
    }
    mix.valid()
}

pub(super) fn settings() -> serde_json::Value {
    serde_json::json!({"transient_window":SHORT,"transient_hop":HOP,"harmonic_window":N,
        "harmonic_hop":N/2,"median_frames":WIDTH,"median_bins":WIDTH,"stereo_linked":true})
}

pub(super) fn accumulate_both(
    a: &Audio,
    priors: &[Audio],
    sums: &mut [Vec<Vec<f64>>],
) -> Result<()> {
    // HPSS is nonlinear: masking the mix independently would punch a hole
    // in an attack wherever it coincides with a sustained note. Partition
    // each prior and the unassigned residual, then sum on each branch.
    let (mut mix, mut parts) = {
        let mut residue = a.clone();
        add_stems(&mut residue, priors, -1.)?;
        let lanes = std::iter::once(&residue).chain(priors).collect::<Vec<_>>();
        // Each task owns one stereo f64 overlap-add buffer and its f32
        // output. Never change the order of the subsequent summations.
        let plan = io::parallel::Plan::cpu(lanes.len(), a.frames(), a.frames().saturating_mul(24));
        if plan.jobs() == 1 {
            let mix = transients(&residue)?;
            drop(residue);
            (
                mix,
                priors.iter().map(transients).collect::<Result<Vec<_>>>()?,
            )
        } else {
            let mut parts = plan.map("decompose:transients", lanes, transients)?;
            (parts.remove(0), parts)
        }
    };
    add_stems(&mut mix, &parts, 1.)?;
    accumulate(&mix, &parts, METHODS[2], SHORT, sums)?;
    // Reuse the percussive buffers for their time-domain complement.
    // Both Wiener passes accumulate into the same f64 object tracks.
    for (part, source) in std::iter::once(&mut mix)
        .chain(&mut parts)
        .zip(std::iter::once(a).chain(priors))
    {
        for (y, x) in part
            .data
            .iter_mut()
            .flatten()
            .zip(source.data.iter().flatten())
        {
            *y = x - *y;
        }
    }
    accumulate(&mix, &parts, METHODS[2], N, sums)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompose::{Split, TRANSIENT_WIENER, split};
    use std::f64::consts::TAU;

    fn energy(x: &[f32]) -> f64 {
        x.iter().map(|&v| f64::from(v).powi(2)).sum()
    }

    #[test]
    fn parallel_priors_keep_the_serial_wiener_result() -> Result<()> {
        let tone = |hz: f64| {
            let x: Vec<f32> = (0..96_019)
                .map(|i| (0.1 * (TAU * hz * i as f64 / 44100.).cos()) as f32)
                .collect();
            Audio::at_rate(vec![x.clone(), x], 44100)
        };
        let mix = tone(428.);
        let priors = [tone(440.), tone(60.), tone(880.)];
        let run = || split(&mix, &priors, TRANSIENT_WIENER);
        let a = io::parallel::with_limit(Some(1), run)?;
        let b = io::parallel::with_limit(Some(3), run)?;
        assert_eq!(a.error, b.error);
        assert_eq!(a.residual.data, b.residual.data);
        for (x, y) in a.stems.iter().zip(&b.stems) {
            assert_eq!(x.data, y.data);
        }
        Ok(())
    }

    #[test]
    fn linked_masks_follow_structure() -> Result<()> {
        let n = 48013;
        let mut pulses = Audio::new(vec![vec![0.; n]; 2]);
        for i in [0, 12309, 24000, n - 1] {
            pulses.data[0][i] = 0.7;
            pulses.data[1][i] = -0.35;
        }
        let transient = transients(&pulses)?;
        for (x, y) in pulses
            .data
            .iter()
            .flatten()
            .zip(transient.data.iter().flatten())
        {
            assert!((x - y).abs() < 1e-6);
        }
        let tone = Audio::new(vec![
            (0..n)
                .map(|i| (TAU * 937.5 * i as f64 / 48000.).cos() as f32)
                .collect();
            2
        ]);
        let transient = transients(&tone)?;
        let interior = 4096..n - 4096;
        assert!(
            energy(&transient.data[0][interior.clone()]) < energy(&tone.data[0][interior]) * 0.001
        );
        Ok(())
    }

    #[test]
    fn transient_locality_and_joint_reconstruction() -> Result<()> {
        let n = 48013;
        let hit = 20789;
        let mut drums = Audio::new(vec![vec![0.; n]; 2]);
        let mut tone = drums.clone();
        let mut mix = drums.clone();
        for ch in 0..2 {
            drums.data[ch][hit] = 0.72;
            for i in 0..n {
                let phase = TAU * i as f64 / 48000.;
                tone.data[ch][i] =
                    (0.12 * (phase * 411.).sin() + 0.06 * (phase * 2590.).cos()) as f32;
                mix.data[ch][i] = tone.data[ch][i] + drums.data[ch][i];
            }
        }
        let priors = [drums, tone];
        let old = split(&mix, &priors, METHODS[2])?;
        let new = split(&mix, &priors, TRANSIENT_WIENER)?;
        let before = |s: &Split| energy(&s.stems[0].data[0][hit - 2048..hit - 96]);
        let only_drums = split(&mix, &priors[..1], TRANSIENT_WIENER)?;
        assert!(before(&new) < before(&old) * 0.5);
        assert!(before(&only_drums) < before(&old) * 0.5);
        assert!(new.stems[0].data[0][hit] > 0.4);
        assert!(new.error < 1e-6);
        for ch in 0..2 {
            for i in 0..n {
                let sum = new.stems.iter().map(|s| s.data[ch][i] as f64).sum::<f64>()
                    + new.residual.data[ch][i] as f64;
                assert!((sum - mix.data[ch][i] as f64).abs() < 1e-6);
            }
        }
        Ok(())
    }
}
