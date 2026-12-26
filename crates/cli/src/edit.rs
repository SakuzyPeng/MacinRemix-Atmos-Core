mod spatial;
use anyhow::{Context, Result, bail, ensure};
use mr_dsp::{directional, directional_split};
use mr_io::{self as io, Outputs};
use mr_spec::{Request, frozen::Manifest, scene::*};
use serde_json::{Value, json};

pub fn load(r: &Request) -> Result<(Scene, Manifest)> {
    let p = r.input()?;
    let mut s: Scene = io::load(p)?;
    let m = s.resolve(p, r.get("manifest"))?;
    Ok((s, m))
}
fn time(r: &Request, m: &Manifest, frames: usize) -> Result<usize> {
    let mut samples = vec![];
    if r.has("section") {
        samples.push(super::source::range(r, m.frames, m.sample_rate, Some(&m.structure))?.0)
    }
    if r.has("sample") {
        samples.push(r.val("sample", 0usize)?)
    }
    if r.has("at") {
        samples.push(super::source::project_frame(
            r.val("at", -1.)?,
            m.sample_rate,
        )?)
    }
    for (key, list) in [("beat", "beats"), ("bar", "downbeats")] {
        if r.has(key) {
            let idx = r.val(key, 0usize)?;
            ensure!(idx > 0, "beats/bars count from 1");
            samples.push(
                m.structure[list][idx - 1]
                    .as_u64()
                    .filter(|&v| v < m.frames as u64)
                    .context("beat/bar not found or outside source")? as usize,
            );
        }
    }
    ensure!(
        samples.len() == 1 && samples[0] < frames,
        "specify one valid --sample, --at, --section, --beat or --bar"
    );
    Ok(samples[0])
}
fn point(r: &Request, m: &Manifest, frames: usize) -> Result<Point> {
    let db = if r.has("off") {
        None
    } else {
        r.need("gain-db")?;
        Some(r.val("gain-db", 0.)?)
    };
    Ok(Point {
        sample: time(r, m, frames)?,
        ramp: r.val("ramp-samples", m.sample_rate as usize / 10)?,
        db,
    })
}
fn xyz(v: &str) -> Result<Xyz> {
    Ok(serde_json::from_str(&format!("[{v}]"))?)
}
fn place(r: &Request, positions: &mut [Xyz]) -> Result<()> {
    if let Some(v) = r.get("xyz") {
        ensure!(
            !r.has("left-xyz") && !r.has("right-xyz"),
            "conflicting positions"
        );
        let p = xyz(v)?;
        // On a pair a single point moves the pair together without changing its PCM topology.
        positions.fill(p);
    }
    for (k, i) in [("left-xyz", 2), ("right-xyz", 1)] {
        if let Some(v) = r.get(k) {
            ensure!(positions.len() >= 2, "stereo coordinates require a pair");
            positions[positions.len() - i] = xyz(v)?;
        }
    }
    Ok(())
}
fn set_topology(s: &mut Scene, m: &Manifest, k: &str, top: &str) -> Result<Option<Value>> {
    ensure!(!s.object(k)?.has_moves(), "cannot discard existing moves");
    let mut positions = initial(top)?;
    let mut metrics = None;
    let mut components = vec![];
    if top == "directional_split" {
        let estimate = directional_split::estimate(&m.read(&s.manifest, Some(k))?)?;
        ensure!(
            !estimate.pans.is_empty(),
            "{k}: no stable spectral direction ({:.1}% reliable energy), use stereo_pair",
            100. * estimate.reliable_energy_fraction
        );
        metrics = Some(estimate.summary());
        positions.clear();
        for source_pan in estimate.pans {
            positions.push([source_pan.initial_x, 1., 0.]);
            components.push(Component {
                source_pan,
                gain_db: 0.,
                size: None,
                allow_lr_flip: false,
                moves: vec![],
            });
        }
    }
    let source_pan = if top == "directional_mono" {
        let estimate = directional::estimate(&m.read(&s.manifest, Some(k))?)?;
        metrics = Some(estimate.summary());
        let pan = estimate.pan.with_context(|| {
            format!(
                "{k}: insufficient directional energy ({:.1}%), use stereo_pair",
                100. * estimate.reliable_energy_fraction
            )
        })?;
        positions[0][0] = pan.initial_x;
        Some(pan)
    } else {
        None
    };
    let o = s.object(k)?;
    o.topology = top.into();
    o.spatial_gains = None;
    o.spatial_motion = None;
    o.positions = positions;
    o.source_pan = source_pan;
    o.components = components;
    Ok(metrics)
}

fn target(name: &str) -> (&str, Option<&str>) {
    name.split_once(':')
        .map_or((name, None), |(k, part)| (k, Some(part)))
}

fn component(o: &Object, part: &str) -> Result<usize> {
    (0..o.components.len())
        .find(|i| (i + 1).to_string() == part)
        .with_context(|| format!("unknown component {}:{part}", o.stem_id))
}

