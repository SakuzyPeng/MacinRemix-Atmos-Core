//! End-to-end spatial workflow with synthetic, licence-free PCM.
use mr_io::{self as io, Audio};
use serde_json::Value;
use std::{path::Path, process::Command};

fn cli(w: &Path, args: &str, status: i32) -> Value {
    let r = Command::new(env!("CARGO_BIN_EXE_mremix"))
        .current_dir(w)
        .env("MREMIX_WORK_DIR", w)
        .args(args.split_whitespace())
        .args(["--json", "--offline"])
        .output()
        .unwrap();
    assert_eq!(
        r.status.code(),
        Some(status),
        "{args} {} {}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    serde_json::from_slice(&r.stdout).unwrap()
}
fn fixture() -> io::TempDir {
    let d = io::tempdir_in(std::env::temp_dir()).unwrap();
    let w = d.path();
    let mut x = vec![vec![0.; 96000]; 2];
    let mut state = 37u32;
    for start in [14000, 25000, 36000] {
        for i in start..start + 2000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let y = state as i32 as f32 / 1e10;
            x[0][i + 33] = y * 0.6;
            x[1][i] = y;
        }
    }
    Audio::new(x).write(&w.join("song.wav")).unwrap();
    cli(w, "stems freeze song.wav knocks=song.wav -o frozen", 0);
    d
}
#[test]
fn reports_on_source_and_stems() {
    let d = fixture();
    let w = d.path();
    let v = cli(w, "analyze song.wav --spatial-events", 0);
    let s = cli(w, "stems analyze frozen --stem knocks --spatial-events", 0);
    assert_eq!(v["spatial_cues"], s["stems"][0]["metrics"]["spatial_cues"]);
    assert_eq!(v["spatial_cues"]["event_count"], 3);
    for a in v["spatial_cues"]["events"].as_array().unwrap() {
        assert_eq!(a["leading_channel"], "right");
        assert!((a["right_lead_samples"].as_f64().unwrap() - 33.).abs() < 1.);
    }
    assert!(cli(w, "analyze song.wav", 0).get("spatial_cues").is_none());
    assert!(
        cli(w, "analyze song.wav --spatial-cues", 0)["spatial_cues"]
            .get("events")
            .is_none()
    );
}

use mr_engine::mix;
use mr_spec::scene::Scene;

#[test]
fn extract_edit_and_cache() -> anyhow::Result<()> {
    let d = fixture();
    let w = d.path();
    cli(
        w,
        "scene init frozen/stems_manifest.json --empty -o base.json",
        0,
    );
    let cmd = "object extract base.json --object hits --start 0.25 --end 0.85";
    let dry = cli(w, &format!("{cmd} --dry-run"), 0);
    assert_eq!(dry["spatial"]["targets"].as_array().unwrap().len(), 1);
    assert_eq!(dry["spatial"]["targets"][0]["position"][0], 1.);
    cli(w, &format!("{cmd} -o extracted.json"), 0);
    cli(
        w,
        "object extract extracted.json --object again --start 0.5 --end 0.7 -o bad.json",
        2,
    );
    cli(
        w,
        "object extract base.json --object silent --start 1.2 --end 1.6 -o bad.json",
        2,
    );
    cli(
        w,
        "object set extracted.json --object hits:1 --strength=1.1 -o bad.json",
        2,
    );
    assert!(!w.join("bad.json").exists());
    let file = w.join("extracted.json");
    let mut s: Scene = io::load(&file)?;
    let m = s.resolve(&file, None)?;
    let first = mix::mix(&s, &m, Some(w))?;
    let replay = mix::mix(&s, &m, Some(w))?;
    assert_eq!(first.objects.data, replay.objects.data);
    assert_eq!(first.report, replay.report);
    assert_eq!(first.objects.channels(), 3);
    assert!(mr_analysis::power(&first.objects.data[2]) > 1e-5);
    let rebuild = |file: &str| -> anyhow::Result<_> {
        let file = w.join(file);
        let mut scene: Scene = io::load(&file)?;
        scene.resolve(&file, None)?;
        mix::mix(&scene, &m, Some(w))
    };
    cli(
        w,
        "object set extracted.json --object hits:1 --xyz=1,-0.5,0 -o back.json",
        0,
    );
    let back = rebuild("back.json")?;
    assert_eq!(back.objects.data, first.objects.data);
    assert_eq!(back.report["tracks"][2]["position"][1], -0.5);
    cli(
        w,
        "object move back.json --object hits:1 --at 0.6 --xyz=1,0,0 -o move.json",
        0,
    );
    cli(
        w,
        "object set move.json --object hits:1 --follow -o auto.json",
        0,
    );
    assert_eq!(rebuild("auto.json")?.report, first.report);
    cli(w, "object mute auto.json --object hits:1 -o mute.json", 0);
    let muted = rebuild("mute.json")?;
    assert_eq!(muted.objects.data[..2], first.objects.data[..2]);
    assert_eq!(mr_analysis::power(&muted.objects.data[2]), 0.);
    cli(w, "object solo auto.json --object hits:1 -o solo.json", 0);
    let solo = rebuild("solo.json")?;
    assert_eq!(solo.objects.data[2], first.objects.data[2]);
    assert_eq!(mr_analysis::power(&solo.objects.data[1]), 0.);
    cli(
        w,
        "object set auto.json --object hits:1 --strength 0 --confidence 0.4 -o weak.json",
        0,
    );
    let weak = rebuild("weak.json")?;
    assert_eq!(
        weak.objects.data[..2],
        Audio::read(&w.join("song.wav"))?.data
    );
    assert_eq!(mr_analysis::power(&weak.objects.data[2]), 0.);
    cli(w, "object remove auto.json --object hits -o reset.json", 0);
    assert_eq!(rebuild("reset.json")?.objects.channels(), 2);
    Ok(())
}

