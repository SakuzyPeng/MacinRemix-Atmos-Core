//! Hann-windowed cross-power. Accumulate absolute energies before
//! normalisation so a mono cancellation is not hidden by a change of gain.
use crate::{Z, window};
use anyhow::{Result, ensure};
use mr_io::Audio;
use rustfft::FftPlanner;
use serde_json::{Value, json};
pub const NAMES: [&str; 5] = ["sub", "low", "low_mid", "mid", "high"];
pub fn index(f: f64) -> Option<usize> {
    let edges = [20., 80., 250., 1000., 6000., 20000.];
    (0..5).find(|&j| f >= edges[j] && f < edges[j + 1])
}
#[derive(Default, Clone, Copy)]
pub struct Power {
    pub left: f64,
    pub right: f64,
    pub cross: f64,
}
impl Power {
    fn add(&mut self, l: Z, r: Z) {
        self.left += l.norm_sqr();
        self.right += r.norm_sqr();
        self.cross += (l * r.conj()).re;
    }
}

/// Only keep the 25–80 Hz bins of each send. This allows pairwise checks
/// without retaining a full-length PCM copy for every route.
pub struct SendBand {
    windows: Vec<Vec<Z>>,
}

impl SendBand {
    pub fn measure(rate: u32, len: usize, sample: impl Fn(usize) -> f32) -> Result<Self> {
        ensure!(mr_io::project_rate(rate), "invalid LFE analysis rate");
        const N: usize = 16384;
        let mut windows = vec![];
        let span = N.min(len);
        if span < (rate as usize).div_ceil(10) {
            return Ok(Self { windows });
        }
        let w = window(span);
        let lo = (25 * N).div_ceil(rate as usize);
        let hi = 80 * N / rate as usize;
        let fft = FftPlanner::new().plan_fft_forward(N);
        let mut z = vec![Z::default(); N];
        // One-sided band energy corresponding to -100 dBFS RMS.
        let floor = 0.5e-10 * N as f64 * w.iter().map(|v| v * v).sum::<f64>();
        let last = len - span;
        for start in (0..last).step_by(N / 2).chain([last]) {
            mr_io::check()?;
            z.fill(Z::default());
            for j in 0..span {
                z[j].re = f64::from(sample(start + j)) * w[j];
            }
            fft.process(&mut z);
            let band = &z[lo..=hi];
            windows.push(if band.iter().map(|v| v.norm_sqr()).sum::<f64>() > floor {
                band.to_vec()
            } else {
                vec![]
            });
        }
        Ok(Self { windows })
    }

    /// Zero-lag correlation and the actual sum power relative to uncorrelated
    /// sources. Near-zero correlation alone says nothing about cancellation.
    pub fn compare(&self, other: &Self) -> Option<Value> {
        let mut p = Power::default();
        let mut common = 0;
        let mut sum = 0.;
        for (a, b) in self.windows.iter().zip(&other.windows) {
            if a.is_empty() || b.is_empty() {
                continue;
            }
            common += 1;
            for (&l, &r) in a.iter().zip(b) {
                p.add(l, r);
                sum += (l + r).norm_sqr();
            }
        }
        if common == 0 {
            return None;
        }
        let correlation = (p.cross / (p.left * p.right).sqrt()).clamp(-1., 1.);
        let ratio = sum / (p.left + p.right);
        Some(
            json!({"band_hz":[25,80],"common_windows":common,"correlation":correlation,
            "sum_delta_db":crate::db(ratio.sqrt()),"complete_cancellation":ratio == 0.}),
        )
    }
}