// Keep legacy full snapshots intact until the first independent edit. Ignore
// unchanged branches so an old ambience move cannot reset a new direct move.
fn split_motion(o: &mut Object) {
    if o.spatial_motion.is_some() {
        return;
    }
    o.spatial_motion = Some(std::array::from_fn(|i| {
        let range = if i == 0 { 0..1 } else { 1..3 };
        let mut prev = (&o.positions[range.clone()], o.size);
        let mut moves = vec![];
        for m in &o.moves {
            let next = (&m.positions[range.clone()], m.size);
            if next != prev {
                moves.push(Move {
                    positions: next.0.to_vec(),
                    ..m.clone()
                });
                prev = next;
            }
        }
        SpatialMotion {
            moves,
            allow_lr_flip: false,
        }
    }));
    o.moves.clear();
}

fn spatial_part(r: &Request, o: &mut Object, part: &str) -> Result<usize> {
    let i = match part {
        "direct" => 0,
        "ambience" => 1,
        _ => bail!("use :direct or :ambience"),
    };
    ensure!(!r.has("size"), "set size on the parent");
    if !o.moves.is_empty() || r.has("allow-lr-flip") || r.cmd == "object move" {
        split_motion(o);
        o.spatial_motion.as_mut().unwrap()[i].allow_lr_flip |= r.has("allow-lr-flip");
    }
    Ok(i)
}

// Position-only events inherit the parent size up to its next size change.
fn update_spatial_size(o: &mut Object, r: &Request, requested: usize) -> Result<()> {
    if o.topology != "direct_ambience" || !r.has("size") {
        return Ok(());
    }
    let sample = (requested + 255) / 512 * 512;
    let size = r.val("size", o.size)?;
    split_motion(o);
    for part in o.spatial_motion.iter_mut().flatten() {
        let i = part.moves.partition_point(|m| m.sample < sample);
        let previous = part.moves[..i].last().map_or(o.size, |m| m.size);
        for m in part.moves[i..]
            .iter_mut()
            .take_while(|m| m.size == previous)
        {
            m.size = size;
        }
    }
    Ok(())
}

