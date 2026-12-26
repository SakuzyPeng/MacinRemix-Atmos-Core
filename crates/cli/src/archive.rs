//! Only copy a closed set of technical inputs and outputs. Never recurse into media trees.
use crate::recipe::Recipe;
use anyhow::{Context, Result, ensure};
use mr_io::{self as io, Outputs};
use mr_spec::{Request, frozen::Manifest, scene::AuxEffect};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

fn safe(name: &str) -> Result<()> {
    let p = Path::new(name);
    ensure!(
        !name.is_empty()
            && !name.contains(['\\', '\n', '\r', ':'])
            && p.components().all(|c| matches!(c, Component::Normal(_))),
        "invalid archive name {name}"
    );
    Ok(())
}
fn verify_zip(p: &Path) -> Result<Value> {
    let _prof = io::profile::span("archive:verify");
    let mut zip = ZipArchive::new(File::open(p)?)?;
    let mut hashes = BTreeMap::new();
    let mut index = String::new();
    for i in 0..zip.len() {
        let mut item = zip.by_index(i)?;
        let name = item.name().to_string();
        safe(&name)?;
        ensure!(
            item.enclosed_name().is_some() && !item.is_symlink() && !item.is_dir(),
            "unsupported entry"
        );
        if name == "checksums.json" {
            ensure!(index.is_empty() && item.size() < 1_000_000, "bad index");
            item.read_to_string(&mut index)?;
        } else {
            ensure!(
                hashes.insert(name, io::digest(item)?).is_none(),
                "duplicate entry"
            )
        }
    }
    let expected: BTreeMap<String, String> = serde_json::from_str(&index)?;
    ensure!(
        hashes == expected
            && [
                "master.adm.wav",
                "recipe.json",
                "frozen/stems_manifest.json",
                "build.json",
                "qc.json"
            ]
            .iter()
            .all(|k| hashes.contains_key(*k)),
        "archive integrity failure"
    );
    let rec: Recipe = serde_json::from_reader(zip.by_name("recipe.json")?)?;
    ensure!(
        rec.scene.hash()? == rec.spec_sha256 && rec.digest()? == rec.execution_sha256,
        "invalid archived recipe"
    );
    for a in &rec.scene.aux {
        if let AuxEffect::Convolution { ir, sha256, .. } = &a.effect {
            let key = format!("frozen/ir/{sha256}.wav");
            safe(&key)?;
            ensure!(
                ir == Path::new(&key) && hashes.get(&key) == Some(sha256),
                "missing or invalid archived IR for {}",
                a.id
            );
        }
    }
    Ok(json!({"verified":true,"files":hashes.len(),"archive_sha256":io::hash(p)?}))
}
fn archive(r: &Request, o: &mut Outputs) -> Result<Value> {
    let rp = r.input()?;
    let (mut rec, m) = Recipe::load(rp, r.get("manifest"))?;
    let master = r.path("master")?;
    let build = r
        .get("build-report")
        .map(PathBuf::from)
        .unwrap_or_else(|| mr_qc::build_path(master));
    let qc = r.path("qc-report")?;
    let adm_hash = rec.candidate["adm_sha256"]
        .as_str()
        .context("missing hash")?;
    let mut files = BTreeMap::from([
        (
            "master.adm.wav".to_string(),
            (master.to_owned(), adm_hash.to_owned()),
        ),
        (
            "build.json".into(),
            (build, rec.build_report_sha256.clone()),
        ),
        (
            "qc.json".into(),
            (qc.to_owned(), rec.qc_report_sha256.clone()),
        ),
        (
            "frozen/stems_manifest.json".into(),
            (rec.scene.manifest.clone(), rec.manifest_sha256.clone()),
        ),
    ]);
    let root = io::parent(&rec.scene.manifest);
    for (name, hash) in m
        .stems
        .iter()
        .map(|x| (&x.path, &x.sha256))
        .chain([(&m.clean_source, &m.clean_source_sha256)])
    {
        safe(name)?;
        ensure!(
            files
                .insert(
                    format!("frozen/{name}"),
                    (io::inside(root, name)?, hash.clone())
                )
                .is_none(),
            "duplicate archive path"
        );
    }
    for a in &mut rec.scene.aux {
        if let AuxEffect::Convolution { ir, sha256, .. } = &mut a.effect {
            let key = format!("frozen/ir/{sha256}.wav");
            safe(&key)?;
            let (_, expected) = files
                .entry(key.clone())
                .or_insert_with(|| (ir.clone(), sha256.clone()));
            ensure!(expected == sha256, "conflicting IR digest");
            *ir = key.into();
        }
    }
    if r.dry() {
        io::verify(master, adm_hash)?;
        io::verify(&files["build.json"].0, &rec.build_report_sha256)?;
        io::verify(qc, &rec.qc_report_sha256)?;
        return Ok(json!({"dry_run":true,"entries":files.keys().collect::<Vec<_>>() }));
    }
    rec.scene.manifest = "frozen/stems_manifest.json".into();
    let dest = o.stage(r.out()?)?;
    let writing = io::profile::span("archive:write");
    let mut z = ZipWriter::new(File::create_new(&dest)?);
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(3))
        .large_file(true);
    let mut hashes = BTreeMap::new();
    let bytes = serde_json::to_vec_pretty(&rec)?;
    z.start_file("recipe.json", opts)?;
    z.write_all(&bytes)?;
    hashes.insert("recipe.json".to_string(), io::sha(&bytes));
    for (name, (file, expected)) in files {
        io::check()?;
        z.start_file(&name, opts)?;
        let hash = io::copy_digest(File::open(&file)?, &mut z)?;
        ensure!(hash == expected, "SHA-256 mismatch: {}", file.display());
        hashes.insert(name, hash);
    }
    z.start_file("checksums.json", opts)?;
    z.write_all(&serde_json::to_vec(&hashes)?)?;
    z.finish()?.sync_all()?;
    drop(writing);
    verify_zip(&dest)
}
fn clean(r: &Request) -> Result<Value> {
    let root = io::workdir(Some(r.need("work-dir")?))?;
    let mut count = 0;
    let mut bytes = 0;
    let mut plan = vec![];
    for d in fs::read_dir(root)? {
        let d = d?;
        let path = d.path();
        let name = d.file_name();
        let Some(k) = name.to_str().and_then(|v| {
            v.strip_prefix(".mremix-split-")
                .or_else(|| v.strip_prefix(".mremix-dsp-"))
        }) else {
            continue;
        };
        if k.len() != 64 || !k.bytes().all(|c| c.is_ascii_hexdigit()) || !d.file_type()?.is_dir() {
            continue;
        }
        if r.get("key").is_some_and(|v| v != k) {
            continue;
        }
        let receipt = path.join("cache.json");
        ensure!(!receipt.is_symlink(), "cache symlink");
        let v = io::json(&receipt)?;
        let files = v["files"].as_object().context("no file list")?;
        ensure!(
            v["key"] == k && files.len() + 1 == fs::read_dir(&path)?.count(),
            "unknown files in cache"
        );
        let mut list = vec![];
        for (name, hash) in files {
            ensure!(
                name.ends_with(".wav") && Path::new(name).components().count() == 1,
                "unsafe cache name"
            );
            let p = path.join(name);
            ensure!(
                fs::symlink_metadata(&p)?.is_file(),
                "unexpected cache member"
            );
            io::verify(&p, hash.as_str().context("expected file hash")?)?;
            let meta = p.metadata()?;
            // An exported split can retain another link to the same PCM.
            #[cfg(unix)]
            let shared = std::os::unix::fs::MetadataExt::nlink(&meta) > 1;
            #[cfg(not(unix))]
            let shared = false;
            if !shared {
                bytes += meta.len();
            }
            list.push(p);
        }
        list.push(receipt);
        count += 1;
        plan.push((path, list));
    }
    if r.has("apply") && !r.dry() {
        for (p, files) in plan {
            for f in files {
                fs::remove_file(f)?
            }
            fs::remove_dir(p)?
        }
    }
    Ok(json!({"caches":count,"bytes":bytes,"removed":r.has("apply")&&!r.dry()}))
}
pub fn command(r: &Request, o: &mut Outputs) -> Result<Value> {
    match r.cmd.as_str() {
        "archive" => archive(r, o),
        "clean" => clean(r),
        _ => {
            let p = r.input()?;
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
                return verify_zip(p);
            }
            if r.has("sha256") {
                io::verify(p, r.need("sha256")?)?;
            } else if p.extension().is_some_and(|x| x == "json") {
                let v = io::json(p)?;
                if v["kind"] == "mremix_recipe" {
                    Recipe::load(p, r.get("manifest"))?;
                } else if v["scope"] == "frozen" {
                    Manifest::from_path(p)?.verify(p)?;
                } else if v["scope"] == "m0_diagnostic" {
                    for s in v["stems"].as_array().context("stems")? {
                        io::verify(
                            &io::inside(io::parent(p), s["path"].as_str().context("path")?)?,
                            s["sha256"].as_str().context("hash")?,
                        )?
                    }
                } else {
                    anyhow::bail!("provide recipe, manifest, archive, master or --sha256")
                }
            } else if r.has("recipe") {
                let (rec, _) = Recipe::load(r.path("recipe")?, r.get("manifest"))?;
                ensure!(
                    mr_engine::adm::inspect(p, Some(&rec.scene))? == rec.candidate,
                    "master mismatch"
                );
            } else {
                return mr_engine::adm::inspect(p, None);
            }
            Ok(json!({"verified":true,"sha256":io::hash(p)?}))
        }
    }
}
