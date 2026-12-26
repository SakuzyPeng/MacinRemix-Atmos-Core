mod sends;
use crate::{
    channels, save_split,
    spatial::{self, Partition},
};
use anyhow::{Context, Result, ensure};
use mr_analysis as an;
use mr_dsp::{decompose::Split, directional, directional_split, process::*};
use mr_io::{self as io, Audio};
use mr_spec::{frozen::Manifest, scene::*};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    f64::consts::FRAC_1_SQRT_2,
    ops::Range,
    path::Path,
};

pub struct Mix {
    pub objects: Audio,
    pub lfe: Vec<f32>,
    pub report: Value,
}

/// Unversioned nodes in old processing logs predate the DSP corrections.
/// Editable scenes always use the current algorithms and keep their hashes.
pub fn bind_dsp_versions(s: &mut Scene, report: &Value) -> Result<()> {
    if s.sample_rate != io::RATE {
        ensure!(
            report["delivery"] == crate::delivery::descriptor(s),
            "delivery conversion mismatch"
        );
    }
    s.replay_legacy_spatial_crossover = match report.get("spatial_crossover_version") {
        None => true,
        Some(v) if v == 2 => false,
        _ => anyhow::bail!("unsupported spatial crossover version"),
    };
    s.replay_legacy_lfe_crossover = match report.get("lfe_crossover_version") {
        None => true,
        Some(v) if v == 2 => false,
        _ => anyhow::bail!("unsupported LFE crossover version"),
    };
    for node in report["dsp"].as_array().context("missing DSP log")? {
        let bus = node["bus"].as_str().context("missing DSP bus")?;
        let i = node["index"].as_u64().context("missing DSP index")?;
        let fx = s
            .chains
            .get_mut(bus)
            .and_then(|chain| chain.get_mut(i as usize))
            .context("unknown recorded DSP node")?;
        let version = node.get("dsp_version");
        fx.replay_dsp_version = match version {
            None => (fx.extended() || fx.dsp_version() > 2).then_some(2),
            Some(v) if v == 3 => Some(3),
            Some(v) if v == 4 => Some(4),
            Some(v) if v == 5 => Some(5),
            _ => anyhow::bail!("unsupported DSP version"),
        };
        ensure!(
            version.is_none_or(|v| *v == fx.dsp_version()),
            "DSP version does not match effect"
        );
    }
    Ok(())
}

