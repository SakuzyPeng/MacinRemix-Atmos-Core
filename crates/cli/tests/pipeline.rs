//! Black-box tests. Every project lives inside its own disposable directory.
use mr_io::{self as io, Audio};
use serde_json::{Value, json};
use std::{f64::consts::TAU, path::Path, process::Command};

fn cli(dir: &Path, args: &str, code: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_mremix"))
        .current_dir(dir)
        .args(args.split_whitespace())
        .args(["--json", "--offline"])
        .env("MREMIX_WORK_DIR", dir)
        .env("MREMIX_MODEL_DIR", dir.join("missing"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args}: {stdout} {stderr}"
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{args}: {stdout} {stderr}"))
}
fn fixture(n: usize) -> io::TempDir {
    fixture_rate(n, 48000)
}
fn fixture_rate(n: usize, rate: u32) -> io::TempDir {
    fixture_tones(n, rate, 628.)
}
fn fixture_tones(n: usize, rate: u32, vocal_hz: f64) -> io::TempDir {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let dir = d.path();
    let kick: Vec<_> = (0..n)
        .map(|i| 0.12 * (TAU * 60. * i as f64 / rate as f64).sin() as f32)
        .collect();
    let vox: Vec<_> = (0..n)
        .map(|i| 0.16 * (TAU * vocal_hz * i as f64 / rate as f64).cos() as f32)
        .collect();
    let sum: Vec<_> = kick.iter().zip(&vox).map(|(a, b)| a + b).collect();
    for (name, x) in [("source", sum), ("kick", kick), ("vocal", vox)] {
        Audio::at_rate(vec![x; 2], rate)
            .write(&dir.join(format!("{name}.wav")))
            .unwrap();
    }
    io::save(&dir.join("song.json"),&json!({"frames":n,"source_sha256":io::hash(dir.join("source.wav")).unwrap(),"beats":[0,rate/2],"downbeats":[0],"sections":[{"id":"chorus_1","start":n/2,"end":n}]})).unwrap();
    cli(
        dir,
        "stems calibrate kick.wav vocal.wav -o calibration.json",
        0,
    );
    cli(
        dir,
        "stems freeze source.wav kick=kick.wav vocal=vocal.wav --calibration calibration.json --structure song.json -o frozen",
        0,
    );
    cli(
        dir,
        "scene init frozen/stems_manifest.json -o scene.json",
        0,
    );
    d
}
#[test]
fn editor_guards_and_shared_cache() {
    let d = fixture(32001);
    let w = d.path();
    let v = cli(w, "scene validate scene.json", 0);
    assert_eq!(v["low_end"]["sends"][0]["stem_id"], "kick");
    cli(
        w,
        "object split scene.json --object vocal --topology center_mid -o a.json",
        0,
    );
    cli(
        w,
        "object move a.json --object vocal --xyz=0,-1,0 --at 0.1 -o bad.json",
        2,
    );
    assert!(!w.join("bad.json").exists());
    let mv = cli(
        w,
        "object move a.json --object vocal --section chorus_1 --xyz=-0.8,0.9,0.4 -o b.json",
        0,
    );
    let event = &mv["scene"]["objects"][1]["moves"][0];
    assert_eq!(event["requested"], 16000);
    assert_eq!(event["sample"], 15872);
    cli(
        w,
        "automation b.json --object vocal --beat 2 --gain-db -4 -o c.json",
        0,
    );
    cli(
        w,
        "dsp eq c.json --object vocal --frequency 30000 -o bad.json",
        2,
    );
    cli(
        w,
        "dsp gain c.json --object vocal --gain-db -3 -o gain.json",
        0,
    );
    let a = cli(w, "analyze gain.json --work-dir .", 0);
    assert_eq!(a, cli(w, "analyze gain.json --work-dir .", 0));
    assert_eq!(a, cli(w, "analyze gain.json", 0));
    assert_eq!(cli(w, "clean --work-dir .", 0)["caches"], 2);
    cli(w, "clean --work-dir . --apply", 0);
    assert_eq!(cli(w, "clean --work-dir .", 0)["caches"], 0);
    cli(w, "verify frozen/stems_manifest.json", 0);
    cli(w, "scene init frozen/stems_manifest.json -o scene.json", 2);
    assert_eq!(io::json(&w.join("scene.json")).unwrap(), v);
    cli(w, "object add scene.json --object vocal -o bad.json", 2);
    cli(
        w,
        "object mute scene.json --object kick --dry-run -o bad.json",
        0,
    );
    assert!(!w.join("bad.json").exists());
    std::fs::write(w.join("frozen/stems/vocal.wav"), b"changed").unwrap();
    cli(w, "analyze gain.json", 2);
}
#[test]
fn signal_chains_and_independent_lfe() {
    let d = fixture(48221);
    let w = d.path();
    cli(
        w,
        "route scene.json --object vocal --group singers -o grouped.json",
        0,
    );
    let mut last = String::from("grouped.json");
    for (i, kind) in [
        "eq",
        "dynamic-eq",
        "compressor",
        "expander",
        "transient",
        "deesser",
        "saturation",
        "gain",
    ]
    .iter()
    .enumerate()
    {
        let new = format!("chain{i}.json");
        let side = if *kind == "compressor" {
            "--sidechain kick"
        } else {
            ""
        };
        cli(
            w,
            &format!("dsp {kind} {last} --bus singers {side} --gain-db 0.2 -o {new}"),
            0,
        );
        last = new;
    }
    cli(
        w,
        "dsp chain chain7.json --bus singers --index 1 --action bypass -o bypass.json",
        0,
    );
    cli(
        w,
        "dsp chain bypass.json --bus singers --index 2 --action move --to 0 -o sorted.json",
        0,
    );
    let result = cli(w, "analyze sorted.json", 0);
    assert_eq!(result["processing"]["dsp"].as_array().unwrap().len(), 8);
    cli(w, "lfe send sorted.json --off -o no.json", 0);
    cli(
        w,
        "lfe crossover sorted.json --stem kick --frequency 78 -o cross.json",
        0,
    );
    cli(
        w,
        "lfe synth cross.json --stem kick --kind glide --at 0.25 -o glide.json",
        0,
    );
    cli(
        w,
        "lfe duck glide.json --stem kick --amount 2 -o duck.json",
        0,
    );
    cli(
        w,
        "lfe automate duck.json --silent --start 0.72 --end 0.9 -o quiet.json",
        0,
    );
    let read = |name: &str| {
        let p = w.join(name);
        let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
        let m = s.resolve(&p, None).unwrap();
        let mix = mr_engine::mix::mix(&s, &m, None).unwrap();
        mr_engine::adm::write(&s, &mix, &p.with_extension("wav"), -9., None).unwrap();
        Audio::read(&p.with_extension("wav")).unwrap()
    };
    cli(
        w,
        "lfe automate cross.json --sample 8192 --off --ramp-samples 1024 -o return.json",
        0,
    );
    let handed_back = read("return.json");
    let a = read("sorted.json");
    assert!(handed_back.data[12][10000..] == a.data[12][10000..]);
    let b = read("no.json");
    let c = read("quiet.json");
    assert!(a.data[3].iter().any(|v| *v != 0.));
    assert!(b.data[3].iter().all(|v| *v == 0.));
    for i in 0..a.channels() {
        if i != 3 {
            assert_eq!(a.data[i], b.data[i])
        }
    }
    assert!(c.data[3][34560..43200].iter().all(|v| *v == 0.));
    assert_eq!(a.data[10], c.data[10]);
    assert!(
        a.data[12] != c.data[12],
        "crossover must change the kick, not the front residual"
    );
    cli(w, "lfe solo quiet.wav -o lane.wav", 0);
    assert_eq!(Audio::read(&w.join("lane.wav")).unwrap().data[0], c.data[3]);
}
#[test]
fn rejects_tampered_or_partial_documents() {
    let d = fixture(3000);
    let w = d.path();
    std::fs::write(w.join("invalid.json"), r#"{"a":{"k":1,"k":2}}"#).unwrap();
    cli(w, "inspect invalid.json", 2);
    cli(w, "scene validate invalid.json", 2);
    let mut v = io::json(&w.join("scene.json")).unwrap();
    v["objects"][0]["undeclared"] = true.into();
    io::save(&w.join("invalid2.json"), &v).unwrap();
    cli(w, "scene validate invalid2.json", 2);
    cli(w, "run scene.json -o bad.wav", 2);
    assert!(!w.join("bad.wav").exists());
}
#[test]
#[ignore = "uses local mradm, mfadm, mdrmeter and personal HRIR resources"]
fn render_validate_freeze_replay() {
    let d = fixture(144017);
    let w = d.path();
    cli(
        w,
        "object split scene.json --object vocal --topology center_mid -o centered.json",
        0,
    );
    cli(
        w,
        "object move centered.json --object vocal --section chorus_1 --xyz=0.5,0.9,0.4 --size 0.3 -o moved.json",
        0,
    );
    cli(w, "master limit moved.json -o final.json", 0);
    check_release(w);
}

fn check_release(w: &Path) {
    let build = cli(w, "compile final.json -o master.adm.wav", 0);
    assert_eq!(build["status"], "candidate_passed");
    let qc = cli(w, "qc master.adm.wav --spec final.json -o qc.json", 0);
    assert_eq!(qc["status"], "passed");
    assert_eq!(qc["completed_paths"].as_array().unwrap().len(), 4);
    let meters = &qc["measurements"];
    let lanes = &meters["tracks"]["channels"];
    assert_eq!(lanes[3]["label"], "LFE");
    assert_eq!(lanes[10]["label"], qc["candidate"]["objects"][0]);
    assert!(lanes[0]["dr_db"].is_null());
    for path in mr_render::REQUIRED {
        let meter = &meters["paths"][path];
        let labels: &[&str] = if path.ends_with("binaural") {
            &["L", "R"]
        } else {
            &mr_analysis::downmix::INPUT
        };
        assert!(meter["dr"]["drDb"].is_number());
        assert_eq!(meter["channels"].as_array().unwrap().len(), labels.len());
        for (i, label) in labels.iter().enumerate() {
            let ch = &meter["channels"][i];
            assert_eq!(ch["label"], *label);
            assert!(ch.get("dr_db").is_some() && ch["rms_3s"]["blocks"].is_number());
        }
        assert!(meter["channels"][0]["dr_db"].is_number());
    }
    cli(
        w,
        "recipe export master.adm.wav --qc-report qc.json -o recipe.json",
        0,
    );
    cli(w, "run recipe.json --until residual -o residual.wav", 0);
    cli(w, "replay recipe.json -o other.wav", 0);
    assert_eq!(
        io::hash(w.join("other.wav")).unwrap(),
        io::hash(w.join("master.adm.wav")).unwrap()
    );
    cli(
        w,
        "archive recipe.json --master master.adm.wav --qc-report qc.json -o package.zip",
        0,
    );
    cli(w, "verify package.zip", 0);
    let mut v = io::json(&w.join("recipe.json")).unwrap();
    v["gain"]["db"] = json!(5.);
    io::save(&w.join("changed.json"), &v).unwrap();
    cli(w, "run changed.json -o invalid.wav", 2);
    assert!(!w.join("invalid.wav").exists());
}

#[test]
#[ignore = "uses local mradm, mfadm, mdrmeter and personal HRIR resources"]
fn directional_render_and_replay() {
    let d = panned_fixture(144017);
    let w = d.path();
    let info = cli(w, "stems analyze frozen --stem guitar", 0);
    let split = cli(
        w,
        "object split pair.json --object guitar --topology directional_mono -o final.json",
        0,
    );
    assert_eq!(
        info["stems"][0]["metrics"]["directional_mono"],
        split["directional_mono"]
    );
    check_release(w);
    for layout in ["ear", "triple-balance"] {
        cli(
            w,
            &format!("render master.adm.wav --renderer {layout} -o {layout}.wav"),
            0,
        );
        let a = Audio::read(&w.join(format!("{layout}.wav"))).unwrap();
        assert_eq!(a.channels(), 12);
        let power = |ch: usize, t: usize| mr_analysis::power(&a.data[ch][t..t + 8000]);
        assert!(power(0, 2000) > power(1, 2000), "{layout}: starts left");
        assert!(power(1, 110000) > power(0, 110000), "{layout}: ends right");
    }
}

fn panned_fixture(n: usize) -> io::TempDir {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    let (l, r) = (0..n)
        .map(|t| {
            let u = t as f64 / n as f64;
            // Asymmetric sweep, extending into a long right-biased sustain.
            let x = -0.65 + 1.4 * (u * 2.).min(1.);
            let (r, l) = ((x + 1.) * TAU / 8.).sin_cos();
            let dry = 0.23 * (TAU * 625. * t as f64 / 48000.).cos();
            let wet = 0.03 * (TAU * 1125. * t as f64 / 48000.).sin();
            ((dry * l - wet * r) as f32, (dry * r + wet * l) as f32)
        })
        .unzip();
    let a = Audio::new(vec![l, r]);
    a.write(&w.join("sweep.wav")).unwrap();
    let negative = a.data[0].iter().map(|v| -v).collect();
    Audio::new(vec![a.data[0].clone(), negative])
        .write(&w.join("phase.wav"))
        .unwrap();
    cli(
        w,
        "stems freeze sweep.wav guitar=sweep.wav wide=phase.wav -o frozen",
        0,
    );
    cli(
        w,
        "scene init frozen/stems_manifest.json --stem guitar -o pair.json",
        0,
    );
    d
}

#[test]
fn directional_scene_and_repan() {
    let d = panned_fixture(96043);
    let w = d.path();
    let split = cli(
        w,
        "object split pair.json --object guitar --topology directional_mono -o pan.json",
        0,
    );
    assert_eq!(split["object_tracks"], 3);
    assert_eq!(split["directional_mono"]["eligible"], true);
    let detected = &split["scene"]["objects"][0]["source_pan"];
    assert!(detected["initial_x"].as_f64().unwrap() < -0.5);
    assert_eq!(detected["follow"], true);
    let ramps = detected["ramps"].as_array().unwrap();
    assert!(ramps.last().unwrap()["x"].as_f64().unwrap() > 0.7);
    cli(w, "scene validate pan.json", 0);
    let read = |name: &str| {
        let p = w.join(name);
        let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
        let m = s.resolve(&p, None).unwrap();
        let mix = mr_engine::mix::mix(&s, &m, None).unwrap();
        (s, mix)
    };
    let (s, mix) = read("pan.json");
    let receipt = mr_engine::adm::write(&s, &mix, &w.join("pan.wav"), -6., None).unwrap();
    assert_eq!(receipt["updates"], ramps.len());
    assert_eq!(
        receipt["objects"],
        json!(["Residual L", "Residual R", "guitar M"])
    );
    let stats = &mix.report["directional_mono"]["guitar"];
    assert!(stats["mono_energy_fraction"].as_f64().unwrap() > 0.95);
    assert!(stats["residual_energy_fraction"].as_f64().unwrap() > 0.01);
    assert_eq!(
        cli(w, "analyze pan.json --work-dir .", 0)["processing"],
        mix.report
    );
    cli(w, "object solo pan.json --object front -o front.json", 0);
    let (_, front) = read("front.json");
    assert_eq!(front.objects.data[..2], mix.objects.data[..2]);
    assert!(front.objects.data[2].iter().all(|&v| v == 0.));
    cli(w, "object solo pan.json --object guitar -o guitar.json", 0);
    let (_, guitar) = read("guitar.json");
    assert_eq!(guitar.objects.data[2], mix.objects.data[2]);
    assert!(guitar.objects.data[..2].iter().flatten().all(|&v| v == 0.));

    // Independently fold down the emitted scene trajectory, including front
    // residue from the decomposition and the low-frequency return.
    let a = Audio::read(&w.join("sweep.wav")).unwrap();
    let track = &s.tracks()[2];
    let mut error = 0f64;
    for t in 0..s.frames {
        let mut x = track.position[0];
        for e in &track.events {
            if t < e.sample {
                break;
            }
            let u = ((t - e.sample) as f64 / e.ramp as f64).min(1.);
            x += (e.position[0] - x) * u;
        }
        let (r, l) = ((x + 1.) * TAU / 8.).sin_cos();
        for (ch, gain) in [l, r].into_iter().enumerate() {
            let y = f64::from(mix.objects.data[ch][t]) + f64::from(mix.objects.data[2][t]) * gain;
            error = error.max((f64::from(a.data[ch][t]) - y).abs());
        }
    }
    assert!(error < 1e-6, "stereo reference error {error}");
    cli(
        w,
        "object set pan.json --object guitar --xyz=-0.8,1,0 -o flip.json",
        2,
    );
    cli(
        w,
        "object set pan.json --object guitar --xyz=0.6,0.9,0.2 -o fixed.json",
        0,
    );
    let (fixed, relocated) = read("fixed.json");
    assert_eq!(mix.objects.data, relocated.objects.data);
    assert_eq!(fixed.tracks()[2].position, [0.6, 0.9, 0.2]);
    assert!(fixed.tracks()[2].events.is_empty());
    cli(
        w,
        "object move fixed.json --object guitar --xyz=0.8,1,0 --at 0.5 -o moved.json",
        0,
    );
    let (moved, after) = read("moved.json");
    assert_eq!(moved.tracks()[2].events.len(), 1);
    assert_eq!(after.objects.data, mix.objects.data);
    let pair = cli(
        w,
        "object set fixed.json --object guitar --topology stereo_pair -o back.json",
        0,
    );
    assert!(pair["scene"]["objects"][0].get("source_pan").is_none());
}

#[test]
fn directional_eligibility_and_metadata_guards() {
    let d = panned_fixture(48007);
    let w = d.path();
    let bad = cli(
        w,
        "object add pair.json --object wide --topology directional_mono -o bad.json",
        2,
    );
    assert!(bad["message"].as_str().unwrap().contains("stereo_pair"));
    assert!(!w.join("bad.json").exists());
    cli(
        w,
        "scene init frozen/stems_manifest.json --empty -o empty.json",
        0,
    );
    let accepted = cli(
        w,
        "object add empty.json --stem guitar --topology directional_mono -o auto.json",
        0,
    );
    for (i, (key, value)) in [
        ("sample", json!(513)),
        ("ramp", json!(0)),
        ("x", json!(-1.1)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut s = accepted["scene"].clone();
        s["objects"][0]["source_pan"]["ramps"][0][key] = value;
        let file = format!("invalid{i}.json");
        io::save(&w.join(&file), &s).unwrap();
        cli(w, &format!("scene validate {file}"), 2);
    }
}

fn spectral_fixture(n: usize) -> io::TempDir {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    let (l, r) = (0..n)
        .map(|i| {
            let mut stereo = [0f32; 2];
            for (x, bin) in [(-0.7, 32.), (0., 71.), (0.55, 128.)] {
                let (r, l) = ((1. + x) * TAU / 8.).sin_cos();
                let v = 0.12 * (TAU * bin * i as f64 / 4096.).cos();
                stereo[0] += (v * l) as f32;
                stereo[1] += (v * r) as f32;
            }
            // An extra anti-phase tone should remain in the front return.
            let side = 0.045 * (TAU * 195. * i as f64 / 4096.).sin() as f32;
            (stereo[0] + side, stereo[1] - side)
        })
        .unzip();
    Audio::new(vec![l, r]).write(&w.join("three.wav")).unwrap();
    cli(w, "stems freeze three.wav trio=three.wav -o frozen", 0);
    cli(
        w,
        "scene init frozen/stems_manifest.json --empty -o base.json",
        0,
    );
    d
}

#[test]
fn spectral_scene_independent_components_and_residual() {
    let d = spectral_fixture(96367);
    let w = d.path();
    let split = cli(
        w,
        "object add base.json --object trio --topology directional_split -o split.json",
        0,
    );
    assert_eq!(split["object_tracks"], 5);
    assert_eq!(
        split["directional_split"]["components"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        split["directional_split"]["bucket_energy_fractions"]
            .as_array()
            .unwrap()
            .len(),
        41
    );
    let read = |name: &str| {
        let p = w.join(name);
        let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
        let m = s.resolve(&p, None).unwrap();
        let mix = mr_engine::mix::mix(&s, &m, None).unwrap();
        (s, mix)
    };
    let (s, mix) = read("split.json");
    let a = Audio::read(&w.join("three.wav")).unwrap();
    let tracks = s.tracks();
    let report = &mix.report["directional_split"]["trio"];
    assert!(report["max_reconstruction_error"].as_f64().unwrap() < 1e-6);
    assert!(report["residual_energy_fraction"].as_f64().unwrap() > 0.05);
    assert_eq!(
        cli(w, "analyze split.json --work-dir .", 0)["processing"],
        mix.report
    );
    assert_eq!(
        cli(w, "analyze split.json --work-dir .", 0)["processing"],
        mix.report
    );
    let mut ref_lr = mix.objects.data[..2].to_vec();
    for (i, t) in tracks.iter().skip(2).enumerate() {
        assert_eq!(t.name, format!("trio:{}", i + 1));
        assert!(t.events.is_empty());
        let (r, l) = ((1. + t.position[0]) * TAU / 8.).sin_cos();
        for (ch, g) in ref_lr.iter_mut().zip([l, r]) {
            for (v, y) in ch.iter_mut().zip(&mix.objects.data[i + 2]) {
                *v += g as f32 * y;
            }
        }
    }
    for (x, y) in ref_lr.iter().flatten().zip(a.data.iter().flatten()) {
        assert!((x - y).abs() < 1e-6);
    }
    cli(
        w,
        "object set split.json --object trio:2 --xyz=0,0.9,0.7 --size 0.25 --gain-db -6 -o placed.json",
        0,
    );
    let (placed, level) = read("placed.json");
    assert_eq!(placed.tracks()[3].position, [0., 0.9, 0.7]);
    assert_eq!(placed.tracks()[3].size, 0.25);
    assert_eq!(level.objects.data[..3], mix.objects.data[..3]);
    assert_eq!(level.objects.data[4], mix.objects.data[4]);
    for (&v, &u) in level.objects.data[3].iter().zip(&mix.objects.data[3]) {
        assert!((v - u * 10f32.powf(-0.3)).abs() < 1e-6);
    }
    cli(
        w,
        "object move placed.json --object trio:1 --xyz=-0.85,0.9,0.4 --at 0.4 -o first.json",
        0,
    );
    cli(
        w,
        "object move first.json --object trio:3 --xyz=0.75,1,0.3 --at 0.4 -o both.json",
        0,
    );
    let (both, moved) = read("both.json");
    assert_eq!(level.objects.data, moved.objects.data);
    let receipt = mr_engine::adm::write(&both, &moved, &w.join("both.wav"), -6., None).unwrap();
    assert_eq!(receipt["updates"], 2);
    cli(
        w,
        "object set both.json --object trio --topology stereo_pair -o overwrite.json",
        2,
    );
    cli(w, "object solo split.json --object trio:2 -o solo.json", 0);
    cli(w, "object mute split.json --object trio:2 -o mute.json", 0);
    let (_, solo) = read("solo.json");
    let (_, mute) = read("mute.json");
    for i in 0..5 {
        let (audible, quiet) = if i == 3 {
            (&solo, &mute)
        } else {
            (&mute, &solo)
        };
        assert_eq!(audible.objects.data[i], mix.objects.data[i]);
        assert!(quiet.objects.data[i].iter().all(|v| *v == 0.));
    }
    cli(
        w,
        "object set split.json --object trio:4 --gain-db 4 -o bad.json",
        2,
    );
    cli(
        w,
        "object set split.json --object trio:1 --xyz=1,1,0 -o bad.json",
        2,
    );
    cli(
        w,
        "object set split.json --object trio:1 --xyz=1,1,0 --allow-lr-flip -o flipped.json",
        0,
    );
    cli(
        w,
        "object set flipped.json --object trio:3 --xyz=-1,1,0 -o bad.json",
        2,
    );
    cli(w, "object solo split.json --object trio:0 -o bad.json", 2);
    cli(
        w,
        "object remove solo.json --object trio -o removed.json",
        0,
    );
    let cleared = cli(
        w,
        "object set split.json --object trio --topology stereo_pair -o pair.json",
        0,
    );
    assert!(cleared["scene"]["objects"][0].get("components").is_none());
}

#[test]
fn spectral_topology_guards() {
    let d = panned_fixture(96253);
    let w = d.path();
    cli(
        w,
        "object add pair.json --stem wide --topology directional_split -o bad.json",
        2,
    );
    let v = cli(
        w,
        "object set pair.json --object guitar --topology directional_split -o tracked.json",
        0,
    );
    let p = &v["scene"]["objects"][0]["components"];
    assert_eq!(p.as_array().unwrap().len(), 1);
    assert!(p[0]["source_pan"]["ramps"].as_array().unwrap().len() > 1);
    let mut bad = v["scene"].clone();
    bad["objects"][0]["components"][0]["source_pan"]["ramps"][0]["sample"] = json!(513);
    io::save(&w.join("timing.json"), &bad).unwrap();
    cli(w, "scene validate timing.json", 2);
    let mut bad = v["scene"].clone();
    bad["objects"][0]["components"] = json!(vec![p[0].clone(); 4]);
    bad["objects"][0]["positions"] = json!(vec![bad["objects"][0]["positions"][0].clone(); 4]);
    io::save(&w.join("many.json"), &bad).unwrap();
    cli(w, "scene validate many.json", 2);
    assert!(!w.join("bad.json").exists());
}

#[test]
#[ignore = "uses local mradm, mfadm, mdrmeter and personal HRIR resources"]
fn spectral_render_and_replay() {
    let d = spectral_fixture(144017);
    let w = d.path();
    cli(w, "object add base.json --object trio -o pair.json", 0);
    let split = cli(
        w,
        "object split pair.json --object trio --topology directional_split -o split.json",
        0,
    );
    let info = cli(w, "stems analyze frozen --stem trio", 0);
    assert_eq!(
        split["directional_split"],
        info["stems"][0]["metrics"]["directional_split"]
    );
    cli(
        w,
        "object move split.json --object trio:2 --xyz=0,1,0.7 --at 1 -o final.json",
        0,
    );
    check_release(w);
    cli(
        w,
        "preview final.json --solo trio:1 --renderer triple-balance -o left.wav",
        0,
    );
    let a = Audio::read(&w.join("left.wav")).unwrap();
    assert!(mr_analysis::power(&a.data[0]) > mr_analysis::power(&a.data[1]));
}

// A fresh export followed by a replay would not catch changes in both paths.
// Reference digests below come from 9d5cda5 on the pinned numerical platform.
#[test]
fn legacy_gain_and_dsp_baseline() {
    let dir = spectral_fixture(32401);
    let w = dir.path();
    let mut from = "base.json".to_owned();
    for (i, cmd) in [
        "object add --object trio --topology directional_split",
        "dsp dynamic-eq --object trio --threshold=-34 --gain-db=-3 --frequency 390",
        "dsp expander --object trio --threshold=-18 --sidechain trio",
        "dsp saturation --object trio --amount 5",
        "lfe send --stem trio --send-db=-8",
        "master limit",
    ]
    .iter()
    .enumerate()
    {
        let to = format!("stage-{i}.json");
        cli(w, &format!("{cmd} {from} -o {to}"), 0);
        from = to;
    }
    let p = w.join(from);
    let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
    let m = s.resolve(&p, None).unwrap();
    let mut record =
        json!({"db":-3.0,"attack":240,"release":3840,"blocks":[[48,1.5],[384,2.0],[32400,0.5]]});
    let g: mr_qc::Gain = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(serde_json::to_value(&g).unwrap(), record);
    let (receipt, report) = mr_qc::write_exact(&s, &m, &g, &w.join("legacy.adm.wav")).unwrap();
    let digests = [
        s.hash().unwrap(),
        io::identity(&report).unwrap(),
        receipt["pcm_sha256"].as_str().unwrap().to_owned(),
        receipt["adm_sha256"].as_str().unwrap().to_owned(),
    ];
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        // The frozen 16 kHz analysis bin differs in the last decimal places
        // between the pinned debug and release builds. Only the scene digest
        // includes this manifest. DSP, PCM and ADM must match across profiles.
        let scene_digest = if cfg!(debug_assertions) {
            "5de3f3f2a850feaa4971f58c21f52408401134641a789be0765af66e60d6cb12"
        } else {
            "3f2bcba49b27d097fda6fc5b7cd07a5a7c4aece5fc742cba4e56a923d3db4d40"
        };
        assert_eq!(
            digests,
            [
                scene_digest,
                "37cf77f9b5cb2e6d6d5acb8c34dc3b034d39b4bfb424e1c99a9f748c372bf27b",
                "d8cbb7095aa545c793f952a128f3f18e65262e22f75fb208c7cefc125739dfb2",
                "e1f0af11de151f80dc0e0f27b4d5c249ee6bc0a1d057e67e23966529ea8090a2"
            ]
        );
    }
    record["blocks"][1][0] = json!(49);
    assert!(
        serde_json::from_value::<mr_qc::Gain>(record)
            .unwrap()
            .envelope(&s)
            .is_err()
    );
}

#[test]
#[ignore = "uses local mradm and personal HRIR resources"]
fn calibrated_render_clocks() {
    let d = spectral_fixture(32768);
    let s: mr_spec::scene::Scene = io::load(&d.path().join("base.json")).unwrap();
    let monitor =
        mr_render::Monitor::resolve(&mr_spec::Request::default(), &mr_render::REQUIRED).unwrap();
    let clocks = mr_qc::timing::calibrate(&s, &monitor, d.path()).unwrap();
    eprintln!("{clocks:?}");
    for path in mr_render::REQUIRED {
        assert!(clocks.delays[path].iter().any(Option::is_some));
    }
}

// A deterministic renderer exercises failures that a real installation
// cannot reliably provoke: persistent overshoot and a failed second pass.
#[cfg(unix)]
#[test]
fn compile_jobs_and_probe_transaction() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let d = fixture(48013);
    let w = d.path();
    let script = w.join("mradm");
    fs::write(
        &script,
        r#"#!/bin/sh
set -eu
if [ "$1" = room-check ]; then exit 0; fi
case "$3" in
  */probe.adm.wav) ;;
  *)
    case "$TEST_CASE" in
      error) exit 31 ;;
      race) printf original > race.json ;;
      loud) if [ "$7" = ear ]; then cp loud.wav "$5"; exit 0; fi ;;
    esac ;;
