//! Native offline conversion for the only non-identity delivery ratio.
//! The filter is centred at each absolute output instant. Zero extension
//! preserves frame zero, and a partial render uses the same phase as a full one.
use crate::mix::Mix;
use anyhow::{Result, ensure};
use mr_io as io;
use mr_spec::{frozen::Manifest, scene::Scene};
use serde_json::{Value, json};
use std::{f64::consts::PI, sync::LazyLock};

pub const VERSION: &str = "sinc-bh256-160-147-v1";
const N: usize = 256;
const PHASES: usize = 160;
const STEP: usize = 147;
// Centre the transition between 20 kHz and the source Nyquist frequency.
const CUTOFF: f64 = 0.955;

// Four-term Blackman-Harris window. Unit DC gain in each fractional phase.
static FILTER: LazyLock<Vec<[f64; N]>> = LazyLock::new(|| {
    (0..PHASES)
        .map(|p| {
            let mut coeff: [f64; N] = std::array::from_fn(|i| {
                let x = i as f64 - (N / 2 - 1) as f64 - p as f64 / PHASES as f64;
                if x == 0. {
                    return CUTOFF;
                }
                let w = PI * x / (N / 2) as f64;
                let window = 0.35875
                    + 0.48829 * w.cos()
                    + 0.14128 * (2. * w).cos()
                    + 0.01168 * (3. * w).cos();
                window * (PI * x * CUTOFF).sin() / (PI * x)
            });
            let dc = coeff.iter().sum::<f64>();
            for c in &mut coeff {
                *c /= dc;
            }
            coeff
        })
        .collect()
});

fn render(x: &[f32], start: usize, out: &mut [f32]) -> Result<()> {
    for (i, v) in out.iter_mut().enumerate() {
        if i % 16384 == 0 {
            io::check()?;
        }
        let pos = (start + i) * STEP;
        let center = pos / PHASES;
        let coeff = &FILTER[pos % PHASES];
        let left = center.saturating_sub(N / 2 - 1);
        let skip = (N / 2 - 1).saturating_sub(center);
        let width = (N - skip).min(x.len() - left);
        let mut acc = [0.; 4];
        let (samples, tail) = x[left..left + width].as_chunks::<4>();
        let (weights, rest) = coeff[skip..skip + width].as_chunks::<4>();
        for (a, b) in samples.iter().zip(weights) {
            for j in 0..4 {
                acc[j] += a[j] as f64 * b[j];
            }
        }
        let mut sum = acc.iter().sum::<f64>();
        for (&a, &b) in tail.iter().zip(rest) {
            sum += a as f64 * b;
        }
        *v = sum as f32;
    }
    Ok(())
}

pub fn channel(x: &[f32]) -> Result<Vec<f32>> {
    let mut y = vec![0.; io::frames_at(x.len(), 44100, io::RATE)];
    if x.iter().any(|&v| v != 0.) {
        render(x, 0, &mut y)?;
    }
    Ok(y)
}

pub fn convert_audio(a: &mut io::Audio) -> Result<()> {
    if a.rate == io::RATE {
        return Ok(());
    }
    let _prof = io::profile::span(format!("delivery:convert_audio({}ch)", a.channels()));
    ensure!(a.rate == 44100, "unsupported delivery clock");
    let frames = a.frames();
    let bytes = io::frames_at(frames, 44100, io::RATE).saturating_mul(size_of::<f32>());
    io::parallel::Plan::cpu(a.channels(), frames, bytes).map(
        "delivery:channels",
        a.data.iter_mut().collect(),
        |lane| {
            *lane = channel(lane)?;
            Ok(())
        },
    )?;
    a.rate = io::RATE;
    Ok(())
}

