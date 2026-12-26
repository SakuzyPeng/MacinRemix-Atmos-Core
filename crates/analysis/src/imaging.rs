//! Stereo imaging retention, hard-center dominance and codec spatial fidelity checks.
use crate::{Z, downmix, power};
use anyhow::{Result, ensure};
use mr_io::{self as io, Audio};
use rustfft::FftPlanner;
use serde_json::{Value, json};

const HIGHPASS_HZ: f64 = 200.0;
const MAX_ILD_DB: f64 = 40.0;
const FULL_BAND_714: [usize; 11] = [0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11];

#[derive(Clone, Copy)]
struct WinStats {
    start: usize,
    end: usize,
    ref_energy: f64,
    ref_mid: f64,
    ref_side: f64,
    cand_mid: f64,
    cand_side: f64,
    ref_ild_db: f64,
    cand_ild_db: f64,
}

impl WinStats {
    fn ref_side_fraction(self) -> f64 {
        let tot = self.ref_mid + self.ref_side;
        if tot > 0. { self.ref_side / tot } else { 0. }
    }
    fn cand_side_fraction(self) -> f64 {
        let tot = self.cand_mid + self.cand_side;
        if tot > 0. { self.cand_side / tot } else { 0. }
    }
    fn collapsed(self) -> bool {
        let rs = self.ref_side_fraction();
        let cs = self.cand_side_fraction();
        let side_drop = rs >= 0.20 && cs < rs * 0.65;
        let ild_drop = self.ref_ild_db.abs() >= 2.0
            && (self.ref_ild_db.abs() - self.cand_ild_db.abs() >= 1.5
                || (self.ref_ild_db * self.cand_ild_db < 0.0
                    && (self.ref_ild_db - self.cand_ild_db).abs() >= 2.0));
        side_drop || ild_drop
    }
    fn severity(self) -> f64 {
        let rs = self.ref_side_fraction();
        let cs = self.cand_side_fraction();
        let side_sev = if rs >= 0.20 {
            ((rs - cs) / rs).max(0.) * 10.0
        } else {
            0.0
        };
        let ild_sev = if self.ref_ild_db.abs() >= 2.0 {
            (self.ref_ild_db.abs() - self.cand_ild_db.abs()).max(0.)
                + if self.ref_ild_db * self.cand_ild_db < 0.0 {
                    (self.ref_ild_db - self.cand_ild_db).abs()
                } else {
                    0.0
                }
        } else {
            0.0
        };
        side_sev.max(ild_sev)
    }
}

fn p95(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(values[((values.len() - 1) * 95 + 50) / 100])
}

fn ild_db(el: f64, er: f64) -> f64 {
    (10.0 * ((er + 1e-18) / (el + 1e-18)).log10()).clamp(-MAX_ILD_DB, MAX_ILD_DB)
}

fn stereo_band_stats(
    l: &[f32],
    r: &[f32],
    fft: &dyn rustfft::Fft<f64>,
    buf_l: &mut [Z],
    buf_r: &mut [Z],
    min_bin: usize,
) -> (f64, f64, f64, f64, f64) {
    // Even extension (DCT-II boundary conditions) gives every sample equal
    // weight without a wrap discontinuity or borrowing from adjacent windows.
    let n = fft.len();
    let buf_l = &mut buf_l[..n];
    let buf_r = &mut buf_r[..n];
    for (buf, samples) in [(&mut *buf_l, l), (&mut *buf_r, r)] {
        for (bin, &x) in buf
            .iter_mut()
            .zip(samples.iter().chain(samples.iter().rev()))
        {
            *bin = Z::from(f64::from(x));
        }
    }
    fft.process(buf_l);
    fft.process(buf_r);
    let (mut el, mut er, mut mid, mut side) = (0.0, 0.0, 0.0, 0.0);
    for k in min_bin..=n / 2 {
        let a = buf_l[k];
        let b = buf_r[k];
        el += a.norm_sqr();
        er += b.norm_sqr();
        let m = (a + b) * 0.5;
        let s = (a - b) * 0.5;
        mid += m.norm_sqr();
        side += s.norm_sqr();
    }
    // Parseval: one-sided power cancels the duplicated samples. Normalize
    // by FFT length so a partial last window contributes its actual energy.
    let scale = 1.0 / n as f64;
    (
        (el + er) * scale,
        mid * scale,
        side * scale,
        el * scale,
        er * scale,
    )
}