esac
case "$7" in
  *binaural) cp source.wav "$5" ;;
  *) cp bed.wav "$5" ;;
esac
"#,
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    io::save(
        &w.join("room.json"),
        &json!({"sample_rate":48000,"assets":{}}),
    )?;
    fs::write(w.join("test.hrir"), b"mock")?;
    fs::write(w.join("test.sofa"), b"mock")?;
    let mut bed = Audio::new(vec![vec![0.; 48013]; 12]);
    bed.mask = Some(0x2d63f);
    bed.data[0] = Audio::read(&w.join("source.wav"))?.data.remove(0);
    bed.write(&w.join("bed.wav"))?;
    bed.data[0][100] = 1.;
    bed.write(&w.join("loud.wav"))?;
    let invoke = |args: &str, case: &str, code: i32| -> anyhow::Result<Value> {
        let output = Command::new(env!("CARGO_BIN_EXE_mremix"))
            .current_dir(w)
            .env("MREMIX_WORK_DIR", w)
            .env("MREMIX_MRADM", &script)
            .env_remove("MREMIX_PROFILE")
            .env("TEST_CASE", case)
            .args(args.split_whitespace())
            .args([
                "--offline",
                "--json",
                "--room",
                "room.json",
                "--room-hrir",
                "test.hrir",
                "--sofa",
                "test.sofa",
            ])
            .output()?;
        let v: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(output.status.code(), Some(code), "{args}: {v}");
        Ok(v)
    };
    let dry = invoke(
        "compile scene.json --dry-run --probe-report dry.json",
        "",
        0,
    )?;
    assert_eq!(dry["dry_run"], true);
    assert!(!w.join("dry.json").exists());
    invoke("compile scene.json --jobs 0 -o bad.wav", "", 2)?;
    let pre = invoke("master analyze scene.json --jobs 1", "", 0)?;
    let mut previous = None;
    for jobs in [1, 2, 4] {
        let build = invoke(
            &format!(
                "compile scene.json --jobs {jobs} -o result{jobs}.wav --probe-report p{jobs}.json"
            ),
            "loud",
            1,
        )?;
        assert_eq!(build["status"], "candidate_failed");
        assert_eq!(io::json(&w.join(format!("p{jobs}.json")))?, pre);
        assert_ne!(build["gain"], pre["gain"]);
        assert_eq!(
            build,
            io::json(&w.join(format!("result{jobs}.build.json")))?
        );
        if let Some(ref serial) = previous {
            assert_eq!(serial, &build);
        }
        previous = Some(build);
    }
    for case in ["error", "race"] {
        invoke(
            &format!(
                "compile scene.json --jobs 2 -o candidate.wav --report {case}.json --probe-report probe.json"
            ),
            case,
            2,
        )?;
        assert!(!w.join("candidate.wav").exists() && !w.join("probe.json").exists());
    }
    assert_eq!(fs::read(w.join("race.json"))?, b"original");
    assert!(!w.join("error.json").exists());
    assert!(
        !fs::read_dir(w)?
            .flatten()
            .any(|f| f.file_name().to_string_lossy().starts_with(".mremix-"))
    );
    Ok(())
}

