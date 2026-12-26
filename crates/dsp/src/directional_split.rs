//! Estimate a small number of simultaneous pan trajectories on the frozen
//! stereo stem. Apply the recorded paths to the routed PCM with soft masks.
use crate::{
    decompose::{Cov, H, N, Pair, pow, stft, window},
    directional::{gains, source_x, trajectory},
};
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};
use mr_spec::scene::{MAX_COMPONENTS as LIMIT, SourcePan};
use rustfft::{FftPlanner, num_complex::Complex64 as Z};
use serde_json::{Value, json};
use std::{collections::VecDeque, f64::consts::FRAC_2_PI};

const BUCKETS: usize = 41;
const STEP: f64 = 2. / (BUCKETS - 1) as f64;
const MIN_PEAK: f64 = 0.08;
const MIN_SEPARATION: f64 = 0.25;
const STRONG_SINGLE: f64 = 0.35;
const MIN_CONCURRENT: f64 = 0.10;
const MIN_SUPPORT: f64 = 0.05;
type Histogram = [f64; BUCKETS];

#[derive(Default, Clone, Copy)]
struct Bin {
    x: f64,
    reliable: bool,
    confidence: f64,
}
fn fade(t: f64) -> f64 {
    let u = t.clamp(0., 1.);
    u * u * (3. - 2. * u)
}
fn direction(l: f64, r: f64, cross: f64) -> Bin {
    if l + r <= 1e-24 {
        return Bin::default();
    }
    // Only the in-phase part is explainable by a nonnegative stereo pan.
    // A single complex bin alone would always have unit coherence.
    let scale = (l * r).sqrt();
    let rho = if scale > 0. { cross / scale } else { 1. };
    let primary = 0.5 * (1. + (l - r).hypot(2. * cross) / (l + r));
    let edge = l.min(r) <= 0.01 * l.max(r);
    let phase = if edge {
        fade((rho + 0.5) * 2.)
    } else {
        fade((rho - 0.35) / 0.45)
    };
    Bin {
        x: FRAC_2_PI * (2. * cross.max(0.)).atan2(l - r) - 1.,
        reliable: primary >= 0.85 && (rho >= 0.5 || (edge && rho >= -0.25)),
        confidence: phase * fade((primary - 0.75) / 0.2),
    }
}