fn move_at(
    r: &Request,
    requested: usize,
    start: &mut [Xyz],
    initial_size: &mut f64,
    moves: &mut Vec<Move>,
) -> Result<()> {
    let sample = (requested + 255) / 512 * 512;
    let prev = moves.iter().rev().find(|v| v.sample < sample);
    let mut positions = prev.map_or(&*start, |v| v.positions.as_slice()).to_vec();
    place(r, &mut positions)?;
    let size = r.val("size", prev.map_or(*initial_size, |v| v.size))?;
    if sample == 0 {
        start.copy_from_slice(&positions);
        *initial_size = size;
    } else {
        let ramp = r
            .val("ramp-frames-512", 8usize)?
            .checked_mul(512)
            .context("ramp overflow")?;
        moves.push(Move {
            sample,
            requested,
            ramp,
            positions,
            size,
        });
        moves.sort_by_key(|v| v.sample)
    }
    Ok(())
}
pub(crate) fn fx(r: &Request, kind: &str, rate: u32) -> Result<Effect> {
    let freq = if matches!(kind, "bass-mono" | "harmonic_bass") {
        120.
    } else if kind == "deesser" {
        7200.
    } else {
        1000.
    };
    Ok(Effect {
        kind: kind.into(),
        filter: r.get("filter").unwrap_or("peak").into(),
        frequency: r.val("frequency", freq)?,
        q: r.val("q", 0.707)?,
        gain_db: r.val("gain-db", 0.)?,
        threshold: r.val("threshold", if kind == "resonance" { 9. } else { -20. })?,
        ratio: r.val("ratio", 3.)?,
        attack_ms: r.val("attack-ms", 5.)?,
        release_ms: r.val("release-ms", 100.)?,
        amount: r.val("amount", 4.)?,
        sidechain: r.get("sidechain").map(str::to_string),
        linked: !r.has("unlinked"),
        bypass: false,
        replay_dsp_version: None,
        automation: Default::default(),
        harmonics: if kind == "harmonic_bass" {
            Some([r.val("second", 0.15)?, r.val("third", 0.08)?])
        } else {
            None
        },
        debleed: if kind == "debleed" {
            Some(Debleed {
                strength: r.val("strength", 0.6)?,
                floor_db: r.val("floor-db", -24.)?,
                return_to_front: r.has("return-to-front"),
            })
        } else {
            None
        },
        resonance: if kind == "resonance" {
            Some(Resonance {
                sharpness: r.val("sharpness", 1.)?,
                max_cut_db: r.val("max-cut-db", 6.)?,
                min_hz: r.val("min-hz", 100.)?,
                max_hz: r.val("max-hz", 20000.)?,
            })
        } else {
            None
        },
        alignment: if kind == "align" {
            ensure!(
                !(r.has("delay-samples") && r.has("delay-ms")),
                "choose one delay unit"
            );
            let samples = r.val(
                "delay-samples",
                r.val("delay-ms", 0.)? * (rate as f64 / 1000.),
            )?;
            ensure!(samples.abs() <= rate as f64 / 20., "delay exceeds 50 ms");
            Some(Alignment {
                delay_samples: (samples * 100.).round() / 100.,
                invert: match r.get("polarity") {
                    Some("invert") => true,
                    None | Some("normal") => false,
                    _ => bail!("invalid polarity"),
                },
                allpass_hz: r.get("allpass-hz").map(str::parse).transpose()?,
            })
        } else {
            None
        },
        gate: if kind == "gate" {
            Some(Gate {
                open_db: r.val("open-threshold-db", -35.)?,
                close_db: r.val("close-threshold-db", -45.)?,
                hold_ms: r.val("hold-ms", 30.)?,
                range_db: r.val("range-db", 60.)?,
            })
        } else {
            None
        },
        multiband: if kind == "multiband" {
            Some(if r.has("bands") {
                serde_json::from_value(r.json_arg("bands")?)?
            } else {
                MultiBand::default()
            })
        } else {
            None
        },
        sidechain_tap: r.get("sidechain-tap").map(str::to_owned),
        topology: r.get("topology").map(str::to_owned),
        band_low_hz: r
            .get("band-low-hz")
            .map(|_| r.val("band-low-hz", Default::default()))
            .transpose()?,
        band_high_hz: r
            .get("band-high-hz")
            .map(|_| r.val("band-high-hz", Default::default()))
            .transpose()?,
        match_level: r.has("match-level").then_some(true),
        mode: r.get("mode").map(str::to_owned),
        engine: r.get("engine").map(str::to_owned),
        max_range_db: r
            .get("max-range-db")
            .map(|_| r.val("max-range-db", Default::default()))
            .transpose()?,
        direction: r.get("direction").map(str::to_owned),
        lookahead_ms: r
            .get("lookahead-ms")
            .map(|_| r.val("lookahead-ms", Default::default()))
            .transpose()?,
        auto_release: r.has("auto-release").then_some(true),
        mix: r
            .get("mix")
            .map(|_| r.val("mix", Default::default()))
            .transpose()?,
        detector: r.get("detector").map(str::to_owned),
        knee_db: r
            .get("knee-db")
            .map(|_| r.val("knee-db", Default::default()))
            .transpose()?,
        sc_highpass_hz: r
            .get("sc-highpass")
            .map(|_| r.val("sc-highpass", Default::default()))
            .transpose()?,
        sc_lowpass_hz: r
            .get("sc-lowpass")
            .map(|_| r.val("sc-lowpass", Default::default()))
            .transpose()?,
        phase_mode: r.get("phase").map(str::to_owned),
        taps: r
            .get("taps")
            .map(|_| r.val("taps", Default::default()))
            .transpose()?,
        slope_db: r
            .get("slope")
            .map(|_| r.val("slope", Default::default()))
            .transpose()?,
        filter_family: r.get("family").map(str::to_owned),
        channel_mode: if kind == "bass-mono" {
            Some("side".into())
        } else {
            r.get("channel-mode").map(str::to_owned)
        },
    })
}
fn chain(r: &Request, s: &mut Scene) -> Result<Option<Value>> {
    let bus = if r.cmd == "master eq" {
        "master"
    } else {
        r.get("object")
            .or(r.get("bus"))
            .context("specify --object or --bus")?
    };
    let list = s.chains.entry(bus.into()).or_default();
    if r.cmd == "dsp chain" {
        let i = r.val("index", usize::MAX)?;
        let action = r.get("action").unwrap_or("list");
        if action == "list" {
            return Ok(Some(json!({"bus":bus,"chain":list})));
        }
        ensure!(i < list.len(), "chain index out of bounds");
        match action {
            "remove" => {
                list.remove(i);
            }
            "enable" | "bypass" => list[i].bypass = action == "bypass",
            "move" => {
                let j = r.val("to", usize::MAX)?;
                ensure!(j < list.len(), "invalid destination");
                let v = list.remove(i);
                list.insert(j, v);
            }
            _ => bail!("unknown chain action"),
        }
    } else {
        list.push(fx(
            r,
            r.cmd.split_whitespace().nth(1).unwrap(),
            s.sample_rate,
        )?)
    }
    Ok(None)
}
fn aux(r: &Request, s: &mut Scene, m: &Manifest) -> Result<()> {
    let frames = s.mix_frames();
    let id = r.need("aux")?.to_string();
    if r.cmd == "aux remove" {
        let i = s
            .aux
            .iter()
            .position(|a| a.id == id)
            .context("unknown Aux")?;
        s.aux.remove(i);
        s.muted.retain(|x| *x != id);
        if s.solo.as_ref() == Some(&id) {
            s.solo = None;
        }
        return Ok(());
    }
    if r.cmd == "aux reverb" {
        let mut positions: Vec<Xyz> = if r.has("positions") {
            serde_json::from_value(r.json_arg("positions")?)?
        } else {
            vec![
                [-1., 1., 0.],
                [1., 1., 0.],
                [-1., -1., 0.],
                [1., -1., 0.],
                [-0.7, 0.7, 1.],
                [0.7, 0.7, 1.],
                [-0.7, -0.7, 1.],
                [0.7, -0.7, 1.],
            ]
        };
        let effect = if r.has("ir") {
            ensure!(
                !["pre-delay-ms", "decay-ms", "damping", "diffusion"]
                    .iter()
                    .any(|k| r.has(k)),
                "FDN settings cannot be combined with IR"
            );
            let ir = r.path("ir")?.canonicalize()?;
            let channels = io::bwf::Reader::new(std::fs::File::open(&ir)?)?
                .info()
                .format
                .channels as usize;
            if !r.has("positions") {
                positions.truncate(channels);
            }
            AuxEffect::Convolution {
                sha256: io::hash(&ir)?,
                conversion: None,
                ir,
                positions,
            }
        } else {
            AuxEffect::Fdn {
                positions,
                pre_delay_ms: r.val("pre-delay-ms", 12.)?,
                decay_ms: r.val("decay-ms", 1800.)?,
                diffusion: r.val("diffusion", 0.85)?,
                damping: r.val("damping", 0.35)?,
            }
        };
        s.aux.push(AuxBus {
            id: id.clone(),
            sends: vec![],
            returns: Default::default(),
            effect,
        });
    }
    if r.cmd == "aux delay" {
        let taps = if r.has("taps") {
            ensure!(
                !r.has("delay-ms") && !r.has("division") && !r.has("xyz") && !r.has("gain-db"),
                "choose a tap file or one delay"
            );
            serde_json::from_value(r.json_arg("taps")?)?
        } else {
            vec![DelayTap {
                ms: r.get("delay-ms").map(str::parse).transpose()?,
                division: r.get("division").map(str::to_owned),
                xyz: xyz(r.get("xyz").unwrap_or("0,-1,0"))?,
                gain_db: r.val("gain-db", 0.)?,
                highpass_hz: None,
                lowpass_hz: None,
            }]
        };
        s.aux.push(AuxBus {
            id: id.clone(),
            sends: vec![],
            returns: Default::default(),
            effect: AuxEffect::Delay { taps },
        });
    }
    let a = s
        .aux
        .iter_mut()
        .find(|a| a.id == id)
        .context("unknown Aux")?;
    ensure!(!(r.has("object") && r.has("bus")), "choose one send source");
    if r.cmd == "aux automate" || r.cmd == "aux move" {
        let src = r.get("object").or(r.get("bus"));
        ensure!(
            r.has("return") != src.is_some(),
            "select one send or return"
        );
        let levels = if let Some(source) = src {
            &mut a
                .sends
                .iter_mut()
                .find(|t| t.source == source)
                .context("unknown send")?
                .levels
        } else {
            let i = r.val("return", 0usize)?;
            let position = *a
                .positions()
                .get(i.wrapping_sub(1))
                .context("return numbers start at 1")?;
            let channel = a.returns.entry(i).or_insert(AuxReturn {
                position,
                size: 0.,
                levels: vec![],
                moves: vec![],
            });
            if r.cmd == "aux move" {
                return move_at(
                    r,
                    time(r, m, frames)?,
                    std::slice::from_mut(&mut channel.position),
                    &mut channel.size,
                    &mut channel.moves,
                );
            }
            &mut channel.levels
        };
        levels.push(point(r, m, frames)?);
        levels.sort_by_key(|p| p.sample);
        return Ok(());
    }
    if r.has("object") || r.has("bus") || r.cmd == "aux send" {
        let source = r
            .get("object")
            .or(r.get("bus"))
            .context("provide object or group")?
            .to_string();
        let prev = a
            .sends
            .iter()
            .position(|t| t.source == source)
            .map(|i| a.sends.remove(i));
        if !r.has("off") {
            a.sends.push(AuxSend {
                source,
                pre: r.has("pre"),
                gain_db: r.val("send-db", prev.as_ref().map_or(-6., |v| v.gain_db))?,
                levels: prev.map(|p| p.levels).unwrap_or_default(),
            });
        }
    } else {
        ensure!(!r.has("pre") && !r.has("send-db"), "select an Aux source");
    }
    Ok(())
}
fn low_end(r: &Request, s: &mut Scene, m: &Manifest) -> Result<()> {
    let frames = s.mix_frames();
    let l = &mut s.low_end;
    let source = || {
        r.get("stem")
            .or(r.get("object"))
            .context("missing --stem or --object")
    };
    match r.cmd.as_str() {
        "lfe send" | "lfe crossover" => {
            ensure!(
                !r.has("mode") || r.cmd == "lfe crossover",
                "mode requires crossover"
            );
            if r.has("off") && !r.has("stem") && !r.has("object") {
                l.mode = "off".into();
                return Ok(());
            }
            l.mode = "selective_send".into();
            l.highpass = r.val("highpass", l.highpass)?;
            l.lowpass = r.val("lowpass", l.lowpass)?;
            l.trim_db = r.val("trim", l.trim_db)?;
            l.delay = r.val("delay", l.delay)?;
            if let Some(p) = r.get("polarity") {
                l.invert = match p {
                    "normal" => false,
                    "invert" => true,
                    _ => bail!("invalid polarity"),
                }
            }
            if r.has("stem") || r.has("object") || r.cmd == "lfe crossover" {
                let k = source()?;
                let old = l
                    .sends
                    .iter()
                    .position(|t| t.stem_id == k)
                    .map(|i| l.sends.remove(i));
                let db = if r.has("off") {
                    None
                } else {
                    Some(r.val("send-db", old.as_ref().and_then(|x| x.db).unwrap_or(-3.))?)
                };
                let crossover = if r.cmd == "lfe crossover" {
                    Some(r.val("frequency", 80.)?)
                } else {
                    None
                };
                l.sends.push(Send {
                    stem_id: k.into(),
                    db,
                    crossover,
                    crossover_mode: r.get("mode").map(str::to_owned),
                    pre: r.has("pre"),
                    levels: old
                        .filter(|_| !r.has("off"))
                        .map_or_else(Vec::new, |v| v.levels),
                });
            }
        }
        "lfe limit" => {
            l.ceiling_dbtp = if r.has("off") {
                None
            } else {
                Some(r.val("ceiling", -3.)?)
            };
        }
        "lfe phase" => {
            if r.has("off") {
                l.allpass_hz = None;
                l.allpass_q = None;
            } else {
                l.allpass_hz = Some(r.need("allpass-hz")?.parse()?);
                l.allpass_q = Some(r.val("allpass-q", std::f64::consts::FRAC_1_SQRT_2)?);
            }
        }
        "lfe duck" => {
            l.duck_source = if r.has("off") {
                None
            } else {
                Some(source()?.to_owned())
            };
            l.duck_db = r.val("amount", 4.)?;
        }
        "lfe synth" => {
            if r.has("off") {
                l.synth.clear();
                return Ok(());
            }
            let kind = r.get("kind").unwrap_or("glide");
            let samples = if r.has("downbeats") {
                m.structure["downbeats"]
                    .as_array()
                    .context("missing downbeats")?
                    .iter()
                    .map(|v| v.as_u64().map(|i| i as usize).context("bad downbeat"))
                    .collect::<Result<Vec<_>>>()?
            } else if matches!(kind, "subharmonic" | "subharmonic_pll") {
                vec![]
            } else {
                vec![time(r, m, m.frames)?]
            };
            ensure!(
                matches!(kind, "subharmonic" | "subharmonic_pll") || !samples.is_empty(),
                "no trigger times"
            );
            l.synth.push(Synth {
                source: source()?.to_string(),
                kind: kind.into(),
                samples,
                level_db: r.val("gain-db", -12.)?,
                hz: r.val("frequency", 58.)?,
                end_hz: r.val("end-hz", 34.)?,
                duration: r.val("duration", 0.28)?,
            })
        }
        "lfe automate" => {
            if r.has("silent") {
                let (a, b) = super::source::range(r, frames, m.sample_rate, Some(&m.structure))?;
                l.silent.push([a, b]);
            } else {
                let p = point(r, m, m.frames)?;
                let points = if let Some(k) = r.get("stem") {
                    &mut l
                        .sends
                        .iter_mut()
                        .find(|t| t.stem_id == k)
                        .context("no send for stem")?
                        .levels
                } else {
                    &mut l.levels
                };
                points.push(p);
                points.sort_by_key(|x| x.sample)
            }
        }
        _ => bail!("unknown low-end edit"),
    }
    Ok(())
}
// Validate the staged WAV with the scene before publishing either file.
// The destination sits beside the scene, so the final IR reference is relative.
fn import_ir(r: &Request, out: &mut Outputs, s: &mut Scene) -> Result<Option<io::TempDir>> {
    let Some(AuxEffect::Convolution {
        ir,
        sha256,
        conversion,
        ..
    }) = s.aux.last_mut().map(|b| &mut b.effect)
    else {
        return Ok(None);
    };
    let info = io::bwf::Reader::new(std::fs::File::open(&*ir)?)?.info();
    let rate = info.format.sample_rate;
    if rate == s.sample_rate {
        return Ok(None);
    }
    ensure!(
        (1..=118).contains(&info.format.channels) && info.frames > 0,
        "invalid IR shape"
    );
    let work = r.work()?;
    let scratch = io::tempdir_in(&work)?;
    let raw = scratch.path().join("converted.wav");
    let dest = if r.dry() {
        if r.has("output") {
            io::fresh(&r.out()?.with_extension("ir.wav"))?;
        }
        scratch.path().join("ir.wav")
    } else {
        out.stage(&r.out()?.with_extension("ir.wav"))?
    };
    let report = io::worker(
        &work,
        json!({"cmd":"ir","path":ir,"dest":raw,"rate":s.sample_rate}),
    )?;
    io::verify(ir, sha256)?;
    // libsndfile adds a timestamped PEAK chunk. Only hash and publish the
    // canonical float WAV so a dry run and a later import share an identity.
    let pcm = io::Audio::read(&raw)?;
    ensure!(
        pcm.rate == s.sample_rate
            && pcm.channels() == info.format.channels as usize
            && report["frames"] == pcm.frames(),
        "converted IR shape mismatch"
    );
    pcm.write(&dest)?;
    *conversion = Some(IrConversion {
        source_sha256: sha256.clone(),
        source_rate: rate,
        target_rate: s.sample_rate,
        resampler: "soxr VHQ".into(),
        version: report["version"]
            .as_str()
            .context("missing soxr version")?
            .to_owned(),
        gain: rate as f64 / s.sample_rate as f64,
    });
    *sha256 = io::hash(&dest)?;
    *ir = dest;
    Ok(Some(scratch))
}

