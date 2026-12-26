//! Delivery uses the same four render paths for probing and verification.
//! All reported peaks are measured after S24 readback.
mod events;
pub mod limiter;
mod paths;
pub mod timing;
use anyhow::{Context, Result, ensure};
use events::Events;
use mr_analysis::{self as an, peaks::BLOCK};
use mr_engine::{
    adm,
    mix::{Mix, mix},
};
use mr_io::{self as io, Audio, Outputs};
use mr_render::{Monitor, REQUIRED};
use mr_spec::{Request, frozen::Manifest, scene::Scene};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    f64::consts::PI,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Gain {
    pub db: f64,
    pub attack: usize,
    pub release: usize,
    pub blocks: Vec<(usize, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_release: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_clip_threshold: Option<f64>,
}
impl Gain {
    pub fn fixed(db: f64) -> Self {
        Self {
            db,
            attack: 0,
            release: 0,
            blocks: vec![],
            mode: None,
            fast_release: None,
            soft_clip_threshold: None,
        }
    }
    fn from_solution(s: &Scene, a: &limiter::Solution) -> Self {
        let t = &s.mastering;
        let (fast, slow) = t.releases();
        Self {
            db: a.db,
            attack: io::ms_frames(t.lookahead_ms, io::RATE),
            release: slow,
            fast_release: Some(fast),
            soft_clip_threshold: t.clip_threshold(),
            mode: t.limiter_mode.clone(),
            blocks: a.blocks(),
        }
    }
    pub fn max_gr(&self) -> f64 {
        self.blocks.iter().map(|x| x.1).fold(0., f64::max)
    }
    pub fn envelope(&self, s: &Scene) -> Result<Option<Vec<f32>>> {
        ensure!(
            self.db.is_finite() && self.db.abs() <= 300.,
            "implausible master gain"
        );
        let t = &s.mastering;
        ensure!(
            self.soft_clip_threshold == t.clip_threshold(),
            "clipper setting differs from scene"
        );
        if t.render_aware() {
            let (fast, slow) = t.releases();
            ensure!(
                self.mode == t.limiter_mode
                    && self.fast_release == Some(fast)
                    && self.release == slow
                    && self.attack == io::ms_frames(t.lookahead_ms, io::RATE),
                "limiter settings differ from scene"
            );
            return limiter::Dynamics {
                attack: self.attack,
                fast,
                slow,
                limit: t.max_reduction,
            }
            .envelope(s.delivery_frames(), &self.blocks);
        }
        ensure!(
            self.mode.is_none() && self.fast_release.is_none(),
            "unexpected limiter metadata"
        );
        if self.blocks.is_empty() {
            return Ok(None);
        }
        ensure!(
            s.mastering.limiter
                && self.attack > 0
                && self.attack <= 100 * BLOCK
                && self.release == 80 * BLOCK
                && self.max_gr() <= s.mastering.max_reduction,
            "invalid recorded envelope"
        );
        let mut y = vec![1f32; s.delivery_frames()];
        let mut end = 0;
        for &(t, db) in &self.blocks {
            ensure!(
                t >= end && t < s.delivery_frames() && t.is_multiple_of(BLOCK) && db >= 0.,
                "invalid envelope frame"
            );
            end = t + BLOCK;
            let k = 1. - 10f64.powf(-db / 20.);
            let lo = t.saturating_sub(self.attack);
            let hi = (end + self.release).min(y.len());
            for (i, v) in y[lo..hi].iter_mut().enumerate() {
                let i = i + lo;
                let w = if i < t {
                    0.5 + 0.5 * (PI * (t - i) as f64 / self.attack as f64).cos()
                } else if i < end {
                    1.
                } else {
                    let z = (i - end) as f64 / self.release as f64;
                    (-5. * z).exp() * (1. - z)
                };
                *v = v.min((1. - k * w) as f32)
            }
        }
        Ok(Some(y))
    }
}
pub fn peak(m: &Value) -> Option<f64> {
    m["true_peak_dbtp"].as_f64()
}
pub fn tracks(a: &Audio) -> Result<Value> {
    an::meter(a, true)
}
fn measure(a: &Audio, backend: &str) -> Result<Value> {
    ensure!(a.rate == io::RATE, "wrong rate from {backend}");
    if backend.ends_with("-binaural") {
        ensure!(a.channels() == 2, "not binaural")
    } else {
        ensure!(
            a.channels() == 12 && a.mask == Some(0x2d63f),
            "unexpected 7.1.4 mapping from {backend}"
        )
    }
    an::meter(a, false)
}
fn summary(master: &Value, paths: &Value) -> Value {
    let tp = paths
        .as_object()
        .unwrap()
        .values()
        .chain([master])
        .filter_map(peak)
        .reduce(f64::max);
    let loud = REQUIRED[..2]
        .iter()
        .filter_map(|k| paths[*k]["integrated_lufs"].as_f64())
        .reduce(f64::max);
    json!({"max_dbtp":tp,"loudest_speaker_lufs":loud,"tracks":master,"paths":paths})
}
// Each worker owns its entire trace. The coordinator keeps the dry input
// and calibration, and only replaces the current round's completed paths.
fn path_trace(
    enabled: bool,
    renderer: &str,
    audio: &Audio,
) -> Result<Option<Vec<an::peaks::Peak>>> {
    enabled
        .then(|| {
            let _prof = io::profile::span(format!("events:collect:{renderer}"));
            an::peaks::trace(audio)
        })
        .transpose()
}

fn measure_all(mon: &Monitor, p: &Path, work: &Path, events: &mut Option<Events>) -> Result<Value> {
    let _prof = io::profile::span("measure_all");
    let (master, frames) = {
        let _prof = io::profile::span("measure_all:adm_tracks");
        let a = Audio::read(p)?;
        if let Some(e) = events {
            let _prof = io::profile::span("events:collect:adm");
            e.collect("adm", &a)?;
        }
        (tracks(&a)?, a.frames())
    };
    let trace = events.is_some();
    let results = io::parallel::Plan::render(work, frames, false)?.map(
        "render:compile",
        REQUIRED.to_vec(),
        |renderer| {
            let _prof = io::profile::span(format!("measure_all:path:{renderer}"));
            let dir = io::tempdir_in(work)?;
            let file = dir.path().join("render.wav");
            mon.render(p, &file, renderer)?;
            let a = Audio::read(&file)?;
            let peaks = path_trace(trace, renderer, &a)?;
            let _prof_m = io::profile::span(format!("meter:{renderer}"));
            Ok((measure(&a, renderer)?, peaks))
        },
    )?;
    let mut paths = json!({});
    for (renderer, (metrics, peaks)) in REQUIRED.into_iter().zip(results) {
        paths[renderer] = metrics;
        if let (Some(e), Some(values)) = (events.as_mut(), peaks) {
            e.paths.insert(renderer.into(), values);
        }
    }
    Ok(summary(&master, &paths))
}
fn probe(
    s: &Scene,
    m: &Mix,
    mon: &Monitor,
    work: &Path,
    events: &mut Option<Events>,
) -> Result<(Value, f64, Gain)> {
    let dir = io::tempdir_in(work)?;
    let p = dir.path().join("probe.adm.wav");
    let abs = m
        .objects
        .data
        .iter()
        .flatten()
        .chain(&m.lfe)
        .map(|v| v.abs())
        .fold(0f32, f32::max);
    let pre = -20. * (abs as f64 * 1.05).max(1.).log10();
    adm::write(s, m, &p, pre, None)?;
    let mut read = measure_all(mon, &p, work, events)?;
    let peak = read["max_dbtp"].as_f64().map(|v| v - pre);
    let loud = read["loudest_speaker_lufs"].as_f64().map(|v| v - pre);
    let t = &s.mastering;
    let desired = loud.map_or(0., |v| t.target - v);
    let safe = peak.map_or(0., |v| t.ceiling - v);
    let base = safe.min(desired);
    read["probe_gain_db"] = pre.into();
    read["static_gain_db"] = base.into();
    read["loudness_gain_db"] = desired.into();
    let mut g = Gain::fixed(base);
    g.soft_clip_threshold = t.clip_threshold();
    if t.limiter && !t.render_aware() && desired > base && t.max_reduction > 0. {
        let db = desired.min(base + t.max_reduction);
        // Shape only source peaks with known timing. Render overshoots are handled by static gain.
        let mut peaks = vec![0f32; s.delivery_frames().div_ceil(BLOCK)];
        for lane in m.objects.data.iter().chain([&m.lfe]) {
            for (x, k) in lane.chunks(BLOCK).zip(&mut peaks) {
                *k = x.iter().map(|v| v.abs()).fold(*k, f32::max)
            }
        }
        for (j, max) in peaks.into_iter().enumerate() {
            if let Some(v) = an::db(max as f64) {
                let reduction = v + db - t.ceiling;
                if reduction > 0. {
                    g.blocks.push((j * BLOCK, reduction.min(t.max_reduction)))
                }
            }
        }
        if !g.blocks.is_empty() {
            g.db = db;
            g.attack = io::ms_frames(t.lookahead_ms, io::RATE);
            g.release = 80 * BLOCK
        }
    }
    Ok((read, base, g))
}
/// The one pre-gain stage shared by the probe, candidates, independent QC
/// reconstruction and both full and floating-point master replay.
pub fn prepare_master(s: &Scene, m: &mut Mix) -> Result<()> {
    prepare_with_events(s, m, None)
}
fn prepare_with_events(s: &Scene, m: &mut Mix, events: Option<&mut Events>) -> Result<()> {
    let _prof = io::profile::span("prepare_master");
    mr_engine::delivery::convert(s, m)?;
    let t = &s.mastering;
    if let (Some(amount), Some(threshold)) = (t.soft_clip_db, t.clip_threshold()) {
        let _prof = io::profile::span("prepare_master:soft_clip");
        let frames = m.lfe.len();
        let lanes = m
            .objects
            .data
            .iter_mut()
            .chain([&mut m.lfe])
            .enumerate()
            .collect::<Vec<_>>();
        let trace = events.map(std::sync::Mutex::new);
        io::parallel::Plan::cpu(lanes.len(), frames, frames.saturating_mul(8)).map(
            "master:clip_channels",
            lanes,
            |(i, lane)| {
                let dry =
                    mr_dsp::clip::soft_clip(lane, threshold, t.clip_knee_db.unwrap_or(1.), amount)?;
                // Only the sparse attribution map is shared. Drop the dry
                // buffer before taking the next lane, even on a long mix.
                if let Some(e) = &trace {
                    e.lock().unwrap().retain_input(i, &dry, lane);
                }
                Ok(())
            },
        )?;
        // The oversampling filters can ring across a muted boundary.
        // Restore exact zeros without applying the mixer's edge fades twice.
        for [lo, hi] in s.delivery_silence() {
            m.lfe
                .get_mut(lo..hi)
                .context("invalid LFE silent interval")?
                .fill(0.);
        }
    }
    Ok(())
}
pub fn build_path(p: &Path) -> PathBuf {
    p.with_extension("build.json")
}
pub fn compile(r: &Request, o: &mut Outputs, mut s: Scene, m: &Manifest) -> Result<Value> {
    ensure!(
        s.muted.is_empty() && s.solo.is_none(),
        "clear temporary solo/mute before mastering"
    );
    s.mastering.target = r.val("target", s.mastering.target)?;
    s.mastering.ceiling = r.val("ceiling", s.mastering.ceiling)?;
    s.validate(m)?;
    m.verify(&s.manifest)?;
    let mon = {
        let _prof = io::profile::span("compile:monitor_resolve");
        Monitor::resolve(r, &REQUIRED)?
    };
    if r.dry() {
        return Ok(
            json!({"dry_run":true,"frames":s.delivery_frames(),"render":mon.identity,"tracks":s.delivery_tracks(),"sample_rate":io::RATE}),
        );
    }
    let work = r.work()?;
    let mut audio = {
        let _prof = io::profile::span("compile:mix");
        mix(&s, m, r.has("work-dir").then_some(work.as_path()))?
    };
    let mut events = {
        let _prof = io::profile::span("compile:events_calibrate");
        Events::new(r, &s, &mon, &work)?
    };
    {
        let _prof = io::profile::span("compile:prepare_master");
        prepare_with_events(&s, &mut audio, events.as_mut())?;
    }
    let (mut probe, base, mut g) = {
        let _prof = io::profile::span("compile:probe");
        probe(&s, &audio, &mon, &work, &mut events)?
    };
    if let Some(e) = &events {
        let _prof = io::profile::span("compile:probe_hotspots");
        probe["peak_hotspots"] = e.report(&s, m, &audio, -probe["probe_gain_db"].as_f64().unwrap());
    }
    let aware = s.mastering.render_aware();
    let desired = probe["loudness_gain_db"].as_f64().unwrap();
    let mut solver = None;
    if aware {
        let mut a = limiter::Solution::new(
            s.delivery_frames(),
            desired,
            s.mastering.ceiling,
            s.mastering.max_reduction,
        )?;
        let e = events
            .as_ref()
            .context("time-resolved measurement required")?;
        // Preserve the events that caused a cut even if the first
        // candidate subsequently passes with no remaining overshoots.
        let offset = desired - probe["probe_gain_db"].as_f64().unwrap();
        probe["projected_peak_hotspots"] = e.report(&s, m, &audio, offset);
        let initial = a.correct(&e.paths, &e.calibration, offset);
        probe["initial_static_reduction_db"] = initial.into();
        probe["estimate_only"] = true.into();
        g = Gain::from_solution(&s, &a);
        solver = Some(a);
    }
    // Later candidate rounds may revise the gain. Stage the standalone
    // report now, in the same output transaction as the ADM and build.
    let analyze = r.cmd != "compile" && !(aware && r.cmd == "master gain");
    if analyze || r.has("probe-report") {
        let v = json!({"measurements":probe,"gain":g,"processing":audio.report,"resources":mon.identity});
        if analyze {
            if r.has("output") {
                io::save(&o.stage(r.out()?)?, &v)?
            }
            return Ok(v);
        }
        io::save(&o.stage(r.path("probe-report")?)?, &v)?;
    }
    let temp = io::tempdir_in(&work)?;
    let dest = if r.cmd == "compile" {
        o.stage(r.out()?)?
    } else {
        temp.path().join("candidate.adm.wav")
    };
    let mut attempts = vec![];
    let mut passed = false;
    let mut receipt = Value::Null;
    let rounds = if aware { limiter::ROUNDS } else { 3 };
    for i in 0..rounds {
        let _prof_round = io::profile::span(format!("compile:round[{i}]"));
        let env = g.envelope(&s)?;
        if let Some(a) = &mut solver {
            // Check the applied envelope before quantization. Never use a
            // saturated write as evidence about the remaining gain budget.
            let mut max = 0f64;
            for lane in audio.objects.data.iter().chain([&audio.lfe]) {
                for (i, x) in lane.iter().enumerate() {
                    max =
                        max.max(f64::from(x.abs()) * env.as_ref().map_or(1., |v| f64::from(v[i])));
                }
            }
            if let Some(db) = an::db(max) {
                let excess = db + g.db - s.mastering.ceiling;
                if excess > 0. {
                    a.db -= excess + 0.15;
                    g.db = a.db;
                }
            }
        }
        receipt = adm::write(&s, &audio, &dest, g.db, env.as_deref())?;
        let mut actual = measure_all(&mon, &dest, &work, &mut events)?;
        if let Some(e) = &events {
            actual["peak_hotspots"] = e.report(&s, m, &audio, 0.);
        }
        let excess = actual["max_dbtp"]
            .as_f64()
            .map_or(0., |p| p - s.mastering.peak_limit());
        attempts.push(json!({"gain_db":g.db,"max_gr_db":g.max_gr(),"measurement":actual}));
        if aware {
            let pass = &mut attempts[i];
            pass["static_reduction_db"] = (desired - g.db).into();
            pass["loudness_delta_lu"] = json!(
                pass["measurement"]["loudest_speaker_lufs"]
                    .as_f64()
                    .map(|v| v - s.mastering.target)
            );
            pass["remaining_excess_db"] = excess.max(0.).into();
        }
        if excess <= 0. {
            passed = true;
            break;
        }
        if i + 1 == rounds {
            break;
        }
        fs::remove_file(&dest)?;
        if let Some(a) = &mut solver {
            let e = events.as_ref().context("missing peak trace")?;
            a.correct(&e.paths, &e.calibration, 0.);
            g = Gain::from_solution(&s, a);
        } else {
            let adjusted = g.db - excess - 0.2;
            g = Gain::fixed(adjusted.min(base));
            g.soft_clip_threshold = s.mastering.clip_threshold();
        }
    }
    if r.cmd == "master gain" {
        let v = json!({"status":if passed{"candidate_passed"}else{"candidate_failed"},"measurements":probe,"attempts":attempts,"gain":g,"processing":audio.report,"resources":mon.identity});
        if r.has("output") {
            io::save(&o.stage(r.out()?)?, &v)?;
        }
        return Ok(v);
    }
    let path = r
        .get("report")
        .map(PathBuf::from)
        .unwrap_or_else(|| build_path(r.out().unwrap()));
    s.set_relative(&path)?;
    let v = json!({"kind":"build","schema_version":1,"engine":env!("CARGO_PKG_VERSION"),"status":if passed{"candidate_passed"}else{"candidate_failed"},"spec_sha256":s.hash()?,"scene":s,"mix":audio.report,"gain":g,"resources":mon.identity,"probe":probe,"attempts":attempts,"candidate":receipt});
    if !r.has("report") {
        io::save(&o.stage(&path)?, &v)?
    }
    Ok(v)
}
pub fn bound(
    build: &Value,
    path: &Path,
    manifest: Option<&str>,
) -> Result<(Scene, Manifest, Gain)> {
    ensure!(
        build["kind"] == "build"
            && build["schema_version"] == 1
            && build["engine"] == env!("CARGO_PKG_VERSION"),
        "build version"
    );
    let mut scene: Scene = serde_json::from_value(build["scene"].clone())?;
    let m = scene.resolve(path, manifest)?;
    ensure!(
        scene.hash()? == build["spec_sha256"],
        "build specification mismatch"
    );
    mr_engine::mix::bind_dsp_versions(&mut scene, &build["mix"])?;
    let g: Gain = serde_json::from_value(build["gain"].clone())?;
    g.envelope(&scene)?;
    Ok((scene, m, g))
}
pub fn write_exact(s: &Scene, m: &Manifest, g: &Gain, p: &Path) -> Result<(Value, Value)> {
    let mut a = mix(s, m, None)?;
    prepare_master(s, &mut a)?;
    let receipt = write_mix(s, &a, g, p)?;
    Ok((receipt, a.report))
}
fn write_mix(s: &Scene, a: &Mix, g: &Gain, p: &Path) -> Result<Value> {
    let env = g.envelope(s)?;
    adm::write(s, a, p, g.db, env.as_deref())
}
fn muted_copy(src: &Path, dst: &Path) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let c = adm::data(src)?;
    let stride = io::bwf::Reader::new(fs::File::open(src)?)?
        .info()
        .format
        .block_align()? as usize;
    let mut f = fs::File::open(src)?;
    let mut output = fs::File::create_new(dst)?;
    std::io::copy(&mut Read::by_ref(&mut f).take(c.offset), &mut output)?;
    let mut left = c.size as usize;
    let mut data = vec![0; stride * 8192];
    while left != 0 {
        let n = left.min(data.len());
        f.read_exact(&mut data[..n])?;
        for row in data[..n].chunks_exact_mut(stride) {
            row[9..12].fill(0)
        }
        output.write_all(&data[..n])?;
        left -= n;
    }
    f.seek(SeekFrom::Start(c.offset + c.size))?;
    std::io::copy(&mut f, &mut output)?;
    Ok(())
}

