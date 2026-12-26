//! Aux inputs are tapped independently from detector signals. Process
//! wet returns before the master, never through the monitoring room.
use anyhow::Result;
use mr_dsp::process::envelope;
use mr_spec::{
    frozen::Manifest,
    scene::{AuxEffect, Scene, beat_grid},
};
pub(crate) struct Returns<'a> {
    scene: &'a Scene,
    inputs: Vec<Vec<f32>>,
    isolated: bool,
}
impl<'a> Returns<'a> {
    pub fn new(scene: &'a Scene) -> Self {
        let isolated = scene.aux.iter().any(|a| Some(&a.id) == scene.solo.as_ref());
        let inputs = scene
            .aux
            .iter()
            .map(|_| vec![0.; scene.mix_frames()])
            .collect();
        Self {
            scene,
            inputs,
            isolated,
        }
    }
    pub fn feed(&mut self, name: &str, pre: bool, x: &[Vec<f32>]) {
        if let Some(solo) = &self.scene.solo
            && !self.isolated
            && (!self.scene.solo_effects || (solo.contains(':') && name != solo))
        {
            return;
        }
        for (bus, input) in self.scene.aux.iter().zip(&mut self.inputs) {
            if let Some(t) = bus.sends.iter().find(|t| t.source == name && t.pre == pre) {
                let env = envelope(input.len(), Some(t.gain_db), &t.levels);
                for ch in x {
                    for ((v, y), g) in input.iter_mut().zip(ch).zip(&env) {
                        *v += y * (*g / x.len() as f32);
                    }
                }
            }
        }
    }
    pub fn render(self, m: &Manifest, out: &mut Vec<Vec<f32>>) -> Result<()> {
        if self.inputs.is_empty() {
            return Ok(());
        }
        if self.isolated {
            for x in &mut *out {
                x.fill(0.);
            }
        }
        let beats = beat_grid(m)?;
        for (bus, input) in self.scene.aux.iter().zip(self.inputs) {
            let audible = !self.scene.muted.contains(&bus.id)
                && self
                    .scene
                    .solo
                    .as_ref()
                    .is_none_or(|v| v == &bus.id || self.scene.solo_effects);
            if !audible {
                out.extend(bus.positions().iter().map(|_| vec![0.; input.len()]));
                continue;
            }
            let start = out.len();
            match &bus.effect {
                AuxEffect::Convolution { ir, sha256, .. } => {
                    let response = mr_io::Audio::read(ir)?;
                    mr_io::verify(ir, sha256)?;
                    out.extend(mr_dsp::convolution::render(
                        m.sample_rate,
                        &input,
                        &response,
                    )?);
                }
                AuxEffect::Fdn {
                    positions,
                    pre_delay_ms,
                    decay_ms,
                    diffusion,
                    damping,
                } => out.extend(mr_dsp::reverb::fdn(
                    m.sample_rate,
                    &input,
                    positions.len(),
                    *pre_delay_ms,
                    *decay_ms,
                    *diffusion,
                    *damping,
                )?),
                AuxEffect::Delay { taps } => {
                    for t in taps {
                        out.push(mr_dsp::delay::render(m.sample_rate, &input, t, &beats)?);
                    }
                }
            }
            for (&i, r) in &bus.returns {
                let x = &mut out[start + i - 1];
                for (v, g) in x.iter_mut().zip(envelope(input.len(), Some(0.), &r.levels)) {
                    *v *= g;
                }
            }
        }
        Ok(())
    }
}
