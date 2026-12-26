use anyhow::{Context, Result, bail, ensure};
use mr_analysis as analysis;
use mr_dsp::declip;
use mr_io::{self as io, Audio, Outputs};
use mr_spec::Request;
use serde_json::{Value, json};
use std::{fs, path::Path};

pub fn read(p: &Path, r: &Request) -> Result<Audio> {
    if p.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav") || e.eq_ignore_ascii_case("bw64"))
    {
        return Audio::read(p);
    }
    let tmp = io::tempdir_in(r.work()?)?;
    let dest = tmp.path().join("source.wav");
    if r.cmd == "analyze"
        && (r.has("spatial-cues") || r.has("spatial-events"))
        && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a"))
    {
        // libsndfile cannot decode ALAC in M4A. Preserve channel count
        // and rate so invalid layouts still fail the normal stereo check.
        io::exec(
            std::process::Command::new(io::tool("ffmpeg"))
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-protocol_whitelist",
                    "file",
                    "-f",
                    "mov",
                    "-i",
                ])
                .arg(p.canonicalize()?)
                .args(["-map", "0:a:0", "-c:a", "pcm_f32le", "-rf64", "auto"])
                .arg(&dest),
        )?;
    } else {
        io::worker(tmp.path(), json!({"cmd":"decode","path":p,"dest":dest}))?;
    }
    Audio::read(&dest)
}

/// Match the model timeline and orbit generator. A half frame rounds up
/// before any optional snapping to the 512-frame motion grid.
pub(crate) fn project_frame(seconds: f64, rate: u32) -> Result<usize> {
    let frame = (seconds * f64::from(rate)).round();
    ensure!(seconds >= 0. && frame < usize::MAX as f64, "invalid time");
    Ok(frame as usize)
}

