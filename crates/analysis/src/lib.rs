//! Analysis uses explicit speaker labels. Never interpret raw object tracks as speakers.
pub mod alignment;
pub mod bands;
pub mod clipping;
pub mod downmix;
pub mod dynamics;
pub mod imaging;
pub mod peaks;
pub mod timeline;
use anyhow::{Result, ensure};
use ebur128::{Channel as C, EbuR128, Mode};
use mr_io::{self as io, Audio};
use rustfft::{FftPlanner, num_complex::Complex64 as Z};
use serde_json::{Value, json};
use std::{f64::consts::TAU, path::Path, process::Command};

pub fn db(v: f64) -> Option<f64> {
    (v > 0. && v.is_finite()).then(|| 20. * v.log10())
}
pub fn power(x: &[f32]) -> f64 {
    x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / x.len().max(1) as f64
}
pub fn correlation(x: &[f32], y: &[f32]) -> Option<f64> {
    if x.len() != y.len() {
        return None;
    }
    let denominator = (power(x) * power(y)).sqrt() * x.len() as f64;
    (denominator > 1e-16).then(|| {
        (x.iter()
            .zip(y)
            .map(|(&a, &b)| a as f64 * b as f64)
            .sum::<f64>()
            / denominator)
            .clamp(-1., 1.)
    })
}
pub fn channel(x: &[f32]) -> Value {
    let level = power(x).sqrt();
    let peak = x.iter().map(|n| n.abs()).fold(0., f32::max);
    let dc = x.iter().map(|&v| v as f64).sum::<f64>() / x.len() as f64;
    json!({"peak":peak,"rms":level,"rms_dbfs":db(level),"peak_dbfs":db(peak as f64),"dc":dc,"digital_silence":peak==0.})
}
fn loudness_meter(a: &Audio, tracks: bool, mode: Mode) -> Result<(EbuR128, &'static str)> {
    a.valid()?;
    let c = a.channels();
    let mut m = EbuR128::new(c as u32, a.rate, mode)?;
    let speakers = c == 12 && a.mask == Some(0x2d63f);
    let surround = c == 6 && matches!(a.mask, Some(0x3f | 0x60f));
    if surround {
        m.set_channel_map(&[
            C::Left,
            C::Right,
            C::Center,
            C::Unused,
            C::LeftSurround,
            C::RightSurround,
        ])?;
    }
    if speakers {
        m.set_channel_map(&[
            C::Left,
            C::Right,
            C::Center,
            C::Unused,
            C::Mp135,
            C::Mm135,
            C::Mp090,
            C::Mm090,
            C::Up030,
            C::Um030,
            C::Up135,
            C::Um135,
        ])?;
    }
    let layout = match (c, speakers, tracks) {
        (_, _, true) => "tracks",
        (_, true, _) => "7.1.4",
        (6, _, false) if surround => "5.1",
        (1, ..) if matches!(a.mask, None | Some(0 | 4)) => "mono",
        (2, ..) if matches!(a.mask, None | Some(0 | 3)) => "stereo",
        _ => "unknown",
    };
    Ok((m, layout))
}
pub fn meter(a: &Audio, tracks: bool) -> Result<Value> {
    let _prof = io::profile::span("analysis:meter");
    let c = a.channels();
    let plan = tracks.then(|| io::parallel::Plan::cpu(c, a.frames(), 4 * 1024 * 1024));
    let (layout, lufs, lra, measured) = if let Some(plan) = plan.filter(|v| v.jobs() > 1) {
        // No programme LUFS or LRA for raw ADM tracks. Keep the same
        // true-peak implementation, chunk boundaries and trailing flush.
        a.valid()?;
        let measured = plan.map("analysis:track_meter", a.data.iter().collect(), |x| {
            let v = channel(x);
            if v["digital_silence"] == true {
                return Ok((0., v));
            }
            let mut m = EbuR128::new(1, a.rate, Mode::TRUE_PEAK)?;
            for block in x.chunks(16384) {
                io::check()?;
                m.add_frames_planar_f32(&[block])?;
            }
            m.add_frames_f32(&[0.; 64])?;
            Ok((m.true_peak(0)?, v))
        })?;
        ("tracks", None, None, measured)
    } else {
        let (mut m, layout) = loudness_meter(a, tracks, Mode::I | Mode::LRA | Mode::TRUE_PEAK)?;
        for i in (0..a.frames()).step_by(16384) {
            io::check()?;
            let b: Vec<_> = a
                .data
                .iter()
                .map(|x| &x[i..(i + 16384).min(a.frames())])
                .collect();
            m.add_frames_planar_f32(&b)?;
        }
        let lufs = if !tracks && layout != "unknown" {
            m.loudness_global().ok().filter(|x| x.is_finite())
        } else {
            None
        };
        let lra = lufs.and_then(|_| m.loudness_range().ok().filter(|x| x.is_finite()));
        m.add_frames_f32(&vec![0.; c * 64])?;
        let mut measured = Vec::with_capacity(c);
        for (i, x) in a.data.iter().enumerate() {
            measured.push((m.true_peak(i as u32)?, channel(x)));
        }
        (layout, lufs, lra, measured)
    };
    let mut peak = 0f64;
    let mut channels = Vec::with_capacity(c);
    for (tp, mut v) in measured {
        peak = peak.max(tp);
        v["true_peak_dbtp"] = json!(db(tp));
        channels.push(v);
    }
    let lr = if c == 2 {
        correlation(&a.data[0], &a.data[1])
    } else {
        None
    };
    Ok(
        json!({"sample_rate":a.rate,"frames":a.frames(),"layout":layout,"channel_mask":a.mask,"channels":channels,"integrated_lufs":lufs,"lra_lu":lra,"true_peak_dbtp":db(peak),"lr_correlation":lr,"loudness_note":lufs.is_none().then_some("unsupported layout or no gated blocks")}),
    )
}
pub fn dr(a: &Audio, work: &Path) -> Result<Value> {
    Ok(dr_analysis(a, work)?["aggregates"]["track"].take())
}
fn dr_analysis(a: &Audio, work: &Path) -> Result<Value> {
    let dir = io::tempdir_in(work)?;
    let p = dir.path().join("meter.wav");
    a.write(&p)?;
    let mut data: Value = serde_json::from_slice(&io::exec(
        Command::new(io::tool("mdrmeter"))
            .arg("analyze")
            .arg(&p)
            .args(["--format", "json"]),
    )?)?;
    Ok(data["data"]["analysis"].take())
}
fn window(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos())
        .collect()
}
fn powers(a: &Audio, max_len: usize) -> (Vec<f64>, f64) {
    let n = a
        .frames()
        .min(max_len)
        .max(16)
        .next_power_of_two()
        .min(max_len);
    let mut buf = vec![Z::default(); n];
    let mut powers = vec![0.; n / 2 + 1];
    let fft = FftPlanner::new().plan_fft_forward(n);
    let win = window(n);
    for x in &a.data {
        for i in (0..x.len().saturating_sub(n / 2).max(1)).step_by(n / 2) {
            for (k, s) in buf.iter_mut().enumerate() {
                *s = Z::from(win[k] * x.get(i + k).copied().unwrap_or(0.) as f64)
            }
            fft.process(&mut buf);
            for (p, b) in powers.iter_mut().zip(&buf) {
                *p += b.norm_sqr()
            }
        }
    }
    powers[0] *= 0.5;
    powers[n / 2] *= 0.5;
    (powers, a.rate as f64 / n as f64)
}
pub fn spectrum(a: &Audio, max_len: usize) -> Value {
    let _prof = io::profile::span("analysis:spectrum");
    let (powers, hz) = powers(a, max_len);
    let total = powers.iter().sum::<f64>();
    let part = |lo: f64, hi: f64| {
        let e = powers
            .iter()
            .enumerate()
            .filter(|(i, _)| (*i as f64) * hz >= lo && (*i as f64) * hz < hi)
            .map(|(_, p)| p)
            .sum::<f64>();
        db((e / total).sqrt())
    };
    let mut acc = 0.;
    let limit = powers
        .iter()
        .position(|&p| {
            acc += p;
            acc >= 0.999 * total
        })
        .map(|i| i as f64 * hz);
    let bands: Vec<_> = (-17..=13)
        .map(|i| {
            let f = 1000. * 2f64.powf(i as f64 / 3.);
            json!([f, part(f / 2f64.powf(1. / 6.), f * 2f64.powf(1. / 6.))])
        })
        .collect();
    json!({"bin_hz":hz,"bandwidth_999_hz":if total>0.{limit}else{None},"below_20_db":part(0.,20.),"sub_30_90_db":part(30.,90.),"above_120_db":part(120.+1e-9,f64::INFINITY),"third_octave_relative_db":bands})
}
pub fn defects(a: &Audio) -> Value {
    let _prof = io::profile::span("analysis:defects");
    let mut dc = vec![];
    for (ch, x) in a.data.iter().enumerate() {
        let avg = x.iter().map(|&v| v as f64).sum::<f64>() / x.len() as f64;
        if avg.abs() > 0.001
            && x.len() >= a.rate as usize
            && x.chunks(a.rate as usize).all(|v| {
                v.iter().map(|&y| y as f64).sum::<f64>() * avg.signum() > 0.0005 * v.len() as f64
            })
        {
            dc.push(ch)
        }
    }
    let p: Vec<_> = a.data.iter().map(|x| power(x)).collect();
    let balance = if p.len() == 2 {
        db((p[0] / p[1]).sqrt())
    } else {
        None
    };
    json!({"declip":clipping::evidence(a),"remove_dc":{"confirmed":!dc.is_empty(),"channels":dc},"balance":{"difference_db":balance,"confirmed":false,"note":"requires a reference measurement"}})
}
pub fn characterize(a: &Audio) -> Result<Value> {
    let _prof = io::profile::span("analysis:characterize");
    let mut metrics = frozen_metrics(a)?;
    if a.channels() == 2 && matches!(a.mask, None | Some(0 | 3)) {
        metrics["band_correlation"] = bands::stereo(a)?.correlation();
    }
    Ok(metrics)
}
// Stored in frozen manifests, whose hashes participate in recipe identity.
pub fn frozen_metrics(a: &Audio) -> Result<Value> {
    let _prof = io::profile::span("analysis:frozen_metrics");
    let mut v = meter(a, false)?;
    v["spectrum"] = spectrum(a, 16384);
    let n = (a.rate / 10).max(1) as usize;
    let mut active = 0;
    let mut energy = 0.;
    for i in (0..a.frames()).step_by(n) {
        let e = a
            .data
            .iter()
            .map(|x| power(&x[i..(i + n).min(x.len())]))
            .sum::<f64>()
            / a.channels() as f64;
        if e > 1e-6 {
            active += 1;
            energy += e;
        }
    }
    v["active_fraction"] = json!(active as f64 / a.frames().div_ceil(n) as f64);
    v["active_rms_dbfs"] = json!(db((energy / active as f64).sqrt()));
    if a.channels() == 2 {
        let l = power(&a.data[0]);
        let r = power(&a.data[1]);
        v["pan"] = json!((r - l) / (r + l));
    }
    Ok(v)
}
pub fn delta(a: &Audio, b: &Audio) -> Result<Value> {
    ensure!(
        a.rate == b.rate
            && a.channels() == b.channels()
            && a.frames() == b.frames()
            && a.mask == b.mask,
        "unaligned comparison"
    );
    let mut d = vec![];
    for (x, y) in a.data.iter().zip(&b.data) {
        let err = x.iter().zip(y).map(|(&x, &y)| (x as f64 - y as f64).abs());
        d.push(json!({"correlation":correlation(x,y),"rms_delta_db":db((power(y)/power(x)).sqrt()),"max_abs_error":err.clone().fold(0.,f64::max),"error_rms":(err.map(|t|t*t).sum::<f64>()/x.len() as f64).sqrt()}));
    }
    Ok(json!({"channels":d,"a":characterize(a)?,"b":characterize(b)?}))
}
// Estimate relative phase only over common active bins. The sign is B relative to A.
pub fn phase(rate: u32, a: &[f32], b: &[f32]) -> Value {
    let n = 8192;
    let ff = FftPlanner::new().plan_fft_forward(n);
    let w = window(n);
    // Include every bin centred within 30–100 Hz on the measured clock.
    let band = (30 * n).div_ceil(rate as usize)..=(100 * n / rate as usize).min(n / 2);
    let mut spectra = vec![(Z::default(), 0f64, 0f64); band.clone().count()];
    let mut blocks = 0;
    for i in (0..a.len().min(b.len()).saturating_sub(n - 1)).step_by(n / 2) {
        let fft = |v: &[f32]| {
            let mut y: Vec<_> = w
                .iter()
                .zip(&v[i..])
                .map(|(w, &s)| Z::from(w * s as f64))
                .collect();
            ff.process(&mut y);
            y
        };
        let (x, y) = (fft(a), fft(b));
        blocks += 1;
        for (j, (xy, xx, yy)) in band.clone().zip(&mut spectra) {
            *xy += x[j].conj() * y[j];
            *xx += x[j].norm_sqr();
            *yy += y[j].norm_sqr()
        }
    }
    let mut bins = vec![];
    for (j, (xy, xx, yy)) in band.zip(spectra) {
        if blocks < 2 || xx.min(yy) < 1e-12 {
            continue;
        }
        let coh = xy.norm_sqr() / (xx * yy);
        let phase = xy.arg().to_degrees();
        bins.push(json!({"hz":j as f64*rate as f64/n as f64,"phase_deg":phase,"coherence":coh,"check_phase":coh>=0.8&&phase.abs()>45.,"cancellation":coh>=0.8&&xy.re<0.&&yy+2.*xy.re<0.,"sum_delta_db":db(((xx+yy+2.*xy.re)/xx).sqrt())}));
    }
    json!({"windows":blocks,"bins":bins,"not_applicable":bins.is_empty().then_some("too short or no overlap")})
}
/// Match the actual audition interval by scalar gain only. Gated loudness
/// may change membership after the first pass, so remeasure before publishing.
pub fn match_loudness(a: &mut Audio, target: f64) -> Result<Value> {
    ensure!(target.is_finite(), "invalid loudness target");
    let mut after = meter(a, false)?;
    let before = after.clone();
    let mut applied = 0.;
    for _ in 0..5 {
        let level = after["integrated_lufs"].as_f64().ok_or_else(|| {
            anyhow::anyhow!("cannot match silence, short audio or unknown layout")
        })?;
        let gap = target - level;
        if gap.abs() <= 0.001 {
            let mut warnings = vec![];
            if let Some(p) = after["true_peak_dbtp"].as_f64().filter(|p| *p > 0.) {
                warnings.push(json!({"code":"audition_peak","actual_dbtp":p,"message":"Playback may clip above 0 dBTP"}));
            }
            return Ok(
                json!({"audition_only":true,"audition_gain_db":applied,"target_lufs":target,"before":before,"after":after,"warnings":warnings}),
            );
        }
        let k = 10f64.powf(gap / 20.) as f32;
        ensure!(k.is_finite() && k > 0., "unrepresentable audition gain");
        for v in a.data.iter_mut().flatten() {
            *v *= k;
        }
        applied += gap;
        after = meter(a, false)?;
    }
    anyhow::bail!("cannot reach target loudness with constant gain")
}