fn difference(a: &Audio, b: &Audio) -> Result<Value> {
    ensure!(
        a.channels() == b.channels() && a.frames() == b.frames() && a.mask == b.mask,
        "control alignment mismatch"
    );
    let mut levels = vec![];
    let mut phase = vec![];
    for (x, y) in a.data.iter().zip(&b.data) {
        let low = |x: &[f32]| -> Result<Vec<f32>> {
            let mut z = mr_dsp::process::low(a.rate, x, 90.)?;
            mr_dsp::process::filter(
                a.rate,
                &mut z,
                "highpass",
                30.,
                std::f64::consts::FRAC_1_SQRT_2,
                0.,
            )?;
            Ok(z)
        };
        let main = low(y)?;
        let both = low(x)?;
        levels.push(an::db((an::power(&both) / an::power(&main)).sqrt()));
        if a.channels() == 2 {
            let delta = both
                .iter()
                .zip(&main)
                .map(|(a, b)| a - b)
                .collect::<Vec<_>>();
            phase.push(an::phase(a.rate, &main, &delta));
        }
    }
    Ok(json!({"delta_30_90_db":levels,"dual_ear_phase":phase}))
}
fn lfe_dr_warning(renderer: &str, metrics: &Value) -> Option<Value> {
    let channel = &metrics["channels"][3];
    if metrics["layout"] != "7.1.4" || channel["rms_3s"]["active_blocks"].as_u64()? == 0 {
        return None;
    }
    let dr = channel["dr_db"].as_f64()?;
    let track = metrics["dr"]["drDb"].as_f64();
    let gap = track.map(|v| v - dr);
    (dr < 8. || gap.is_some_and(|v| v > 3.)).then(|| {
        json!({"code":"lfe_low_dr","renderer":renderer,"channel":3,"dr_db":dr,
            "track_dr_db":track,"gap_db":gap,"minimum_dr_db":8,"maximum_gap_db":3})
    })
}

