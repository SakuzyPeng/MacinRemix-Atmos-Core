use anyhow::{Result, ensure};
use clap::{Arg, ArgAction, Command};
use mr_io::{self as io, Outputs};
use mr_spec::Request;
use serde_json::{Value, json};
use std::{env, path::PathBuf, sync::atomic::Ordering};

fn leaf(mut cmd: Command, args: &'static str) -> Command {
    let mut list = Vec::new();
    for raw in args.split_whitespace() {
        let flag = raw.starts_with('+');
        let k = raw.trim_start_matches('+');
        if list.contains(&k) {
            continue;
        }
        list.push(k);
        let mut a = Arg::new(k).long(k);
        if k == "device" {
            a = if cmd.get_name() == "structure" {
                a.value_parser(["auto", "mlx"]).conflicts_with("from-json")
            } else {
                a.value_parser(["auto", "mlx", "cuda", "rocm", "mps", "cpu"])
            };
        }
        let help = match k {
            "from-json" => {
                "Import beats, downbeats and segments in seconds without running a model"
            }
            "device" => "Inference device (default: auto, accelerators only)",
            "allow-cpu-fallback" => "Permit auto to select CPU only if no accelerator is available",
            "probe-report" => {
                "Also write the initial master analyze report before candidate corrections"
            }
            "peak-hotspots" => {
                "Report the loudest 1..1000 peak events per path, separated by 50 ms"
            }
            "mode" if cmd.get_name() == "limit" => {
                "source_peak (legacy) or render_aware_tp (strict project ceiling)"
            }
            "mode" if cmd.get_name() == "deesser" => "split_band (default) or wideband_shelf",
            "fast-release-ms" => "Transient limiter release in ms (default 25)",
            "release-ms" if cmd.get_name() == "limit" => {
                "Sustained limiter release in ms (default 160)"
            }
            "soft-clip-db" => "Pre-limiter oversampled soft clipping depth in dB (0 disables)",
            "clip-threshold-db" => "Soft clipping onset in dBFS",
            "clip-knee-db" => "Soft clipping knee width in dB",
            "channel-mode" => {
                "stereo, mid, side, left or right. Only defined L/R pairs are selectable"
            }
            "slope" => "High/low pass slope in dB/octave (12, 24 or 48)",
            "family" => "butterworth or lr",
            "phase" => "minimum (default) or linear with automatic delay compensation",
            "taps" if cmd.get_name() == "delay" => {
                "JSON array of delay taps (ms or division, xyz, gain_db and optional filters)"
            }
            "bands" => "JSON with cuts_hz and one dynamics object per band (2-4 bands)",
            "mode" if cmd.get_name() == "crossover" => {
                "subtractive (default), lr4_complementary or linear_phase"
            }
            "aux" => "Unique effect bus name",
            "return" => "One-based return channel of this Aux bus",
            "division" => "Beat-grid division, e.g. 1/8 or 1/4D for a dotted quarter",
            "positions" => "JSON list of [x,y,z] return coordinates in channel order",
            "ir" => "IR WAV. Converted to the project rate on import and included in archives",
            "with-effects" => "Recalculate wet returns from just the selected solo source",
            "bass-route" => "Spatial low frequencies: inherit, full, crossover or send",
            "confidence" => "Spatial extraction confidence threshold, 0..1",
            "follow" => "Restore automatic spatial placement and discard manual moves",
            "select" if cmd.get_name() == "extract" => {
                "Comma-separated spatial candidate numbers (default all)"
            }
            "spatial-cues" => {
                "Measure stereo delays and frequency-dependent level and phase at the project rate"
            }
            "spatial-events" => "Include sample-timed onset records in the spatial report",
            "timeline" => "Measure 400 ms and 3 s loudness, PSR, crest and section statistics",
            "tail-padding-samples" => {
                "Extra project frames for effect decay after the source (default 0)"
            }
            "fade-in-ms" => "Opening fade in ms (1-5, 0 disables)",
            "fade-out-ms" => "Fade ending at the delivery boundary in ms (5-50, 0 disables)",
            "method" if cmd.get_name() != "combine" => {
                "multichannel_wiener (default), multichannel_wiener_transient (HPSS 1024/4096), joint_power_mask or complex_consistency"
            }
            "postprocess" => "auto (required). Combine the original low band with restored highs",
            "model" if cmd.get_name() == "restore" => "apollo_vocals, apollo_uni or apollo_mp3",
            "rate" => "Target rate in Hz (44100 or 48000, default 48000)",
            "resample" => {
                "Resample a non-48 kHz stereo input to 48 kHz with soxr VHQ after native-rate declipping and DC removal"
            }
            "declip" => "Repair confirmed plateaus using Hermite by default",
            "declip-method" => {
                "Enable declipping with hermite or ar (bidirectional Burg prediction)"
            }
            "highpass-order" => {
                "1 (default), 2, 4 or linear. Requires confirmed infrasonic evidence"
            }
            "parameter" => "Automate gain_db, threshold, mix, frequency, max_range_db or bypass",
            "value" => "DSP target value. Use 1 to bypass, 0 to enable",
            "section-only" => "Restore the previous DSP value by the end of the selected section",
            "match-lufs" if flag => "Match both files to the quieter input, export aligned copies",
            "match-lufs" => "Audition-only LUFS target. Over 0 dBTP warns without limiting",
            "export-a" | "export-b" => {
                "Destination for a matched WAV copy (default A.matched.wav or B.matched.wav)"
            }
            "export-delta" => "Write unscaled B minus A after optional loudness matching",
            "band" => "Low and high frequencies for alignment in Hz (default 30,100)",
            "delay-samples" => "Signed offset in project frames (up to 50 ms, rounded to 0.01)",
            "floor-db" => "Minimum de-bleed gain in dB (default -24)",
            "return-to-front" => "Add the removed signal to the front residual",
            "open-threshold-db" => "Gate opening level (default -35)",
            "close-threshold-db" => "Gate closing level, below opening level (default -45)",
            "pre"
                if cmd.get_name() == "send"
                    || cmd.get_name() == "delay"
                    || cmd.get_name() == "reverb" =>
            {
                "Use the pre-fader send. On lfe send this selects the pre-DSP input"
            }
            "taps" => "Odd FIR length for linear phase (65..16385)",
            "detector" => "peak or rms",
            "sc-highpass" => "Detector high-pass in Hz (20..500)",
            "sc-lowpass" => "Detector low-pass in Hz",
            "auto-release" => "Combine fast and sustained level followers",
            "knee-db" => "Soft knee width (0..24 dB)",
            "mix" => "Processed fraction (0 dry, 1 wet)",
            "engine" => "svf for sample-modulated dynamic EQ",
            "direction" => "down above threshold or up below threshold",
            "max-range-db" => "Maximum dynamic EQ change (0..36 dB)",
            "match-level" => "Compensate linked RMS after saturation",
            "sidechain-tap" => "raw (frozen stem) or post_dsp (processed object or group)",
            "delta-audition" => {
                "Preview the removed signal of a deesser or resonance node at the specified zero-based chain index"
            }
            _ => "",
        };
        if !help.is_empty() {
            a = a.help(help);
        }

        if flag {
            a = a.action(ArgAction::SetTrue)
        } else {
            if k == "output" {
                a = a.short('o').visible_alias("out-dir")
            }
            if k == "topology" && cmd.get_name() == "saturation" {
                a = a.help("tanh, tube, tape or soft_clip");
            } else if k == "topology" {
                a = a.help("stereo_pair, center_mid, mono_energy_match, mid_side_split, directional_mono, direct_ambience or directional_split (up to 3 spectral sources, addressed as STEM:1 etc.)");
            }
            if [
                "xyz",
                "left-xyz",
                "right-xyz",
                "start",
                "end",
                "gain-db",
                "clip-threshold-db",
                "value",
                "threshold",
                "open-threshold-db",
                "close-threshold-db",
                "match-lufs",
                "target",
                "ceiling",
                "trim",
                "delay",
                "delay-samples",
                "delay-ms",
                "amount",
                "floor-db",
                "boost",
                "floor",
                "send-db",
                "attack-db",
                "sustain-db",
                "balance-db",
                "x",
                "y",
                "z",
            ]
            .contains(&k)
            {
                a = a.allow_negative_numbers(true)
            }
        }
        cmd = cmd.arg(a);
    }
    if list.contains(&"input") {
        cmd = cmd.arg(Arg::new("files").num_args(0..).conflicts_with("input"))
    }
    cmd
}
mod archive;
mod edit;
mod inference;
mod listen;
mod recipe;
mod restore;
mod source;
mod stems;
fn interface() -> Command {
    let mut root = Command::new("mremix")
        .version(env!("CARGO_PKG_VERSION"))
        .about("MacinRemix · offline object mastering and deterministic replay")
        .subcommand_required(true);
    for (k, h) in [
        ("json", "Machine-readable JSON"),
        ("dry-run", "Validate dependencies without writing results"),
        ("offline", "Forbid downloads"),
        ("report", "Write a new technical report"),
        ("work-dir", "Existing temporary workspace"),
        (
            "jobs",
            "Maximum concurrent mremix tasks (default: auto, 1: sequential)",
        ),
    ] {
        let mut a = Arg::new(k).long(k).global(true).help(h);
        if k == "jobs" {
            a = a.value_parser(clap::value_parser!(std::num::NonZeroUsize));
        } else if !matches!(k, "report" | "work-dir") {
            a = a.action(ArgAction::SetTrue)
        }
        root = root.arg(a)
    }
    for (name, help, subs) in [
        (
            "archive",
            "Package only verified release inputs",
            vec![("", "input output master build-report qc-report manifest")],
        ),
        (
            "verify",
            "Check installation, archive or master integrity",
            vec![("", "input sha256 recipe manifest")],
        ),
        (
            "clean",
            "List checked intermediate caches, remove with --apply",
            vec![("", "key +apply")],
        ),
        (
            "recipe",
            "Record the verified final production",
            vec![
                ("export", "input output build-report qc-report manifest"),
                ("inspect diff", "input"),
                ("validate", "input manifest"),
            ],
        ),
        (
            "run",
            "Execute a finished recipe from frozen PCM",
            vec![("", "input output manifest until")],
        ),
        (
            "replay",
            "Alias of run",
            vec![("", "input output manifest until")],
        ),
        (
            "qc",
            "Independently verify delivery and optional codecs",
            vec![(
                "",
                "input output +timeline peak-hotspots build-report spec manifest verify-codecs hrtf-from room room-hrir sofa",
            )],
        ),
        (
            "compile",
            "Master and re-measure the S24 ADM",
            vec![(
                "",
                "input output probe-report peak-hotspots manifest target ceiling hrtf-from room room-hrir sofa",
            )],
        ),
        (
            "preview",
            "Render a selected scene window",
            vec![(
                "",
                "input output match-lufs solo mute +with-effects delta-audition object stem bus start end section manifest renderer hrtf-from room room-hrir sofa",
            )],
        ),
        (
            "render",
            "Render an ADM or scene",
            vec![(
                "",
                "input output match-lufs start end section manifest renderer hrtf-from room room-hrir sofa",
            )],
        ),
        (
            "inspect",
            "Read JSON state or WAVE/ADM metadata",
            vec![("", "input")],
        ),
        (
            "scene",
            "Build or validate a scene",
            vec![
                ("init", "input output +empty stem name method"),
                (
                    "tail",
                    "input output manifest tail-padding-samples fade-in-ms fade-out-ms",
                ),
                ("validate", "input output manifest"),
            ],
        ),
        (
            "spec",
            "Export the effective specification",
            vec![("validate", "input output manifest")],
        ),
        (
            "object",
            "Edit one audio object or pair",
            vec![
                ("add", "input output object stem topology"),
                ("remove", "input output object"),
                (
                    "extract",
                    "input output object stem start end section select strength confidence bass-route frequency send-db",
                ),
                (
                    "set",
                    "input output object topology gain-db size xyz left-xyz right-xyz +allow-lr-flip strength confidence bass-route frequency send-db +follow",
                ),
                (
                    "split",
                    "input output object topology gain-db size xyz left-xyz right-xyz +allow-lr-flip",
                ),
                (
                    "move",
                    "input output object size xyz left-xyz right-xyz +allow-lr-flip ramp-frames-512 sample at section beat bar",
                ),
                ("solo mute", "input output object +off"),
            ],
        ),
        (
            "route",
            "Edit the front pair, group or LFE send",
            vec![(
                "",
                "input output left-xyz right-xyz object group send-db +off",
            )],
        ),
        (
            "automation",
            "Change object gain or a DSP parameter by sample, section, second, beat or bar",
            vec![(
                "",
                "input output object bus index parameter value +section-only gain-db +off ramp-samples sample at section beat bar",
            )],
        ),
        (
            "dsp",
            "Edit an ordered DSP chain",
            vec![
                (
                    "eq",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked channel-mode slope family phase taps",
                ),
                (
                    "dynamic-eq",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked channel-mode engine max-range-db direction sidechain-tap",
                ),
                (
                    "compressor",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked detector knee-db sc-highpass sc-lowpass lookahead-ms +auto-release mix sidechain-tap",
                ),
                (
                    "expander",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked detector knee-db sc-highpass sc-lowpass lookahead-ms +auto-release mix sidechain-tap",
                ),
                (
                    "transient",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked sidechain-tap",
                ),
                (
                    "deesser",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked mode sidechain-tap",
                ),
                (
                    "saturation",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked mix topology band-low-hz band-high-hz +match-level",
                ),
                ("multiband", "input output bus object bands phase"),
                (
                    "gate",
                    "input output bus object open-threshold-db close-threshold-db hold-ms range-db attack-ms release-ms lookahead-ms sc-highpass sc-lowpass sidechain sidechain-tap",
                ),
                (
                    "align",
                    "input output bus object delay-samples delay-ms polarity allpass-hz q",
                ),
                ("decorrelate", "input output object strength +off"),
                ("bass-mono", "input output bus object frequency phase mix"),
                (
                    "resonance",
                    "input output bus object sharpness threshold max-cut-db min-hz max-hz channel-mode +unlinked",
                ),
                (
                    "debleed",
                    "input output bus object sidechain sidechain-tap strength floor-db +return-to-front",
                ),
                (
                    "harmonic_bass",
                    "input output bus object frequency second third",
                ),
                (
                    "gain",
                    "input output bus object filter frequency q gain-db threshold ratio attack-ms release-ms amount sidechain +unlinked",
                ),
                ("chain", "input output object bus index action to"),
            ],
        ),
        (
            "aux",
            "Route creative effects to ADM objects",
            vec![
                (
                    "delay",
                    "input output aux taps delay-ms division xyz gain-db object bus send-db +pre",
                ),
                ("send", "input output aux object bus send-db +pre +off"),
                (
                    "reverb",
                    "input output aux positions ir pre-delay-ms decay-ms diffusion damping object bus send-db +pre",
                ),
                ("remove", "input output aux"),
                (
                    "automate",
                    "input output aux object bus return gain-db +off ramp-samples at section sample beat bar",
                ),
                (
                    "move",
                    "input output aux return xyz size ramp-frames-512 sample at section beat bar",
                ),
            ],
        ),
        (
            "lfe",
            "Design an independent sub channel",
            vec![
                ("sources", "input"),
                ("limit", "input output ceiling +off"),
                ("phase", "input output allpass-hz allpass-q +off"),
                (
                    "solo analyze align",
                    "input output search band start end section manifest",
                ),
                (
                    "send crossover",
                    "input output stem object send-db frequency mode highpass lowpass delay polarity trim +off +pre",
                ),
                (
                    "synth",
                    "input output stem kind frequency end-hz duration gain-db +downbeats +off sample at section beat bar",
                ),
                ("duck", "input output stem amount +off"),
                (
                    "automate",
                    "input output stem gain-db ramp-samples +off +silent start end sample at section beat bar",
                ),
            ],
        ),
        (
            "master",
            "Edit master processing",
            vec![
                (
                    "limit",
                    "input output +off mode lookahead-ms max-reduction release-ms fast-release-ms soft-clip-db clip-threshold-db clip-knee-db",
                ),
                (
                    "gain analyze",
                    "input output peak-hotspots target ceiling manifest hrtf-from room room-hrir sofa",
                ),
                (
                    "eq",
                    "input output filter frequency q gain-db channel-mode slope family phase taps",
                ),
            ],
        ),
        (
            "decompose",
            "Joint stereo STFT separation",
            vec![("", "input output stem method")],
        ),
        (
            "residual",
            "Measure or emit the complementary front pair",
            vec![("", "input output stem method")],
        ),
        (
            "separate",
            "Separate one source with a pinned model",
            vec![("", "input output model parent device +allow-cpu-fallback")],
        ),
        (
            "triage",
            "Run a selected model tree in order",
            vec![(
                "",
                "input output prepared models parent device +allow-cpu-fallback",
            )],
        ),
        (
            "stems",
            "Inspect and freeze candidate audio",
            vec![
                (
                    "restore",
                    "input output model postprocess device +allow-cpu-fallback",
                ),
                ("list", "input output stem"),
                (
                    "analyze",
                    "input output stem start end section +timeline +spatial-cues +spatial-events",
                ),
                ("freeze", "input output structure calibration select"),
                ("combine", "input output method weight"),
                ("calibrate", "input output"),
            ],
        ),
        (
            "scan",
            "Inspect source audio and collect defect evidence",
            vec![("", "input output provenance balance-reference")],
        ),
        (
            "prepare",
            "Prepare a native 44.1/48 kHz working source using confirmed evidence",
            vec![(
                "",
                "input output spec scan +resample +declip declip-method +remove-dc highpass highpass-order balance-db",
            )],
        ),
        (
            "resample",
            "Explicit soxr VHQ conversion to 44100 or 48000 Hz (default 48000)",
            vec![("", "input output rate")],
        ),
        (
            "structure",
            "Extract beats, bars and sections with MLX or import external timings",
            vec![("", "input output from-json device")],
        ),
        (
            "meter",
            "BS.1770, true peak and DR",
            vec![("", "input output start end")],
        ),
        (
            "analyze",
            "Measure signal, band energy and image",
            vec![(
                "",
                "input output start end stem object bus section manifest +timeline +spatial-cues +spatial-events",
            )],
        ),
        (
            "compare",
            "Aligned file comparison",
            vec![(
                "",
                "input output +match-lufs export-a export-b export-delta",
            )],
        ),
        (
            "doctor",
            "Check tools, storage, runtime and model inventory",
            vec![("", "")],
        ),
        (
            "models",
            "Manage pinned model assets (model key or group)",
            vec![
                ("list", "input group"),
                ("info verify test", "input group device +allow-cpu-fallback"),
                ("fetch", "input group"),
            ],
        ),
        (
            "monitor",
            "Inspect local playback resources",
            vec![("info", "hrtf-from room room-hrir sofa")],
        ),
    ] {
        let mut c = Command::new(name).about(help);
        for (sub, args) in subs {
            if sub.is_empty() {
                c = leaf(c, args)
            } else {
                c = c.subcommand_required(true);
                for n in sub.split_whitespace() {
                    c = c.subcommand(leaf(Command::new(n), args))
                }
            }
        }
        root = root.subcommand(c)
    }
    root
}
fn parse() -> Request {
    let matches = interface().try_get_matches().unwrap_or_else(|e| {
        if e.use_stderr() && env::args().any(|v| v == "--json") {
            println!(
                "{}",
                json!({"status":"incomplete","stage":"cli","code":"usage","message":e.to_string()})
            );
            std::process::exit(2);
        }
        e.exit()
    });
    let mut m = &matches;
    let mut req = Request::default();
    while let Some((k, n)) = m.subcommand() {
        if !req.cmd.is_empty() {
            req.cmd.push(' ')
        }
        req.cmd.push_str(k);
        m = n;
    }
    for i in m.ids() {
        if m.value_source(i.as_str()) != Some(clap::parser::ValueSource::CommandLine) {
            continue;
        }
        if matches!(i.as_str(), "input" | "files") {
            req.inputs = m.get_raw(i.as_str()).unwrap().map(PathBuf::from).collect();
        } else {
            req.opts.insert(
                i.to_string(),
                m.get_raw(i.as_str())
                    .unwrap()
                    .next()
                    .unwrap()
                    .to_string_lossy()
                    .to_string(),
            );
        }
    }
    req
}
fn doctor(r: &Request) -> Result<Value> {
    let work = r.work()?;
    let tools: Value = [
        "mradm",
        "mfadm",
        "mdrmeter",
        "dsee-compat",
        "mremix-scene",
        "ffmpeg",
        "curl",
        "mapac",
        "cluster_master",
        "ac4_encoder",
        "macinac4",
    ]
    .into_iter()
    .map(|k| (k.to_owned(), json!(io::tool(k).is_file())))
    .collect();
    let kib = if cfg!(unix) {
        let space = io::exec(std::process::Command::new("df").arg("-Pk").arg(&work))?;
        std::str::from_utf8(&space)?
            .lines()
            .last()
            .and_then(|s| s.split_whitespace().nth(3))
            .and_then(|s| s.parse::<u64>().ok())
    } else {
        None
    };
    let runtime = io::exec(std::process::Command::new(io::python()).arg("--version"))
        .ok()
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned());
    let render = io::exec(std::process::Command::new(io::tool("mradm")).arg("backends"))
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let mut lock = io::json(&io::scripts().join("mremix-triage/models.lock.json"))?;
    let additional = io::json(&io::scripts().join("mremix-triage/candidates.lock.json"))?;
    lock["models"]
        .as_object_mut()
        .unwrap()
        .extend(additional["models"].as_object().unwrap().clone());
    let base = env::var_os("MREMIX_MODEL_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .map(|p| match (p.strip_prefix("~"), env::home_dir()) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => p,
        });
    // Keep the native path for filesystem access. Only the JSON display needs UTF-8.
    let model_dir = base.as_ref().map(|p| p.to_string_lossy());
    let root = base.as_deref().and_then(|p| io::checked_directory(p).ok());
    let missing: Vec<_> = lock["models"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, m)| {
            m["files"].as_array().unwrap().iter().any(|f| {
                root.as_ref()
                    .and_then(|b| std::fs::metadata(b.join(f["path"].as_str().unwrap())).ok())
                    .filter(|x| x.is_file())
                    .map(|x| x.len())
                    != f["bytes"].as_u64()
            })
        })
        .map(|(name, _)| name)
        .collect();
    Ok(
        json!({"tools":tools,"python":runtime,"renderers":render,"available_kib":kib,"model_dir":model_dir,"model_count":lock["models"].as_object().unwrap().len(),"model_size_check_missing":missing}),
    )
}
fn dispatch(r: &Request, _out: &mut Outputs) -> Result<Value> {
    r.preflight()?;
    match r.cmd.as_str() {
        "doctor" => doctor(r),
        "archive" | "verify" | "clean" => archive::command(r, _out),
        s if s.starts_with("recipe ") || matches!(s, "run" | "replay") => recipe::run(r, _out),
        "qc" => {
            let v = mr_qc::qc(r)?;
            if r.has("output") && !r.dry() {
                io::save(&_out.stage(r.out()?)?, &v)?;
            }
            Ok(v)
        }
        "compile" | "master analyze" | "master gain" => {
            let (s, m) = edit::load(r)?;
            mr_qc::compile(r, _out, s, &m)
        }
        "lfe solo" | "lfe analyze" | "lfe align" | "render" | "preview" | "inspect" => {
            listen::command(r, _out)
        }
        "analyze"
            if r.input()?.is_dir()
                || (listen::document(r.input()?) && {
                    let v = io::json(r.input()?)?;
                    v["stems"].is_array() || v["branches"].is_array()
                }) =>
        {
            let mut q = r.clone();
            q.cmd = "stems analyze".into();
            stems::command(&q, _out)
        }
        "analyze" if listen::document(r.input()?) => {
            ensure!(
                !r.has("spatial-cues") && !r.has("spatial-events"),
                "use a stereo file or stems manifest for spatial analysis"
            );
            listen::command(r, _out)
        }
        "analyze"
            if ["object", "bus", "stem", "section"]
                .iter()
                .any(|k| r.has(k)) =>
        {
            anyhow::bail!("selectors require a scene or frozen manifest")
        }
        s if s.starts_with("scene ")
            || s.starts_with("aux ")
            || s.starts_with("object ")
            || s.starts_with("dsp ")
            || s.starts_with("lfe ")
            || s.starts_with("master ")
            || matches!(s, "spec validate" | "route" | "automation") =>
        {
            edit::command(r, _out)
        }
        "decompose" | "residual" => stems::split(r, _out),
        "stems restore" => restore::command(r, _out),
        s if s.starts_with("stems ") || s == "separate" || s == "triage" => stems::command(r, _out),
        "scan" | "prepare" | "resample" | "structure" | "analyze" | "meter" | "compare" => {
            source::command(r, _out)
        }
        "monitor info" => Ok(mr_render::Monitor::resolve(r, &mr_render::REQUIRED)?.identity),
        s if s.starts_with("models ") => {
            let q = json!({"cmd":s,"opts":r.opts,"inputs":r.inputs});
            if s == "models test" || r.has("device") || r.has("allow-cpu-fallback") {
                inference::worker(r, q)
            } else {
                io::worker(&r.work()?, q)
            }
        }
        _ => anyhow::bail!("unavailable command {}", r.cmd),
    }
}
fn run(r: &Request) -> Result<Value> {
    let mut outputs = Outputs::default();
    let data = match dispatch(r, &mut outputs) {
        Ok(v) => v,
        Err(e) if r.cmd == "qc" && !r.dry() && (r.has("report") || r.has("output")) => {
            let v = json!({"stage":"qc","status":"incomplete","code":"evidence_or_execution","message":format!("{e:#}")});
            if r.has("output") {
                io::save(&outputs.stage(r.out()?)?, &v)?
            }
            v
        }
        Err(e) => return Err(e),
    };
    ensure!(data.is_object() || data.is_array(), "expected JSON result");
    if !r.dry() {
        if r.has("report") {
            io::save(&outputs.stage(r.path("report")?)?, &data)?
        }
        outputs.commit()?;
    }
    Ok(data)
}
// Check every compile destination, including the implicit build report, before
// rendering. A rejected profile path must not be written on the error path.
fn check_destinations(r: &Request) -> Result<()> {
    let profile = io::profile::output_path();
    if r.cmd != "compile" && profile.is_none() {
        return Ok(());
    }
    let mut paths = std::collections::BTreeSet::new();
    let mut check = |path: &std::path::Path| -> Result<()> {
        io::fresh(path)?;
        let canonical = io::parent(path)
            .canonicalize()?
            .join(path.file_name().unwrap());
        ensure!(
            paths.insert(canonical),
            "conflicting output {}",
            path.display()
        );
        Ok(())
    };
    for key in ["output", "report", "probe-report"] {
        if r.has(key) {
            check(r.path(key)?)?;
        }
    }
    if r.cmd == "compile" && !r.has("report") && r.has("output") {
        check(&mr_qc::build_path(r.out()?))?;
    }
    if let Some(path) = profile {
        check(path)?;
    }
    Ok(())
}
fn main() {
    let r = parse();
    let _ = ctrlc::set_handler(|| io::INTERRUPT.store(true, Ordering::Relaxed));
    let destinations = check_destinations(&r);
    let profile_ok = destinations.is_ok();
    let (code, data) = {
        let _prof = io::profile::span(format!("cmd:{}", r.cmd));
        let limit = r.get("jobs").map(|s| s.parse().expect("validated by clap"));
        match destinations.and_then(|()| io::parallel::with_limit(limit, || run(&r))) {
            Ok(v) => {
                let code = match v.get("status").and_then(Value::as_str) {
                    Some("failed" | "candidate_failed") => 1,
                    Some("incomplete") => 2,
                    _ => 0,
                };
                (code, v)
            }
            Err(e) => (
                2,
                json!({"code":"execution_error","status":"incomplete","stage":r.cmd,"message":format!("{e:#}")}),
            ),
        }
    };
    if profile_ok {
        io::profile::finish(&r.cmd);
    }
    if !r.has("json") && code != 0 {
        eprintln!(
            "{}: {}",
            r.cmd,
            data.get("message").unwrap_or(&data["status"])
        );
    }
    if r.has("json") {
        println!("{data}")
    } else {
        println!("{data:#}")
    }
    std::process::exit(code)
}
#[test]
fn check_interface() {
    interface().debug_assert()
}