pub fn range(
    r: &Request,
    frames: usize,
    rate: u32,
    structure: Option<&Value>,
) -> Result<(usize, usize)> {
    let pair = if let Some(id) = r.get("section") {
        ensure!(
            !r.has("start") && !r.has("end"),
            "--section conflicts with --start/--end"
        );
        let sec = structure
            .and_then(|v| v["sections"].as_array())
            .and_then(|a| a.iter().find(|s| s["id"] == id))
            .context("section missing from timeline")?;
        (
            sec["start"].as_u64().context("start")? as usize,
            sec["end"].as_u64().context("end")? as usize,
        )
    } else {
        let start = project_frame(r.val("start", 0.)?, rate)?;
        let end = if r.has("end") {
            project_frame(r.val("end", 0.)?, rate)?
        } else {
            frames
        };
        (start, end)
    };
    ensure!(pair.0 < pair.1 && pair.1 <= frames, "empty or out of range");
    Ok(pair)
}
pub fn analyze_audio(r: &Request, a: &Audio, structure: Option<&Value>) -> Result<Value> {
    let (start, end) = range(r, a.frames(), a.rate, structure)?;
    let full = a;
    let cut;
    let a = if start == 0 && end == a.frames() {
        a
    } else {
        cut = a.section(start, end)?;
        &cut
    };
    let mut v = analysis::characterize(a)?;
    if r.has("spatial-cues") || r.has("spatial-events") {
        let _prof = io::profile::span("analyze:spatial");
        v["spatial_cues"] = mr_dsp::spatial::report(full, start, end, r.has("spatial-events"))?;
    }
    if r.has("timeline") {
        let _prof = io::profile::span("analyze:timeline");
        v["timeline"] = analysis::timeline::analyze(a, start, structure, &r.work()?)?;
    }
    if matches!(r.cmd.as_str(), "analyze" | "stems analyze")
        && io::project_rate(a.rate)
        && a.channels() == 2
        && matches!(a.mask, None | Some(0 | 3))
    {
        let _prof = io::profile::span("analyze:directional");
        v["directional_mono"] = mr_dsp::directional::estimate(a)?.summary();
        v["directional_split"] = mr_dsp::directional_split::estimate(a)?.summary();
    }
    v["dr"] = if r.has("timeline")
        && (a.frames() < 3 * a.rate as usize || v["integrated_lufs"].is_null())
    {
        Value::Null
    } else {
        analysis::dr(a, &r.work()?)?
    };
    v["interval"] = json!([start, end]);
    Ok(v)
}
fn scan(r: &Request, p: &Path, a: &Audio) -> Result<Value> {
    let mut m = analyze_audio(r, a, None)?;
    m["format"] = if p
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav") || e.eq_ignore_ascii_case("bw64"))
    {
        let info = io::bwf::Reader::new(fs::File::open(p)?)?.info();
        json!({"container":format!("{:?}",info.container),"encoding":format!("{:?}",info.format.sample_format),"bits":info.valid_bits})
    } else {
        io::worker(&r.work()?, json!({"cmd":"info","path":p}))?
    };
    let mut e = analysis::defects(a);
    let low = m["spectrum"]["below_20_db"].as_f64();
    e["infrasonic"] = json!({"confirmed":low.is_some_and(|v|v> -25.)&&a.frames()>=a.rate as usize,"power_db":low,"threshold_db":-25});
    if let Some(src) = r.get("balance-reference") {
        let b = read(Path::new(src), r)?;
        b.project_stereo()?;
        a.project_stereo()?;
        ensure!(
            a.rate == b.rate && a.frames() == b.frames(),
            "reference length or rate"
        );
        let mut gains = [0.; 2];
        for (i, g) in gains.iter_mut().enumerate() {
            let x = &a.data[i];
            let y = &b.data[i];
            ensure!(
                analysis::correlation(x, y).is_some_and(|c| c > 0.9999),
                "channel balance reference differs"
            );
            *g = analysis::db((analysis::power(y) / analysis::power(x)).sqrt())
                .context("invalid calibration")?;
        }
        e["balance"] = json!({"confirmed":true,"gain_db":gains,"reference_sha256":io::hash(src)?});
    }
    m["evidence"] = e;
    m["source_sha256"] = io::hash(p)?.into();
    m["schema_version"] = json!(1);
    if r.has("provenance") {
        let v = r.json_arg("provenance")?;
        ensure!(
            v["output_sha256"] == m["source_sha256"] && v["output_frames"] == a.frames(),
            "conversion mismatch"
        );
        m["provenance"] = v;
    }
    Ok(m)
}
fn prepare(r: &Request, p: &Path, mut a: Audio, out: &mut Outputs) -> Result<Value> {
    a.stereo()?;
    let spec = if r.has("spec") {
        r.json_arg("spec")?
    } else {
        json!({})
    };
    let allowed = [
        "schema_version",
        "resample",
        "declip_precondition",
        "declip_method",
        "remove_dc",
        "infrasonic_highpass_hz",
        "highpass_order",
        "channel_balance_db",
        "evidence_ids",
    ];
    ensure!(
        spec.as_object()
            .context("spec must be object")?
            .keys()
            .all(|k| allowed.contains(&k.as_str())),
        "unknown prepare field"
    );
    if r.has("spec") {
        ensure!(spec["schema_version"] == 1, "unsupported prepare spec");
        for k in ["resample", "declip_precondition", "remove_dc"] {
            ensure!(
                spec.get(k).is_none_or(Value::is_boolean),
                "expected boolean /{k}"
            );
        }
        ensure!(
            ![
                "resample",
                "remove-dc",
                "declip",
                "declip-method",
                "balance-db",
                "highpass",
                "highpass-order"
            ]
            .iter()
            .any(|k| r.has(k)),
            "choose a spec or explicit switches"
        );
    }
    let resample = r.has("resample") || spec["resample"] == true;
    if resample {
        ensure!(a.rate != io::RATE, "input is already 48000 Hz");
    } else {
        a.project_stereo()?;
    }
    let rep = if r.has("scan") {
        r.json_arg("scan")?
    } else {
        scan(r, p, &a)?
    };
    ensure!(
        rep["source_sha256"] == io::hash(p)?
            && rep["frames"] == a.frames()
            && rep.get("sample_rate").is_none_or(|v| v == a.rate),
        "source identity mismatch"
    );
    let evidence = &rep["evidence"];
    let permit = |name: &str| -> Result<()> {
        ensure!(
            evidence[name]["confirmed"] == true,
            "no confirmed {name} evidence"
        );
        if r.has("spec") {
            ensure!(
                spec["evidence_ids"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|i| i == name)),
                "missing evidence_ids for {name}"
            )
        }
        Ok(())
    };
    let mut applied = json!({});
    let method = match spec.get("declip_method") {
        Some(v) => {
            ensure!(
                spec["declip_precondition"] != false,
                "declip_method conflicts with disabled declipping"
            );
            Some(v.as_str().context("expected string /declip_method")?)
        }
        None => r.get("declip-method"),
    };
    if r.has("declip") || method.is_some() || spec["declip_precondition"] == true {
        let name = method.unwrap_or("hermite");
        let mode = match name {
            "hermite" => declip::Method::Hermite,
            "ar" => declip::Method::Ar,
            _ => bail!("choose declip method hermite or ar"),
        };
        permit("declip")?;
        let intervals = analysis::clipping::verified_intervals(&a, &evidence["declip"])?;
        let result = declip::repair(&mut a, &intervals, mode)?;
        applied["declip"] = json!(result.applied);
        applied["declip_method"] = name.into();
        applied["declip_skipped"] = json!(result.skipped);
        if mode == declip::Method::Ar {
            applied["declip_ar"] = json!({"order":declip::ORDER, "repaired":result.ar_count, "hermite_fallback":result.fallback});
        }
    }
    if r.has("remove-dc") || spec["remove_dc"] == true {
        permit("remove_dc")?;
        let mut dc = vec![];
        for (i, x) in a.data.iter_mut().enumerate() {
            let m = if evidence["remove_dc"]["channels"]
                .as_array()
                .context("channels")?
                .contains(&json!(i))
            {
                (x.iter().map(|&z| z as f64).sum::<f64>() / x.len() as f64) as f32
            } else {
                0.
            };
            for v in x {
                *v -= m
            }
            dc.push(m)
        }
        applied["remove_dc"] = json!(dc);
    }
    if resample {
        let tmp = io::tempdir_in(r.work()?)?;
        let native = tmp.path().join("native.wav");
        let resampled = tmp.path().join("resampled_48k.wav");
        a.write(&native)?;
        let info = io::worker(
            tmp.path(),
            json!({"cmd":"resample","path":native,"dest":resampled}),
        )?;
        a = Audio::read(&resampled)?;
        a.project_stereo()?;
        applied["resample"] = json!({
            "from_rate": info["sample_rate"],
            "to_rate": io::RATE,
            "input_frames": info["frames"],
            "output_frames": info["output_frames"],
            "resampler": info["resampler"],
            "version": info["version"],
            "compensated_delay_samples": info["compensated_delay_samples"],
        });
    }
    let highpass = r.has("highpass") || !spec["infrasonic_highpass_hz"].is_null();
    ensure!(
        highpass || (!r.has("highpass-order") && spec.get("highpass_order").is_none()),
        "highpass order needs a cutoff"
    );
    if highpass {
        permit("infrasonic")?;
        let hz = r.val(
            "highpass",
            spec["infrasonic_highpass_hz"].as_f64().unwrap_or(0.),
        )?;
        ensure!((1.0..=25.).contains(&hz), "highpass outside 1–25 Hz");
        let order = match spec.get("highpass_order") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(_) => bail!("invalid highpass_order"),
            None => r.get("highpass-order").unwrap_or("1").to_owned(),
        };
        if order == "1" {
            let alpha = (-std::f64::consts::TAU * hz / a.rate as f64).exp();
            for x in &mut a.data {
                let mut state = 0.;
                for s in x {
                    state += (1. - alpha) * (*s as f64 - state);
                    *s -= state as f32
                }
            }
        } else {
            ensure!(
                matches!(order.as_str(), "2" | "4" | "linear"),
                "choose highpass order 1, 2, 4 or linear"
            );
            let mut hp = super::edit::fx(&Request::default(), "eq", a.rate)?;
            hp.filter = "highpass".into();
            hp.frequency = hz;
            hp.slope_db = Some(if order == "2" { 12 } else { 24 });
            if order == "linear" {
                hp.phase_mode = Some("linear".into());
                hp.taps = Some(16385);
            }
            mr_dsp::process::process(a.rate, &mut a.data, &hp, None)?;
            applied["highpass_order"] = order.into();
        }
        applied["highpass_hz"] = hz.into();
    }
    if r.has("balance-db") || !spec["channel_balance_db"].is_null() {
        permit("balance")?;
        let g: [f64; 2] = if let Some(s) = r.get("balance-db") {
            serde_json::from_str(&format!("[{s}]"))?
        } else {
            serde_json::from_value(spec["channel_balance_db"].clone())?
        };
        for (i, db) in g.iter().enumerate() {
            ensure!(
                (evidence["balance"]["gain_db"][i]
                    .as_f64()
                    .context("missing reference")?
                    - db)
                    .abs()
                    < 0.01,
                "gain disagrees with reference"
            );
            for x in &mut a.data[i] {
                *x *= 10f32.powf(*db as f32 / 20.)
            }
        }
        applied["balance_db"] = json!(g);
    }
    if r.dry() {
        return Ok(json!({"would_apply":applied}));
    }
    let dest = out.stage(r.out()?)?;
    fs::create_dir(&dest)?;
    let file = dest.join("clean_source.wav");
    a.write(&file)?;
    let info = json!({"schema_version":1,"source_sha256":rep.pointer("/provenance/source_sha256").unwrap_or(&rep["source_sha256"]),"work_source_sha256":rep["source_sha256"],"before":rep,"after":analysis::characterize(&a)?,"applied":applied,"prepare_spec_sha256":io::identity(&spec)?,"clean_source":"clean_source.wav","clean_source_sha256":io::hash(&file)?,"frames":a.frames(),"sample_rate":a.rate,"offset":0});
    io::save(&dest.join("prepared.json"), &info)?;
    Ok(info)
}
fn compare(r: &Request, o: &mut Outputs) -> Result<Value> {
    let mut a = read(r.input()?, r)?;
    let mut b = read(r.inputs.get(1).context("second input required")?, r)?;
    ensure!(
        a.rate == b.rate
            && a.frames() == b.frames()
            && a.channels() == b.channels()
            && a.mask == b.mask,
        "unaligned comparison"
    );
    let matched = r.has("match-lufs");
    ensure!(
        matched || (!r.has("export-a") && !r.has("export-b")),
        "matched copies require --match-lufs"
    );
    let mut info = json!({});
    let delta = r.get("export-delta").map(Path::new);
    let dir = delta
        .or_else(|| r.get("output").map(Path::new))
        .map(io::parent)
        .unwrap_or(Path::new("."));
    let mut jobs = vec![];
    if matched {
        let level = |x: &Audio| {
            analysis::meter(x, false)?["integrated_lufs"]
                .as_f64()
                .context("both inputs need measurable loudness")
        };
        let target = level(&a)?.min(level(&b)?);
        info["a"] = analysis::match_loudness(&mut a, target)?;
        info["b"] = analysis::match_loudness(&mut b, target)?;
        for (key, f) in [("export-a", "A.matched.wav"), ("export-b", "B.matched.wav")] {
            let path = r
                .get(key)
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dir.join(f));
            info[key] = json!(path);
            jobs.push(path);
        }
    }
    if let Some(p) = delta {
        jobs.push(p.to_owned());
        info["export-delta"] = json!(p);
    }
    let mut names = std::collections::BTreeSet::new();
    for p in jobs.iter().map(|p| p.as_path()).chain(
        ["output", "report"]
            .into_iter()
            .filter_map(|k| r.get(k).map(Path::new)),
    ) {
        io::fresh(p)?;
        ensure!(
            names.insert(
                io::parent(p)
                    .canonicalize()?
                    .join(p.file_name().context("missing name")?)
            ),
            "conflicting comparison outputs"
        );
    }
    if r.dry() {
        return Ok(json!({"dry_run":true,"frames":a.frames(),"outputs":jobs}));
    }
    let mut report = analysis::delta(&a, &b)?;
    if matched {
        a.write(&o.stage(&jobs[0])?)?;
        b.write(&o.stage(&jobs[1])?)?;
    }
    if let Some(p) = delta {
        for (y, x) in b.data.iter_mut().flatten().zip(a.data.iter().flatten()) {
            *y -= *x;
        }
        b.write(&o.stage(p)?)?;
        info["difference"] = json!("B - A");
    }
    if !jobs.is_empty() {
        report["audition"] = info;
    }
    if r.has("output") {
        io::save(&o.stage(r.out()?)?, &report)?;
    }
    Ok(report)
}
// libsndfile writes an unlabelled output. Check the source WAVE mask before
// conversion, even if the user supplied a different filename extension.
fn resample_layout(path: &Path) -> Result<()> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if matches!(&header[..4], b"RIFF" | b"RF64" | b"BW64") && &header[8..] == b"WAVE" {
        // ChunkReader validates the container without restricting the input
        // to the bit depths supported by the native project PCM reader.
        let fmt = io::bwf::ChunkReader::new(file)?
            .metadata(*b"fmt ", 18 + u64::from(u16::MAX))?
            .context("missing WAVE format")?;
        let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
        let mask = if fmt[..2] == 0xfffe_u16.to_le_bytes() {
            ensure!(fmt.len() >= 40, "truncated WAVEFORMATEXTENSIBLE");
            Some(u32::from_le_bytes(fmt[20..24].try_into()?))
        } else {
            None
        };
        io::stereo_layout(channels.into(), mask)?;
    }
    Ok(())
}