pub fn qc(r: &Request) -> Result<Value> {
    let p = r.input()?;
    let bp = r
        .get("build-report")
        .map(PathBuf::from)
        .unwrap_or_else(|| build_path(p));
    let b = io::json(&bp)?;
    let (s, m, g) = {
        let _prof = io::profile::span("qc:verify_inputs");
        let (s, m, g) = bound(&b, &bp, r.get("manifest"))?;
        m.verify(&s.manifest)?;
        io::verify(
            p,
            b["candidate"]["adm_sha256"]
                .as_str()
                .context("candidate hash")?,
        )?;
        if r.has("spec") {
            let spec: Scene = io::load(r.path("spec")?)?;
            ensure!(
                spec.hash()? == s.hash()?,
                "explicit spec does not match build"
            )
        }
        (s, m, g)
    };
    let mon = {
        let _prof = io::profile::span("qc:monitor_resolve");
        Monitor::resolve(r, &REQUIRED)?
    };
    ensure!(
        b["resources"] == mon.identity,
        "renderer or HRTF identity changed"
    );
    if r.dry() {
        return Ok(json!({"dry_run":true,"resources":mon.identity,"paths":REQUIRED}));
    }
    let tmp = io::tempdir_in(r.work()?)?;
    let dir = tmp.path();
    {
        let _prof = io::profile::span("qc:mfadm_checks");
        for cmd in ["chunks", "info", "adm"] {
            io::exec(Command::new(io::tool("mfadm")).arg(cmd).arg(p))?;
        }
    }
    let mut violations = vec![];
    let mut warnings = vec![];
    let info = {
        let _prof = io::profile::span("qc:adm_inspect");
        adm::inspect(p, Some(&s))?
    };
    let mut events = {
        let _prof = io::profile::span("qc:events_calibrate");
        Events::new(r, &s, &mon, dir)?
    };
    let (replay, processing, diagnostic_mix) = {
        let _prof = io::profile::span("qc:replay_verify");
        let check = io::tempdir_in(dir)?;
        let (mut mix, lfe_warnings) =
            mr_engine::mix::mix_with_lfe_diagnostics(&s, &m, None, 0..s.mix_frames())?;
        warnings.extend(lfe_warnings);
        prepare_with_events(&s, &mut mix, events.as_mut())?;
        let replay = write_mix(&s, &mix, &g, &check.path().join("verify.wav"))?;
        (replay, mix.report.clone(), events.as_ref().map(|_| mix))
    };
    if replay != info || info != b["candidate"] || processing != b["mix"] {
        violations.push(json!({"code":"reproduction_or_processing_mismatch"}))
    }
    if b["status"] != "candidate_passed" {
        violations.push(json!({"code":"candidate_not_accepted"}))
    }
    let (master, lfe) = {
        let _prof = io::profile::span("qc:adm_read_and_tracks");
        let a = Audio::read(p)?;
        for (i, x) in a.data[..10].iter().enumerate() {
            if (i != 3 || s.low_end.mode == "off")
                && let Some(pos) = x.iter().position(|v| *v != 0.)
            {
                violations.push(json!({"code":"bed_leak","track":i+1,"sample":pos}))
            }
        }
        for [lo, hi] in s.delivery_silence() {
            if a.data[3][lo..hi].iter().any(|&x| x != 0.) {
                violations.push(json!({"code":"silent_range_leak","interval":[lo,hi]}))
            }
        }
        let lfe = {
            let _prof = io::profile::span("qc:lfe_spectrum");
            an::spectrum(&Audio::new(vec![a.data[3].clone()]), 131072)
        };
        if lfe["above_120_db"].as_f64().is_some_and(|x| x > -45.) {
            warnings.push(json!({"code":"lfe_out_of_band","threshold_db":-45,"actual_db":lfe["above_120_db"]}))
        }
        if processing["lfe_no_active_send"] == true {
            warnings.push(json!({"code":"lfe_no_active_send"}))
        }
        if let Some(e) = &mut events {
            let _prof = io::profile::span("events:collect:adm");
            e.collect("adm", &a)?;
        }
        let mut master = {
            let _prof = io::profile::span("qc:tracks_meter");
            tracks(&a)?
        };
        {
            let _prof = io::profile::span("qc:tracks_dynamics");
            an::dynamics::add_to_tracks(a, &mut master, dir)?;
        }
        for (i, channel) in master["channels"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            channel["label"] = if i < macin_atmos::BED_CHANNELS {
                macin_atmos::BED_LABELS[i].into()
            } else {
                info["objects"][i - macin_atmos::BED_CHANNELS].clone()
            };
        }
        (master, lfe)
    };
    let muted = dir.join("muted.wav");
    {
        let _prof = io::profile::span("qc:muted_copy");
        muted_copy(p, &muted)?;
    }
    let baseline = dir.join("baseline.wav");
    // The stereo imaging comparison and the separate room L/R reference
    // render must both use the same clock as the neutral ADM baseline.
    let (source, pre) = {
        let _prof = io::profile::span("qc:baseline_build");
        let source = if m.sample_rate == io::RATE {
            io::inside(io::parent(&s.manifest), &m.clean_source)?
        } else {
            let mut reference = m.read(&s.manifest, None)?;
            mr_engine::delivery::convert_audio(&mut reference)?;
            let path = dir.join("reference_lr.wav");
            reference.write(&path)?;
            path
        };
        let pre = {
            let mut ref_scene = Scene::new(&m, &s.manifest, "Neutral anchors")?;
            ref_scene.front = s.front;
            ref_scene.low_end.mode = "off".into();
            let mut a = mix(&ref_scene, &m, None)?;
            mr_engine::delivery::convert(&ref_scene, &mut a)?;
            let max = a
                .objects
                .data
                .iter()
                .flatten()
                .map(|v| v.abs())
                .fold(0f32, f32::max);
            let trim = -20. * (max as f64 * 1.0001).max(1.).log10();
            adm::write(&ref_scene, &a, &baseline, trim, None)?;
            trim
        };
        (source, pre)
    };
    let structure = mr_engine::delivery::structure(&m);
    let mut measurements = json!({});
    let mut folds = Value::Null;
    let mut references = json!({"baseline_pre_gain_db":pre});
    let mut deltas = json!({});
    let mut reference_714: Option<Audio> = None;
    let inputs = paths::Inputs {
        r,
        s: &s,
        mon: &mon,
        dir,
        p,
        muted: &muted,
        baseline: &baseline,
        source: &source,
        structure: &structure,
        pre,
        trace: events.is_some(),
    };
    let reports = io::parallel::Plan::render(dir, s.delivery_frames(), true)?.map(
        "render:qc",
        REQUIRED.to_vec(),
        |k| inputs.measure(k),
    )?;
    for (k, report) in REQUIRED.into_iter().zip(reports) {
        if let (Some(e), Some(values)) = (events.as_mut(), report.peaks) {
            e.paths.insert(k.into(), values);
        }
        warnings.extend(report.warnings);
        measurements[k] = report.metrics;
        references[k] = report.reference;
        deltas[k] = report.delta;
        if let Some(img) = report.imaging {
            deltas["imaging"] = img;
            folds = report.folds;
            reference_714 = report.reference_714;
        }
        if let Some(lr) = report.room_lr {
            references["room_lr"] = lr;
        }
    }
    let mut data = summary(&master, &measurements);
    data["downmix"] = folds;
    if let (Some(e), Some(a)) = (&events, diagnostic_mix) {
        let _prof = io::profile::span("qc:peak_hotspots_report");
        data["peak_hotspots"] = e.report(&s, &m, &a, 0.);
    }
    for (key, meter) in measurements
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, m)| (k.as_str(), m))
        .chain([("adm", &master)])
    {
        for (channel, v) in meter["channels"].as_array().unwrap().iter().enumerate() {
            if let Some(tp) = v["true_peak_dbtp"]
                .as_f64()
                .filter(|x| *x > s.mastering.peak_limit())
            {
                violations.push(json!({"code":"peak","path":key,"channel":channel,"actual_dbtp":tp,"limit_dbtp":s.mastering.peak_limit()}))
            }
        }
    }
    let mut codecs = json!({});
    if let Some(names) = r.get("verify-codecs") {
        for name in names.split(',') {
            let result = codec(name, p, dir, &mon, reference_714.as_ref(), Some(&structure))?;
            if peak(&result["meter"]).is_some_and(|x| x > -0.5) {
                violations.push(json!({"code":"codec_peak","path":name,"limit_dbtp":-0.5,"actual":peak(&result["meter"])}))
            }
            if result.get("imaging").is_some() {
                warnings.extend(an::imaging::codec_imaging_warnings(
                    &result["imaging"],
                    name,
                ));
            }
            codecs[name] = result;
        }
    }
    Ok(
        json!({"schema_version":1,"kind":"qc","status":if violations.is_empty(){"passed"}else{"failed"},"build_report_sha256":io::hash(&bp)?,"candidate":info,"spec_sha256":s.hash()?,"resources":mon.identity,"required_paths":REQUIRED,"completed_paths":REQUIRED,"references":references,"measurements":data,"violations":violations,"warnings":warnings,"deltas":deltas,"lfe_spectrum":lfe,"max_gr_db":g.max_gr(),"codecs":codecs}),
    )
}

