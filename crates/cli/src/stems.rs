use anyhow::{Context, Result, bail, ensure};
use mr_analysis as an;
use mr_io::{self as io, Audio, Outputs};
use mr_spec::{
    Request,
    frozen::{Manifest, Stem},
    id,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

fn input(p: &Path) -> Result<(PathBuf, Value)> {
    if p.is_dir() {
        return input(&p.join("prepared.json"));
    }
    if p.extension().is_some_and(|x| x == "json") {
        let v = io::json(p)?;
        let file = io::inside(
            io::parent(p),
            v["clean_source"].as_str().context("no clean_source")?,
        )?;
        io::verify(&file, v["clean_source_sha256"].as_str().context("no hash")?)?;
        Ok((file, v))
    } else {
        Ok((p.to_owned(), Value::Null))
    }
}
fn separate(r: &Request, o: &mut Outputs) -> Result<Value> {
    let (src, _) = input(if let Some(p) = r.get("prepared") {
        Path::new(p)
    } else {
        r.input()?
    })?;
    Audio::read(&src)?.project_stereo()?;
    let single = r.cmd == "separate";
    let names = if single {
        r.need("model")?
    } else {
        r.get("models").unwrap_or("vocals,instrumental,six_stem")
    };
    if r.dry() {
        let inventory = crate::inference::preflight(r, &names.split(',').collect::<Vec<_>>())?;
        ensure!(
            inventory["models"]
                .as_object()
                .context("missing model inventory")?
                .values()
                .all(|v| v["hash_verified"] == true
                    && v["approved"] == true
                    && v["engine"] == "pymss"
                    && v["task"] == "separate"),
            "unavailable model for requested branch"
        );
        return Ok(inventory);
    }
    let dest = o.stage(r.out()?)?;
    if !single {
        fs::create_dir(&dest)?
    }
    let mut results = vec![];
    let mut ids = vec![];
    let mut parents = BTreeMap::<String, PathBuf>::new();
    for name in names.split(',') {
        id(name)?;
        let _prof =
            io::profile::enabled().then(|| io::profile::span(format!("stems:model:{name}")));
        let (file, parent) = if !single {
            let branch = match name {
                "lead_back" | "dry_wet" if parents.contains_key("vocals_vocals") => {
                    Some("vocals_vocals")
                }
                "drums" if parents.contains_key("six_stem_drums") => Some("six_stem_drums"),
                _ => None,
            };
            if let Some(k) = branch {
                (&parents[k], Some(k))
            } else {
                (&src, r.get("parent"))
            }
        } else {
            (&src, r.get("parent"))
        };
        let d = if single {
            dest.clone()
        } else {
            dest.join(name)
        };
        let mut v = crate::inference::worker(
            r,
            json!({"cmd":"separate","model":name,"path":file,"dest":d}),
        )?;
        v["input_sha256"] = io::hash(file)?.into();
        v["parent_id"] = json!(parent);
        let parent_audio = Audio::read(file)?;
        let key = v["model"].as_str().context("model")?.to_string();
        let outputs = v["outputs"].as_array_mut().context("empty branch")?;
        let plan = io::parallel::Plan::cpu(
            outputs.len(),
            parent_audio.frames(),
            parent_audio.frames().saturating_mul(12),
        );
        let measured = plan.map("stems:measure", outputs.iter_mut().collect(), |item| {
            let path = item["path"].as_str().context("missing audio")?;
            let base = path.strip_suffix(".wav").context("output name")?;
            let k = format!("{key}_{base}");
            let p = io::inside(&d, path)?;
            let a = Audio::read(&p)?;
            a.project_stereo()?;
            item["metrics"] = an::frozen_metrics(&a)?;
            ensure!(
                a.rate == parent_audio.rate && a.frames() == parent_audio.frames(),
                "invalid branch clock"
            );
            item["metrics"]["parent_residual_abs_corr"] = json!(leakage(&a, &parent_audio));
            item["stem_id"] = json!(k);
            if !single {
                item["path"] = json!(format!("{name}/{}", item["path"].as_str().unwrap()));
            }
            Ok((k, p))
        })?;
        for (k, p) in measured {
            parents.insert(k.clone(), p);
            ids.push(k);
        }
        results.push(v)
    }
    ensure!(mr_spec::unique(ids.iter()), "duplicate result ID");
    let info = json!({"source_sha256":io::hash(src)?,"branches":results,"ids":ids});
    io::save(&dest.join("candidates.json"), &info)?;
    Ok(info)
}
fn read_candidates(p: &Path) -> Result<Vec<(String, PathBuf, Value)>> {
    let f = if p.is_dir() {
        p.join("candidates.json")
    } else {
        p.to_owned()
    };
    let v = io::json(&f)?;
    let mut items = vec![];
    for b in v["branches"].as_array().context("expected candidates")? {
        for t in b["outputs"].as_array().context("missing outputs")? {
            let path = io::inside(io::parent(&f), t["path"].as_str().context("path")?)?;
            io::verify(&path, t["sha256"].as_str().context("hash")?)?;
            let mut origin = b.clone();
            origin.as_object_mut().unwrap().remove("outputs");
            origin["label"] = t["label"].clone();
            origin["direct"] = t["direct"].clone();
            origin["parent_residual_abs_corr"] = t["metrics"]["parent_residual_abs_corr"].clone();
            items.push((
                t["stem_id"].as_str().context("stem_id")?.to_owned(),
                path,
                origin,
            ));
        }
    }
    Ok(items)
}
fn leakage(x: &Audio, mix: &Audio) -> f64 {
    let mut cross = 0.;
    let mut xx = 0.;
    let mut rr = 0.;
    for (a, b) in x.data.iter().flatten().zip(mix.data.iter().flatten()) {
        let s = *a as f64;
        let r = *b as f64 - s;
        cross += s * r;
        xx += s * s;
        rr += r * r;
    }
    if xx * rr <= 1e-20 {
        0.
    } else {
        (cross.abs() / (xx * rr).sqrt()).min(1.)
    }
}
fn score_mix(a: &Audio, b: &Audio) -> Result<Value> {
    a.project_stereo()?;
    b.project_stereo()?;
    ensure!(
        a.rate == b.rate && a.frames() == b.frames(),
        "known stems not aligned"
    );
    let mut mix = a.clone();
    for (x, y) in mix.data.iter_mut().flatten().zip(b.data.iter().flatten()) {
        *x += *y
    }
    let mut model = json!({"version":1,"feature":"residual_abs_corr","frames":a.frames()});
    let mut anchors = vec![];
    for ratio in [0., 0.25, 0.5, 0.75] {
        let mut current = a.clone();
        for (x, y) in current
            .data
            .iter_mut()
            .flatten()
            .zip(b.data.iter().flatten())
        {
            *x += ratio * *y
        }
        anchors.push(leakage(&current, &mix));
    }
    ensure!(
        anchors.windows(2).all(|v| v[1] - v[0] > 1e-4),
        "calibration needs independent non-silent stems"
    );
    model["anchors"] = json!(anchors);
    Ok(model)
}
fn freeze(r: &Request, o: &mut Outputs) -> Result<Value> {
    let (file, prepared) = input(r.input()?)?;
    let a = Audio::read(&file)?;
    a.project_stereo()?;
    ensure!(
        prepared.get("sample_rate").is_none_or(|r| r == a.rate)
            && prepared.get("frames").is_none_or(|n| n == a.frames()),
        "prepared source clock mismatch"
    );
    let source_hash = io::hash(&file)?;
    let mut entries = vec![];
    for item in r.inputs.iter().skip(1) {
        if let Some((k, s)) = item.to_str().and_then(|s| s.split_once('=')) {
            entries.push((
                id(k)?.to_string(),
                PathBuf::from(s),
                json!({"kind":"external"}),
            ));
        } else {
            entries.extend(read_candidates(item)?);
        }
    }
    let chosen: Vec<_> = r
        .get("select")
        .into_iter()
        .flat_map(|s| s.split(','))
        .collect();
    ensure!(
        mr_spec::unique(entries.iter().map(|e| &e.0))
            && chosen.iter().all(|&k| entries.iter().any(|e| e.0 == k)),
        "duplicate or missing selection"
    );
    let structure = if r.has("structure") {
        r.json_arg("structure")?
    } else {
        Value::Null
    };
    let calibration = if r.has("calibration") {
        r.json_arg("calibration")?
    } else {
        Value::Null
    };
    let mut m = Manifest {
        schema_version: 1,
        scope: "frozen".to_owned(),
        sample_rate: a.rate,
        frames: a.frames(),
        source_sha256: prepared["source_sha256"]
            .as_str()
            .unwrap_or(&source_hash)
            .to_owned(),
        clean_source_sha256: source_hash,
        clean_source: "clean_source.wav".into(),
        preparation: prepared,
        structure,
        stems: vec![],
        calibration,
    };
    m.validate_structure()?;
    let dest = if r.dry() {
        None
    } else {
        Some(o.stage(r.out()?)?)
    };
    if let Some(d) = &dest {
        fs::create_dir(d)?;
        fs::create_dir(d.join("stems"))?;
        fs::copy(&file, d.join(&m.clean_source))?;
    }
    // Measure independent files in parallel but resolve parents strictly
    // in manifest order. Staged output filenames are validated before copy.
    let plan = io::parallel::Plan::cpu(entries.len(), a.frames(), a.frames().saturating_mul(12));
    let measured = plan.map("stems:freeze", entries, |(k, p, origin)| {
        id(&k)?;
        let _prof = io::profile::span("stems:freeze_track");
        let audio = Audio::read(&p)?;
        audio.project_stereo()?;
        ensure!(
            audio.rate == a.rate,
            "stem {k} has {} Hz, explicitly resample --rate {} before freezing",
            audio.rate,
            a.rate
        );
        ensure!(audio.frames() == a.frames(), "unaligned {k}");
        let path = format!("stems/{k}.wav");
        let sha = io::hash(&p)?;
        let mut metrics = an::frozen_metrics(&audio)?;
        let leak = leakage(&audio, &a);
        metrics["residual_abs_corr"] = json!(leak);
        Ok((k, p, origin, path, sha, metrics, leak))
    })?;
    let mut known = BTreeMap::new();
    known.insert(m.clean_source_sha256.clone(), None);
    for (k, p, origin, path, sha, metrics, leak) in measured {
        let mut parent = None;
        if let Some(s) = origin["input_sha256"].as_str() {
            parent = known
                .get(s)
                .context("candidate does not belong to source, supply parent branch first")?
                .clone();
            if let Some(explicit) = origin["parent_id"].as_str() {
                ensure!(parent.as_deref() == Some(explicit), "parent mismatch")
            }
        }
        known.insert(sha.clone(), Some(k.clone()));
        if let Some(d) = &dest {
            fs::copy(&p, d.join(&path))?;
        }
        let label = origin["label"].as_str().unwrap_or(&k).to_owned();
        let exclusive = origin["label"].as_str().map(|s| {
            format!(
                "{}:{}",
                parent.as_deref().unwrap_or("root"),
                s.to_lowercase()
            )
        });
        let q = if m.calibration.is_null() {
            None
        } else {
            let xs: [f64; 4] = serde_json::from_value(m.calibration["anchors"].clone())?;
            ensure!(
                m.calibration["version"] == 1
                    && m.calibration["feature"] == "residual_abs_corr"
                    && xs.windows(2).all(|t| t[1] > t[0]),
                "invalid calibration"
            );
            Some((1. - (leak - xs[0]) / (xs[3] - xs[0])).clamp(0., 1.))
        };
        let manual =
            chosen.contains(&k.as_str()) || (chosen.is_empty() && origin["kind"] == "external");
        let eligible = manual
            || (chosen.is_empty()
                && q.is_some_and(|q| q >= 0.35)
                && metrics["integrated_lufs"]
                    .as_f64()
                    .is_some_and(|v| v >= -52.)
                && origin["direct"] == true);
        let reason = if manual {
            "explicit"
        } else if eligible {
            "calibrated"
        } else {
            "unselected"
        };
        m.stems.push(Stem {
            stem_id: k,
            path,
            sha256: sha,
            label,
            parent_id: parent,
            exclusive,
            origin,
            metrics,
            q,
            eligible,
            eligibility_reason: reason.into(),
        });
    }
    if let Some(d) = dest {
        let file = d.join("stems_manifest.json");
        io::save(&file, &m)?;
        Manifest::from_path(&file)?.verify(&file)?;
    }
    Ok(serde_json::to_value(m)?)
}
pub fn command(r: &Request, o: &mut Outputs) -> Result<Value> {
    let value = match r.cmd.as_str() {
        "separate" | "triage" => return separate(r, o),
        "stems freeze" => return freeze(r, o),
        "stems combine" | "stems calibrate" => {
            let mut a = Audio::read(r.input()?)?;
            a.project_stereo()?;
            let second = Audio::read(r.inputs.get(1).context("second stem required")?)?;
            second.project_stereo()?;
            ensure!(
                a.rate == second.rate && a.frames() == second.frames(),
                "unaligned stems"
            );
            if r.cmd == "stems calibrate" {
                score_mix(&a, &second)?
            } else {
                let weight = r.val("weight", 0.5f32)?;
                ensure!((0.0..=1.).contains(&weight), "bad weight");
                let method = r.get("method").unwrap_or("blend");
                for (x, &y) in a
                    .data
                    .iter_mut()
                    .flatten()
                    .zip(second.data.iter().flatten())
                {
                    *x = match method {
                        "subtract" => *x - y,
                        "blend" => *x * (1. - weight) + y * weight,
                        "add" => *x + y,
                        _ => bail!("expected blend, subtract or add"),
                    }
                }
                if !r.dry() {
                    a.write(&o.stage(r.out()?)?)?
                }
                return an::characterize(&a);
            }
        }
        _ => {
            let p = r.input()?;
            let path = if p.is_dir() {
                p.join("stems_manifest.json")
            } else {
                p.to_owned()
            };
            if path.is_file()
                && path.extension().is_some_and(|e| e == "json")
                && io::json(&path)?["stems"].is_array()
            {
                let v = io::json(&path)?;
                let mut rows = vec![];
                for t in v["stems"].as_array().unwrap() {
                    if r.get("stem").is_some_and(|s| s != t["stem_id"]) {
                        continue;
                    }
                    let mut item = t.clone();
                    if r.cmd == "stems analyze" {
                        let file =
                            io::inside(io::parent(&path), t["path"].as_str().context("path")?)?;
                        io::verify(&file, t["sha256"].as_str().context("hash")?)?;
                        item["metrics"] = super::source::analyze_audio(
                            r,
                            &Audio::read(&file)?,
                            Some(&v["structure"]),
                        )?;
                    }
                    if r.cmd == "stems analyze" {
                        item["frozen_metrics"] = t["metrics"].clone();
                    }
                    rows.push(item);
                }
                ensure!(!rows.is_empty() || !r.has("stem"), "missing stem");
                json!({"stems":rows,"structure":v["structure"]})
            } else if p.is_dir() || p.extension().is_some_and(|e| e == "json") {
                let mut rows = vec![];
                for (k, file, origin) in read_candidates(p)? {
                    if r.get("stem").is_some_and(|s| s != k) {
                        continue;
                    }
                    let mut item = json!({"stem_id":k,"origin":origin,"file":file});
                    if r.cmd == "stems analyze" {
                        item["metrics"] =
                            super::source::analyze_audio(r, &Audio::read(&file)?, None)?;
                    }
                    rows.push(item)
                }
                ensure!(!rows.is_empty(), "no matching candidate");
                json!({"stems":rows})
            } else {
                super::source::analyze_audio(r, &Audio::read(p)?, None)?
            }
        }
    };
    if r.has("output") && !r.dry() {
        io::save(&o.stage(r.out()?)?, &value)?
    }
    Ok(value)
}
pub fn split(r: &Request, o: &mut Outputs) -> Result<Value> {
    let p = r.input()?;
    let m = Manifest::from_path(p)?;
    let keys = if let Some(s) = r.get("stem") {
        s.split(',').map(str::to_owned).collect::<Vec<_>>()
    } else {
        m.stems
            .iter()
            .filter(|s| s.eligible)
            .map(|s| s.stem_id.clone())
            .collect()
    };
    let method = r.get("method").unwrap_or("multichannel_wiener");
    m.disjoint(&keys)?;
    ensure!(
        mr_dsp::decompose::METHODS.contains(&method),
        "unsupported method"
    );
    let mut info = json!({"stems":keys,"method":method});
    if method == mr_dsp::decompose::TRANSIENT_WIENER {
        info["hpss"] = mr_dsp::decompose::hpss_settings();
    }
    if r.dry() {
        m.verify(p)?;
        return Ok(info);
    }
    let s = mr_engine::separate(p, &m, &keys, method)?;
    info["max_reconstruction_error"] = s.error.into();
    info["residual"] = an::characterize(&s.residual)?;
    let manifest_hash = io::hash(p)?;
    info["manifest_sha256"] = json!(manifest_hash);
    if r.cmd == "decompose" {
        let dir = o.stage(r.out()?)?;
        mr_engine::save_split(&dir, &keys, &s)?;
        io::save(&dir.join("decomposition.json"), &info)?;
        if r.has("work-dir") {
            mr_engine::mix::cache_export(o, &r.work()?, &dir, &manifest_hash, method, &keys, &s)?;
        }
    } else if r.has("output") {
        s.residual.write(&o.stage(r.out()?)?)?
    }
    Ok(info)
}
