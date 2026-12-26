//! Topology-preserving state-variable EQ. Only the response coefficients
//! change with the controller; integrator states continue across samples.
use crate::process::{detector, filter};
use anyhow::{Result, ensure};
use mr_spec::scene::Effect;
use std::f64::consts::PI;

#[derive(Default)]
struct State {
    one: f64,
    two: f64,
}
impl State {
    fn sample(&mut self, x: f64, base: f64, q: f64, a: f64, kind: &str) -> f64 {
        let a2 = a * a;
        let k = 1. / q;
        let (g, d, m0, m1, m2) = match kind {
            "low_shelf" => (base / a.sqrt(), k, 1., k * (a - 1.), a2 - 1.),
            "high_shelf" => (base * a.sqrt(), k, a2, k * (1. - a) * a, 1. - a2),
            _ => (base, k / a, 1., k / a * (a2 - 1.), 0.),
        };
        let c = 1. / (1. + g * (g + d));
        let b = g * c;
        let h = x - self.two;
        let v1 = c * self.one + b * h;
        let v2 = self.two + b * self.one + g * b * h;
        self.one = 2. * v1 - self.one;
        self.two = 2. * v2 - self.two;
        m0 * x + m1 * v1 + m2 * v2
    }
}

pub fn dynamic(
    rate: u32,
    lanes: &mut [Vec<f32>],
    fx: &Effect,
    external: Option<&[Vec<f32>]>,
) -> Result<()> {
    let mut key = external.unwrap_or(lanes).to_owned();
    let frequencies = crate::process::curve(fx, "frequency", lanes[0].len());
    let ranges = crate::process::curve(fx, "max_range_db", lanes[0].len());
    for ch in &mut key {
        if frequencies.is_some() {
            crate::process::sweep(rate, ch, fx, "bandpass", fx.q, 0.)?;
        } else {
            filter(rate, ch, "bandpass", fx.frequency, fx.q, 0.)?;
        }
    }
    let env = detector(rate, &key, fx.attack_ms, fx.release_ms);
    ensure!(env.len() == lanes[0].len(), "side-chain length mismatch");
    let up = fx
        .direction
        .as_deref()
        .map_or(fx.gain_db > 0., |v| v == "up");
    let range = fx.max_range_db.unwrap_or(if fx.gain_db == 0. {
        6.
    } else {
        fx.gain_db.abs()
    });
    let mut db = 0.;
    let smooth = 1. - (-1f64 / (rate as f64 / 1000.)).exp();
    let amounts: Vec<_> = env
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            let range = ranges.as_ref().map_or(range, |v| v[i]);
            let diff = 20. * f64::from(v).max(1e-12).log10() - fx.threshold;
            let signed = if up { (-diff).max(0.) } else { -diff.max(0.) };
            let target = (signed * (1. - 1. / fx.ratio)).clamp(-range, range);
            db += smooth * (target - db);
            10f64.powf(db / 40.)
        })
        .collect();
    let g = (PI * fx.frequency / rate as f64).tan();
    for x in lanes {
        let mut state = State::default();
        for (i, (v, &a)) in x.iter_mut().zip(&amounts).enumerate() {
            let g = frequencies
                .as_ref()
                .map_or(g, |f| (PI * f[i] / rate as f64).tan());
            *v = state.sample(f64::from(*v), g, fx.q, a, &fx.filter) as f32;
        }
        ensure!(x.iter().all(|v| v.is_finite()), "non-finite SVF output");
    }
    Ok(())
}
