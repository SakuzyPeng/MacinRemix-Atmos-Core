//! Joint complex projection. Use the earlier channel as the object's clock.
//! The complementary stereo image is synthesized before destination edits.
use super::*;
use crate::{
    decompose::{Pair, pow, stft_centered},
    directional::gains,
};
use mr_spec::{
    scene::MAX_COMPONENTS,
    spatial::{Observation, Path, Selection},
};
use rustfft::Fft;
use serde_json::{Value, json};

pub struct Extraction {
    pub mono: Vec<Vec<f32>>,
    pub report: Value,
}

const HOP: usize = SHORT / 2;
fn fade(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

/// Gain at an interval-relative index. Only interior cuts need a fade.
pub fn selection_fade(rate: u32, start: usize, end: usize, frames: usize) -> impl Fn(usize) -> f32 {
    let n = end - start;
    let edge = (n / 4).min(mr_io::ms_frames(5., rate));
    move |i| {
        let d = if start == 0 { n } else { i }.min(if end == frames { n } else { n - 1 - i });
        fade((d + 1) as f64 / (edge + 1) as f64) as f32
    }
}

fn observation(path: &Path, sample: usize) -> Observation {
    let points = &path.observations;
    let i = points.partition_point(|p| p.sample <= sample);
    let a = points[i.saturating_sub(1)];
    let b = points[i.min(points.len() - 1)];
    for p in [a, b] {
        if let Some(onset) = p.onset
            && onset.abs_diff(sample) <= SHORT
        {
            return p;
        }
    }
    let gap = b.sample - a.sample;
    if gap == 0 || gap > LONG {
        let mut p = if sample.abs_diff(a.sample) <= sample.abs_diff(b.sample) {
            a
        } else {
            b
        };
        p.confidence *= fade(2. - sample.abs_diff(p.sample) as f64 / (LONG / 2) as f64);
        return p;
    }
    let t = (sample - a.sample) as f64 / gap as f64;
    let lerp = |x: f64, y: f64| x + t * (y - x);
    Observation {
        onset: None,
        sample,
        pan: lerp(a.pan, b.pan),
        right_lead_samples: Some(lerp(
            a.right_lead_samples.unwrap_or(0.),
            b.right_lead_samples.unwrap_or(0.),
        )),
        confidence: lerp(a.confidence, b.confidence),
    }
}
fn steering(p: Observation, k: usize) -> Pair {
    let [l, r] = gains(p.pan);
    let d = p.right_lead_samples.unwrap_or(0.);
    [
        phase(k, SHORT, -d.max(0.)) * l,
        phase(k, SHORT, d.min(0.)) * r,
    ]
}
// The attack may have a different transfer in each band. Refine the
// steering vector only where energy rises above the preceding window
// and the measured level sign supports the leading ear. Keep its clock.
fn attack_vector(base: Pair, x: Pair, background: Pair, right: bool) -> Pair {
    let e = pow(x);
    let near = x[usize::from(right)];
    let near_power = near.norm_sqr();
    if e < 1e-20 || near_power < 0.5 * e {
        return base;
    }
    let onset = fade((e / (pow(background) + 1e-20) - 2.) / 6.);
    let side = fade((near_power / e - 0.50) / 0.16);
    let support = fade((project(base, x).norm_sqr() / e - 0.40) / 0.34);
    let mix = onset * side * support;
    let anchor = near.conj() / (near_power * e).sqrt();
    let mut g = base;
    for j in 0..2 {
        g[j] = base[j] * (1. - mix) + x[j] * anchor * mix;
    }
    let norm = pow(g).sqrt();
    g.map(|v| v / norm)
}

fn project(g: Pair, x: Pair) -> Z {
    g[0].conj() * x[0] + g[1].conj() * x[1]
}

fn synth(fft: &dyn Fft<f64>, w: &[f64], buf: &mut [Z], out: &mut [f32], center: usize) {
    buf[0].im = 0.;
    buf[HOP].im = 0.;
    for k in 1..HOP {
        buf[SHORT - k] = buf[k].conj();
    }
    fft.process(buf);
    for (j, z) in buf.iter().enumerate() {
        if let Some(y) = out.get_mut((center + j).wrapping_sub(HOP)) {
            *y += (z.re * w[j] / SHORT as f64) as f32;
        }
    }
}

/// Apply the same frozen transfer to the priors as to the mix. This is
/// needed by complex-consistency, which directly adds prior PCM back.
/// Only the selected interval is buffered. Priors are *not* extra objects.
pub fn extract(
    a: &mut Audio,
    priors: &mut [Audio],
    start: usize,
    end: usize,
    targets: &[&Selection],
) -> Result<Extraction> {
    extract_routed(
        a,
        priors,
        start,
        end,
        targets,
        &vec![false; targets.len()],
        90.,
    )
}

// Preserve inherited bass in the original stereo paths, including priors.
// Filter the projected image AND its mono object with the same linear-phase
// complement. Explicitly routed neighbours keep their full bandwidth.
pub fn extract_routed(
    a: &mut Audio,
    priors: &mut [Audio],
    start: usize,
    end: usize,
    targets: &[&Selection],
    inherit: &[bool],
    hz: f64,
) -> Result<Extraction> {
    ensure!(inherit.len() == targets.len(), "spatial routing mismatch");
    a.project_stereo()?;
    ensure!(
        start < end && end <= a.frames() && (1..=MAX_COMPONENTS).contains(&targets.len()),
        "invalid spatial interval/count"
    );
    for p in priors.iter() {
        p.project_stereo()?;
        ensure!(
            p.rate == a.rate && p.frames() == a.frames(),
            "unaligned spatial prior"
        );
    }
    for t in targets {
        t.validate(start, end, a.rate)?
    }
    let n = end - start;
    let k = targets.len();
    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft_forward(SHORT);
    let inv = planner.plan_fft_inverse(SHORT);
    let w: Vec<_> = (0..SHORT)
        .map(|i| (std::f64::consts::PI * i as f64 / SHORT as f64).sin())
        .collect();
    let mut mono = vec![vec![0f32; n]; k];
    let mut images = vec![[vec![0f32; n], vec![0f32; n]]; 1 + priors.len()];
    let preserve = inherit.contains(&true);
    let mixed = preserve && inherit.contains(&false);
    let mut inherited = if mixed { images.clone() } else { Vec::new() };
    let mut obj = vec![vec![Z::default(); SHORT]; k];
    let mut buf = [vec![Z::default(); SHORT], vec![Z::default(); SHORT]];
    let mut filters = vec![[[Z::default(); 2]; 2]; HOP + 1];
    let mut extra = if mixed { filters.clone() } else { Vec::new() };
    for t in 0..=n.div_ceil(HOP) {
        io::check()?;
        let offset = t * HOP;
        let center = start + offset;
        let row = stft_centered(a, center, &w, fft.as_ref(), start..end);
        let points: Vec<_> = targets
            .iter()
            .map(|target| observation(&target.path, center))
            .collect();
        let background: Vec<_> = points
            .iter()
            .map(|p| {
                p.onset
                    .filter(|&s| {
                        s.abs_diff(center) <= SHORT
                            && p.right_lead_samples.is_some_and(|d| d.abs() >= 2.)
                    })
                    .map(|s| {
                        stft_centered(a, s.saturating_sub(SHORT), &w, fft.as_ref(), start..end)
                    })
            })
            .collect();
        for (bin, &x) in row.iter().enumerate() {
            let energy = pow(x).max(1e-24);
            let mut weights = [0.; MAX_COMPONENTS];
            let mut g = [[Z::default(); 2]; MAX_COMPONENTS];
            let mut sum = 0.;
            for (i, &p) in points.iter().enumerate() {
                g[i] = steering(p, bin);
                if let Some(bg) = &background[i] {
                    g[i] = attack_vector(g[i], x, bg[bin], p.right_lead_samples.unwrap() > 0.);
                }
                let agreement = project(g[i], x).norm_sqr() / energy;
                // Competition precedes per-object edits: reducing one target
                // returns that share to the source, not to its neighbours.
                weights[i] = fade((agreement - 0.86) / 0.135) * fade(p.confidence / 0.4);
                sum += weights[i];
            }
            let mut h = [[[Z::default(); 2]; 2]; 2];
            for (i, target) in targets.iter().enumerate() {
                let conf = points[i].confidence;
                let mask = weights[i] / sum.max(1.)
                    * target.strength
                    * fade((conf - target.threshold) / 0.25);
                obj[i][bin] = project(g[i], x) * mask;
                for (u, hrow) in h[usize::from(mixed && inherit[i])].iter_mut().enumerate() {
                    for (v, z) in hrow.iter_mut().enumerate() {
                        *z += mask * g[i][u] * g[i][v].conj();
                    }
                }
            }
            filters[bin] = h[0];
            if mixed {
                extra[bin] = h[1];
            }
        }
        for (y, spectrum) in mono.iter_mut().zip(&mut obj) {
            synth(inv.as_ref(), &w, spectrum, y, offset);
        }
        for (i, output) in images.iter_mut().enumerate() {
            let prior;
            let input = if i == 0 {
                &row
            } else {
                prior = stft_centered(&priors[i - 1], center, &w, fft.as_ref(), start..end);
                &prior
            };
            for (output, filters) in std::iter::once((output, &filters))
                .chain(inherited.get_mut(i).map(|out| (out, &extra)))
            {
                for (bin, &[l, r]) in input.iter().enumerate() {
                    for (ch, h) in buf.iter_mut().zip(filters[bin]) {
                        ch[bin] = h[0] * l + h[1] * r;
                    }
                }
                for (y, spectrum) in output.iter_mut().zip(&mut buf) {
                    synth(inv.as_ref(), &w, spectrum, y, offset);
                }
            }
        }
    }
    if preserve {
        for (y, &keep) in mono.iter_mut().zip(inherit) {
            if keep {
                *y = crate::crossover::split(a.rate, y, hz, true)?.1;
            }
        }
        for (i, image) in images.iter_mut().enumerate() {
            for (ch, y) in image.iter_mut().enumerate() {
                if mixed {
                    let (_, hi) = crate::crossover::split(a.rate, &inherited[i][ch], hz, true)?;
                    for (v, h) in y.iter_mut().zip(hi) {
                        *v += h;
                    }
                } else {
                    *y = crate::crossover::split(a.rate, y, hz, true)?.1;
                }
            }
        }
    }
    let frames = a.frames();
    let ramp = selection_fade(a.rate, start, end, frames);
    let mut source_energy = 0.;
    let mut residual_energy = 0.;
    let mut error = 0f64;
    for y in &mut mono {
        for (j, x) in y.iter_mut().enumerate() {
            *x *= ramp(j);
        }
    }
    let mut fractions = vec![];
    for (i, (image, signal)) in images
        .into_iter()
        .zip(std::iter::once(&mut *a).chain(priors))
        .enumerate()
    {
        for (ch, y) in signal.data.iter_mut().zip(image) {
            for (j, (x, dry)) in ch[start..end].iter_mut().zip(y).enumerate() {
                let orig = f64::from(*x);
                let removed = f64::from(dry * ramp(j));
                *x = (orig - removed) as f32;
                error = error.max((orig - removed - f64::from(*x)).abs());
                if i == 0 {
                    source_energy += orig * orig;
                    residual_energy += f64::from(*x).powi(2);
                }
            }
        }
    }
    for y in &mut mono {
        let energy = y.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        ensure!(energy.is_finite(), "nonfinite spatial object");
        fractions.push(energy / source_energy.max(1e-24));
        y.resize(frames, 0.);
        y.copy_within(..n, start);
        y[..start].fill(0.);
    }
    ensure!(
        error < 1e-6 && residual_energy.is_finite(),
        "spatial reconstruction error {error}"
    );
    Ok(Extraction {
        mono,
        report: json!({"interval":[start,end],"mono_energy_fractions":fractions,
        "residual_energy_fraction":residual_energy/source_energy.max(1e-24),
        "max_reconstruction_error":error,"reference":"complex_projection_v1","retained_low_hz":preserve.then_some(hz)}),
    })
}

#[cfg(test)]
mod checks {
    use super::*;
    fn energy(x: &[f32]) -> f64 {
        x.iter().map(|&v| f64::from(v).powi(2)).sum()
    }
    fn score(x: &[f32], y: &[f32]) -> f64 {
        x.iter()
            .zip(y)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum::<f64>()
            / (energy(x) * energy(y)).sqrt()
    }
    #[test]
    fn delay_projection_is_local_and_linear() -> Result<()> {
        let x = tests::noise(26000);
        let a = Audio::new(vec![
            x[..24000].iter().map(|s| s * 0.6).collect(),
            x[32..24032].to_vec(),
        ]);
        let mut targets: Vec<_> = estimate(&a, 2048, 20041)?
            .into_iter()
            .map(Selection::new)
            .collect();
        assert_eq!(targets.len(), 1);
        let run = |t: &Selection| -> Result<_> {
            let mut y = a.clone();
            let mut prior = [a.clone()];
            let e = extract(&mut y, &mut prior, 2048, 20041, &[t])?;
            assert_eq!(y.data, prior[0].data);
            assert_eq!(y.data[0][..2048], a.data[0][..2048]);
            assert_eq!(y.data[1][20041..], a.data[1][20041..]);
            assert!(e.report["max_reconstruction_error"].as_f64().unwrap() < 1e-6);
            Ok((y, e.mono.into_iter().next().unwrap()))
        };
        let (res, mono) = run(&targets[0])?;
        let ratio = energy(&res.data[1][3000..19000]) / energy(&a.data[1][3000..19000]);
        let corr = score(&mono[3000..19000], &a.data[1][3000..19000]);
        assert!(ratio < 0.05 && corr > 0.97, "{ratio} {corr}");
        targets[0].strength = 0.;
        let (y, z) = run(&targets[0])?;
        assert_eq!(y.data, a.data);
        assert_eq!(energy(&z), 0.);
        Ok(())
    }
    #[test]
    fn onset_refinement_is_directional() {
        let base = [Z::new(0., -0.6), Z::new(0.8, 0.)];
        let transient = [Z::new(0.44, -0.32), Z::new(1., 0.)];
        let silent = [Z::default(); 2];
        assert_eq!(attack_vector(base, transient, transient, true), base);
        assert_eq!(attack_vector(base, transient, silent, false), base);
        let g = attack_vector(base, transient, silent, true);
        assert!(project(g, transient).norm_sqr() > 0.99 * pow(transient));
        assert!((pow(g) - 1.).abs() < 1e-10);
    }

    #[test]
    fn simultaneous_spectra_and_independent_controls() -> Result<()> {
        let a = track::chord(48000, 3);
        let mut t: Vec<_> = estimate(&a, 0, 48000)?
            .into_iter()
            .map(Selection::new)
            .collect();
        let run = |t: &[Selection]| {
            extract(
                &mut a.clone(),
                &mut [],
                0,
                48000,
                &t.iter().collect::<Vec<_>>(),
            )
        };
        let out = run(&t)?;
        for (i, y) in out.mono.iter().enumerate() {
            for (j, k) in [37., 123., 251.].iter().enumerate() {
                let reference: Vec<_> = (0..48000)
                    .map(|n| (TAU * k * n as f64 / LONG as f64).sin() as f32)
                    .collect();
                let r = score(y, &reference);
                assert!(
                    if i == j { r > 0.88 } else { r.abs() < 0.06 },
                    "{i}/{j} {r}"
                );
            }
        }
        t[1].threshold = 1.;
        let muted = run(&t)?;
        assert_eq!(energy(&muted.mono[1]), 0.);
        assert_eq!(muted.mono[0], out.mono[0]);
        assert_eq!(muted.mono[2], out.mono[2]);
        Ok(())
    }
}