// The adapter owns the encoder settings. Only the clustered ADM and the
// resulting container cross this boundary. Neither file is the master.
fn encode_ac4(encoder: &Path, input: &Path, stream: &Path) -> Result<()> {
    io::exec(Command::new(encoder).arg(input).arg(stream))
        .context("AC-4 encoding failed. Set MREMIX_AC4_ENCODER to a compatible adapter")?;
    let output = fs::symlink_metadata(stream).context("AC-4 adapter did not create an MP4")?;
    ensure!(
        output.is_file() && output.len() > 0,
        "AC-4 adapter must produce a nonempty regular file"
    );
    Ok(())
}

fn codec(
    k: &str,
    p: &Path,
    work: &Path,
    mon: &Monitor,
    reference_714: Option<&Audio>,
    structure: Option<&Value>,
) -> Result<Value> {
    let _prof = io::profile::span(format!("qc:codec:{k}"));
    let tmp = io::tempdir_in(work)?;
    let dir = tmp.path();
    let output = dir.join("result.wav");
    let mut record = if k == "apac" {
        let stream = dir.join("program.m4a");
        io::exec(mon.command(p, &stream, "triple-balance")?.args([
            "--apac-bitrate",
            "2048",
            "--apac-drc-none",
        ]))?;
        io::exec(
            Command::new(io::tool("mapac"))
                .arg("decode-sq")
                .arg(&stream)
                .arg("-o")
                .arg(&output),
        )?;
        json!({"scheme":"apac","drc":"none","requested_kbps":2048})
    } else {
        ensure!(matches!(k, "cluster" | "ac4"), "expected apac,cluster,ac4");
        let reduced = dir.join("cluster.wav");
        io::exec(
            Command::new(io::tool("cluster_master"))
                .args(["--budget", "15", "--ac4-steps"])
                .arg(p)
                .arg("--adm")
                .arg(&reduced),
        )?;
        let mut v = if k == "ac4" {
            let stream = dir.join("encoded.mp4");
            let decoded = dir.join("decoded.wav");
            encode_ac4(&io::tool("ac4_encoder"), &reduced, &stream)?;
            io::exec(
                Command::new(io::tool("macinac4"))
                    .arg("export-full-adm-bwf")
                    .arg(&stream)
                    .arg("-o")
                    .arg(&decoded),
            )?;
            mon.render(&decoded, &output, "triple-balance")?;
            json!({"scheme":"ac4"})
        } else {
            mon.render(&reduced, &output, "triple-balance")?;
            json!({"scheme":"cluster"})
        };
        v["object_budget"] = 15.into();
        v
    };
    let a = Audio::read(&output)?;
    record["meter"] = measure(&a, "triple-balance")?;
    an::dynamics::add_to_meter(&a, &mut record["meter"], dir)?;
    if let Some(ref_714) = reference_714
        && a.channels() == 12
        && a.mask == Some(0x2d63f)
    {
        record["imaging"] = an::imaging::compare_714_imaging(ref_714, &a, structure)?;
    }
    Ok(record)
}