#[test]
fn audition_peak() {
    let mut a = Audio::new(vec![vec![0.; 48000]; 2]);
    assert!(match_loudness(&mut a, -18.).is_err());
    for x in &mut a.data {
        for (i, v) in x.iter_mut().enumerate() {
            *v = (i as f32 * 0.1).sin() * 0.01;
        }
        x[10000] = 0.8;
    }
    let v = match_loudness(&mut a, -18.).unwrap();
    assert!((v["after"]["integrated_lufs"].as_f64().unwrap() + 18.).abs() < 0.001);
    assert_eq!(v["warnings"][0]["code"], "audition_peak");
    assert!(a.data[0][10000] > 1.);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phase_includes_last_bin_below_100_hz_on_both_clocks() {
        for (rate, upper) in [(44100, 18), (48000, 17)] {
            let x: Vec<f32> = (0..16384)
                .map(|i| (TAU * (i * upper) as f64 / 8192.).sin() as f32)
                .collect();
            let y: Vec<_> = x.iter().map(|v| -v).collect();
            let report = phase(rate, &x, &y);
            let last = report["bins"].as_array().unwrap().last().unwrap();
            assert_eq!(last["hz"], (upper * rate) as f64 / 8192.);
            assert_eq!(last["cancellation"], true);
        }
    }

    #[test]
    fn respect_explicit_small_layouts() -> Result<()> {
        let tone: Vec<_> = (0..48000).map(|i| (i as f32 * 0.13).sin() * 0.2).collect();
        for (channels, standard, special) in [(1, 4, 8), (2, 3, 12)] {
            let mut a = Audio::new(vec![tone.clone(); channels]);
            for mask in [None, Some(0), Some(standard)] {
                a.mask = mask;
                assert!(meter(&a, false)?["integrated_lufs"].is_number());
            }
            a.mask = Some(special);
            let v = meter(&a, false)?;
            assert_eq!(v["layout"], "unknown");
            assert!(v["integrated_lufs"].is_null());
            assert!(v["true_peak_dbtp"].is_number());
            assert!(match_loudness(&mut a, -18.).is_err());
            assert!(timeline::analyze(&a, 0, None, Path::new(".")).is_err());
        }
        Ok(())
    }

    #[test]
    fn routing() -> Result<()> {
        let mut a = Audio::new(vec![vec![0.; 48000]; 12]);
        a.mask = Some(0x2d63f);
        for (i, x) in a.data[3].iter_mut().enumerate() {
            *x = (i as f32 * 0.13).sin() * 0.2
        }
        let m = meter(&a, false)?;
        assert!(m["integrated_lufs"].is_null());
        assert!(m["true_peak_dbtp"].as_f64().unwrap() > -15.);
        a.data.swap(3, 11);
        assert!(meter(&a, false)?["integrated_lufs"].is_number());
        Ok(())
    }
}