#[test]
fn original_and_stem_share_one_budget() -> anyhow::Result<()> {
    let d = fixture();
    let w = d.path();
    cli(w, "scene init frozen/stems_manifest.json -o base.json", 0);
    cli(
        w,
        "object extract base.json --object first --start 0.2 --end 0.42 -o raw.json",
        0,
    );
    cli(
        w,
        "object extract raw.json --object later --stem knocks --start 0.45 --end 0.85 -o combined.json",
        0,
    );
    let file = w.join("combined.json");
    let mut s: Scene = io::load(&file)?;
    let m = s.resolve(&file, None)?;
    let x = m.read(&s.manifest, None)?;
    for method in mr_spec::scene::METHODS {
        s.method = method.to_string();
        let out = mix::partition(&s, &m, None)?;
        assert_eq!(out.mono.len(), 2);
        assert!(out.mono[0][21000..].iter().all(|v| *v == 0.));
        assert!(out.mono[1][..21000].iter().all(|v| *v == 0.));
        assert!(out.mono.iter().all(|v| mr_analysis::power(v) > 1e-6));
        for i in 0..2 {
            let ratio = mr_analysis::power(&out.split.stems[0].data[i][14000..16000])
                / mr_analysis::power(&x.data[i][14000..16000]);
            assert!(ratio < 0.08, "{method} {ratio}");
        }
        let mixed = mix::mix(&s, &m, None)?;
        assert_eq!(mixed.objects.channels(), s.tracks().len());
        let dest = w.join(format!("{method}.adm.wav"));
        mr_engine::adm::write(&s, &mixed, &dest, -6., None)?;
        mr_engine::adm::inspect(&dest, Some(&s))?;
    }
    Ok(())
}