// Derived diagnostic layouts deliberately stay outside REQUIRED and summary().
fn fold_reports(
    a: &Audio,
    reference: &Value,
    ceiling: f64,
    warnings: &mut Vec<Value>,
    work: &Path,
) -> Result<Value> {
    use an::downmix;
    let mut report = json!({"source":"triple-balance","matrix_version":downmix::VERSION,"input_order":downmix::INPUT});
    let mut bands = vec![];
    for layout in ["5.1", "2.0", "mono"] {
        let y = downmix::apply(a, layout)?;
        let mut v = an::meter(&y, false)?;
        an::dynamics::add_to_meter(&y, &mut v, work)?;
        v["coefficients"] = json!(downmix::matrix(layout)?);
        v["downmix_lufs_delta"] = json!(
            v["integrated_lufs"]
                .as_f64()
                .zip(reference["integrated_lufs"].as_f64())
                .map(|(b, a)| b - a)
        );
        if layout == "2.0" {
            let b = an::bands::stereo(&y)?;
            v["band_correlation"] = b.correlation();
            warnings.extend(b.warnings(layout));
            bands = b.cancellation();
        } else if layout == "mono" {
            let bad: Vec<_> = bands.iter().filter(|v| v["warning"] == true).collect();
            if !bad.is_empty() {
                warnings
                    .push(json!({"code":"mono_fold_cancellation","bands":bad,"threshold_db":3.}));
            }
            v["third_octave"] = json!(bands);
        }
        if peak(&v).is_some_and(|p| p > ceiling) {
            let events = an::peaks::peak_hotspots(&y, ceiling, 10)?;
            for p in events {
                let db = p.dbtp().context("missing downmix peak")?;
                warnings.push(json!({"code":"downmix_peak","layout":layout,"channel":p.channel,"sample":p.sample,"phase_4x":p.phase,"seconds":(p.sample as f64+p.phase as f64/4.)/f64::from(io::RATE),"actual_dbtp":db,"limit_dbtp":ceiling,"excess_db":db-ceiling}));
            }
        }
        report[layout] = v;
    }
    Ok(report)
}
#[test]
fn lfe_dr_is_advisory_and_uses_unrounded_levels() {
    let mut m = json!({"layout":"7.1.4","dr":{"drDb":11.0},
        "channels":[{},{},{},{"dr_db":8.0,"rms_3s":{"active_blocks":3}}]});
    assert!(lfe_dr_warning("ear", &m).is_none());
    m["dr"]["drDb"] = json!(11.001);
    assert_eq!(lfe_dr_warning("ear", &m).unwrap()["code"], "lfe_low_dr");
    m["dr"]["drDb"] = json!(8.);
    m["channels"][3]["dr_db"] = json!(7.99);
    assert!(lfe_dr_warning("ear", &m).is_some());
    m["channels"][3]["dr_db"] = json!(0.);
    assert!(lfe_dr_warning("ear", &m).is_some());
    m["channels"][3]["rms_3s"]["active_blocks"] = json!(0);
    assert!(lfe_dr_warning("ear", &m).is_none());
    m["channels"][3]["rms_3s"]["active_blocks"] = json!(2);
    m["channels"][3]["dr_db"] = Value::Null;
    assert!(lfe_dr_warning("ear", &m).is_none());
    assert!(
        lfe_dr_warning(
            "room-binaural",
            &json!({"layout":"stereo","channels":[{},{}]})
        )
        .is_none()
    );
}

