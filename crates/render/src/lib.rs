//! Rendering never silently switches to a generic HRTF or enables peak protection.
use anyhow::{Context, Result, ensure};
use mr_io as io;
use mr_spec::Request;
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

pub const REQUIRED: [&str; 4] = ["triple-balance", "ear", "room-binaural", "saf-binaural"];
pub struct Monitor {
    pub renderer: PathBuf,
    pub room: PathBuf,
    pub hrir: PathBuf,
    pub sofa: PathBuf,
    pub identity: Value,
}
fn required<'a>(x: &'a Value, key: &str) -> Result<&'a str> {
    x[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {key}"))
}

fn reference_room(renderer: &Path) -> Option<PathBuf> {
    // Preserve the project's build path even when build/ points to another volume.
    let output = renderer.parent()?.parent()?;
    let project = if output.ends_with("build") {
        output.parent()?
    } else if output.ends_with("build/rust") || output.ends_with("rust/target") {
        output.parent()?.parent()?
    } else {
        return None;
    };
    Some(project.join("resources/rooms/reference-7x6x3.2-corrected-v1/room.json"))
}

fn room_identity(p: &Path, h: &Path) -> Result<Value> {
    let room = io::json(p)?;
    ensure!(room["sample_rate"] == io::RATE, "room must be 48 kHz");
    for f in room["assets"].as_object().context("room assets")?.values() {
        io::verify(
            &io::inside(io::parent(p), required(f, "file")?)?,
            required(f, "sha256")?,
        )?
    }
    let mut count = 1;
    if h.extension().is_some_and(|s| s == "json") {
        let index = io::json(h)?;
        if let Some(layers) = index["layers"].as_array() {
            count = layers.len();
            ensure!(
                count > 0
                    && index["sampling_rate_hz"] == io::RATE
                    && layers
                        .iter()
                        .filter(|v| v["reference_layer"] == true)
                        .count()
                        == 1,
                "bad HRIR index"
            );
            let mut prev = 0.;
            for l in layers {
                let radius = l["radius_m"].as_f64().context("missing HRIR distance")?;
                ensure!(radius > prev, "unordered HRIR distance");
                prev = radius;
                let f = &l["files"][required(&index, "primary_variant")?];
                let file = io::inside(io::parent(h), required(f, "path")?)?;
                ensure!(
                    Some(file.metadata()?.len()) == f["bytes"].as_u64(),
                    "HRIR layer size mismatch"
                );
                io::verify(&file, required(f, "sha256")?)?;
            }
        }
    }
    Ok(
        json!({"room_sha256":io::hash(p)?,"hrir_sha256":io::hash(h)?,"layers":count,"quality":"exact","late_db":0}),
    )
}
impl Monitor {
    pub fn resolve(r: &Request, paths: &[&str]) -> Result<Self> {
        let renderer = io::tool("mradm");
        let mut id =
            json!({"renderer_sha256":io::hash(&renderer)?,"format":"f32","peak_limit":false});
        let use_room = paths.contains(&"room-binaural");
        let use_saf = paths.contains(&"saf-binaural");
        let room = r
            .get("room")
            .map(PathBuf::from)
            .or_else(|| env::var_os("MREMIX_ROOM").map(PathBuf::from))
            .or_else(|| reference_room(&renderer))
            .unwrap_or_default();
        ensure!(
            !use_room || !room.as_os_str().is_empty(),
            "reference room not found, use --room or MREMIX_ROOM"
        );
        let mut hrir = r.get("room-hrir").map(PathBuf::from).unwrap_or_default();
        let mut sofa = r.get("sofa").map(PathBuf::from).unwrap_or_default();
        if let Some(from) = r.get("hrtf-from") {
            ensure!(
                from == "macindecode" && !r.has("room-hrir") && !r.has("sofa"),
                "choose --hrtf-from macindecode or explicit HRIR/SOFA files"
            )
        }
        if (use_room && !r.has("room-hrir")) || (use_saf && !r.has("sofa")) {
            let p=PathBuf::from(env::var_os("HOME").context("HOME missing")?).join("Library/Application Support/com.macinrender.macindecode-spatial-player/settings.json");
            let v = io::json(&p)?;
            let output = &v["preferences"]["output"];
            if use_room && !r.has("room-hrir") {
                hrir = required(output, "room_hrir")?.into()
            }
            if use_saf && !r.has("sofa") {
                sofa = required(output, "sofa")?.into()
            }
            if r.cmd == "monitor info" {
                id["player_room_active"] =
                    json!(output["mode"] == "SafBinaural" && output["binaural_renderer"] == "room");
            }
        }
        if use_room {
            if hrir.is_dir() {
                hrir.push("distance_index.json")
            }
            id["room"] = room_identity(&room, &hrir)
                .with_context(|| format!("checking {} (--room or MREMIX_ROOM)", room.display()))?;
            if !r.dry() {
                io::exec(
                    Command::new(&renderer)
                        .arg("room-check")
                        .arg(&room)
                        .arg("--hrir")
                        .arg(&hrir)
                        .args(["--quality", "exact", "--late-db", "0"]),
                )?;
            }
        }
        if use_saf {
            ensure!(
                sofa.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("sofa")),
                "SAF needs a single .sofa file"
            );
            id["saf_sofa_sha256"] = io::hash(&sofa)?.into();
        }
        Ok(Self {
            renderer,
            room,
            hrir,
            sofa,
            identity: id,
        })
    }
    pub fn command(&self, input: &Path, dest: &Path, backend: &str) -> Result<Command> {
        ensure!(
            REQUIRED.contains(&backend),
            "unsupported renderer {backend}"
        );
        let mut c = Command::new(&self.renderer);
        c.args(["render", "-i"])
            .arg(input)
            .arg("-o")
            .arg(dest)
            .args([
                "--renderer",
                backend,
                "--output-bit-depth",
                "f32",
                "--no-peak-limit",
            ]);
        match backend {
            "room-binaural" => {
                c.arg("--room")
                    .arg(&self.room)
                    .arg("--room-hrir")
                    .arg(&self.hrir)
                    .args(["--room-quality", "exact", "--room-late-db", "0"]);
            }
            "saf-binaural" => {
                c.arg("--sofa").arg(&self.sofa);
            }
            _ => {
                c.args(["--output-layout", "7.1.4"]);
            }
        }
        Ok(c)
    }
    pub fn render(&self, input: &Path, dest: &Path, backend: &str) -> Result<()> {
        io::fresh(dest)?;
        io::exec(&mut self.command(input, dest, backend)?)
            .with_context(|| format!("rendering {backend}"))?;
        ensure!(dest.is_file(), "missing {backend} result");
        Ok(())
    }
}
