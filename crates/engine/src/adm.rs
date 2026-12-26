use crate::mix::Mix;
use anyhow::{Context, Result, ensure};
use macin_atmos::{
    Extent, LossPolicy, MasterSpec, MasterWriter, ObjectPatch, ObjectSpec, ObjectUpdate, PcmBlock,
    Profile, TrackId, adm::AdmReader,
};
use mr_io::{self as io, bwf};
use mr_spec::scene::Scene;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs::File, path::Path};

fn unit(mut z: u64) -> f64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((z ^ (z >> 31)) >> 11) as f64 / 9007199254740992.
}
fn code(x: f32, g: f64, key: u64) -> Result<[u8; 3]> {
    if x == 0. {
        return Ok([0; 3]);
    }
    let q = (x as f64 * g * 8388608. + unit(key) - unit(key.wrapping_add(1))).round_ties_even();
    ensure!((-8388608.0..=8388607.).contains(&q), "S24 overflow");
    let [a, b, c, _] = (q as i32).to_le_bytes();
    Ok([a, b, c])
}
pub fn write(s: &Scene, mix: &Mix, p: &Path, db: f64, env: Option<&[f32]>) -> Result<Value> {
    let _prof = io::profile::span("adm:write");
    let tracks = s.delivery_tracks();
    let n = tracks.len();
    ensure!(
        mix.objects.rate == io::RATE
            && n == mix.objects.channels()
            && s.delivery_frames() == mix.objects.frames()
            && mix.lfe.len() == s.delivery_frames()
            && env.is_none_or(|v| v.len() == s.delivery_frames()),
        "inconsistent track lengths"
    );
    let mut spec = MasterSpec {
        name: s.name.clone(),
        profile: Profile::Standard,
        sample_rate: io::RATE,
        loss_policy: LossPolicy::Reject,
        ..Default::default()
    };
    let mut updates = vec![];
    for (i, t) in tracks.iter().enumerate() {
        let track = TrackId(101 + i as u64);
        let mut obj = ObjectSpec::new(track, t.name.clone());
        obj.initial.position = t.position;
        if t.size != 0. {
            obj.initial.extent = Some(Extent::Uniform(t.size))
        }
        spec.objects.push(obj);
        let mut prev = (t.position, t.size);
        for v in &t.events {
            if prev != (v.position, v.size) {
                updates.push(ObjectUpdate {
                    track,
                    sample: v.sample as u64,
                    ramp_samples: Some(v.ramp as u64),
                    patch: ObjectPatch {
                        position: (v.position != prev.0).then_some(v.position),
                        extent: (v.size != prev.1).then_some(Some(Extent::Uniform(v.size))),
                        ..Default::default()
                    },
                });
                prev = (v.position, v.size);
            }
        }
    }
    updates.sort_by_key(|x| (x.sample, x.track.0));
    let mut writer = MasterWriter::create(p, spec)?;
    writer.schedule_updates(&updates)?;
    let stride = (10 + n) * 3;
    let mut bytes = vec![0; 4096 * stride];
    let gain = 10f64.powf(db / 20.);
    ensure!(gain.is_finite() && gain > 0., "bad gain");
    for i in (0..s.delivery_frames()).step_by(4096) {
        io::check()?;
        let size = (s.delivery_frames() - i).min(4096) * stride;
        for (j, row) in bytes[..size].chunks_exact_mut(stride).enumerate() {
            let t = i + j;
            let key = (t as u64).wrapping_mul(256).wrapping_add(s.mastering.seed);
            let g = env.map_or(1., |e| e[t] as f64) * gain;
            row[9..12].copy_from_slice(&code(mix.lfe[t], g, key.wrapping_add(254))?);
            for (k, x) in mix.objects.data.iter().enumerate() {
                let start = 30 + 3 * k;
                row[start..start + 3].copy_from_slice(&code(
                    x[t],
                    g,
                    key.wrapping_add(2 * k as u64),
                )?)
            }
        }
        writer.write_block(PcmBlock::S24Le(&bytes[..size]), &[])?;
    }
    let report = writer.finish()?;
    ensure!(
        report.diagnostics.is_empty() && report.frames == s.delivery_frames() as u64,
        "ADM write mismatch"
    );
    inspect(p, Some(s))
}
pub fn data(p: &Path) -> Result<bwf::Chunk> {
    let r = bwf::Reader::new(File::open(p)?)?;
    r.chunks()
        .iter()
        .find(|x| x.id == *b"data")
        .cloned()
        .context("missing PCM")
}
pub fn inspect(p: &Path, s: Option<&Scene>) -> Result<Value> {
    let _prof = io::profile::span("adm:inspect");
    let mut r = bwf::Reader::new(File::open(p)?)?;
    let info = r.info();
    let f = info.format;
    ensure!(
        info.container == bwf::Container::Bw64
            && f.sample_rate == io::RATE
            && f.sample_format == bwf::SampleFormat::Pcm24
            && info.valid_bits == 24,
        "expected Standard BW64 48 kHz 24-bit"
    );
    ensure!(
        r.chna()?.is_some()
            && r.chunks().iter().any(|c| c.id == *b"axml")
            && !r
                .chunks()
                .iter()
                .any(|c| c.id.eq_ignore_ascii_case(b"dbmd")),
        "missing ADM metadata or private DBMD"
    );
    let a = AdmReader::open(p, LossPolicy::Reject)?;
    let spec = a.spec();
    ensure!(
        spec.profile == Profile::Standard
            && a.diagnostics().is_empty()
            && spec.objects.len() + 10 == f.channels as usize,
        "unsupported ADM mapping"
    );
    let mut expected = BTreeMap::new();
    if let Some(s) = s {
        let tracks = s.delivery_tracks();
        ensure!(
            tracks.len() == spec.objects.len() && info.frames == s.delivery_frames() as u64,
            "frame/track mismatch"
        );
        for (obj, t) in spec.objects.iter().zip(&tracks) {
            ensure!(
                obj.name == t.name
                    && obj.initial.position == t.position
                    && obj.initial.extent.map_or([0.; 3], |e| e.xyz()) == [t.size; 3],
                "initial state changed for {}",
                t.name
            );
            let mut prev = (t.position, t.size);
            for e in &t.events {
                if (e.position, e.size) != prev {
                    expected.insert((obj.id.0, e.sample as u64), (e.clone(), prev));
                    prev = (e.position, e.size);
                }
            }
        }
    }
    let mut count = 0;
    for e in a.updates()? {
        let e = e?;
        if s.is_some() {
            let (target, (xyz, size)) = expected
                .remove(&(e.track.0, e.sample))
                .context("unexpected automation")?;
            ensure!(
                e.ramp_samples == Some(target.ramp as u64)
                    && e.patch.position.unwrap_or(xyz) == target.position
                    && e.patch
                        .extent
                        .map_or([size; 3], |v| v.map_or([0.; 3], |x| x.xyz()))
                        == [target.size; 3],
                "altered ramp at {}",
                e.sample
            );
        }
        count += 1
    }
    ensure!(expected.is_empty(), "missing ADM events");
    let data = *r
        .chunks()
        .iter()
        .find(|c| c.id == *b"data")
        .context("missing PCM")?;
    let (adm_sha256, pcm_sha256) = io::wave_hashes(r.into_inner(), &data)?;
    let names: Vec<_> = spec.objects.iter().map(|o| &o.name).collect();
    Ok(
        json!({"sample_rate":f.sample_rate,"frames":info.frames,"channels":f.channels,"objects":names,"updates":count,"pcm_sha256":pcm_sha256,"adm_sha256":adm_sha256,"mapping_losses":0}),
    )
}
#[test]
fn code_edges() {
    assert!(code(1.2, 1., 4).is_err());
    assert_eq!(code(0., 1., 7).unwrap(), [0; 3]);
    assert_eq!(code(0.1, 1., 7).unwrap(), code(0.1, 1., 7).unwrap())
}