#[test]
fn probe_report_destinations_are_exclusive() -> anyhow::Result<()> {
    let d = fixture(8192);
    let w = d.path();
    for args in [
        "--probe-report ./out.wav",
        "--probe-report ./out.build.json",
        "--report build.json --probe-report ./build.json",
        "--probe-report source.wav",
    ] {
        let v = cli(
            w,
            &format!("compile scene.json -o out.wav {args} --dry-run"),
            2,
        );
        assert!(
            v["message"]
                .as_str()
                .is_some_and(|s| s.contains("conflicting output") || s.contains("overwrite"))
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_mremix"))
        .current_dir(w)
        .env("MREMIX_WORK_DIR", w)
        .env("MREMIX_PROFILE", "./probe.json")
        .args([
            "compile",
            "scene.json",
            "-o",
            "out.wav",
            "--probe-report",
            "probe.json",
            "--json",
        ])
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    for name in ["out.wav", "out.build.json", "probe.json", "build.json"] {
        assert!(!w.join(name).exists());
    }
    Ok(())
}

#[test]
#[ignore = "uses local rendering resources"]
fn timed_master_peaks() {
    let d = fixture(48013);
    let v = cli(
        d.path(),
        "master analyze scene.json --peak-hotspots 3 --ceiling -35",
        0,
    );
    let paths = &v["measurements"]["peak_hotspots"]["paths"];
    for path in [
        "adm",
        "triple-balance",
        "ear",
        "room-binaural",
        "saf-binaural",
    ] {
        let list = paths[path].as_array().unwrap();
        assert!(!list.is_empty() && list.len() <= 3);
        assert!(list[0]["excess_db"].as_f64().unwrap() > 0.);
    }
    let event = &paths["adm"][0];
    assert_eq!(event["source"]["sample"], event["sample"]);
    assert!(event["object_contributions"].as_array().unwrap().len() > 2);
    assert!(event["beat"].is_number());
}

#[test]
fn limiter_modes_and_replay_guards() {
    let d = fixture(32001);
    let w = d.path();
    cli(w, "master limit scene.json --release-ms 120 -o bad.json", 2);
    cli(
        w,
        "master limit scene.json --mode render_aware_tp --fast-release-ms 200 --release-ms 50 -o bad.json",
        2,
    );
    cli(
        w,
        "master limit scene.json --mode render_aware_tp --fast-release-ms 20 --release-ms 160 -o tp.json",
        0,
    );
    let s: mr_spec::scene::Scene = io::load(&w.join("tp.json")).unwrap();
    cli(
        w,
        "compile tp.json --dry-run --peak-hotspots 0 -o bad.wav",
        2,
    );
    let mut g = mr_qc::Gain::fixed(0.);
    assert!(g.envelope(&s).is_err());
    g.mode = Some("render_aware_tp".into());
    g.fast_release = Some(960);
    g.attack = 240;
    g.release = 7680;
    g.blocks = vec![(0, 1.)];
    assert!(g.envelope(&s).unwrap().is_some());
    g.blocks.push((49, 1.));
    assert!(g.envelope(&s).is_err());
    assert_eq!(s.mastering.peak_limit(), -1.2);
    cli(w, "master limit tp.json --off -o off.json", 0);
    assert_eq!(
        io::json(&w.join("off.json")).unwrap()["mastering"],
        io::json(&w.join("scene.json")).unwrap()["mastering"]
    );
}

#[test]
fn master_clipping_preserves_lfe_silence() {
    let dir = fixture(48000);
    let p = dir.path().join("scene.json");
    let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
    let m = s.resolve(&p, None).unwrap();
    s.low_end.trim_db = 42.;
    s.low_end.sends[0].db = Some(0.);
    s.low_end.silent = vec![[24220, 28020]];
    s.mastering.limiter = true;
    s.mastering.soft_clip_db = Some(6.);
    s.mastering.clip_threshold_db = Some(-60.);
    s.mastering.clip_knee_db = Some(0.);

    let mut mix = mr_engine::mix::mix(&s, &m, None).unwrap();
    let [lo, hi] = s.low_end.silent[0];
    let mut unmasked = mix.lfe.clone();
    mr_dsp::clip::soft_clip(&mut unmasked, -60., 0., 6.).unwrap();
    assert!(unmasked[lo..hi].iter().any(|&v| v != 0.));
    mr_qc::prepare_master(&s, &mut mix).unwrap();
    assert!(mix.lfe[lo..hi].iter().all(|&v| v == 0.));
    assert_eq!(mix.lfe[..lo], unmasked[..lo]);
    assert_eq!(mix.lfe[hi..], unmasked[hi..]);

    let mut g = mr_qc::Gain::fixed(-24.);
    g.soft_clip_threshold = s.mastering.clip_threshold();
    let output = dir.path().join("master.wav");
    mr_qc::write_exact(&s, &m, &g, &output).unwrap();
    let adm = Audio::read(&output).unwrap();
    assert!(adm.data[3][lo..hi].iter().all(|&v| v == 0.));
    assert!(adm.data[3][..lo].iter().any(|&v| v != 0.));
}

#[test]
#[ignore = "uses local rendering resources"]
fn rendered_peak_replays_offline() {
    let d = fixture(96013);
    let w = d.path();
    cli(
        w,
        "master limit scene.json --mode render_aware_tp --max-reduction 4 --soft-clip-db 1.5 --clip-threshold-db -20 -o tp.json",
        0,
    );
    let build = cli(w, "compile tp.json --ceiling=-16 -o limited.adm.wav", 0);
    assert!(build["attempts"].as_array().unwrap().len() <= 4);
    assert!(
        build["attempts"].as_array().unwrap().last().unwrap()["measurement"]["max_dbtp"]
            .as_f64()
            .unwrap()
            <= -16.
    );
    assert!(!build["gain"]["blocks"].as_array().unwrap().is_empty());
    let qc = cli(w, "qc limited.adm.wav -o qc.json", 0);
    assert_eq!(qc["status"], "passed");
    cli(
        w,
        "recipe export limited.adm.wav --qc-report qc.json -o recipe.json",
        0,
    );
    cli(w, "run recipe.json --until master -o mastered.wav", 0);
    cli(w, "run recipe.json -o copy.wav", 0);
    assert_eq!(
        io::hash(w.join("copy.wav")).unwrap(),
        io::hash(w.join("limited.adm.wav")).unwrap()
    );
}

#[test]
fn master_side_only_touches_physical_pairs() {
    let d = spectral_fixture(32401);
    let w = d.path();
    cli(
        w,
        "object add base.json --object trio --topology directional_split -o split.json",
        0,
    );
    cli(
        w,
        "master eq split.json --channel-mode side --gain-db -8 --frequency 2290 -o side.json",
        0,
    );
    let read = |file: &str, cache| {
        let p = w.join(file);
        let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
        let m = s.resolve(&p, None).unwrap();
        mr_engine::mix::mix(&s, &m, cache).unwrap()
    };
    let dry = read("split.json", None);
    let wet = read("side.json", Some(w));
    assert_eq!(wet.objects.data, read("side.json", Some(w)).objects.data);
    assert_eq!(wet.objects.data, read("side.json", None).objects.data);
    assert_ne!(wet.objects.data[0], dry.objects.data[0]);
    assert_eq!(wet.objects.data[2..], dry.objects.data[2..]);
    assert_eq!(
        wet.report["dsp"][0]["channels"]["skipped"],
        json!(["trio:1", "trio:2", "trio:3"])
    );
    for i in 0..32401 {
        assert!(
            (wet.objects.data[0][i] + wet.objects.data[1][i]
                - dry.objects.data[0][i]
                - dry.objects.data[1][i])
                .abs()
                < 1e-6
        );
    }
    cli(
        w,
        "dsp eq split.json --bus lfe --channel-mode left -o bad.json",
        2,
    );
}

#[test]
fn linear_eq_compensation_and_cache() {
    let d = fixture(32001);
    let w = d.path();
    for args in [
        "--filter allpass --phase linear",
        "--phase linear --taps 66",
        "--slope 36 --filter lowpass",
        "--slope 24 --filter peak",
    ] {
        cli(w, &format!("master eq scene.json {args} -o bad.json"), 2);
    }
    cli(
        w,
        "dsp eq scene.json --object vocal --filter lowpass --frequency 4000 --phase linear --slope 24 --taps 1025 -o fir.json",
        0,
    );
    let a = cli(w, "analyze fir.json --work-dir .", 0);
    assert_eq!(a, cli(w, "analyze fir.json --work-dir .", 0));
    assert_eq!(a, cli(w, "analyze fir.json", 0));
    assert_eq!(a["processing"]["dsp"][0]["latency_samples"], 512);
    let s: mr_spec::scene::Scene = io::load(&w.join("fir.json")).unwrap();
    for (n, at) in [(17, 0), (13, 12), (4097, 1024), (48000, 23671)] {
        let mut x = vec![0.; n];
        x[at] = 1.;
        mr_dsp::process::process(
            48000,
            std::slice::from_mut(&mut x),
            &s.chains["vocal"][0],
            None,
        )
        .unwrap();
        assert_eq!(x.len(), n);
        assert_eq!(
            x.iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap()
                .0,
            at
        );
        if n > 2000 {
            for i in 1..512 {
                assert!((x[at - i] - x[at + i]).abs() < 1e-7);
            }
            assert!((x.iter().sum::<f32>() - 1.).abs() < 1e-4);
        }
    }
}

fn effect(w: &Path, kind: &str, params: &str, file: &str) -> mr_spec::scene::Effect {
    cli(
        w,
        &format!("dsp {kind} scene.json --object vocal {params} -o {file}"),
        0,
    );
    let s: mr_spec::scene::Scene = io::load(&w.join(file)).unwrap();
    s.chains["vocal"][0].clone()
}

#[test]
fn dynamics_filters_only_affect_detector() {
    let d = fixture(48000);
    let w = d.path();
    let mut fx = effect(
        w,
        "compressor",
        "--detector rms --knee-db 0 --threshold -12 --ratio 2 --attack-ms 10 --release-ms 10",
        "rms.json",
    );
    let key = vec![
        (0..48000)
            .map(|i| (TAU * i as f64 / 1200.).sin() as f32)
            .collect(),
    ];
    let run = |fx: &mr_spec::scene::Effect| {
        let mut a = vec![vec![1.; 48000]];
        mr_dsp::process::process(48000, &mut a, fx, Some(&key)).unwrap();
        20. * a[0][24000..].iter().map(|x| x.log10()).sum::<f32>() / 24000.
    };
    assert!((run(&fx) + 4.5).abs() < 0.2);
    fx.detector = Some("peak".into());
    assert!(run(&fx) > -4.3);
    fx.sc_highpass_hz = Some(250.);
    assert!(run(&fx).abs() < 0.01);
    fx.kind = "expander".into();
    assert!(run(&fx) < -18.);
    cli(
        w,
        "dsp compressor scene.json --object vocal --sc-highpass 250 --sc-lowpass 90 -o bad.json",
        2,
    );
}

#[test]
fn parallel_compression_has_no_time_shift() {
    let d = fixture(32001);
    let mut fx = effect(
        d.path(),
        "compressor",
        "--lookahead-ms 10 --auto-release --mix 0.5 --threshold -18 --attack-ms 0.1",
        "parallel.json",
    );
    let mut dry = vec![0.125; 2001];
    dry[0] = 0.25;
    dry[2000] = 0.375;
    let mut key = vec![vec![0.; dry.len()]];
    key[0][1000..1100].fill(1.);
    let run = |fx: &mr_spec::scene::Effect| {
        let mut x = dry.clone();
        mr_dsp::process::process(48000, std::slice::from_mut(&mut x), fx, Some(&key)).unwrap();
        x
    };
    let mixed = run(&fx);
    fx.mix = Some(0.);
    assert_eq!(dry, run(&fx));
    fx.mix = Some(1.);
    let wet = run(&fx);
    assert_eq!(wet.len(), dry.len());
    assert!(wet[550] < 0.05 && wet[480] == dry[480]);
    for (i, &x) in mixed.iter().enumerate() {
        assert!((x - 0.5 * (dry[i] + wet[i])).abs() < 1e-6);
    }
    fx.lookahead_ms = Some(0.);
    assert_eq!(run(&fx)[550], dry[550]);
    fx.ratio = 1.;
    assert_eq!(run(&fx), dry);
}

#[test]
fn auto_release_distinguishes_transients_with_long_attacks() {
    let dir = fixture(32001);
    let mut fx = effect(
        dir.path(),
        "compressor",
        "--attack-ms 50 --release-ms 80 --ratio 3 --auto-release",
        "auto.json",
    );
    let mut key = vec![vec![0.; 60000]];
    key[0][..960].fill(1.);
    key[0][9600..57600].fill(1.);
    let run = |fx: &mr_spec::scene::Effect| {
        let mut lane = vec![0.5; key[0].len()];
        mr_dsp::process::process(48000, std::slice::from_mut(&mut lane), fx, Some(&key)).unwrap();
        lane
    };
    for (kind, threshold) in [("compressor", -35.), ("expander", -1.)] {
        fx.kind = kind.into();
        fx.threshold = threshold;
        for detector in ["peak", "rms"] {
            fx.detector = Some(detector.into());
            for attack in [5., 30., 40., 50.] {
                fx.attack_ms = attack;
                let auto = run(&fx);
                let fixed = run(&mr_spec::scene::Effect {
                    auto_release: None,
                    ..fx.clone()
                });
                assert_eq!(auto[..960], fixed[..960]);
                // Ten ms into release, only the short burst should recover faster.
                if kind == "compressor" {
                    assert!(auto[1440] > fixed[1440] * 1.1);
                } else {
                    assert!(auto[1440] < fixed[1440] * 0.9);
                }
                assert!((auto[58080] - fixed[58080]).abs() < 1e-4);
            }
        }
    }
}

#[test]
fn dsp_replay_keeps_old_algorithms_out_of_new_caches() {
    use mr_engine::mix::{bind_dsp_versions, mix};
    let dir = fixture(48001);
    let w = dir.path();
    cli(
        w,
        "dsp compressor scene.json --object kick --threshold -35 --attack-ms 50 --auto-release -o key.json",
        0,
    );
    cli(
        w,
        "dsp saturation key.json --object vocal --topology tube --amount 8 -o dsp.json",
        0,
    );
    let p = w.join("dsp.json");
    let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
    let m = s.resolve(&p, None).unwrap();
    let current = mix(&s, &m, None).unwrap();
    assert_eq!(current.report["dsp"][0]["dsp_version"], 3);
    assert_eq!(current.report["dsp"][1]["dsp_version"], 3);
    let mut old = s.clone();
    bind_dsp_versions(
        &mut old,
        &json!({"dsp":[{"bus":"kick","index":0},{"bus":"vocal","index":0}]}),
    )
    .unwrap();
    assert_eq!(s.hash().unwrap(), old.hash().unwrap());
    let legacy = mix(&old, &m, Some(w)).unwrap();
    assert!(legacy.report["dsp"][0].get("dsp_version").is_none());
    assert!(legacy.report["dsp"][1].get("dsp_version").is_none());
    assert!(legacy.objects.data[2] != current.objects.data[2]);
    assert!(legacy.objects.data[4] != current.objects.data[4]);
    bind_dsp_versions(&mut s, &current.report).unwrap();
    assert_eq!(mix(&s, &m, Some(w)).unwrap().report, current.report);
    assert_eq!(mix(&old, &m, Some(w)).unwrap().report, legacy.report);
    let bad = json!({"dsp":[{"bus":"kick","index":0,"dsp_version":99}]});
    assert!(bind_dsp_versions(&mut s, &bad).is_err());
}

#[test]
fn svf_respects_ratio_direction_and_range() {
    let d = fixture(32001);
    let mut fx = effect(
        d.path(),
        "dynamic-eq",
        "--engine svf --frequency 1000 --ratio 1 --max-range-db 4 --threshold -18 --direction down",
        "dyn.json",
    );
    let x: Vec<f32> = (0..24000)
        .map(|i| (TAU * i as f64 / 48.).sin() as f32 * 0.5)
        .collect();
    let run = |fx: &mr_spec::scene::Effect| {
        let mut y = x.clone();
        mr_dsp::process::process(48000, std::slice::from_mut(&mut y), fx, None).unwrap();
        10. * (mr_analysis::power(&y[19200..]) / mr_analysis::power(&x[19200..])).log10()
    };
    assert!(run(&fx).abs() < 1e-6);
    fx.ratio = 1.25;
    assert!((-3.0..-1.).contains(&run(&fx)));
    fx.ratio = 10.;
    assert!((run(&fx) + 4.).abs() < 0.05);
    fx.direction = Some("up".into());
    fx.threshold = 0.;
    assert!((run(&fx) - 4.).abs() < 0.05);
    fx.q = 100.;
    fx.attack_ms = 0.01;
    assert!(run(&fx).is_finite());
}

#[test]
fn deesser_delta_is_audition_only() {
    let d = fixture(32001);
    let w = d.path();
    effect(
        w,
        "deesser",
        "--mode wideband_shelf --frequency 600 --threshold -40 --amount 6",
        "deess.json",
    );
    let path = w.join("deess.json");
    let mut s: mr_spec::scene::Scene = io::load(&path).unwrap();
    let m = s.resolve(&path, None).unwrap();
    let hear = |s: &mr_spec::scene::Scene| mr_engine::mix::mix(s, &m, None).unwrap().objects.data;
    let wet = hear(&s);
    let hash = s.hash().unwrap();
    s.delta_audition = Some(("vocal".into(), 0));
    assert_eq!(hash, s.hash().unwrap());
    let delta = hear(&s);
    s.chains.get_mut("vocal").unwrap()[0].bypass = true;
    assert!(hear(&s)[4].iter().all(|x| *x == 0.));
    s.delta_audition = None;
    let dry = hear(&s);
    assert!(mr_analysis::power(&delta[4]) > 1e-6);
    for i in 0..s.frames {
        assert!((wet[4][i] + delta[4][i] - dry[4][i]).abs() < 1e-6);
    }
    cli(w, "compile deess.json --delta-audition 0 -o bad.wav", 2);
}

#[test]
fn tube_preserves_small_signals_and_low_drive() {
    let dir = fixture(32001);
    let mut fx = effect(
        dir.path(),
        "saturation",
        "--topology tube --amount -160",
        "tube.json",
    );
    for (drive, amplitude) in [(-160., 0.25f32), (-120., 0.25), (-100., 0.25), (12., 1e-9)] {
        fx.amount = drive;
        let dry: Vec<_> = (0..9600)
            .map(|i| amplitude * (TAU * i as f64 / 48.).sin() as f32)
            .collect();
        let mut wet = dry.clone();
        mr_dsp::process::process(48000, std::slice::from_mut(&mut wet), &fx, None).unwrap();
        let error = wet
            .iter()
            .zip(dry)
            .map(|(v, x)| (v - x).abs())
            .fold(0f32, f32::max);
        assert!(error < 1e-5 * amplitude, "drive {drive}, error {error}");
    }
}

#[test]
fn saturation_is_band_limited_and_matches_level() {
    let d = fixture(32001);
    let mut fx = effect(
        d.path(),
        "saturation",
        "--topology tube --amount 14 --mix 0.8 --match-level",
        "tube.json",
    );
    let x: Vec<f32> = (0..24000)
        .map(|i| 0.6 * (TAU * i as f64 / 48.).sin() as f32)
        .collect();
    let run = |fx: &mr_spec::scene::Effect, mut y: Vec<f32>| {
        mr_dsp::process::process(48000, std::slice::from_mut(&mut y), fx, None).unwrap();
        y
    };
    for topo in ["tube", "tape", "soft_clip", "tanh"] {
        fx.topology = Some(topo.into());
        let y = run(&fx, x.clone());
        assert_ne!(y, x);
        assert!((mr_analysis::power(&y) - mr_analysis::power(&x)).abs() < 1e-6);
        assert!(run(&fx, vec![0.; 100]).iter().all(|v| *v == 0.));
        if topo == "tube" {
            let dc = y[12000..].iter().sum::<f32>() / 12000.;
            assert!(dc.abs() < 0.001);
            let even = &y[12000..12048];
            assert!((even[12] + even[36]).abs() > 0.01);
        }
    }
    fx.mix = Some(0.);
    assert_eq!(run(&fx, x.clone()), x);
    fx.mix = Some(1.);
    fx.match_level = None;
    fx.band_low_hz = Some(8000.);
    let y = run(&fx, x.clone());
    assert!((2000..22000).all(|i| (x[i] - y[i]).abs() < 1e-4));
}

#[test]
fn bypassed_post_dsp_does_not_change_group_detection() {
    let dir = fixture(48001);
    let w = dir.path();
    for cmd in [
        "route scene.json --object kick --group pair -o a.json",
        "route a.json --object vocal --group pair -o b.json",
        "dsp compressor b.json --bus pair --threshold -36 --ratio 4 -o dry.json",
        "dsp compressor dry.json --object kick --sidechain vocal --sidechain-tap post_dsp -o key.json",
        "dsp chain key.json --object kick --index 0 --action bypass -o bypass.json",
        "dsp compressor dry.json --bus master --sidechain pair --sidechain-tap post_dsp -o group.json",
        "dsp chain group.json --bus master --index 0 --action bypass -o bypass-group.json",
        "dsp compressor dry.json --bus lfe --sidechain pair --sidechain-tap post_dsp -o sub.json",
        "lfe send sub.json --off -o no-sub.json",
    ] {
        cli(w, cmd, 0);
    }
    let render = |name: &str, solo: bool| {
        let p = w.join(name);
        let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
        let m = s.resolve(&p, None).unwrap();
        if solo {
            s.solo = Some("kick".into());
        } else {
            s.muted.push("vocal".into());
        }
        mr_engine::mix::mix(&s, &m, None).unwrap().objects.data
    };
    for solo in [true, false] {
        let expected = render("dry.json", solo);
        assert!(expected != render("key.json", solo));
        assert!(expected == render("bypass.json", solo));
        assert!(expected == render("bypass-group.json", solo));
        assert!(expected == render("no-sub.json", solo));
    }
}

#[test]
fn post_dsp_sidechain_survives_audition_and_follows_automation() {
    let d = fixture(48001);
    let w = d.path();
    for args in [
        "route scene.json --object kick --group band -o grouped.json",
        "route grouped.json --object vocal --group band -o pair.json",
        "dsp compressor pair.json --bus band --threshold=-24 -o linked.json",
        "dsp compressor linked.json --object kick --sidechain vocal --sidechain-tap post_dsp --threshold=-34 --ratio 4 -o key.json",
        "object solo key.json --object kick -o solo.json",
        "object mute key.json --object vocal -o mute.json",
        "automation key.json --object vocal --sample 0 --off --ramp-samples 0 -o off.json",
        "dsp compressor key.json --bus master --sidechain band --sidechain-tap post_dsp -o master.json",
    ] {
        cli(w, args, 0);
    }
    let read = |name: &str, cache| {
        let p = w.join(name);
        let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
        let m = s.resolve(&p, None).unwrap();
        mr_engine::mix::mix(&s, &m, cache).unwrap()
    };
    let full = read("key.json", Some(w));
    assert_eq!(full.report["dsp"][0]["bus"], "kick");
    assert_eq!(full.objects.data, read("key.json", None).objects.data);
    for name in ["solo.json", "mute.json"] {
        let y = read(name, None);
        assert_eq!(full.objects.data[2], y.objects.data[2]);
        assert!(y.objects.data[4..].iter().flatten().all(|v| *v == 0.));
    }
    let off = read("off.json", Some(w));
    assert_eq!(off.objects.data, read("off.json", None).objects.data);
    assert!(
        mr_analysis::power(&off.objects.data[2]) > mr_analysis::power(&full.objects.data[2]) * 2.
    );
    assert_eq!(
        read("master.json", None).objects.data,
        read("master.json", Some(w)).objects.data
    );
    for key in ["band", "kick", "vocal:1", "missing"] {
        cli(
            w,
            &format!(
                "dsp compressor key.json --object kick --sidechain {key} --sidechain-tap post_dsp -o bad.json"
            ),
            2,
        );
    }
    cli(
        w,
        "dsp compressor key.json --object vocal --sidechain kick --sidechain-tap post_dsp -o bad.json",
        2,
    );
    cli(w, "object remove key.json --object vocal -o bad.json", 2);
    assert!(!w.join("bad.json").exists());
}

fn p0_scene(w: &Path) {
    for cmd in [
        "object split scene.json --object vocal --topology directional_split -o split.json",
        "route split.json --object kick --group rhythm -o routed.json",
        "dsp eq routed.json --bus rhythm --filter lowpass --slope 24 --phase linear --frequency 18000 -o linear.json",
        "dsp compressor linear.json --object vocal --sidechain rhythm --sidechain-tap post_dsp --sc-highpass 45 --detector rms --knee-db 4 --mix 0.7 --lookahead-ms 3 --auto-release --threshold -25 -o duck.json",
        "dsp dynamic-eq duck.json --object vocal --engine svf --direction down --max-range-db 3 --threshold -22 --frequency 620 --channel-mode mid -o eq.json",
        "dsp deesser eq.json --object vocal --mode wideband_shelf --frequency 650 --threshold -35 -o deess.json",
        "dsp saturation deess.json --object vocal --topology tube --band-low-hz 200 --mix 0.2 --match-level -o tube.json",
        "master eq tube.json --filter tilt --gain-db 1.5 --channel-mode side -o tonal.json",
        "master limit tonal.json --mode render_aware_tp --fast-release-ms 20 --release-ms 170 --soft-clip-db 1.5 --clip-threshold-db -21 -o final.json",
    ] {
        cli(w, cmd, 0);
    }
}

#[test]
fn independent_dsp_preserves_serial_bus_and_cache_order() -> anyhow::Result<()> {
    let d = fixture(96_017);
    let w = d.path();
    cli(
        w,
        "dsp eq scene.json --object kick --filter peak --frequency 250 --gain-db 1 -o kick.json",
        0,
    );
    cli(
        w,
        "dsp eq kick.json --object vocal --filter peak --frequency 250 --gain-db 1 -o both.json",
        0,
    );
    let (s, m) = read_scene(w, "both.json");
    let serial = io::parallel::with_limit(Some(1), || mr_engine::mix::mix(&s, &m, None))?;
    for cache in [None, Some(w), Some(w)] {
        let new = io::parallel::with_limit(Some(2), || mr_engine::mix::mix(&s, &m, cache))?;
        assert_eq!(new.objects.data, serial.objects.data);
        assert_eq!(new.lfe, serial.lfe);
        assert_eq!(new.report, serial.report);
    }
    Ok(())
}

#[test]
fn p0_combined_chain_matches_hot_and_cold_caches() {
    let d = fixture(48013);
    let w = d.path();
    p0_scene(w);
    let a = cli(w, "analyze final.json --work-dir .", 0);
    assert_eq!(a, cli(w, "analyze final.json --work-dir .", 0));
    assert_eq!(a, cli(w, "analyze final.json", 0));
    let log = a["processing"]["dsp"].as_array().unwrap();
    assert_eq!(log[0]["latency_samples"], 144);
    assert_eq!(log[4]["latency_samples"], 4096);
    assert_eq!(log[5]["channels"]["skipped"], json!(["vocal:1"]));
    cli(w, "clean --work-dir . --apply", 0);
    assert_eq!(cli(w, "clean --work-dir .", 0)["caches"], 0);
}

#[test]
#[ignore = "uses local rendering resources"]
fn p0_full_delivery_and_delta_preview() {
    let d = fixture(96017);
    let w = d.path();
    p0_scene(w);
    let before = io::hash(w.join("final.json")).unwrap();
    cli(
        w,
        "preview final.json --object vocal --delta-audition 2 --renderer triple-balance -o removed.wav",
        0,
    );
    assert_eq!(before, io::hash(w.join("final.json")).unwrap());
    assert!(
        Audio::read(&w.join("removed.wav"))
            .unwrap()
            .data
            .iter()
            .any(|x| mr_analysis::power(x) > 1e-8)
    );
    check_release(w);
    let b = io::json(&w.join("master.adm.build.json")).unwrap();
    let solved = cli(w, "master gain final.json --peak-hotspots 1", 0);
    assert_eq!(b["gain"], solved["gain"]);
    cli(
        w,
        "run recipe.json --until master -o before_quantize.wav",
        0,
    );
    let pcm = Audio::read(&w.join("before_quantize.wav")).unwrap();
    let adm = Audio::read(&w.join("master.adm.wav")).unwrap();
    for (j, x) in pcm.data.iter().enumerate() {
        let target = if j + 1 == pcm.channels() { 3 } else { 10 + j };
        assert!(
            x.iter()
                .zip(&adm.data[target])
                .all(|(a, b)| (a - b).abs() < 3e-7)
        );
    }
}

// Align several individually safe tones into one loud speaker transient.
// Solve for the LUFS target using the installed renderer and HRIRs.
#[test]
#[ignore = "uses local rendering resources"]
fn p0_only_rendered_mix_exceeds_ceiling() {
    let dir = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = dir.path();
    let n = 96017;
    let mut sum = vec![0.; n];
    let mut freeze = String::from("stems freeze mix.wav");
    for (j, hz) in [470., 730., 990., 1250., 1510.].iter().enumerate() {
        let x: Vec<f32> = (0..n)
            .map(|t| {
                let dt = t as f64 - 48000.;
                let amp = 0.017 + 0.09 * (-(dt / 720.).powi(2)).exp();
                (amp * (TAU * hz * dt / 48000.).cos()) as f32
            })
            .collect();
        for (v, z) in sum.iter_mut().zip(&x) {
            *v += z;
        }
        Audio::new(vec![x; 2])
            .write(&w.join(format!("s{j}.wav")))
            .unwrap();
        freeze.push_str(&format!(" s{j}=s{j}.wav"));
    }
    Audio::new(vec![sum; 2]).write(&w.join("mix.wav")).unwrap();
    cli(w, &format!("{freeze} -o frozen"), 0);
    cli(
        w,
        "scene init frozen/stems_manifest.json --empty --method complex_consistency -o s0.json",
        0,
    );
    for j in 0..5 {
        cli(
            w,
            &format!(
                "object add s{j}.json --object s{j} --topology center_mid -o s{}.json",
                j + 1
            ),
            0,
        );
    }
    let probe = cli(w, "master analyze s5.json", 0);
    let v = &probe["measurements"];
    let gain = 2.5 - v["max_dbtp"].as_f64().unwrap();
    let target = v["loudest_speaker_lufs"].as_f64().unwrap() + gain;
    assert!(v["tracks"]["true_peak_dbtp"].as_f64().unwrap() + gain < -1.2);
    for (i, limit) in [4., 2.5].into_iter().enumerate() {
        cli(
            w,
            &format!(
                "master limit s5.json --mode render_aware_tp --max-reduction {limit} -o tp{i}.json"
            ),
            0,
        );
        let build = cli(
            w,
            &format!(
                "compile tp{i}.json --target={target} --ceiling=-1.2 -o out{i}.wav --probe-report initial{i}.json"
            ),
            0,
        );
        let initial = io::json(&w.join(format!("initial{i}.json"))).unwrap();
        assert_eq!(initial["measurements"], build["probe"]);
        if i == 0 {
            let standalone = cli(
                w,
                &format!("master analyze tp{i}.json --target={target} --ceiling=-1.2"),
                0,
            );
            assert_eq!(initial, standalone);
        }
        let projected = &build["probe"]["projected_peak_hotspots"]["paths"];
        assert!(projected["adm"].as_array().unwrap().is_empty());
        assert!(
            mr_render::REQUIRED
                .iter()
                .any(|k| projected[*k]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["true_peak_dbtp"]
                        .as_f64()
                        .is_some_and(|db| (db - 2.5).abs() < 0.001)
                        && e["object_contributions"]
                            .as_array()
                            .is_some_and(|v| v.len() >= 5)))
        );
        let attempts = build["attempts"].as_array().unwrap();
        let last = attempts.last().unwrap();
        let reduction = last["static_reduction_db"].as_f64().unwrap();
        let peak = last["measurement"]["max_dbtp"].as_f64().unwrap();
        eprintln!(
            "local budget {limit}, static cut {reduction}, measured {peak}, rounds {}",
            attempts.len()
        );
        assert!(attempts.len() <= 4 && peak <= -1.2);
        assert!(last["max_gr_db"].as_f64().unwrap() > 2.);
        if i == 0 {
            assert!(reduction.abs() < 1e-6);
            // Bind this same candidate to a stricter test ceiling. Its
            // measured level meets -1.0, but misses this project by 0.12.
            let mut strict = build.clone();
            let mut scene: mr_spec::scene::Scene =
                serde_json::from_value(build["scene"].clone()).unwrap();
            scene.mastering.ceiling = peak - 0.12;
            strict["spec_sha256"] = scene.hash().unwrap().into();
            strict["scene"] = serde_json::to_value(scene).unwrap();
            io::save(&w.join("strict.json"), &strict).unwrap();
            let q = cli(
                w,
                "qc out0.wav --build-report strict.json -o rejected.json",
                1,
            );
            assert_eq!(q["status"], "failed");
            assert!(q["violations"].as_array().unwrap().iter().any(|v| {
                v["code"] == "peak"
                    && v["actual_dbtp"]
                        .as_f64()
                        .is_some_and(|x| (x - peak).abs() < 1e-5)
                    && v["limit_dbtp"].as_f64() == Some(peak - 0.12)
            }));
            cli(
                w,
                "recipe export out0.wav --build-report strict.json --qc-report rejected.json -o rejected-recipe.json",
                2,
            );
            assert!(!w.join("rejected-recipe.json").exists());
        } else {
            assert!((reduction - 1.35).abs() < 0.02);
        }
    }
}

fn read_scene(w: &Path, name: &str) -> (mr_spec::scene::Scene, mr_spec::frozen::Manifest) {
    let path = w.join(name);
    let mut s: mr_spec::scene::Scene = io::load(&path).unwrap();
    let m = s.resolve(&path, None).unwrap();
    (s, m)
}
#[test]
fn p1_preserves_p0_master() {
    let dir = fixture(48013);
    let w = dir.path();
    p0_scene(w);
    let (mut s, m) = read_scene(w, "final.json");
    s.low_end.silent.push([10500, 13460]);
    s.chains.get_mut("vocal").unwrap()[3].amount = 0.001;
    let g:mr_qc::Gain=serde_json::from_value(json!({"db":-2.0,"attack":240,"release":8160,"fast_release":960,"mode":"render_aware_tp","soft_clip_threshold":-21.0,"blocks":[[48,1.5],[48000,1.0]]})).unwrap();
    let (receipt, log) = mr_qc::write_exact(&s, &m, &g, &w.join("p0.wav")).unwrap();
    let mut baseline = None;
    for cache in [None, Some(w), Some(w)] {
        let a = mr_engine::mix::mix(&s, &m, cache).unwrap();
        let hash = io::identity(&(&a.objects.data, &a.lfe, &a.report)).unwrap();
        assert_eq!(baseline.get_or_insert(hash.clone()), &hash);
    }
    assert!(
        Audio::read(&w.join("p0.wav")).unwrap().data[3][10500..13460]
            .iter()
            .all(|x| *x == 0.)
    );
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        let ids = [
            s.hash().unwrap(),
            io::identity(&log).unwrap(),
            receipt["pcm_sha256"].as_str().unwrap().into(),
            receipt["adm_sha256"].as_str().unwrap().into(),
        ];
        assert_eq!(
            ids,
            [
                "f0104826e7de33cf88730b12f982beaba973b2d13c2c5dc590da8371280b50cb",
                "abf518494785066803ea60f597b5191caddddfa2d3e0cd035b2ee0b989f2fa1e",
                "eb9862e999be9d689e79fef7936e5ce9b044de470aa097bb3114b12534ac29e7",
                "965127cdcf5642846539f68740d2e788b6eb8d84aac945542bae3491bff5b6f3"
            ]
        );
    }
}

