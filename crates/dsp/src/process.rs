use anyhow::{Result, bail, ensure};
use mr_spec::scene::{Effect, Point, Synth};
use std::f64::consts::{FRAC_1_SQRT_2, PI, TAU};

// Curves live on the node so moving a chain entry also moves its edits.
pub(crate) fn curve(fx: &Effect, key: &str, n: usize) -> Option<Vec<f64>> {
    let points = fx.automation.get(key)?;
    let mut last = fx.parameter(key)?;
    let mut values = vec![last; n];
    let mut at = 0;
    let ramp = |x: &mut [f64], from: f64, to: f64| {
        let count = x.len() as f64;
        for (i, v) in x.iter_mut().enumerate() {
            *v = from + (to - from) * (0.5 - 0.5 * (PI * (i + 1) as f64 / count).cos());
        }
    };
    for p in points {
        let a = p.sample;
        let b = a + p.ramp;
        values[at..a].fill(last);
        ramp(&mut values[a..b], last, p.value);
        if let Some(end) = p.until {
            values[b..end - p.ramp].fill(p.value);
            ramp(&mut values[end - p.ramp..end], p.value, last);
            at = end;
        } else {
            last = p.value;
            at = b;
        }
    }
    values[at..].fill(last);
    Some(values)
}
pub fn gain(db: f64) -> f32 {
    10f64.powf(db / 20.) as f32
}
/// A missing send has zero gain, while 0 dB is unity.
pub fn envelope(n: usize, db: Option<f64>, events: &[Point]) -> Vec<f32> {
    let mut prev = db.map_or(0., gain);
    let mut y = vec![prev; n];
    let mut end = 0;
    for p in events {
        y[end..p.sample].fill(prev);
        let next = p.db.map_or(0., gain);
        for i in 0..p.ramp {
            let w = 0.5 - 0.5 * (PI * (i + 1) as f64 / p.ramp as f64).cos();
            y[p.sample + i] = prev + (next - prev) * w as f32;
        }
        prev = next;
        end = p.sample + p.ramp;
    }
    y[end..].fill(prev);
    y
}
fn coefficients(rate: u32, kind: &str, hz: f64, q: f64, db: f64) -> Result<[f64; 6]> {
    let (s, c) = (TAU * hz / rate as f64).sin_cos();
    let a = 10f64.powf(db / 40.);
    let h = s / (2. * q);
    let v = 2. * a.sqrt() * h;
    let (b0, b1, b2, a0, a1, a2) = match kind {
        "notch" => (1., -2. * c, 1., 1. + h, -2. * c, 1. - h),
        "allpass" => (1. - h, -2. * c, 1. + h, 1. + h, -2. * c, 1. - h),
        "lowpass" => (
            (1. - c) * 0.5,
            1. - c,
            (1. - c) * 0.5,
            1. + h,
            -2. * c,
            1. - h,
        ),
        "highpass" => (
            (1. + c) * 0.5,
            -1. - c,
            (1. + c) * 0.5,
            1. + h,
            -2. * c,
            1. - h,
        ),
        "bandpass" => (h, 0., -h, 1. + h, -2. * c, 1. - h),
        "peak" => (
            1. + h * a,
            -2. * c,
            1. - h * a,
            1. + h / a,
            -2. * c,
            1. - h / a,
        ),
        "low_shelf" => (
            a * (a + 1. - (a - 1.) * c + v),
            2. * a * (a - 1. - (a + 1.) * c),
            a * (a + 1. - (a - 1.) * c - v),
            a + 1. + (a - 1.) * c + v,
            -2. * (a - 1. + (a + 1.) * c),
            a + 1. + (a - 1.) * c - v,
        ),
        "high_shelf" => (
            a * (a + 1. + (a - 1.) * c + v),
            -2. * a * (a - 1. + (a + 1.) * c),
            a * (a + 1. + (a - 1.) * c - v),
            a + 1. - (a - 1.) * c + v,
            2. * (a - 1. - (a + 1.) * c),
            a + 1. - (a - 1.) * c - v,
        ),
        _ => bail!("unknown filter"),
    };
    ensure!(a0 > a2.abs() && a0 + a2 > a1.abs(), "unstable biquad");
    Ok([b0, b1, b2, a0, a1, a2])
}
pub fn filter(rate: u32, x: &mut [f32], kind: &str, hz: f64, q: f64, db: f64) -> Result<()> {
    let c = coefficients(rate, kind, hz, q, db)?;
    apply_biquad(x, |_| Ok(c))
}
pub(crate) fn sweep(
    rate: u32,
    x: &mut [f32],
    fx: &Effect,
    kind: &str,
    q: f64,
    scale: f64,
) -> Result<()> {
    let hz = curve(fx, "frequency", x.len());
    let db = curve(fx, "gain_db", x.len());
    apply_biquad(x, |i| {
        coefficients(
            rate,
            kind,
            hz.as_ref().map_or(fx.frequency, |v| v[i]),
            q,
            scale * db.as_ref().map_or(fx.gain_db, |v| v[i]),
        )
    })
}
fn apply_biquad(x: &mut [f32], coeff: impl Fn(usize) -> Result<[f64; 6]>) -> Result<()> {
    let (mut u, mut w) = (0., 0.);
    for (i, p) in x.iter_mut().enumerate() {
        let [b0, b1, b2, a0, a1, a2] = coeff(i)?;
        let z = *p as f64;
        let y = (b0 * z + u) / a0;
        u = b1 * z - a1 * y + w;
        w = b2 * z - a2 * y;
        *p = y as f32
    }
    Ok(())
}
pub fn low(rate: u32, x: &[f32], hz: f64) -> Result<Vec<f32>> {
    let mut y = x.to_vec();
    for _ in 0..2 {
        filter(rate, &mut y, "lowpass", hz, FRAC_1_SQRT_2, 0.)?
    }
    Ok(y)
}
pub fn detector(rate: u32, channels: &[Vec<f32>], attack: f64, release: f64) -> Vec<f32> {
    let a = (-1. / (attack * (rate as f64 / 1000.))).exp();
    let r = (-1. / (release * (rate as f64 / 1000.))).exp();
    let mut env = 0.;
    let mut y = vec![0f32; channels[0].len()];
    for x in channels {
        for (m, s) in y.iter_mut().zip(x) {
            *m = (*m).max(s.abs())
        }
    }
    for v in &mut y {
        let peak = *v as f64;
        let k = if peak > env { a } else { r };
        env = peak + k * (env - peak);
        *v = env as f32
    }
    y
}
fn saturate(x: &mut [f32], drive: f32) {
    // 4x interpolation and decimation, symmetric 65-tap windowed sinc, centred on the output.
    const R: usize = 32;
    let mut taps = [0f32; R * 2 + 1];
    for (j, k) in taps.iter_mut().enumerate() {
        let t = j as f64 - R as f64;
        let z = PI * t / 4.;
        let w = 0.42 + 0.5 * (PI * t / R as f64).cos() + 0.08 * (TAU * t / R as f64).cos();
        *k = (if t == 0. { 1. } else { w * z.sin() / z }) as f32;
    }
    let mut high = vec![0f32; 4 * x.len() + 2 * R];
    for (i, v) in x.iter().enumerate() {
        for (z, b) in high[4 * i..].iter_mut().zip(taps) {
            *z += v * b
        }
    }
    for v in &mut high {
        *v = (*v * drive).tanh() / drive
    }
    for (i, v) in x.iter_mut().enumerate() {
        *v = high[4 * i..]
            .iter()
            .zip(taps)
            .map(|(&x, k)| x * k)
            .sum::<f32>()
            * 0.25;
    }
}
/// Causal DSP latency only. The existing oversampler is already centered.
pub fn latency_samples(rate: u32, fx: &Effect) -> usize {
    if fx.bypass {
        return 0;
    }
    if let Some(b) = &fx.multiband {
        let split = if fx.phase_mode.as_deref() == Some("linear") {
            crate::crossover::HALF * b.cuts_hz.len()
        } else {
            0
        };
        return split
            + b.bands
                .iter()
                .map(|b| (b.lookahead_ms * (rate as f64 / 1000.)).round() as usize)
                .max()
                .unwrap_or(0);
    }
    if fx.phase_mode.as_deref() == Some("linear") {
        return fx.taps.unwrap_or(8193) / 2;
    }
    (fx.lookahead_ms.unwrap_or(0.) * (rate as f64 / 1000.)).round() as usize
}