/// Triple Balance accepts DirectSpeakers only in a complete 7.1.2 bed.
/// Place L/R at unity in slots 1/2, leaving all other slots silent.
pub fn stereo_monitor(p: &Path, mut a: io::Audio) -> Result<f64> {
    a.stereo()?;
    ensure!(a.rate == io::RATE, "invalid monitor rate");
    let peak = a
        .data
        .iter()
        .flatten()
        .map(|x| x.abs())
        .fold(0f32, f32::max);
    let scale = if peak >= 1. { 0.999999 / peak } else { 1. };
    if scale != 1. {
        for x in a.data.iter_mut().flatten() {
            *x *= scale;
        }
    }
    let mut writer = MasterWriter::create(p, MasterSpec::default())?;
    let zero = [0f32; 4096];
    for i in (0..a.frames()).step_by(zero.len()) {
        io::check()?;
        let n = (a.frames() - i).min(zero.len());
        let mut channels = [&zero[..n]; 10];
        channels[0] = &a.data[0][i..i + n];
        channels[1] = &a.data[1][i..i + n];
        writer.write_block(PcmBlock::F32Planar(&channels), &[])?;
    }
    ensure!(
        writer.finish()?.frames == a.frames() as u64,
        "monitor bed length mismatch"
    );
    Ok(20. * f64::from(scale).log10())
}