#[test]
fn p1_last_partial_block() {
    let dir = fixture(48013);
    let (mut s, _) = read_scene(dir.path(), "scene.json");
    for n in [1, 47, 48, 49, 511, 512, 513] {
        s.frames = n;
        assert_eq!(s.delivery_frames(), n);
        s.mastering.limiter = true;
        let g: mr_qc::Gain = serde_json::from_value(
            json!({"db":0.0,"attack":24,"release":3840,"blocks":[[(n-1)/48*48,1.0]]}),
        )
        .unwrap();
        assert_eq!(g.envelope(&s).unwrap().unwrap().len(), n);
    }
}

#[test]
fn p1_extended_sources() {
    let d = fixture(48013);
    let w = d.path();
    for cmd in [
        "scene tail scene.json --tail-padding-samples 1001 -o a.json",
        "lfe duck a.json --stem vocal -o b.json",
        "lfe synth b.json --stem kick --kind hit --sample 47980 -o c.json",
        "dsp compressor c.json --object kick --sidechain vocal -o x.json",
    ] {
        cli(w, cmd, 0);
    }
    let (s, m) = read_scene(w, "x.json");
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    assert_eq!(
        (s.frames, a.objects.frames(), a.lfe.len()),
        (48013, 49014, 49014)
    );
    assert!(mr_analysis::power(&a.lfe[48013..]) > 1e-12);
    assert_eq!(
        mr_engine::mix::decompose(&s, &m, None)
            .unwrap()
            .residual
            .frames(),
        48013
    );
    let rec = mr_engine::adm::write(&s, &a, &w.join("y.wav"), -6., None).unwrap();
    assert_eq!(rec["frames"], 49014);
    cli(
        w,
        "scene tail scene.json --tail-padding-samples 18446744073709551615 -o bad.json",
        2,
    );
}

#[test]
fn p1_edge_fades() {
    let d = fixture(48013);
    let w = d.path();
    cli(
        w,
        "scene tail scene.json --fade-in-ms 1 --fade-out-ms 5 -o f.json",
        0,
    );
    let (s, m) = read_scene(w, "f.json");
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    for x in a.objects.data.iter().chain([&a.lfe]) {
        assert_eq!((x[0], x[48012]), (0., 0.));
    }
    cli(w, "scene tail f.json --fade-out-ms 4 -o bad.json", 2);
}

#[test]
fn p1_prepare_filter() {
    let d = fixture(48013);
    let w = d.path();
    let a = Audio::new(vec![
        (0..48013)
            .map(|i| (0.4 * (TAU * 6. * i as f64 / 48000.).sin()) as f32)
            .collect();
        2
    ]);
    a.write(&w.join("sub.wav")).unwrap();
    cli(w, "prepare sub.wav --highpass-order 4 -o bad", 2);
    cli(w, "scan sub.wav -o scan.json", 0);
    for mode in ["1", "2", "4", "linear"] {
        let v = cli(
            w,
            &format!(
                "prepare sub.wav --scan scan.json --highpass 20 --highpass-order {mode} -o p{mode}"
            ),
            0,
        );
        assert_eq!(v["offset"], 0);
        assert_eq!(v["frames"], 48013);
        let b = Audio::read(&w.join(format!("p{mode}/clean_source.wav"))).unwrap();
        assert!(mr_analysis::power(&b.data[0][12000..36000]) < 0.01);
    }
}

#[test]
fn p1_multiband() {
    let d = fixture(48013);
    let w = d.path();
    io::save(&w.join("bands.json"),&json!({"cuts_hz":[450],"bands":[{"mix":0.0,"lookahead_ms":4.0},{"ratio":1,"kind":"expander"}]})).unwrap();
    cli(
        w,
        "dsp multiband scene.json --object kick --phase linear --bands bands.json -o mb.json",
        0,
    );
    let (s, m) = read_scene(w, "mb.json");
    let f = &s.chains["kick"][0];
    assert_eq!(mr_dsp::process::latency_samples(48000, f), 4288);
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    let (base, _) = read_scene(w, "scene.json");
    let b = mr_engine::mix::mix(&base, &m, None).unwrap();
    assert!(
        a.objects
            .data
            .iter()
            .flatten()
            .zip(b.objects.data.iter().flatten())
            .all(|(a, b)| (a - b).abs() < 1e-5)
    );
}

#[test]
fn p1_gate() {
    let d = fixture(32001);
    let w = d.path();
    let fx = effect(
        w,
        "gate",
        "--open-threshold-db -12 --close-threshold-db -24 --range-db 20 --hold-ms 1 --attack-ms 0.01 --release-ms 0.01 --sidechain kick --sidechain-tap post_dsp",
        "g.json",
    );
    let mut key = vec![0.; 300];
    key[10..50].fill(1.);
    key[50..130].fill(0.1);
    let mut y = vec![vec![1.; 300]];
    mr_dsp::process::process(48000, &mut y, &fx, Some(&[key])).unwrap();
    assert!((y[0][5] - 0.1).abs() < 1e-6 && y[0][170] > 0.99 && y[0][195] < 0.101);
    cli(
        w,
        "dsp gate scene.json --object vocal --close-threshold-db -10 -o bad.json",
        2,
    );
}

#[test]
fn p1_alignment() {
    let d = fixture(32001);
    let w = d.path();
    let fx = effect(
        w,
        "align",
        "--delay-samples -1.25 --polarity invert",
        "a.json",
    );
    let mut y = vec![vec![0.; 128]];
    y[0][64] = 1.;
    mr_dsp::process::process(48000, &mut y, &fx, None).unwrap();
    let t = y[0]
        .iter()
        .enumerate()
        .map(|(i, x)| -(i as f32) * x)
        .sum::<f32>();
    assert!((t - 62.75).abs() < 0.01);
    assert_eq!(mr_dsp::process::latency_samples(48000, &fx), 0);
    cli(
        w,
        "dsp align scene.json --object vocal --delay-ms 51 -o bad.json",
        2,
    );
}

#[test]
fn p1_bass() {
    let d = fixture(32001);
    let w = d.path();
    let f = effect(w, "bass-mono", "--frequency 150 --phase linear", "b.json");
    assert_eq!(f.channel_mode.as_deref(), Some("side"));
    cli(w, "dsp bass-mono scene.json --bus lfe -o bad.json", 2);
}

#[test]
fn p1_resonance() {
    let d = fixture(32001);
    let w = d.path();
    let f = effect(
        w,
        "resonance",
        "--min-hz 500 --max-hz 800 --max-cut-db 6 --channel-mode mid",
        "r.json",
    );
    let mut a = Audio::read(&w.join("vocal.wav")).unwrap();
    let before = mr_analysis::power(&a.data[0]);
    mr_dsp::process::process(48000, &mut a.data, &f, None).unwrap();
    let ratio = mr_analysis::power(&a.data[0]) / before;
    assert!((0.24..0.55).contains(&ratio), "{ratio}");
}

#[test]
fn p1_debleed() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "dsp debleed scene.json --object vocal --sidechain vocal --strength 0.8 --floor-db -18 --return-to-front -o db.json",
        0,
    );
    let mix = |p: &str, c| {
        let (s, m) = read_scene(w, p);
        mr_engine::mix::mix(&s, &m, c).unwrap().objects.data
    };
    let a = mix("scene.json", None);
    let b = mix("db.json", Some(w));
    assert_eq!(b, mix("db.json", Some(w)));
    assert_eq!(b, mix("db.json", None));
    assert!(mr_analysis::power(&b[4]) < mr_analysis::power(&a[4]));
    for i in 0..32001 {
        assert!((a[0][i] + a[4][i] - b[0][i] - b[4][i]).abs() < 1e-6);
    }
}

#[test]
fn p1_direct() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "object split scene.json --object vocal --topology direct_ambience -o da.json",
        0,
    );
    cli(
        w,
        "object set da.json --object vocal:ambience --left-xyz=-1,-1,0 --right-xyz=1,-1,0 --gain-db -3 -o surround.json",
        0,
    );
    cli(
        w,
        "object solo surround.json --object vocal:direct -o direct.json",
        0,
    );
    let (s, m) = read_scene(w, "direct.json");
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    assert_eq!(s.tracks()[4].name, "vocal:direct");
    assert!(a.objects.data[5..].iter().flatten().all(|v| *v == 0.));
}

#[test]
fn p1_width() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "object split scene.json --object vocal --topology center_mid -o mid.json",
        0,
    );
    cli(w, "dsp decorrelate mid.json --object vocal -o wide.json", 0);
    let (s, m) = read_scene(w, "wide.json");
    let mix = || mr_engine::mix::mix(&s, &m, None).unwrap().objects.data;
    let a = mix();
    assert_eq!(s.tracks().len(), 7);
    assert_ne!(a[5], a[6]);
    assert_eq!(a, mix());
    let mut pair = vec![vec![0.; 1000]; 2];
    pair[0][0] = 1.;
    pair[1][0] = -1.;
    mr_dsp::process::decorrelate(48000, &mut pair, 1.).unwrap();
    assert!(mr_analysis::correlation(&pair[0], &pair[1]).unwrap() > -0.9);
}

#[test]
fn p1_crossover() {
    let d = fixture(32001);
    let w = d.path();
    let (s, m) = read_scene(w, "scene.json");
    let original = mr_engine::mix::mix(&s, &m, None).unwrap();
    for mode in ["linear_phase", "lr4_complementary"] {
        let f = format!("{mode}.json");
        cli(
            w,
            &format!("lfe crossover scene.json --stem kick --frequency 100 --mode {mode} -o {f}"),
            0,
        );
        let (mut s, _) = read_scene(w, &f);
        s.low_end.silent.push([8000, 12000]);
        let a = mr_engine::mix::mix(&s, &m, None).unwrap();
        assert_eq!(
            a.objects.data[2][8000..12000],
            original.objects.data[2][8000..12000]
        );
        assert!(a.lfe[8000..12000].iter().all(|v| *v == 0.));
        assert!(
            (a.report["crossover_warnings"][0]["attenuation_db"]
                .as_f64()
                .unwrap()
                - 10.735)
                .abs()
                < 0.01
        );
    }
}

#[test]
fn p1_lfe_send_diagnostics_leave_pcm_and_recipe_log_unchanged() {
    use mr_engine::mix::{
        bind_dsp_versions, mix, mix_with_lfe_diagnostics, scene_crossover_warnings,
    };
    for rate in [44100, 48000] {
        let n = rate as usize;
        let dir = fixture_tones(n, rate, 60.);
        let w = dir.path();
        let edit = cli(
            w,
            "lfe crossover scene.json --stem kick --frequency 76 --mode lr4_complementary -o x.json",
            0,
        );
        // v2 single-pass keeps lr4_complementary <= lowpass free of redundant double rolloff.
        assert!(edit.get("warnings").is_none(), "{edit:?}");
        cli(
            w,
            "lfe send x.json --stem vocal --send-db -3 -o both.json",
            0,
        );
        let (mut s, m) = read_scene(w, "both.json");
        let a = mix(&s, &m, None).unwrap();
        let (b, warnings) = mix_with_lfe_diagnostics(&s, &m, None, n / 2..n).unwrap();
        assert_eq!(a.lfe, b.lfe);
        assert_eq!(a.objects.data, b.objects.data);
        assert_eq!(a.report, b.report);
        assert_eq!(a.report["lfe_crossover_version"], 2);
        assert!(a.report.get("crossover_warnings").is_none());
        // 76 Hz LR4 crossover and 80 Hz direct bus lowpass now sum constructively in phase.
        assert!(warnings.is_empty(), "{warnings:?}");

        // Verify v2 avoids the old -2.2 dB notch and phase lag against a direct send.
        let mut s_legacy = s.clone();
        let mut old_report = a.report.clone();
        if rate != 48000 {
            old_report["delivery"] = mr_engine::delivery::descriptor(&s);
        }
        old_report
            .as_object_mut()
            .unwrap()
            .remove("lfe_crossover_version");
        bind_dsp_versions(&mut s_legacy, &old_report).unwrap();
        assert!(s_legacy.replay_legacy_lfe_crossover);
        let (legacy_mix, legacy_warnings) =
            mix_with_lfe_diagnostics(&s_legacy, &m, None, n / 2..n).unwrap();
        assert!(legacy_mix.report.get("lfe_crossover_version").is_none());
        assert!(
            mr_analysis::power(&a.lfe[n / 2..])
                > mr_analysis::power(&legacy_mix.lfe[n / 2..]) * 1.5
        );
        assert_eq!(legacy_warnings[0]["code"], "lfe_crossover_near_lowpass");
        assert!(
            (legacy_warnings[0]["combined_attenuation_db"]
                .as_f64()
                .unwrap()
                - 11.20)
                .abs()
                < 0.02
        );
        assert_eq!(legacy_warnings[1]["code"], "lfe_mixed_send_phase");
        assert_eq!(legacy_warnings[1]["lr4_source"], "kick");
        assert_eq!(legacy_warnings[1]["send_source"], "vocal");
        assert!(legacy_warnings[1]["correlation"].as_f64().unwrap() < -0.6);
        assert!(legacy_warnings[1]["sum_delta_db"].as_f64().unwrap() < -1.);

        // Re-binding a v2 report preserves single-pass replay; unknown versions fail.
        let mut s_v2 = s.clone();
        let mut v2_report = a.report.clone();
        if rate != 48000 {
            v2_report["delivery"] = mr_engine::delivery::descriptor(&s);
        }
        bind_dsp_versions(&mut s_v2, &v2_report).unwrap();
        assert!(!s_v2.replay_legacy_lfe_crossover);
        assert_eq!(mix(&s_v2, &m, None).unwrap().lfe, a.lfe);
        let mut bad = v2_report;
        bad["lfe_crossover_version"] = 99.into();
        assert!(bind_dsp_versions(&mut s_v2, &bad).is_err());

        // Mixing linear_phase (zero-phase) with an IIR direct send still detects cancellation.
        s.low_end.sends[0].crossover_mode = Some("linear_phase".into());
        let (lin_mix, lin_warnings) = mix_with_lfe_diagnostics(&s, &m, None, n / 2..n).unwrap();
        assert_eq!(lin_mix.report["lfe_crossover_version"], 2);
        assert_eq!(lin_warnings.len(), 1, "{lin_warnings:?}");
        assert_eq!(lin_warnings[0]["code"], "lfe_mixed_send_phase");
        assert_eq!(lin_warnings[0]["crossover_mode"], "linear_phase");
        assert_eq!(lin_warnings[0]["crossover_source"], "kick");
        assert_eq!(lin_warnings[0]["send_source"], "vocal");
        assert!(lin_warnings[0]["sum_delta_db"].as_f64().unwrap() < -0.5);

        // hz > lowpass still enters the bus lowpass, keeping above_lowpass and phase warnings.
        s.low_end.sends[0].crossover_mode = Some("lr4_complementary".into());
        s.low_end.sends[0].crossover = Some(100.);
        let (hi_mix, hi_warnings) = mix_with_lfe_diagnostics(&s, &m, None, n / 2..n).unwrap();
        assert!(hi_mix.report.get("lfe_crossover_version").is_none());
        assert_eq!(hi_warnings[0]["code"], "lfe_crossover_above_lowpass");
        assert_eq!(hi_warnings[1]["code"], "lfe_mixed_send_phase");
        assert_eq!(scene_crossover_warnings(&s).len(), 1);

        // Pre-DSP direct send, silent interval, inactive send and off mode.
        s.low_end.sends[1].pre = true;
        s.low_end.silent.push([0, n / 2]);
        let diagnose =
            |s: &mr_spec::scene::Scene| mix_with_lfe_diagnostics(s, &m, None, 0..n / 2).unwrap().1;
        assert_eq!(diagnose(&s).len(), 1);
        assert_eq!(diagnose(&s)[0]["code"], "lfe_crossover_above_lowpass");
        s.low_end.silent.clear();
        assert_eq!(diagnose(&s).len(), 2);
        s.low_end.sends[1].db = None;
        assert_eq!(diagnose(&s).len(), 1);
        s.low_end.mode = "off".into();
        assert!(diagnose(&s).is_empty());
    }
}