#[test]
fn per_object_bass_and_parent_sends() -> anyhow::Result<()> {
    use mr_analysis::power;
    use std::f64::consts::TAU;
    let d = io::tempdir_in(std::env::temp_dir())?;
    let w = d.path();
    let tones: Vec<_> = (0..96000)
        .map(|i| {
            let t = TAU * i as f64 / 48000.;
            (0.20 * (40. * t).sin() + 0.045 * (1060. * t).sin()) as f32
        })
        .collect();
    Audio::new(vec![tones; 2]).write(&w.join("song.wav"))?;
    cli(w, "stems freeze song.wav fx=song.wav -o frozen", 0);
    cli(w, "scene init frozen/stems_manifest.json -o scene.json", 0);
    cli(
        w,
        "lfe send scene.json --stem fx --pre --send-db 0 -o pre.json",
        0,
    );
    cli(
        w,
        "object extract pre.json --object hits -o inherit.json",
        0,
    );
    cli(
        w,
        "object set inherit.json --object hits:1 --bass-route full -o full.json",
        0,
    );
    cli(
        w,
        "object set full.json --object hits:1 --bass-route crossover --frequency 90 -o cross.json",
        0,
    );
    cli(
        w,
        "object set full.json --object hits:1 --bass-route send --send-db 0 -o send.json",
        0,
    );
    cli(
        w,
        "object set full.json --object hits:1 --bass-route crossover --frequency 145 -o invalid.json",
        2,
    );
    cli(
        w,
        "object set full.json --object hits:1 --bass-route full --send-db 0 -o invalid.json",
        2,
    );
    cli(w, "lfe send cross.json --off -o off.json", 0);
    cli(w, "lfe send send.json --off -o sendoff.json", 0);
    cli(
        w,
        "lfe send full.json --stem fx --send-db 0 -o post.json",
        0,
    );
    cli(w, "object solo cross.json --object hits:1 -o only.json", 0);
    cli(w, "object mute cross.json --object hits:1 -o muted.json", 0);
    let run = |file: &str| -> anyhow::Result<_> {
        let file = w.join(file);
        let mut s: Scene = io::load(&file)?;
        let m = s.resolve(&file, None)?;
        mix::mix(&s, &m, Some(w))
    };
    let main = |x: &mix::Mix| power(&x.objects.data[4][16000..80000]);
    let sub = |x: &mix::Mix| power(&x.lfe[16000..80000]);
    let full = run("full.json")?;
    let inherited = run("inherit.json")?;
    let crossed = run("cross.json")?;
    let parallel = run("send.json")?;
    assert!(main(&full) > 0.03 && main(&inherited) < 0.004 && main(&crossed) < 0.004);
    assert!(sub(&inherited) > 0.001 && sub(&crossed) > 0.001 && sub(&parallel) > 0.001);
    assert!(sub(&full) < 1e-7 && sub(&run("post.json")?) < 1e-7 && sub(&run("muted.json")?) < 1e-7);
    assert!((sub(&run("only.json")?) / sub(&crossed) - 1.).abs() < 0.01);
    assert_eq!(main(&full), main(&parallel));
    for f in ["off.json", "sendoff.json"] {
        let silent = run(f)?;
        assert_eq!(sub(&silent), 0.);
        assert_eq!(main(&silent), main(&full));
    }
    Ok(())
}

#[test]
fn spatial_audition_does_not_select_a_standalone_lfe_source_by_name() -> anyhow::Result<()> {
    let d = fixture();
    let w = d.path();
    cli(
        w,
        "scene init frozen/stems_manifest.json --empty -o s.json",
        0,
    );
    cli(
        w,
        "lfe send s.json --stem knocks --send-db 0 -o send.json",
        0,
    );
    cli(
        w,
        "lfe synth send.json --stem knocks --kind hit --at 0.5 -o sub.json",
        0,
    );
    cli(
        w,
        "object extract sub.json --object knocks --start 0.2 --end 0.42 --bass-route full -o x.json",
        0,
    );
    let file = w.join("x.json");
    let mut scene: Scene = io::load(&file)?;
    let m = scene.resolve(&file, None)?;
    let full = mix::mix(&scene, &m, Some(w))?;
    assert!(mr_analysis::power(&full.lfe) > 0.);
    for name in ["knocks", "knocks:1"] {
        scene.solo = Some(name.into());
        let solo = mix::mix(&scene, &m, Some(w))?;
        assert_eq!(solo.objects.data[2], full.objects.data[2]);
        assert!(solo.lfe.iter().all(|&x| x == 0.));
        scene.solo = None;
        scene.muted = vec![name.into()];
        let muted = mix::mix(&scene, &m, Some(w))?;
        assert_eq!(muted.lfe, full.lfe);
        scene.muted.clear();
    }
    scene.solo = Some("lfe".into());
    assert_eq!(mix::mix(&scene, &m, Some(w))?.lfe, full.lfe);
    Ok(())
}

