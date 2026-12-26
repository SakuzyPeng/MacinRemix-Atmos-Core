//! Fit delay to the phases across each level cluster, not to the phase
//! of a single bin. Periodic peaks and diffuse energy are left unassigned.
use super::*;
use crate::decompose::{H, N, Pair, pow, stft_centered, window};
use mr_spec::{
    scene::MAX_COMPONENTS,
    spatial::{Observation, Path},
};

#[derive(Clone, Copy)]
struct Candidate {
    point: Observation,
    energy: f64,
    frequency: f64,
    attack: bool,
}
impl Candidate {
    fn distance(&self, other: &Self, rate: u32) -> f64 {
        let freq = (self.frequency.max(1.) / other.frequency.max(1.))
            .log2()
            .abs()
            .min(4.);
        (self.point.lateral(rate) - other.point.lateral(rate)).abs()
            + 0.10 * freq
            + 0.25 * (self.point.pan - other.point.pan).abs()
    }
}

struct Bin {
    k: usize,
    energy: f64,
    pan: f64,
    product: Z,
}

// Each group is small. Reuse the same phasors across all delay hypotheses
// and all frames. Use amplitude weights so a loud sub cannot decide timing.
fn fit(rate: u32, bins: &[Bin], sample: usize, rot: &[Vec<Z>]) -> Option<Candidate> {
    let energy = bins.iter().map(|b| b.energy).sum::<f64>();
    let mean = |f: fn(&Bin) -> f64| bins.iter().map(|b| f(b) * b.energy).sum::<f64>() / energy;
    let pan = mean(|b| b.pan).clamp(-1., 1.);
    let frequency = mean(|b| b.k as f64) * rate as f64 / N as f64;
    let mut delay = None;
    let mut confidence = 1.;
    if pan.abs() < 0.995 {
        let mut sum = 0.;
        let limit = delay_limit(rate) as usize;
        let scores = &mut [0.; 97][..2 * limit + 1];
        let mut strong = 0.;
        let mut z0 = 0.;
        for b in bins {
            let weight = b.product.norm().sqrt();
            if weight == 0. {
                continue;
            }
            let z = b.product / weight;
            z0 += z.re;
            strong += weight;
            if b.k < bounds(150, N, rate) || b.k >= bounds(9600, N, rate) {
                continue;
            }
            sum += weight;
            for (s, r) in scores.iter_mut().zip(&rot[b.k]) {
                *s += z.re * r.re - z.im * r.im;
            }
        }
        if strong == 0. {
            return None;
        }
        let rho = z0 / strong;
        if rho >= 0.96 {
            confidence = rho;
            delay = Some(0.);
        } else {
            if sum < 0.12 * strong || rho < -0.92 {
                return None;
            }
            let best = (0..scores.len()).max_by(|&i, &j| scores[i].total_cmp(&scores[j]))?;
            let amp = scores[best];
            let rival = scores
                .iter()
                .enumerate()
                .filter(|(i, _)| i.abs_diff(best) > 8)
                .map(|(_, s)| *s)
                .fold(0., f64::max);
            if !(1..2 * limit).contains(&best) || amp < 0.72 * sum || rival > 0.88 * amp {
                return None;
            }
            let sub = (scores[best + 1] - scores[best - 1])
                / (2. * (2. * amp - scores[best - 1] - scores[best + 1]).max(1e-24));
            delay = Some(best as f64 - limit as f64 + sub.clamp(-0.5, 0.5));
            confidence = amp / sum;
        }
    }
    Some(Candidate {
        energy,
        frequency,
        attack: false,
        point: Observation {
            onset: None,
            sample,
            pan,
            right_lead_samples: delay,
            confidence: confidence.min(1.),
        },
    })
}
fn peaks(rate: u32, row: &[Pair], sample: usize, rot: &[Vec<Z>]) -> Vec<Candidate> {
    let total = row.iter().copied().map(pow).sum::<f64>();
    if total < 1e-10 {
        return vec![];
    }
    let mut bins = vec![];
    let mut hist = [0.; 41];
    for (k, &pair) in row.iter().enumerate().take(bounds(20000, N, rate)).skip(2) {
        let energy = pow(pair);
        if energy < total * 1e-6 {
            continue;
        }
        let pan = std::f64::consts::FRAC_2_PI * 2. * pair[1].norm().atan2(pair[0].norm()) - 1.;
        let product = pair[0] * pair[1].conj();
        let bucket = ((pan + 1.) * 20.).round() as usize;
        hist[bucket] += energy;
        bins.push(Bin {
            k,
            energy,
            pan,
            product,
        });
    }
    let mut result = vec![];
    for _ in 0..6 {
        let i = (0..41)
            .max_by(|&i, &j| hist[i].total_cmp(&hist[j]))
            .unwrap();
        if hist[i] < 0.019 * total {
            break;
        }
        let x = i as f64 / 20. - 1.;
        hist[i.saturating_sub(3)..=(i + 3).min(40)].fill(0.);
        let (part, rest): (Vec<_>, Vec<_>) =
            bins.into_iter().partition(|b| (b.pan - x).abs() < 0.145);
        bins = rest;
        let mut accept = |c: Candidate| {
            if c.energy >= 0.04 * total
                && result.iter().all(|p: &Candidate| {
                    (p.point.lateral(rate) - c.point.lateral(rate)).abs() > 0.22
                })
            {
                result.push(c);
            }
        };
        if let Some(c) = fit(rate, &part, sample, rot) {
            accept(c);
        } else {
            // Equal level ratios can conceal two opposite delays. Only split
            // this level cluster if independent bands support distinct paths.
            let mut votes = vec![];
            for range in [150, 2400, 5200, 9600].windows(2) {
                let lo = part.partition_point(|b| b.k < bounds(range[0], N, rate));
                let hi = part.partition_point(|b| b.k < bounds(range[1], N, rate));
                if hi - lo >= 10
                    && let Some(c) = fit(rate, &part[lo..hi], sample, rot)
                    && c.point.confidence > 0.85
                    && c.energy >= 0.06 * total
                {
                    votes.push(c);
                }
            }
            if votes.iter().any(|a| {
                votes
                    .iter()
                    .any(|b| (a.point.lateral(rate) - b.point.lateral(rate)).abs() > 0.45)
            }) {
                votes.into_iter().for_each(accept);
            }
        }
    }
    result.sort_by(|a, b| b.energy.total_cmp(&a.energy));
    result.truncate(MAX_COMPONENTS);
    result
}