#[test]
fn p1_lfe_single_pass_complementary_is_flat_and_in_phase() {
    use mr_engine::mix::{bind_dsp_versions, mix};
    for mode in ["lr4_complementary", "linear_phase"] {
        let rate = 48000u32;
        let n = rate as usize;
        // fixture_tones generates a 60 Hz sine on kick.
        let dir = fixture_tones(n, rate, 1200.);
        let w = dir.path();
        cli(
            w,
            "object set scene.json --object kick --topology stereo_pair -o pair.json",
            0,
        );
        cli(
            w,
            &format!(
                "lfe crossover pair.json --stem kick --frequency 60 --mode {mode} --send-db 0 --trim 0 --highpass 2 -o x.json"
            ),
            0,
        );
        let (s, m) = read_scene(w, "x.json");
        let out = mix(&s, &m, None).unwrap();
        assert_eq!(out.report["lfe_crossover_version"], 2);
        let main_l = &out.objects.data[2][n / 2..];
        let lfe = &out.lfe[n / 2..];
        // At f == crossover (60 Hz <= 80 Hz lowpass), main and LFE each carry -6 dB
        // and recombine flatly (~0 dB vs input tone) in phase.
        let corr = mr_analysis::correlation(main_l, lfe).unwrap();
        assert!(corr > 0.99, "{mode}: corr={corr}");
        let sum: Vec<f32> = main_l.iter().zip(lfe).map(|(a, b)| a + b).collect();
        let sum_rms = mr_analysis::power(&sum).sqrt();
        let main_rms = mr_analysis::power(main_l).sqrt();
        let lfe_rms = mr_analysis::power(lfe).sqrt();
        assert!(
            (lfe_rms / main_rms - 1.).abs() < 0.03,
            "{mode}: main={main_rms}, lfe={lfe_rms}"
        );
        assert!(
            (sum_rms / (main_rms + lfe_rms) - 1.).abs() < 0.01,
            "{mode}: sum={sum_rms}"
        );
        // Contrast with legacy double-lowpass path where LFE lost extra bus attenuation
        // (and linear_phase lost phase alignment against main).
        let mut legacy = s.clone();
        let mut old = out.report.clone();
        old.as_object_mut().unwrap().remove("lfe_crossover_version");
        bind_dsp_versions(&mut legacy, &old).unwrap();
        let old_out = mix(&legacy, &m, None).unwrap();
        let old_lfe_rms = mr_analysis::power(&old_out.lfe[n / 2..]).sqrt();
        assert!(
            lfe_rms > old_lfe_rms * 1.25,
            "{mode}: new={lfe_rms}, old={old_lfe_rms}"
        );
        if mode == "linear_phase" {
            let old_corr =
                mr_analysis::correlation(&old_out.objects.data[2][n / 2..], &old_out.lfe[n / 2..])
                    .unwrap();
            assert!(
                old_corr < 0.,
                "legacy linear_phase had IIR phase lag: {old_corr}"
            );
        }
    }
}

#[test]
fn p1_lfe_phase() {
    let d = fixture(48013);
    let w = d.path();
    cli(w, "lfe phase scene.json --allpass-hz 60 -o rotated.json", 0);
    cli(w, "lfe phase rotated.json --off -o reset.json", 0);
    let mix = |p| {
        let (s, m) = read_scene(w, p);
        mr_engine::mix::mix(&s, &m, None).unwrap().lfe
    };
    let a = mix("scene.json");
    let b = mix("rotated.json");
    assert_eq!(a, mix("reset.json"));
    assert!(mr_analysis::correlation(&a[24000..], &b[24000..]).unwrap() < -0.99);
    assert!((mr_analysis::power(&a[24000..]) / mr_analysis::power(&b[24000..]) - 1.).abs() < 0.01);
    cli(
        w,
        "lfe phase scene.json --allpass-hz 60 --allpass-q 0 -o bad.json",
        2,
    );
}

#[test]
fn p1_lfe_limit() {
    let d = fixture(32001);
    let w = d.path();
    cli(w, "lfe limit scene.json --ceiling -42 -o lim.json", 0);
    let (mut s, m) = read_scene(w, "lim.json");
    s.low_end.silent.push([6000, 8400]);
    let limited = mr_engine::mix::mix(&s, &m, None).unwrap();
    s.low_end.ceiling_dbtp = None;
    assert_eq!(
        mr_engine::mix::mix(&s, &m, None).unwrap().objects.data,
        limited.objects.data
    );
    assert!(
        limited.report["lfe_limiter"]["output_dbtp"]
            .as_f64()
            .unwrap()
            <= -42.
    );
    assert!(limited.lfe[6000..8400].iter().all(|x| *x == 0.));
}

#[test]
fn p1_pll() {
    let d = fixture(48013);
    let w = d.path();
    cli(
        w,
        "lfe synth scene.json --stem kick --kind subharmonic_pll -o pll.json",
        0,
    );
    let (s, m) = read_scene(w, "pll.json");
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    assert!(a.lfe.iter().all(|x| x.is_finite()));
}

#[test]
fn p1_harmonics() {
    let d = fixture(48013);
    let w = d.path();
    for (i, flags) in ["--second 0.3 --third 0", "--second 0 --third 0.3"]
        .iter()
        .enumerate()
    {
        let fx = effect(w, "harmonic_bass", flags, &format!("h{i}.json"));
        let tone: Vec<_> = (0..48000)
            .map(|t| (TAU * 50. * t as f64 / 48000.).sin() as f32)
            .collect();
        let mut y = vec![tone];
        mr_dsp::process::process(48000, &mut y, &fx, None).unwrap();
        let amp = |hz: f64| {
            let (mut re, mut im) = (0., 0.);
            for (j, &x) in y[0][24000..].iter().enumerate() {
                let (s, c) = (TAU * hz * j as f64 / 48000.).sin_cos();
                re += c * x as f64;
                im += s * x as f64;
            }
            re.hypot(im) / 12000.
        };
        assert!(amp([100., 150.][i]) > 0.18 && amp([150., 100.][i]) < 0.01);
    }
}

fn p1_mix(w: &Path, name: &str) -> mr_engine::mix::Mix {
    let (s, m) = read_scene(w, name);
    mr_engine::mix::mix(&s, &m, None).unwrap()
}
#[test]
fn p1_delay() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "object set scene.json --object vocal --gain-db -6 -o quiet.json",
        0,
    );
    cli(
        w,
        "aux delay quiet.json --aux echo --object vocal --delay-ms 10 -o post.json",
        0,
    );
    cli(
        w,
        "aux send post.json --aux echo --object vocal --pre -o pre.json",
        0,
    );
    let post = p1_mix(w, "post.json");
    let pre = p1_mix(w, "pre.json");
    assert_eq!(pre.objects.channels(), 7);
    assert!(
        (mr_analysis::power(&post.objects.data[6]) / mr_analysis::power(&pre.objects.data[6])
            - 0.2512)
            .abs()
            < 0.001
    );
    cli(w, "object solo pre.json --object echo -o wet.json", 0);
    let wet = p1_mix(w, "wet.json");
    assert_eq!(wet.objects.data[6], pre.objects.data[6]);
    assert!(wet.objects.data[..6].iter().flatten().all(|x| *x == 0.));
    cli(w, "object mute pre.json --object vocal -o mute.json", 0);
    assert!(
        p1_mix(w, "mute.json").objects.data[6]
            .iter()
            .all(|x| *x == 0.)
    );
}

#[test]
fn p1_aux_parts() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "object split scene.json --object vocal --topology direct_ambience -o da.json",
        0,
    );
    cli(
        w,
        "aux delay da.json --aux echo --object vocal:direct --division 1/8 -o send.json",
        0,
    );
    let a = p1_mix(w, "send.json");
    assert!(a.objects.data[7][..12000].iter().all(|v| *v == 0.));
    assert!(mr_analysis::power(&a.objects.data[7]) > 1e-6);
    cli(
        w,
        "object set send.json --object vocal --topology stereo_pair -o bad.json",
        2,
    );
    cli(w, "aux send send.json --aux echo --bus echo -o bad.json", 2);
    cli(w, "route send.json --object kick --group band -o g.json", 0);
    cli(w, "aux send g.json --aux echo --bus band -o gs.json", 0);
    assert_ne!(p1_mix(w, "gs.json").objects.data[7], a.objects.data[7]);
}

#[test]
fn p1_solo_returns() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "aux delay scene.json --aux hall --object vocal --delay-ms 10 -o v.json",
        0,
    );
    cli(
        w,
        "aux send v.json --aux hall --object kick --pre -o both.json",
        0,
    );
    let v = p1_mix(w, "v.json").objects.data.pop().unwrap();
    let (mut s, m) = read_scene(w, "both.json");
    s.solo = Some("vocal".into());
    assert!(
        mr_engine::mix::mix(&s, &m, None).unwrap().objects.data[6]
            .iter()
            .all(|v| *v == 0.)
    );
    let hash = s.hash().unwrap();
    s.solo_effects = true;
    assert_eq!(s.hash().unwrap(), hash);
    assert!(mr_engine::mix::mix(&s, &m, None).unwrap().objects.data[6] == v);
    s.solo = None;
    s.solo_effects = false;
    s.muted.push("kick".into());
    assert!(mr_engine::mix::mix(&s, &m, None).unwrap().objects.data[6] == v);
}

#[test]
fn p1_aux_automation() {
    let d = fixture(48013);
    let w = d.path();
    cli(
        w,
        "aux delay scene.json --object vocal --aux hall --delay-ms 100 -o d.json",
        0,
    );
    cli(
        w,
        "aux automate d.json --aux hall --object vocal --off --sample 12000 --ramp-samples 0 -o send.json",
        0,
    );
    cli(
        w,
        "aux automate d.json --aux hall --return 1 --off --sample 12000 --ramp-samples 0 -o ret.json",
        0,
    );
    let send = p1_mix(w, "send.json");
    let ret = p1_mix(w, "ret.json");
    assert!(mr_analysis::power(&send.objects.data[6][12000..16800]) > 0.);
    assert!(ret.objects.data[6][12000..].iter().all(|v| *v == 0.));
    cli(
        w,
        "aux move ret.json --aux hall --return 1 --sample 12800 --xyz=0,-1,0.2 -o mv.json",
        0,
    );
    let (s, m) = read_scene(w, "mv.json");
    assert_eq!(s.tracks()[6].events[0].sample, 12800);
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    mr_engine::adm::write(&s, &a, &w.join("aux.wav"), -6., None).unwrap();
}

#[test]
fn p1_fdn() {
    let d = fixture(32001);
    let w = d.path();
    cli(
        w,
        "scene tail scene.json --tail-padding-samples 6000 -o tail.json",
        0,
    );
    cli(
        w,
        "aux reverb tail.json --aux space --object vocal --decay-ms 550 -o hall.json",
        0,
    );
    let a = p1_mix(w, "hall.json");
    assert_eq!(a.objects.channels(), 14);
    assert!(mr_analysis::power(&a.objects.data[6][32001..]) > 1e-9);
}

fn ir_scene(w: &Path) {
    Audio::new(vec![vec![0., 0.8, 0., 0.02], vec![0., 0., 0.6, 0.1]])
        .write(&w.join("room.wav"))
        .unwrap();
    cli(
        w,
        "aux reverb scene.json --aux a --ir room.wav --object kick -o a.json",
        0,
    );
    cli(
        w,
        "aux reverb a.json --aux b --ir room.wav --object vocal -o final.json",
        0,
    );
}
#[test]
fn p1_ir_lock() {
    let d = fixture(32001);
    let w = d.path();
    ir_scene(w);
    let (mut s, _) = read_scene(w, "final.json");
    let hash = s.hash().unwrap();
    s.set_relative(&w.join("frozen/other.json")).unwrap();
    assert_eq!(s.hash().unwrap(), hash);
    assert_eq!(p1_mix(w, "final.json").objects.channels(), 10);
    std::fs::write(w.join("room.wav"), b"changed").unwrap();
    cli(w, "scene validate final.json", 2);
}
#[test]
#[ignore = "local four-renderer release"]
fn p1_ir_archive() {
    let d = fixture(96013);
    let w = d.path();
    ir_scene(w);
    check_release(w);
    let dest = w.join("unpacked");
    let mut archive =
        zip::ZipArchive::new(std::fs::File::open(w.join("package.zip")).unwrap()).unwrap();
    assert_eq!(
        archive
            .file_names()
            .filter(|x| x.starts_with("frozen/ir/"))
            .count(),
        1
    );
    // Removing both a required IR and its checksum must not make a
    // non-replayable archive appear complete.
    let mut incomplete =
        zip::ZipWriter::new(std::fs::File::create_new(w.join("incomplete.zip")).unwrap());
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        if entry.name().starts_with("frozen/ir/") {
            continue;
        }
        if entry.name() == "checksums.json" {
            let mut index: std::collections::BTreeMap<String, String> =
                serde_json::from_reader(&mut entry).unwrap();
            index.retain(|k, _| !k.starts_with("frozen/ir/"));
            incomplete
                .start_file("checksums.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            serde_json::to_writer(&mut incomplete, &index).unwrap();
        } else {
            incomplete.raw_copy_file(entry).unwrap();
        }
    }
    incomplete.finish().unwrap();
    cli(w, "verify incomplete.zip", 2);
    archive.extract(&dest).unwrap();
    std::fs::remove_file(w.join("room.wav")).unwrap();
    let v = cli(&dest, "run recipe.json -o rebuilt.wav", 0);
    assert_eq!(v["verified"], true);
    std::fs::remove_dir_all(dest.join("frozen/ir")).unwrap();
    cli(&dest, "run recipe.json -o bad.wav", 2);
}

#[test]
fn p1_curve() {
    let d = fixture(48013);
    let w = d.path();
    cli(w, "dsp gain scene.json --object kick -o gain.json", 0);
    cli(w, "dsp gain gain.json --object kick -o chain.json", 0);
    for (i, flag) in ["", "--section-only"].iter().enumerate() {
        let cmd = format!(
            "automation chain.json --object kick --index 1 --parameter gain_db --value -6 --section chorus_1 --ramp-samples 240 {flag} -o c{i}.json"
        );
        cli(w, &cmd, 0);
        cli(
            w,
            &format!(
                "dsp chain c{i}.json --object kick --action move --index 1 --to 0 -o m{i}.json"
            ),
            0,
        );
        let (s, m) = read_scene(w, &format!("m{i}.json"));
        let f = &s.chains["kick"][0];
        let mut a = vec![vec![1.; 48013]];
        mr_dsp::process::process(48000, &mut a, f, None).unwrap();
        assert!((a[0][30000] - 0.5012).abs() < 0.001);
        assert_eq!(a[0][48012] == 1., i == 1);
        let run = |c| mr_engine::mix::mix(&s, &m, c).unwrap().objects.data;
        assert!(run(Some(w)) == run(None) && run(Some(w)) == run(None));
    }
    cli(
        w,
        "automation c0.json --object kick --index 1 --parameter gain_db --value 1 --section chorus_1 -o bad.json",
        2,
    );
}

#[test]
fn p1_dynamic_curve() {
    let d = fixture(32001);
    let w = d.path();
    effect(
        w,
        "compressor",
        "--threshold -36 --lookahead-ms 4 --mix 0.9",
        "comp.json",
    );
    cli(
        w,
        "automation comp.json --object vocal --index 0 --parameter threshold --sample 5000 --value -18 -o a.json",
        0,
    );
    cli(
        w,
        "automation a.json --object vocal --index 0 --parameter mix --sample 10000 --ramp-samples 1200 --value 0 -o b.json",
        0,
    );
    let (s, _) = read_scene(w, "b.json");
    let mut a = vec![vec![0.5; 32001]];
    mr_dsp::process::process(48000, &mut a, &s.chains["vocal"][0], None).unwrap();
    assert!(a[0][4500] < a[0][9999] && a[0][9999] < 0.5);
    assert!(a[0][11200..].iter().all(|v| *v == 0.5));
}

#[test]
fn p1_sweep() {
    let d = fixture(32001);
    let w = d.path();
    for (i, kind) in [
        "eq",
        "dynamic-eq --engine svf --direction down --max-range-db 6",
    ]
    .iter()
    .enumerate()
    {
        effect(
            w,
            kind,
            "--frequency 2000 --gain-db 5",
            &format!("f{i}.json"),
        );
        cli(
            w,
            &format!(
                "automation f{i}.json --object vocal --index 0 --parameter frequency --value 8000 --sample 200 --ramp-samples 20000 -o s{i}.json"
            ),
            0,
        );
        let a = p1_mix(w, &format!("s{i}.json"));
        assert!(a.objects.data.iter().flatten().all(|v| v.is_finite()));
    }
    effect(w, "eq", "--phase linear", "fir.json");
    cli(
        w,
        "automation fir.json --object vocal --index 0 --parameter frequency --value 4000 --bar 1 -o bad.json",
        2,
    );
}

#[test]
fn p1_bypass() {
    let d = fixture(32001);
    let w = d.path();
    for (i, (kind, options)) in [
        ("eq", "--phase linear --filter lowpass --frequency 800"),
        ("compressor", "--lookahead-ms 3 --threshold -30"),
    ]
    .iter()
    .enumerate()
    {
        let f = effect(w, kind, options, &format!("w{i}.json"));
        cli(
            w,
            &format!(
                "automation w{i}.json --object vocal --index 0 --parameter bypass --value 1 --section chorus_1 --section-only --ramp-samples 512 -o s{i}.json"
            ),
            0,
        );
        let (s, _) = read_scene(w, &format!("s{i}.json"));
        let a = Audio::read(&w.join("vocal.wav")).unwrap();
        let mut wet = a.data.clone();
        let mut mixed = wet.clone();
        mr_dsp::process::process(48000, &mut wet, &f, None).unwrap();
        mr_dsp::process::process(48000, &mut mixed, &s.chains["vocal"][0], None).unwrap();
        assert!(
            mixed[0][..16000] == wet[0][..16000]
                && mixed[0][17000..30000] == a.data[0][17000..30000]
        );
        assert_eq!(mixed[0][32000], wet[0][32000]);
    }
}

#[test]
#[ignore = "local mradm and QC backends"]
fn p1_timeline_delivery() {
    let d = fixture(96013);
    let w = d.path();
    cli(
        w,
        "scene tail scene.json --tail-padding-samples 4800 -o final.json",
        0,
    );
    let t = cli(w, "analyze final.json --timeline --section chorus_1", 0);
    let start = t["timeline"]["sections"][0]["interval"].clone();
    assert_eq!(start, json!([48006, 96013]));
    cli(w, "compile final.json -o master.adm.wav", 0);
    let v = cli(w, "qc master.adm.wav --timeline", 0);
    let f = &v["measurements"]["paths"]["triple-balance"]["timeline"];
    assert_eq!(f["stage"], "master");
    assert_eq!(f["sections"][0]["interval"], start);
    assert_eq!(f["tail_padding_samples"], 4800);
    assert_eq!(v["measurements"]["downmix"]["5.1"]["layout"], "5.1");
}

