//! Channel dynamics for final QC. Keep the meter's aggregate separate from
//! individual measurements, including an actually measured zero dB DR.
use crate::{db, dr_analysis, power};
use anyhow::{Context, Result, ensure};
use mr_io::Audio;
use serde_json::{Value, json};
use std::path::Path;

fn rms_3s(x: &[f32], rate: u32) -> Value {
    // Complete, non-overlapping blocks. Exclude digital silence and S24 dither
    // before interpolation in dBFS so a silent intro cannot inflate the span.
    const FLOOR: f64 = -100.;
    let width = 3 * rate as usize;
    let mut levels: Vec<_> = x
        .chunks_exact(width)
        .filter_map(|b| db(power(b).sqrt()))
        .filter(|&v| v > FLOOR)
        .collect();
    levels.sort_by(f64::total_cmp);
    let percentile = |q: f64| {
        if levels.is_empty() {
            return None;
        }
        let i = q * (levels.len() - 1) as f64;
        let lo = levels[i.floor() as usize];
        Some(lo + (levels[i.ceil() as usize] - lo) * i.fract())
    };
    let (p10, p90) = (percentile(0.1), percentile(0.9));
    let span = p90
        .zip(p10)
        .filter(|_| levels.len() >= 2)
        .map(|(h, l)| h - l);
    json!({"blocks":x.len()/width,"active_blocks":levels.len(),"floor_dbfs":FLOOR,
           "p10_dbfs":p10,"p90_dbfs":p90,"span_db":span})
}

fn channel_dr(analysis: &Value, index: usize) -> Option<f64> {
    let outcome = &analysis["channels"]
        .as_array()?
        .iter()
        .find(|c| c["channelIndex"].as_u64() == Some(index as u64))?["outcome"];
    outcome["measurement"]["drDb"].as_f64()
}

/// Use the same invocation for the track DR and all channels of a render.
pub fn add_to_meter(a: &Audio, meter: &mut Value, work: &Path) -> Result<()> {
    let labels: &[&str] = match meter["layout"].as_str() {
        Some("mono") => &["Mono"],
        Some("stereo") => &["L", "R"],
        Some("5.1") if a.mask == Some(0x60f) => &["L", "R", "C", "LFE", "Ls", "Rs"],
        Some("7.1.4") => &crate::downmix::INPUT,
        _ => anyhow::bail!("unknown QC speaker layout"),
    };
    let mut analysis = dr_analysis(a, work)?;
    meter["dr"] = analysis["aggregates"]["track"].take();
    let channels = meter["channels"]
        .as_array_mut()
        .context("missing meter channels")?;
    ensure!(
        channels.len() == a.channels() && channels.len() == labels.len(),
        "meter channel mismatch"
    );
    for (i, (channel, x)) in channels.iter_mut().zip(&a.data).enumerate() {
        channel["label"] = labels[i].into();
        channel["dr_db"] = json!(channel_dr(&analysis, i));
        channel["rms_3s"] = rms_3s(x, a.rate);
    }
    Ok(())
}

/// Raw ADM tracks have no speaker aggregate. Move only non-silent lanes into
/// bounded batches, keeping the temporary WAV below the size of a 7.1.4 render
/// and supporting all 128 tracks even with a 64-channel mdrmeter limit.
pub fn add_to_tracks(mut a: Audio, meter: &mut Value, work: &Path) -> Result<()> {
    let channels = meter["channels"]
        .as_array_mut()
        .context("missing track meters")?;
    ensure!(channels.len() == a.channels(), "track count mismatch");
    let mut active = vec![];
    for (i, (channel, x)) in channels.iter_mut().zip(&a.data).enumerate() {
        channel["dr_db"] = Value::Null;
        channel["rms_3s"] = rms_3s(x, a.rate);
        if channel["digital_silence"] != true {
            active.push(i);
        }
    }
    for group in active.chunks(12) {
        let data = group
            .iter()
            .map(|&i| std::mem::take(&mut a.data[i]))
            .collect();
        let analysis = dr_analysis(&Audio::at_rate(data, a.rate), work)?;
        for (i, &original) in group.iter().enumerate() {
            channels[original]["dr_db"] = json!(channel_dr(&analysis, i));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_zero_is_distinct_from_missing_or_silent() {
        let a = json!({"channels":[
            {"channelIndex":3,"outcome":{"status":"measured","measurement":{"drDb":0.0}}},
            {"channelIndex":0,"outcome":{"status":"silent"}},
            {"channelIndex":2,"outcome":{"status":"measured","measurement":{"drDb":9.25}}}
        ]});
        assert_eq!(channel_dr(&a, 0), None);
        assert_eq!(channel_dr(&a, 1), None);
        assert_eq!(channel_dr(&a, 2), Some(9.25));
        assert_eq!(channel_dr(&a, 3), Some(0.));
    }

    #[test]
    fn adm_batches_retain_silent_and_noncontiguous_track_indices() -> Result<()> {
        let n = 3 * 44100;
        let mut a = Audio::at_rate(vec![vec![0.; n]; 25], 44100);
        for i in (0..25).step_by(2) {
            for (j, x) in a.data[i].iter_mut().enumerate() {
                if i != 24 || j < n / 10 {
                    *x = (std::f64::consts::TAU * 60. * j as f64 / 44100.).sin() as f32 * 0.1;
                }
            }
        }
        let mut meter = crate::meter(&a, true)?;
        add_to_tracks(a, &mut meter, &std::env::temp_dir())?;
        assert!(meter.get("dr").is_none());
        let ch = &meter["channels"];
        assert!(ch[0]["dr_db"].as_f64().unwrap() < 0.1);
        assert!(ch[23]["dr_db"].is_null());
        assert!(ch[24]["dr_db"].as_f64().unwrap() > 9.);
        Ok(())
    }

    #[test]
    fn rms_uses_active_full_blocks_on_the_input_clock() {
        for rate in [44100, 48000] {
            let n = 3 * rate as usize;
            let mut x = vec![0.; 5 * n - 1];
            x[n..2 * n].fill(1e-7);
            x[2 * n..3 * n].fill(0.01);
            x[3 * n..4 * n].fill(0.1);
            x[4 * n..].fill(1.);
            let v = rms_3s(&x, rate);
            assert_eq!(v["blocks"], 4);
            assert_eq!(v["active_blocks"], 2);
            for (key, expected) in [("p10_dbfs", -38.), ("p90_dbfs", -22.), ("span_db", 16.)] {
                assert!((v[key].as_f64().unwrap() - expected).abs() < 1e-5);
            }
            for end in [n - 1, 2 * n, 3 * n] {
                assert!(rms_3s(&x[..end], rate)["span_db"].is_null());
            }
        }
    }
}