/// Preserve the frozen source and edit timeline. Renderers, meter windows
/// and attribution all index this copy on the same clock as the ADM.
pub fn structure(m: &Manifest) -> Value {
    let mut v = m.structure.clone();
    if m.sample_rate == io::RATE || v.is_null() {
        return v;
    }
    let map = |t| io::frames_at(t, m.sample_rate, io::RATE);
    let point = |p: &mut Value| {
        if let Some(t) = p.as_u64() {
            *p = map(t as usize).into()
        }
    };
    v["sample_rate"] = io::RATE.into();
    v["frames"] = map(m.frames).into();
    for key in ["beats", "downbeats"] {
        if let Some(grid) = v.get_mut(key).and_then(Value::as_array_mut) {
            grid.iter_mut().for_each(point);
        }
    }
    if let Some(sections) = v.get_mut("sections").and_then(Value::as_array_mut) {
        for sec in sections {
            point(&mut sec["start"]);
            point(&mut sec["end"]);
        }
    }
    v
}

pub fn descriptor(scene: &Scene) -> Value {
    json!({"resampler":VERSION,"source_rate":scene.sample_rate,"source_frames":scene.mix_frames(),
    "target_rate":io::RATE,"target_frames":scene.delivery_frames(),"timing":"nearest_absolute_endpoint"})
}

/// Replace each converted lane immediately. Only active workers hold both rates.
pub fn convert(s: &Scene, m: &mut Mix) -> Result<()> {
    ensure!(
        m.objects.rate == s.sample_rate
            && m.objects.frames() == s.mix_frames()
            && m.lfe.len() == s.mix_frames(),
        "invalid mix clock"
    );
    if s.sample_rate == io::RATE {
        return Ok(());
    }
    let _prof = io::profile::span("delivery:convert");
    ensure!(s.sample_rate == 44100, "unsupported delivery clock");
    convert_audio(&mut m.objects)?;
    {
        let _prof = io::profile::span("delivery:convert_lfe");
        m.lfe = channel(&m.lfe)?;
    }
    for [lo, hi] in s.delivery_silence() {
        m.lfe[lo..hi].fill(0.);
    }
    m.report["delivery"] = descriptor(s);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_jobs_preserve_samples_order_and_silence() -> Result<()> {
        let n = 96_017;
        let data = (0..5)
            .map(|c| {
                (0..n)
                    .map(|i| (c as f32) * ((i * 7 % 101) as f32 - 50.) / 240.)
                    .collect()
            })
            .collect();
        let a = io::Audio::at_rate(data, 44100);
        let expected: Vec<_> = a.data.iter().map(|x| channel(x)).collect::<Result<_>>()?;
        for limit in [Some(1), Some(2), None] {
            let mut actual = a.clone();
            io::parallel::with_limit(limit, || convert_audio(&mut actual))?;
            assert_eq!(actual.rate, io::RATE);
            assert_eq!(actual.data, expected);
            convert_audio(&mut actual)?;
            assert_eq!(actual.data, expected);
        }
        Ok(())
    }
    #[test]
    fn endpoints_and_partition_invariance() -> Result<()> {
        assert_eq!(io::frames_at(147, 44100, 48000), 160);
        assert_eq!(
            io::frames_at(44100 * 36000 + 512, 44100, 48000),
            48000 * 36000 + 557
        );
        for n in [1, 2, 147, 513, 10001] {
            let mut x = vec![0.; n];
            x[0] = 1.;
            x[n - 1] = 1.;
            let y = channel(&x)?;
            assert_eq!(y.len(), (n * 160 + 73) / 147);
            assert!(y[0] > 0.94);
            assert!(y.last().unwrap().abs() > 0.45);
            let mut z = y.clone();
            z.fill(0.);
            for (i, b) in z.chunks_mut(37).enumerate() {
                render(&x, 37 * i, b)?;
            }
            assert_eq!(z, y);
        }
        Ok(())
    }
    #[test]
    fn in_band_level_and_phase() -> Result<()> {
        for hz in [0., 997., 20000.] {
            let sample = |i: usize, rate: f64| (2. * PI * hz * i as f64 / rate).cos() as f32;
            let x: Vec<_> = (0..4410).map(|i| sample(i, 44100.)).collect();
            let y = channel(&x)?;
            for (i, v) in y.iter().enumerate().take(4640).skip(160) {
                assert!((*v - sample(i, 48000.)).abs() < 3e-6);
            }
        }
        Ok(())
    }
}