#[test]
#[ignore = "local renderer"]
fn p1_audition() {
    let d = fixture(48013);
    let w = d.path();
    let before = io::hash(w.join("scene.json")).unwrap();
    let v = cli(
        w,
        "preview scene.json --renderer triple-balance --match-lufs -18 -o test.wav",
        0,
    );
    assert!((v["meter"]["integrated_lufs"].as_f64().unwrap() + 18.).abs() < 0.001);
    assert_eq!(before, io::hash(w.join("scene.json")).unwrap());
    assert_eq!(
        Audio::read(&w.join("test.wav")).unwrap().mask,
        Some(0x2d63f)
    );
}

#[test]
fn p1_compare() {
    let d = fixture(48013);
    let w = d.path();
    let mut b = Audio::read(&w.join("vocal.wav")).unwrap();
    for v in b.data.iter_mut().flatten() {
        *v *= 2.;
    }
    b.write(&w.join("loud.wav")).unwrap();
    cli(
        w,
        "compare vocal.wav loud.wav --match-lufs --export-delta delta.wav --dry-run",
        0,
    );
    assert!(!w.join("A.matched.wav").exists());
    cli(
        w,
        "compare vocal.wav loud.wav --match-lufs --export-delta delta.wav",
        0,
    );
    let diff = Audio::read(&w.join("delta.wav")).unwrap();
    assert!(diff.data.iter().flatten().all(|v| v.abs() < 1e-6));
    cli(
        w,
        "compare vocal.wav loud.wav --match-lufs --export-a other.wav --export-delta bad.wav",
        2,
    );
    assert!(!w.join("other.wav").exists() && !w.join("bad.wav").exists());
    b.data[0][0] += 0.5;
    b.write(&w.join("change.wav")).unwrap();
    cli(w, "compare loud.wav change.wav --export-delta raw.wav", 0);
    assert!((Audio::read(&w.join("raw.wav")).unwrap().data[0][0] - 0.5).abs() < 1e-6);
}

fn p1_project(w: &Path) {
    let mut ir = vec![0.; 5401];
    ir[0] = 0.6;
    ir[5400] = 0.15;
    Audio::new(vec![ir]).write(&w.join("studio.wav")).unwrap();
    let mut path = "scene.json".to_owned();
    let chain = [
        "scene tail --tail-padding-samples 24000 --fade-in-ms 2 --fade-out-ms 15",
        "object split --object vocal --topology direct_ambience",
        "route --object kick --group rhythm",
        "dsp gate --object kick --hold-ms 20 --lookahead-ms 1",
        "dsp resonance --object vocal --channel-mode mid --max-cut-db 2",
        "dsp debleed --object vocal --sidechain rhythm --sidechain-tap post_dsp --return-to-front",
        "dsp compressor --object vocal --threshold -30 --mix 0.2 --lookahead-ms 2",
        "automation --object vocal --index 2 --parameter mix --value 0.7 --section chorus_1 --section-only",
        "dsp eq --bus master --phase linear --filter lowpass --frequency 18000",
        "automation --bus master --index 0 --parameter bypass --value 1 --beat 2",
        "dsp multiband --bus rhythm --phase linear",
        "dsp bass-mono --bus master --frequency 110",
        "lfe crossover --stem kick --frequency 100 --mode lr4_complementary",
        "lfe phase --allpass-hz 60",
        "lfe synth --stem kick --kind subharmonic_pll",
        "lfe limit --ceiling -30",
        "lfe automate --silent --start 0.9 --end 1.1",
        "aux delay --aux echo --object vocal:direct --division 1/8 --send-db -12",
        "aux send --aux echo --bus rhythm --send-db -15 --pre",
        "aux reverb --object vocal --aux stage --decay-ms 500 --send-db -15",
        "aux reverb --object vocal:direct --aux studio --ir studio.wav",
        "aux automate --aux studio --return 1 --gain-db -5 --beat 2",
        "aux move --aux echo --return 1 --sample 8192 --xyz=0,-1,0.2",
        "master limit --mode render_aware_tp --soft-clip-db 1.5 --clip-threshold-db -4",
    ];
    for (i, cmd) in chain.iter().enumerate() {
        let next = if i + 1 == chain.len() {
            "final.json".into()
        } else {
            format!("step{i}.json")
        };
        cli(w, &format!("{cmd} {path} -o {next}"), 0);
        path = next;
    }
}

#[test]
fn p1_whole_project() {
    let d = fixture(96013);
    let w = d.path();
    p1_project(w);
    let (s, m) = read_scene(w, "final.json");
    let run = |cache| {
        let a = mr_engine::mix::mix(&s, &m, cache).unwrap();
        assert_eq!(a.objects.frames(), 120013);
        assert_eq!(a.objects.channels(), s.tracks().len());
        assert!(a.lfe[43200..52800].iter().all(|v| *v == 0.));
        assert!(mr_analysis::power(&a.objects.data[7][96013..110000]) > 1e-7);
        (mr_engine::audio_hash(&a.objects.data).unwrap(), a.report)
    };
    let reference = run(None);
    assert_eq!(reference, run(Some(w)));
    assert_eq!(reference, run(Some(w)));
    let mut full = s.clone();
    let tap = full.aux[0].effect.clone();
    for i in s.tracks().len()..119 {
        full.aux.push(mr_spec::scene::AuxBus {
            id: format!("echo{i}"),
            effect: tap.clone(),
            sends: vec![],
            returns: Default::default(),
        });
        assert_eq!(full.validate(&m).is_ok(), i < 118);
    }
}
#[test]
#[ignore = "full release with local 7.1.4 and binaural backends"]
fn p1_delivery_round_trip() {
    let d = fixture(96013);
    let w = d.path();
    p1_project(w);
    let before = io::hash(w.join("final.json")).unwrap();
    cli(
        w,
        "preview final.json --solo vocal:direct --with-effects --renderer triple-balance --section chorus_1 --match-lufs -20 -o part.wav",
        0,
    );
    assert_eq!(before, io::hash(w.join("final.json")).unwrap());
    check_release(w);
    let b = io::json(&w.join("master.adm.build.json")).unwrap();
    let q = io::json(&w.join("qc.json")).unwrap();
    assert!(q["measurements"]["max_dbtp"].as_f64().unwrap() <= -1.2);
    assert!(
        q["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "lfe_crossover_above_lowpass")
    );
    assert_eq!(b["candidate"]["frames"], 120013);
    for stage in ["source", "residual", "mix", "master", "lfe"] {
        let name = format!("rebuilt-{stage}.wav");
        cli(w, &format!("run recipe.json --until {stage} -o {name}"), 0);
        let a = Audio::read(&w.join(&name)).unwrap();
        assert_eq!(
            a.frames(),
            if matches!(stage, "source" | "residual") {
                96013
            } else {
                120013
            }
        );
    }
    let unpack = w.join("relocated");
    let mut zip =
        zip::ZipArchive::new(std::fs::File::open(w.join("package.zip")).unwrap()).unwrap();
    zip.extract(&unpack).unwrap();
    std::fs::remove_file(w.join("studio.wav")).unwrap();
    cli(&unpack, "run recipe.json -o recovered.wav", 0);
    assert_eq!(
        io::hash(unpack.join("recovered.wav")).unwrap(),
        io::hash(w.join("master.adm.wav")).unwrap()
    );
}

#[test]
fn p1_cross_band_warning_and_sections() {
    let d = fixture(96013);
    let w = d.path();
    let edit = cli(
        w,
        "lfe crossover scene.json --stem kick --mode lr4_complementary --frequency 100 -o cross.json",
        0,
    );
    assert_eq!(edit["warnings"][0]["code"], "lfe_crossover_above_lowpass");
    let report = cli(w, "lfe align cross.json --band 30,100", 0);
    assert_eq!(report["alignment"]["sections"][0]["id"], "chorus_1");
    let v = cli(w, "analyze source.wav --timeline --end 0.02", 0);
    assert!(v["timeline"]["statistics"]["short_term_lufs"].is_null());
}

#[test]
fn matched_saturation_uses_automated_blend_before_rms() {
    use mr_engine::mix::{bind_dsp_versions, mix};
    let dir = fixture(48000);
    let w = dir.path();
    for kind in ["tube", "tanh"] {
        let file = format!("{kind}.json");
        effect(
            w,
            "saturation",
            &format!("--topology {kind} --amount 48 --mix 0.5 --match-level"),
            &file,
        );
        let edited = format!("auto-{kind}.json");
        cli(
            w,
            &format!(
                "automation {file} --object vocal --index 0 --parameter mix --sample 24000 --value 0.5 -o {edited}"
            ),
            0,
        );
        let (mut s, m) = read_scene(w, &edited);
        let current = mix(&s, &m, Some(w)).unwrap();
        assert_eq!(current.report["dsp"][0]["dsp_version"], 4);
        assert!(current.objects.data == p1_mix(w, &file).objects.data);

        // Old tube logs have v3, other saturation topologies were unversioned.
        let mut old = current.report.clone();
        let node = old["dsp"][0].as_object_mut().unwrap();
        if kind == "tube" {
            node.insert("dsp_version".into(), 3.into());
        } else {
            node.remove("dsp_version");
        }
        bind_dsp_versions(&mut s, &old).unwrap();
        let historic = mix(&s, &m, Some(w)).unwrap();
        assert!(historic.objects.data != current.objects.data);
        assert!(historic.objects.data == mix(&s, &m, None).unwrap().objects.data);
        bind_dsp_versions(&mut s, &current.report).unwrap();
        assert!(current.objects.data == mix(&s, &m, None).unwrap().objects.data);

        let fx = &mut s.chains.get_mut("vocal").unwrap()[0];
        fx.mix = Some(0.);
        fx.automation.get_mut("mix").unwrap()[0].value = 1.;
        let mut lanes = Audio::read(&w.join("vocal.wav")).unwrap().data;
        let dry = lanes.clone();
        mr_dsp::process::process(48000, &mut lanes, fx, None).unwrap();
        assert!(lanes[0][32000..] != dry[0][32000..]);
        assert!((mr_analysis::power(&lanes[0]) - mr_analysis::power(&dry[0])).abs() < 1e-7);
    }
}

#[test]
fn direct_and_ambience_motion_are_independent() {
    let d = fixture(48000);
    let w = d.path();
    cli(
        w,
        "object split scene.json --object vocal --topology direct_ambience -o da.json",
        0,
    );
    for (i, first) in ["vocal:ambience", "vocal"].iter().enumerate() {
        // The whole-object edit also exercises migration of legacy snapshots.
        cli(
            w,
            &format!(
                "object move da.json --object {first} --sample 25600 --left-xyz=-0.9,1,0.6 --right-xyz=0.9,1,0.6 -o late{i}.json"
            ),
            0,
        );
        cli(
            w,
            &format!(
                "object move late{i}.json --object vocal:direct --sample 10240 --xyz=0.45,1,0 -o early{i}.json"
            ),
            0,
        );
        let (s, m) = read_scene(w, &format!("early{i}.json"));
        let tracks = s.tracks();
        assert_eq!(tracks[4].events.len(), 1);
        assert_eq!(tracks[4].events[0].position, [0.45, 1., 0.]);
        assert_eq!(tracks[5].events[0].sample, 25600);
        assert_eq!(tracks[6].events[0].position, [0.9, 1., 0.6]);
        let a = mr_engine::mix::mix(&s, &m, None).unwrap();
        let v = mr_engine::adm::write(&s, &a, &w.join(format!("out{i}.wav")), -6., None).unwrap();
        assert_eq!(v["updates"], 3);
    }
    cli(
        w,
        "object move early0.json --object vocal:direct --sample 25600 --xyz=-0.4,1,0 -o bad.json",
        2,
    );
    cli(
        w,
        "object move early0.json --object vocal:direct --sample 25600 --xyz=-0.4,1,0 --allow-lr-flip -o both.json",
        0,
    );
    let (s, m) = read_scene(w, "both.json");
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    let v = mr_engine::adm::write(&s, &a, &w.join("both.wav"), -6., None).unwrap();
    assert_eq!(v["updates"], 4);
    cli(
        w,
        "object move both.json --object vocal:ambience --sample 32768 --xyz=0.5,1,0 -o bad.json",
        2,
    );
    cli(
        w,
        "object move both.json --object vocal:direct --sample 32768 --size 0.5 -o bad.json",
        2,
    );
    cli(
        w,
        "object move both.json --object vocal --sample 32768 --size 0.5 -o size.json",
        0,
    );
    cli(
        w,
        "object move size.json --object vocal --sample 5120 --size 0.25 -o earlier-size.json",
        0,
    );
    let (s, _) = read_scene(w, "earlier-size.json");
    for t in &s.tracks()[4..7] {
        assert!(
            t.events
                .iter()
                .filter(|m| m.sample < 32768)
                .all(|m| m.size == 0.25)
        );
        assert_eq!(t.events.last().unwrap().size, 0.5);
    }
}

#[test]
fn editable_ir_can_live_beside_packed_responses() {
    let d = fixture(32001);
    let w = d.path();
    std::fs::create_dir(w.join("frozen/ir")).unwrap();
    let path = w.join("frozen/ir/hall.wav");
    Audio::new(vec![vec![0.6, 0.1]]).write(&path).unwrap();
    let edit = cli(
        w,
        "aux reverb scene.json --aux hall --ir frozen/ir/hall.wav --object vocal -o room.json",
        0,
    );
    let v = cli(w, "scene validate room.json", 0);
    assert_eq!(v["aux"][0]["effect"]["ir"], "frozen/ir/hall.wav");
    let (s, _) = read_scene(w, "room.json");
    assert_eq!(s.hash().unwrap(), edit["spec_sha256"]);
    assert!(mr_analysis::power(p1_mix(w, "room.json").objects.data.last().unwrap()) > 0.);
    std::fs::write(path, b"changed").unwrap();
    cli(w, "scene validate room.json", 2);
}

#[test]
fn aux_automation_reaches_the_delivery_boundary() {
    let d = fixture(48000);
    let w = d.path();
    for cmd in [
        "scene tail scene.json --tail-padding-samples 48000 -o tail.json",
        "aux delay tail.json --object vocal --aux hall --delay-ms 500 -o delay.json",
        "aux automate delay.json --aux hall --return 1 --off --sample 60000 --ramp-samples 0 -o mute.json",
        "aux automate mute.json --aux hall --object vocal --off --at 1.9 -o send.json",
        "aux move send.json --aux hall --return 1 --at 1.1 --xyz=0,-1,0.7 -o moved.json",
    ] {
        cli(w, cmd, 0);
    }
    let (s, m) = read_scene(w, "moved.json");
    let a = mr_engine::mix::mix(&s, &m, None).unwrap();
    let wet = a.objects.data.last().unwrap();
    assert!(mr_analysis::power(&wet[48000..60000]) > 1e-6);
    assert!(wet[60000..].iter().all(|&v| v == 0.));
    assert_eq!(s.tracks().last().unwrap().events[0].sample, 52736);
    mr_engine::adm::write(&s, &a, &w.join("tail.wav"), -6., None).unwrap();
    for cmd in [
        "aux automate delay.json --aux hall --return 1 --off --sample 96000 --ramp-samples 0 -o bad.json",
        "aux move delay.json --aux hall --return 1 --at 1.99 --xyz=0,-1,0.7 -o bad.json",
        "automation delay.json --object vocal --off --sample 60000 --ramp-samples 0 -o bad.json",
    ] {
        cli(w, cmd, 2);
    }
}

#[test]
fn dsp_v5_harmonic_bass_and_linked_resonance() {
    use mr_engine::mix::{bind_dsp_versions, mix};
    let d = fixture(48000);
    let w = d.path();

    // 1. Analytic harmonic_bass keeps pre/post silence clean and isolates v5 vs legacy replay.
    let mut burst = vec![0f32; 48000];
    for (i, slot) in burst[24000..30000].iter_mut().enumerate() {
        let t = i as f64 / 48000.;
        let env = (t / 0.002).min(1.) * (-35. * t).exp();
        *slot = (0.8 * env * (TAU * 60. * t).sin()) as f32;
    }
    let hb = effect(w, "harmonic_bass", "--second 0.3 --third 0", "hb.json");
    let mut clean = vec![burst.clone()];
    mr_dsp::process::process(48000, &mut clean, &hb, None).unwrap();
    assert!(clean[0][..24000].iter().all(|&v| v == 0.));
    assert!(clean[0][36000..].iter().all(|&v| v.abs() < 1e-7));
    let mut legacy_fx = hb.clone();
    legacy_fx.replay_dsp_version = Some(2);
    let mut legacy = vec![burst];
    mr_dsp::process::process(48000, &mut legacy, &legacy_fx, None).unwrap();
    let old_tail = legacy[0][36000..]
        .iter()
        .map(|v| v.abs())
        .fold(0f32, f32::max);
    assert!(old_tail > 1e-5);

    // 2. Scene logging, cache isolation, and historical replay for harmonic_bass and resonance.
    cli(
        w,
        "dsp resonance hb.json --object kick --min-hz 60 --max-hz 200 --threshold 6 --max-cut-db 6 -o v5.json",
        0,
    );
    cli(
        w,
        "dsp resonance hb.json --object kick --min-hz 60 --max-hz 200 --threshold 6 --max-cut-db 6 --unlinked -o unlinked.json",
        0,
    );
    let (mut s, m) = read_scene(w, "v5.json");
    let current = mix(&s, &m, Some(w)).unwrap();
    assert_eq!(current.report["dsp"][0]["dsp_version"], 5);
    assert_eq!(current.report["dsp"][1]["dsp_version"], 5);
    assert_eq!(
        current.objects.data,
        mix(&s, &m, None).unwrap().objects.data
    );

    let (mut su, mu) = read_scene(w, "unlinked.json");
    let unlinked = mix(&su, &mu, Some(w)).unwrap();
    assert_eq!(unlinked.report["dsp"][0]["bus"], "kick");
    assert!(unlinked.report["dsp"][0].get("dsp_version").is_none());
    assert_eq!(unlinked.report["dsp"][1]["bus"], "vocal");
    assert_eq!(unlinked.report["dsp"][1]["dsp_version"], 5);
    assert!(
        bind_dsp_versions(
            &mut su,
            &json!({"dsp":[{"bus":"kick","index":0,"dsp_version":5}]})
        )
        .is_err()
    );

    let mut old_log = current.report.clone();
    for node in old_log["dsp"].as_array_mut().unwrap() {
        node.as_object_mut().unwrap().remove("dsp_version");
    }
    bind_dsp_versions(&mut s, &old_log).unwrap();
    let historic = mix(&s, &m, Some(w)).unwrap();
    assert!(historic.report["dsp"][0].get("dsp_version").is_none());
    assert!(historic.report["dsp"][1].get("dsp_version").is_none());
    assert!(historic.objects.data != current.objects.data);
    assert_eq!(
        historic.objects.data,
        mix(&s, &m, None).unwrap().objects.data
    );
    bind_dsp_versions(&mut s, &current.report).unwrap();
    assert_eq!(
        mix(&s, &m, Some(w)).unwrap().objects.data,
        current.objects.data
    );
}

#[test]
fn p2_declip_scan_and_prepare() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    let n = 48013;
    let mut a = Audio::new(vec![vec![0.; n]; 2]);
    let mut expected = a.clone();
    for (ch, level, sign) in [(0, 0.83, 1.), (1, 1., -1.)] {
        for i in 0..n {
            let t = i as f64 - 8192.;
            let v = (sign * level * 1.14 * (t * 0.051).cos() * (-t * t / 20000.).exp()) as f32;
            expected.data[ch][i] = v;
            a.data[ch][i] = v.clamp(-level as f32, level as f32);
        }
    }
    a.write(&w.join("clip.wav")).unwrap();
    let scan = cli(w, "scan clip.wav -o scan.json", 0);
    let evidence = &scan["evidence"]["declip"];
    assert_eq!(evidence["clip_type"], "mixed");
    assert_eq!(
        evidence["interval_types"],
        json!(["sub_fullscale_limiter", "hard_fullscale"])
    );
    let dry = cli(
        w,
        "prepare clip.wav --scan scan.json --declip-method ar --dry-run -o dry",
        0,
    );
    assert!(!w.join("dry").exists());
    let v = cli(w, "prepare clip.wav --declip-method ar -o ar", 0);
    assert_eq!(v["applied"], dry["would_apply"]);
    assert_eq!(v["applied"]["declip"], evidence["intervals"]);
    assert_eq!(v["applied"]["declip_ar"]["repaired"], 2);
    assert_eq!(v["offset"], 0);
    assert_eq!(v["frames"], n);
    let b = Audio::read(&w.join("ar/clean_source.wav")).unwrap();
    let (mut before, mut after) = (0., 0.);
    for ((&x, &y), &original) in a
        .data
        .iter()
        .flatten()
        .zip(b.data.iter().flatten())
        .zip(expected.data.iter().flatten())
    {
        if x == original {
            assert_eq!(x.to_bits(), y.to_bits());
        }
        before += (x - original).powi(2);
        after += (y - original).powi(2);
    }
    assert!(after < before * 0.1, "{after} vs {before}");
    let spec = json!({"schema_version":1,"declip_method":"ar","evidence_ids":["declip"]});
    io::save(&w.join("ar.json"), &spec).unwrap();
    let from_file = cli(
        w,
        "prepare clip.wav --scan scan.json --spec ar.json -o spec",
        0,
    );
    assert_eq!(from_file["clean_source_sha256"], v["clean_source_sha256"]);
    let old_spec = json!({"schema_version":1,"declip_precondition":true,"evidence_ids":["declip"]});
    io::save(&w.join("old.json"), &old_spec).unwrap();
    let old = cli(
        w,
        "prepare clip.wav --scan scan.json --spec old.json -o old",
        0,
    );
    assert_eq!(old["applied"]["declip_method"], "hermite");
    let default = cli(
        w,
        "prepare clip.wav --scan scan.json --declip -o default",
        0,
    );
    assert_eq!(old["clean_source_sha256"], default["clean_source_sha256"]);
    let off = cli(w, "prepare clip.wav --scan scan.json -o off", 0);
    assert_eq!(off["clean_source_sha256"], scan["source_sha256"]);

    for (i, change) in [
        json!({"declip_method":true}),
        json!({"declip_method":"bad"}),
        json!({"evidence_ids":[]}),
        json!({"declip_precondition":false}),
    ]
    .iter()
    .enumerate()
    {
        let mut bad = spec.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        io::save(&w.join(format!("bad{i}.json")), &bad).unwrap();
        cli(
            w,
            &format!("prepare clip.wav --scan scan.json --spec bad{i}.json -o bad"),
            2,
        );
    }
    for flag in ["--declip-method bad", "--declip-method ar --spec ar.json"] {
        cli(
            w,
            &format!("prepare clip.wav --scan scan.json {flag} -o bad"),
            2,
        );
    }
    let mut forged = scan;
    forged["evidence"]["declip"]["intervals"][0][1] = json!(1);
    io::save(&w.join("fake.json"), &forged).unwrap();
    cli(
        w,
        "prepare clip.wav --scan fake.json --declip-method ar -o bad",
        2,
    );
    cli(
        w,
        "prepare ar/clean_source.wav --declip-method ar -o bad",
        2,
    );
    assert!(!w.join("bad").exists());
}

