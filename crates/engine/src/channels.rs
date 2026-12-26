//! Only a scene can distinguish stereo pairs from adjacent mono objects.
use anyhow::{Result, ensure};
use mr_dsp::process::process;
use mr_spec::scene::{Effect, Scene};
use serde_json::{Value, json};
use std::f32::consts::FRAC_1_SQRT_2;

pub fn pairs(s: &Scene, bus: &str, n: usize) -> Vec<usize> {
    if bus != "master" {
        return (0..n / 2).map(|i| 2 * i).collect();
    }
    let mut first = 2;
    let mut indices = vec![0];
    for o in &s.objects {
        if o.topology == "stereo_pair" {
            indices.push(first);
        } else if o.topology == "direct_ambience" {
            indices.push(first + 1);
        }
        first += o.positions.len();
        if o.widen_mono() {
            indices.push(first);
            first += 2;
        }
    }
    indices
}

pub fn selection(s: &Scene, bus: &str, mode: &str, indices: &[usize]) -> Value {
    let names: Vec<_> = match bus {
        "master" => s.tracks().into_iter().map(|t| t.name).collect(),
        "front" => vec!["Residual L".to_owned(), "Residual R".to_owned()],
        _ => s
            .objects
            .iter()
            .filter(|o| o.stem_id == bus || o.group.as_deref() == Some(bus))
            .flat_map(|o| [format!("{} L", o.stem_id), format!("{} R", o.stem_id)])
            .collect(),
    };
    let (mut processed, mut skipped) = (vec![], vec![]);
    for (i, name) in names.into_iter().enumerate() {
        if indices
            .iter()
            .any(|&j| (i == j && mode != "right") || (i == j + 1 && mode != "left"))
        {
            processed.push(name);
        } else {
            skipped.push(name);
        }
    }
    json!({"mode":mode,"processed":processed,"skipped":skipped})
}

pub fn apply(
    rate: u32,
    a: &mut [Vec<f32>],
    fx: &Effect,
    side: Option<&[Vec<f32>]>,
    indices: &[usize],
) -> Result<()> {
    let mode = fx.channel_mode.as_deref().unwrap_or("stereo");
    if mode == "stereo" || fx.bypass {
        return process(rate, a, fx, side);
    }
    let sign = if mode == "side" { -1. } else { 1. };
    let mut selected = vec![];
    for &i in indices {
        ensure!(i + 1 < a.len(), "missing L/R pair");
        selected.push(match mode {
            "left" => a[i].clone(),
            "right" => a[i + 1].clone(),
            _ => a[i]
                .iter()
                .zip(&a[i + 1])
                .map(|(l, r)| (l + sign * r) * FRAC_1_SQRT_2)
                .collect(),
        });
    }
    process(rate, &mut selected, fx, side)?;
    for (&i, y) in indices.iter().zip(selected) {
        match mode {
            "left" => a[i] = y,
            "right" => a[i + 1] = y,
            _ => {
                let (left, right) = a.split_at_mut(i + 1);
                for ((l, r), v) in left[i].iter_mut().zip(&mut right[0]).zip(y) {
                    let delta = (v - (*l + sign * *r) * FRAC_1_SQRT_2) * FRAC_1_SQRT_2;
                    *l += delta;
                    *r += sign * delta;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn p1_bass_preserves_mid() {
    use std::f64::consts::TAU;
    let f:Effect=serde_json::from_value(json!({"kind":"bass-mono","filter":"peak","frequency":150.,"q":0.707,"gain_db":0.,"threshold":-20.,"ratio":3.,"attack_ms":5.,"release_ms":100.,"amount":4.,"linked":true,"bypass":false,"phase_mode":"linear","channel_mode":"side"})).unwrap();
    let low: Vec<f32> = (0..24000)
        .map(|i| (TAU * i as f64 * 32. / 48000.).sin() as f32)
        .collect();
    let mut a = vec![
        low.iter().map(|v| 0.2 + v).collect(),
        low.iter().map(|v| 0.2 - v).collect(),
        low.clone(),
    ];
    apply(48000, &mut a, &f, None, &[0]).unwrap();
    assert_eq!(a[2], low);
    for (&l, &r) in a[0][6000..18000].iter().zip(&a[1][6000..18000]) {
        assert!((l + r - 0.4).abs() < 1e-5 && (l - r).abs() < 0.01);
    }
}