pub fn estimate(a: &Audio, start: usize, end: usize) -> Result<Vec<Path>> {
    a.project_stereo()?;
    ensure!(start < end && end <= a.frames(), "invalid spatial interval");
    let events = scan::events(a, start, end)?;
    let attacks: Vec<_> = events
        .iter()
        .filter_map(|e| {
            let c = &e.cues;
            let delay = c.right_lead_samples?;
            let pan = c.level_pan?;
            if delay.abs() < 2. * a.rate as f64 / io::RATE as f64
                || c.delay_confidence < 0.2
                || pan.abs() >= 0.995
            {
                return None;
            }
            Some(Candidate {
                point: Observation {
                    onset: Some(e.sample),
                    sample: e.sample,
                    pan,
                    right_lead_samples: Some(delay),
                    confidence: c.aligned_correlation?.min(c.phase_agreement? + 0.1),
                },
                energy: c.energy * N as f64,
                attack: true,
                frequency: 800.,
            })
        })
        .collect();
    let rate = a.rate;
    let limit = delay_limit(rate);
    let rot: Vec<Vec<_>> = (0..bounds(9600, N, rate))
        .map(|k| (-limit..=limit).map(|d| phase(k, N, d as f64)).collect())
        .collect();
    let fft = FftPlanner::new().plan_fft_forward(N);
    let w = window();
    let mut rows = vec![];
    for frame in start / H..end.div_ceil(H) {
        io::check()?;
        let center = (frame * H + H / 2).clamp(start, end - 1);
        let row = stft_centered(a, center, &w, fft.as_ref(), start..end);
        let mut p = peaks(a.rate, &row, center, &rot);
        // A coherent broadband onset can otherwise be placed by the strong
        // ringing low end alone. Keep distinct simultaneous spectral peaks.
        let i = attacks.partition_point(|c| c.point.sample <= center + H / 2);
        if let Some(c) = i.checked_sub(1).map(|j| attacks[j])
            && center.saturating_sub(c.point.sample) < H * 4
        {
            let mut hit = c;
            hit.point.sample = center;
            p.retain(|q| {
                ((q.point.pan - c.point.pan).abs() > 0.35
                    || q.point.right_lead_samples.is_some_and(|d| {
                        d * c.point.right_lead_samples.unwrap_or(0.)
                            < -16. * (rate as f64 / io::RATE as f64).powi(2)
                    }))
                    && q.energy > c.energy * 0.12
            });
            p.insert(0, hit);
            p.truncate(MAX_COMPONENTS);
        }
        rows.push(p);
    }
    Ok(link(&rows, rate))
}