#[test]
fn p2_declip_native_rate_before_resample() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    let n = 44113;
    let mut clipped = Audio {
        rate: 44100,
        mask: None,
        data: vec![vec![0.; n]; 2],
    };
    let mut clean = clipped.clone();
    for (ch, level, sign) in [(0, 0.83, 1.), (1, 0.92, -1.)] {
        for i in 0..n {
            let t = i as f64 - 8192.;
            let burst = (sign * level * 1.14 * (t * 0.051).cos() * (-t * t / 8000.).exp()) as f32;
            let sub = 0.06 * (TAU * 6. * i as f64 / 44100.).sin() as f32;
            let v = burst + sub;
            clean.data[ch][i] = v;
            clipped.data[ch][i] = v.clamp(-level as f32, level as f32);
        }
    }
    clipped.write(&w.join("clip44.wav")).unwrap();
    clean.write(&w.join("clean44.wav")).unwrap();

    // Build native-rate scan report directly so this test runs offline without mdrmeter.
    let mut scan = mr_analysis::characterize(&clipped).unwrap();
    let mut ev = mr_analysis::defects(&clipped);
    let low = scan["spectrum"]["below_20_db"].as_f64();
    ev["infrasonic"] =
        json!({"confirmed": low.is_some_and(|v| v > -25.), "power_db": low, "threshold_db": -25});
    scan["evidence"] = ev;
    scan["source_sha256"] = io::hash(w.join("clip44.wav")).unwrap().into();
    scan["schema_version"] = json!(1);
    assert_eq!(scan["evidence"]["declip"]["confirmed"], true);
    assert_eq!(
        scan["evidence"]["declip"]["intervals"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(scan["evidence"]["infrasonic"]["confirmed"], true);
    io::save(&w.join("scan44.json"), &scan).unwrap();

    let native = cli(
        w,
        "prepare clip44.wav --scan scan44.json --declip-method ar -o native",
        0,
    );
    assert_eq!(native["sample_rate"], 44100);
    assert!(native["applied"].get("resample").is_none());
    assert_eq!(
        Audio::read(&w.join("native/clean_source.wav"))
            .unwrap()
            .rate,
        44100
    );
    Audio::at_rate(vec![vec![0.; 4800]; 2], 96000)
        .write(&w.join("other.wav"))
        .unwrap();
    cli(w, "prepare other.wav -o bad", 2);
    assert!(!w.join("bad").exists());

    // Reject --resample when input is already 48 kHz.
    Audio::new(vec![vec![0.; 4800]; 2])
        .write(&w.join("already48.wav"))
        .unwrap();
    cli(w, "prepare already48.wav --resample -o bad", 2);
    cli(w, "resample already48.wav --rate 96000 -o bad.wav", 2);
    let down = cli(w, "resample already48.wav --rate 44100 -o down.wav", 0);
    assert_eq!(down["output_rate"], 44100);
    assert_eq!(Audio::read(&w.join("down.wav")).unwrap().frames(), 4410);

    // Dry-run matches real execution applied fields and writes nothing to output.
    let dry = cli(
        w,
        "prepare clip44.wav --scan scan44.json --declip-method ar --resample --highpass 20 --highpass-order linear --dry-run -o dry",
        0,
    );
    assert!(!w.join("dry").exists());

    let prepared = cli(
        w,
        "prepare clip44.wav --scan scan44.json --declip-method ar --resample --highpass 20 --highpass-order linear -o prepared",
        0,
    );
    assert_eq!(prepared["applied"], dry["would_apply"]);
    assert_eq!(prepared["sample_rate"], 48000);
    assert_eq!(prepared["offset"], 0);
    assert_eq!(prepared["applied"]["declip_ar"]["repaired"], 2);
    assert_eq!(prepared["applied"]["resample"]["from_rate"], 44100);
    assert_eq!(prepared["applied"]["resample"]["to_rate"], 48000);
    assert_eq!(prepared["applied"]["resample"]["resampler"], "soxr VHQ");
    assert_eq!(
        prepared["applied"]["resample"]["compensated_delay_samples"],
        0
    );
    assert_eq!(prepared["applied"]["highpass_hz"], 20.0);
    assert_eq!(prepared["applied"]["highpass_order"], "linear");
    assert_eq!(
        prepared["frames"],
        prepared["applied"]["resample"]["output_frames"]
    );
    let out_audio = Audio::read(&w.join("prepared/clean_source.wav")).unwrap();
    out_audio.stereo().unwrap();
    assert_eq!(
        out_audio.frames(),
        prepared["frames"].as_u64().unwrap() as usize
    );
    assert!(
        prepared["after"]["spectrum"]["below_20_db"]
            .as_f64()
            .unwrap()
            < scan["spectrum"]["below_20_db"].as_f64().unwrap() - 20.
    );

    // Spec-file equivalence and error checks.
    let spec =
        json!({"schema_version":1,"resample":true,"declip_method":"ar","evidence_ids":["declip"]});
    io::save(&w.join("spec44.json"), &spec).unwrap();
    let from_cli = cli(
        w,
        "prepare clip44.wav --scan scan44.json --declip-method ar --resample -o ar_only",
        0,
    );
    let from_spec = cli(
        w,
        "prepare clip44.wav --scan scan44.json --spec spec44.json -o from_spec",
        0,
    );
    assert_eq!(
        from_spec["clean_source_sha256"],
        from_cli["clean_source_sha256"]
    );
    cli(
        w,
        "prepare clip44.wav --scan scan44.json --spec spec44.json --resample -o bad",
        2,
    );
    io::save(
        &w.join("bad_spec.json"),
        &json!({"schema_version":1,"resample":"yes"}),
    )
    .unwrap();
    cli(
        w,
        "prepare clip44.wav --scan scan44.json --spec bad_spec.json -o bad",
        2,
    );

    // Verify native-rate declip-then-resample preserves reconstruction quality
    // whereas resampling clipped 44.1 kHz first erases sub-FS plateaus.
    cli(w, "resample clip44.wav -o naive48.wav", 0);
    cli(w, "resample clean44.wav -o ref48.wav", 0);
    let naive = Audio::read(&w.join("naive48.wav")).unwrap();
    let ref48 = Audio::read(&w.join("ref48.wav")).unwrap();
    let repaired48 = Audio::read(&w.join("ar_only/clean_source.wav")).unwrap();
    assert_eq!(
        mr_analysis::clipping::evidence(&naive)["intervals"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "soxr VHQ ringing erases sub-FS plateaus on 44.1->48k"
    );
    let mse = |a: &Audio, b: &Audio| -> f64 {
        a.data
            .iter()
            .flatten()
            .zip(b.data.iter().flatten())
            .map(|(&x, &y)| f64::from(x - y).powi(2))
            .sum()
    };
    assert!(
        mse(&repaired48, &ref48) < mse(&naive, &ref48) * 0.2,
        "native-rate AR declip before resample should greatly beat naive resample"
    );
}

#[test]
fn p2_restore_requires_postprocessing_and_local_weights() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    Audio::new(vec![vec![0.; 48013]; 2])
        .write(&w.join("stem.wav"))
        .unwrap();
    for options in ["--postprocess none", "--postprocess auto --dry-run", ""] {
        cli(
            w,
            &format!(
                "stems restore stem.wav --model apollo_vocals {options} -o restored.wav --report audit.json"
            ),
            2,
        );
        assert!(!w.join("restored.wav").exists() && !w.join("audit.json").exists());
    }
}

#[test]
#[ignore = "requires offline Apollo MLX weights and local dsee-compat postprocess"]
fn p2_restore_and_freeze() -> anyhow::Result<()> {
    let d = io::tempdir_in(std::env::temp_dir())?;
    let w = d.path();
    let n = 65627;
    let mut a = Audio::new(vec![
        (0..n)
            .map(|i| {
                let t = TAU * i as f64 / 48000.;
                (0.23 * (432. * t).sin() + 0.05 * (17000. * t).sin()) as f32
            })
            .collect(),
        vec![0.; n],
    ]);
    a.mask = Some(3);
    a.data[0][2056] = 1.15;
    a.write(&w.join("stem.wav"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_mremix"))
        .current_dir(w)
        .env("MREMIX_WORK_DIR", w)
        .args([
            "stems",
            "restore",
            "stem.wav",
            "--model",
            "apollo_vocals",
            "--postprocess",
            "auto",
            "-o",
            "restored.wav",
            "--offline",
            "--report",
            "audit.json",
            "--json",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let v = io::json(&w.join("audit.json"))?;
    assert_eq!(v["source_sha256"], io::hash(w.join("stem.wav"))?);
    assert_eq!(v["output_sha256"], io::hash(w.join("restored.wav"))?);
    assert_eq!(v["postprocess"]["reference_delay"], 0);
    assert_eq!(v["postprocess"]["parameters"]["mix"], "auto");
    assert_eq!(v["inference"]["outputs"].as_array().unwrap().len(), 1);
    assert!(
        v["protected_band_200_8000"][0]["correlation"]
            .as_f64()
            .unwrap()
            > 0.9999
    );
    let result = Audio::read(&w.join("restored.wav"))?;
    assert_eq!((result.frames(), result.mask), (n, a.mask));
    assert!(result.data[1].iter().all(|&s| s == 0.));
    assert!(result.data[0][2056] > 0.8);
    assert_ne!(result.data[0], a.data[0]);
    cli(
        w,
        "stems freeze stem.wav restored=restored.wav -o frozen",
        0,
    );
    cli(w, "verify frozen/stems_manifest.json", 0);
    Ok(())
}

#[test]
fn profile_preserves_hpss_output_and_reports_both_passes() -> anyhow::Result<()> {
    let d = fixture(16385);
    let w = d.path();
    let run = |profile: &str, dest: &str| {
        Command::new(env!("CARGO_BIN_EXE_mremix"))
            .current_dir(w)
            .env("MREMIX_PROFILE", profile)
            .env("MREMIX_WORK_DIR", w)
            .args([
                "residual",
                "frozen/stems_manifest.json",
                "--method",
                mr_spec::scene::TRANSIENT_WIENER,
                "--offline",
                "--json",
                "-o",
                dest,
            ])
            .output()
    };
    let plain = run("0", "plain.wav")?;
    let timed = run("profile.json", "timed.wav")?;
    assert!(plain.status.success() && timed.status.success());
    assert_eq!(plain.stdout, timed.stdout);
    assert_eq!(
        io::hash(w.join("plain.wav"))?,
        io::hash(w.join("timed.wav"))?
    );

    let trace = io::json(&w.join("profile.json"))?;
    assert_eq!(trace["cmd"], "residual");
    let spans = trace["spans"].as_array().unwrap();
    let split = spans
        .iter()
        .find(|s| s["name"] == "decompose:split")
        .unwrap();
    for name in [
        "decompose:hpss_transients",
        "decompose:accumulate:1024",
        "decompose:accumulate:4096",
    ] {
        assert!(
            spans
                .iter()
                .any(|s| s["name"] == name && s["parent"] == split["id"])
        );
    }
    Ok(())
}

#[test]
#[cfg(unix)]
fn exported_split_seeds_verified_cache_without_copying_pcm() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::MetadataExt};
    let d = fixture(48013);
    let w = d.path();
    cli(
        w,
        "decompose frozen/stems_manifest.json --work-dir . -o split",
        0,
    );
    let path = fs::read_dir(w)?
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".mremix-split-")
        })
        .unwrap()
        .path();
    let exported = w.join("split/kick.wav");
    let cached = path.join("kick.wav");
    assert_eq!(exported.metadata()?.ino(), cached.metadata()?.ino());
    assert_eq!(cli(w, "clean --work-dir .", 0)["bytes"], 0);
    let normal = cli(w, "analyze scene.json", 0);
    assert_eq!(cli(w, "analyze scene.json --work-dir .", 0), normal);
    let original = io::hash(&exported)?;
    fs::remove_file(&cached)?;
    fs::write(&cached, b"broken")?;
    cli(w, "analyze scene.json --work-dir .", 2);
    fs::remove_file(&cached)?;
    fs::hard_link(&exported, &cached)?;
    cli(w, "clean --work-dir . --apply", 0);
    assert!(!path.exists());
    assert_eq!(io::hash(&exported)?, original);
    Ok(())
}

#[test]
fn p2_hpss_scene_split_residual_and_cache() -> anyhow::Result<()> {
    let d = fixture(48013);
    let w = d.path();
    let method = mr_spec::scene::TRANSIENT_WIENER;
    let args = format!("frozen/stems_manifest.json --method {method}");
    let preview = cli(w, &format!("decompose {args} --dry-run -o split"), 0);
    assert!(!w.join("split").exists());
    assert_eq!(preview["hpss"]["transient_window"], 1024);
    assert_eq!(preview["hpss"]["harmonic_window"], 4096);
    let v = cli(w, &format!("decompose {args} -o split"), 0);
    assert_eq!(preview["hpss"], v["hpss"]);
    assert!(v["max_reconstruction_error"].as_f64().unwrap() < 1e-6);
    assert_eq!(v, cli(w, &format!("residual {args} -o front.wav"), 0));
    assert_eq!(
        io::hash(w.join("front.wav"))?,
        io::hash(w.join("split/residual.wav"))?
    );
    cli(w, &format!("scene init {args} -o hpss.json"), 0);
    let (old, m) = read_scene(w, "scene.json");
    let (new, _) = read_scene(w, "hpss.json");
    assert_eq!(old.method, "multichannel_wiener");
    assert_eq!(new.method, method);
    assert_ne!(old.hash()?, new.hash()?);
    let original = mr_engine::mix::decompose(&old, &m, Some(w))?;
    let fresh = mr_engine::mix::decompose(&new, &m, None)?;
    assert_ne!(original.stems[0].data, fresh.stems[0].data);
    for _ in 0..2 {
        let cached = mr_engine::mix::decompose(&new, &m, Some(w))?;
        assert_eq!(cached.residual.data, fresh.residual.data);
        for (i, name) in ["kick", "vocal"].iter().enumerate() {
            assert_eq!(cached.stems[i].data, fresh.stems[i].data);
            assert_eq!(
                cached.stems[i].data,
                Audio::read(&w.join(format!("split/{name}.wav")))?.data
            );
        }
    }
    assert_eq!(cli(w, "clean --work-dir .", 0)["caches"], 2);
    Ok(())
}

#[test]
#[ignore = "requires local 7.1.4 and binaural renderers"]
fn p2_hpss_delivery_round_trip() {
    let d = fixture(144017);
    let w = d.path();
    cli(
        w,
        "scene init frozen/stems_manifest.json --method multichannel_wiener_transient -o hpss.json",
        0,
    );
    cli(w, "master limit hpss.json -o final.json", 0);
    check_release(w);
}

#[test]
fn external_structure_freezes_without_inference() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    Audio::new(vec![vec![0.; 48000]; 2])
        .write(&w.join("input.wav"))
        .unwrap();
    let timeline = json!({"bpm":120,"beats":[0.0,0.5],"downbeats":[0.0],"segments":[
        {"label":"verse","start":0.0,"end":0.5},
        {"label":"verse","start":0.5,"end":1.0}
    ]});
    io::save(&w.join("times.json"), &timeline).unwrap();
    let cmd = "structure input.wav --from-json times.json -o song.json";
    let dry = cli(w, &format!("{cmd} --dry-run"), 0);
    assert_eq!(dry["beats"], json!([0, 24000]));
    assert!(!w.join("song.json").exists());
    let song = cli(w, cmd, 0);
    assert_eq!(
        song["annotations_sha256"],
        io::hash(w.join("times.json")).unwrap()
    );
    assert_eq!(song["sections"][1]["id"], "verse_2");
    cli(
        w,
        "stems freeze input.wav --structure song.json -o frozen",
        0,
    );
    let manifest = io::json(&w.join("frozen/stems_manifest.json")).unwrap();
    assert_eq!(manifest["structure"], song);
    for (i, bad) in [
        json!({"beats":[0.0,0.000001]}),
        json!({"beats":[1.0]}),
        json!({"beats":[0.0],"source_sha256":"wrong"}),
        json!({"segments":[{"label":"a","start":0,"end":0.6},{"label":"b","start":0.5,"end":0.9}]}),
    ]
    .iter()
    .enumerate()
    {
        io::save(&w.join(format!("bad{i}.json")), bad).unwrap();
        cli(
            w,
            &format!("structure input.wav --from-json bad{i}.json -o bad-out.json"),
            2,
        );
        assert!(!w.join("bad-out.json").exists());
    }
}

fn adjacent_moves(w: &Path) -> (mr_spec::scene::Scene, mr_spec::frozen::Manifest) {
    for cmd in [
        "scene tail scene.json --tail-padding-samples 1001 -o tail.json",
        "object split tail.json --object vocal --topology center_mid -o center.json",
        "object move center.json --object vocal --sample 512 --ramp-frames-512 1 --xyz=0.2,1,0 -o move.json",
        "object move move.json --object vocal --sample 1024 --ramp-frames-512 1 --xyz=0.3,1,0 -o end.json",
    ] {
        cli(w, cmd, 0);
    }
    let p = w.join("end.json");
    let mut s: mr_spec::scene::Scene = io::load(&p).unwrap();
    let m = s.resolve(&p, None).unwrap();
    (s, m)
}

#[test]
fn native_48k_tail_and_motion_baseline() {
    let d = fixture(24001);
    let (s, m) = adjacent_moves(d.path());
    let mix = mr_engine::mix::mix(&s, &m, None).unwrap();
    assert_eq!((mix.objects.rate, mix.objects.frames()), (48000, 25002));
    let (receipt, _) =
        mr_qc::write_exact(&s, &m, &mr_qc::Gain::fixed(-6.), &d.path().join("adm.wav")).unwrap();
    assert_eq!(receipt["frames"], 25002);
    assert_eq!(receipt["updates"], 2);
}

#[test]
fn native_half_frame_matches_seconds_beats_sections_and_motion() {
    let d = fixture_rate(160000, 44100);
    let w = d.path();
    io::save(
        &w.join("seconds.json"),
        &json!({"beats":[3.245],"downbeats":[3.245],
            "segments":[{"label":"verse","start":3.245,"end":3.5}]}),
    )
    .unwrap();
    let song = cli(
        w,
        "structure source.wav --from-json seconds.json -o imported.json",
        0,
    );
    assert_eq!(song["beats"][0], 143105);
    cli(
        w,
        "stems freeze source.wav vocal=vocal.wav --structure imported.json -o timed",
        0,
    );
    cli(
        w,
        "scene init timed/stems_manifest.json --empty -o timed.json",
        0,
    );
    cli(
        w,
        "object add timed.json --object vocal --topology center_mid -o mono.json",
        0,
    );
    for when in ["--at 3.245", "--beat 1", "--bar 1", "--section verse_1"] {
        let v = cli(
            w,
            &format!("object move mono.json --object vocal {when} --xyz=0.2,1,0 --dry-run"),
            0,
        );
        let event = &v["scene"]["objects"][0]["moves"][0];
        assert_eq!(event["requested"], 143105);
        assert_eq!(event["sample"], 143360);
    }
    let v = cli(
        w,
        "lfe automate mono.json --silent --start 3.245 --end 3.5 --dry-run",
        0,
    );
    assert_eq!(v["scene"]["low_end"]["silent"][0], json!([143105, 154350]));
}