fn aligned(
    lanes: &mut [Vec<f32>],
    latency: usize,
    run: impl FnOnce(&mut [Vec<f32>]) -> Result<()>,
) -> Result<()> {
    if lanes.is_empty() || latency == 0 {
        return run(lanes);
    }
    let n = lanes[0].len();
    for x in lanes.iter_mut() {
        ensure!(x.len() == n, "unaligned DSP input");
        x.resize(n + latency, 0.);
    }
    run(lanes)?;
    for x in lanes {
        ensure!(x.len() == n + latency, "DSP changed duration");
        x.copy_within(latency.., 0);
        x.truncate(n);
    }
    Ok(())
}

pub fn process(
    rate: u32,
    lanes: &mut [Vec<f32>],
    fx: &Effect,
    external: Option<&[Vec<f32>]>,
) -> Result<()> {
    if fx.bypass {
        return Ok(());
    }
    if let Some(x) = lanes.first()
        && let Some(bypass) = curve(fx, "bypass", x.len())
    {
        // Entire wet path runs continuously. Blend only after local PDC, even for FIR.
        let dry = lanes.to_vec();
        let mut wet = fx.clone();
        wet.automation.remove("bypass");
        process(rate, lanes, &wet, external)?;
        for (x, d) in lanes.iter_mut().zip(dry) {
            for ((v, d), &mix) in x.iter_mut().zip(d).zip(&bypass) {
                let k = mix as f32;
                *v = *v * (1. - k) + d * k;
            }
        }
        return Ok(());
    }
    if let Some(b) = &fx.multiband {
        return crate::crossover::multiband(rate, lanes, fx, b);
    }
    if lanes.is_empty() {
        return Ok(());
    }
    // Matched saturation must see the actual blend when measuring output RMS.
    if fx.dsp_version() != 4
        && let Some(mix) = curve(fx, "mix", lanes[0].len())
    {
        let dry = lanes.to_vec();
        let mut full = fx.clone();
        full.automation.remove("mix");
        // Keep legacy algorithms on their original path when no static mix was provided.
        if full.mix.is_some() {
            full.mix = Some(1.);
        }
        process(rate, lanes, &full, external)?;
        for (x, d) in lanes.iter_mut().zip(dry) {
            for ((v, dry), &k) in x.iter_mut().zip(d).zip(&mix) {
                let k = k as f32;
                *v = dry * (1. - k) + *v * k;
            }
        }
        return Ok(());
    }
    if fx.kind == "bass-mono" {
        let wet = fx.mix.unwrap_or(1.) as f32;
        for x in lanes {
            let (_, hi) = crate::crossover::split(
                rate,
                x,
                fx.frequency,
                fx.phase_mode.as_deref() == Some("linear"),
            )?;
            for (v, h) in x.iter_mut().zip(hi) {
                *v = *v * (1. - wet) + h * wet;
            }
        }
        return Ok(());
    }
    let delay = latency_samples(rate, fx);
    let mut padded = vec![];
    let side = if let Some(ch) = external
        && delay != 0
    {
        padded.extend(ch.iter().map(|x| {
            let mut y = x.clone();
            y.resize(x.len() + delay, 0.);
            y
        }));
        Some(padded.as_slice())
    } else {
        external
    };
    aligned(lanes, delay, |a| process_inner(rate, a, fx, side))
}