/// Compare >=200 Hz stereo imaging (Side% and 0.5s ILD) between a stereo reference
/// and a stereo candidate (such as a 2.0 downmix or binaural render).
pub fn compare_stereo_imaging(
    reference: &Audio,
    candidate: &Audio,
    structure: Option<&Value>,
) -> Result<Value> {
    ensure!(
        reference.channels() == 2
            && candidate.channels() == 2
            && reference.rate > 0
            && reference.rate == candidate.rate,
        "imaging comparison requires rate-matched stereo audio"
    );
    let rate = reference.rate as usize;
    let frames = reference.frames().min(candidate.frames());
    let step = (rate / 2).max(1);
    let mut planner = FftPlanner::new();
    let mut buf_l = vec![Z::default(); 2 * step];
    let mut buf_r = vec![Z::default(); 2 * step];
    let mut windows = Vec::new();
    for start in (0..frames).step_by(step) {
        io::check()?;
        let end = (start + step).min(frames);
        if end - start < step / 4 {
            continue;
        }
        let fft_len = 2 * (end - start);
        let fft = planner.plan_fft_forward(fft_len);
        let min_bin = (HIGHPASS_HZ * fft_len as f64 / rate as f64).ceil() as usize;
        let (re, rm, rs, rel, rer) = stereo_band_stats(
            &reference.data[0][start..end],
            &reference.data[1][start..end],
            fft.as_ref(),
            &mut buf_l,
            &mut buf_r,
            min_bin,
        );
        let (_, cm, cs, cel, cer) = stereo_band_stats(
            &candidate.data[0][start..end],
            &candidate.data[1][start..end],
            fft.as_ref(),
            &mut buf_l,
            &mut buf_r,
            min_bin,
        );
        windows.push(WinStats {
            start,
            end,
            ref_energy: re,
            ref_mid: rm,
            ref_side: rs,
            cand_mid: cm,
            cand_side: cs,
            ref_ild_db: ild_db(rel, rer),
            cand_ild_db: ild_db(cel, cer),
        });
    }

    let mean_energy = if windows.is_empty() {
        0.0
    } else {
        windows.iter().map(|w| w.ref_energy).sum::<f64>() / windows.len() as f64
    };
    let floor = (mean_energy * 1e-3).max(1e-12);
    let active: Vec<WinStats> = windows
        .iter()
        .copied()
        .filter(|w| w.ref_energy >= floor)
        .collect();

    let summarize = |slice: &[WinStats]| -> Value {
        let rm: f64 = slice.iter().map(|w| w.ref_mid).sum();
        let rs: f64 = slice.iter().map(|w| w.ref_side).sum();
        let cm: f64 = slice.iter().map(|w| w.cand_mid).sum();
        let cs: f64 = slice.iter().map(|w| w.cand_side).sum();
        let ref_sf = (rm + rs > 0.).then(|| rs / (rm + rs));
        let cand_sf = (cm + cs > 0.).then(|| cs / (cm + cs));
        let side_ret = ref_sf
            .zip(cand_sf)
            .and_then(|(a, b)| (a > 1e-6).then(|| b / a));
        let ref_p95 = p95(slice.iter().map(|w| w.ref_ild_db.abs()).collect());
        let cand_p95 = p95(slice.iter().map(|w| w.cand_ild_db.abs()).collect());
        let ild_ret = ref_p95
            .zip(cand_p95)
            .and_then(|(a, b)| (a > 1e-6).then(|| b / a));
        let collapsed = slice.iter().filter(|w| w.collapsed()).count();
        let mut max_run = 0usize;
        let mut run = 0usize;
        let mut prev_end = None;
        for w in slice {
            if w.collapsed() {
                if prev_end == Some(w.start) {
                    run += 1;
                } else {
                    run = 1;
                }
                prev_end = Some(w.end);
                max_run = max_run.max(run);
            } else {
                run = 0;
                prev_end = None;
            }
        }
        let frac = if slice.is_empty() {
            0.0
        } else {
            collapsed as f64 / slice.len() as f64
        };
        json!({
            "active_windows": slice.len(),
            "ref_side_fraction": ref_sf,
            "cand_side_fraction": cand_sf,
            "side_retention": side_ret,
            "ref_p95_abs_ild_db": ref_p95,
            "cand_p95_abs_ild_db": cand_p95,
            "ild_retention": ild_ret,
            "collapsed_windows": collapsed,
            "collapsed_fraction": frac,
            "max_consecutive_collapsed": max_run,
        })
    };

    let mut hotspots: Vec<WinStats> = active.iter().copied().filter(|w| w.collapsed()).collect();
    hotspots.sort_by(|a, b| b.severity().total_cmp(&a.severity()));
    hotspots.truncate(10);
    let hotspot_json: Vec<Value> = hotspots
        .into_iter()
        .map(|w| {
            json!({
                "start_s": w.start as f64 / rate as f64,
                "end_s": w.end as f64 / rate as f64,
                "ref_side_fraction": w.ref_side_fraction(),
                "cand_side_fraction": w.cand_side_fraction(),
                "ref_ild_db": w.ref_ild_db,
                "cand_ild_db": w.cand_ild_db,
            })
        })
        .collect();

    let mut sections = vec![];
    if let Some(list) = structure.and_then(|v| v["sections"].as_array()) {
        for s in list {
            let lo = (s["start"].as_u64().unwrap_or_default() as usize).min(frames);
            let hi = (s["end"].as_u64().unwrap_or_default() as usize).min(frames);
            if lo >= hi {
                continue;
            }
            let sub: Vec<WinStats> = active
                .iter()
                .copied()
                .filter(|w| w.start >= lo && w.end <= hi)
                .collect();
            if sub.is_empty() {
                continue;
            }
            let mut row = summarize(&sub);
            row["id"] = s["id"].clone();
            row["interval"] = json!([lo, hi]);
            sections.push(row);
        }
    }

    Ok(json!({
        "highpass_hz": HIGHPASS_HZ,
        "window_seconds": step as f64 / rate as f64,
        "overall": summarize(&active),
        "sections": sections,
        "hotspots": hotspot_json,
    }))
}