pub fn command(r: &Request, out: &mut Outputs) -> Result<Value> {
    let (mut s, m) = if r.cmd == "scene init" {
        let p = r.input()?;
        let m = Manifest::from_path(p)?;
        m.verify(p)?;
        let mut s = Scene::new(&m, p, r.get("name").unwrap_or("MacinRemix"))?;
        if let Some(v) = r.get("stem") {
            for k in v.split(',') {
                s.add(&m, k, "stereo_pair")?;
            }
        } else if !r.has("empty") {
            for x in m.stems.iter().filter(|x| x.eligible) {
                s.add(&m, &x.stem_id, "stereo_pair")?;
            }
        }
        (s, m)
    } else {
        load(r)?
    };
    let object = || {
        r.get("object")
            .or(r.get("stem"))
            .context("object name required")
    };
    let mut direction = None;
    let mut spatial_info = None;
    let mut edit_warnings = vec![];
    let edited_spatial = matches!(
        r.cmd.as_str(),
        "object set" | "object move" | "object remove"
    ) && spatial::edit(r, &mut s, &m)?;
    if r.cmd == "object set" && !edited_spatial {
        ensure!(
            !r.has("strength")
                && !r.has("confidence")
                && !r.has("follow")
                && !r.has("bass-route")
                && !r.has("frequency")
                && !r.has("send-db"),
            "select an extracted spatial object"
        );
    }
    match r.cmd.as_str() {
        _ if edited_spatial => {}
        "object extract" => spatial_info = Some(spatial::add(r, &mut s, &m)?),
        "scene init" => {}
        "scene tail" => {
            ensure!(
                r.has("tail-padding-samples") || r.has("fade-in-ms") || r.has("fade-out-ms"),
                "specify padding or fade"
            );
            s.tail_padding_samples = r.val("tail-padding-samples", s.tail_padding_samples)?;
            for (key, slot, lo, hi) in [
                ("fade-in-ms", &mut s.fade_in_samples, 1., 5.),
                ("fade-out-ms", &mut s.fade_out_samples, 5., 50.),
            ] {
                if r.has(key) {
                    let ms = r.val(key, 0f64)?;
                    ensure!(ms == 0. || (lo..=hi).contains(&ms), "invalid {key}");
                    *slot = io::ms_frames(ms, m.sample_rate);
                }
            }
        }
        "scene validate" | "spec validate" => {
            m.verify(&s.manifest)?;
            if !r.has("output") {
                s.set_relative(r.input()?)?;
                return Ok(serde_json::to_value(s)?);
            }
        }
        "dsp decorrelate" => {
            let o = s.object(object()?)?;
            o.decorrelate = if r.has("off") {
                None
            } else {
                Some(r.val("strength", 0.6)?)
            };
        }
        "object add" => {
            let k = object()?;
            let top = r.get("topology").unwrap_or("stereo_pair");
            s.add(&m, k, top)?;
            if matches!(top, "directional_mono" | "directional_split") {
                direction = set_topology(&mut s, &m, k, top)?;
            }
        }
        "object remove" => {
            let k = object()?;
            s.object(k)?;
            s.objects.retain(|o| o.stem_id != k);
            s.low_end.sends.retain(|x| x.stem_id != k);
            s.chains.remove(k);
            s.muted.retain(|v| target(v).0 != k);
            if s.solo.as_deref().is_some_and(|v| target(v).0 == k) {
                s.solo = None
            }
        }
        "object set" | "object split" => {
            let (k, part) = target(object()?);
            if let Some(top) = r.get("topology") {
                ensure!(part.is_none(), "set topology on the whole stem");
                if top != s.object(k)?.topology
                    || (matches!(top, "directional_mono" | "directional_split")
                        && r.cmd == "object split")
                {
                    direction = set_topology(&mut s, &m, k, top)?;
                }
            } else {
                ensure!(r.cmd != "object split", "missing --topology")
            }
            let o = s.object(k)?;
            if let Some(part) = part
                && o.topology == "direct_ambience"
            {
                let j = spatial_part(r, o, part)?;
                place(
                    r,
                    if j == 0 {
                        &mut o.positions[..1]
                    } else {
                        &mut o.positions[1..]
                    },
                )?;
                if r.has("gain-db") {
                    o.spatial_gains.get_or_insert([0.; 2])[j] = r.val("gain-db", 0.)?;
                }
            } else if let Some(part) = part {
                let i = component(o, part)?;
                let comp_id = o.component_id(i);
                let c = &mut o.components[i];
                c.allow_lr_flip |= r.has("allow-lr-flip");
                place(r, &mut o.positions[i..=i])?;
                if r.has("xyz") {
                    if c.source_pan.follow {
                        edit_warnings.push(json!({
                            "code": "source_pan_follow_disabled",
                            "object": comp_id,
                            "message": "manual --xyz disabled automatic source_pan tracking"
                        }));
                    }
                    c.source_pan.follow = false;
                }
                c.gain_db = r.val("gain-db", c.gain_db)?;
                if r.has("size") {
                    c.size = Some(r.val("size", o.size)?);
                }
            } else {
                o.allow_lr_flip |= r.has("allow-lr-flip");
                ensure!(
                    o.components.is_empty() || !(r.has("left-xyz") || r.has("right-xyz")),
                    "use --object STEM:N --xyz for split components"
                );
                place(r, &mut o.positions)?;
                if r.has("xyz") {
                    let mut disabled = false;
                    for pan in o
                        .source_pan
                        .iter_mut()
                        .chain(o.components.iter_mut().map(|c| &mut c.source_pan))
                    {
                        if pan.follow {
                            disabled = true;
                        }
                        pan.follow = false;
                    }
                    if disabled {
                        edit_warnings.push(json!({
                            "code": "source_pan_follow_disabled",
                            "object": k,
                            "message": "manual --xyz disabled automatic source_pan tracking; use stereo_pair or re-run object split to restore"
                        }));
                    }
                }
                o.gain_db = r.val("gain-db", o.gain_db)?;
                update_spatial_size(o, r, 0)?;
                o.size = r.val("size", o.size)?;
            }
        }
        "object mute" | "object solo" => {
            let k = object()?;
            if r.cmd == "object solo" {
                s.solo = (!r.has("off")).then(|| k.to_owned());
            } else {
                s.muted.retain(|x| x != k);
                if !r.has("off") {
                    s.muted.push(k.to_owned())
                }
            }
        }
        "object move" => {
            let (k, part) = target(object()?);
            let o = s.object(k)?;
            let requested = time(r, &m, m.frames)?;
            o.allow_lr_flip |= part.is_none() && r.has("allow-lr-flip");
            let index = if o.topology == "direct_ambience" {
                part.map(|p| spatial_part(r, o, p)).transpose()?
            } else {
                part.map(|v| component(o, v)).transpose()?
            };
            update_spatial_size(o, r, requested)?;
            if let Some(parts) = &mut o.spatial_motion {
                for (i, branch) in parts.iter_mut().enumerate() {
                    if index.is_some_and(|j| i != j) {
                        continue;
                    }
                    let range = if i == 0 { 0..1 } else { 1..3 };
                    let mut command = r.clone();
                    if i == 0 && index.is_none() {
                        command.opts.remove("left-xyz");
                        command.opts.remove("right-xyz");
                        if !r.has("xyz") && !r.has("size") {
                            continue;
                        }
                    }
                    move_at(
                        &command,
                        requested,
                        &mut o.positions[range],
                        &mut o.size,
                        &mut branch.moves,
                    )?;
                }
            } else if o.components.is_empty() {
                if let Some(pan) = &mut o.source_pan {
                    if pan.follow {
                        edit_warnings.push(json!({
                            "code": "source_pan_follow_disabled",
                            "object": k,
                            "message": "manual object move disabled automatic source_pan tracking"
                        }));
                    }
                    pan.follow = false;
                }
                move_at(r, requested, &mut o.positions, &mut o.size, &mut o.moves)?;
            } else {
                let stem_id = o.stem_id.clone();
                for (i, c) in o.components.iter_mut().enumerate() {
                    if index.is_none_or(|j| i == j) {
                        c.allow_lr_flip |= r.has("allow-lr-flip");
                        if c.source_pan.follow {
                            edit_warnings.push(json!({
                                "code": "source_pan_follow_disabled",
                                "object": format!("{stem_id}:{}", i + 1),
                                "message": "manual object move disabled automatic source_pan tracking"
                            }));
                        }
                        c.source_pan.follow = false;
                        let initial = c.size.unwrap_or(o.size);
                        let mut size = initial;
                        move_at(
                            r,
                            requested,
                            &mut o.positions[i..=i],
                            &mut size,
                            &mut c.moves,
                        )?;
                        if size != initial {
                            c.size = Some(size);
                        }
                    }
                }
            }
        }
        "route" => {
            if r.has("left-xyz") || r.has("right-xyz") {
                place(r, &mut s.front)?
            } else if r.has("send-db") {
                let mut a = r.clone();
                a.cmd = "lfe send".into();
                low_end(&a, &mut s, &m)?;
            } else {
                s.object(object()?)?.group = if r.has("off") {
                    None
                } else {
                    Some(r.need("group")?.to_owned())
                }
            }
        }
        "automation"
            if r.has("index")
                || r.has("parameter")
                || r.has("value")
                || r.has("bus")
                || r.has("section-only") =>
        {
            ensure!(
                r.has("object") != r.has("bus") && !r.has("off") && !r.has("gain-db"),
                "choose one DSP target, --parameter and --value"
            );
            let bus = r.get("object").or(r.get("bus")).context("missing target")?;
            let i = r.need("index")?.parse::<usize>()?;
            let fx = s
                .chains
                .get_mut(bus)
                .and_then(|v| v.get_mut(i))
                .context("missing DSP node")?;
            let sample = time(r, &m, m.frames)?;
            let until = if r.has("section-only") {
                r.need("section")?;
                Some(super::source::range(r, m.frames, m.sample_rate, Some(&m.structure))?.1)
            } else {
                None
            };
            let key = r.need("parameter")?.replace('-', "_");
            let points = fx.automation.entry(key).or_default();
            points.push(ParameterPoint {
                sample,
                ramp: r.val("ramp-samples", m.sample_rate as usize / 10)?,
                value: r.need("value")?.parse()?,
                until,
            });
            points.sort_by_key(|p| p.sample);
        }
        "automation" => {
            let o = s.object(object()?)?;
            o.levels.push(point(r, &m, m.frames)?);
            o.levels.sort_by_key(|v| v.sample);
        }
        c if c.starts_with("aux ") => aux(r, &mut s, &m)?,
        "lfe sources" => {
            return Ok(
                json!({"sends":s.low_end.sends,"sources":m.stems.iter().filter(|x|x.eligible).map(|v|&v.stem_id).collect::<Vec<_>>()}),
            );
        }
        "master limit" => {
            let t = &mut s.mastering;
            t.limiter = !r.has("off");
            if !t.limiter {
                ensure!(!r.has("mode"), "choose --off or --mode");
                t.limiter_mode = None;
            } else if let Some(mode) = r.get("mode") {
                t.limiter_mode = Some(mode.to_owned());
            }
            if !t.render_aware() {
                t.release_ms = None;
                t.fast_release_ms = None;
            }
            if r.has("release-ms") {
                t.release_ms = Some(r.val("release-ms", 160.)?);
            }
            if r.has("fast-release-ms") {
                t.fast_release_ms = Some(r.val("fast-release-ms", 25.)?);
            }
            if !t.limiter || r.has("soft-clip-db") {
                let amount = r.val("soft-clip-db", 0.)?;
                t.soft_clip_db = (amount != 0.).then_some(amount);
                t.clip_threshold_db = None;
                t.clip_knee_db = None;
            }
            if r.has("clip-threshold-db") {
                t.clip_threshold_db = Some(r.val("clip-threshold-db", 0.)?);
            }
            if r.has("clip-knee-db") {
                t.clip_knee_db = Some(r.val("clip-knee-db", 1.)?);
            }
            t.lookahead_ms = r.val("lookahead-ms", t.lookahead_ms)?;
            t.max_reduction = r.val("max-reduction", t.max_reduction)?;
        }
        c if c.starts_with("dsp ") || c == "master eq" => {
            if let Some(v) = chain(r, &mut s)? {
                return Ok(v);
            }
        }
        c if c.starts_with("lfe ") => low_end(r, &mut s, &m)?,
        _ => bail!("unsupported edit"),
    }
    if let Some(method) = r.get("method") {
        s.method = method.into()
    }
    let importing = r.cmd == "aux reverb" && r.has("ir");
    let _scratch = if importing {
        import_ir(r, out, &mut s)?
    } else {
        None
    };
    s.validate(&m)?;
    let hash = s.hash()?;
    let n = s.tracks().len();
    if !r.dry() {
        s.set_relative(r.out()?)?;
    }
    if importing
        && let Some(AuxEffect::Convolution {
            ir,
            conversion: Some(_),
            ..
        }) = s.aux.last_mut().map(|b| &mut b.effect)
    {
        *ir = if r.dry() {
            std::path::PathBuf::from("<converted IR>")
        } else {
            r.out()?
                .with_extension("ir.wav")
                .file_name()
                .context("invalid IR name")?
                .into()
        };
    }
    if !r.dry() {
        io::save(&out.stage(r.out()?)?, &s)?;
    }
    let mut result = json!({"scene":s,"spec_sha256":hash,"object_tracks":n,"dry_run":r.dry()});
    let mut warnings = mr_engine::mix::scene_crossover_warnings(&s);
    warnings.extend(edit_warnings);
    if !warnings.is_empty() {
        result["warnings"] = warnings.into();
    }
    if let Some(info) = spatial_info {
        result["spatial"] = info;
    }
    if let Some(info) = direction {
        result[r.need("topology")?] = info;
    }
    Ok(result)
}