pub fn mono(a: &Audio) -> Vec<f32> {
    a.data[0]
        .iter()
        .zip(&a.data[1])
        .map(|(l, r)| (l + r) * 0.5)
        .collect()
}
fn mul(x: &mut [f32], a: &[f32]) {
    for (x, &k) in x.iter_mut().zip(a) {
        *x *= k
    }
}
/// Cache only explicitly requested session work. Audio and effective settings
/// determine the result, including samples used for sidechain detection.
fn process_node(
    rate: u32,
    a: &mut [Vec<f32>],
    fx: &Effect,
    pairs: &[usize],
    side: Option<&[Vec<f32>]>,
    cache: Option<&Path>,
) -> Result<()> {
    let Some(root) = cache.filter(|_| !fx.bypass) else {
        return channels::apply(rate, a, fx, side, pairs);
    };
    let key = if fx.extended() || fx.dsp_version() > 2 {
        io::identity(&(
            format!("dsp-v{}", fx.dsp_version()),
            pairs,
            fx,
            a.len(),
            a[0].len(),
            crate::audio_hash(a)?,
            side.map(<[_]>::len),
            side.map(crate::audio_hash).transpose()?,
            latency_samples(rate, fx),
        ))?
    } else {
        io::identity(&(
            "dsp-v1",
            fx,
            a.len(),
            a[0].len(),
            crate::audio_hash(a)?,
            side.map(crate::audio_hash).transpose()?,
        ))?
    };
    let key = io::identity(&(rate, key))?;
    let dir = root.join(format!(".mremix-dsp-{key}"));
    ensure!(!dir.is_symlink(), "invalid DSP cache");
    let load = || -> Result<Audio> {
        ensure!(!dir.is_symlink(), "invalid DSP cache");
        let receipt = io::json(&dir.join("cache.json"))?;
        ensure!(receipt["key"] == key, "invalid cached processor identity");
        let file = io::inside(&dir, "pcm.wav")?;
        io::verify(
            &file,
            receipt["files"]["pcm.wav"]
                .as_str()
                .context("no cached digest")?,
        )?;
        Audio::read(&file)
    };
    if dir.exists() {
        let _prof = io::profile::span("mix:dsp_cache_read");
        let mut saved = load()?;
        ensure!(
            saved.frames() == a[0].len() && saved.channels() == a.len() && saved.rate == rate,
            "invalid DSP cache dimensions"
        );
        a.swap_with_slice(&mut saved.data);
    } else {
        channels::apply(rate, a, fx, side, pairs)?;
        let _prof = io::profile::span("mix:dsp_cache_write");
        let publish = (|| -> Result<()> {
            let mut out = io::Outputs::default();
            let temp = out.stage(&dir)?;
            std::fs::create_dir(&temp)?;
            let p = temp.join("pcm.wav");
            let mut saved = Audio::at_rate(a.iter_mut().map(std::mem::take).collect(), rate);
            let written = saved.write(&p);
            a.swap_with_slice(&mut saved.data);
            written?;
            io::save(
                &temp.join("cache.json"),
                &json!({"key":key,"files":{"pcm.wav":io::hash(p)?}}),
            )?;
            out.commit()
        })();
        // Equal inputs on independent buses may converge on the same key.
        // Accept a winning publication only after verifying the entire entry.
        if let Err(err) = publish {
            if !dir.is_dir() {
                return Err(err);
            }
            let winner = load()?;
            ensure!(
                winner.rate == rate && winner.data == a,
                "conflicting DSP cache entry"
            );
        }
    }
    Ok(())
}
// Extend only after the original, hash-locked samples have been validated.
fn extend(a: &mut Audio, n: usize) -> Result<()> {
    for x in &mut a.data {
        x.try_reserve(n - x.len())?;
        x.resize(n, 0.);
    }
    Ok(())
}
fn source(s: &Scene, m: &Manifest, k: &str) -> Result<Audio> {
    let mut a = m.read(&s.manifest, Some(k))?;
    extend(&mut a, s.mix_frames())?;
    Ok(a)
}
type Taps<'a> = BTreeMap<&'a str, Vec<Vec<f32>>>;
fn chain(
    taps: &Taps<'_>,
    (s, m): (&Scene, &Manifest),
    mut front: Option<&mut Audio>,
    cache: Option<&Path>,
    bus: &str,
    a: &mut [Vec<f32>],
    log: &mut Vec<Value>,
) -> Result<()> {
    if let Some(list) = s.chains.get(bus) {
        for (i, fx) in list.iter().enumerate() {
            let raw;
            let side = if fx.bypass {
                None
            } else if let Some(k) = fx.post_source() {
                Some(taps.get(k).context("post_dsp ordering error")?.as_slice())
            } else if let Some(k) = &fx.sidechain {
                raw = source(s, m, k)?;
                Some(raw.data.as_slice())
            } else {
                None
            };
            let before: Vec<_> = a.iter().map(|x| an::channel(x)).collect();
            let delta = s
                .delta_audition
                .as_ref()
                .is_some_and(|(k, j)| k == bus && *j == i)
                .then(|| a.to_vec());
            let complement = (!fx.bypass
                && front.is_some()
                && fx.debleed.as_ref().is_some_and(|d| d.return_to_front))
            .then(|| a.to_vec());
            let pairs = channels::pairs(s, bus, a.len());
            process_node(s.sample_rate, a, fx, &pairs, side, cache)?;
            if let (Some(out), Some(input)) = (front.as_deref_mut(), complement) {
                for ((dst, dry), wet) in out.data.iter_mut().zip(input).zip(a.iter()) {
                    for ((z, x), y) in dst.iter_mut().zip(dry).zip(wet) {
                        *z += x - y;
                    }
                }
            }
            let after: Vec<_> = a.iter().map(|x| an::channel(x)).collect();
            let latency = latency_samples(s.sample_rate, fx);
            let mut entry = json!({"bus":bus,"index":i,"effect":fx,"latency_samples":latency,"before":before,"after":after});
            if fx.dsp_version() > 2 {
                entry["dsp_version"] = fx.dsp_version().into();
            }
            if latency > 0 {
                entry["effective_offset_samples"] = 0.into();
            }
            if let Some(mode) = fx
                .channel_mode
                .as_deref()
                .filter(|v| *v != "stereo" && !fx.bypass)
            {
                entry["channels"] = channels::selection(s, bus, mode, &pairs);
            }
            log.push(entry);
            if let Some(before) = delta {
                for (lane, src) in a.iter_mut().zip(before) {
                    for (v, dry) in lane.iter_mut().zip(src) {
                        *v = dry - *v;
                    }
                }
                break;
            }
        }
    }
    Ok(())
}
fn enabled(s: &Scene, k: &str, group: Option<&str>) -> bool {
    let matches = |x: &str| x == k || Some(x) == group;
    // A front solo needs the same stereo returns as a full mix. Mute the
    // object tracks only after the returns have reached their destination.
    !s.muted.iter().any(|x| matches(x))
        && s.solo.as_deref().is_none_or(|v| {
            s.aux.iter().any(|a| a.id == v)
                || matches!(v, "lfe" | "front")
                || matches(v)
                || v.split_once(':').is_some_and(|(parent, _)| parent == k)
        })
}
fn lfe_source_enabled(s: &Scene, stem: &str) -> bool {
    // A frozen stem outside the main mix can share a spatial group's name.
    // Solo and mute address that group, never the independent LFE source.
    if s.spatial.iter().any(|g| g.name == stem) {
        return matches!(s.solo.as_deref(), None | Some("lfe"));
    }
    enabled(s, stem, None)
}
fn route(
    a: Audio,
    top: &str,
    front: &mut Audio,
    hear_front: bool,
    objects: &mut Vec<Vec<f32>>,
) -> Result<()> {
    if top == "stereo_pair" {
        objects.extend(a.data);
        return Ok(());
    }
    let mut y = mono(&a);
    if top == "mono_energy_match" {
        let total = an::power(&a.data[0]) + an::power(&a.data[1]);
        let folded = an::power(&y);
        let k = if total < 1e-20 {
            1.
        } else {
            (total / folded).sqrt()
        };
        ensure!(
            k <= 2. && an::correlation(&a.data[0], &a.data[1]).is_none_or(|x| x > 0.7),
            "destructive mono fold; use stereo_pair"
        );
        for v in &mut y {
            *v *= k as f32
        }
        objects.push(y);
    } else {
        let mut side = vec![0.; y.len()];
        for (i, v) in y.iter_mut().enumerate() {
            side[i] = a.data[0][i] - *v;
            *v *= std::f32::consts::SQRT_2;
        }
        objects.push(y);
        if top == "mid_side_split" {
            let neg = side.iter().map(|v| -v).collect();
            objects.extend([side, neg]);
        } else if hear_front {
            for (i, v) in side.into_iter().enumerate() {
                front.data[0][i] += v;
                front.data[1][i] -= v;
            }
        }
    }
    Ok(())
}
fn send(
    y: &mut [f32],
    x: &[f32],
    t: &Send,
    duck: Option<&[f32]>,
    probe: Option<&mut sends::Probe<'_>>,
) -> Result<()> {
    let e = envelope(x.len(), t.db, &t.levels);
    let sample = |i: usize| x[i] * e[i] * duck.map_or(1., |d| d[i]);
    for (i, v) in y.iter_mut().enumerate() {
        *v += sample(i);
    }
    if let Some(p) = probe
        && sends::active(t)
    {
        p.record(&t.stem_id, None, sample)?;
    }
    Ok(())
}
// A bus mute hands the crossed band back to the main path. Gain trims keep
// the same crossover fraction. Fade each boundary independently at the ends.
fn silence_mask(rate: u32, x: &mut [f32], ranges: &[[usize; 2]]) {
    for &[a, b] in ranges {
        let fade = io::ms_frames(10., rate);
        for j in 0..fade {
            let k = (0.5 - 0.5 * (std::f64::consts::PI * j as f64 / fade as f64).cos()) as f32;
            if j < a {
                x[a - 1 - j] *= k
            }
            if b + j < x.len() {
                x[b + j] *= k
            }
        }
        x[a..b].fill(0.);
    }
}
fn presence(n: usize, initial: Option<f64>, levels: &[Point]) -> Vec<f32> {
    let states: Vec<_> = levels
        .iter()
        .map(|p| Point {
            db: p.db.map(|_| 0.),
            ..p.clone()
        })
        .collect();
    envelope(n, initial.map(|_| 0.), &states)
}
fn apply_lfe(
    taps: &Taps<'_>,
    s: &Scene,
    m: &Manifest,
    cache: Option<&Path>,
    mut y: Vec<f32>,
    crossed: Option<Vec<f32>>,
    log: &mut Vec<Value>,
) -> Result<Vec<f32>> {
    let l = &s.low_end;
    for layer in &l.synth {
        if lfe_source_enabled(s, &layer.source) {
            synth(
                s.sample_rate,
                layer,
                &mono(&source(s, m, &layer.source)?),
                &mut y,
            )?
        }
    }
    let gain_ctl = envelope(y.len(), Some(0.), &l.levels);
    let mut y = if let Some(crossed) = crossed {
        // Direct sends and synthesis share a single bus LR4 lowpass so sends
        // already split at or below l.lowpass keep flat complementary magnitude
        // and aligned phase without a redundant 8th-order cascade.
        let mut y = low(s.sample_rate, &y, l.lowpass)?;
        for (dst, src) in y.iter_mut().zip(crossed) {
            *dst += src;
        }
        mul(&mut y, &gain_ctl);
        chain(
            taps,
            (s, m),
            None,
            cache,
            "lfe",
            std::slice::from_mut(&mut y),
            log,
        )?;
        filter(
            s.sample_rate,
            &mut y,
            "highpass",
            l.highpass,
            FRAC_1_SQRT_2,
            0.,
        )?;
        let nonlinear = s.chains.get("lfe").is_some_and(|list| {
            list.iter()
                .any(|fx| !fx.bypass && (fx.kind == "saturation" || fx.harmonics.is_some()))
        });
        if nonlinear {
            low(s.sample_rate, &y, l.lowpass)?
        } else {
            y
        }
    } else {
        mul(&mut y, &gain_ctl);
        chain(
            taps,
            (s, m),
            None,
            cache,
            "lfe",
            std::slice::from_mut(&mut y),
            log,
        )?;
        filter(
            s.sample_rate,
            &mut y,
            "highpass",
            l.highpass,
            FRAC_1_SQRT_2,
            0.,
        )?;
        low(s.sample_rate, &y, l.lowpass)?
    };
    if let Some(f) = l.allpass_hz {
        filter(
            s.sample_rate,
            &mut y,
            "allpass",
            f,
            l.allpass_q.unwrap_or(FRAC_1_SQRT_2),
            0.,
        )?;
    }
    let mut z = vec![0.; y.len()];
    let k = gain(l.trim_db) * if l.invert { -1. } else { 1. };
    for (i, &v) in y.iter().enumerate() {
        let p = i as i64 + l.delay;
        if p >= 0 && (p as usize) < z.len() {
            z[p as usize] = v * k
        }
    }
    silence_mask(s.sample_rate, &mut z, &l.silent);
    ensure!(z.iter().all(|x| x.is_finite()), "non-finite LFE");
    Ok(z)
}
pub fn decompose(s: &Scene, m: &Manifest, cache: Option<&Path>) -> Result<Split> {
    Ok(partition(s, m, cache)?.split)
}

