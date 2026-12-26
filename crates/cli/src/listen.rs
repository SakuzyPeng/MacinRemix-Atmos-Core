use crate::{edit, source};
use anyhow::{Context, Result, ensure};
use mr_analysis as an;
use mr_engine::{adm, mix};
use mr_io::{self as io, Audio, Outputs};
use mr_render::Monitor;
use mr_spec::Request;
use serde_json::{Value, json};
use std::path::Path;

pub fn document(p: &Path) -> bool {
    p.extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("json"))
}
fn extract(a: &Audio, ix: usize) -> Result<Audio> {
    Ok(Audio::at_rate(
        vec![a.data.get(ix).context("missing track")?.clone()],
        a.rate,
    ))
}
pub fn inspect(p: &Path) -> Result<Value> {
    if document(p) {
        io::json(p)
    } else {
        let r = io::bwf::Reader::new(std::fs::File::open(p)?)?;
        let info = r.info();
        if r.chunks().iter().any(|c| c.id == *b"axml") {
            adm::inspect(p, None)
        } else {
            Ok(
                json!({"frames":info.frames,"sample_rate":info.format.sample_rate,"channels":info.format.channels,"bits":info.valid_bits,"mask":info.format.channel_mask}),
            )
        }
    }
}
pub fn command(r: &Request, o: &mut Outputs) -> Result<Value> {
    let p = r.input()?;
    if r.cmd == "inspect" {
        return if document(p)
            || p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav") || e.eq_ignore_ascii_case("bw64"))
        {
            inspect(p)
        } else {
            io::worker(&r.work()?, json!({"cmd":"info","path":p}))
        };
    }
    if r.has("match-lufs") {
        let t = r.val("match-lufs", 0f64)?;
        ensure!(t.is_finite(), "invalid LUFS target");
    }
    let render = matches!(r.cmd.as_str(), "preview" | "render");
    let backend = r.get("renderer").unwrap_or(if r.cmd == "preview" {
        "room-binaural"
    } else {
        "triple-balance"
    });
    ensure!(
        !render || mr_render::REQUIRED.contains(&backend),
        "unsupported renderer {backend}"
    );
    ensure!(
        ["object", "solo", "stem", "bus"]
            .iter()
            .filter(|k| r.has(k))
            .count()
            <= 1,
        "multiple selectors"
    );
    ensure!(
        !r.has("delta-audition") || (document(p) && !r.has("mute")),
        "delta audition needs a scene without --mute"
    );
    ensure!(
        !r.has("with-effects") || (document(p) && !r.has("delta-audition")),
        "--with-effects requires scene solo"
    );
    if render && !document(p) {
        ensure!(
            !["object", "solo", "mute", "stem", "bus"]
                .iter()
                .any(|k| r.has(k)),
            "object selectors require an editable scene"
        )
    }
    let profile = (render || r.has("timeline"))
        .then(|| Monitor::resolve(r, &[backend]))
        .transpose()?;
    let workspace = r.work()?;
    let temp = io::tempdir_in(&workspace)?;
    let mut delivery_interval = None;
    let mut input = p.to_owned();
    let mut result = json!({});
    if document(p) {
        let (mut s, m) = edit::load(r)?;
        if let Some(k) = r
            .get("solo")
            .or(r.get("object"))
            .or(r.get("bus"))
            .or(r.get("stem"))
            .filter(|&k| k != "master")
        {
            s.solo = Some(k.into())
        }
        if let Some(k) = r.get("mute") {
            s.muted.push(k.into())
        }
        if r.has("delta-audition") {
            let bus = r
                .get("bus")
                .or(r.get("object"))
                .context("select a deesser or resonance --bus or --object")?;
            let i = r.val("delta-audition", usize::MAX)?;
            ensure!(
                s.chains
                    .get(bus)
                    .and_then(|list| list.get(i))
                    .is_some_and(|fx| matches!(fx.kind.as_str(), "deesser" | "resonance")),
                "select a deesser or resonance node"
            );
            s.delta_audition = Some((bus.into(), i));
            s.solo = (bus != "master").then(|| bus.to_owned());
            s.muted.clear();
            result["delta_audition"] = json!({"bus":bus,"index":i});
        }
        if r.has("with-effects") {
            ensure!(
                s.solo.as_deref().is_some_and(|v| v != "front"
                    && v != "lfe"
                    && !s.aux.iter().any(|a| a.id == v)),
                "select a solo source"
            );
            s.solo_effects = true;
        }
        s.validate(&m)?;
        let (first, last) = source::range(r, s.mix_frames(), m.sample_rate, Some(&m.structure))?;
        let interval = (s.delivery_frame(first), s.delivery_frame(last));
        delivery_interval = Some(interval);
        if r.dry() {
            m.verify(&s.manifest)?;
            let ((start, end), rate, tracks) = if render || r.has("timeline") {
                (interval, io::RATE, s.delivery_tracks())
            } else {
                ((first, last), m.sample_rate, s.tracks())
            };
            return Ok(
                json!({"dry_run":true,"frames":end-start,"interval":[start,end],
                "sample_rate":rate,"tracks":tracks}),
            );
        }
        let cache = r.has("work-dir").then_some(workspace.as_path());
        let mut mixed = if matches!(r.cmd.as_str(), "lfe analyze" | "lfe align") {
            let (mixed, warnings) = mix::mix_with_lfe_diagnostics(&s, &m, cache, first..last)?;
            result["warnings"] = warnings.into();
            mixed
        } else {
            mix::mix(&s, &m, cache)?
        };
        if s.delta_audition
            .as_ref()
            .is_some_and(|(bus, _)| bus != "lfe")
        {
            mixed.lfe.fill(0.);
        }
        result["processing"] = mixed.report.clone();
        if !render && !r.has("timeline") {
            let (a, b) = (first, last);
            let lane = Audio::at_rate(vec![mixed.lfe], m.sample_rate);
            if r.cmd == "lfe solo" {
                let cut = lane.section(a, b)?;
                cut.write(&o.stage(r.out()?)?)?;
                return an::meter(&cut, false);
            }
            if r.cmd.starts_with("lfe ") || r.get("bus") == Some("lfe") {
                let mut front = vec![0f32; b - a];
                for (track, voice) in mixed.objects.data.iter().zip(s.tracks()) {
                    let mut prev = voice.position[1];
                    let mut moves = voice.events.iter().peekable();
                    for (i, (v, x)) in front.iter_mut().zip(&track[a..b]).enumerate() {
                        let t = a + i;
                        while let Some(e) = moves.next_if(|e| t >= e.sample + e.ramp) {
                            prev = e.position[1];
                        }
                        let y = if let Some(e) = moves.peek().filter(|e| t >= e.sample) {
                            prev + (e.position[1] - prev) * (t - e.sample) as f64
                                / e.ramp.max(1) as f64
                        } else {
                            prev
                        };
                        if y > 0. {
                            *v += *x;
                        }
                    }
                }
                let l = &lane.data[0][a..b];
                result["spectrum"] = an::spectrum(&lane.section(a, b)?, 131072);
                result["phase"] = an::phase(m.sample_rate, &front, l);
                result["power_vs_front_sum_db"] =
                    json!(an::db((an::power(l) / an::power(&front)).sqrt()));
                if r.cmd == "lfe align" {
                    let bound = r
                        .val("search", io::ms_frames(10., m.sample_rate))?
                        .min(io::ms_frames(100., m.sample_rate))
                        .min(l.len() / 3);
                    let band: [f64; 2] =
                        serde_json::from_str(&format!("[{}]", r.get("band").unwrap_or("30,100")))?;
                    let mut report =
                        an::alignment::estimate(m.sample_rate, &front, l, bound, band, a)?;
                    if let Some(sections) = m.structure["sections"].as_array() {
                        let mut stats = vec![];
                        for sec in sections {
                            let lo = a
                                .max(sec["start"].as_u64().context("missing section start")?
                                    as usize);
                            let hi =
                                b.min(sec["end"].as_u64().context("missing section end")? as usize);
                            if hi <= lo {
                                continue;
                            }
                            let local = an::alignment::estimate(
                                m.sample_rate,
                                &front[lo - a..hi - a],
                                &l[lo - a..hi - a],
                                bound.min((hi - lo) / 3),
                                band,
                                lo,
                            )?;
                            let agrees = local["delay_delta_samples"]
                                .as_i64()
                                .zip(report["delay_delta_samples"].as_i64())
                                .map(|(x, y)| {
                                    x.abs_diff(y) <= io::ms_frames(1., m.sample_rate) as u64
                                        && local["invert"] == report["invert"]
                                });
                            stats.push(json!({"id":sec["id"],"interval":[lo,hi],"agrees":agrees,"delay_delta_samples":local["delay_delta_samples"],"invert":local["invert"],"correlation":local["correlation"]}));
                        }
                        if stats.iter().any(|s| s["agrees"] == false) {
                            report["reliable"] = false.into();
                            report["delay_delta_samples"] = Value::Null;
                            report["invert"] = Value::Null;
                            report["reason"] = "conflicting sections".into();
                        }
                        report["sections"] = stats.into();
                    }
                    result["alignment"] = report;
                }
            } else {
                let objects = mixed.objects.section(a, b)?;
                result["object_meter"] = an::meter(&objects, true)?;
                result["spectrum"] = an::spectrum(&objects, 16384);
                result["interval"] = json!([a, b]);
            }
            if r.has("output") {
                io::save(&o.stage(r.out()?)?, &result)?
            }
            return Ok(result);
        }
        mr_engine::delivery::convert(&s, &mut mixed)?;
        input = temp.path().join("preview.adm.wav");
        let max = mixed
            .objects
            .data
            .iter()
            .flatten()
            .chain(mixed.lfe.iter())
            .map(|x| x.abs())
            .fold(0f32, f32::max);
        let trim = -20. * (max as f64 * 1.05).max(1.).log10();
        result["pre_gain_db"] = trim.into();
        result["candidate"] = adm::write(&s, &mixed, &input, trim, None)?;
        if r.has("timeline") {
            let path = temp.path().join("timeline.wav");
            let mon = profile.context("timeline renderer missing")?;
            mon.render(&input, &path, backend)?;
            let mut a = Audio::read(&path)?;
            ensure!(
                a.rate == io::RATE
                    && a.mask == Some(0x2d63f)
                    && a.channels() == 12
                    && a.frames() >= s.delivery_frames(),
                "unexpected 7.1.4 timeline layout or length"
            );
            let rendered = a.frames();
            let (lo, end) = interval;
            let structure = mr_engine::delivery::structure(&m);
            let g = mr_dsp::process::gain(-trim);
            for x in &mut a.data {
                for v in x {
                    *v *= g;
                }
            }
            let mut v =
                an::timeline::analyze(&a.section(lo, end)?, lo, Some(&structure), &workspace)?;
            v["stage"] = "mix".into();
            v["renderer"] = backend.into();
            v["pre_gain_db"] = trim.into();
            v["tail_padding_samples"] = (s.delivery_frames() - s.delivery_frame(s.frames)).into();
            v["renderer_tail_samples"] = (rendered - s.delivery_frames()).into();
            result["timeline"] = v;
            result["monitor"] = mon.identity;
            if r.has("output") {
                io::save(&o.stage(r.out()?)?, &result)?;
            }
            return Ok(result);
        }
    } else if !render {
        let a = Audio::read(p)?;
        if r.cmd == "lfe solo" || r.cmd == "lfe analyze" {
            if a.channels() != 1 {
                adm::inspect(p, None)?;
            }
            let x = extract(&a, if a.channels() == 1 { 0 } else { 3 })?;
            let (i, j) = source::range(r, x.frames(), x.rate, None)?;
            let x = x.section(i, j)?;
            if r.cmd == "lfe solo" && !r.dry() {
                x.write(&o.stage(r.out()?)?)?;
            }
            let v = json!({"meter":an::meter(&x,false)?,"spectrum":an::spectrum(&x,131072)});
            if r.cmd == "lfe analyze" && r.has("output") && !r.dry() {
                io::save(&o.stage(r.out()?)?, &v)?
            }
            return Ok(v);
        } else {
            anyhow::bail!("lfe align requires a scene")
        }
    }
    let probe = io::bwf::Reader::new(std::fs::File::open(&input)?)?;
    let info = probe.info();

    let stereo = info.format.channels == 2 && !probe.chunks().iter().any(|c| c.id == *b"axml");
    if stereo {
        ensure!(
            matches!(info.format.channel_mask, None | Some(0 | 3)),
            "expected L/R input"
        );
    }
    let bed = stereo && backend == "triple-balance";
    let convert = info.format.sample_rate != io::RATE || bed;
    if convert {
        ensure!(
            stereo && io::project_rate(info.format.sample_rate),
            "rendering requires a 44.1/48 kHz stereo file or 48 kHz ADM"
        );
    }
    let (a, b) = if let Some(interval) = delivery_interval {
        interval
    } else {
        let rate = info.format.sample_rate;
        let (first, last) = source::range(r, info.frames as usize, rate, None)?;
        (
            io::frames_at(first, rate, io::RATE),
            io::frames_at(last, rate, io::RATE),
        )
    };
    let profile = profile.unwrap();
    if r.dry() {
        let mut report = profile.identity;
        report["dry_run"] = true.into();
        report["sample_rate"] = io::RATE.into();
        report["interval"] = json!([a, b]);
        report["frames"] = (b - a).into();
        return Ok(report);
    }
    if convert {
        let mut pcm = Audio::read(&input)?;
        mr_engine::delivery::convert_audio(&mut pcm)?;
        input = temp.path().join("stereo.wav");
        if bed {
            result["pre_gain_db"] = adm::stereo_monitor(&input, pcm)?.into();
        } else {
            pcm.write(&input)?;
        }
    }
    let dest = o.stage(r.out()?)?;
    let raw = if r.has("match-lufs") {
        temp.path().join("unmatched.wav")
    } else {
        dest.clone()
    };
    let mut c = profile.command(&input, &raw, backend)?;
    if stereo && !bed {
        c.args(["--input-channels", "L,R"]);
    }
    if r.has("start") || r.has("end") || r.has("section") {
        c.args([
            "--start",
            &(a as f64 / f64::from(io::RATE)).to_string(),
            "--end",
            &(b as f64 / f64::from(io::RATE)).to_string(),
        ]);
        result["interval"] = json!([a, b]);
    }
    io::exec(&mut c)?;
    ensure!(raw.is_file(), "missing rendered output");
    let mut audio = Audio::read(&raw)?;
    if r.has("match-lufs") {
        let audition = an::match_loudness(&mut audio, r.val("match-lufs", 0.)?)?;
        result["audition_gain_db"] = audition["audition_gain_db"].clone();
        result["audition"] = audition;
        audio.write(&dest)?;
    }
    result["monitor"] = profile.identity;
    result["renderer"] = backend.into();
    result["meter"] = an::meter(&audio, false)?;
    Ok(result)
}
