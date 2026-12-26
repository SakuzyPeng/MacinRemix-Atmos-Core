//! Per-renderer QC. All scratch files and mutable diagnostics belong to
//! one path. Only Triple Balance retains output audio for the codec checks.
use super::*;

pub(super) struct Inputs<'a> {
    pub r: &'a Request,
    pub s: &'a Scene,
    pub mon: &'a Monitor,
    pub dir: &'a Path,
    pub p: &'a Path,
    pub muted: &'a Path,
    pub baseline: &'a Path,
    pub source: &'a Path,
    pub structure: &'a Value,
    pub pre: f64,
    pub trace: bool,
}

pub(super) struct Report {
    pub metrics: Value,
    pub peaks: Option<Vec<an::peaks::Peak>>,
    pub warnings: Vec<Value>,
    pub delta: Value,
    pub reference: Value,
    pub folds: Value,
    pub imaging: Option<Value>,
    pub room_lr: Option<Value>,
    pub reference_714: Option<Audio>,
}

impl Inputs<'_> {
    pub fn measure(&self, k: &str) -> Result<Report> {
        let Self {
            r,
            s,
            mon,
            dir,
            p,
            muted,
            baseline,
            source,
            structure,
            pre,
            ..
        } = *self;
        let mut warnings = vec![];
        let mut folds = Value::Null;
        let mut imaging = None;
        let mut room_lr = None;
        let _prof_path = io::profile::span(format!("qc:path:{k}"));
        let folder = io::tempdir_in(dir)?;
        let render = |src: &Path, name: &str| -> Result<Audio> {
            let _prof = io::profile::span(format!("qc:render:{k}:{name}"));
            let target = folder.path().join(name);
            mon.render(src, &target, k)?;
            let a = Audio::read(&target)?;
            fs::remove_file(target)?;
            Ok(a)
        };
        let y = render(p, "output.wav")?;
        let peaks = path_trace(self.trace, k, &y)?;
        let mut metrics = {
            let _prof = io::profile::span(format!("meter:{k}"));
            measure(&y, k)?
        };
        {
            let _prof = io::profile::span(format!("dynamics:{k}"));
            an::dynamics::add_to_meter(&y, &mut metrics, dir)?;
        }
        if s.low_end.mode != "off" {
            warnings.extend(lfe_dr_warning(k, &metrics));
        }
        if k == "triple-balance" {
            if r.has("timeline") {
                let _prof = io::profile::span("qc:timeline");
                let mut timeline = an::timeline::analyze(&y, 0, Some(structure), dir)?;
                timeline["stage"] = "master".into();
                timeline["renderer"] = k.into();
                timeline["tail_padding_samples"] =
                    (s.delivery_frames() - s.delivery_frame(s.frames)).into();
                timeline["renderer_tail_samples"] =
                    y.frames().saturating_sub(s.delivery_frames()).into();
                metrics["timeline"] = timeline;
            }
            {
                let _prof = io::profile::span("qc:fold_reports");
                folds = fold_reports(&y, &metrics, s.mastering.ceiling, &mut warnings, dir)?;
            }
            {
                let _prof = io::profile::span("qc:center_and_imaging");
                let center_dom = an::imaging::center_dominance(&y, Some(structure))?;
                warnings.extend(an::imaging::center_dominance_warnings(&center_dom, k));
                metrics["center_dominance"] = center_dom;
                let src_audio = Audio::read(source)?;
                ensure!(
                    src_audio.rate == y.rate && src_audio.channels() == 2,
                    "reference clock or channel mismatch"
                );
                {
                    let downmix_20 = an::downmix::apply(&y, "2.0")?;
                    let img = an::imaging::compare_stereo_imaging(
                        &src_audio,
                        &downmix_20,
                        Some(structure),
                    )?;
                    warnings.extend(an::imaging::stereo_collapse_warnings(
                        &img,
                        "triple-balance:2.0",
                    ));
                    imaging = Some(img);
                }
            }
        }
        if !k.ends_with("binaural") {
            let _prof = io::profile::span(format!("soundfield:{k}"));
            metrics["soundfield"] = an::downmix::soundfield(&y)?;
        }
        if k.ends_with("binaural") {
            let _prof = io::profile::span(format!("bands:{k}"));
            let b = an::bands::stereo(&y)?;
            metrics["band_correlation"] = b.correlation();
            warnings.extend(b.warnings(k));
        }
        if !k.ends_with("binaural")
            && metrics["integrated_lufs"]
                .as_f64()
                .is_some_and(|v| !(-20.0..=-18.0).contains(&v))
        {
            warnings.push(json!({"code":"speaker_loudness","renderer":k,"actual_lufs":metrics["integrated_lufs"],"range":[-20,-18]}))
        }
        let muted_audio = render(muted, "muted.wav")?;
        let diff = {
            let _prof = io::profile::span(format!("qc:lfe_difference:{k}"));
            difference(&y, &muted_audio)?
        };
        if diff["dual_ear_phase"].as_array().is_some_and(|ears| {
            ears.iter().any(|e| {
                e["bins"]
                    .as_array()
                    .is_some_and(|bins| bins.iter().any(|v| v["check_phase"] == true))
            })
        }) {
            warnings.push(json!({"code":"check_lfe_phase","renderer":k,"minimum_coherence":0.8,"threshold_deg":45}))
        }
        drop(muted_audio);
        let reference = render(baseline, "baseline.wav")?;
        let ref_meter = {
            let _prof = io::profile::span(format!("meter:baseline:{k}"));
            measure(&reference, k)?
        };
        let delta_lufs = metrics["integrated_lufs"]
            .as_f64()
            .zip(ref_meter["integrated_lufs"].as_f64())
            .map(|(a, b)| a - b + pre);
        let (spec_y, spec_ref) = {
            let _prof = io::profile::span(format!("spectrum:{k}"));
            (an::spectrum(&y, 16384), an::spectrum(&reference, 16384))
        };
        drop(reference);
        let delta = json!({"lfe":diff,"lufs_vs_baseline":delta_lufs,"spectrum":spec_y,"baseline_spectrum":spec_ref});

        if k == "room-binaural" {
            let _prof = io::profile::span("qc:room_lr");
            let raw = folder.path().join("room_lr.wav");
            io::exec(
                mon.command(source, &raw, k)?
                    .args(["--input-channels", "L,R"]),
            )?;
            room_lr = Some(measure(&Audio::read(&raw)?, k)?);
        }

        let reference_714 = (k == "triple-balance" && r.has("verify-codecs")).then_some(y);
        Ok(Report {
            metrics,
            peaks,
            warnings,
            delta,
            reference: ref_meter,
            folds,
            imaging,
            room_lr,
            reference_714,
        })
    }
}