fn plain_key(manifest: &str, method: &str, keys: &[String]) -> Result<String> {
    io::identity(&("stft-v1", manifest, method, keys))
}

/// Reuse a same-volume export without duplicating PCM. The existing cache
/// verification and cleanup operate only on links in the work directory.
pub fn cache_export(
    out: &mut io::Outputs,
    work: &Path,
    export: &Path,
    manifest: &str,
    method: &str,
    keys: &[String],
    split: &Split,
) -> Result<()> {
    let key = io::identity(&(split.residual.rate, plain_key(manifest, method, keys)?))?;
    let dest = work.join(format!(".mremix-split-{key}"));
    ensure!(!dest.is_symlink(), "invalid cache link");
    if dest.exists() {
        return Ok(());
    }
    let _prof = io::profile::span("decompose:link_cache");
    let links = io::tempdir_in(work)?;
    let mut files = json!({});
    for k in keys.iter().map(String::as_str).chain(["residual"]) {
        let file = format!("{k}.wav");
        let link = links.path().join(&file);
        if let Err(e) = std::fs::hard_link(export.join(&file), &link) {
            // An export on a different volume or a filesystem without
            // hard links still works. The next mix computes its own cache.
            if matches!(
                e.kind(),
                std::io::ErrorKind::CrossesDevices
                    | std::io::ErrorKind::Unsupported
                    | std::io::ErrorKind::PermissionDenied
            ) {
                return Ok(());
            }
            return Err(e.into());
        }
        files[file] = io::hash(link)?.into();
    }
    io::save(
        &links.path().join("cache.json"),
        &json!({"key":key,"files":files,"error":split.error,"spatial":null}),
    )?;
    // Stage the cache with the actual export, so failed commands do not
    // publish a cache for an export that was rolled back.
    std::fs::rename(links.path(), out.stage(&dest)?)?;
    Ok(())
}