pub fn command(r: &Request, o: &mut Outputs) -> Result<Value> {
    if r.cmd == "compare" {
        return compare(r, o);
    }
    let p = r.input()?;
    if r.cmd == "prepare" {
        return prepare(r, p, read(p, r)?, o);
    }
    if r.cmd == "structure" && r.has("from-json") {
        let mut report = external_structure(p, r.path("from-json")?)?;
        if r.dry() {
            report["dry_run"] = true.into();
        } else if r.has("output") {
            io::save(&o.stage(r.out()?)?, &report)?;
        }
        return Ok(report);
    }
    if r.cmd == "resample" {
        let target = r.val("rate", io::RATE)?;
        ensure!(io::project_rate(target), "choose --rate 44100 or 48000");
        resample_layout(p)?;
        let dest = if r.dry() {
            None
        } else {
            Some(o.stage(r.out()?)?)
        };
        let mut info = io::worker(
            &r.work()?,
            json!({"cmd":"resample","path":p,"dest":dest,"rate":target}),
        )?;
        let Some(dest) = dest else {
            return Ok(
                json!({"dry_run":true,"frames":info["frames"],"rate":info["sample_rate"],
                "sha256":io::hash(p)?,"output_rate":target}),
            );
        };
        let converted = Audio::read(&dest)?;
        converted.project_stereo()?;
        ensure!(converted.rate == target, "unexpected conversion rate");
        info["source_sha256"] = io::hash(p)?.into();
        info["output_sha256"] = io::hash(&dest)?.into();
        info["output_rate"] = target.into();
        if !r.has("report") {
            io::save(
                &o.stage(&r.out()?.with_extension("provenance.json"))?,
                &info,
            )?
        }
        return Ok(info);
    }
    if r.dry() {
        let a = read(p, r)?;
        if r.cmd == "structure" || r.has("spatial-cues") || r.has("spatial-events") {
            a.project_stereo()?
        };
        range(r, a.frames(), a.rate, None)?;
        let mut report =
            json!({"dry_run":true,"frames":a.frames(),"rate":a.rate,"sha256":io::hash(p)?});
        if r.cmd == "structure" {
            let inventory = crate::inference::preflight(r, &["demix", "structure"])?;
            report["inference"] = inventory["inference"].clone();
        }
        return Ok(report);
    }
    let v = match r.cmd.as_str() {
        "structure" => crate::inference::worker(r, json!({"cmd":"structure","path":p}))?,
        "scan" => scan(r, p, &read(p, r)?)?,
        "analyze" | "meter" => analyze_audio(r, &read(p, r)?, None)?,
        _ => bail!("unsupported source operation"),
    };
    if r.has("output") {
        io::save(&o.stage(r.out()?)?, &v)?
    }
    Ok(v)
}