// Match the separator's half-overlap, edge padding and 5 x 3 neighbourhood.
// Retain only five spectra. Never materialize a song-sized TF mask.
fn spectra(a: &Audio, mut visit: impl FnMut(usize, &[Pair], &[Bin], &[f64])) -> Result<()> {
    a.project_stereo()?;
    let w = window();
    let fft = FftPlanner::new().plan_fft_forward(N);
    let frames = a.frames().div_ceil(H) + 1;
    let mut ring = VecDeque::new();
    let mut base = 0;
    let mut time = vec![Cov::default(); H + 1];
    let mut bins = vec![Bin::default(); H + 1];
    for t in 0..frames {
        io::check()?;
        while base + ring.len() < frames.min(t + 3) {
            ring.push_back(stft(a, base + ring.len(), &w, fft.as_ref()));
        }
        time.fill(Cov::default());
        for j in t..t + 5 {
            let row = &ring[j.saturating_sub(2).min(frames - 1) - base];
            for (c, &v) in time.iter_mut().zip(row) {
                c.add(v);
            }
        }
        for (k, b) in bins.iter_mut().enumerate() {
            let [u, v, z] = [time[k.saturating_sub(1)], time[k], time[(k + 1).min(H)]];
            *b = direction(u.l + v.l + z.l, u.r + v.r + z.r, u.b.re + v.b.re + z.b.re);
        }
        visit(t, &ring[t - base], &bins, &w);
        if t >= 2 {
            ring.pop_front();
            base += 1;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Peak {
    x: f64,
    energy: f64,
}
// Interpolated votes keep sub-bucket precision. Pick separated local maxima,
// then refine each position by the energy centroid within two buckets.
fn peaks(hist: &Histogram, minimum: f64) -> Vec<Peak> {
    let mut candidates = vec![];
    for (i, &value) in hist.iter().enumerate() {
        if value == 0. || (i > 0 && value < hist[i - 1]) || (i + 1 < BUCKETS && value < hist[i + 1])
        {
            continue;
        }
        let mut energy = 0.;
        let mut moment = 0.;
        for (j, &p) in hist
            .iter()
            .enumerate()
            .take(i + 3)
            .skip(i.saturating_sub(2))
        {
            energy += p;
            moment += p * (j as f64 * STEP - 1.);
        }
        if energy >= minimum {
            candidates.push(Peak {
                x: moment / energy,
                energy,
            });
        }
    }
    separated(candidates)
}

fn separated(mut candidates: Vec<Peak>) -> Vec<Peak> {
    candidates.sort_by(|a, b| b.energy.total_cmp(&a.energy));
    let mut selected: Vec<Peak> = vec![];
    for p in candidates {
        if selected.iter().all(|q| (p.x - q.x).abs() >= MIN_SEPARATION) {
            selected.push(p);
        }
    }
    selected
}

struct Frame {
    energy: f64,
    reliable: f64,
    peaks: Vec<Peak>,
}

fn contains_peak(row: &Frame, p: &Peak) -> bool {
    row.peaks.iter().any(|q| (q.x - p.x).abs() < 0.12)
}

fn contains_group(row: &Frame, group: &[Peak]) -> bool {
    group.iter().all(|p| contains_peak(row, p))
}

fn fixed_pan(p: &Peak) -> SourcePan {
    trajectory(&[(512, p.x, p.energy)], H, MIN_SEPARATION)
}

// Narrow peaks that recur together are better position estimates than a
// sequence of frame maxima biased by shared harmonics and room energy.
fn fixed_group(rows: &[Frame], histogram: &Histogram, count: usize) -> Option<Vec<SourcePan>> {
    let mut fixed = vec![];
    for (i, &p) in histogram.iter().enumerate() {
        let region = &histogram[i.saturating_sub(1)..(i + 2).min(BUCKETS)];
        if region.iter().any(|&q| q > p) {
            continue;
        }
        let at = |offset| {
            i.checked_add_signed(offset)
                .and_then(|j| histogram.get(j))
                .copied()
                .unwrap_or(0.)
        };
        let left = at(-2).min(at(-3));
        let right = at(2).min(at(3));
        if p < 2. * left.max(right) {
            continue;
        }
        let l = (at(-1) - left).max(0.);
        let r = (at(1) - right).max(0.);
        let energy = l + p + r;
        if energy >= 0.06 {
            let x = (i as f64 + (r - l) / energy) * STEP - 1.;
            fixed.push(Peak { x, energy });
        }
    }
    let mut group = separated(fixed);
    if group.len().min(LIMIT) != count {
        return None;
    }
    group.truncate(count);
    // A shorter section can have a sustained group at different positions
    // even when its peaks fall below the whole-track histogram floor.
    let (mut total, mut together, mut elsewhere) = (0., 0., 0.);
    for (t, row) in rows.iter().enumerate() {
        total += row.energy;
        if contains_group(row, &group) {
            together += row.energy;
        } else if let Some(other) = row.peaks.get(..count)
            && sustained_group(rows, t, other)
        {
            elsewhere += row.energy;
        }
    }
    if together < MIN_CONCURRENT * total || elsewhere >= MIN_CONCURRENT * total {
        return None;
    }
    group.sort_by(|a, b| a.x.total_cmp(&b.x));
    Some(group.iter().map(fixed_pan).collect())
}

fn sustained_group(rows: &[Frame], t: usize, group: &[Peak]) -> bool {
    if group.len() < 2 || t == 0 || t + 1 == rows.len() {
        return false;
    }
    let row = &rows[t];
    let sum: f64 = group.iter().map(|p| p.energy).sum();
    let strong =
        sum >= 0.45 * row.energy || (sum >= 0.25 * row.energy && sum >= 0.65 * row.reliable);
    strong && contains_group(&rows[t - 1], group) && contains_group(&rows[t + 1], group)
}

fn concurrent_count(rows: &[Frame], t: usize) -> usize {
    let peaks = &rows[t].peaks;
    (2..=peaks.len().min(LIMIT))
        .rev()
        .find(|&n| sustained_group(rows, t, &peaks[..n]))
        .unwrap_or(peaks.len().min(1))
}
pub struct Estimate {
    pub pans: Vec<SourcePan>,
    pub reliable_energy_fraction: f64,
    histogram: Histogram,
    concurrent: [f64; LIMIT],
    support: [f64; LIMIT],
}
impl Estimate {
    pub fn summary(&self) -> Value {
        json!({
            "eligible": !self.pans.is_empty(),
            "reliable_energy_fraction": self.reliable_energy_fraction,
            "bucket_energy_fractions": self.histogram.as_slice(),
            "concurrent_energy_fractions": self.concurrent,
            "peak_energy_fractions": self.support,
            "components": self.pans.iter().enumerate().map(|(i,p)|
                json!({"index":i+1,"initial_x":p.initial_x,"ramps":p.ramps.len()})
            ).collect::<Vec<_>>()
        })
    }
}

pub fn estimate(a: &Audio) -> Result<Estimate> {
    let mut rows = vec![];
    let mut histogram = [0.; BUCKETS];
    let mut total = 0.;
    spectra(a, |_, row, bins, _| {
        let mut hist = [0.; BUCKETS];
        let mut energy = 0.;
        for (k, (&v, b)) in row.iter().zip(bins).enumerate() {
            let e = pow(v) * if k == 0 || k == H { 0.5 } else { 1. };
            energy += e;
            if b.reliable {
                let u = ((b.x + 1.) / STEP).clamp(0., (BUCKETS - 1) as f64);
                let lo = (u as usize).min(BUCKETS - 2);
                let right = e * (u - lo as f64);
                hist[lo] += e - right;
                hist[lo + 1] += right;
            }
        }
        total += energy;
        for (dest, value) in histogram.iter_mut().zip(hist) {
            *dest += value;
        }
        rows.push(Frame {
            energy,
            reliable: hist.iter().sum(),
            peaks: peaks(&hist, MIN_PEAK * energy),
        });
    })?;
    let denom = total.max(1e-16);
    for v in &mut histogram {
        *v /= denom;
    }
    let reliable = histogram.iter().sum::<f64>();
    // Count support only when distinct peaks persist *together*. A transition
    // between two alternating notes can produce a brief double peak.
    let mut concurrent = [0.; LIMIT];
    let mut support = [0.; LIMIT];
    let mut anchors = [(0., 0); LIMIT];
    for (t, row) in rows.iter().enumerate() {
        for (i, p) in row
            .peaks
            .iter()
            .take(concurrent_count(&rows, t))
            .enumerate()
        {
            concurrent[i] += row.energy;
            support[i] += p.energy;
            if p.energy > anchors[i].0 {
                anchors[i] = (p.energy, t);
            }
        }
    }
    for v in concurrent.iter_mut().chain(&mut support) {
        *v /= denom;
    }
    let mut pans = vec![];
    if total > 1e-12 && reliable >= 0.12 && concurrent[0] >= 0.20 {
        // An occasional third peak from overlapping sources may occupy many
        // frames but explain almost none of their energy.
        let count = 1
            + (1..LIMIT)
                .take_while(|&i| concurrent[i] >= MIN_CONCURRENT && support[i] >= MIN_SUPPORT)
                .count();
        pans = track(&rows, &histogram, count, anchors[count - 1].1, a.frames());
    }
    Ok(Estimate {
        pans,
        reliable_energy_fraction: reliable,
        histogram,
        concurrent,
        support,
    })
}

fn dominant_peak(r: &Frame) -> Option<&Peak> {
    r.peaks.first().filter(|p| {
        p.energy > STRONG_SINGLE * r.energy
            || (p.energy >= 0.16 * r.energy && p.energy >= 0.60 * r.reliable)
    })
}

fn single_stable(rows: &[Frame], t: usize) -> bool {
    let row = &rows[t];
    let Some(p) = dominant_peak(row) else {
        return false;
    };
    // A strong transient may occupy only one hop. Require corroboration
    // only for peaks admitted on their share of the reliable energy.
    if p.energy > STRONG_SINGLE * row.energy {
        return true;
    }
    let near = |i: usize| {
        let other = &rows[i];
        // At a note change both directions can be present, neither dominant.
        // Also allow a moving dominant peak to travel within one separation.
        contains_peak(other, p)
            || dominant_peak(other).is_some_and(|q| (q.x - p.x).abs() < MIN_SEPARATION)
    };
    (t > 0 && near(t - 1)) || (t + 1 < rows.len() && near(t + 1))
}

// Start where the weakest simultaneous peak is strongest. Walk both ways so
// a late entrance cannot take the identity of a source already in progress.
fn track(
    rows: &[Frame],
    histogram: &Histogram,
    count: usize,
    anchor: usize,
    frames: usize,
) -> Vec<SourcePan> {
    if count > 1
        && let Some(fixed) = fixed_group(rows, histogram, count)
    {
        return fixed;
    }
    let mut seed = rows[anchor].peaks.clone();
    if seed.len() > count && count > 1 {
        let support = |p: &Peak| {
            let i = ((p.x + 1.) / STEP).round() as usize;
            histogram[i.saturating_sub(2)..(i + 3).min(BUCKETS)]
                .iter()
                .sum::<f64>()
        };
        seed.sort_by(|a, b| support(b).total_cmp(&support(a)));
    }
    seed.truncate(count);
    seed.sort_by(|a, b| a.x.total_cmp(&b.x));
    // On a broad stereo stem, recover a persistent lobe without chasing the
    // position of an unrelated partial in each successive frame.
    if count == 1 {
        let total = rows.iter().map(|r| r.energy).sum::<f64>();
        let strong = rows
            .iter()
            .enumerate()
            .filter(|&(t, _)| single_stable(rows, t))
            .map(|(_, r)| r.energy)
            .sum::<f64>();
        if strong < 0.30 * total {
            return peaks(histogram, 0.06)
                .first()
                .map(fixed_pan)
                .into_iter()
                .collect();
        }
    }
    let mut points = vec![vec![]; count];
    for backwards in [true, false] {
        let mut previous = seed.clone();
        let n = if backwards {
            anchor + 1
        } else {
            rows.len() - anchor - 1
        };
        for offset in 0..n {
            let t = if backwards {
                anchor - offset
            } else {
                anchor + 1 + offset
            };
            let row = &rows[t];
            if t * H > frames || row.peaks.is_empty() || (count == 1 && !single_stable(rows, t)) {
                continue;
            }
            let mut used = [false; LIMIT];
            let mut candidates = row.peaks.clone();
            // Keep already tracked peaks when a fourth source briefly gets
            // louder. Excess directions belong to the stereo complement.
            if count > 1 && candidates.len() > count {
                let distance = |p: &Peak| {
                    previous
                        .iter()
                        .map(|q| (p.x - q.x).abs())
                        .fold(f64::INFINITY, f64::min)
                };
                candidates.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
            }
            candidates.truncate(count);
            let full = candidates.len() == count;
            // Verify the actual group selected by proximity. A different,
            // louder set of peaks must not authorize an isolated weak jump.
            let sustained = full && sustained_group(rows, t, &candidates);
            if full {
                candidates.sort_by(|a, b| a.x.total_cmp(&b.x));
            }
            for (j, p) in candidates.into_iter().enumerate() {
                let index = if full {
                    j
                } else {
                    (0..count)
                        .filter(|&i| !used[i])
                        .min_by(|&i, &k| {
                            (previous[i].x - p.x)
                                .abs()
                                .total_cmp(&(previous[k].x - p.x).abs())
                        })
                        .unwrap()
                };
                if count > 1
                    && !sustained
                    && p.energy < 0.2 * row.energy
                    && (p.x - previous[index].x).abs() > 0.15
                {
                    continue;
                }
                used[index] = true;
                previous[index] = p;
                points[index].push(((t * H).max(512), p.x, p.energy));
            }
        }
        if backwards {
            for p in &mut points {
                p.reverse();
            }
        }
    }
    points
        .iter()
        .zip(seed)
        .map(|(p, initial)| {
            if p.is_empty() {
                fixed_pan(&initial)
            } else {
                trajectory(p, H, MIN_SEPARATION)
            }
        })
        .collect()
}

/// Project each bin jointly. A bin's masks sum to at most one, even when
/// trajectories meet. The residual uses the source paths, never edited XYZ.
pub fn extract(a: &mut Audio, pans: &[&SourcePan]) -> Result<(Vec<Vec<f32>>, Value)> {
    ensure!(
        (1..=LIMIT).contains(&pans.len()),
        "invalid directional split count"
    );
    let n = a.frames();
    for pan in pans {
        pan.validate(n)?;
    }
    let mut tracks = vec![vec![0f32; n]; pans.len()];
    let mut buffers = vec![vec![Z::default(); N]; pans.len()];
    let inv = FftPlanner::new().plan_fft_inverse(N);
    spectra(a, |t, row, bins, w| {
        let mut x = [0.; LIMIT];
        let mut g = [[0.; 2]; LIMIT];
        for (i, p) in pans.iter().enumerate() {
            x[i] = source_x(p, t * H);
            g[i] = gains(x[i]);
        }
        for (k, (pair, b)) in row.iter().zip(bins).enumerate() {
            let mut weights = [0.; LIMIT];
            let mut sum = 0.;
            for i in 0..pans.len() {
                let distance = (x[i] - b.x).abs();
                weights[i] = fade((0.24 - distance) / 0.18);
                sum += weights[i];
            }
            let level = b.confidence / sum.max(1.);
            for (i, buf) in buffers.iter_mut().enumerate() {
                let y = (pair[0] * g[i][0] + pair[1] * g[i][1]) * (weights[i] * level);
                buf[k] = y;
                if k > 0 && k < H {
                    buf[N - k] = y.conj();
                }
            }
        }
        for (buf, track) in buffers.iter_mut().zip(&mut tracks) {
            inv.process(buf);
            for (i, v) in buf.iter().enumerate() {
                let sample = t * H + i;
                if sample >= H && sample - H < n {
                    track[sample - H] += (v.re * w[i] / N as f64) as f32;
                }
            }
        }
    })?;
    let mut energy = vec![0.; pans.len()];
    let (mut input, mut residual, mut error) = (0., 0., 0f64);
    for start in (0..n).step_by(512) {
        io::check()?;
        let mut dry = [[0.; 2]; 512];
        for (i, (p, y)) in pans.iter().zip(&tracks).enumerate() {
            let from = source_x(p, start);
            let to = source_x(p, start + 512);
            let fixed = gains(from);
            for (j, (&sample, pair)) in y[start..].iter().zip(&mut dry).enumerate() {
                let g = if from == to {
                    fixed
                } else {
                    gains(from + (to - from) * j as f64 / 512.)
                };
                energy[i] += f64::from(sample).powi(2);
                for c in 0..2 {
                    pair[c] += g[c] * f64::from(sample);
                }
            }
        }
        for (c, ch) in a.data.iter_mut().enumerate() {
            for (v, pair) in ch[start..].iter_mut().zip(&dry) {
                let x = f64::from(*v);
                input += x * x;
                *v = (x - pair[c]) as f32;
                residual += f64::from(*v).powi(2);
                error = error.max((x - pair[c] - f64::from(*v)).abs());
            }
        }
    }
    ensure!(
        error < 1e-6 && residual.is_finite() && energy.iter().all(|e| e.is_finite()),
        "directional split reconstruction error"
    );
    let report = json!({
        "reference":"stereo_equal_power",
        "components": pans.iter().enumerate().map(|(i, p)| json!({
            "index":i+1, "follow":p.follow, "source_ramps":p.ramps.len(),
            "mono_energy_fraction":(input>0.).then(||energy[i]/input)
        })).collect::<Vec<_>>(),
        "residual_energy_fraction": (input>0.).then(||residual/input),
        "max_reconstruction_error":error,
    });
    Ok((tracks, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{PI, TAU};

    fn tone(i: usize, bin: usize) -> f64 {
        0.17 * (TAU * i as f64 * bin as f64 / N as f64).cos()
    }
    fn signal(n: usize, sample: impl Fn(usize) -> [f64; 2]) -> Audio {
        let (l, r) = (0..n)
            .map(|i| {
                let [l, r] = sample(i);
                (l as f32, r as f32)
            })
            .unzip();
        Audio::new(vec![l, r])
    }
    fn check(a: &Audio, paths: &[SourcePan]) -> Result<Vec<Vec<f32>>> {
        let mut rest = a.clone();
        let (tracks, stats) = extract(&mut rest, &paths.iter().collect::<Vec<_>>())?;
        assert!(stats["max_reconstruction_error"].as_f64().unwrap() < 1e-6);
        for i in 0..a.frames() {
            for c in 0..2 {
                let mut y = f64::from(rest.data[c][i]);
                for (track, p) in tracks.iter().zip(paths) {
                    y += f64::from(track[i]) * gains(source_x(p, i))[c];
                }
                assert!((y - f64::from(a.data[c][i])).abs() < 1e-6);
            }
        }
        Ok(tracks)
    }

    fn energy_fraction(a: &Audio, track: &[f32]) -> f64 {
        let input: f64 = a.data.iter().flatten().map(|&v| f64::from(v).powi(2)).sum();
        track.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / input
    }

    #[test]
    fn separate_concurrent_tones_with_swapping_levels() -> Result<()> {
        let n = 96021;
        for xs in [&[-0.67, 0.64][..], &[-0.84, 0.03, 0.81]] {
            let source = |i: usize, j: usize| {
                tone(i, 32 + j * 53) * if (i < n / 2) == (j == 0) { 1. } else { 0.65 }
            };
            let a = signal(n, |i| {
                let mut pair = [0.; 2];
                for (j, &x) in xs.iter().enumerate() {
                    for (ch, g) in pair.iter_mut().zip(gains(x)) {
                        *ch += source(i, j) * g;
                    }
                }
                pair
            });
            let estimate = estimate(&a)?;
            assert_eq!(estimate.pans.len(), xs.len(), "{}", estimate.summary());
            let tracks = check(&a, &estimate.pans)?;
            for (j, (&x, p)) in xs.iter().zip(&estimate.pans).enumerate() {
                assert!((p.initial_x - x).abs() < 0.001 && p.ramps.is_empty());
                let err = |i: usize| (f64::from(tracks[j][i]) - source(i, j)).powi(2);
                let error = (N..n - N).map(err).sum::<f64>();
                let power = (N..n - N).map(|i| source(i, j).powi(2)).sum::<f64>();
                // Measure both sides of the discontinuity separately from the
                // overall distortion including the broadband level change.
                let steady = (2 * N..n - 2 * N)
                    .filter(|i| i.abs_diff(n / 2) > 2 * N)
                    .map(err)
                    .sum::<f64>();
                assert!(steady / power < 1e-7, "steady error {}", steady / power);
                assert!(error / power < 1e-4, "total error {}", error / power);
            }
        }
        Ok(())
    }

    #[test]
    fn shared_partial_does_not_add_a_third_object() -> Result<()> {
        let a = signal(192000, |i| {
            let common = if (72000..120000).contains(&i) {
                0.32 * tone(i, 151)
            } else {
                0.
            };
            let mut pair = [0.; 2];
            for (x, bin) in [(-0.65, 32), (0.65, 87)] {
                for (v, g) in pair.iter_mut().zip(gains(x)) {
                    *v += g * (tone(i, bin) + common);
                }
            }
            pair
        });
        let e = estimate(&a)?;
        assert!(e.concurrent[2] > MIN_CONCURRENT && e.support[2] < MIN_SUPPORT);
        assert_eq!(e.pans.len(), 2);
        for (p, x) in e.pans.iter().zip([-0.65, 0.65]) {
            assert!(p.ramps.is_empty() && (p.initial_x - x).abs() < 0.001);
        }
        check(&a, &e.pans)?;
        Ok(())
    }
    #[test]
    fn two_separate_moving_sources_keep_their_paths() -> Result<()> {
        let n = 144023;
        let x = |i: usize| {
            let u = i as f64 / n as f64;
            [-0.90 + 0.50 * u, 0.74 - 0.48 * u]
        };
        let a = signal(n, |i| {
            let mut pair = [0.; 2];
            for (dir, bin) in x(i).into_iter().zip([32, 91]) {
                for (v, g) in pair.iter_mut().zip(gains(dir)) {
                    *v += g * tone(i, bin);
                }
            }
            pair
        });
        let paths = estimate(&a)?.pans;
        assert_eq!(paths.len(), 2);
        for (i, p) in paths.iter().enumerate() {
            assert!(!p.ramps.is_empty());
            for t in (0..n).step_by(512) {
                assert!((source_x(p, t) - x(t)[i]).abs() < 0.04);
            }
        }
        check(&a, &paths)?;
        Ok(())
    }
    #[test]
    fn fourth_direction_stays_in_residual_despite_a_level_change() -> Result<()> {
        let xs = [-0.85, -0.28, 0.31, 0.87];
        let fourth = |t| {
            tone(t, 211)
                * if (48000..64000).contains(&t) {
                    1.25
                } else {
                    0.7
                }
        };
        let a = signal(144023, |i| {
            let mut out = [0.; 2];
            for (j, &x) in xs.iter().enumerate() {
                let sample = if j == 3 {
                    fourth(i)
                } else {
                    tone(i, 32 + j * 57)
                };
                for (v, g) in out.iter_mut().zip(gains(x)) {
                    *v += g * sample;
                }
            }
            out
        });
        let p = estimate(&a)?.pans;
        assert_eq!(p.len(), 3);
        let mut rest = a.clone();
        extract(&mut rest, &p.iter().collect::<Vec<_>>())?;
        for (pan, &x) in p.iter().zip(&xs) {
            assert!(pan.ramps.is_empty() && (pan.initial_x - x).abs() < 0.001);
        }
        for t in [30000, 55500, 98500] {
            for (j, g) in gains(xs[3]).into_iter().enumerate() {
                assert!((f64::from(rest.data[j][t]) - g * fourth(t)).abs() < 1e-4);
            }
        }
        Ok(())
    }
    #[test]
    fn alternating_and_sweeping_sources_each_get_one_path() -> Result<()> {
        let n = 96055;
        for sweep in [false, true] {
            let x = |i: usize| {
                if sweep {
                    -0.7 + 1.4 * i as f64 / n as f64
                } else if i < n / 2 {
                    -0.7
                } else {
                    0.7
                }
            };
            let a = signal(n, |i| {
                gains(x(i)).map(|g| g * tone(i, if sweep || i < n / 2 { 32 } else { 85 }))
            });
            let estimate = estimate(&a)?;
            assert_eq!(estimate.pans.len(), 1);
            let p = &estimate.pans[0];
            assert!(!p.ramps.is_empty());
            assert!(
                (source_x(p, n / 5) - x(n / 5)).abs() < 0.06
                    && (source_x(p, 4 * n / 5) - x(4 * n / 5)).abs() < 0.06
            );
            let y = check(&a, &estimate.pans)?;
            let fraction = energy_fraction(&a, &y[0]);
            assert!(fraction > 0.88, "energy ratio {fraction}");
        }
        Ok(())
    }

    #[test]
    fn hard_pan_wola_edges_and_overlapping_masks() -> Result<()> {
        for n in [1, 17, H - 1, H, H + 1, N - 1, N + 1, 24013] {
            let a = signal(n, |i| [0., tone(i, 37)]);
            let paths = estimate(&a)?.pans;
            assert_eq!(paths.len(), 1);
            assert_eq!(paths[0].initial_x, 1.);
            let y = check(&a, &paths)?;
            let dup = check(&a, &[paths[0].clone(), paths[0].clone()])?;
            for i in 0..n {
                assert!((y[0][i] - a.data[1][i]).abs() < 1e-6);
                assert!((dup[0][i] + dup[1][i] - a.data[1][i]).abs() < 1e-6);
            }
        }
        Ok(())
    }

    #[test]
    fn silence_inverted_and_quadrature_stay_in_stereo() -> Result<()> {
        for a in [
            signal(8403, |_| [0., 0.]),
            signal(48003, |i| [tone(i, 32), -tone(i, 32)]),
            signal(48003, |i| [tone(i, 32), tone(i + 32, 32)]),
        ] {
            assert!(estimate(&a)?.pans.is_empty());
            let pan = SourcePan {
                initial_x: 0.,
                ramps: vec![],
                follow: true,
            };
            let y = check(&a, &[pan])?;
            assert!(y[0][N..a.frames() - N].iter().all(|v| v.abs() < 1e-5));
        }
        Ok(())
    }

    #[test]
    fn reverb_alternating_source_tracks_both_sides() -> Result<()> {
        // Sustained notes, 125 ms notes, and notes lasting exactly two hops.
        for (n, notes) in [(144023, 2), (144000, 24), (24 * 2 * H, 24)] {
            let note = |i: usize| [(-0.82, 37), (0.54, 89)][(i * notes / n) % 2];
            let a = signal(n, |i| {
                let (x, bin) = note(i);
                let dir = gains(x).map(|g| g * 0.72 * tone(i, bin));
                let wet = 1.05 * tone(i, 157);
                [dir[0] + wet, dir[1] - wet]
            });
            let e = estimate(&a)?;
            assert_eq!(e.pans.len(), 1, "{}", e.summary());
            let tracks = check(&a, &e.pans)?;
            // The direct tone accounts for 19% of the input energy.
            let fraction = energy_fraction(&a, &tracks[0]);
            assert!(
                fraction > 0.12,
                "{notes} notes in {n} samples, energy ratio {fraction}"
            );
            for j in 0..notes {
                let t = (2 * j + 1) * n / (2 * notes);
                let x = source_x(&e.pans[0], t);
                assert!((x - note(t).0).abs() < 0.06, "note {j}/{notes}, x={x}");
            }
        }
        Ok(())
    }

    #[test]
    fn isolated_strong_transients_keep_their_pan() -> Result<()> {
        // A 20 ms burst centered on a hop dominates just one analysis frame.
        let n = 60 * H;
        let x = |i: usize| [-0.75, 0.75][(i / (6 * H)) % 2];
        let a = signal(n, |i| {
            let dt = (i % (6 * H)).abs_diff(3 * H).min(480);
            let envelope = 0.5 * (1. + (PI * dt as f64 / 480.).cos());
            let dir = gains(x(i)).map(|g| g * envelope * tone(i, 47));
            let wet = 0.09 * tone(i, 163);
            [dir[0] + wet, dir[1] - wet]
        });
        let e = estimate(&a)?;
        assert_eq!(e.pans.len(), 1, "{}", e.summary());
        let tracks = check(&a, &e.pans)?;
        let fraction = energy_fraction(&a, &tracks[0]);
        assert!(fraction > 0.60, "energy ratio {fraction}");
        for t in (3 * H..n).step_by(6 * H) {
            assert!((source_x(&e.pans[0], t) - x(t)).abs() < 0.01);
        }
        Ok(())
    }

    #[test]
    fn isolated_weak_peaks_do_not_move_tracks() {
        for count in [1, 2] {
            let rows: Vec<_> = (0..7)
                .map(|t| {
                    let x = if t == 3 { 0.25 } else { 0.75 };
                    Frame {
                        energy: 1.,
                        reliable: 0.17 * count as f64,
                        peaks: [-x, x]
                            .into_iter()
                            .take(count)
                            .map(|x| Peak { x, energy: 0.17 })
                            .collect(),
                    }
                })
                .collect();
            // Bypass fixed_group so the tracker itself has to reject the jump.
            let pans = track(&rows, &[0.; BUCKETS], count, 1, 6 * H);
            assert_eq!(pans.len(), count);
            for (p, x) in pans.iter().zip([-0.75, 0.75]) {
                assert!(p.ramps.is_empty() && p.initial_x == x);
            }
        }
    }

    #[test]
    fn reverb_concurrent_pair_splits_two_objects() -> Result<()> {
        let n = 96021;
        // Unequal sections can leave only one pair above the global peak floor.
        for change in [n, n / 3, n / 2, 2 * n / 3] {
            let pair = |i| {
                if i < change {
                    [(-0.72, 37), (0.64, 97)]
                } else {
                    [(-0.28, 59), (0.21, 119)]
                }
            };
            let a = signal(n, |i| {
                let mut out = [0.; 2];
                for (x, bin) in pair(i) {
                    for (v, g) in out.iter_mut().zip(gains(x)) {
                        *v += g * 0.52 * tone(i, bin);
                    }
                }
                let wet = 0.85 * tone(i, 173);
                [out[0] + wet, out[1] - wet]
            });
            let e = estimate(&a)?;
            assert_eq!(e.pans.len(), 2, "{}", e.summary());
            let tracks = check(&a, &e.pans)?;
            for (j, p) in e.pans.iter().enumerate() {
                // Each peak contributes 13.6%, below the isolated jump threshold.
                let fraction = energy_fraction(&a, &tracks[j]);
                assert!(
                    fraction > 0.12,
                    "change {change}, component {j}, energy ratio {fraction}"
                );
                assert_eq!(p.ramps.is_empty(), change == n);
                for t in [n / 4, 3 * n / 4] {
                    assert!((source_x(p, t) - pair(t)[j].0).abs() < 0.01);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn diffuse_stereo_with_small_lobe_stays_static() -> Result<()> {
        let n = 144023;
        let a = signal(n, |i| {
            // Together the two short lobes cover less than 30% of the
            // track's energy. Only the longer one merits a static object.
            let dry = if i < n / 7 {
                let (x, bin) = if i < 3 * n / 28 {
                    (0.55, 53)
                } else {
                    (-0.55, 97)
                };
                gains(x).map(|g| g * tone(i, bin))
            } else {
                [0., 0.]
            };
            let wet = 0.7 * tone(i, 163);
            [dry[0] + wet, dry[1] - wet]
        });
        let e = estimate(&a)?;
        assert_eq!(e.pans.len(), 1, "{}", e.summary());
        assert!(e.pans[0].ramps.is_empty());
        assert!((e.pans[0].initial_x - 0.55).abs() < 0.05);
        check(&a, &e.pans)?;
        Ok(())
    }
}
