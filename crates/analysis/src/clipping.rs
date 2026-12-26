//! Sample plateaus only. Inter-sample peaks alone cannot authorize a repair.
use anyhow::{Result, ensure};
use mr_io::Audio;
use serde_json::{Value, json};

const HARD: &str = "hard_fullscale";
const SUB: &str = "sub_fullscale_limiter";
const MIN_PEAK: f32 = 0.707_945_76; // -3 dBFS, rounded to f32
const LSB: f32 = 1. / 32768.;
const SPREAD: f32 = 2. * LSB;
const MIN_STEP: f32 = 4. * LSB;

// Preserve the exact full-scale test, including PCM16 positive full scale.
fn hard_end(x: &[f32], start: usize) -> Option<usize> {
    let level = x[start].abs();
    if !(0.99996..=1.).contains(&level) || x[start - 1].abs() >= level {
        return None;
    }
    let mut end = start + 1;
    while end < x.len() && x[end] == x[start] {
        end += 1;
    }
    (end - start >= 3 && end < x.len() && x[end].abs() < level).then_some(end)
}

fn plateau(x: &[f32], start: usize, legacy: bool) -> Option<(usize, &'static str)> {
    let level = x[start].abs();
    let left = x[start - 1].abs();
    if !(MIN_PEAK - SPREAD..=1.).contains(&level) || left >= level {
        return None;
    }
    if let Some(end) = hard_end(x, start) {
        return Some((end, HARD));
    }
    if legacy || level - left < MIN_STEP {
        return None;
    }

    // Bound the full range, not just successive differences. This also bounds
    // the standard deviation by one PCM16 step regardless of plateau length.
    let (mut lo, mut hi) = (level, level);
    let mut end = start + 1;
    while end < x.len() && (x[end] - x[start]).abs() <= SPREAD {
        lo = lo.min(x[end].abs());
        hi = hi.max(x[end].abs());
        end += 1;
    }
    if end - start < 3 || end == x.len() || !(MIN_PEAK..=1.).contains(&hi) {
        return None;
    }
    // A one-step shoulder must not absorb an exact hard clip.
    if hi >= 0.99996 && (start + 1..end).any(|i| hard_end(x, i).is_some()) {
        return None;
    }
    let rise = lo - left.max(x[end].abs());
    (hi - lo <= SPREAD && rise >= MIN_STEP.max(4. * (hi - lo))).then_some((end, SUB))
}

#[derive(Default)]
struct Clips {
    intervals: Vec<[usize; 3]>,
    kinds: Vec<&'static str>,
}
impl Clips {
    fn detect(a: &Audio, legacy: bool) -> Self {
        let mut clips = Self::default();
        for (ch, x) in a.data.iter().enumerate() {
            let mut i = 1;
            while i + 3 < x.len() {
                if let Some((end, kind)) = plateau(x, i, legacy) {
                    clips.intervals.push([ch, i, end]);
                    clips.kinds.push(kind);
                    i = end;
                } else {
                    i += 1;
                }
            }
        }
        clips
    }

    fn report(&self) -> Value {
        let mut v = json!({"confirmed":!self.intervals.is_empty(),"intervals":self.intervals});
        let kind = self.kinds.first();
        if self.kinds.iter().all(|k| Some(k) == kind) {
            v["clip_type"] = json!(kind);
        } else {
            v["clip_type"] = "mixed".into();
            v["interval_types"] = json!(self.kinds);
        }
        v["max_run_samples"] = json!(
            self.intervals
                .iter()
                .map(|[_, l, h]| h - l)
                .max()
                .unwrap_or(0)
        );
        v
    }
}

pub fn evidence(a: &Audio) -> Value {
    Clips::detect(a, false).report()
}

/// Return only locally measured, nonempty, ordered [channel, start, end) runs.
/// Old scans authorize exactly the runs found by the old full-scale test.
pub fn verified_intervals(a: &Audio, report: &Value) -> Result<Vec<[usize; 3]>> {
    let legacy = report.get("clip_type").is_none();
    let clips = Clips::detect(a, legacy);
    let expected = if legacy {
        json!({"confirmed":true,"intervals":clips.intervals})
    } else {
        clips.report()
    };
    ensure!(
        !clips.intervals.is_empty() && report == &expected,
        "declip evidence does not match source plateaus, run scan again"
    );
    Ok(clips.intervals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_local_levels_and_mixed_types() {
        let a = Audio::new(vec![
            vec![0.5, 0.8, 0.80001, 0.79999, 0.4, 1., 1., 1., 1., 0.8],
            vec![
                0.1, -MIN_PEAK, -MIN_PEAK, -MIN_PEAK, -0.5, 0., 0., 0., 0., 0.,
            ],
        ]);
        let v = evidence(&a);
        assert_eq!(v["confirmed"], true);
        assert_eq!(v["intervals"], json!([[0, 1, 4], [0, 5, 9], [1, 1, 4]]));
        assert_eq!(v["clip_type"], "mixed");
        assert_eq!(v["interval_types"], json!([SUB, HARD, SUB]));
        assert_eq!(v["max_run_samples"], 4);
        assert_eq!(verified_intervals(&a, &v).unwrap().len(), 3);
        let old = json!({"confirmed": true, "intervals": [[0,5,9]]});
        assert_eq!(verified_intervals(&a, &old).unwrap(), [[0, 5, 9]]);
        let mut fake = v.clone();
        fake["interval_types"][0] = HARD.into();
        assert!(verified_intervals(&a, &fake).is_err());
    }

    #[test]
    fn full_scale_compatibility_and_threshold() {
        for sign in [-1., 1.] {
            for (level, kind) in [(1., HARD), (1. - LSB, HARD), (0.95, SUB), (MIN_PEAK, SUB)] {
                let a = Audio::new(vec![vec![0., sign * level, sign * level, sign * level, 0.]]);
                let v = evidence(&a);
                assert_eq!(v["clip_type"], kind);
                assert_eq!(v["intervals"], json!([[0, 1, 4]]));
                assert_eq!(v["max_run_samples"], 3);
            }
        }
        let a = Audio::new(vec![vec![1. - LSB, 1., 1., 1., 1. - LSB]]);
        assert_eq!(evidence(&a)["clip_type"], HARD);
        let a = Audio::new(vec![vec![0., 1. - LSB, 1., 1., 1., 0.]]);
        assert_eq!(evidence(&a)["intervals"], json!([[0, 2, 5]]));
    }

    #[test]
    fn reject_rounded_quantized_peaks_edges_and_unconfirmed_intervals() {
        for x in [
            vec![0.9, 0.9, 0.9, 0.1],
            vec![0., -0.9, -0.9, -0.9],
            vec![0., 0.9, 0.9, 0.1],
            vec![0., 0.7079, 0.7079, 0.7079, 0.],
            vec![0., 0.8, -0.8, 0.8, 0.],
            vec![0., 1.01, 1.01, 1.01, 0.],
            vec![0., 0.9, 0.9001, 0.9, 0.],
            vec![0., 0.9, 0.9, 0.9, 0.89995, 0.8999],
            vec![0., 0.9, 0.9, 0.9, 0.95],
            (0..48000)
                .map(|i| (0.9 * (i as f32 * 0.003).sin() / LSB).round() * LSB)
                .collect(),
        ] {
            let a = Audio::new(vec![x]);
            assert_eq!(
                evidence(&a),
                json!({"confirmed":false,"intervals":[],"clip_type":null,"max_run_samples":0})
            );
            assert!(verified_intervals(&a, &json!({"confirmed":true,"intervals":[]})).is_err());
        }
    }
}