/// External annotations use seconds. Only the resulting sample clock and
/// provenance enter the frozen manifest. No model or Python runtime is needed.
fn external_structure(source: &Path, annotations: &Path) -> Result<Value> {
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Deserialize)]
    struct Segment {
        label: String,
        start: f64,
        end: f64,
    }
    #[derive(Deserialize)]
    struct Timeline {
        source_sha256: Option<String>,
        bpm: Option<f64>,
        #[serde(default)]
        beats: Vec<f64>,
        #[serde(default)]
        downbeats: Vec<f64>,
        #[serde(default)]
        segments: Vec<Segment>,
    }

    let a = Audio::read(source)?;
    a.project_stereo()?;
    let frames = a.frames();
    let hash = io::hash(source)?;
    let data: Timeline = io::load(annotations)?;
    ensure!(
        data.source_sha256.is_none_or(|s| s == hash),
        "timeline belongs to another source"
    );
    ensure!(
        data.bpm.is_none_or(|b| b.is_finite() && b > 0.),
        "invalid BPM"
    );
    ensure!(
        !data.beats.is_empty() || !data.downbeats.is_empty() || !data.segments.is_empty(),
        "expected beats, downbeats or segments in seconds"
    );
    let sample = |seconds: f64| -> Result<usize> {
        let t = project_frame(seconds, a.rate)?;
        ensure!(t <= frames, "time outside source");
        Ok(t)
    };
    let grid = |times: Vec<f64>| -> Result<Vec<usize>> {
        let points = times.into_iter().map(sample).collect::<Result<Vec<_>>>()?;
        ensure!(
            points.windows(2).all(|v| v[0] < v[1]) && points.last().is_none_or(|&p| p < frames),
            "beats must be strictly increasing and inside source"
        );
        Ok(points)
    };
    let mut sections = vec![];
    let mut counts = BTreeMap::new();
    let mut previous = 0;
    for s in data.segments {
        let (start, end) = (sample(s.start)?, sample(s.end)?);
        let label = s.label.trim();
        ensure!(
            !label.is_empty() && start >= previous && start < end,
            "empty or overlapping segment"
        );
        let count = counts.entry(label.to_owned()).or_insert(0usize);
        *count += 1;
        sections.push(json!({"id":format!("{label}_{count}"),"start":start,"end":end}));
        previous = end;
    }
    Ok(
        json!({"sample_rate":a.rate,"frames":frames,"source_sha256":hash,
        "annotations_sha256":io::hash(annotations)?,"model":"external","bpm":data.bpm,
        "beats":grid(data.beats)?,"downbeats":grid(data.downbeats)?,"sections":sections}),
    )
}
