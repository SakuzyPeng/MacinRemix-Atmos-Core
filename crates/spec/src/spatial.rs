//! Frozen measurements use the original project clock. Only ADM motion
//! uses the 512-sample grid. Positive delay denotes the right channel leading.
use crate::scene::{Event, Track, Xyz};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onset: Option<usize>,
    pub sample: usize,
    pub pan: f64,
    pub right_lead_samples: Option<f64>,
    pub confidence: f64,
}

/// A coordinate along the front edge [-1,1] and each side out to ±2.
/// A level-only hard pan stays on the front corner. The extension is a
/// mix policy, never an estimate of a physical azimuth behind the listener.
impl Observation {
    pub fn lateral(&self, rate: u32) -> f64 {
        // The spatial model was calibrated in 48 kHz samples. Keep measured
        // delays in project frames for reconstruction and normalize only the cue.
        let d = self.right_lead_samples.unwrap_or(0.) * (mr_io::RATE as f64 / rate as f64);
        if d * self.pan < -0.12 * d.abs() {
            return self.pan;
        }
        let fraction = ((d.abs() - 2.) / 34.).clamp(0., 1.);
        self.pan + (2. * d.signum() - self.pan) * fraction
    }
}
fn position(u: f64) -> Xyz {
    [u.clamp(-1., 1.), (2. - u.abs()).min(1.), 0.].map(|v| (v * 1e12).round() / 1e12)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Path {
    pub observations: Vec<Observation>,
}
impl Path {
    pub fn validate(&self, start: usize, end: usize, rate: u32) -> Result<()> {
        ensure!(
            !self.observations.is_empty()
                && self
                    .observations
                    .windows(2)
                    .all(|p| p[0].sample < p[1].sample)
                && self
                    .observations
                    .iter()
                    .all(|p| (start..end).contains(&p.sample)
                        && p.onset.is_none_or(|n| (start..end).contains(&n))
                        && (-1.0..=1.).contains(&p.pan)
                        && (0.0..=1.).contains(&p.confidence)
                        && p.right_lead_samples
                            .is_none_or(|d| d.abs() <= rate as f64 / 1000.)),
            "invalid spatial observations"
        );
        Ok(())
    }
    pub fn automatic(&self, name: String, size: f64, frames: usize, rate: u32) -> Track {
        let mut u = self.observations[0].lateral(rate);
        let mut track = Track {
            name,
            size,
            position: position(u),
            events: vec![],
        };
        let mut last = 512;
        for p in self.observations.iter().skip(1) {
            let at = (p.sample + 255) / 512 * 512;
            // Slew-limit along the perimeter so a jump never cuts through
            // the listener. Avoid generating automation from sub-grid jitter.
            let delta = p.lateral(rate) - u;
            if delta.abs() < 0.025 || at <= last {
                continue;
            }
            let steps = ((delta.abs() / 0.25).ceil() as usize).min((at - last) / 512);
            let step = (delta / steps as f64).clamp(-0.25, 0.25);
            for i in (1..=steps).rev() {
                let sample = at - i * 512;
                if sample + 512 > frames {
                    break;
                }
                u = (u + step).clamp(-2., 2.);
                track.events.push(Event {
                    sample,
                    ramp: 512,
                    position: position(u),
                    size,
                });
                last = sample + 512;
            }
        }
        track
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub path: Path,
    pub strength: f64,
    pub threshold: f64,
}
impl Selection {
    pub fn new(path: Path) -> Self {
        Self {
            path,
            strength: 1.,
            threshold: 0.35,
        }
    }
    pub fn validate(&self, start: usize, end: usize, rate: u32) -> Result<()> {
        ensure!(
            (0.0..=1.0).contains(&self.strength) && (0.0..=1.0).contains(&self.threshold),
            "spatial strength and threshold must be within 0..1"
        );
        self.path.validate(start, end, rate)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub enum BassRoute {
    #[serde(rename = "inherit")]
    Inherit,
    #[serde(rename = "full")]
    Full,
    #[serde(rename = "crossover")]
    Crossover { hz: f64, send_db: f64 },
    #[serde(rename = "send")]
    Send { send_db: f64 },
}
impl BassRoute {
    fn validate(&self) -> Result<()> {
        if let Self::Crossover { hz, .. } = self {
            ensure!(
                (20.0..=120.).contains(hz),
                "invalid spatial crossover frequency"
            );
        }
        if let Self::Crossover { send_db, .. } | Self::Send { send_db } = self {
            ensure!(
                (-160.0..=60.).contains(send_db),
                "invalid spatial send gain"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub bass: BassRoute,
    pub selection: Selection,
    pub gain_db: f64,
    pub size: f64,
    pub manual: Option<Xyz>,
    pub moves: Vec<crate::scene::Move>,
    pub allow_lr_flip: bool,
}

impl Target {
    pub fn new(path: Path) -> Self {
        Self {
            bass: BassRoute::Inherit,
            selection: Selection::new(path),
            gain_db: 0.,
            size: 0.,
            manual: None,
            moves: vec![],
            allow_lr_flip: false,
        }
    }
    pub fn track(&self, name: String, frames: usize, rate: u32) -> Track {
        if let Some(position) = self.manual {
            Track {
                name,
                position,
                size: self.size,
                events: self
                    .moves
                    .iter()
                    .map(|m| Event {
                        sample: m.sample,
                        ramp: m.ramp,
                        position: m.positions[0],
                        size: m.size,
                    })
                    .collect(),
            }
        } else {
            self.selection.path.automatic(name, self.size, frames, rate)
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub version: u32,
    pub name: String,
    pub stem: Option<String>,
    pub start: usize,
    pub end: usize,
    pub targets: Vec<Target>,
}
impl Group {
    pub fn key(&self, i: usize) -> String {
        format!("{}:{}", self.name, i + 1)
    }
    pub fn tracks(&self, frames: usize, rate: u32) -> impl Iterator<Item = Track> + '_ {
        self.targets
            .iter()
            .enumerate()
            .map(move |(i, t)| t.track(self.key(i), frames, rate))
    }
    pub(crate) fn validate(&self, frames: usize, rate: u32) -> Result<()> {
        use crate::scene::{MAX_COMPONENTS, clear};
        crate::id(&self.name)?;
        ensure!(
            self.version == 1
                && self.start < self.end
                && self.end <= frames
                && (1..=MAX_COMPONENTS).contains(&self.targets.len()),
            "invalid spatial group {}",
            self.name
        );
        for t in &self.targets {
            t.selection.validate(self.start, self.end, rate)?;
            t.bass.validate()?;
            ensure!(
                (-160.0..=60.).contains(&t.gain_db) && (0.0..=1.).contains(&t.size),
                "invalid spatial gain or size"
            );
            let Some(mut prev) = t.manual else {
                ensure!(t.moves.is_empty(), "manual moves require manual placement");
                continue;
            };
            let x = t.selection.path.observations[0].lateral(rate);
            ensure!(
                clear(prev, prev) && (t.allow_lr_flip || x.abs() < 0.15 || prev[0] * x >= 0.),
                "invalid spatial position or unapproved LR flip"
            );
            let mut end = 512;
            for m in &t.moves {
                ensure!(
                    m.positions.len() == 1
                        && m.requested < frames
                        && m.sample >= end
                        && m.sample < frames
                        && m.sample == (m.requested + 255) / 512 * 512
                        && m.ramp > 0
                        && m.ramp.is_multiple_of(512)
                        && m.ramp <= frames - m.sample
                        && (0.0..=1.).contains(&m.size)
                        && clear(prev, m.positions[0])
                        && (t.allow_lr_flip
                            || (prev[0] * m.positions[0][0] >= 0.
                                && (x.abs() < 0.15 || m.positions[0][0] * x >= 0.))),
                    "invalid spatial motion"
                );
                prev = m.positions[0];
                end = m.sample + m.ramp;
            }
        }
        Ok(())
    }
}

#[test]
fn same_interchannel_time_has_the_same_position() {
    let observation = |rate: u32| Observation {
        onset: None,
        sample: 0,
        pan: 0.1,
        right_lead_samples: Some(rate as f64 * 0.0005),
        confidence: 1.,
    };
    let x = |rate| observation(rate).lateral(rate);
    assert!((x(44100) - x(48000)).abs() < 1e-12);
}
