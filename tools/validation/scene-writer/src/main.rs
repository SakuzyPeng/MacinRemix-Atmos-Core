//! Offline 48 kHz validation writer. Each f32le frame contains the object samples
//! in plan order and, if requested, one final mono LFE sample at pre-master level.
use macin_atmos::{
    LossPolicy, MasterSpec, MasterWriter, ObjectPatch, ObjectSpec, ObjectUpdate, PcmBlock, Profile,
    TrackId, adm::AdmReader,
};
use serde::Deserialize;
use std::{collections::HashSet, env, fs, io::Read, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Plan {
    name: String,
    frames: u64,
    sample_rate: u32,
    gain_db: f64,
    dither_seed: u64,
    #[serde(default)]
    lfe_input: bool,
    objects: Vec<Voice>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Voice {
    name: String,
    xyz: [f64; 3],
    #[serde(default)]
    moves: Vec<Move>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Move {
    sample: u64,
    ramp_samples: u64,
    xyz: [f64; 3],
}

fn valid(p: [f64; 3]) -> bool {
    p.iter().all(|v| (-1.0..=1.0).contains(v)) && p[2] >= 0. && p.iter().any(|v| v.abs() >= 0.6)
}

// Intersect the open interior of the exclusion cube with the unit time segment.
fn crosses_center(from: [f64; 3], to: [f64; 3]) -> bool {
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for (a, b) in from.into_iter().zip(to) {
        if a == b {
            if a.abs() >= 0.6 {
                return false;
            }
        } else {
            let u = (-0.6 - a) / (b - a);
            let v = (0.6 - a) / (b - a);
            lo = lo.max(u.min(v));
            hi = hi.min(u.max(v));
        }
    }
    lo < hi
}

impl Plan {
    fn compile(&self) -> Result<(MasterSpec, Vec<ObjectUpdate>)> {
        if self.sample_rate != 48000
            || self.frames == 0
            || !(1..=118).contains(&self.objects.len())
            || self.name.trim().is_empty()
            || !self.gain_db.is_finite()
            || !self.gain().is_finite()
            || self.gain() <= 0.
        {
            return Err("invalid program shape or gain".into());
        }
        let mut seen = HashSet::new();
        let mut spec = MasterSpec {
            name: self.name.clone(),
            profile: Profile::Standard,
            loss_policy: LossPolicy::Reject,
            ..MasterSpec::default()
        };
        let mut updates = Vec::new();
        for (i, voice) in self.objects.iter().enumerate() {
            if voice.name.trim().is_empty() || !seen.insert(&voice.name) || !valid(voice.xyz) {
                return Err(format!("invalid object at index {i}").into());
            }
            let track = TrackId(101 + i as u64);
            let mut object = ObjectSpec::new(track, voice.name.clone());
            object.initial.position = voice.xyz;
            spec.objects.push(object);
            let mut prev = voice.xyz;
            let mut until = 1;
            for mov in &voice.moves {
                let end = mov
                    .sample
                    .checked_add(mov.ramp_samples)
                    .ok_or("ramp overflow")?;
                if mov.sample < until
                    || mov.ramp_samples == 0
                    || end > self.frames
                    || !mov.sample.is_multiple_of(512)
                    || !mov.ramp_samples.is_multiple_of(512)
                    || !valid(mov.xyz)
                    || crosses_center(prev, mov.xyz)
                {
                    return Err(format!("invalid ramp for {} at {}", voice.name, mov.sample).into());
                }
                updates.push(ObjectUpdate {
                    track,
                    sample: mov.sample,
                    ramp_samples: Some(mov.ramp_samples),
                    patch: ObjectPatch {
                        position: Some(mov.xyz),
                        ..Default::default()
                    },
                });
                prev = mov.xyz;
                until = end;
            }
        }
        updates.sort_by_key(|u| (u.sample, u.track.0));
        Ok((spec, updates))
    }
    fn gain(&self) -> f64 {
        10_f64.powf(self.gain_db / 20.)
    }
}

fn unit(mut z: u64) -> f64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((z ^ (z >> 31)) >> 11) as f64 / ((1_u64 << 53) as f64)
}

fn quantize(v: f32, gain: f64, seed: u64) -> Result<[u8; 3]> {
    if v == 0. {
        return Ok([0; 3]);
    }
    let q = (f64::from(v) * gain * 8388608. + unit(seed) - unit(seed.wrapping_add(1)))
        .round_ties_even();
    if !(-8388608.0..=8388607.0).contains(&q) {
        return Err("non-finite or out-of-range sample".into());
    }
    let [x, y, z, _] = (q as i32).to_le_bytes();
    Ok([x, y, z])
}

fn write(plan: &Plan, output: &Path, mut raw: impl Read) -> Result<()> {
    let (spec, updates) = plan.compile()?;
    let count = spec.objects.len();
    let gain = plan.gain();
    if output.try_exists()? {
        return Err("destination exists".into());
    }
    let dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staging = tempfile::tempdir_in(dir)?;
    let path = staging.path().join("scene.wav");
    let mut writer = MasterWriter::create(&path, spec)?;
    writer.schedule_updates(&updates)?;
    let mut pcm = vec![0u8; 8192 * (10 + count) * 3];
    let frame_bytes = 4 * (count + usize::from(plan.lfe_input));
    let mut input = vec![0u8; 8192 * frame_bytes];
    let mut start = 0;
    while start < plan.frames {
        let frames = (plan.frames - start).min(8192) as usize;
        let block = &mut input[..frames * frame_bytes];
        raw.read_exact(block)?;
        for (row, samples) in block.chunks_exact(frame_bytes).enumerate() {
            let base = row * (10 + count) * 3;
            let frame_key = (start + row as u64)
                .wrapping_mul(256)
                .wrapping_add(plan.dither_seed);
            for (col, bytes) in samples.as_chunks::<4>().0.iter().enumerate() {
                let val = f32::from_le_bytes(*bytes);
                // The bed order is L R C LFE ... . Reserve slot 127 for LFE
                // so adding it does not change any object dither sequence.
                let (track, slot) = if col == count {
                    (3, 127)
                } else {
                    (10 + col, col)
                };
                let key = frame_key.wrapping_add(2 * slot as u64);
                let pos = base + track * 3;
                pcm[pos..pos + 3].copy_from_slice(&quantize(val, gain, key)?);
            }
        }
        writer.write_block(PcmBlock::S24Le(&pcm[..frames * (10 + count) * 3]), &[])?;
        start += frames as u64;
    }
    if raw.read(&mut input[..1])? != 0 {
        return Err("surplus PCM".into());
    }
    let report = writer.finish()?;
    let read = AdmReader::open(&path, LossPolicy::Reject)?;
    if report.frames != plan.frames
        || report.channels as usize != count + 10
        || !report.diagnostics.is_empty()
        || !read.diagnostics().is_empty()
        || read.spec().objects.len() != count
        || read.spec().profile != Profile::Standard
        || read.spec().sample_rate != plan.sample_rate
    {
        return Err("ADM shape or mapping mismatch".into());
    }
    let mut pending = std::collections::HashMap::new();
    for (actual, voice) in read.spec().objects.iter().zip(&plan.objects) {
        if actual.name != voice.name || actual.initial.position != voice.xyz {
            return Err(format!("initial state mismatch for {}", voice.name).into());
        }
        let mut prior = voice.xyz;
        for mov in &voice.moves {
            if mov.xyz != prior {
                pending.insert((actual.id, mov.sample), mov);
            }
            prior = mov.xyz;
        }
    }
    let mut events = 0;
    for update in read.updates()? {
        let event = update?;
        let mov = pending
            .remove(&(event.track, event.sample))
            .ok_or("unexpected automation point")?;
        if event.ramp_samples != Some(mov.ramp_samples) || event.patch.position != Some(mov.xyz) {
            return Err("ramp or target position changed on readback".into());
        }
        events += 1;
    }
    if !pending.is_empty() {
        return Err("missing object automation".into());
    }
    drop(read);
    renamore::rename_exclusive(&path, output)?;
    println!(
        "{}",
        serde_json::json!({"frames":report.frames,"objects":count,"lfe_input":plan.lfe_input,"planned_moves":updates.len(),"read_updates":events,"mapping_losses":0})
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: mremix-scene plan.json output.adm.wav < scene.f32le".into());
    }
    let plan: Plan = serde_json::from_slice(&fs::read(&args[0])?)?;
    write(&plan, Path::new(&args[1]), std::io::stdin().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Plan {
        Plan {
            name: "Test".to_string(),
            frames: 8193,
            sample_rate: 48000,
            gain_db: -2.0,
            dither_seed: 42,
            lfe_input: false,
            objects: vec![Voice {
                name: "Keys".to_string(),
                xyz: [-1., 1., 0.],
                moves: vec![Move {
                    sample: 512,
                    ramp_samples: 1536,
                    xyz: [-1., 0.8, 0.45],
                }],
            }],
        }
    }
    #[test]
    fn shell_interior_and_tangent() {
        assert!(crosses_center([1., 0., 0.], [-1., 0., 0.]));
        assert!(!crosses_center([1., 0.6, 0.], [-1., 0.6, 0.]));
        assert!(!crosses_center([1., 0., 0.7], [-1., 0., 0.7]));
        assert!(!valid([0., 0., 0.]));
        assert!(!valid([1., 0., -0.5]));
    }
    #[test]
    fn reject_bad_moves() {
        let mut p = fixture();
        p.objects[0].moves[0].xyz = [1., -1., 0.];
        assert!(p.compile().is_err());
        p.objects[0].moves[0].xyz = [-1., 0., 0.3];
        p.objects[0].moves[0].sample = 511;
        assert!(p.compile().is_err());
        p.objects[0].moves[0].sample = 7680;
        assert!(p.compile().is_err());
        p.objects[0].moves[0].sample = 512;
        p.objects[0].moves.push(Move {
            sample: 1024,
            ramp_samples: 512,
            xyz: [-1., 0., 0.6],
        });
        assert!(p.compile().is_err());
    }
    #[test]
    fn numeric_errors_and_silence() {
        for seed in [0, 33, 112358, u64::MAX] {
            assert_eq!(quantize(0., 0.7, seed).unwrap(), [0; 3]);
            assert!(quantize(f32::NAN, 1., seed).is_err());
            assert!(quantize(1.2, 1., seed).is_err());
        }
    }
    #[test]
    fn round_trip_partial_block_and_determinism() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (a, b) = (dir.path().join("a.wav"), dir.path().join("b.wav"));
        let plan = fixture();
        let pcm = 0.125f32.to_le_bytes().repeat(plan.frames as usize);
        write(&plan, &a, &pcm[..])?;
        write(&plan, &b, &pcm[..])?;
        assert_eq!(fs::read(&a)?, fs::read(b)?);
        assert!(write(&plan, &a, &pcm[..]).is_err());
        Ok(())
    }
    #[test]
    fn lfe_changes_only_fourth_track() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut plan = fixture();
        let off = dir.path().join("off.wav");
        let on = dir.path().join("on.wav");
        let frames = plan.frames as usize;
        let dry = 0.125f32.to_le_bytes().repeat(frames);
        write(&plan, &off, &dry[..])?;
        plan.lfe_input = true;
        let mut pcm = Vec::new();
        for i in 0..frames {
            pcm.extend(0.125_f32.to_le_bytes());
            pcm.extend(
                if i == 0 || i == frames - 1 {
                    0.25_f32
                } else {
                    0.0_f32
                }
                .to_le_bytes(),
            );
        }
        write(&plan, &on, &pcm[..])?;
        let mut original = fs::read(off)?;
        let result = fs::read(on)?;
        let offset = original
            .windows(8)
            .position(|x| x == b"data\xff\xff\xff\xff")
            .unwrap()
            + 8;
        for i in [0, frames - 1] {
            let pos = offset + i * 33 + 9;
            let key = plan.dither_seed + i as u64 * 256 + 254;
            original[pos..pos + 3].copy_from_slice(&quantize(0.25, plan.gain(), key)?);
        }
        assert_eq!(original, result);
        assert!(write(&plan, &dir.path().join("short.wav"), &dry[..]).is_err());
        Ok(())
    }

    #[test]
    fn no_publish_on_invalid_length() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let plan = fixture();
        for delta in [-1, 1] {
            let pcm = vec![0u8; (plan.frames as i64 * 4 + delta) as usize];
            assert!(write(&plan, &dir.path().join("bad.wav"), &pcm[..]).is_err());
            assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        }
        Ok(())
    }
}