#[test]
fn crossover_respects_selection_fades_and_pre_gain_error() -> anyhow::Result<()> {
    use std::f64::consts::TAU;
    let d = io::tempdir_in(std::env::temp_dir())?;
    let w = d.path();
    let x = (0..96000)
        .map(|i| {
            let t = TAU * i as f64 / 48000.;
            (0.5 * (40. * t).sin() + 0.05 * (1700. * t).sin()) as f32
        })
        .collect::<Vec<_>>();
    Audio::new(vec![x; 2]).write(&w.join("song.wav"))?;
    cli(w, "stems freeze song.wav -o frozen", 0);
    cli(
        w,
        "scene init frozen/stems_manifest.json --empty -o s.json",
        0,
    );
    cli(
        w,
        "object extract s.json --object hit --start 0.205 --end 0.505 --bass-route crossover -o x.json",
        0,
    );
    let file = w.join("x.json");
    let mut scene: Scene = io::load(&file)?;
    let m = scene.resolve(&file, None)?;
    let out = mix::mix(&scene, &m, Some(w))?;
    let g = &scene.spatial[0];
    let main = &out.objects.data[2];
    assert!(
        main[..g.start]
            .iter()
            .chain(&main[g.end..])
            .all(|&x| x == 0.)
    );
    for i in [g.start, g.end - 1] {
        assert!(main[i].abs() < 1e-4, "edge {i}: {}", main[i]);
    }
    assert!(mr_analysis::power(&main[g.start..g.end]) > 1e-4);
    assert!(mr_analysis::power(&out.lfe) > 1e-4);
    assert_eq!(out.report["spatial_crossover_version"], 2);
    let mut legacy = scene.clone();
    let mut unversioned = out.report.clone();
    unversioned
        .as_object_mut()
        .unwrap()
        .remove("spatial_crossover_version");
    mix::bind_dsp_versions(&mut legacy, &unversioned)?;
    let replay = mix::mix(&legacy, &m, Some(w))?;
    assert!(replay.report.get("spatial_crossover_version").is_none());
    assert!((replay.objects.data[2][g.start] + 0.122719).abs() < 1e-5);
    mix::bind_dsp_versions(&mut scene, &out.report)?;
    scene.spatial[0].targets[0].gain_db = 60.;
    let loud = mix::mix(&scene, &m, Some(w))?;
    assert_eq!(
        loud.report["crossover_error"],
        out.report["crossover_error"]
    );
    for (a, b) in [(&loud.objects.data[2], main), (&loud.lfe, &out.lfe)] {
        let ratio = mr_analysis::power(a) / mr_analysis::power(b);
        assert!((ratio / 1e6 - 1.).abs() < 1e-4, "{ratio}");
    }
    Ok(())
}

#[test]
#[ignore = "local four-renderer QC, archive and byte-for-byte replay"]
fn spatial_delivery() -> anyhow::Result<()> {
    for mode in ["original", "stem", "combined"] {
        let d = fixture();
        let w = d.path();
        let opt = if mode == "original" { "--empty" } else { "" };
        cli(
            w,
            &format!("scene init frozen/stems_manifest.json {opt} -o s.json"),
            0,
        );
        let source = if mode == "stem" { "--stem knocks" } else { "" };
        cli(
            w,
            &format!(
                "object extract s.json --object hit {source} --start 0.2 --end 0.42 --bass-route full -o a.json"
            ),
            0,
        );
        let before = if mode == "combined" {
            cli(
                w,
                "object extract a.json --object later --stem knocks --start 0.45 --end 0.85 --bass-route crossover --frequency 75 -o b.json",
                0,
            );
            "b.json"
        } else {
            "a.json"
        };
        cli(
            w,
            &format!("object move {before} --object hit:1 --xyz=1,-0.35,0 --at 0.25 -o final.json"),
            0,
        );
        let build = cli(w, "compile final.json -o master.adm.wav", 0);
        assert_eq!(build["status"], "candidate_passed");
        let qc = cli(w, "qc master.adm.wav --spec final.json -o qc.json", 0);
        assert_eq!(qc["status"], "passed");
        assert_eq!(qc["completed_paths"].as_array().unwrap().len(), 4);
        cli(
            w,
            "recipe export master.adm.wav --qc-report qc.json -o recipe.json",
            0,
        );
        cli(w, "run recipe.json --until decompose -o parts", 0);
        let targets = Audio::read(&w.join("parts/spatial+objects.wav"))?;
        assert_eq!(targets.channels(), if mode == "combined" { 2 } else { 1 });
        cli(w, "run recipe.json -o replayed.wav", 0);
        assert_eq!(
            io::hash(w.join("master.adm.wav"))?,
            io::hash(w.join("replayed.wav"))?
        );
        cli(
            w,
            "archive recipe.json --master master.adm.wav --qc-report qc.json -o bundle.zip",
            0,
        );
        cli(w, "verify bundle.zip", 0);
    }
    Ok(())
}

