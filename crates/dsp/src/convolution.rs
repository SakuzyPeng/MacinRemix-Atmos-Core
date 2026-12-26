//! Uniform partitioned convolution. All outputs share the mono input's
//! spectrum history. One output corresponds to each IR channel in file order.
use anyhow::{Result, ensure};
use mr_io::Audio;
use rustfft::{FftPlanner, num_complex::Complex64 as Z};
const H: usize = 4096;
pub fn render(rate: u32, input: &[f32], ir: &Audio) -> Result<Vec<Vec<f32>>> {
    ir.valid()?;
    ensure!(
        ir.rate == rate && (1..=118).contains(&ir.channels()) && !input.is_empty(),
        "need project-rate IR and non-empty input"
    );
    let mut plan = FftPlanner::new();
    let fft = plan.plan_fft_forward(2 * H);
    let inv = plan.plan_fft_inverse(2 * H);
    let bins = |x: &[f32]| {
        let mut z = vec![Z::default(); 2 * H];
        for (c, s) in z.iter_mut().zip(x) {
            c.re = f64::from(*s);
        }
        fft.process(&mut z);
        z
    };
    // The requested duration includes any explicit padding. Later IR taps
    // cannot contribute to this output.
    let len = ir.frames().min(input.len());
    let blocks = len.div_ceil(H);
    let mut history = vec![vec![]; blocks];
    let kernels: Vec<Vec<_>> = ir
        .data
        .iter()
        .map(|x| x[..len].chunks(H).map(bins).collect())
        .collect();
    let mut y = vec![vec![0f32; input.len()]; ir.channels()];
    let mut sum = vec![Z::default(); 2 * H];
    for (i, chunk) in input.chunks(H).enumerate() {
        mr_io::check()?;
        history[i % blocks] = bins(chunk);
        for (lane, kernel) in y.iter_mut().zip(&kernels) {
            sum.fill(Z::default());
            for (j, h) in kernel.iter().take(i + 1).enumerate() {
                let delayed = &history[(i - j) % blocks];
                for ((v, x), k) in sum.iter_mut().zip(delayed).zip(h) {
                    *v += x * k;
                }
            }
            inv.process(&mut sum);
            for (v, z) in lane[i * H..].iter_mut().zip(&sum) {
                *v += (z.re / (2 * H) as f64) as f32;
            }
        }
    }
    Ok(y)
}
#[test]
fn partition_edges() -> Result<()> {
    let mut x = vec![0.; 3 * H + 17];
    x[0] = 1.;
    x[H + 1] = 0.25;
    let mut h = vec![0.; H + 5];
    h[13] = 0.3;
    h[H + 4] = -0.7;
    let mut ir = Audio::new(vec![h.clone(), vec![0.; h.len()]]);
    ir.data[1][0] = 1.;
    let y = render(48000, &x, &ir)?;
    for (i, &v) in y[0].iter().enumerate() {
        let ideal = h.get(i).copied().unwrap_or(0.)
            + 0.25 * h.get(i.wrapping_sub(H + 1)).copied().unwrap_or(0.);
        assert!((v - ideal).abs() < 1e-6 && (y[1][i] - x[i]).abs() < 1e-6);
    }
    ir.rate = 44100;
    assert!(render(48000, &x, &ir).is_err());
    Ok(())
}
