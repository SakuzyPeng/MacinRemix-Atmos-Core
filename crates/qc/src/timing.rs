//! Calibration belongs to the active renderer/room identity, never the recipe.
use super::*;
use mr_spec::scene::Object;
use std::collections::BTreeMap;

const PULSE: usize = 2048;
const GAP: usize = 16384;
#[derive(Serialize, Debug)]
pub struct Calibration {
    pub resources_sha256: String,
    pub delays: BTreeMap<String, Vec<Option<usize>>>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct SourceWindow {
    pub sample: usize,
    pub start: usize,
    pub end: usize, // exclusive
}

fn delay(x: &[f32]) -> Option<usize> {
    let find = |start: usize| {
        let part = x.get(start..start + GAP / 2)?;
        let (i, v) = part
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))?;
        (v.abs() > 1e-6).then_some(i)
    };
    let a = find(PULSE)?;
    let b = find(PULSE + GAP)?;
    (a.abs_diff(b) <= 2).then_some(a)
}

impl Calibration {
    pub fn window(&self, path: &str, channel: usize, t: usize, n: usize) -> Option<SourceWindow> {
        let d = if path == "adm" {
            0
        } else {
            (*self.delays.get(path)?.get(channel)?)?
        };
        let sample = t.checked_sub(d)?;
        if sample >= n {
            return None;
        }
        let (before, after) = if path.ends_with("-binaural") {
            (96, 48)
        } else {
            (0, 0)
        };
        Some(SourceWindow {
            sample,
            start: sample.saturating_sub(before),
            end: (sample + after + 1).min(n),
        })
    }
}

/// Use the same ADM writer and disabled backend peak protection as delivery.
/// Two impulses reveal unstable offsets and silent renderer channels.
pub fn calibrate(s: &Scene, mon: &Monitor, work: &Path) -> Result<Calibration> {
    let _prof = io::profile::span("timing:calibrate");
    let tmp = io::tempdir_in(work)?;
    let src = tmp.path().join("impulses.adm.wav");
    let mut scene = s.clone();
    scene.sample_rate = io::RATE;
    scene.frames = 2 * GAP;
    scene.tail_padding_samples = 0;
    scene.fade_in_samples = 0;
    scene.fade_out_samples = 0;
    scene.front = mr_spec::scene::FRONT;
    scene.objects.clear();
    scene.spatial.clear();
    scene.aux.clear();
    for (i, xyz) in [
        [0., 1., 0.],
        [-1., 0., 0.],
        [1., 0., 0.],
        [-1., -1., 0.],
        [1., -1., 0.],
        [-1., 1., 1.],
        [1., 1., 1.],
        [-1., -1., 1.],
        [1., -1., 1.],
    ]
    .into_iter()
    .enumerate()
    {
        let mut o = Object::new(&format!("Pulse{i}"), "center_mid")?;
        o.positions[0] = xyz;
        scene.objects.push(o);
    }
    let mut x = vec![0.; scene.frames];
    x[PULSE] = 0.0625;
    x[PULSE + GAP] = 0.0625;
    let a = Mix {
        objects: Audio::new(vec![x.clone(); scene.tracks().len()]),
        lfe: x,
        report: Value::Null,
    };
    adm::write(&scene, &a, &src, 0., None)?;
    let mut delays = BTreeMap::new();
    for path in REQUIRED {
        let file = tmp.path().join(format!("{path}.wav"));
        mon.render(&src, &file, path)?;
        let y = Audio::read(&file)?;
        ensure!(
            y.rate == io::RATE && y.channels() == if path.ends_with("-binaural") { 2 } else { 12 },
            "calibration layout mismatch"
        );
        delays.insert(path.to_owned(), y.data.iter().map(|ch| delay(ch)).collect());
    }
    Ok(Calibration {
        resources_sha256: io::identity(&mon.identity)?,
        delays,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets_and_unmapped_tail() {
        let mut x = vec![0.; 2 * GAP];
        for t in [PULSE, PULSE + GAP] {
            x[t + 255] = 0.1;
        }
        assert_eq!(delay(&x), Some(255));
        x[PULSE + GAP + 260] = 0.2;
        assert_eq!(delay(&x), None);
        let cal = Calibration {
            resources_sha256: String::new(),
            delays: BTreeMap::from([("ear".into(), vec![Some(255), Some(0), None])]),
        };
        assert_eq!(cal.window("ear", 0, 300, 400).unwrap().sample, 45);
        assert_eq!(cal.window("ear", 1, 300, 400).unwrap().sample, 300);
        assert!(cal.window("ear", 2, 300, 400).is_none());
        assert!(cal.window("ear", 0, 655, 400).is_none());
        assert!(cal.window("ear", 0, 1, 400).is_none());
    }
}
