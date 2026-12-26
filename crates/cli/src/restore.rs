//! Offline single-stem restoration. Only the finished float WAV enters a project.
use anyhow::{Context, Result, ensure};
use mr_io::{self as io, Audio, Outputs};
use mr_spec::Request;
use serde_json::{Value, json};
use std::{path::Path, process::Command};

fn postprocess(
    tool: &Path,
    dir: &Path,
    source: &Audio,
    prediction: &Audio,
) -> Result<(Audio, Value)> {
    prediction.project_stereo()?;
    let frames = source.frames();
    ensure!(
        prediction.rate == source.rate && prediction.frames() == frames,
        "unaligned Apollo prediction"
    );
    // Use the same reversible power-of-two gain on both PCM32 inputs. The
    // native mixer rejects overflow and never normalizes either branch.
    let peak = source
        .data
        .iter()
        .chain(&prediction.data)
        .flatten()
        .map(|x| x.abs())
        .fold(0., f32::max);
    let mut scale = 1f32;
    while peak * scale > 0.5 {
        scale *= 0.5;
    }
    let reference = dir.join("reference.wav");
    let input = dir.join("prediction.wav");
    let output = dir.join("combined.wav");
    source.write_pcm32(&reference, scale)?;
    prediction.write_pcm32(&input, scale)?;
    // Both branches use the original sample clock. Do not let a periodic or
    // silent excerpt shift the reference by an estimated pitch period.
    let bytes = io::exec(
        Command::new(tool)
            .arg("postprocess")
            .arg("--reference")
            .arg(&reference)
            .arg("--input")
            .arg(&input)
            .arg("--output")
            .arg(&output)
            .args([
                "--mode",
                "combined",
                "--mix",
                "auto",
                "--reference-delay",
                "0",
                "--crossover-low",
                "12000",
                "--crossover-high",
                "15000",
                "--fit-low",
                "8000",
                "--fit-high",
                "11500",
                "--envelope-low",
                "12500",
                "--envelope-high",
                "16000",
            ]),
    )?;
    let report: Value = serde_json::from_slice(&bytes).context("invalid postprocess report")?;
    let post = &report["postprocess"];
    ensure!(
        report["input_frames"] == frames
            && report["output_frames"] == frames
            && report["output_rate"] == source.rate
            && post["frames"] == frames
            && post["reference_delay"] == 0
            && post["mode"] == "combined"
            && post["parameters"]["mix"] == "auto"
            && post["auto_mix"]["fallback"].is_boolean()
            && post["effective_mix"]
                .as_f64()
                .is_some_and(|v| (0.0..=1.).contains(&v)),
        "postprocess mode or clock mismatch"
    );
    let mut result = Audio::read(&output)?;
    result.project_stereo()?;
    ensure!(
        result.rate == source.rate && result.frames() == frames,
        "postprocess length mismatch"
    );
    result.mask = source.mask;
    for x in result.data.iter_mut().flatten() {
        *x /= scale;
    }
    result.valid()?;
    let bands = source
        .data
        .iter()
        .zip(&result.data)
        .map(|(x, y)| mr_analysis::bands::protected_band(source.rate, x, y))
        .collect::<Result<Vec<_>>>()?;
    let mut warnings = vec![];
    if post["auto_mix"]["fallback"] == true {
        warnings.push("auto_mix_fallback");
    }
    if post["effective_mix"].as_f64() == Some(0.) {
        warnings.push("zero_mix");
    }
    let audit = json!({"bridge_gain":scale,"postprocess":post,"protected_band_200_8000":bands,
        "warnings":warnings});
    Ok((result, audit))
}

pub fn command(r: &Request, out: &mut Outputs) -> Result<Value> {
    ensure!(
        r.get("postprocess").unwrap_or("auto") == "auto",
        "stems restore requires --postprocess auto"
    );
    let model = r.need("model")?;
    let p = r.input()?;
    let source = Audio::read(p)?;
    source.project_stereo()?;
    let tool = io::tool("dsee-compat");
    ensure!(
        tool.is_file(),
        "missing dsee-compat postprocess, set MREMIX_DSEE_COMPAT"
    );
    let digest = io::hash(&tool)?;
    let work = r.work()?;
    if r.dry() {
        let inventory = crate::inference::preflight(r, &[model])?;
        let entry = inventory["models"]
            .as_object()
            .and_then(|m| m.values().next())
            .context("model unavailable")?;
        ensure!(
            entry["task"] == "restore"
                && entry["family"] == "apollo"
                && entry["approved"] == true
                && entry["hash_verified"] == true,
            "expected a verified Apollo model"
        );
        return Ok(
            json!({"dry_run":true,"inference":inventory["inference"],"model":entry,"frames":source.frames(),"postprocess":"auto","dsee_compat_sha256":digest}),
        );
    }
    let dest = out.stage(r.out()?)?;
    let input_sha = io::hash(p)?;
    let tmp = io::tempdir_in(&work)?;
    let raw = tmp.path().join("inference");
    let inference = crate::inference::worker(
        r,
        json!({"cmd":"restore","path":p,"model":model,"dest":raw}),
    )?;
    ensure!(
        inference["task"] == "restore"
            && inference["sample_rate"] == source.rate
            && inference["frames"] == source.frames()
            && inference["outputs"]
                .as_array()
                .is_some_and(|x| x.len() == 1)
            && inference["outputs"][0]["label"] == "restored",
        "invalid Apollo result"
    );
    let item = &inference["outputs"][0];
    let path = io::inside(
        &raw,
        item["path"].as_str().context("missing restored audio")?,
    )?;
    io::verify(
        &path,
        item["sha256"].as_str().context("missing prediction hash")?,
    )?;
    io::verify(p, &input_sha)?;
    io::verify(&tool, &digest)?;
    let (repaired, mut audit) = postprocess(&tool, tmp.path(), &source, &Audio::read(&path)?)?;
    repaired.write(&dest)?;
    audit["schema_version"] = json!(1);
    audit["source_sha256"] = input_sha.into();
    audit["output_sha256"] = io::hash(&dest)?.into();
    audit["frames"] = source.frames().into();
    audit["offset"] = 0.into();
    audit["sample_rate"] = source.rate.into();
    audit["inference"] = inference;
    audit["dsee_compat_sha256"] = digest.into();
    Ok(audit)
}