/// Measure full-track, per-window and per-section hard center (C) channel share in 7.1.4 audio.
pub fn center_dominance(a: &Audio, structure: Option<&Value>) -> Result<Value> {
    ensure!(
        a.channels() == 12 && a.mask == Some(0x2d63f),
        "expected 7.1.4"
    );
    let rate = a.rate as usize;
    let step = (rate / 2).max(1);
    let slice_power = |lo: usize, hi: usize| -> (f64, f64) {
        let c = power(&a.data[2][lo..hi]);
        let full: f64 = FULL_BAND_714
            .iter()
            .map(|&i| power(&a.data[i][lo..hi]))
            .sum();
        (c, full)
    };
    let (c_all, full_all) = slice_power(0, a.frames());
    let overall = (full_all > 0.).then(|| c_all / full_all);
    let floor = (full_all * 1e-2).max(1e-12);

    let mut max_win: Option<(f64, usize, usize)> = None;
    for start in (0..a.frames()).step_by(step) {
        let end = (start + step).min(a.frames());
        if end - start < step / 4 {
            continue;
        }
        let (c, full) = slice_power(start, end);
        if full >= floor {
            let frac = c / full;
            if max_win.is_none_or(|(best, _, _)| frac > best) {
                max_win = Some((frac, start, end));
            }
        }
    }

    let mut sections = vec![];
    if let Some(list) = structure.and_then(|v| v["sections"].as_array()) {
        for s in list {
            let lo = (s["start"].as_u64().unwrap_or_default() as usize).min(a.frames());
            let hi = (s["end"].as_u64().unwrap_or_default() as usize).min(a.frames());
            if hi.saturating_sub(lo) < rate * 2 {
                continue;
            }
            let (c, full) = slice_power(lo, hi);
            if full >= floor {
                sections.push(json!({
                    "id": s["id"],
                    "interval": [lo, hi],
                    "center_fraction": c / full,
                }));
            }
        }
    }

    Ok(json!({
        "overall_center_fraction": overall,
        "max_window": max_win.map(|(frac, lo, hi)| json!({
            "center_fraction": frac,
            "start_s": lo as f64 / rate as f64,
            "end_s": hi as f64 / rate as f64,
        })),
        "sections": sections,
    }))
}

