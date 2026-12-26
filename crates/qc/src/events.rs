use super::*;
use an::peaks::{Peak, hotspots, trace};
use std::collections::BTreeMap;

// Only keep original blocks where the optional pre-limiter stage
// changed samples. A full second multi-object mix is usually unnecessary.
const CHUNK: usize = 512;

#[derive(Default)]
struct PreMaster(BTreeMap<(usize, usize), Box<[f32]>>);
impl PreMaster {
    fn save(&mut self, channel: usize, dry: &[f32], wet: &[f32]) {
        for (j, (x, y)) in dry.chunks(CHUNK).zip(wet.chunks(CHUNK)).enumerate() {
            if x != y {
                self.0.insert((channel, j), x.into());
            }
        }
    }
    fn levels(&self, channel: usize, x: &[f32], t: usize) -> (f64, f64) {
        let start = t.saturating_sub(240);
        let end = (t + 241).min(x.len());
        let mut peak = 0f64;
        let mut power = 0.;
        for j in start / CHUNK..=(end - 1) / CHUNK {
            let base = j * CHUNK;
            let original = self.0.get(&(channel, j)).map_or(&x[base..], |v| v.as_ref());
            for v in &original[start.saturating_sub(base)..end.saturating_sub(base).min(CHUNK)] {
                let v = f64::from(*v);
                peak = peak.max(v.abs());
                power += v * v;
            }
        }
        ((power / (end - start) as f64).sqrt(), peak)
    }
}

pub(crate) struct Events {
    dry: PreMaster,
    pub calibration: timing::Calibration,
    pub paths: BTreeMap<String, Vec<Peak>>,
    limit: usize,
}

impl Events {
    pub fn new(r: &Request, s: &Scene, mon: &Monitor, work: &Path) -> Result<Option<Self>> {
        if !s.mastering.render_aware() && !r.has("peak-hotspots") {
            return Ok(None);
        }
        let limit = r.val("peak-hotspots", 10usize)?;
        Ok(Some(Self {
            dry: PreMaster::default(),
            calibration: timing::calibrate(s, mon, work)?,
            paths: BTreeMap::new(),
            limit,
        }))
    }
    pub fn retain_input(&mut self, channel: usize, dry: &[f32], wet: &[f32]) {
        self.dry.save(channel, dry, wet);
    }
    pub fn collect(&mut self, path: &str, a: &Audio) -> Result<()> {
        self.paths.insert(path.to_owned(), trace(a)?);
        Ok(())
    }

    pub fn report(&self, s: &Scene, m: &Manifest, mix: &Mix, offset: f64) -> Value {
        let mut summary = json!({});
        let tracks = s.delivery_tracks();
        let structure = mr_engine::delivery::structure(m);
        let source_frames = s.delivery_frame(s.frames);
        for (path, peaks) in &self.paths {
            let mut list = vec![];
            for p in hotspots(peaks, s.mastering.ceiling - offset, self.limit) {
                let level = p.dbtp().unwrap() + offset;
                let source =
                    self.calibration
                        .window(path, p.channel, p.sample, s.delivery_frames());
                let mut event = json!({"sample":p.sample,"phase_4x":p.phase,"seconds":(p.sample as f64 + f64::from(p.phase)*0.25)/f64::from(io::RATE),
                    "channel":p.channel,"true_peak_dbtp":level,"excess_db":level-s.mastering.ceiling,"source":source});
                if let Some(w) = source {
                    let t = w.sample;
                    if t >= source_frames {
                        event["creative_tail"] = true.into();
                    }
                    event["section"] = structure["sections"]
                        .as_array()
                        .and_then(|v| {
                            v.iter().find(|sec| {
                                sec["start"].as_u64().is_some_and(|a| a <= t as u64)
                                    && sec["end"].as_u64().is_some_and(|b| (t as u64) < b)
                            })
                        })
                        .map(|v| v["id"].clone())
                        .unwrap_or_default();
                    for (key, grid) in [("beat", "beats"), ("bar", "downbeats")] {
                        if let Some(points) = structure[grid].as_array() {
                            let index = points
                                .partition_point(|v| v.as_u64().is_some_and(|x| x <= t as u64));
                            if index > 0 && t < source_frames {
                                event[key] = index.into();
                            }
                        }
                    }
                    let names = tracks.iter().map(|v| v.name.as_str()).chain(["LFE"]);
                    let lanes = mix.objects.data.iter().chain([&mix.lfe]);
                    let mut candidates:Vec<_>=names.zip(lanes).enumerate().map(|(index,(name,x))|{
                        let (rms,peak)=self.dry.levels(index,x,t);
                        let metrics=json!({"object":name,"peak_dbfs":an::db(peak),"rms_dbfs":an::db(rms)});
                        (rms,metrics)
                    }).collect();
                    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
                    event["object_contributions"] =
                        Value::Array(candidates.into_iter().map(|v| v.1).collect());
                } else {
                    event["mapping"] = "unresolved".into();
                }
                list.push(event)
            }
            summary[path] = Value::Array(list);
        }
        json!({"calibration":self.calibration,"threshold_dbtp":s.mastering.ceiling,"paths":summary,"level_offset_db":offset,
        "attribution":"pre-master RMS ranking within +/-5 ms, not rendered shares"})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attribution_keeps_original_peak_and_rms_across_clip_boundaries() -> Result<()> {
        let mut wet = vec![0f32; 1561];
        wet[0] = 1.;
        wet[511] = 1.;
        wet[1560] = 1.;
        let dry = mr_dsp::clip::soft_clip(&mut wet, -6., 0., 3.)?;
        assert_ne!(dry, wet);
        let mut input = PreMaster::default();
        input.save(0, &dry, &wet);
        assert!(!input.0.contains_key(&(0, 2)));
        for t in [0, 511, 512, 770, 1340, 1560] {
            let (rms, peak) = input.levels(0, &wet, t);
            let expected = &dry[t.saturating_sub(240)..(t + 241).min(dry.len())];
            assert_eq!(rms, an::power(expected).sqrt());
            assert_eq!(
                peak,
                expected
                    .iter()
                    .map(|x| f64::from(x.abs()))
                    .fold(0., f64::max)
            );
        }
        Ok(())
    }
}
