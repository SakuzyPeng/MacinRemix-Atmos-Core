//! Replay is a separate entry point. Never infer, probe a renderer, or choose a gain here.
use anyhow::{Context, Result, bail, ensure};
use mr_engine::{adm, mix};
use mr_io::{self as io, Audio, Outputs};
use mr_qc::{self as qc, Gain};
use mr_spec::{Request, frozen::Manifest, scene::Scene};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub kind: String,
    pub schema_version: u32,
    pub engine: String,
    pub numerical_environment: String,
    pub source_sha256: String,
    pub clean_source_sha256: String,
    pub manifest_sha256: String,
    pub scene: Scene,
    pub gain: Gain,
    pub spec_sha256: String,
    pub candidate: Value,
    pub build_report_sha256: String,
    pub qc_report_sha256: String,
    pub processing: Value,
    pub resources: Value,
    pub execution_sha256: String,
}
fn numerical_environment() -> String {
    format!(
        "{}-{}-rustfft6.4.1-bw64v1",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}
impl Recipe {
    pub fn digest(&self) -> Result<String> {
        io::identity(&json!([
            self.engine,
            self.numerical_environment,
            self.source_sha256,
            self.clean_source_sha256,
            self.manifest_sha256,
            self.spec_sha256,
            self.gain,
            self.candidate,
            self.build_report_sha256,
            self.qc_report_sha256,
            self.processing,
            self.resources
        ]))
    }
    pub fn load(p: &Path, override_path: Option<&str>) -> Result<(Self, Manifest)> {
        let mut recipe: Self = io::load(p)?;
        ensure!(
            recipe.kind == "mremix_recipe"
                && recipe.schema_version == 2
                && recipe.engine == env!("CARGO_PKG_VERSION")
                && recipe.numerical_environment == numerical_environment(),
            "unsupported recipe version or numerical environment"
        );
        ensure!(
            recipe.digest()? == recipe.execution_sha256
                && recipe.scene.hash()? == recipe.spec_sha256
                && recipe.manifest_sha256 == recipe.scene.manifest_sha256,
            "recipe content mismatch"
        );
        let m = recipe.scene.resolve(p, override_path)?;
        ensure!(
            m.source_sha256 == recipe.source_sha256
                && m.clean_source_sha256 == recipe.clean_source_sha256,
            "source identity mismatch"
        );
        m.verify(&recipe.scene.manifest)?;
        mix::bind_dsp_versions(&mut recipe.scene, &recipe.processing)?;
        recipe.gain.envelope(&recipe.scene)?;
        Ok((recipe, m))
    }
}
fn export(r: &Request, o: &mut Outputs) -> Result<Value> {
    let p = r.input()?;
    let bp = r
        .get("build-report")
        .map(PathBuf::from)
        .unwrap_or_else(|| qc::build_path(p));
    let qp = r.path("qc-report")?;
    let b = io::json(&bp)?;
    let q = io::json(qp)?;
    let (mut scene, m, gain) = qc::bound(&b, &bp, r.get("manifest"))?;
    m.verify(&scene.manifest)?;
    ensure!(
        b["status"] == "candidate_passed"
            && q["kind"] == "qc"
            && q["status"] == "passed"
            && q["violations"] == json!([])
            && q["completed_paths"] == json!(mr_render::REQUIRED)
            && q["candidate"] == b["candidate"]
            && q["resources"] == b["resources"]
            && q["build_report_sha256"] == io::hash(&bp)?
            && q["spec_sha256"] == scene.hash()?,
        "QC is incomplete, failed, or references another build"
    );
    let candidate = adm::inspect(p, Some(&scene))?;
    ensure!(b["candidate"] == candidate, "master disagrees with reports");
    if r.dry() {
        return Ok(json!({"dry_run":true,"candidate":candidate}));
    }
    scene.set_relative(r.out()?)?;
    let mut recipe = Recipe {
        kind: "mremix_recipe".into(),
        schema_version: 2,
        engine: env!("CARGO_PKG_VERSION").into(),
        numerical_environment: numerical_environment(),
        source_sha256: m.source_sha256,
        clean_source_sha256: m.clean_source_sha256,
        manifest_sha256: scene.manifest_sha256.clone(),
        spec_sha256: scene.hash()?,
        scene,
        gain,
        candidate,
        build_report_sha256: io::hash(bp)?,
        qc_report_sha256: io::hash(qp)?,
        processing: b["mix"].clone(),
        resources: b["resources"].clone(),
        execution_sha256: String::new(),
    };
    recipe.execution_sha256 = recipe.digest()?;
    io::save(&o.stage(r.out()?)?, &recipe)?;
    Ok(
        json!({"recipe":r.out()?,"execution_sha256":recipe.execution_sha256,"candidate":recipe.candidate}),
    )
}
fn legacy(r: &Request, o: &mut Outputs, recipe: &Value) -> Result<Value> {
    let p = r.input()?;
    let base = io::parent(p);
    let scene = base.join("scene.json");
    let manifest = r
        .get("manifest")
        .map(PathBuf::from)
        .or_else(|| {
            [base, io::parent(base)]
                .into_iter()
                .map(|b| b.join("stems_manifest.json"))
                .find(|p| p.is_file())
        })
        .context("M0 needs --manifest pointing to its frozen input")?;
    io::verify(
        &scene,
        recipe["scene_sha256"]
            .as_str()
            .context("invalid legacy scene")?,
    )?;
    io::verify(
        &manifest,
        recipe["manifest_sha256"]
            .as_str()
            .context("legacy manifest missing")?,
    )?;
    let d = io::json(&manifest)?;
    ensure!(d["scope"] == "m0_diagnostic", "unsupported M0 scope");
    let root = io::parent(&manifest);
    io::verify(
        &io::inside(root, d["clean_source"].as_str().context("source path")?)?,
        d["clean_source_sha256"].as_str().context("source hash")?,
    )?;
    for stem in d["stems"].as_array().context("missing priors")? {
        io::verify(
            &io::inside(root, stem["path"].as_str().context("stem path")?)?,
            stem["sha256"].as_str().context("stem hash")?,
        )?
    }
    let stage = r.get("until").unwrap_or("adm");
    let mut v =
        json!({"scope":"m0_diagnostic","expected_sha256":recipe["adm_sha256"],"stage":stage});
    if r.dry() || r.cmd == "recipe validate" {
        return Ok(v);
    }
    let dest = o.stage(r.out()?)?;
    let tmp = io::tempdir_in(r.work()?)?;
    io::exec(
        Command::new(io::python())
            .arg("-B")
            .arg(io::scripts().join("validation/replay_legacy.py"))
            .arg(&manifest)
            .arg(p)
            .arg(&scene)
            .arg(&dest)
            .arg(io::tool("mremix-scene"))
            .arg(stage)
            .env("TMPDIR", tmp.path())
            .env("HF_HUB_OFFLINE", "1")
            .env("PYMSS_CATALOG_OFFLINE", "1"),
    )?;
    if stage == "adm" {
        io::verify(&dest, recipe["adm_sha256"].as_str().context("target hash")?)?;
        v["verified"] = true.into()
    }
    Ok(v)
}
fn diff(a: &Value, b: &Value, prefix: &str, items: &mut Vec<Value>) {
    if a == b {
        return;
    }
    if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
        let keys = a
            .keys()
            .chain(b.keys())
            .collect::<std::collections::BTreeSet<_>>();
        for k in keys {
            let path = format!("{prefix}/{}", k.replace('~', "~0").replace('/', "~1"));
            match (a.get(k), b.get(k)) {
                (Some(x), Some(y)) => diff(x, y, &path, items),
                _ => items
                    .push(json!({"path":path,"presence":[a.contains_key(k),b.contains_key(k)]})),
            }
        }
    } else if let (Some(a), Some(b)) = (a.as_array(), b.as_array())
        && a.len() == b.len()
    {
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            diff(x, y, &format!("{prefix}/{i}"), items)
        }
    } else {
        items.push(json!({"path":prefix,"from":a,"to":b}))
    }
}
pub fn run(r: &Request, o: &mut Outputs) -> Result<Value> {
    if r.cmd == "recipe export" {
        return export(r, o);
    }
    let p = r.input()?;
    let d = io::json(p)?;
    if r.cmd == "recipe inspect" {
        return Ok(d);
    }
    if r.cmd == "recipe diff" {
        let mut items = vec![];
        diff(
            &d,
            &io::json(r.inputs.get(1).context("need second recipe")?)?,
            "",
            &mut items,
        );
        return Ok(json!({"changes":items}));
    }
    if d["schema_version"] == 1 {
        return legacy(r, o, &d);
    }
    let (recipe, m) = Recipe::load(p, r.get("manifest"))?;
    let s = &recipe.scene;
    let stage = r.get("until").unwrap_or("adm");
    ensure!(
        matches!(
            stage,
            "source" | "stems" | "decompose" | "residual" | "lfe" | "mix" | "master" | "adm"
        ),
        "unknown replay stage"
    );
    if r.dry() || r.cmd == "recipe validate" {
        return Ok(
            json!({"execution_sha256":recipe.execution_sha256,"stage":stage,"candidate":recipe.candidate}),
        );
    }
    let dest = o.stage(r.out()?)?;
    let v = match stage {
        "adm" => {
            let (receipt, processing) = qc::write_exact(s, &m, &recipe.gain, &dest)?;
            ensure!(
                receipt == recipe.candidate && processing == recipe.processing,
                "replay differs from recorded result"
            );
            json!({"verified":true,"candidate":receipt})
        }
        "source" => {
            fs::copy(io::inside(io::parent(&s.manifest), &m.clean_source)?, &dest)?;
            json!({"stage":stage})
        }
        "stems" => {
            fs::create_dir(&dest)?;
            for k in s.keys() {
                m.read(&s.manifest, Some(&k))?
                    .write(&dest.join(format!("{k}.wav")))?
            }
            json!({"stage":stage,"stems":s.keys()})
        }
        "decompose" | "residual" => {
            let partition = mix::partition(s, &m, None)?;
            let sp = partition.split;
            if stage == "residual" {
                sp.residual.write(&dest)?
            } else {
                mr_engine::save_split(&dest, &s.keys(), &sp)?;
                if !partition.mono.is_empty() {
                    mr_io::Audio::at_rate(partition.mono, m.sample_rate)
                        .write(&dest.join("spatial+objects.wav"))?;
                }
            }
            json!({"stage":stage,"error":sp.error})
        }
        "mix" | "master" | "lfe" => {
            let mut a = mix::mix(s, &m, None)?;
            if stage == "master" {
                qc::prepare_master(s, &mut a)?;
            }
            let mut data = if stage == "lfe" {
                vec![a.lfe]
            } else {
                a.objects.data.push(a.lfe);
                a.objects.data
            };
            if stage == "master" {
                let env = recipe.gain.envelope(s)?;
                let g = 10f64.powf(recipe.gain.db / 20.);
                for x in &mut data {
                    for (i, s) in x.iter_mut().enumerate() {
                        *s = (*s as f64 * g * env.as_ref().map_or(1., |e| e[i] as f64)) as f32
                    }
                }
            }
            Audio::at_rate(data, a.objects.rate).write(&dest)?;
            json!({"stage":stage,"processing":a.report})
        }
        _ => bail!("unsupported replay stage"),
    };
    Ok(v)
}