/// Compare spatial imaging before and after a 7.1.4 codec/clustering round-trip.
pub fn compare_714_imaging(
    reference: &Audio,
    decoded: &Audio,
    structure: Option<&Value>,
) -> Result<Value> {
    ensure!(
        reference.channels() == 12
            && decoded.channels() == 12
            && reference.mask == Some(0x2d63f)
            && decoded.mask == Some(0x2d63f),
        "expected 7.1.4 audio"
    );
    let ref_20 = downmix::apply(reference, "2.0")?;
    let dec_20 = downmix::apply(decoded, "2.0")?;
    let mut report = compare_stereo_imaging(&ref_20, &dec_20, structure)?;

    let fracs = |a: &Audio| -> [f64; 12] {
        let p: Vec<f64> = a.data.iter().map(|x| power(x)).collect();
        let full: f64 = FULL_BAND_714.iter().map(|&i| p[i]).sum();
        std::array::from_fn(|i| {
            if full > 0. && i != 3 {
                p[i] / full
            } else {
                0.0
            }
        })
    };
    let rf = fracs(reference);
    let df = fracs(decoded);
    let mut worst_ch = downmix::INPUT[0];
    let mut worst_delta = 0.0f64;
    for &i in &FULL_BAND_714 {
        let d = (df[i] - rf[i]).abs();
        if d > worst_delta {
            worst_delta = d;
            worst_ch = downmix::INPUT[i];
        }
    }
    report["center_fraction_delta"] = json!(df[2] - rf[2]);
    report["max_channel_power_delta"] = json!(worst_delta);
    report["max_channel_power_delta_channel"] = json!(worst_ch);
    Ok(report)
}

pub fn stereo_collapse_warnings(report: &Value, path: &str) -> Vec<Value> {
    let ov = &report["overall"];
    if ov["active_windows"].as_u64().unwrap_or(0) < 2 {
        return vec![];
    }
    let mut reasons = vec![];
    let ref_sf = ov["ref_side_fraction"].as_f64().unwrap_or(0.0);
    let side_ret = ov["side_retention"].as_f64();
    if ref_sf >= 0.12 && side_ret.is_some_and(|r| r < 0.75) {
        reasons.push("overall_side_drop");
    }
    let ref_ild = ov["ref_p95_abs_ild_db"].as_f64().unwrap_or(0.0);
    let ild_ret = ov["ild_retention"].as_f64();
    if ref_ild >= 2.0 && ild_ret.is_some_and(|r| r < 0.70) {
        reasons.push("overall_ild_drop");
    }
    let frac = ov["collapsed_fraction"].as_f64().unwrap_or(0.0);
    let run = ov["max_consecutive_collapsed"].as_u64().unwrap_or(0);
    if frac >= 0.08 || run >= 3 {
        reasons.push("collapsed_windows");
    }
    let mut affected_sections = vec![];
    if let Some(secs) = report["sections"].as_array() {
        for s in secs {
            let aw = s["active_windows"].as_u64().unwrap_or(0);
            let rs = s["ref_side_fraction"].as_f64().unwrap_or(0.0);
            let sr = s["side_retention"].as_f64();
            let cf = s["collapsed_fraction"].as_f64().unwrap_or(0.0);
            let ild_drop = s["ref_p95_abs_ild_db"].as_f64().is_some_and(|db| db >= 2.0)
                && s["ild_retention"].as_f64().is_some_and(|r| r < 0.70);
            if aw >= 4 && ((rs >= 0.15 && sr.is_some_and(|r| r < 0.70)) || ild_drop || cf >= 0.20) {
                affected_sections.push(json!({
                    "id": s["id"],
                    "ref_side_fraction": rs,
                    "cand_side_fraction": s["cand_side_fraction"],
                    "side_retention": sr,
                    "ref_p95_abs_ild_db": s["ref_p95_abs_ild_db"],
                    "cand_p95_abs_ild_db": s["cand_p95_abs_ild_db"],
                    "ild_retention": s["ild_retention"],
                    "collapsed_fraction": cf,
                }));
            }
        }
    }
    if !affected_sections.is_empty() {
        reasons.push("section_side_or_ild_collapse");
    }
    if reasons.is_empty() {
        return vec![];
    }
    vec![json!({
        "code": "stereo_imaging_collapse",
        "path": path,
        "reasons": reasons,
        "side_retention": side_ret,
        "ild_retention": ild_ret,
        "collapsed_fraction": frac,
        "max_consecutive_collapsed": run,
        "affected_sections": affected_sections,
        "hotspots": report["hotspots"],
    })]
}

pub fn center_dominance_warnings(report: &Value, renderer: &str) -> Vec<Value> {
    let overall = report["overall_center_fraction"].as_f64().unwrap_or(0.0);
    let mut hot_sections = vec![];
    if let Some(secs) = report["sections"].as_array() {
        for s in secs {
            if s["center_fraction"].as_f64().is_some_and(|c| c > 0.50) {
                hot_sections.push(s.clone());
            }
        }
    }
    if overall <= 0.32 && hot_sections.is_empty() {
        return vec![];
    }
    vec![json!({
        "code": "hard_center_dominance",
        "renderer": renderer,
        "overall_center_fraction": overall,
        "overall_threshold": 0.32,
        "section_threshold": 0.50,
        "max_window": report["max_window"],
        "hot_sections": hot_sections,
    })]
}