#[test]
fn fold_overload_warns() -> Result<()> {
    let mut a = Audio::new(vec![vec![0.; 48000]; 12]);
    a.mask = Some(0x2d63f);
    a.data[0][2400] = 0.60;
    a.data[2][2400] = (10f32.powf(-0.3 / 20.) - 0.60) * std::f32::consts::SQRT_2;
    let mut warnings = vec![];
    let m = an::meter(&a, false)?;
    let folds = fold_reports(&a, &m, -1., &mut warnings, Path::new("."))?;
    assert_eq!(folds["5.1"]["channels"][3]["label"], "LFE");
    assert_eq!(folds["2.0"]["channels"][1]["label"], "R");
    assert_eq!(folds["mono"]["channels"][0]["label"], "Mono");
    assert!(peak(&m).unwrap() < -1. && peak(&folds["2.0"]).unwrap() > -1.);
    assert!(
        warnings
            .iter()
            .any(|v| v["layout"] == "2.0" && (v["excess_db"].as_f64().unwrap() - 0.7).abs() < 0.01)
    );
    Ok(())
}

#[cfg(all(test, unix))]
mod adapter_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn adapter(dir: &Path, script: &str) -> Result<PathBuf> {
        let path = dir.join("test encoder");
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(path)
    }

    #[test]
    fn encoder_receives_two_paths_and_preserves_input() -> Result<()> {
        let tmp = io::tempdir_in(std::env::temp_dir())?;
        let dir = tmp.path();
        let input = dir.join("cluster mix.wav");
        let output = dir.join("test stream.mp4");
        fs::write(&input, b"input")?;
        let executable = adapter(
            dir,
            r#"test "$#" = 2
test "$(cat "$1")" = input
printf stream > "$2""#,
        )?;
        encode_ac4(&executable, &input, &output)?;
        assert_eq!(fs::read(input)?, b"input");
        assert_eq!(fs::read(output)?, b"stream");
        Ok(())
    }

    #[test]
    fn failed_or_missing_encoder_output_aborts_qc() -> Result<()> {
        for script in ["exit 1", "exit 0", r#": > "$2""#, r#"ln -s "$1" "$2""#] {
            let tmp = io::tempdir_in(std::env::temp_dir())?;
            let dir = tmp.path();
            let input = dir.join("cluster.wav");
            fs::write(&input, b"input")?;
            let executable = adapter(dir, script)?;
            assert!(encode_ac4(&executable, &input, &dir.join("stream.mp4")).is_err());
        }
        Ok(())
    }
}
