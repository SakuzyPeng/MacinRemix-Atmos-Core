//! A scene is mutable production state, unconnected to replay or delivery status.
use crate::{frozen::Manifest, id, unique};
use anyhow::{Context, Result, bail, ensure};
use mr_io as io;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub type Xyz = [f64; 3];
macro_rules! record{
 ($t:ident {$($(#[$meta:meta])* $k:ident:$v:ty),*$(,)?})=>{
 #[derive(Debug,Clone,Serialize,Deserialize,PartialEq)]
 #[serde(deny_unknown_fields)]
 pub struct $t{$($(#[$meta])* pub $k:$v),*}
 }}
record!(Point{sample:usize,ramp:usize,db:Option<f64>});
record!(Move{sample:usize,requested:usize,ramp:usize,positions:Vec<Xyz>,size:f64});
record!(PanRamp {
    sample: usize,
    ramp: usize,
    x: f64
});
record!(SourcePan { initial_x: f64, ramps: Vec<PanRamp>, follow: bool });
record!(Component { source_pan: SourcePan, gain_db: f64, size: Option<f64>, allow_lr_flip: bool, moves: Vec<Move> });
record!(SpatialMotion { allow_lr_flip: bool, moves: Vec<Move> });
pub const MAX_COMPONENTS: usize = 3;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Object {
    pub stem_id: String,
    pub topology: String,
    pub positions: Vec<Xyz>,
    pub size: f64,
    pub gain_db: f64,
    pub group: Option<String>,
    pub allow_lr_flip: bool,
    pub moves: Vec<Move>,
    pub levels: Vec<Point>,
    // Omit on existing topologies to preserve scene hashes and v2 replays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_pan: Option<SourcePan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial_gains: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial_motion: Option<[SpatialMotion; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decorrelate: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub automation: BTreeMap<String, Vec<ParameterPoint>>,
    pub kind: String,
    pub filter: String,
    pub frequency: f64,
    pub q: f64,
    pub gain_db: f64,
    pub threshold: f64,
    pub ratio: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub amount: f64,
    pub sidechain: Option<String>,
    pub linked: bool,
    pub bypass: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slope_db: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taps: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knee_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sc_highpass_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sc_lowpass_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookahead_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_release: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_range_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_low_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_high_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_level: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidechain_tap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harmonics: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debleed: Option<Debleed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resonance: Option<Resonance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment: Option<Alignment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<Gate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiband: Option<MultiBand>,
    // Pinned by the recorded processing log only for historical QC and replay.
    #[serde(skip)]
    pub replay_dsp_version: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Band {
    pub kind: String,
    pub threshold: f64,
    pub ratio: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub mix: f64,
    pub lookahead_ms: f64,
    pub gain_db: f64,
}
impl Default for Band {
    fn default() -> Self {
        Self {
            kind: "compressor".into(),
            threshold: -20.,
            ratio: 3.,
            attack_ms: 5.,
            release_ms: 100.,
            mix: 1.,
            lookahead_ms: 0.,
            gain_db: 0.,
        }
    }
}
record!(MultiBand{cuts_hz:Vec<f64>,bands:Vec<Band>});
impl Default for MultiBand {
    fn default() -> Self {
        Self {
            cuts_hz: vec![120., 1500., 8000.],
            bands: vec![Band::default(); 4],
        }
    }
}
impl MultiBand {
    pub fn validate(&self, rate: u32) -> Result<()> {
        ensure!(
            (1..=3).contains(&self.cuts_hz.len())
                && self.cuts_hz.windows(2).all(|w| w[0] < w[1])
                && self.cuts_hz.iter().all(|&x| x > 0. && x < rate as f64 / 2.)
                && self.bands.len() == self.cuts_hz.len() + 1,
            "invalid crossovers or band count"
        );
        for b in &self.bands {
            ensure!(
                matches!(b.kind.as_str(), "compressor" | "expander")
                    && level(b.threshold)
                    && level(b.gain_db)
                    && (1.0..=100.).contains(&b.ratio)
                    && (0.01..=60000.).contains(&b.attack_ms)
                    && (0.01..=60000.).contains(&b.release_ms)
                    && (0.0..=10.).contains(&b.lookahead_ms)
                    && (0.0..=1.).contains(&b.mix),
                "invalid band dynamics"
            );
        }
        Ok(())
    }
}
record!(Gate {
    open_db: f64,
    close_db: f64,
    hold_ms: f64,
    range_db: f64
});
record!(Alignment{delay_samples:f64,invert:bool,allpass_hz:Option<f64>});
record!(Resonance {
    sharpness: f64,
    max_cut_db: f64,
    min_hz: f64,
    max_hz: f64
});
record!(Debleed {
    strength: f64,
    floor_db: f64,
    return_to_front: bool
});
record!(ParameterPoint {sample:usize,ramp:usize,value:f64,until:Option<usize>});
impl Effect {
    pub fn parameter(&self, key: &str) -> Option<f64> {
        match key {
            "bypass" => Some(0.),
            "frequency"
                if (self.kind == "eq" && self.phase_mode.as_deref() != Some("linear"))
                    || self.engine.as_deref() == Some("svf") =>
            {
                Some(self.frequency)
            }
            "gain_db"
                if self.kind == "gain"
                    || (self.kind == "eq"
                        && self.phase_mode.as_deref() != Some("linear")
                        && matches!(
                            self.filter.as_str(),
                            "peak" | "tilt" | "low_shelf" | "high_shelf"
                        )) =>
            {
                Some(self.gain_db)
            }
            "max_range_db" if self.engine.as_deref() == Some("svf") => {
                Some(self.max_range_db.unwrap_or(if self.gain_db == 0. {
                    6.
                } else {
                    self.gain_db.abs()
                }))
            }
            "threshold" if matches!(self.kind.as_str(), "compressor" | "expander") => {
                Some(self.threshold)
            }
            "mix"
                if matches!(
                    self.kind.as_str(),
                    "compressor" | "expander" | "saturation" | "bass-mono"
                ) =>
            {
                Some(self.mix.unwrap_or(1.))
            }
            _ => None,
        }
    }
    fn validate_curves(&self, n: usize, rate: u32) -> Result<()> {
        for (name, curve) in &self.automation {
            ensure!(
                self.parameter(name).is_some() && !curve.is_empty(),
                "unsupported automation {}.{name}",
                self.kind
            );
            let mut free = 0;
            for p in curve {
                let end = p.until.unwrap_or(n);
                let span = p.ramp.max(1);
                ensure!(
                    p.sample >= free
                        && p.sample < end
                        && end <= n
                        && span <= end - p.sample
                        && (p.until.is_none() || p.ramp <= (end - p.sample) / 2),
                    "overlapping or out of bounds {name} at {}",
                    p.sample
                );
                free = p.until.unwrap_or(p.sample + span);
                ensure!(
                    match name.as_str() {
                        "gain_db" | "threshold" => level(p.value),
                        "frequency" => p.value > 0. && p.value < rate as f64 / 2.,
                        "max_range_db" => (0.0..=36.).contains(&p.value),
                        "mix" => (0.0..=1.).contains(&p.value),
                        "bypass" => p.value == 1. || p.value == 0.,
                        _ => false,
                    },
                    "invalid automation value for {name}"
                );
            }
        }
        Ok(())
    }
    // Only bump the processing log and cache for nodes whose audio changed.
    pub fn dsp_version(&self) -> u8 {
        if self.bypass || self.replay_dsp_version == Some(2) {
            return 2;
        }
        if self.harmonics.is_some_and(|[a, b]| a > 0. || b > 0.)
            || (self.linked && self.resonance.as_ref().is_some_and(|r| r.max_cut_db > 0.))
        {
            return 5;
        }
        if self.kind == "saturation"
            && self.match_level == Some(true)
            && self.automation.contains_key("mix")
            && self.replay_dsp_version != Some(3)
        {
            return 4;
        }
        if self.auto_release == Some(true) || self.topology.as_deref() == Some("tube") {
            3
        } else {
            2
        }
    }
    pub fn post_source(&self) -> Option<&str> {
        self.sidechain
            .as_deref()
            .filter(|_| self.sidechain_tap.as_deref() == Some("post_dsp"))
    }
    pub fn extended(&self) -> bool {
        self.channel_mode.is_some()
            || self.slope_db.is_some()
            || self.filter_family.is_some()
            || self.phase_mode.is_some()
            || self.taps.is_some()
            || self.detector.is_some()
            || self.knee_db.is_some()
            || self.sc_highpass_hz.is_some()
            || self.sc_lowpass_hz.is_some()
            || self.lookahead_ms.is_some()
            || self.auto_release.is_some()
            || self.mix.is_some()
            || self.engine.is_some()
            || self.max_range_db.is_some()
            || self.direction.is_some()
            || self.mode.is_some()
            || self.topology.is_some()
            || self.band_low_hz.is_some()
            || self.band_high_hz.is_some()
            || self.match_level.is_some()
            || self.sidechain_tap.is_some()
            || matches!(self.filter.as_str(), "notch" | "tilt" | "allpass")
    }
}
record!(Send{stem_id:String,#[serde(default,skip_serializing_if="Option::is_none")] crossover_mode:Option<String>,db:Option<f64>,crossover:Option<f64>,pre:bool,levels:Vec<Point>});
record!(Synth{kind:String,source:String,level_db:f64,hz:f64,end_hz:f64,duration:f64,samples:Vec<usize>});
record!(LowEnd{mode:String,
 #[serde(default,skip_serializing_if="Option::is_none")] ceiling_dbtp:Option<f64>,
 #[serde(default,skip_serializing_if="Option::is_none")] allpass_hz:Option<f64>,
 #[serde(default,skip_serializing_if="Option::is_none")] allpass_q:Option<f64>,highpass:f64,lowpass:f64,delay:i64,invert:bool,trim_db:f64,sends:Vec<Send>,synth:Vec<Synth>,duck_source:Option<String>,duck_db:f64,levels:Vec<Point>,silent:Vec<[usize;2]>});
record!(Master {
    target: f64,
    ceiling: f64,
    limiter: bool,
    max_reduction: f64,
    lookahead_ms: f64,
    seed: u64,
    #[serde(default,skip_serializing_if="Option::is_none")] limiter_mode: Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")] release_ms: Option<f64>,
    #[serde(default,skip_serializing_if="Option::is_none")] fast_release_ms: Option<f64>,
    #[serde(default,skip_serializing_if="Option::is_none")] soft_clip_db: Option<f64>,
    #[serde(default,skip_serializing_if="Option::is_none")] clip_threshold_db: Option<f64>,
    #[serde(default,skip_serializing_if="Option::is_none")] clip_knee_db: Option<f64>
});
impl Master {
    pub fn clip_threshold(&self) -> Option<f64> {
        self.soft_clip_db
            .map(|amount| self.clip_threshold_db.unwrap_or(-amount))
    }
    pub fn render_aware(&self) -> bool {
        self.limiter && self.limiter_mode.as_deref() == Some("render_aware_tp")
    }
    pub fn peak_limit(&self) -> f64 {
        if self.render_aware() {
            self.ceiling
        } else {
            -1.
        }
    }
    pub fn releases(&self) -> (usize, usize) {
        let samples = |ms| io::ms_frames(ms, io::RATE);
        (
            samples(self.fast_release_ms.unwrap_or(25.)),
            samples(self.release_ms.unwrap_or(160.)),
        )
    }
}
fn zero(n: &usize) -> bool {
    *n == 0
}
record!(AuxSend {
    source: String,
    pre: bool,
    gain_db: f64,#[serde(default,skip_serializing_if="Vec::is_empty")] levels:Vec<Point>
});
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrConversion {
    pub source_sha256: String,
    pub source_rate: u32,
    pub target_rate: u32,
    pub resampler: String,
    pub version: String,
    pub gain: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuxEffect {
    Convolution {
        ir: PathBuf,
        sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversion: Option<IrConversion>,
        positions: Vec<Xyz>,
    },
    Fdn {
        positions: Vec<Xyz>,
        pre_delay_ms: f64,
        decay_ms: f64,
        damping: f64,
        diffusion: f64,
    },
    Delay {
        taps: Vec<DelayTap>,
    },
}
record!(AuxReturn{position:Xyz,size:f64,levels:Vec<Point>,moves:Vec<Move>});
record!(AuxBus{id:String,#[serde(default,skip_serializing_if="BTreeMap::is_empty")] returns:BTreeMap<usize,AuxReturn>,sends:Vec<AuxSend>,effect:AuxEffect});
impl AuxBus {
    pub fn positions(&self) -> Vec<Xyz> {
        match &self.effect {
            AuxEffect::Convolution { positions, .. } | AuxEffect::Fdn { positions, .. } => {
                positions.clone()
            }
            AuxEffect::Delay { taps } => taps.iter().map(|t| t.xyz).collect(),
        }
    }
    pub fn validate(&self, s: &Scene, m: &Manifest) -> Result<()> {
        id(&self.id)?;
        ensure!(!self.positions().is_empty(), "empty return");
        ensure!(
            unique(self.sends.iter().map(|x| &x.source)),
            "duplicate aux send"
        );
        for (&i, r) in &self.returns {
            ensure!(
                (1..=self.positions().len()).contains(&i),
                "missing Aux return {i}"
            );
            let mut o = Object::new(&self.id, "center_mid")?;
            o.positions[0] = r.position;
            o.size = r.size;
            o.moves.clone_from(&r.moves);
            o.validate_motion(None, 0., s.mix_frames())?;
            points(&r.levels, s.mix_frames())?;
        }
        for t in &self.sends {
            points(&t.levels, s.mix_frames())?;
            ensure!(
                s.objects.iter().any(|o| o.stem_id == t.source
                    || o.group.as_ref() == Some(&t.source)
                    || (0..o.components.len()).any(|i| o.component_id(i) == t.source)
                    || (o.topology == "direct_ambience"
                        && ["direct", "ambience"]
                            .iter()
                            .any(|k| format!("{}:{k}", o.stem_id) == t.source)))
                    && level(t.gain_db),
                "invalid send source or gain: {}",
                t.source
            );
        }
        match &self.effect {
            AuxEffect::Convolution {
                ir,
                sha256,
                positions,
                conversion,
            } => {
                if let Some(c) = conversion {
                    ensure!(
                        c.target_rate == s.sample_rate
                            && c.source_rate > 0
                            && c.source_rate != c.target_rate
                            && c.source_sha256.len() == 64
                            && c.source_sha256.bytes().all(|x| x.is_ascii_hexdigit())
                            && c.gain == c.source_rate as f64 / c.target_rate as f64,
                        "invalid IR conversion"
                    );
                }
                ensure!(
                    sha256.len() == 64
                        && sha256.bytes().all(|v| v.is_ascii_hexdigit())
                        && positions.iter().copied().all(shell),
                    "invalid IR digest or positions"
                );
                io::verify(ir, sha256)?;
                let reader = io::bwf::Reader::new(std::fs::File::open(ir)?)?;
                let info = reader.info();
                ensure!(
                    info.format.sample_rate == s.sample_rate
                        && info.frames > 0
                        && info.format.channels as usize == positions.len(),
                    "IR requires project rate and one position per channel"
                );
            }
            AuxEffect::Fdn {
                positions,
                pre_delay_ms,
                decay_ms,
                damping,
                diffusion,
            } => {
                ensure!(
                    positions.len() <= 8
                        && positions.iter().copied().all(shell)
                        && (0.0..=2000.).contains(pre_delay_ms)
                        && (50.0..=60000.).contains(decay_ms)
                        && (0.0..=0.99).contains(damping)
                        && (0.0..=1.).contains(diffusion),
                    "invalid FDN parameters or return positions"
                );
            }
            AuxEffect::Delay { taps } => {
                let beats = beat_grid(m)?;
                for t in taps {
                    t.validate(&beats, m.sample_rate)?;
                }
            }
        }
        Ok(())
    }
}
pub fn beat_grid(m: &Manifest) -> Result<Vec<usize>> {
    if m.structure["beats"].is_null() {
        return Ok(vec![]);
    }
    let grid: Vec<usize> = serde_json::from_value(m.structure["beats"].clone())?;
    ensure!(grid.iter().all(|&b| b < m.frames), "beat out of range");
    Ok(grid)
}
fn legacy_rate() -> u32 {
    io::RATE
}
fn legacy_clock(rate: &u32) -> bool {
    *rate == io::RATE
}
record!(Scene{
 #[serde(default="legacy_rate",skip_serializing_if="legacy_clock")] sample_rate:u32,
 #[serde(default,skip_serializing_if="Vec::is_empty")] spatial:Vec<crate::spatial::Group>,
 #[serde(skip)] solo_effects:bool,
 #[serde(skip)] replay_legacy_spatial_crossover:bool,
 #[serde(skip)] replay_legacy_lfe_crossover:bool,
 #[serde(default,skip_serializing_if="Vec::is_empty")] aux:Vec<AuxBus>,
 #[serde(default,skip_serializing_if="zero")] tail_padding_samples:usize,
 #[serde(default,skip_serializing_if="zero")] fade_in_samples:usize,
 #[serde(default,skip_serializing_if="zero")] fade_out_samples:usize,
 schema_version:u32,name:String,manifest:PathBuf,manifest_sha256:String,frames:usize,
 method:String,front:[Xyz;2],objects:Vec<Object>,chains:BTreeMap<String,Vec<Effect>>,low_end:LowEnd,mastering:Master,
 solo:Option<String>,muted:Vec<String>, #[serde(skip)] delta_audition:Option<(String,usize)>
});
record!(Track{name:String,position:Xyz,size:f64,events:Vec<Event>});
record!(Event {
    sample: usize,
    ramp: usize,
    position: Xyz,
    size: f64
});

pub const FRONT: [Xyz; 2] = [[-1., 1., 0.], [1., 1., 0.]];
pub const TRANSIENT_WIENER: &str = "multichannel_wiener_transient";
pub const METHODS: [&str; 4] = [
    "joint_power_mask",
    "complex_consistency",
    "multichannel_wiener",
    TRANSIENT_WIENER,
];
// Initial width only. The split topology takes its final width from analysis.
pub fn width(top: &str) -> Result<usize> {
    Ok(match top {
        "stereo_pair" => 2,
        "mono_energy_match" | "center_mid" | "directional_mono" | "directional_split" => 1,
        "mid_side_split" | "direct_ambience" => 3,
        _ => bail!("bad topology {top}"),
    })
}
pub fn initial(top: &str) -> Result<Vec<Xyz>> {
    let mut p = vec![[0., 1., 0.]];
    let pair = [[-0.7, 1., 0.], [0.7, 1., 0.]];
    match width(top)? {
        2 => p = pair.to_vec(),
        3 => p.extend(pair),
        _ => {}
    }
    Ok(p)
}
impl Object {
    pub fn new(k: &str, top: &str) -> Result<Self> {
        Ok(Self {
            stem_id: k.into(),
            topology: top.into(),
            positions: initial(top)?,
            size: 0.,
            group: None,
            gain_db: 0.,
            allow_lr_flip: false,
            levels: vec![],
            moves: vec![],
            source_pan: None,
            components: vec![],
            spatial_gains: None,
            spatial_motion: None,
            decorrelate: None,
        })
    }
    pub fn component_id(&self, i: usize) -> String {
        format!("{}:{}", self.stem_id, i + 1)
    }
    pub fn widen_mono(&self) -> bool {
        self.decorrelate.is_some() && self.positions.len() == 1 && self.components.is_empty()
    }
    pub fn has_moves(&self) -> bool {
        !self.moves.is_empty()
            || self.components.iter().any(|c| !c.moves.is_empty())
            || self
                .spatial_motion
                .iter()
                .flatten()
                .any(|part| !part.moves.is_empty())
    }
}
impl SourcePan {
    pub fn validate(&self, frames: usize) -> Result<()> {
        ensure!(
            (-1.0..=1.).contains(&self.initial_x),
            "invalid initial source pan"
        );
        let mut end = 512;
        for v in &self.ramps {
            ensure!(
                (-1.0..=1.).contains(&v.x)
                    && v.sample >= end
                    && v.sample < frames
                    && v.sample.is_multiple_of(512)
                    && v.ramp > 0
                    && v.ramp.is_multiple_of(512)
                    && v.ramp <= frames - v.sample,
                "invalid source pan ramp at {}",
                v.sample
            );
            end = v.sample + v.ramp;
        }
        Ok(())
    }
}
fn shell(x: Xyz) -> bool {
    x.iter().all(|p| (-1.0..=1.).contains(p)) && x[2] >= 0. && x.iter().any(|p| p.abs() >= 0.6)
}
pub fn clear(a: Xyz, b: Xyz) -> bool {
    if !shell(a) || !shell(b) {
        return false;
    }
    let (mut lo, mut hi) = (0f64, 1f64);
    for (p, q) in a.into_iter().zip(b) {
        if p == q {
            if p.abs() >= 0.6 {
                return true;
            }
            continue;
        }
        let u = (-0.6 - p) / (q - p);
        let v = (0.6 - p) / (q - p);
        lo = lo.max(u.min(v));
        hi = hi.min(u.max(v));
    }
    lo >= hi
}
fn level(db: f64) -> bool {
    (-160.0..=60.).contains(&db)
}
fn points(points: &[Point], n: usize) -> Result<()> {
    let mut end = 0;
    for p in points {
        ensure!(
            p.sample >= end && p.sample < n && p.ramp <= n - p.sample && p.db.is_none_or(level),
            "invalid or overlapping automation at {}",
            p.sample
        );
        end = p.sample + p.ramp.max(1);
    }
    Ok(())
}
fn effects(bus: &str, chain: &[Effect], m: &Manifest) -> Result<()> {
    let rate = m.sample_rate;
    for fx in chain {
        fx.validate_curves(m.frames, m.sample_rate)?;
        ensure!(
            matches!(
                fx.kind.as_str(),
                "eq" | "dynamic-eq"
                    | "compressor"
                    | "expander"
                    | "multiband"
                    | "gate"
                    | "align"
                    | "bass-mono"
                    | "resonance"
                    | "debleed"
                    | "harmonic_bass"
                    | "transient"
                    | "deesser"
                    | "saturation"
                    | "gain"
            ),
            "unknown DSP {}",
            fx.kind
        );
        ensure!(
            matches!(
                fx.filter.as_str(),
                "peak"
                    | "highpass"
                    | "lowpass"
                    | "high_shelf"
                    | "low_shelf"
                    | "bandpass"
                    | "notch"
                    | "allpass"
                    | "tilt"
            ),
            "unsupported filter"
        );
        ensure!(
            fx.frequency > 0.
                && fx.frequency < rate as f64 / 2.
                && (0.05..=100.).contains(&fx.q)
                && level(fx.gain_db)
                && level(fx.threshold)
                && (1.0..=100.).contains(&fx.ratio)
                && (0.01..=60000.).contains(&fx.attack_ms)
                && (0.01..=60000.).contains(&fx.release_ms)
                && level(fx.amount),
            "DSP values out of range"
        );
        ensure!(
            (fx.kind == "multiband") == fx.multiband.is_some(),
            "multiband config mismatch"
        );
        if let Some(c) = &fx.multiband {
            c.validate(m.sample_rate)?;
        }
        ensure!(
            (fx.kind == "gate") == fx.gate.is_some(),
            "gate config mismatch"
        );
        if let Some(g) = &fx.gate {
            ensure!(
                level(g.open_db)
                    && level(g.close_db)
                    && g.close_db < g.open_db
                    && (0.0..=60000.).contains(&g.hold_ms)
                    && (0.0..=120.).contains(&g.range_db),
                "invalid gate thresholds or timing"
            );
        }
        ensure!(
            (fx.kind == "align") == fx.alignment.is_some(),
            "alignment config mismatch"
        );
        if let Some(a) = &fx.alignment {
            ensure!(
                a.delay_samples.abs() <= rate as f64 / 20.
                    && a.allpass_hz.is_none_or(|f| f > 0. && f < rate as f64 / 2.),
                "invalid alignment"
            );
        }
        ensure!(
            fx.kind != "bass-mono" || fx.channel_mode.as_deref() == Some("side"),
            "bass-mono requires Side"
        );
        ensure!(
            (fx.kind == "resonance") == fx.resonance.is_some(),
            "invalid resonance config"
        );
        if let Some(c) = &fx.resonance {
            ensure!(
                (0.1..=10.).contains(&c.sharpness)
                    && (0.0..=36.).contains(&c.max_cut_db)
                    && c.min_hz >= 0.
                    && c.min_hz < c.max_hz
                    && c.max_hz <= rate as f64 / 2.,
                "invalid resonance settings"
            );
        }
        ensure!(
            (fx.kind == "debleed") == fx.debleed.is_some(),
            "invalid debleed config"
        );
        if let Some(c) = &fx.debleed {
            ensure!(
                fx.sidechain.is_some()
                    && (0.0..=1.).contains(&c.strength)
                    && (-120.0..=0.).contains(&c.floor_db),
                "debleed requires sidechain and valid strength/floor"
            );
        }
        ensure!(
            (fx.kind == "harmonic_bass") == fx.harmonics.is_some(),
            "harmonics config mismatch"
        );
        if let Some(levels) = fx.harmonics {
            ensure!(
                bus != "lfe"
                    && (20.0..=200.).contains(&fx.frequency)
                    && levels.iter().all(|v| (0.0..=1.).contains(v)),
                "invalid main bass harmonics"
            )
        }
        if let Some(mode) = &fx.channel_mode {
            ensure!(
                matches!(
                    fx.kind.as_str(),
                    "eq" | "dynamic-eq" | "bass-mono" | "resonance"
                ) && matches!(mode.as_str(), "stereo" | "mid" | "side" | "left" | "right"),
                "invalid channel mode"
            );
            ensure!(bus != "lfe" || mode == "stereo", "LFE has no stereo pair");
        }
        if fx.slope_db.is_some() || fx.filter_family.is_some() {
            ensure!(
                fx.kind == "eq"
                    && matches!(fx.filter.as_str(), "lowpass" | "highpass")
                    && matches!(fx.slope_db.unwrap_or(12), 12 | 24 | 48)
                    && matches!(
                        fx.filter_family.as_deref(),
                        None | Some("butterworth") | Some("lr")
                    ),
                "invalid slope or filter family"
            );
        }
        ensure!(
            fx.kind == "eq" || !matches!(fx.filter.as_str(), "notch" | "allpass" | "tilt"),
            "filter requires static EQ"
        );
        if fx.phase_mode.is_some() || fx.taps.is_some() {
            let linear = fx.phase_mode.as_deref() == Some("linear");
            let n = fx.taps.unwrap_or(8193);
            ensure!(
                matches!(fx.kind.as_str(), "eq" | "multiband" | "bass-mono")
                    && (fx.kind == "eq" || fx.taps.is_none())
                    && (linear || fx.phase_mode.as_deref() == Some("minimum"))
                    && (linear || fx.taps.is_none())
                    && (!linear || fx.filter != "allpass")
                    && (65..=16385).contains(&n)
                    && n % 2 == 1,
                "invalid phase, filter or odd FIR length"
            );
        }
        if fx.detector.is_some()
            || fx.knee_db.is_some()
            || fx.sc_highpass_hz.is_some()
            || fx.sc_lowpass_hz.is_some()
        {
            ensure!(
                matches!(fx.kind.as_str(), "compressor" | "expander" | "gate")
                    && matches!(fx.detector.as_deref(), None | Some("peak") | Some("rms"))
                    && (0.0..=24.).contains(&fx.knee_db.unwrap_or(0.))
                    && fx.sc_highpass_hz.is_none_or(|f| (20.0..=500.).contains(&f))
                    && fx
                        .sc_lowpass_hz
                        .is_none_or(|f| f > fx.sc_highpass_hz.unwrap_or(0.) && f < rate as f64/2.),
                "invalid dynamics detector, knee or sidechain filters"
            );
        }
        if fx.lookahead_ms.is_some() || fx.auto_release.is_some() {
            ensure!(
                matches!(fx.kind.as_str(), "compressor" | "expander" | "gate")
                    && (0.0..=10.).contains(&fx.lookahead_ms.unwrap_or(0.)),
                "invalid dynamics lookahead or release"
            );
        }
        if let Some(mix) = fx.mix {
            ensure!(
                matches!(
                    fx.kind.as_str(),
                    "compressor" | "expander" | "saturation" | "bass-mono"
                ) && (0.0..=1.).contains(&mix),
                "invalid parallel mix"
            );
        }
        if fx.engine.is_some() || fx.max_range_db.is_some() || fx.direction.is_some() {
            ensure!(
                fx.kind == "dynamic-eq"
                    && fx.engine.as_deref() == Some("svf")
                    && matches!(fx.filter.as_str(), "peak" | "low_shelf" | "high_shelf")
                    && matches!(fx.direction.as_deref(), None | Some("up") | Some("down"))
                    && (0.0..=36.).contains(&fx.max_range_db.unwrap_or(fx.gain_db.abs())),
                "invalid SVF dynamic EQ"
            );
        }
        if let Some(mode) = &fx.mode {
            ensure!(
                fx.kind == "deesser" && matches!(mode.as_str(), "split_band" | "wideband_shelf"),
                "invalid deesser mode"
            );
        }
        if fx.topology.is_some()
            || fx.band_low_hz.is_some()
            || fx.band_high_hz.is_some()
            || fx.match_level.is_some()
        {
            ensure!(
                fx.kind == "saturation"
                    && matches!(
                        fx.topology.as_deref(),
                        None | Some("tanh") | Some("tube") | Some("tape") | Some("soft_clip")
                    )
                    && fx
                        .band_low_hz
                        .is_none_or(|v| v > 0. && v < rate as f64 / 2.)
                    && fx
                        .band_high_hz
                        .is_none_or(|v| v > fx.band_low_hz.unwrap_or(0.) && v < rate as f64 / 2.),
                "invalid saturation band or topology"
            );
        }
        if let Some(tap) = &fx.sidechain_tap {
            ensure!(
                matches!(
                    fx.kind.as_str(),
                    "compressor"
                        | "expander"
                        | "dynamic-eq"
                        | "deesser"
                        | "transient"
                        | "gate"
                        | "debleed"
                ) && matches!(tap.as_str(), "raw" | "post_dsp")
                    && fx.sidechain.is_some(),
                "invalid sidechain tap or missing source"
            );
        }
        if let Some(k) = &fx.sidechain
            && fx.post_source().is_none()
        {
            m.find(k)?;
        }
    }
    Ok(())
}
pub fn check_source(m: &Manifest, k: &str) -> Result<()> {
    let s = m.find(k)?;
    ensure!(
        s.eligible,
        "unselected stem {k} requires explicit selection at freeze"
    );
    Ok(())
}
impl Scene {
    /// The manifest and edit grid always refer to the frozen input.
    pub fn mix_frames(&self) -> usize {
        self.frames.saturating_add(self.tail_padding_samples)
    }

    pub fn delivery_frame(&self, sample: usize) -> usize {
        io::frames_at(sample, self.sample_rate, io::RATE)
    }
    pub fn delivery_frames(&self) -> usize {
        self.delivery_frame(self.mix_frames())
    }
    pub fn delivery_tracks(&self) -> Vec<Track> {
        let mut tracks = self.tracks();
        if self.sample_rate != io::RATE {
            for event in tracks.iter_mut().flat_map(|t| &mut t.events) {
                let end = self.delivery_frame(event.sample + event.ramp);
                event.sample = self.delivery_frame(event.sample);
                event.ramp = end - event.sample;
            }
        }
        tracks
    }
    pub fn delivery_silence(&self) -> impl Iterator<Item = [usize; 2]> + '_ {
        self.low_end
            .silent
            .iter()
            .map(|p| p.map(|t| self.delivery_frame(t)))
    }

    pub fn new(m: &Manifest, path: &Path, name: &str) -> Result<Self> {
        Ok(Self {
            schema_version: 1,
            frames: m.frames,
            sample_rate: m.sample_rate,
            aux: vec![],
            solo_effects: false,
            replay_legacy_spatial_crossover: false,
            replay_legacy_lfe_crossover: false,
            tail_padding_samples: 0,
            fade_in_samples: 0,
            fade_out_samples: 0,
            name: name.into(),
            manifest: path.canonicalize()?,
            manifest_sha256: io::hash(path)?,
            method: METHODS[2].into(),
            front: FRONT,
            objects: vec![],
            spatial: vec![],
            chains: BTreeMap::new(),
            low_end: LowEnd {
                mode: "selective_send".into(),
                allpass_hz: None,
                allpass_q: None,
                ceiling_dbtp: None,
                highpass: 22.,
                lowpass: 80.,
                delay: 0,
                invert: false,
                trim_db: -6.,
                sends: vec![],
                synth: vec![],
                duck_source: None,
                duck_db: 4.,
                levels: vec![],
                silent: vec![],
            },
            mastering: Master {
                target: -18.5,
                ceiling: -1.2,
                limiter: false,
                max_reduction: 2.5,
                lookahead_ms: 5.,
                seed: 19800721,
                limiter_mode: None,
                release_ms: None,
                fast_release_ms: None,
                soft_clip_db: None,
                clip_threshold_db: None,
                clip_knee_db: None,
            },
            solo: None,
            muted: vec![],
            delta_audition: None,
        })
    }
    pub fn add(&mut self, m: &Manifest, k: &str, top: &str) -> Result<()> {
        check_source(m, k)?;
        self.objects.push(Object::new(k, top)?);
        let label = m.find(k)?.label.to_ascii_lowercase();
        if matches!(label.as_str(), "kick" | "bass" | "sub_synth")
            && !self.low_end.sends.iter().any(|s| s.stem_id == k)
        {
            self.low_end.sends.push(Send {
                stem_id: k.to_owned(),
                db: Some(if label == "kick" { -3. } else { -4. }),
                pre: false,
                crossover: None,
                crossover_mode: None,
                levels: vec![],
            })
        }
        Ok(())
    }
    pub fn resolve(&mut self, p: &Path, override_path: Option<&str>) -> Result<Manifest> {
        let manifest = override_path
            .map(PathBuf::from)
            .unwrap_or_else(|| io::parent(p).join(&self.manifest))
            .canonicalize()?;
        io::verify(&manifest, &self.manifest_sha256)?;
        let m = Manifest::from_path(&manifest)?;
        self.manifest = manifest;
        for a in &mut self.aux {
            if let AuxEffect::Convolution { ir, sha256, .. } = &mut a.effect {
                ensure!(
                    sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid IR digest"
                );
                let root = io::parent(&self.manifest);
                let packed = format!("ir/{sha256}.wav");
                let original = io::parent(p).join(&*ir);
                // Only the exact content-addressed path denotes a packed IR.
                // Editable projects can also store ordinary WAVs in frozen/ir.
                *ir = if *ir == Path::new("frozen").join(&packed)
                    || (override_path.is_some() && root.join(&packed).exists())
                {
                    io::inside(root, &packed)?
                } else {
                    original
                        .canonicalize()
                        .with_context(|| format!("missing IR {}", original.display()))?
                };
            }
        }
        self.validate(&m)?;
        Ok(m)
    }
    pub fn hash(&self) -> Result<String> {
        let mut s = self.clone();
        s.manifest.clear();
        for a in &mut s.aux {
            if let AuxEffect::Convolution { ir, .. } = &mut a.effect {
                ir.clear();
            }
        }
        io::identity(&s)
    }
    pub fn set_relative(&mut self, dest: &Path) -> Result<()> {
        self.manifest = io::rel(io::parent(dest), &self.manifest)?;
        for a in &mut self.aux {
            if let AuxEffect::Convolution { ir, .. } = &mut a.effect {
                *ir = io::rel(io::parent(dest), ir)?;
            }
        }
        Ok(())
    }
    pub fn keys(&self) -> Vec<String> {
        self.objects.iter().map(|o| o.stem_id.clone()).collect()
    }
    pub fn dsp_order(&self) -> Result<Vec<&str>> {
        let edges = self.chains.iter().flat_map(|(bus, chain)| {
            chain
                .iter()
                .filter_map(move |fx| fx.post_source().map(|k| (bus.as_str(), k)))
        });
        crate::routing::order(&self.objects, edges)
    }
    pub fn tracks(&self) -> Vec<Track> {
        let mut t: Vec<_> = self
            .front
            .iter()
            .zip(["Residual L", "Residual R"])
            .map(|(&position, name)| Track {
                name: name.into(),
                position,
                size: 0.,
                events: vec![],
            })
            .collect();
        for o in &self.objects {
            for (i, &position) in o.positions.iter().enumerate() {
                let part = o.components.get(i);
                let size = part.and_then(|c| c.size).unwrap_or(o.size);
                let pan = part.map(|c| &c.source_pan).or(o.source_pan.as_ref());
                let events = if let Some(pan) = pan.filter(|p| p.follow) {
                    pan.ramps
                        .iter()
                        .map(|v| Event {
                            sample: v.sample,
                            ramp: v.ramp,
                            position: [v.x, 1., 0.],
                            size,
                        })
                        .collect()
                } else {
                    let (moves, index) = if let Some(parts) = &o.spatial_motion {
                        (&parts[usize::from(i != 0)].moves, i.saturating_sub(1))
                    } else if let Some(c) = part {
                        (&c.moves, 0)
                    } else {
                        (&o.moves, i)
                    };
                    moves
                        .iter()
                        .map(|v| Event {
                            sample: v.sample,
                            ramp: v.ramp,
                            position: v.positions[index],
                            size: v.size,
                        })
                        .collect()
                };
                t.push(Track {
                    name: if o.topology == "direct_ambience" {
                        format!(
                            "{}:{}",
                            o.stem_id,
                            ["direct", "ambience L", "ambience R"][i]
                        )
                    } else if part.is_some() {
                        o.component_id(i)
                    } else {
                        format!(
                            "{} {}",
                            o.stem_id,
                            match (o.positions.len(), i) {
                                (2, 0) | (3, 1) => "L",
                                (2, 1) | (3, 2) => "R",
                                _ => "M",
                            }
                        )
                    },
                    position,
                    size,
                    events,
                });
            }
            if o.widen_mono() {
                for (side, x) in [("L", -0.8), ("R", 0.8)] {
                    t.push(Track {
                        name: format!("{} width {side}", o.stem_id),
                        position: [x, 1., 0.],
                        size: o.size,
                        events: vec![],
                    });
                }
            }
        }
        for group in &self.spatial {
            t.extend(group.tracks(self.frames, self.sample_rate));
        }
        for aux in &self.aux {
            for (i, position) in aux.positions().into_iter().enumerate() {
                let r = aux.returns.get(&(i + 1));
                t.push(Track {
                    name: format!("{} return {}", aux.id, i + 1),
                    position: r.map_or(position, |r| r.position),
                    size: r.map_or(0., |r| r.size),
                    events: r
                        .into_iter()
                        .flat_map(|r| &r.moves)
                        .map(|v| Event {
                            sample: v.sample,
                            ramp: v.ramp,
                            position: v.positions[0],
                            size: v.size,
                        })
                        .collect(),
                });
            }
        }
        t
    }
    pub fn validate(&self, m: &Manifest) -> Result<()> {
        ensure!(
            self.schema_version == 1
                && self.sample_rate == m.sample_rate
                && io::project_rate(self.sample_rate)
                && self.frames == m.frames
                && self.mix_frames() <= isize::MAX as usize / 8
                && !self.name.trim().is_empty()
                && METHODS.contains(&self.method.as_str()),
            "invalid scene version, shape or algorithm"
        );
        ensure!(
            self.front.iter().copied().all(shell)
                && self.front[0][0] <= 0.
                && self.front[1][0] >= 0.,
            "bad front anchors"
        );
        let fade_ok = |n, lo, hi| {
            n == 0
                || (io::ms_frames(lo, self.sample_rate)..=io::ms_frames(hi, self.sample_rate))
                    .contains(&n)
        };
        ensure!(
            fade_ok(self.fade_in_samples, 1., 5.)
                && fade_ok(self.fade_out_samples, 5., 50.)
                && self.fade_in_samples + self.fade_out_samples <= self.mix_frames(),
            "invalid or overlapping edge fades"
        );
        let keys = self.keys();
        m.disjoint(&keys)?;
        let mut buses = BTreeSet::from(["master", "lfe", "front"]);
        let mut parts = BTreeSet::new();
        let mut n = 2;
        for k in &keys {
            check_source(m, k)?;
            ensure!(buses.insert(k), "reserved object name {k}");
        }
        for o in &self.objects {
            if let Some(g) = &o.group {
                id(g)?;
                ensure!(
                    !keys.contains(g) && !["master", "lfe", "front"].contains(&g.as_str()),
                    "ambiguous group"
                );
                buses.insert(g);
            }
            if o.topology == "direct_ambience" {
                parts.insert(format!("{}:direct", o.stem_id));
                parts.insert(format!("{}:ambience", o.stem_id));
            }
            ensure!(
                o.spatial_gains
                    .is_none_or(|v| o.topology == "direct_ambience" && v.into_iter().all(level)),
                "invalid direct/ambience gains"
            );
            ensure!(
                o.spatial_motion.is_none()
                    || (o.topology == "direct_ambience" && o.moves.is_empty()),
                "conflicting spatial motion"
            );
            let split = o.topology == "directional_split";
            ensure!(
                if split {
                    (1..=MAX_COMPONENTS).contains(&o.components.len())
                        && o.positions.len() == o.components.len()
                        && o.moves.is_empty()
                } else {
                    o.components.is_empty() && o.positions.len() == width(&o.topology)?
                },
                "invalid topology or component count for {}",
                o.stem_id
            );
            ensure!(
                o.decorrelate
                    .is_none_or(|v| v > 0. && v <= 1. && o.components.is_empty()),
                "decorrelate requires a supported topology and strength in (0,1]"
            );
            n += o.positions.len() + if o.widen_mono() { 2 } else { 0 };
            ensure!(
                o.source_pan.is_some() == (o.topology == "directional_mono"),
                "source_pan required only for directional_mono"
            );
            ensure!((0.0..=1.).contains(&o.size), "invalid object size");
            if split {
                for (i, c) in o.components.iter().enumerate() {
                    parts.insert(o.component_id(i));
                    ensure!(level(c.gain_db), "invalid component gain");
                    o.validate_motion(Some(i), c.source_pan.initial_x, self.frames)?;
                }
            } else {
                let pan = m.find(&o.stem_id)?.metrics["pan"].as_f64().unwrap_or(0.);
                if o.spatial_motion.is_some() {
                    o.validate_motion(Some(0), 0., self.frames)?;
                    o.validate_motion(Some(1), pan, self.frames)?;
                } else {
                    o.validate_motion(None, pan, self.frames)?;
                }
            }
            ensure!(level(o.gain_db), "invalid gain");
            points(&o.levels, self.frames)?;
        }
        for (i, group) in self.spatial.iter().enumerate() {
            group.validate(self.frames, self.sample_rate)?;
            ensure!(
                group.stem.as_ref().is_none_or(|id| keys.contains(id)),
                "spatial extraction needs an active source stem"
            );
            ensure!(
                !buses.contains(group.name.as_str()) && parts.insert(group.name.clone()),
                "ambiguous spatial name"
            );
            ensure!(
                self.spatial[..i].iter().all(|prev| prev.stem != group.stem
                    || prev.start >= group.end
                    || prev.end <= group.start),
                "overlapping spatial selections on the same source"
            );
            for j in 0..group.targets.len() {
                ensure!(parts.insert(group.key(j)), "duplicate spatial target");
            }
            n += group.targets.len();
        }
        for bus in &self.aux {
            bus.validate(self, m)?;
            ensure!(
                !buses.contains(bus.id.as_str()) && parts.insert(bus.id.clone()),
                "ambiguous Aux id {}",
                bus.id
            );
            n += bus.positions().len();
        }
        ensure!(n <= 118, "{n} point objects exceed 118");
        for name in self.muted.iter().chain(&self.solo) {
            ensure!(
                (buses.contains(name.as_str()) || parts.contains(name)) && name != "master",
                "invalid audition path {name}"
            )
        }
        for (bus, chain) in &self.chains {
            ensure!(buses.contains(bus.as_str()), "unknown DSP bus {bus}");
            ensure!(
                !chain.iter().any(|f| f.debleed.is_some())
                    || self.objects.iter().any(|o| o.stem_id == *bus),
                "debleed requires object"
            );
            effects(bus, chain, m)?;
        }
        self.dsp_order()?;
        self.validate_buses(m, &keys)
    }
}

impl Object {
    fn validate_motion(&self, index: Option<usize>, pan: f64, frames: usize) -> Result<()> {
        let (positions, size, moves, source, flip) = match (index, &self.spatial_motion) {
            (Some(i), Some(parts)) => {
                let range = if i == 0 { 0..1 } else { 1..3 };
                let part = &parts[i];
                (
                    &self.positions[range],
                    self.size,
                    &part.moves,
                    None,
                    part.allow_lr_flip,
                )
            }
            (Some(i), None) => {
                let part = &self.components[i];
                (
                    &self.positions[i..=i],
                    part.size.unwrap_or(self.size),
                    &part.moves,
                    Some(&part.source_pan),
                    part.allow_lr_flip,
                )
            }
            (None, _) => (
                self.positions.as_slice(),
                self.size,
                &self.moves,
                self.source_pan.as_ref(),
                false,
            ),
        };
        let allow_lr_flip = self.allow_lr_flip || flip;
        let k = positions.len();
        if let Some(source) = source {
            source.validate(frames)?;
            ensure!(
                !source.follow || (moves.is_empty() && positions == [[source.initial_x, 1., 0.]]),
                "automatic source pan conflicts with manual placement"
            );
        }
        let geom = |p: &[Xyz], size: f64| -> Result<()> {
            ensure!(
                p.len() == k && p.iter().copied().all(shell) && (0.0..=1.).contains(&size),
                "invalid geometry for {}",
                self.stem_id
            );
            // A measured trajectory can naturally cross the centre even when
            // the energy balance of the entire stem favours one side.
            if !allow_lr_flip && !source.is_some_and(|p| p.follow) {
                let balance = if k == 1 {
                    p[0][0]
                } else {
                    let l = p[k - 2][0];
                    let r = p[k - 1][0];
                    ensure!(l <= r, "reversed pair");
                    l * (1. - pan) * 0.5 + r * (1. + pan) * 0.5
                };
                ensure!(
                    pan.abs() < 0.15 || balance * pan >= -1e-10,
                    "unapproved LR flip for {}",
                    self.stem_id
                )
            }
            Ok(())
        };
        geom(positions, size)?;
        let mut prev = positions;
        let mut end = 1;
        for v in moves {
            geom(&v.positions, v.size)?;
            ensure!(
                v.sample >= end
                    && v.requested < frames
                    && (v.requested as u128 + 255) / 512 == (v.sample / 512) as u128
                    && v.sample < frames
                    && v.ramp > 0
                    && v.ramp <= frames - v.sample
                    && v.sample.is_multiple_of(512)
                    && v.ramp.is_multiple_of(512),
                "invalid spatial ramp at {}",
                v.sample
            );
            for (&a, &b) in prev.iter().zip(&v.positions) {
                ensure!(clear(a, b), "motion enters listener exclusion zone");
                ensure!(
                    allow_lr_flip || a[0] * b[0] >= 0.,
                    "motion requires --allow-lr-flip"
                );
            }
            end = v.sample + v.ramp;
            prev = &v.positions;
        }
        Ok(())
    }
}
impl Scene {
    fn validate_buses(&self, m: &Manifest, keys: &[String]) -> Result<()> {
        let rate = m.sample_rate;
        let low = &self.low_end;
        ensure!(
            matches!(low.mode.as_str(), "selective_send" | "off")
                && low
                    .allpass_hz
                    .is_none_or(|v| v > 0. && v < rate as f64 / 2.)
                && low
                    .allpass_q
                    .is_none_or(|q| low.allpass_hz.is_some() && (0.05..=100.).contains(&q))
                && low.ceiling_dbtp.is_none_or(|v| (-90.0..=0.).contains(&v))
                && low.highpass > 0.
                && low.highpass < low.lowpass
                && (60.0..=100.).contains(&low.lowpass)
                && low.delay.unsigned_abs() < self.frames as u64
                && level(low.trim_db)
                && (0.0..=80.).contains(&low.duck_db),
            "invalid low_end"
        );
        ensure!(
            unique(low.sends.iter().map(|s| &s.stem_id)),
            "duplicate LFE send"
        );
        m.disjoint(
            &low.sends
                .iter()
                .map(|s| s.stem_id.clone())
                .collect::<Vec<_>>(),
        )?;
        points(&low.levels, self.frames)?;
        for s in &low.sends {
            check_source(m, &s.stem_id)?;
            ensure!(s.db.is_none_or(level), "send level");
            points(&s.levels, self.frames)?;
            ensure!(
                s.crossover_mode
                    .as_deref()
                    .is_none_or(|v| s.crossover.is_some()
                        && matches!(v, "subtractive" | "lr4_complementary" | "linear_phase")),
                "invalid crossover mode"
            );
            if let Some(hz) = s.crossover {
                ensure!(
                    !s.pre && keys.contains(&s.stem_id) && (20.0..=120.).contains(&hz),
                    "crossover requires post-DSP main path"
                )
            }
        }
        for g in &low.synth {
            check_source(m, &g.source)?;
            ensure!(
                matches!(
                    g.kind.as_str(),
                    "subharmonic" | "subharmonic_pll" | "hit" | "glide"
                ) && level(g.level_db)
                    && (20.0..=120.).contains(&g.hz)
                    && (20.0..=120.).contains(&g.end_hz)
                    && (0.01..=10.).contains(&g.duration)
                    && g.samples.iter().all(|&t| t < self.frames),
                "invalid LFE synthesis"
            );
        }
        if let Some(k) = &low.duck_source {
            m.find(k)?;
        }
        for &[a, b] in &low.silent {
            ensure!(a < b && b <= self.mix_frames(), "invalid silent interval")
        }
        let t = &self.mastering;
        if let Some(amount) = t.soft_clip_db {
            ensure!(
                t.limiter
                    && (0.01..=12.).contains(&amount)
                    && (-60.0..=0.).contains(&t.clip_threshold().unwrap())
                    && (0.0..=12.).contains(&t.clip_knee_db.unwrap_or(1.)),
                "invalid soft clip settings"
            );
        } else {
            ensure!(
                t.clip_threshold_db.is_none() && t.clip_knee_db.is_none(),
                "enable soft clipping first"
            );
        }
        ensure!(
            matches!(
                t.limiter_mode.as_deref(),
                None | Some("source_peak") | Some("render_aware_tp")
            ) && (t.limiter || t.limiter_mode.is_none()),
            "invalid limiter mode"
        );
        if t.render_aware() {
            let fast = t.fast_release_ms.unwrap_or(25.);
            let slow = t.release_ms.unwrap_or(160.);
            ensure!(
                (0.1..=2000.).contains(&fast) && (fast..=2000.).contains(&slow),
                "invalid limiter release times"
            );
        } else {
            ensure!(
                t.release_ms.is_none() && t.fast_release_ms.is_none(),
                "custom releases require render_aware_tp"
            );
        }
        ensure!(
            (-70.0..=0.).contains(&t.target)
                && (-48.0..=-1.).contains(&t.ceiling)
                && (0.0..=12.).contains(&t.max_reduction)
                && (0.1..=100.).contains(&t.lookahead_ms),
            "invalid mastering"
        );
        Ok(())
    }
    pub fn object(&mut self, k: &str) -> Result<&mut Object> {
        self.objects
            .iter_mut()
            .find(|o| o.stem_id == k)
            .with_context(|| format!("missing object {k}"))
    }
}
#[test]
fn geometry() {
    assert!(!clear([-1., 0., 0.], [1., 0., 0.]));
    assert!(clear([-1., 0.6, 0.], [1., 0.6, 0.]));
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelayTap {
    pub ms: Option<f64>,
    pub division: Option<String>,
    pub xyz: Xyz,
    #[serde(default)]
    pub gain_db: f64,
    pub highpass_hz: Option<f64>,
    pub lowpass_hz: Option<f64>,
}
impl DelayTap {
    pub fn beats(&self) -> Result<Option<f64>> {
        if let Some(v) = self.ms {
            ensure!(
                self.division.is_none() && v > 0. && v <= 60000.,
                "invalid delay time"
            );
            return Ok(None);
        }
        let notation = self.division.as_deref().context("provide ms or division")?;
        let (base, k) = notation
            .strip_suffix('D')
            .map_or((notation, 1.), |s| (s, 1.5));
        let n = base
            .strip_prefix("1/")
            .context("use 1/8 or 1/4D")?
            .parse::<usize>()?;
        ensure!(n.is_power_of_two() && n <= 64, "invalid beat division");
        Ok(Some(4. * k / n as f64))
    }
    pub fn validate(&self, grid: &[usize], rate: u32) -> Result<()> {
        ensure!(
            shell(self.xyz)
                && level(self.gain_db)
                && self
                    .highpass_hz
                    .is_none_or(|v| v > 0. && v < rate as f64 / 2.)
                && self
                    .lowpass_hz
                    .is_none_or(|v| v > self.highpass_hz.unwrap_or(0.) && v < rate as f64 / 2.),
            "invalid delay tap"
        );
        if self.beats()?.is_some() {
            ensure!(
                grid.len() >= 2 && grid.windows(2).all(|v| v[0] < v[1]),
                "beat delay requires an ordered grid"
            );
        }
        Ok(())
    }
}