#[test]
fn send_correlation_separates_cancellation_from_unrelated_or_silent_audio() -> Result<()> {
    for rate in [44100, 48000] {
        let tone =
            |i: usize, hz: f64| (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() as f32;
        let measure = |f: &dyn Fn(usize) -> f32| SendBand::measure(rate, rate as usize, f);
        let a = measure(&|i| tone(i, 55.))?;
        assert!(a.compare(&measure(&|_| 0.)?).is_none());
        assert!(a.compare(&measure(&|i| tone(i, 1000.))?).is_none());
        let null = a.compare(&measure(&|i| -tone(i, 55.))?).unwrap();
        assert_eq!(null["complete_cancellation"], true);
        assert_eq!(null["sum_delta_db"], Value::Null);
        let mixed = a.compare(&measure(&|i| -tone(i, 55.) * 0.5)?).unwrap();
        assert!(mixed["correlation"].as_f64().unwrap() < -0.999);
        assert!((mixed["sum_delta_db"].as_f64().unwrap() + 6.9897).abs() < 0.001);
        let unrelated = a.compare(&measure(&|i| tone(i, 35.))?).unwrap();
        assert!(unrelated["sum_delta_db"].as_f64().unwrap().abs() < 0.01);
    }
    Ok(())
}
#[derive(Default)]
pub struct Stereo {
    pub bands: [Power; 5],
    pub thirds: [Power; 31],
}
impl Stereo {
    pub fn correlation(&self) -> Value {
        let floor = self.bands.iter().map(|b| b.left + b.right).sum::<f64>() * 1e-10;
        let mut v = json!({});
        for (label, b) in NAMES.iter().zip(self.bands) {
            v[*label] = if b.left.min(b.right) > floor.max(1e-16) {
                json!((b.cross / (b.left * b.right).sqrt()).clamp(-1., 1.))
            } else {
                Value::Null
            };
        }
        v
    }
    pub fn warnings(&self, path: &str) -> Vec<Value> {
        let v = self.correlation();
        ["sub", "low"]
            .into_iter()
            .filter(|&b| v[b].as_f64().is_some_and(|c| c < 0.2))
            .map(|b| {
                json!({
                "code":"low_end_phase_warning","renderer":path,
                "band":b,"correlation":v[b],"threshold":0.2
                })
            })
            .collect()
    }
}
pub fn stereo(a: &Audio) -> Result<Stereo> {
    ensure!(
        a.channels() == 2 && matches!(a.mask, None | Some(0 | 3)),
        "need stereo"
    );
    let n = 16384;
    let w = window(n);
    let fft = FftPlanner::new().plan_fft_forward(n);
    let mut out = Stereo::default();
    let mut l = vec![Z::default(); n];
    let mut r = l.clone();
    for end in (n / 2..a.frames() + n).step_by(n / 2) {
        mr_io::check()?;
        for (y, x) in [(&mut l, &a.data[0]), (&mut r, &a.data[1])] {
            y.fill(Z::default());
            for j in n.saturating_sub(end)..n - end.saturating_sub(a.frames()) {
                y[j].re = f64::from(x[end + j - n]) * w[j];
            }
            fft.process(y);
        }
        for k in 1..=n / 2 {
            let f = k as f64 * a.rate as f64 / n as f64;
            if let Some(i) = index(f) {
                out.bands[i].add(l[k], r[k]);
            }
            let t = (3. * (f / 1000.).log2()).round() as isize + 17;
            if let Some(b) = out.thirds.get_mut(t as usize) {
                b.add(l[k], r[k]);
            }
        }
    }
    Ok(out)
}
#[test]
fn anti_phase_low() -> Result<()> {
    let x: Vec<_> = (0..48000)
        .map(|i| (std::f64::consts::TAU * 55. * i as f64 / 48000.).sin() as f32)
        .collect();
    let mut a = Audio::new(vec![x.clone(), x.iter().map(|v| -v).collect()]);
    let b = stereo(&a)?;
    assert_eq!(b.correlation()["sub"], -1.);
    assert!(!b.warnings("test").is_empty());
    a.data[1] = x;
    assert!(stereo(&a)?.warnings("test").is_empty());
    a.data[1].fill(0.);
    assert!(stereo(&a)?.correlation()["sub"].is_null());
    Ok(())
}

impl Stereo {
    pub fn cancellation(&self) -> Vec<Value> {
        let total = self.thirds.iter().map(|v| v.left + v.right).sum::<f64>();
        self.thirds.iter().enumerate().filter_map(|(i,p)|{
 let sum=p.left+p.right;
 if sum<=1e-12_f64.max(total*1e-9){return None;}
 let ratio=(0.5+p.cross/sum).clamp(0.,1.);
 let loss=(ratio>0.).then(||-10.*ratio.log10());
 Some(json!({"center_hz":1000.*2f64.powf((i as f64-17.)/3.),"loss_db":loss,"null":ratio==0.,"warning":loss.is_none_or(|v|v>3.)}))
 }).collect()
    }
}
#[test]
fn fold_power() -> Result<()> {
    let l: Vec<_> = (0..48000).map(|i| (i as f32 * 0.13).sin()).collect();
    let mut a = Audio::new(vec![l; 2]);
    assert!(
        stereo(&a)?
            .cancellation()
            .iter()
            .all(|v| v["warning"] == false)
    );
    a.data[1].iter_mut().for_each(|x| *x = -*x);
    assert!(
        stereo(&a)?
            .cancellation()
            .iter()
            .any(|v| v["warning"] == true)
    );
    Ok(())
}

/// Energy and zero-lag correlation over the protected part of an Apollo stem.
/// Report absent bands as such, including a completely silent input channel.
pub fn protected_band(rate: u32, reference: &[f32], output: &[f32]) -> Result<Value> {
    ensure!(
        reference.len() == output.len() && !reference.is_empty(),
        "misaligned restoration"
    );
    if reference.iter().all(|&x| x == 0.) {
        ensure!(
            output.iter().all(|&x| x == 0.),
            "restoration changed digital silence"
        );
        return Ok(json!({"silent":true}));
    }
    const N: usize = 4096;
    // Padding a partial frame before applying a full Hann introduces a
    // step at the file boundary. High-only stems then look like they have
    // a low band whose level changes with the restored highs.
    let span = N.min(reference.len());
    if span < (rate as usize).div_ceil(200) {
        return Ok(json!({"silent":false,"correlation":null,"reason":"too_short"}));
    }
    let last = reference.len() - span;
    let w = window(span);
    let fft = FftPlanner::new().plan_fft_forward(N);
    let mut a = vec![Z::default(); N];
    let mut b = a.clone();
    let mut power = Power::default();
    let mut total = 0.;
    for start in (0..last).step_by(N / 2).chain([last]) {
        mr_io::check()?;
        for (y, x) in [(&mut a, reference), (&mut b, output)] {
            y.fill(Z::default());
            for j in 0..span {
                y[j].re = f64::from(x[start + j]) * w[j];
            }
            fft.process(y);
        }
        for k in 0..=N / 2 {
            total += a[k].norm_sqr();
            if (200 * N..=8000 * N).contains(&(k * rate as usize)) {
                power.add(a[k], b[k]);
            }
        }
    }
    let floor = total * 1e-7;
    let corr = if power.left > floor {
        let c = power.cross / (power.left * power.right).sqrt();
        ensure!(
            c > 0.9999 && (power.right / power.left - 1.).abs() < 0.01,
            "restoration changed protected 200 Hz–8 kHz band"
        );
        Some(c.min(1.))
    } else {
        ensure!(
            power.right <= 2. * floor,
            "unexpected energy in protected band"
        );
        None
    };
    Ok(json!({"silent":false,"correlation":corr}))
}

#[test]
fn protected_band_rejects_delay_gain_and_broken_silence() {
    let x = (0..8193)
        .map(|i| (i as f32 * 0.42).sin())
        .collect::<Vec<_>>();
    let mut shifted = x.clone();
    shifted.rotate_left(1);
    assert!(
        protected_band(48000, &x, &x).unwrap()["correlation"]
            .as_f64()
            .unwrap()
            > 0.99999
    );
    assert!(protected_band(48000, &x, &shifted).is_err());
    assert!(protected_band(48000, &x, &x.iter().map(|v| v * 0.9).collect::<Vec<_>>()).is_err());
    let zero = vec![0.; x.len()];
    assert!(protected_band(48000, &zero, &x).is_err());
    assert!(protected_band(48000, &x, &zero).is_err());
    assert_eq!(protected_band(48000, &zero, &zero).unwrap()["silent"], true);
}

#[test]
fn restored_highs_do_not_create_a_false_protected_band() -> Result<()> {
    for n in [1021, 4096, 65539] {
        let tone = |hz: f64| {
            (0..n)
                .map(|i| (std::f64::consts::TAU * hz * i as f64 / 48000.).cos() as f32)
                .collect::<Vec<_>>()
        };
        let reference = tone(16000.);
        let changed = tone(17500.);
        assert!(protected_band(48000, &reference, &changed)?["correlation"].is_null());
        assert!(protected_band(48000, &reference, &tone(1000.)).is_err());
    }
    Ok(())
}