#[test]
fn overlapping_raw_and_stem_selection() -> anyhow::Result<()> {
    use mr_analysis::power;
    let d = io::tempdir_in(std::env::temp_dir())?;
    let w = d.path();
    let n = 48000;
    let sine = |hz: f64| {
        (0..n)
            .map(|i| 0.1 * (std::f64::consts::TAU * hz * i as f64 / 48000.).sin() as f32)
            .collect::<Vec<_>>()
    };
    let left = sine(600.);
    let right = sine(2700.);
    Audio::new(vec![left.clone(), right.clone()]).write(&w.join("song.wav"))?;
    Audio::new(vec![left.clone(), vec![0.; n]]).write(&w.join("l.wav"))?;
    Audio::new(vec![vec![0.; n], right.clone()]).write(&w.join("r.wav"))?;
    cli(
        w,
        "stems freeze song.wav left=l.wav right=r.wav -o frozen",
        0,
    );
    cli(w, "scene init frozen/stems_manifest.json -o base.json", 0);
    cli(
        w,
        "object extract base.json --object a --select 2 --bass-route full -o a.json",
        0,
    );
    cli(
        w,
        "object extract a.json --object b --stem left --bass-route full -o both.json",
        0,
    );
    let p = w.join("both.json");
    let mut s: Scene = io::load(&p)?;
    let m = s.resolve(&p, None)?;
    for method in mr_spec::scene::METHODS {
        s.method = method.into();
        let parts = mix::partition(&s, &m, None)?;
        assert_eq!(parts.mono.len(), 2);
        for (actual, expected) in parts.mono.iter().zip([&right, &left]) {
            let e: Vec<_> = actual.iter().zip(expected).map(|(x, y)| *x - *y).collect();
            assert!(power(&e[2400..45600]) / power(expected) < 1e-4, "{method}");
        }
        for remaining in parts.split.stems.iter().chain([&parts.split.residual]) {
            for channel in &remaining.data {
                assert!(power(&channel[2400..45600]) < 1e-6, "{method}");
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "local FFmpeg with ALAC"]
fn alac_input_preserves_channels_and_clock() -> anyhow::Result<()> {
    let d = fixture();
    let w = d.path();
    for (name, extra, status) in [
        ("原 声.M4A", vec![], 0),
        ("mono.m4a", vec!["-ac", "1"], 2),
        ("other.m4a", vec!["-ar", "44100"], 0),
        ("unsupported.m4a", vec!["-ar", "96000"], 2),
    ] {
        assert!(
            Command::new(io::tool("ffmpeg"))
                .current_dir(w)
                .args(["-v", "error", "-i", "song.wav"])
                .args(extra)
                .args(["-c:a", "alac", name])
                .status()?
                .success()
        );
        let output = Command::new(env!("CARGO_BIN_EXE_mremix"))
            .current_dir(w)
            .env("MREMIX_WORK_DIR", w)
            .args(["analyze", name, "--spatial-events", "--json", "--offline"])
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(status),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let v: Value = serde_json::from_slice(&output.stdout)?;
        if status == 0 {
            let events = &v["spatial_cues"]["events"];
            assert_eq!(events.as_array().unwrap().len(), 3);
            assert_eq!(events[0]["leading_channel"], "right");
            let rate = if name == "other.m4a" { 44100 } else { 48000 };
            assert_eq!(v["spatial_cues"]["sample_rate"], rate);
            assert!(
                (events[0]["right_lead_samples"].as_f64().unwrap() - 33. * rate as f64 / 48000.)
                    .abs()
                    < 1.
            );
        } else {
            assert!(
                v["message"]
                    .as_str()
                    .unwrap()
                    .contains(if name == "mono.m4a" {
                        "expected stereo L/R"
                    } else {
                        "44100 or 48000"
                    })
            );
        }
    }
    Ok(())
}