#[test]
fn resample_checks_original_wave_speaker_mask() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    let mut audio = Audio::new(vec![vec![0.1; 4800]; 2]);
    audio.mask = Some(0x30);
    for file in ["rear.wav", "rear.wave"] {
        audio.write(&w.join(file)).unwrap();
        for option in ["--dry-run", ""] {
            let v = cli(
                w,
                &format!("resample {file} --rate 44100 -o bad.wav {option}"),
                2,
            );
            assert_eq!(v["message"], "expected stereo L/R");
            assert!(!w.join("bad.wav").exists());
            assert!(!w.join("bad.provenance.json").exists());
        }
    }
    audio.mask = Some(3);
    audio.write(&w.join("lr.wav")).unwrap();
    cli(w, "resample lr.wav --rate 44100 -o good.wav", 0);
    assert_eq!(Audio::read(&w.join("good.wav")).unwrap().rate, 44100);
}

#[test]
fn resample_accepts_stereo_formats_outside_the_project_decoder() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    io::exec(Command::new(io::python()).current_dir(w).args([
        "-B",
        "-c",
        r#"
import numpy as np, soundfile as sf
for subtype in ("DOUBLE", "PCM_U8"):
    sf.write(subtype + ".wav", np.zeros((960, 2)), 96000, subtype=subtype)
"#,
    ]))
    .unwrap();
    for format in ["DOUBLE", "PCM_U8"] {
        let cmd = format!("resample {format}.wav --rate 44100 -o {format}-out.wav");
        let dry = cli(w, &format!("{cmd} --dry-run"), 0);
        assert!(!w.join(format!("{format}-out.wav")).exists());
        let actual = cli(w, &cmd, 0);
        assert_eq!(dry["frames"], actual["frames"]);
        assert_eq!(dry["rate"], actual["sample_rate"]);
        assert_eq!(actual["output_frames"], 441);
    }
}

#[test]
fn native_timeline_and_mixed_rate_rejection() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    for rate in [44100, 48000] {
        Audio::at_rate(vec![vec![0.1; 44100]; 2], rate)
            .write(&w.join(format!("{rate}.wav")))
            .unwrap();
    }
    io::save(
        &w.join("time.json"),
        &json!({"beats":[0.,0.5],"segments":[{"label":"main","start":0.,"end":1.}]}),
    )
    .unwrap();
    let timeline = cli(
        w,
        "structure 44100.wav --from-json time.json -o structure.json",
        0,
    );
    assert_eq!(timeline["sample_rate"], 44100);
    assert_eq!(timeline["beats"][1], 22050);
    assert_eq!(timeline["sections"][0]["end"], 44100);
    let mut wrong = timeline.clone();
    wrong["sample_rate"] = 48000.into();
    io::save(&w.join("wrong.json"), &wrong).unwrap();
    for option in ["--dry-run", ""] {
        let error = cli(
            w,
            &format!("stems freeze 44100.wav --structure wrong.json -o invalid {option}"),
            2,
        );
        assert_eq!(error["message"], "timeline belongs to another source");
        assert!(!w.join("invalid").exists());
    }
    let dry = cli(
        w,
        "stems freeze 44100.wav --structure structure.json --dry-run -o valid",
        0,
    );
    assert_eq!(dry["structure"], timeline);
    assert!(!w.join("valid").exists());
    cli(w, "stems combine 44100.wav 48000.wav -o bad.wav", 2);
    cli(w, "stems calibrate 44100.wav 48000.wav -o bad.json", 2);
    cli(w, "stems freeze 44100.wav vocal=48000.wav -o invalid", 2);
    assert!(!w.join("invalid").exists());
}

#[test]
fn native_44k_frozen_reconstruction() {
    let d = fixture_rate(25003, 44100);
    let w = d.path();
    for method in mr_spec::scene::METHODS {
        let info = cli(
            w,
            &format!("decompose frozen/stems_manifest.json --method {method} -o {method}"),
            0,
        );
        assert!(info["max_reconstruction_error"].as_f64().unwrap() < 1e-6);
        for stem in ["residual", "kick", "vocal"] {
            let a = Audio::read(&w.join(method).join(format!("{stem}.wav"))).unwrap();
            assert_eq!((a.rate, a.frames()), (44100, 25003));
        }
    }
}

#[test]
fn native_44k_edits_and_filters() {
    let d = fixture_rate(44101, 44100);
    let w = d.path();
    let (s, _) = adjacent_moves(w);
    assert_eq!(s.mix_frames(), 45102);
    let tracks = s.delivery_tracks();
    let events = &tracks.iter().find(|t| !t.events.is_empty()).unwrap().events;
    assert_eq!(
        (events[0].sample, events[0].ramp, events[1].sample),
        (557, 558, 1115)
    );
    let v = cli(
        w,
        "scene tail end.json --fade-in-ms 1 --fade-out-ms 50 -o fades.json",
        0,
    );
    assert_eq!(v["scene"]["fade_in_samples"], 44);
    assert_eq!(v["scene"]["fade_out_samples"], 2205);
    let v = cli(
        w,
        "automation fades.json --object vocal --gain-db -3 --at 0.5 -o gain.json",
        0,
    );
    assert_eq!(v["scene"]["objects"][1]["levels"][0]["sample"], 22050);
    cli(
        w,
        "dsp eq gain.json --object vocal --frequency 22050 -o invalid.json",
        2,
    );
    cli(
        w,
        "dsp eq gain.json --object vocal --frequency 1000 -o eq.json",
        0,
    );
    let meter = cli(w, "lfe solo eq.json --start 0.1 --end 0.6 -o sub.wav", 0);
    let a = Audio::read(&w.join("sub.wav")).unwrap();
    assert_eq!((a.rate, a.frames()), (44100, 22050));
    assert_eq!(meter["frames"], a.frames());
    let dry = cli(w, "analyze end.json --dry-run", 0);
    assert_eq!(dry["sample_rate"], 44100);
    assert_eq!(dry["frames"], s.mix_frames());
    assert_eq!(dry["tracks"], json!(s.tracks()));
}

fn different_rate_ir(w: &Path) {
    let mut x = vec![vec![0.; 4800]; 3];
    x[0][0] = 1.;
    x[1][480] = 0.5;
    x[2][960] = -0.8;
    Audio::new(x).write(&w.join("room.wav")).unwrap();
}
#[test]
fn native_44k_ir_import_is_atomic() {
    let d = fixture_rate(32001, 44100);
    let w = d.path();
    different_rate_ir(w);
    let original = io::hash(w.join("room.wav")).unwrap();
    let cmd = "aux reverb scene.json --aux room --object vocal --ir room.wav -o hall.json";
    let dry = cli(w, &format!("{cmd} --dry-run"), 0);
    assert!(!w.join("hall.ir.wav").exists());
    cli(w, &cmd.replace("--object vocal", "--object missing"), 2);
    assert!(!w.join("hall.ir.wav").exists());
    let v = cli(w, cmd, 0);
    assert_eq!(dry["spec_sha256"], v["spec_sha256"]);
    let reader = io::bwf::Reader::new(std::fs::File::open(w.join("hall.ir.wav")).unwrap()).unwrap();
    assert!(!reader.chunks().iter().any(|c| c.id == *b"PEAK"));
    let effect = &v["scene"]["aux"][0]["effect"];
    assert_eq!(effect["conversion"]["source_sha256"], original);
    assert_eq!(effect["ir"], "hall.ir.wav");
    assert_eq!(io::hash(w.join("room.wav")).unwrap(), original);
    let ir = Audio::read(&w.join("hall.ir.wav")).unwrap();
    assert_eq!((ir.rate, ir.frames(), ir.channels()), (44100, 4410, 3));
    for (i, (lane, gain)) in ir.data.iter().zip([1., 0.5, -0.8]).enumerate() {
        let peak = lane
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap()
            .0;
        assert_eq!(peak, i * 441);
        assert!((lane.iter().sum::<f32>() - gain).abs() < 1e-4);
    }
    std::fs::remove_file(w.join("room.wav")).unwrap();
    assert_eq!(p1_mix(w, "hall.json").objects.rate, 44100);
}

#[test]
fn native_ir_retains_final_tap_and_filter_tail() {
    for (input, project) in [(96000, 44100), (44100, 48000)] {
        let d = fixture_rate(32001, project);
        let w = d.path();
        let tap = input as usize / 100;
        let mut lanes = vec![vec![0.; tap + 1]; 2];
        lanes[0][0] = 1.;
        lanes[1][tap] = -0.75;
        let mut ir = Audio::at_rate(lanes, input);
        for name in ["short", "padded"] {
            ir.write(&w.join(format!("{name}.wav"))).unwrap();
            cli(
                w,
                &format!(
                    "aux reverb scene.json --aux hall --object vocal --ir {name}.wav -o {name}.json"
                ),
                0,
            );
            for lane in &mut ir.data {
                lane.push(0.);
            }
        }
        let a = Audio::read(&w.join("short.ir.wav")).unwrap();
        let b = Audio::read(&w.join("padded.ir.wav")).unwrap();
        assert_eq!(a.data, b.data);
        assert_eq!(a.rate, project);
        assert_eq!(a.data[0][0], 1.);
        assert!(a.data[0][1..].iter().all(|&x| x == 0.));
        let index = project as usize / 100;
        assert!(a.data[1][index] < -0.6);
        assert!(a.data[1][index + 1..].iter().any(|x| x.abs() > 1e-4));
        assert!((a.data[1].iter().sum::<f32>() + 0.75).abs() < 1e-5);
    }
}

#[test]
fn native_44k_master_clock() {
    let d = fixture_rate(44101, 44100);
    let w = d.path();
    let (_, m) = adjacent_moves(w);
    let structure = mr_engine::delivery::structure(&m);
    assert_eq!(structure["beats"][1], 24000);
    assert_eq!(structure["sections"][0]["start"], 24000);
    cli(
        w,
        "lfe automate end.json --silent --start 0.2 --end 0.4 -o mute.json",
        0,
    );
    cli(
        w,
        "master limit mute.json --soft-clip-db 1.5 --clip-threshold-db -20 -o limit.json",
        0,
    );
    let (s, m) = read_scene(w, "limit.json");
    let p = w.join("adm.wav");
    let mut gain = mr_qc::Gain::fixed(-6.);
    gain.soft_clip_threshold = s.mastering.clip_threshold();
    let (receipt, report) = mr_qc::write_exact(&s, &m, &gain, &p).unwrap();
    assert_eq!(receipt["updates"], 2);
    assert_eq!(report["delivery"]["source_frames"], 45102);
    assert_eq!(
        report["delivery"]["target_frames"],
        (45102 * 160 + 73) / 147
    );
    let a = Audio::read(&p).unwrap();
    assert_eq!((a.rate, a.frames()), (48000, (45102 * 160 + 73) / 147));
    assert!(a.data[3][9600..19200].iter().all(|&v| v == 0.));
    assert!(a.data[3][..9000].iter().any(|&v| v != 0.));
    let mut bad = report;
    bad["delivery"]["resampler"] = "unknown".into();
    assert!(mr_engine::mix::bind_dsp_versions(&mut s.clone(), &bad).is_err());
}

#[test]
#[ignore = "uses four local renderers and room resources"]
fn native_44k_full_delivery_and_migration() {
    let d = fixture_rate(132317, 44100);
    let w = d.path();
    adjacent_moves(w);
    different_rate_ir(w);
    cli(
        w,
        "aux reverb end.json --aux hall --object vocal --ir room.wav --send-db -24 -o wet.json",
        0,
    );
    cli(
        w,
        "lfe automate wet.json --silent --start 0.2 --end 0.4 -o mute.json",
        0,
    );
    cli(
        w,
        "master limit mute.json --mode render_aware_tp --soft-clip-db 1.5 --clip-threshold-db -10 -o final.json",
        0,
    );
    check_release(w);
    let dest = w.join("migrated");
    zip::ZipArchive::new(std::fs::File::open(w.join("package.zip")).unwrap())
        .unwrap()
        .extract(&dest)
        .unwrap();
    std::fs::remove_file(w.join("room.wav")).unwrap();
    std::fs::remove_file(w.join("wet.ir.wav")).unwrap();
    for (stage, rate, n) in [
        ("mix", 44100, 133318),
        ("lfe", 44100, 133318),
        ("master", 48000, (133318 * 160 + 73) / 147),
    ] {
        cli(
            &dest,
            &format!("run recipe.json --until {stage} -o {stage}.wav"),
            0,
        );
        let a = Audio::read(&dest.join(format!("{stage}.wav"))).unwrap();
        assert_eq!((a.rate, a.frames()), (rate, n));
    }
    assert_eq!(
        cli(&dest, "run recipe.json -o rebuilt.wav", 0)["verified"],
        true
    );
}

#[test]
fn native_44k_clock_guards() {
    let d = fixture_rate(44100, 44100);
    let w = d.path();
    cli(
        w,
        "dsp align scene.json --object vocal --delay-samples 2206 -o bad.json",
        2,
    );
    let v = cli(
        w,
        "dsp align scene.json --object vocal --delay-ms 50 -o aligned.json",
        0,
    );
    assert_eq!(
        v["scene"]["chains"]["vocal"][0]["alignment"]["delay_samples"],
        2205.
    );
    let path = w.join("frozen/stems_manifest.json");
    let mut manifest = io::json(&path).unwrap();
    manifest["sample_rate"] = 48000.into();
    io::save(&w.join("frozen/wrong.json"), &manifest).unwrap();
    cli(w, "verify frozen/wrong.json", 2);
    cli(w, "scene init frozen/wrong.json -o wrong.json", 2);
}

#[test]
#[ignore = "uses four local renderers and room resources"]
fn native_44k_direct_stereo_and_local_preview() {
    let d = fixture_rate(44101, 44100);
    let w = d.path();
    let (s, _) = adjacent_moves(w);
    for cmd in ["preview", "render", "analyze --timeline"] {
        let dry = cli(w, &format!("{cmd} end.json --dry-run"), 0);
        assert_eq!(dry["sample_rate"], 48000);
        assert_eq!(dry["frames"], s.delivery_frames());
        assert_eq!(dry["tracks"], json!(s.delivery_tracks()));
    }
    for backend in mr_render::REQUIRED {
        let dry = cli(
            w,
            &format!("preview source.wav --renderer {backend} --start 0.1 --end 0.5 --dry-run"),
            0,
        );
        let v = cli(
            w,
            &format!(
                "preview source.wav --renderer {backend} --start 0.1 --end 0.5 -o {backend}.wav"
            ),
            0,
        );
        assert_eq!(v["interval"], json!([4800, 24000]));
        assert_eq!(v["meter"]["frames"], 19200);
        assert_eq!(dry["interval"], v["interval"]);
        assert_eq!(dry["frames"], v["meter"]["frames"]);
        assert_eq!(dry["sample_rate"], v["meter"]["sample_rate"]);
    }
    let dry = cli(
        w,
        "preview scene.json --renderer triple-balance --section chorus_1 --dry-run",
        0,
    );
    let v = cli(
        w,
        "preview scene.json --renderer triple-balance --section chorus_1 -o chorus.wav",
        0,
    );
    assert_eq!(v["interval"], json!([24000, 48001]));
    assert_eq!(v["meter"]["frames"], 24001);
    assert_eq!(dry["interval"], v["interval"]);
    assert_eq!(dry["frames"], v["meter"]["frames"]);
}

#[test]
fn doctor_checks_configured_directories() {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let tools = d.path().join("mremix-triage");
    std::fs::create_dir(&tools).unwrap();
    io::save(
        &tools.join("models.lock.json"),
        &json!({"models":{"probe":{"files":[{"path":"weight","bytes":1}]}}}),
    )
    .unwrap();
    io::save(&tools.join("candidates.lock.json"), &json!({"models":{}})).unwrap();
    std::fs::write(d.path().join("weight"), b"x").unwrap();
    let run = |work: Option<&Path>, models: Option<&Path>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mremix"));
        c.current_dir(d.path())
            .args(["doctor", "--json"])
            .env("HOME", d.path())
            .env("MREMIX_TOOLS", d.path())
            .env("MREMIX_MRADM", d.path().join("absent"))
            .env_remove("MREMIX_WORK_DIR")
            .env_remove("MREMIX_MODEL_DIR");
        if let Some(p) = work {
            c.env("MREMIX_WORK_DIR", p);
        }
        if let Some(p) = models {
            c.env("MREMIX_MODEL_DIR", p);
        }
        let out = c.output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), v)
    };
    for missing in [None, Some(Path::new(""))] {
        let (code, v) = run(missing, None);
        assert_eq!(code, Some(2));
        assert!(v["message"].as_str().unwrap().contains("MREMIX_WORK_DIR"));
        let (code, v) = run(Some(d.path()), missing);
        assert_eq!(code, Some(0));
        assert_eq!(v.get("model_dir"), Some(&Value::Null));
        assert_eq!(v["model_size_check_missing"], json!(["probe"]));
        assert_eq!(v["model_count"], 1);
    }
    let (code, v) = run(Some(d.path()), Some(d.path()));
    assert_eq!(code, Some(0));
    assert_eq!(v["model_size_check_missing"], json!([]));
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let (_, v) = run(Some(d.path()), Some(Path::new("~")));
        assert_eq!(v["model_size_check_missing"], json!([]));
        let bad = Path::new(OsStr::from_bytes(b"missing-\xff"));
        let (code, v) = run(Some(d.path()), Some(bad));
        assert_eq!(code, Some(0));
        assert_eq!(v["model_dir"], bad.to_string_lossy().as_ref());
        assert_eq!(v["model_size_check_missing"], json!(["probe"]));
    }
}

#[test]
fn monitor_discovers_build_rooms_and_respects_overrides() -> anyhow::Result<()> {
    let dir = io::tempdir_in(std::env::temp_dir())?;
    let root = dir.path();
    let room = root.join("resources/rooms/reference-7x6x3.2-corrected-v1/room.json");
    let custom = root.join("custom.json");
    std::fs::create_dir_all(io::parent(&room))?;
    io::save(&room, &json!({"sample_rate":48000,"assets":{}}))?;
    io::save(
        &custom,
        &json!({"sample_rate":48000,"assets":{},"name":"custom"}),
    )?;
    for file in ["test.hrir", "test.sofa"] {
        std::fs::write(root.join(file), b"fixture")?;
    }
    for layout in ["build/release", "build/rust/release", "rust/target/debug"] {
        let renderer = root.join(layout).join("mradm");
        std::fs::create_dir_all(io::parent(&renderer))?;
        std::fs::write(&renderer, b"dry-run")?;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mremix"));
        cmd.current_dir(root)
            .env("MREMIX_MRADM", renderer)
            .env_remove("MREMIX_ROOM")
            .args([
                "monitor",
                "info",
                "--dry-run",
                "--json",
                "--room-hrir",
                "test.hrir",
                "--sofa",
                "test.sofa",
            ]);
        let check = |cmd: &mut Command, expected: &Path| -> anyhow::Result<()> {
            let result = cmd.output()?;
            let info: Value = serde_json::from_slice(&result.stdout)?;
            assert!(result.status.success(), "{layout}: {info}");
            assert_eq!(info["room"]["room_sha256"], io::hash(expected)?);
            Ok(())
        };
        check(&mut cmd, &room)?;
        check(cmd.env("MREMIX_ROOM", &custom), &custom)?;
        check(cmd.arg("--room").arg(&room), &room)?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn interrupt_reaps_renderer_and_discards_staged_audio() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt, process::Stdio, thread, time::Duration};
    let d = fixture(48013);
    let w = d.path();
    let script = w.join("mradm");
    fs::write(
        &script,
        "#!/bin/sh\necho $$ > renderer.pid\nexec sleep 20\n",
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_mremix"))
        .current_dir(w)
        .env("MREMIX_WORK_DIR", w)
        .env_remove("MREMIX_PROFILE")
        .env("MREMIX_MRADM", script)
        .args([
            "render",
            "source.wav",
            "--renderer",
            "triple-balance",
            "-o",
            "render.wav",
            "--json",
        ])
        .stdout(Stdio::null())
        .spawn()?;
    let pid = w.join("renderer.pid");
    for _ in 0..500 {
        if pid.exists() || child.try_wait()?.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(pid.exists());
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()?
            .success()
    );
    for _ in 0..500 {
        if child.try_wait()?.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(child.try_wait()?.and_then(|s| s.code()), Some(2));
    assert!(
        !Command::new("kill")
            .args(["-0", fs::read_to_string(pid)?.trim()])
            .stderr(Stdio::null())
            .status()?
            .success()
    );
    assert!(!w.join("render.wav").exists());
    Ok(())
}
