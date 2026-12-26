use super::{Audio, db, dr, loudness_meter, meter, powers};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
fn quantiles(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(f64::total_cmp);
    let q = |p: usize| v[((v.len() - 1) * p + 50) / 100];
    json!({"min":q(0),"p05":q(5),"p50":q(50),"p95":q(95),"max":q(100)})
}
fn fractions(a: &Audio) -> Value {
    let (v, hz) = powers(a, 16384);
    let mut bands = [0.; 3];
    for (i, p) in v.iter().enumerate() {
        let f = i as f64 * hz;
        if (20.0..20000.).contains(&f) {
            bands[usize::from(f >= 250.) + usize::from(f >= 6000.)] += p;
        }
    }
    let total = bands.iter().sum::<f64>();
    json!((total > 0.).then(|| bands.map(|x| x / total)))
}
pub fn analyze(a: &Audio, start: usize, structure: Option<&Value>, work: &Path) -> Result<Value> {
    let (mut m, layout) = loudness_meter(a, false, ebur128::Mode::S)?;
    ensure!(
        layout != "unknown",
        "timeline requires known speaker layout"
    );
    let rate = a.rate as usize;
    let hop = (rate / 10).max(1);
    let windows: Vec<_> = (0..a.frames())
        .step_by(hop)
        .map(|i| {
            let end = (i + hop).min(a.frames());
            (end.saturating_sub(3 * rate), end)
        })
        .collect();
    // Include the exact left edge of the final, possibly fractional hop.
    let mut edges: Vec<_> = windows.iter().flat_map(|&(lo, hi)| [lo, hi]).collect();
    edges.sort_unstable();
    edges.dedup();
    let peaks = super::peaks::interval_peaks(a, &edges[1..])?;
    let mut energy = vec![];
    let mut rows = vec![];
    let mut first = 0;
    for (lo, end) in windows {
        mr_io::check()?;
        while edges[first] < lo {
            first += 1;
        }
        while edges[energy.len()] < end {
            let i = energy.len();
            let x: Vec<_> = a.data.iter().map(|v| &v[edges[i]..edges[i + 1]]).collect();
            m.add_frames_planar_f32(&x)?;
            energy.push(
                x.iter()
                    .flat_map(|v| v.iter())
                    .map(|&v| f64::from(v).powi(2))
                    .sum::<f64>(),
            );
        }
        let momentary = if end * 10 >= 4 * rate {
            m.loudness_momentary().ok().filter(|v| v.is_finite())
        } else {
            None
        };
        let short = if end >= 3 * rate {
            m.loudness_shortterm().ok().filter(|v| v.is_finite())
        } else {
            None
        };
        let peak = peaks[first..energy.len()]
            .iter()
            .filter_map(|p| p.dbtp())
            .reduce(f64::max);
        let rms =
            db((energy[first..].iter().sum::<f64>() / (a.channels() * (end - lo)) as f64).sqrt());
        rows.push(json!({"end_sample":start+end,"momentary_lufs":momentary,"short_term_lufs":short,"psr":peak.zip(short).map(|(p,l)|p-l),"crest_factor_db":peak.zip(rms).map(|(p,r)|p-r)}));
    }
    let mut summary = json!({});
    for name in [
        "momentary_lufs",
        "short_term_lufs",
        "psr",
        "crest_factor_db",
    ] {
        summary[name] = quantiles(rows.iter().filter_map(|v| v[name].as_f64()).collect());
    }
    let mut sections = vec![];
    if let Some(list) = structure.and_then(|v| v["sections"].as_array()) {
        for s in list {
            let lo = (s["start"].as_u64().unwrap_or_default() as usize).max(start);
            let end = (s["end"].as_u64().unwrap_or_default() as usize).min(start + a.frames());
            if lo >= end {
                continue;
            }
            let cut = a.section(lo - start, end - start)?;
            let stat = meter(&cut, false)?;
            let dr_value = if cut.frames() >= 3 * rate && stat["integrated_lufs"].is_number() {
                dr(&cut, work)?
            } else {
                Value::Null
            };
            sections.push(json!({"id":s["id"],"interval":[lo,end],"integrated_lufs":stat["integrated_lufs"],"true_peak_dbtp":stat["true_peak_dbtp"],"dr":dr_value,"band_fractions":fractions(&cut)}));
        }
    }
    Ok(
        json!({"layout":layout,"interval":[start,start+a.frames()],"hop_samples":hop,"statistics":summary,"windows":rows,"sections":sections,"band_edges_hz":[20,250,6000,20000],"unavailable":"null for silence or insufficient duration"}),
    )
}
#[test]
fn timeline_edges() -> Result<()> {
    let mut x = vec![0.; 192000];
    for (i, v) in x.iter_mut().enumerate() {
        *v = (i as f32 * 0.12).sin() * if i < 96000 { 0.1 } else { 0.2 };
    }
    let a = Audio::new(vec![x]);
    let v = analyze(&a, 500, None, Path::new("."))?;
    let rows = &v["windows"];
    assert!(rows[2]["momentary_lufs"].is_null());
    assert!(rows[28]["psr"].is_null());
    assert!(rows[29]["psr"].is_number());
    assert_eq!(rows[39]["end_sample"], 192500);
    let d =
        rows[39]["momentary_lufs"].as_f64().unwrap() - rows[10]["momentary_lufs"].as_f64().unwrap();
    assert!((d - 6.02).abs() < 0.1, "{d}");
    Ok(())
}

#[test]
fn partial_hop_excludes_early_transients() -> Result<()> {
    let mut x: Vec<_> = (0..146400)
        .map(|i| 0.01 * (i as f32 * 0.12).sin())
        .collect();
    x[1000] = 0.8;
    let a = Audio::new(vec![x]);
    let v = analyze(&a, 0, None, Path::new("."))?;
    let cut = analyze(&a.section(2400, 146400)?, 2400, None, Path::new("."))?;
    let last = &v["windows"][30];
    assert_eq!(last["end_sample"], 146400);
    for name in ["crest_factor_db", "psr"] {
        let value = last[name].as_f64().unwrap();
        assert!((value - cut["windows"][29][name].as_f64().unwrap()).abs() < 0.01);
        assert!(v["windows"][29][name].as_f64().unwrap() > value + 30.);
    }
    Ok(())
}

#[test]
fn true_peak_flush_and_hop_clock() -> Result<()> {
    for rate in [44100, 48000, 96000, 192000] {
        let n = rate * 3;
        let mut a = Audio::new(vec![vec![0.; n]]);
        a.rate = rate as u32;
        a.data[0][n - 2..].fill(0.95);
        let expected = meter(&a, false)?["true_peak_dbtp"].as_f64().unwrap();
        let v = analyze(&a, 0, None, Path::new("."))?;
        let last = &v["windows"][29];
        let observed = last["psr"].as_f64().unwrap() + last["short_term_lufs"].as_f64().unwrap();
        assert!(
            (observed - expected).abs() < 1e-5,
            "{rate}: {observed} != {expected}"
        );
        if rate < 192000 {
            assert!(observed > 0.);
        }
        a.data[0].resize(n + rate / 10, 0.);
        let v = analyze(&a, 0, None, Path::new("."))?;
        let at_boundary = &v["windows"][29];
        let peak =
            at_boundary["psr"].as_f64().unwrap() + at_boundary["short_term_lufs"].as_f64().unwrap();
        assert!((peak - expected).abs() < 1e-5);
    }
    Ok(())
}