pub fn codec_imaging_warnings(report: &Value, codec_name: &str) -> Vec<Value> {
    let ov = &report["overall"];
    // Full-band channel drift is independent of the >=200 Hz window gate.
    let enough_windows = ov["active_windows"].as_u64().unwrap_or(0) >= 2;
    let mut reasons = vec![];
    let ref_sf = ov["ref_side_fraction"].as_f64().unwrap_or(0.0);
    let side_ret = ov["side_retention"].as_f64();
    if enough_windows && ref_sf >= 0.12 && side_ret.is_some_and(|r| r < 0.80) {
        reasons.push("codec_side_drop");
    }
    let ref_ild = ov["ref_p95_abs_ild_db"].as_f64().unwrap_or(0.0);
    let ild_ret = ov["ild_retention"].as_f64();
    if enough_windows && ref_ild >= 2.0 && ild_ret.is_some_and(|r| r < 0.75) {
        reasons.push("codec_ild_drop");
    }
    let frac = ov["collapsed_fraction"].as_f64().unwrap_or(0.0);
    if enough_windows && frac >= 0.08 {
        reasons.push("codec_collapsed_windows");
    }
    let ch_delta = report["max_channel_power_delta"].as_f64().unwrap_or(0.0);
    if ch_delta > 0.10 {
        reasons.push("codec_channel_power_shift");
    }
    if reasons.is_empty() {
        return vec![];
    }
    vec![json!({
        "code": "codec_imaging_collapse",
        "codec": codec_name,
        "reasons": reasons,
        "side_retention": side_ret,
        "ild_retention": ild_ret,
        "collapsed_fraction": frac,
        "center_fraction_delta": report["center_fraction_delta"],
        "max_channel_power_delta": ch_delta,
        "max_channel_power_delta_channel": report["max_channel_power_delta_channel"],
    })]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn sine(n: usize, hz: f64) -> Vec<f32> {
        (0..n)
            .map(|i| (TAU * hz * i as f64 / 48000.0).sin() as f32 * 0.3)
            .collect()
    }

    #[test]
    fn detects_stereo_collapse_and_passes_preserved_mix() -> Result<()> {
        let n = 48000 * 4;
        let a = sine(n, 440.0);
        let b = sine(n, 660.0);
        // Wide stereo reference: different tones left/right plus alternating pan.
        let mut l = vec![0f32; n];
        let mut r = vec![0f32; n];
        for i in 0..n {
            if (i / 24000) % 2 == 0 {
                l[i] = a[i];
                r[i] = 0.2 * b[i];
            } else {
                l[i] = 0.2 * a[i];
                r[i] = b[i];
            }
        }
        let reference = Audio::new(vec![l.clone(), r.clone()]);
        let ok = compare_stereo_imaging(&reference, &reference, None)?;
        assert!(stereo_collapse_warnings(&ok, "2.0").is_empty());

        let mono: Vec<f32> = l.iter().zip(&r).map(|(x, y)| 0.5 * (x + y)).collect();
        let collapsed = Audio::new(vec![mono.clone(), mono]);
        let bad = compare_stereo_imaging(&reference, &collapsed, None)?;
        let w = stereo_collapse_warnings(&bad, "2.0");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0]["code"], "stereo_imaging_collapse");
        Ok(())
    }

    #[test]
    fn transients_at_either_window_edge_count_as_much_as_in_the_middle() -> Result<()> {
        let n = 4 * 24000;
        let mut fractions = vec![];
        for offset in [0, 12000, 24000 - 960] {
            let mut l = sine(n, 440.);
            for x in &mut l {
                *x *= 0.2;
            }
            let r = l.clone();
            let hit = sine(960, 1000.);
            for block in l.as_chunks_mut::<24000>().0 {
                for (v, transient) in block[offset..].iter_mut().zip(&hit) {
                    *v += transient * (0.5 / 0.3);
                }
            }
            let mono: Vec<f32> = l.iter().zip(&r).map(|(x, y)| (x + y) * 0.5).collect();
            let cmp =
                compare_stereo_imaging(&Audio::new(vec![l, r]), &Audio::new(vec![mono; 2]), None)?;
            assert_eq!(cmp["overall"]["collapsed_windows"], 4);
            assert_eq!(stereo_collapse_warnings(&cmp, "2.0").len(), 1);
            fractions.push(cmp["overall"]["ref_side_fraction"].as_f64().unwrap());
        }
        assert!(fractions.iter().all(|f| (f - fractions[1]).abs() < 0.005));
        Ok(())
    }

    #[test]
    fn section_ild_can_collapse_without_a_global_or_side_warning() -> Result<()> {
        // Two isolated events in a ten-second section. Below 5% globally,
        // below 20% locally, with little Side energy even in the reference.
        let l = sine(50 * 48000, 440.);
        let mut r = l.clone();
        for i in [4, 14] {
            for v in &mut r[i * 24000..(i + 1) * 24000] {
                *v *= 10.0f32.sqrt();
            }
        }
        let structure = json!({"sections":[{"id":"intro","start":0,"end":480000}]});
        let cmp = compare_stereo_imaging(
            &Audio::new(vec![l.clone(), r]),
            &Audio::new(vec![l; 2]),
            Some(&structure),
        )?;
        let warnings = stereo_collapse_warnings(&cmp, "2.0");
        assert_eq!(
            warnings[0]["reasons"],
            json!(["section_side_or_ild_collapse"])
        );
        let section = &warnings[0]["affected_sections"][0];
        assert_eq!(section["id"], "intro");
        assert!(section["ref_side_fraction"].as_f64().unwrap() < 0.15);
        assert_eq!(section["ild_retention"], 0.0);
        Ok(())
    }

    #[test]
    fn channel_drift_warns_even_with_one_active_window() -> Result<()> {
        let mut a = Audio::new(vec![vec![0.; 48000]; 12]);
        a.mask = Some(0x2d63f);
        a.data[0][..24000].copy_from_slice(&sine(24000, 440.));
        let mut b = a.clone();
        b.data.swap(0, 2);
        let cmp = compare_714_imaging(&a, &b, None)?;
        assert_eq!(cmp["overall"]["active_windows"], 1);
        assert_eq!(cmp["max_channel_power_delta"], 1.0);
        assert_eq!(
            codec_imaging_warnings(&cmp, "cluster")[0]["reasons"],
            json!(["codec_channel_power_shift"])
        );
        assert!(codec_imaging_warnings(&compare_714_imaging(&a, &a, None)?, "cluster").is_empty());
        Ok(())
    }

    #[test]
    fn detects_section_hard_center_dominance() -> Result<()> {
        let n = 48000 * 6;
        let tone = sine(n, 440.0);
        let mut data = vec![vec![0f32; n]; 12];
        // First 3s: 80% power in hard center C; last 3s: clean L/R stereo.
        for i in 0..48000 * 3 {
            data[2][i] = tone[i];
            data[0][i] = 0.3 * tone[i];
            data[1][i] = 0.3 * tone[i];
        }
        for channel in &mut data[..2] {
            channel[48000 * 3..].copy_from_slice(&tone[48000 * 3..]);
        }
        let mut audio = Audio::new(data);
        audio.mask = Some(0x2d63f);
        let structure = json!({
            "sections": [
                {"id": "intro_1", "start": 0, "end": 48000 * 3},
                {"id": "chorus_1", "start": 48000 * 3, "end": n}
            ]
        });
        let report = center_dominance(&audio, Some(&structure))?;
        let w = center_dominance_warnings(&report, "triple-balance");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0]["code"], "hard_center_dominance");
        assert_eq!(w[0]["hot_sections"][0]["id"], "intro_1");
        Ok(())
    }

    #[test]
    fn detects_codec_imaging_collapse() -> Result<()> {
        let n = 48000 * 2;
        let a = sine(n, 440.0);
        let b = sine(n, 770.0);
        let mut ref_data = vec![vec![0f32; n]; 12];
        ref_data[0] = a.clone();
        ref_data[1] = b.clone();
        let mut ref_714 = Audio::new(ref_data);
        ref_714.mask = Some(0x2d63f);

        let mut dec_data = vec![vec![0f32; n]; 12];
        dec_data[2] = a
            .iter()
            .zip(&b)
            .map(|(x, y)| std::f32::consts::FRAC_1_SQRT_2 * (x + y))
            .collect();
        let mut dec_714 = Audio::new(dec_data);
        dec_714.mask = Some(0x2d63f);

        let cmp = compare_714_imaging(&ref_714, &dec_714, None)?;
        let w = codec_imaging_warnings(&cmp, "cluster");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0]["code"], "codec_imaging_collapse");
        Ok(())
    }
}