fn link(rows: &[Vec<Candidate>], rate: u32) -> Vec<Path> {
    let mut tracks: Vec<(Candidate, Vec<Observation>)> = vec![];
    for (i, row) in rows.iter().enumerate() {
        // Ignore quiet decay peaks that would acquire a new identity after
        // the attack. Use a local reference to retain quiet passages.
        let floor = rows[i.saturating_sub(10)..(i + 11).min(rows.len())]
            .iter()
            .flatten()
            .map(|c| c.energy)
            .fold(0., f64::max)
            * 0.001;
        let mut live = vec![];
        for &c in row {
            if !c.attack && c.energy < floor {
                continue;
            }
            // A second or third direction must also have temporal support.
            if c.attack
                || rows.len() == 1
                || [i.checked_sub(1), Some(i + 1)]
                    .into_iter()
                    .flatten()
                    .filter_map(|j| rows.get(j))
                    .any(|r| r.iter().any(|other| c.distance(other, rate) < 0.32))
            {
                live.push(c);
            }
        }
        live.sort_by(|a, b| a.point.lateral(rate).total_cmp(&b.point.lateral(rate)));
        let mut pairs = vec![];
        for (i, (prev, _)) in tracks.iter().enumerate() {
            for (j, c) in live.iter().enumerate() {
                pairs.push((prev.distance(c, rate), i, j))
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut used = [false; MAX_COMPONENTS];
        let mut matched = [false; MAX_COMPONENTS];
        for (_, i, j) in pairs {
            if used[i] || matched[j] {
                continue;
            }
            tracks[i].0 = live[j];
            tracks[i].1.push(live[j].point);
            used[i] = true;
            matched[j] = true;
        }
        for (j, c) in live.into_iter().enumerate() {
            if !matched[j] {
                tracks.push((c, vec![c.point]))
            }
        }
    }
    // Number tracks left to right at their first reliable observations.
    tracks.sort_by(|a, b| a.1[0].lateral(rate).total_cmp(&b.1[0].lateral(rate)));
    tracks
        .into_iter()
        .map(|(_, observations)| Path { observations })
        .collect()
}

#[cfg(test)]
pub(super) fn chord(n: usize, count: usize) -> Audio {
    let mut x = vec![vec![0.; n]; 2];
    for i in 0..n {
        for j in 0..count {
            let g = crate::directional::gains([-0.8, 0., 0.8][j]);
            let v = (TAU * [37., 123., 251.][j] * i as f64 / N as f64).sin()
                * if (i < n / 2) == (j == 0) { 0.3 } else { 0.16 };
            for (ch, gain) in x.iter_mut().zip(g) {
                ch[i] += (v * gain) as f32;
            }
        }
    }
    Audio::new(x)
}
#[test]
fn level_only_and_concurrent() -> Result<()> {
    for count in 1..=3 {
        let a = chord(48000, count);
        let paths = estimate(&a, 0, a.frames())?;
        assert_eq!(paths.len(), count, "{paths:?}");
        for (i, p) in paths.iter().enumerate() {
            p.validate(0, a.frames(), a.rate)?;
            assert!(p.observations.len() > 18);
            for q in &p.observations {
                assert!((q.pan - [-0.8, 0., 0.8][i]).abs() < 0.07, "{q:?}");
                assert_eq!(q.lateral(a.rate), q.pan);
            }
        }
    }
    Ok(())
}
#[test]
fn mirror_delay_and_hard_pan() -> Result<()> {
    let sig = tests::noise(50000);
    for lag in [0, 34] {
        let mut a = Audio::new(vec![
            sig[..48000].iter().map(|s| s * 0.6).collect(),
            sig[lag..lag + 48000].to_vec(),
        ]);
        for sign in [1., -1.] {
            let paths = estimate(&a, 0, a.frames())?;
            assert_eq!(paths.len(), 1);
            let t = paths[0].automatic("one".into(), 0., 48000, a.rate);
            assert!(t.position[0] * sign > 0.25);
            if lag == 0 {
                assert_eq!(t.position[1], 1.);
            } else {
                assert!(t.position[1] < 0.25)
            }
            a.data.swap(0, 1)
        }
    }
    let a = Audio::new(vec![vec![0.; sig.len()], sig]);
    let paths = estimate(&a, 0, a.frames())?;
    let c = measure(&a, 1000, false)?;
    assert_eq!(c.level_pan, Some(1.));
    assert!(c.right_lead_samples.is_none() && c.zero_lag_correlation.is_none());
    assert_eq!(
        paths[0]
            .automatic("right".into(), 0., a.frames(), a.rate)
            .position,
        [1., 1., 0.]
    );
    Ok(())
}

#[test]
fn moving_path_avoids_listener() -> Result<()> {
    let path = Path {
        observations: [(0, -1., -34.), (8192, 1., 34.)]
            .into_iter()
            .map(|(sample, pan, d)| Observation {
                onset: None,
                sample,
                pan,
                right_lead_samples: Some(d),
                confidence: 1.,
            })
            .collect(),
    };
    let track = path.automatic("sweep".into(), 0., 10000, 48000);
    let mut prev = track.position;
    for e in track.events {
        assert!(e.sample.is_multiple_of(512) && mr_spec::scene::clear(prev, e.position));
        prev = e.position;
    }
    assert_eq!(prev[0], 1.);
    Ok(())
}

#[test]
fn simultaneous_opposite_lags_without_level_difference() -> Result<()> {
    // Disjoint bands, identical channel levels. There is no useful
    // broadband time difference for the sum.
    let mut x = vec![vec![0.; 36000]; 2];
    for (ch, signal) in x.iter_mut().enumerate() {
        for (i, s) in signal.iter_mut().enumerate() {
            for (j, k) in (26..190)
                .step_by(4)
                .chain((240..404).step_by(4))
                .enumerate()
            {
                let offset = if (ch == 0) == (k < 190) { 0. } else { 29. };
                *s += 0.01
                    * (TAU * k as f64 * (i as f64 + offset) / N as f64 + (j * j) as f64).sin()
                        as f32;
            }
        }
    }
    let a = Audio::new(x);
    let paths = estimate(&a, 0, a.frames())?;
    assert_eq!(paths.len(), 2);
    for (p, sign) in paths.iter().zip([-1., 1.]) {
        let correct = p
            .observations
            .iter()
            .filter(|o| {
                o.right_lead_samples
                    .is_some_and(|d| (d - sign * 29.).abs() < 1.)
            })
            .count();
        assert!(correct > 10, "{p:?}");
    }
    Ok(())
}