pub fn partition(s: &Scene, m: &Manifest, cache: Option<&Path>) -> Result<Partition> {
    let _prof = io::profile::span("mix:partition");
    let keys = s.keys();
    let Some(dir) = cache else {
        let _prof = io::profile::span("mix:partition:separate_uncached");
        return spatial::separate(s, m);
    };
    {
        let _prof = io::profile::span("mix:partition:verify_manifest");
        m.verify(&s.manifest)?;
    }
    let key = if s.spatial.is_empty() {
        plain_key(&s.manifest_sha256, &s.method, &keys)?
    } else {
        spatial::identity(s)?
    };
    let key = io::identity(&(m.sample_rate, key))?;
    let p = dir.join(format!(".mremix-split-{key}"));
    ensure!(!p.is_symlink(), "invalid cache link");
    if p.exists() {
        let _prof = io::profile::span("mix:partition:cache_hit_read");
        let v = io::json(&p.join("cache.json"))?;
        ensure!(v["key"] == key, "cache identity mismatch");
        let read = |name: &str| -> Result<Audio> {
            let path = io::inside(&p, name)?;
            io::verify(
                &path,
                v["files"][name].as_str().context("missing cache hash")?,
            )?;
            let a = Audio::read(&path)?;
            a.project_stereo()?;
            ensure!(
                a.rate == m.sample_rate && a.frames() == s.frames,
                "invalid cached clock"
            );
            Ok(a)
        };
        let stems = io::parallel::Plan::cpu(keys.len(), s.frames, s.frames.saturating_mul(8)).map(
            "mix:read_priors",
            keys.iter().collect(),
            |k| read(&format!("{k}.wav")),
        )?;
        let residual = read("residual.wav")?;
        let error = v["error"].as_f64().context("cached error")?;
        ensure!(error < 1e-6, "invalid cached reconstruction");
        let mono = if s.spatial.is_empty() {
            vec![]
        } else {
            let file = io::inside(&p, "spatial+objects.wav")?;
            io::verify(
                &file,
                v["files"]["spatial+objects.wav"]
                    .as_str()
                    .context("missing spatial digest")?,
            )?;
            let a = Audio::read(&file)?;
            ensure!(
                a.rate == m.sample_rate
                    && a.frames() == s.frames
                    && a.channels() == s.spatial.iter().map(|g| g.targets.len()).sum::<usize>(),
                "invalid cached spatial objects"
            );
            a.data
        };
        return Ok(Partition {
            split: Split {
                stems,
                residual,
                error,
            },
            mono,
            stats: v["spatial"].clone(),
        });
    }
    let mut result = {
        let _prof = io::profile::span("mix:partition:separate_compute");
        spatial::separate(s, m)?
    };
    let _prof_write = io::profile::span("mix:partition:cache_write");
    let split = &result.split;
    let mut out = io::Outputs::default();
    let temp = out.stage(&p)?;
    save_split(&temp, &keys, split)?;
    let mut files = json!({});
    for k in keys.iter().map(String::as_str).chain(["residual"]) {
        let file = format!("{k}.wav");
        let hash = io::hash(temp.join(&file))?;
        files[file] = hash.into()
    }
    if !result.mono.is_empty() {
        let file = temp.join("spatial+objects.wav");
        let a = Audio::at_rate(std::mem::take(&mut result.mono), m.sample_rate);
        a.write(&file)?;
        result.mono = a.data;
        files["spatial+objects.wav"] = io::hash(&file)?.into();
    }
    io::save(
        &temp.join("cache.json"),
        &json!({"key":key,"files":files,"error":split.error,"spatial":result.stats}),
    )?;
    out.commit()?;
    Ok(result)
}
// The bus highpass has already removed infrasonics. Look ahead 10 ms,
// preserve exact mute samples, then remeasure intersample peaks.
fn limit_sub(rate: u32, x: &mut [f32], db: f64) -> Result<Value> {
    let peak = |y: &[f32]| an::peaks::scan_ms([y], y.len(), rate);
    let max = |p: &[an::peaks::Peak]| p.iter().filter_map(|v| v.dbtp()).reduce(f64::max);
    let trace = peak(x)?;
    let before = max(&trace);
    let mut gr = 0f64;
    let mut extra = 0.;
    if before.is_some_and(|v| v > db) {
        let mut demand: Vec<_> = trace
            .iter()
            .map(|p| (p.dbtp().unwrap_or(db) - db).max(0.))
            .collect();
        for i in 0..demand.len() {
            for j in 1..=10 {
                if let Some(&future) = demand.get(i + j) {
                    demand[i] = demand[i]
                        .max(future * (0.5 + 0.5 * (std::f64::consts::PI * j as f64 / 10.).cos()));
                }
            }
        }
        // Reach the required gain by the first sample of each block, even
        // for an impulse at frame zero. Do not turn the onset into a global trim.
        let mut prev = demand[0];
        let mut start = 0;
        for (i, end) in io::ms_ends(x.len(), rate).into_iter().enumerate() {
            let block = &mut x[start..end];
            let width = io::frames_at(i + 1, 1000, rate) - start;
            start = end;
            let target = demand[i]
                .max(demand.get(i + 1).copied().unwrap_or(0.))
                .max(prev * (-1f64 / 180.).exp());
            for (j, v) in block.iter_mut().enumerate() {
                *v *= gain(-(prev + (target - prev) * (j + 1) as f64 / width as f64));
            }
            prev = target;
            gr = gr.max(target);
        }
        if let Some(p) = max(&peak(x)?)
            && p > db
        {
            extra = p - db + 0.0001;
            for v in x.iter_mut() {
                *v *= gain(-extra);
            }
        }
    }
    Ok(
        json!({"ceiling_dbtp":db,"input_dbtp":before,"output_dbtp":max(&peak(x)?),"max_reduction_db":gr+extra,"residual_trim_db":extra}),
    )
}
/// Positive attenuation of the bus lowpass at the send's crossover.
fn crossover_warning(rate: u32, source: &str, hz: f64, lowpass: f64) -> Value {
    let warp = |f: f64| (std::f64::consts::PI * f / rate as f64).tan();
    let db = 20. * (1. + (warp(hz) / warp(lowpass)).powi(4)).log10();
    if hz <= lowpass {
        return json!({"code":"lfe_crossover_near_lowpass","source":source,"crossover_hz":hz,
            "lowpass_hz":lowpass,"attenuation_db":db,"combined_attenuation_db":db + 20. * 2f64.log10()});
    }
    json!({"code":"lfe_crossover_above_lowpass","source":source,"crossover_hz":hz,"lowpass_hz":lowpass,"attenuation_db":db})
}
pub fn scene_crossover_warnings(s: &Scene) -> Vec<Value> {
    let l = &s.low_end;
    let mut warnings = crossover_warnings_for(s.sample_rate, l, s.replay_legacy_lfe_crossover);
    if l.mode != "off" {
        for g in &s.spatial {
            for (i, t) in g.targets.iter().enumerate() {
                if let mr_spec::spatial::BassRoute::Crossover { hz, .. } = t.bass
                    && hz > l.lowpass
                {
                    warnings.push(crossover_warning(s.sample_rate, &g.key(i), hz, l.lowpass));
                }
            }
        }
    }
    warnings
}
pub fn crossover_warnings(rate: u32, l: &LowEnd) -> Vec<Value> {
    crossover_warnings_for(rate, l, false)
}
fn crossover_warnings_for(rate: u32, l: &LowEnd, legacy: bool) -> Vec<Value> {
    let mut warnings = vec![];
    for send in &l.sends {
        if l.mode == "off"
            || !matches!(
                send.crossover_mode.as_deref(),
                Some("linear_phase" | "lr4_complementary")
            )
            || !sends::active(send)
        {
            continue;
        }
        let threshold = if legacy && send.crossover_mode.as_deref() == Some("lr4_complementary") {
            0.75 * l.lowpass
        } else {
            l.lowpass
        };
        if let Some(hz) = send.crossover.filter(|&v| v > threshold) {
            warnings.push(crossover_warning(rate, &send.stem_id, hz, l.lowpass));
        }
    }
    warnings
}
fn edge(i: usize, n: usize) -> f32 {
    (0.5 - 0.5 * (std::f64::consts::PI * i as f64 / (n - 1) as f64).cos()) as f32
}
pub fn mix(s: &Scene, m: &Manifest, cache: Option<&Path>) -> Result<Mix> {
    Ok(mix_inner(s, m, cache, None)?.0)
}
pub fn mix_with_lfe_diagnostics(
    s: &Scene,
    m: &Manifest,
    cache: Option<&Path>,
    interval: Range<usize>,
) -> Result<(Mix, Vec<Value>)> {
    ensure!(
        !interval.is_empty() && interval.end <= s.mix_frames(),
        "invalid LFE analysis interval"
    );
    mix_inner(s, m, cache, Some(interval))
}
fn mix_inner(
    s: &Scene,
    m: &Manifest,
    cache: Option<&Path>,
    interval: Option<Range<usize>>,
) -> Result<(Mix, Vec<Value>)> {
    let _prof = io::profile::span("mix");
    s.validate(m)?;
    io::verify(&s.manifest, &s.manifest_sha256)?;
    let Partition {
        split: Split {
            mut stems,
            mut residual,
            error,
        },
        mono: spatial_audio,
        stats: spatial_stats,
    } = partition(s, m, cache)?;
    let n = s.mix_frames();
    for a in stems.iter_mut().chain([&mut residual]) {
        extend(a, n)?;
    }
    let cache =
        cache.filter(|_| s.solo.is_none() && s.muted.is_empty() && s.delta_audition.is_none());
    let mut log = vec![];
    let mut directions = serde_json::Map::new();
    let mut splits = serde_json::Map::new();
    let mut objects = vec![];
    let mut lane = vec![0f32; n];
    let mut crossed = vec![0f32; n];
    let mut versioned_lfe_crossover = false;
    let l = &s.low_end;
    let mut route_error = 0f64;
    let mut crossover_warnings = scene_crossover_warnings(s);
    let mut warnings = if interval.is_some() {
        crossover_warnings.clone()
    } else {
        vec![]
    };
    // v2 compares the entire processing log. Only its historical crossover
    // warning belongs in that record, even during an independent QC replay.
    crossover_warnings.retain(|v| v["code"] == "lfe_crossover_above_lowpass");
    let hear_front = enabled(s, "front", None);
    let mut groups = BTreeSet::new();
    let active = l.mode != "off";
    // Validate all configured routes, but only live taps should keep
    // otherwise muted signals in the linked group detectors.
    let sources: BTreeSet<_> = s
        .chains
        .iter()
        .filter(|(bus, _)| active || *bus != "lfe")
        .flat_map(|(_, chain)| chain)
        .filter(|fx| !fx.bypass)
        .filter_map(Effect::post_source)
        .collect();
    let mut aux = crate::aux::Returns::new(s);
    let mut taps = Taps::new();
    let preserve = !sources.is_empty();
    if !hear_front {
        for x in &mut residual.data {
            x.fill(0.)
        }
    }
    let mut bus_presence = presence(n, Some(0.), &l.levels);
    silence_mask(s.sample_rate, &mut bus_presence, &l.silent);
    let mut probe = interval.and_then(|r| sends::Probe::new(s, r, &bus_presence));
    let duck = if let Some(k) = &l.duck_source {
        let mut d = detector(s.sample_rate, &source(s, m, k)?.data, 3., 100.);
        for v in &mut d {
            *v = gain(-l.duck_db * (*v as f64 * 8.).min(1.))
        }
        Some(d)
    } else {
        None
    };
    for (a, o) in stems.iter_mut().zip(&s.objects) {
        let k = &o.stem_id;
        let on = enabled(s, k, o.group.as_deref());
        if let Some(g) = &o.group {
            groups.insert(g.as_str());
        }
        if !on && !preserve {
            for x in &mut a.data {
                x.fill(0.)
            }
        }
        if active
            && on
            && let Some(t) = l.sends.iter().find(|t| t.stem_id == *k && t.pre)
        {
            send(&mut lane, &mono(a), t, None, probe.as_mut())?;
        }
    }
    // Process dependency edges in topological order. Cache references to
    // the tap audio before a group can modify its members in place.
    let mut logs = BTreeMap::new();
    {
        let _prof = io::profile::span("mix:dsp_chains");
        let order = s.dsp_order()?;
        // Only run pure object chains ahead. Group buses, post-DSP taps and
        // debleed returns to the shared front stay in topological order.
        let ready = s
            .objects
            .iter()
            .zip(&mut stems)
            .filter_map(|(o, stem)| {
                let chain = s.chains.get(&o.stem_id)?;
                (!chain.is_empty()
                    && chain.iter().all(|fx| {
                        fx.post_source().is_none()
                            && !fx.debleed.as_ref().is_some_and(|d| d.return_to_front)
                    }))
                .then_some((o.stem_id.as_str(), &mut stem.data))
            })
            .collect::<Vec<_>>();
        let plan = io::parallel::Plan::cpu(ready.len(), n, n.saturating_mul(48));
        if plan.jobs() > 1 {
            logs.extend(plan.map("mix:independent", ready, |(name, data)| {
                let _prof = io::profile::span(format!("mix:dsp:{name}"));
                let mut entries = Vec::new();
                chain(&taps, (s, m), None, cache, name, data, &mut entries)?;
                Ok((name, entries))
            })?);
        }
        for name in order {
            let _prof_bus = io::profile::span(if logs.contains_key(name) {
                format!("mix:fader:{name}")
            } else {
                format!("mix:dsp:{name}")
            });
            let mut entries = Vec::new();
            if let Some(i) = s.objects.iter().position(|o| o.stem_id == name) {
                let a = &mut stems[i].data;
                let o = &s.objects[i];
                let on = enabled(s, name, o.group.as_deref());
                if let Some(prepared) = logs.remove(name) {
                    entries = prepared;
                } else {
                    chain(
                        &taps,
                        (s, m),
                        (hear_front && on).then_some(&mut residual),
                        cache,
                        name,
                        a,
                        &mut entries,
                    )?;
                }
                if on {
                    aux.feed(name, true, a);
                }
                let env = envelope(n, Some(o.gain_db), &o.levels);
                for x in &mut *a {
                    mul(x, &env);
                }
                if on {
                    aux.feed(name, false, a);
                }
                if sources.contains(name) {
                    taps.insert(name, a.clone());
                }
            } else {
                let members: Vec<_> = s
                    .objects
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| (o.group.as_deref() == Some(name)).then_some(i))
                    .collect();
                let mut bus = vec![];
                for &i in &members {
                    bus.append(&mut stems[i].data);
                }
                chain(&taps, (s, m), None, cache, name, &mut bus, &mut entries)?;
                if sources.contains(name) {
                    taps.insert(name, bus.clone());
                }
                let mut lanes = bus.into_iter();
                for i in members {
                    stems[i].data = lanes.by_ref().take(2).collect();
                    // Groups have no additional fader. Both taps follow the linked group DSP.
                    if enabled(s, &s.objects[i].stem_id, Some(name)) {
                        aux.feed(name, true, &stems[i].data);
                        aux.feed(name, false, &stems[i].data);
                    }
                }
            }
            logs.insert(name, entries);
        }
    }
    // Scheduling must never reorder addition, track IDs or report entries.
    for name in s.objects.iter().map(|o| o.stem_id.as_str()).chain(groups) {
        log.extend(logs.remove(name).context("missing DSP stage")?);
    }
    let _prof_route = io::profile::span("mix:routing_and_crossover");
    for (mut a, o) in stems.into_iter().zip(&s.objects) {
        let k = &o.stem_id;
        if preserve && !enabled(s, k, o.group.as_deref()) {
            for ch in &mut a.data {
                ch.fill(0.);
            }
        }
        let source = m.find(k)?;
        let sub = matches!(
            source.label.to_lowercase().as_str(),
            "kick" | "bass" | "sub_synth"
        );
        let t = l.sends.iter().find(|t| t.stem_id == *k && active && !t.pre);
        let cross = t.and_then(|t| t.crossover);
        let ducked = if l.duck_source.as_ref() == Some(k) {
            None
        } else {
            duck.as_deref()
        };
        if let Some(t) = t
            && cross.is_none()
        {
            send(&mut lane, &mono(&a), t, ducked, probe.as_mut())?;
        }
        if let (Some(t), Some(hz)) = (t, cross)
            && let Some(mode @ ("linear_phase" | "lr4_complementary")) = t.crossover_mode.as_deref()
        {
            let linear = mode == "linear_phase";
            let single_pass = !s.replay_legacy_lfe_crossover && hz <= l.lowpass && sends::active(t);
            let (ll, mut hl) = mr_dsp::crossover::split(s.sample_rate, &a.data[0], hz, linear)?;
            let (rr, mut hr) = mr_dsp::crossover::split(s.sample_rate, &a.data[1], hz, linear)?;
            // An LR4 low-pass has the phase of a second-order allpass. Only
            // compensate the bus lowpass when the crossed signal still runs
            // through it (legacy replay or hz > l.lowpass).
            if !linear && !single_pass {
                for x in [&mut hl, &mut hr] {
                    filter(s.sample_rate, x, "allpass", l.lowpass, FRAC_1_SQRT_2, 0.)?;
                }
            }
            let e = envelope(n, t.db, &t.levels);
            let present = presence(n, t.db, &t.levels);
            let mid = |i: usize| (ll[i] + rr[i]) * 0.5;
            let sample = |i: usize| mid(i) * e[i] * ducked.map_or(1., |d| d[i]);
            if (!linear || single_pass)
                && sends::active(t)
                && let Some(p) = &mut probe
            {
                p.record(k, Some((mode, hz)), sample)?;
            }
            let dest = if single_pass {
                versioned_lfe_crossover = true;
                &mut crossed
            } else {
                &mut lane
            };
            for i in 0..n {
                let mid = mid(i);
                let share = present[i] * bus_presence[i];
                dest[i] += sample(i);
                for (ch, (bottom, high)) in [(ll[i], hl[i]), (rr[i], hr[i])].into_iter().enumerate()
                {
                    let x = a.data[ch][i];
                    a.data[ch][i] = x * (1. - share) + share * high;
                    if hear_front {
                        residual.data[ch][i] += (bottom - mid) * share;
                    }
                    if linear {
                        route_error =
                            route_error.max((x as f64 - bottom as f64 - high as f64).abs());
                    }
                }
            }
        } else if cross.is_some() || !sub {
            let hz = cross.unwrap_or(90.);
            let ll = low(s.sample_rate, &a.data[0], hz)?;
            let rr = low(s.sample_rate, &a.data[1], hz)?;
            let levels = if cross.is_some() {
                let v = t.unwrap();
                Some((envelope(n, v.db, &v.levels), presence(n, v.db, &v.levels)))
            } else {
                None
            };
            for i in 0..n {
                let mid = (ll[i] + rr[i]) * 0.5;
                let share = if let Some((e, r)) = &levels {
                    let b = e[i] * ducked.map_or(1., |d| d[i]);
                    lane[i] += mid * b;
                    r[i] * bus_presence[i]
                } else {
                    0.
                };
                for (ch, bottom) in [ll[i], rr[i]].into_iter().enumerate() {
                    let remove = if cross.is_some() {
                        bottom * share
                    } else {
                        bottom
                    };
                    let x = a.data[ch][i];
                    a.data[ch][i] -= remove;
                    route_error =
                        route_error.max((x as f64 - a.data[ch][i] as f64 - remove as f64).abs());
                    if hear_front {
                        residual.data[ch][i] += remove - mid * share
                    }
                }
            }
        }
        if o.topology == "direct_ambience" {
            let mut parts = mr_dsp::direct_ambience(&a.data)?;
            for (j, (suffix, tracks)) in ["direct", "ambience"]
                .into_iter()
                .zip([0..1, 1..3])
                .enumerate()
            {
                let id = format!("{k}:{suffix}");
                let mute = s.muted.contains(&id)
                    || s.solo.as_ref().is_some_and(|v| v.contains(':') && v != &id);
                let level = gain(o.spatial_gains.unwrap_or_default()[j]);
                if !mute {
                    aux.feed(&id, true, &parts[tracks.clone()]);
                }
                for track in &mut parts[tracks.clone()] {
                    if mute {
                        track.fill(0.);
                    } else {
                        for v in track {
                            *v *= level;
                        }
                    }
                }
                if !mute {
                    aux.feed(&id, false, &parts[tracks]);
                }
            }
            objects.extend(parts);
            continue;
        }
        if !o.components.is_empty() {
            let pans: Vec<_> = o.components.iter().map(|c| &c.source_pan).collect();
            let (tracks, stats) = directional_split::extract(&mut a, &pans)?;
            splits.insert(k.clone(), stats);
            // Apply component edits only after forming the stereo complement.
            // Its original position and level must not leak back into front.
            for (i, mut track) in tracks.into_iter().enumerate() {
                let id = o.component_id(i);
                let other = s.solo.as_ref().is_some_and(|v| v.contains(':') && v != &id);
                if !other && !s.muted.contains(&id) {
                    aux.feed(&id, true, std::slice::from_ref(&track));
                }
                if other || s.muted.contains(&id) {
                    track.fill(0.);
                } else if o.components[i].gain_db != 0. {
                    let g = gain(o.components[i].gain_db);
                    for v in &mut track {
                        *v *= g;
                    }
                }
                aux.feed(&id, false, std::slice::from_ref(&track));
                objects.push(track);
            }
        } else if let Some(pan) = &o.source_pan {
            let (main, stats) = directional::extract(&mut a, pan)?;
            objects.push(main);
            directions.insert(k.clone(), stats);
        } else {
            route(a, &o.topology, &mut residual, hear_front, &mut objects)?;
            continue;
        }
        if hear_front {
            for (front, remainder) in residual.data.iter_mut().zip(a.data) {
                for (v, x) in front.iter_mut().zip(remainder) {
                    *v += x;
                }
            }
        }
    }
    drop(_prof_route);
    ensure!(route_error < 1e-6, "crossover reconstruction error");
    {
        let _prof = io::profile::span("mix:dsp:front");
        chain(
            &taps,
            (s, m),
            None,
            cache,
            "front",
            &mut residual.data,
            &mut log,
        )?;
    }
    {
        let _prof = io::profile::span("mix:decorrelate");
        let mut first = 0;
        for o in &s.objects {
            let end = first + o.positions.len();
            if let Some(wet) = o.decorrelate {
                if o.widen_mono() {
                    let mut x = objects[first].clone();
                    for v in &mut x {
                        *v *= wet as f32 * 0.5;
                    }
                    for v in &mut objects[first] {
                        *v *= (1. - 0.5 * wet) as f32;
                    }
                    objects.splice(end..end, [x.clone(), x]);
                }
                let next = end + if o.widen_mono() { 2 } else { 0 };
                mr_dsp::process::decorrelate(
                    s.sample_rate,
                    &mut objects[next - 2..next],
                    if o.widen_mono() { 1. } else { wet },
                )?;
                first = next;
            } else {
                first = end;
            }
        }
    }
    let mut paths = spatial_audio.into_iter();
    let mut spatial_solo = false;
    let mut spatial_routes = json!({});
    let mut versioned_crossover = false;
    for group in &s.spatial {
        for (i, target) in group.targets.iter().enumerate() {
            let id = group.key(i);
            let mut audio = paths.next().context("missing spatial PCM")?;
            audio.resize(n, 0.);
            spatial_routes[&id] = json!(target.bass);
            let selected = s
                .solo
                .as_ref()
                .is_some_and(|v| v == &id || v == &group.name);
            spatial_solo |= selected;
            if s.muted.contains(&id)
                || s.muted.contains(&group.name)
                || (s.solo.is_some() && !selected && s.solo.as_deref() != Some("lfe"))
            {
                audio.fill(0.);
            } else {
                use mr_spec::spatial::BassRoute;
                let scale = gain(target.gain_db);
                // Original recipes applied gain before the crossover.
                let split_first = active
                    && !s.replay_legacy_spatial_crossover
                    && matches!(target.bass, BassRoute::Crossover { .. });
                if !split_first {
                    for sample in &mut audio {
                        *sample *= scale;
                    }
                }
                if active {
                    match target.bass {
                        BassRoute::Inherit | BassRoute::Full => {}
                        BassRoute::Send { send_db } => {
                            let k = gain(send_db);
                            if let Some(p) = &mut probe {
                                p.record(&id, None, |i| k * audio[i])?;
                            }
                            for (y, x) in lane.iter_mut().zip(&audio) {
                                *y += k * x;
                            }
                        }
                        BassRoute::Crossover { hz, send_db } => {
                            let k = gain(send_db);
                            let range = group.start..group.end;
                            versioned_crossover |= split_first;
                            let post_gain = if split_first { scale } else { 1. };
                            let (bottom, high) = mr_dsp::crossover::split(
                                s.sample_rate,
                                &audio[range.clone()],
                                hz,
                                true,
                            )?;
                            let fade = mr_dsp::spatial::selection_fade(
                                s.sample_rate,
                                group.start,
                                group.end,
                                s.frames,
                            );
                            for (j, i) in range.enumerate() {
                                // FIR support extends past the faded cut. Taper the low
                                // band again and derive its complement before gain.
                                let (lo, hi) = if split_first {
                                    let lo = bottom[j] * fade(j);
                                    (lo, audio[i] - lo)
                                } else {
                                    (bottom[j], high[j])
                                };
                                route_error = route_error
                                    .max((audio[i] as f64 - lo as f64 - hi as f64).abs());
                                lane[i] += lo * post_gain * k;
                                audio[i] += bus_presence[i] * (hi - audio[i]);
                                audio[i] *= post_gain;
                            }
                        }
                    }
                }
            }
            objects.push(audio);
        }
    }
    ensure!(route_error < 1e-6, "spatial crossover reconstruction error");
    residual.data.extend(objects);
    {
        let _prof = io::profile::span("mix:aux_render");
        aux.render(m, &mut residual.data)?;
    }
    {
        let _prof = io::profile::span("mix:dsp:master");
        chain(
            &taps,
            (s, m),
            None,
            cache,
            "master",
            &mut residual.data,
            &mut log,
        )?;
    }
    if active {
        let _prof = io::profile::span("mix:lfe_apply");
        for t in &l.sends {
            if !s.objects.iter().any(|o| o.stem_id == t.stem_id)
                && lfe_source_enabled(s, &t.stem_id)
            {
                let mut aux = spatial::standalone_send(s, m, &t.stem_id)?;
                extend(&mut aux, n)?;
                send(&mut lane, &mono(&aux), t, None, probe.as_mut())?;
            }
        }
        lane = apply_lfe(
            &taps,
            s,
            m,
            cache,
            lane,
            versioned_lfe_crossover.then_some(crossed),
            &mut log,
        )?;
    }
    if s.muted.iter().any(|v| v == "lfe")
        || (!spatial_solo && s.solo.as_deref().is_some_and(|k| k != "lfe"))
    {
        lane.fill(0.)
    }
    if matches!(s.solo.as_deref(), Some("lfe" | "front")) {
        let keep = if s.solo.as_deref() == Some("front") {
            2
        } else {
            0
        };
        for x in &mut residual.data[keep..] {
            x.fill(0.)
        }
    }
    for x in residual.data.iter_mut().chain([&mut lane]) {
        for (i, v) in x.iter_mut().take(s.fade_in_samples).enumerate() {
            *v *= edge(i, s.fade_in_samples)
        }
        for (i, v) in x.iter_mut().rev().take(s.fade_out_samples).enumerate() {
            *v *= edge(i, s.fade_out_samples)
        }
    }
    let limit = {
        let _prof = io::profile::span("mix:lfe_limit");
        l.ceiling_dbtp
            .filter(|_| active)
            .map(|db| limit_sub(s.sample_rate, &mut lane, db))
            .transpose()?
    };
    residual.valid()?;
    let mut summary = json!({"max_reconstruction_error":error,"crossover_error":route_error,"dsp":log,"lfe":an::channel(&lane),"lfe_no_active_send":active&&lane.iter().all(|&v|v==0.),"tracks":s.tracks()});
    if let Some(v) = limit {
        summary["lfe_limiter"] = v;
    }
    if let Some(hz) = l.allpass_hz {
        summary["lfe_allpass"] = json!({"hz":hz,"q":l.allpass_q.unwrap_or(FRAC_1_SQRT_2)});
    }
    if !crossover_warnings.is_empty() {
        summary["crossover_warnings"] = crossover_warnings.into();
    }
    if !s.spatial.is_empty() {
        summary["spatial"] = spatial_stats;
        summary["spatial_bass_routes"] = spatial_routes;
    }
    if versioned_crossover {
        summary["spatial_crossover_version"] = 2.into();
    }
    if versioned_lfe_crossover {
        summary["lfe_crossover_version"] = 2.into();
    }
    if !directions.is_empty() {
        summary["directional_mono"] = Value::Object(directions);
    }
    if !splits.is_empty() {
        summary["directional_split"] = Value::Object(splits);
    }
    if let Some(p) = probe {
        warnings.extend(p.warnings());
    }
    Ok((
        Mix {
            objects: residual,
            lfe: lane,
            report: summary,
        },
        warnings,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_distinguishes_identical_samples_with_different_pairs() -> Result<()> {
        let dir = io::tempdir_in(std::env::temp_dir())?;
        let fx: Effect = serde_json::from_value(json!({
            "kind":"eq","filter":"peak","frequency":1000.,"q":1.,"gain_db":6.,
            "threshold":-20.,"ratio":2.,"attack_ms":10.,"release_ms":50.,"amount":0.,
            "linked":true,"bypass":false,"channel_mode":"side"
        }))?;
        let mut source = vec![vec![0.; 2048]; 4];
        source[2][256] = 0.5;
        source[3][256] = -0.5;
        let run = |rate, pairs: &[usize]| -> Result<Vec<Vec<f32>>> {
            let mut a = source.clone();
            process_node(rate, &mut a, &fx, pairs, None, Some(dir.path()))?;
            Ok(a)
        };
        let stereo = run(48000, &[0, 2])?;
        let native = run(44100, &[0, 2])?;
        assert_ne!(stereo, native);
        assert_eq!(run(44100, &[0, 2])?, native);
        assert_ne!(stereo, source);
        assert_eq!(run(48000, &[0])?, source);
        assert_eq!(run(48000, &[0, 2])?, stereo);
        Ok(())
    }
}

#[test]
fn p1_first_lfe_peak_is_local() -> Result<()> {
    let mut x = vec![0.01; 96000];
    x[0] = 1.;
    let v = limit_sub(48000, &mut x, -6.)?;
    assert!(v["output_dbtp"].as_f64().unwrap() <= -6.);
    assert!(x.last().unwrap() > &0.0099);
    Ok(())
}