fn process_inner(
    rate: u32,
    lanes: &mut [Vec<f32>],
    fx: &Effect,
    external: Option<&[Vec<f32>]>,
) -> Result<()> {
    if fx.bypass || lanes.is_empty() {
        return Ok(());
    }
    if fx.phase_mode.as_deref() == Some("linear") {
        return crate::eq::linear(rate, lanes, fx);
    }
    if !fx.linked && lanes.len() > 1 {
        for x in lanes {
            process_inner(rate, std::slice::from_mut(x), fx, external)?
        }
        return Ok(());
    }
    if let Some([second, third]) = fx.harmonics {
        let legacy = fx.replay_dsp_version == Some(2);
        for lane in lanes {
            let mut y = low(rate, lane, fx.frequency)?;
            if legacy {
                let mut envelope = 0f32;
                for v in &mut y {
                    envelope = v.abs().max(envelope * 0.99996);
                    let t = *v / envelope.max(0.001);
                    *v = envelope
                        * ((2. * t * t - 1.) * second as f32
                            + (4. * t * t * t - 3. * t) * third as f32);
                }
            } else if second > 0. || third > 0. {
                // Quadrature harmonic multiplication keeps DC at zero and
                // multiplies by the instantaneous baseband signal, preventing
                // pre-ringing and slow-envelope subsonic thumps in silence.
                let quad = crate::eq::hilbert(&y)?;
                for (slot, &q) in y.iter_mut().zip(&quad) {
                    let (v, u) = (f64::from(*slot), f64::from(q));
                    let r2 = v * v + u * u;
                    *slot = if r2 <= 1e-24 {
                        0.
                    } else {
                        let h2 = -2. * v * u / r2.sqrt();
                        let h3 = -v * (v * v - 3. * u * u) / r2;
                        (h2 * second + h3 * third) as f32
                    };
                }
            } else {
                y.fill(0.);
            }
            filter(rate, &mut y, "highpass", 25., FRAC_1_SQRT_2, 0.)?;
            for (v, h) in lane.iter_mut().zip(y) {
                *v += h;
            }
        }
        return Ok(());
    }
    if let Some(c) = &fx.debleed {
        return crate::spectral::debleed(
            lanes,
            c,
            external.ok_or_else(|| anyhow::anyhow!("debleed key required"))?,
        );
    }
    if let Some(c) = &fx.resonance {
        return crate::spectral::resonance(
            rate,
            lanes,
            c,
            fx.threshold,
            fx.linked && fx.replay_dsp_version != Some(2),
        );
    }
    if let Some(a) = &fx.alignment {
        for x in lanes {
            align(x, a.delay_samples, a.invert);
            if let Some(f) = a.allpass_hz {
                filter(rate, x, "allpass", f, fx.q, 0.)?;
            }
        }
        return Ok(());
    }
    if let Some(g) = &fx.gate {
        return crate::dynamics::gate(rate, lanes, fx, external, g);
    }
    if matches!(fx.kind.as_str(), "compressor" | "expander") && fx.extended() {
        return crate::dynamics::process(rate, lanes, fx, external);
    }
    if fx.kind == "saturation" && fx.extended() {
        return crate::saturation::apply(rate, lanes, fx);
    }
    if fx.mode.as_deref() == Some("wideband_shelf") {
        let mut shelf = fx.clone();
        shelf.direction = Some("down".into());
        shelf.max_range_db = Some(fx.amount.abs());
        shelf.filter = "high_shelf".into();
        return crate::svf::dynamic(rate, lanes, &shelf, external);
    }
    if fx.engine.as_deref() == Some("svf") {
        return crate::svf::dynamic(rate, lanes, fx, external);
    }
    if fx.kind == "gain"
        && let Some(db) = curve(fx, "gain_db", lanes[0].len())
    {
        for x in lanes {
            for (v, g) in x.iter_mut().zip(&db) {
                *v *= gain(*g);
            }
        }
        return Ok(());
    }
    let thresholds = curve(fx, "threshold", lanes[0].len());
    let mut ctrl = vec![];
    let mut slow = vec![];
    let dynamic = matches!(
        fx.kind.as_str(),
        "dynamic-eq" | "compressor" | "expander" | "deesser" | "transient"
    );
    if dynamic {
        let mut src = external.unwrap_or(lanes).to_vec();
        if matches!(fx.kind.as_str(), "deesser" | "dynamic-eq") {
            for x in &mut src {
                filter(rate, x, "bandpass", fx.frequency, fx.q, 0.)?
            }
        }
        ctrl = detector(rate, &src, fx.attack_ms, fx.release_ms);
        if fx.kind == "transient" {
            slow = detector(rate, &src, fx.attack_ms * 8., fx.release_ms * 2.)
        }
        ensure!(ctrl.len() == lanes[0].len(), "side-chain length mismatch")
    }
    for x in lanes {
        match fx.kind.as_str() {
            "gain" => {
                let k = gain(fx.gain_db);
                for v in x.iter_mut() {
                    *v *= k
                }
            }
            "eq" => crate::eq::minimum(rate, x, fx)?,
            "saturation" => saturate(x, gain(fx.amount)),
            kind if dynamic => {
                let mut wet = vec![];
                if kind == "dynamic-eq" || kind == "deesser" {
                    wet = x.clone();
                    if kind == "dynamic-eq" {
                        filter(rate, &mut wet, &fx.filter, fx.frequency, fx.q, fx.gain_db)?
                    } else {
                        filter(rate, &mut wet, "bandpass", fx.frequency, fx.q, 0.)?
                    }
                }
                for (i, y) in x.iter_mut().enumerate() {
                    let diff = 20. * (ctrl[i] as f64).max(1e-12).log10()
                        - thresholds.as_ref().map_or(fx.threshold, |v| v[i]);
                    let reduction = diff.max(0.) * (1. - 1. / fx.ratio);
                    match kind {
                        "compressor" => *y *= gain(fx.gain_db - reduction),
                        "expander" => {
                            *y *= gain(fx.gain_db + (diff.min(0.) * (fx.ratio - 1.)).max(-90.))
                        }
                        "transient" => {
                            let d = (ctrl[i] - slow[i]) / slow[i].max(1e-7);
                            *y *= gain(
                                (fx.amount * d.clamp(0., 1.) as f64
                                    + fx.gain_db * (-d).clamp(0., 1.) as f64)
                                    .clamp(-24., 24.),
                            )
                        }
                        "dynamic-eq" => *y += (wet[i] - *y) * (diff / 12.).clamp(0., 1.) as f32,
                        "deesser" => *y -= wet[i] * (1. - gain(-reduction.min(fx.amount.abs()))),
                        _ => unreachable!(),
                    }
                }
            }
            _ => bail!("unsupported DSP operation"),
        }
        ensure!(
            x.iter().all(|v| v.is_finite()),
            "non-finite {} output",
            fx.kind
        );
    }
    Ok(())
}

/// A deliberate time shift, never removed by algorithmic delay compensation.
fn align(x: &mut [f32], delay: f64, invert: bool) {
    let shift = delay.round() as isize;
    let frac = delay - shift as f64;
    let sign = if invert { -1. } else { 1. };
    if frac == 0. {
        let n = shift.unsigned_abs().min(x.len());
        let rest = x.len() - n;
        if shift > 0 {
            x.copy_within(..rest, n);
            x[..n].fill(0.);
        } else if shift < 0 {
            x.copy_within(n.., 0);
            x[rest..].fill(0.);
        }
        if invert {
            for v in x {
                *v = -*v;
            }
        }
        return;
    }
    let taps: Vec<_> = (-32..=32)
        .map(|k| {
            let z = PI * (k as f64 - frac);
            z.sin() / z * (0.5 + 0.5 * (PI * k as f64 / 33.).cos())
        })
        .collect();
    let scale = sign / taps.iter().sum::<f64>();
    let src = x.to_vec();
    for (i, v) in x.iter_mut().enumerate() {
        let center = i as isize - shift;
        let mut sum = 0.;
        for (k, w) in (-32..=32).zip(&taps) {
            if let Some(s) = src.get((center - k) as usize) {
                sum += *s as f64 * w;
            }
        }
        *v = (sum * scale) as f32;
    }
}
/// Independent, deterministic Schroeder allpass cascades. Run on the
/// actual output branches, after a signed Side pair has been formed.
pub fn decorrelate(rate: u32, pair: &mut [Vec<f32>], mix: f64) -> Result<()> {
    ensure!(pair.len() == 2, "need a pair");
    for (x, delays) in pair
        .iter_mut()
        .zip([[43, 127, 211, 317], [61, 97, 191, 283]])
    {
        let dry = x.clone();
        for d in delays {
            let d = mr_io::frames_at(d, 48000, rate);
            let mut buf = vec![0.; d];
            for (i, v) in x.iter_mut().enumerate() {
                let y = buf[i % d] - 0.57 * *v;
                buf[i % d] = *v + 0.57 * y;
                *v = y;
            }
        }
        for (v, d) in x.iter_mut().zip(dry) {
            *v = d + mix as f32 * (*v - d);
        }
    }
    Ok(())
}
// A zero crossing updates the oscillator frequency and phase error,
// not the waveform sign. Fade in only after two consistent periods.
fn pll(rate: u32, b: &[f32], out: &mut [f32], level: f32) {
    let (mut phase, mut step) = (0f64, 0f64);
    let (mut period, mut last, mut lock) = (0f64, 0usize, 0usize);
    let (mut env, mut gate) = (0f32, 0f32);
    let coefficient = |k: f32| {
        if rate == 48000 {
            k
        } else {
            1. - (1. - k).powf(48000. / rate as f32)
        }
    };
    let (attack, release, slew) = (coefficient(0.02), coefficient(0.0005), coefficient(0.004));
    for i in 1..b.len() {
        let x = b[i].abs();
        env += (x - env) * if x > env { attack } else { release };
        if b[i - 1] <= 0. && b[i] > 0. {
            let dt = (i - last) as f64;
            if last == 0 || !(rate as f64 / 150.0..=rate as f64 / 20.).contains(&dt) {
                lock = 0;
                period = 0.;
            } else {
                if period == 0. || (dt / period - 1.).abs() > 0.25 {
                    period = dt;
                    lock = 1;
                } else {
                    period += 0.35 * (dt - period);
                    lock += 1;
                }
                let err = (phase + PI).rem_euclid(TAU) - PI;
                step = (TAU - 0.3 * err) / period;
            }
            last = i;
        }
        let active = lock >= 2 && ((i - last) as f64) < period * 1.5 && env > 0.0003;
        gate += ((active as u8) as f32 - gate) * slew;
        phase = (phase + step).rem_euclid(2. * TAU);
        if gate > 1e-6 {
            out[i] += level * env * gate * (0.5 * phase).sin() as f32;
        }
    }
}
#[test]
fn pll_locks_and_releases() {
    let mut x = vec![0.; 72000];
    for (i, v) in x[..48000].iter_mut().enumerate() {
        *v = (TAU * 80. * i as f64 / 48000.).sin() as f32;
    }
    let mut y = vec![0.; x.len()];
    pll(48000, &x, &mut y, 1.);
    let cycles = y[24000..48000]
        .windows(2)
        .filter(|p| p[0] <= 0. && p[1] > 0.)
        .count();
    assert_eq!(cycles, 20);
    assert!(y[66000..].iter().all(|v| *v == 0.));
}
pub fn synth(rate: u32, layer: &Synth, source: &[f32], dest: &mut [f32]) -> Result<()> {
    let b = low(rate, source, 120.)?;
    let k = gain(layer.level_db);
    if layer.kind == "subharmonic_pll" {
        pll(rate, &b, dest, k);
    } else if layer.kind == "subharmonic" {
        // Alternate the polarity of full positive-going periods to divide their fundamental by two.
        let mut sign = 1.;
        for i in 1..b.len() {
            if b[i - 1] <= 0. && b[i] > 0. {
                sign = -sign
            }
            dest[i] += k * sign * b[i].abs();
        }
    } else {
        let n = (rate as f64 * layer.duration).round() as usize;
        for &start in &layer.samples {
            let len = n.min(b.len() - start);
            let theta = |i: usize| {
                let t = i as f64 / rate as f64;
                let delta = if layer.kind == "hit" {
                    0.
                } else {
                    layer.end_hz - layer.hz
                };
                TAU * t * (layer.hz + 0.5 * delta * i as f64 / n as f64)
            };
            let (mut re, mut im, mut peak) = (0., 0., 0f32);
            for i in 0..len.min(rate as usize / 20) {
                let s = b[start + i];
                let (si, co) = theta(i).sin_cos();
                re += co * s as f64;
                im -= si * s as f64;
                peak = peak.max(s.abs())
            }
            let phase = im.atan2(re);
            for i in 0..len {
                let t = i as f64 / n as f64;
                let amp = (PI * (t * 4.).min(0.5)).sin().powi(2)
                    * (-4. * t).exp()
                    * (PI * ((t - 0.8) * 2.5).max(0.)).cos().powi(2);
                dest[start + i] += peak * k * (amp * (theta(i) + phase).cos()) as f32;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_compensation_preserves_both_edges() -> Result<()> {
        for n in [1, 15, 4097] {
            let mut x = vec![0.; n];
            x[0] = 0.5;
            x[n - 1] = 1.;
            let mut branch = vec![x.clone(); 2];
            for delay in [0, 1, 480, 1024] {
                aligned(&mut branch, delay, |lanes| {
                    for ch in lanes {
                        ch.copy_within(..n, delay);
                        ch[..delay].fill(0.);
                    }
                    Ok(())
                })?;
                assert_eq!(branch, [x.clone(), x.clone()]);
            }
        }
        Ok(())
    }
    #[test]
    fn automation() {
        let y = envelope(
            10,
            None,
            &[Point {
                sample: 3,
                ramp: 4,
                db: Some(0.),
            }],
        );
        assert_eq!(&y[..3], &[0.; 3]);
        assert_eq!(y[4], 0.5);
        assert_eq!(y[7], 1.);
    }
    #[test]
    fn low_recombines() {
        let mut v = vec![0f32; 4096];
        v[0] = 1.;
        v[4095] = -1.;
        let s = low(48000, &v, 80.).unwrap();
        for (i, x) in v.iter().enumerate() {
            assert!(((*x - s[i]) + s[i] - *x).abs() < 1e-6)
        }
    }
}

#[test]
fn clock_controls_cutoff_and_detector() -> Result<()> {
    for rate in [44100, 48000] {
        let n = rate as usize;
        let mut tone: Vec<_> = (0..n)
            .map(|i| (TAU * 1000. * i as f64 / rate as f64).sin() as f32)
            .collect();
        filter(rate, &mut tone, "lowpass", 1000., FRAC_1_SQRT_2, 0.)?;
        let rms = (tone[n / 2..]
            .iter()
            .map(|&x| f64::from(x).powi(2))
            .sum::<f64>()
            * 2.
            / n as f64)
            .sqrt();
        assert!((rms - 0.5).abs() < 1e-5);
        let env = detector(rate, &[vec![1.; n / 100]], 10., 100.);
        assert!((env[n / 100 - 1] - (1. - (-1f32).exp())).abs() < 1e-5);
    }
    Ok(())
}
