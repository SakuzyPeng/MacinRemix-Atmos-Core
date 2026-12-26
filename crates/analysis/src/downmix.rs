use anyhow::{Result, ensure};
use mr_io::Audio;
use std::f32::consts::FRAC_1_SQRT_2 as K;

pub const INPUT: [&str; 12] = [
    "L", "R", "C", "LFE", "Lb", "Rb", "Ls", "Rs", "Ltf", "Rtf", "Ltr", "Rtr",
];
pub const VERSION: &str = "mremix-714-v1";
pub type Row = [f32; 12];
/// 7.1.4 collapse is project-specific. The 3/2 -> 2/0 part follows
/// ITU-R BS.775-4 Annex 4 Table 2. Mono is the arithmetic L/R mean.
pub fn matrix(layout: &str) -> Result<Vec<Row>> {
    let mut rows = [[0.; 12]; 6];
    for side in 0..2 {
        rows[side][side] = 1.;
        rows[side][8 + side] = K;
        for start in [4, 6, 10] {
            rows[4 + side][start + side] = K;
        }
    }
    rows[2][2] = 1.;
    rows[3][3] = 1.;
    if layout == "5.1" {
        return Ok(rows.to_vec());
    }
    let pair: [Row; 2] = std::array::from_fn(|s| {
        std::array::from_fn(|i| rows[s][i] + K * (rows[2][i] + rows[4 + s][i]))
    });
    match layout {
        "2.0" => Ok(pair.to_vec()),
        "mono" => Ok(vec![std::array::from_fn(|i| {
            (pair[0][i] + pair[1][i]) * 0.5
        })]),
        _ => anyhow::bail!("unknown downmix"),
    }
}
pub fn apply(a: &Audio, layout: &str) -> Result<Audio> {
    a.valid()?;
    ensure!(
        a.channels() == 12 && a.mask == Some(0x2d63f) && a.rate == mr_io::RATE,
        "expected ordered 48 kHz 7.1.4"
    );
    let mut out = vec![];
    for row in matrix(layout)? {
        let mut y = vec![0.; a.frames()];
        for (x, g) in a.data.iter().zip(row) {
            if g != 0. {
                for (v, s) in y.iter_mut().zip(x) {
                    *v += s * g;
                }
            }
        }
        out.push(y);
    }
    let mut y = Audio::new(out);
    y.mask = Some(match layout {
        "5.1" => 0x60f,
        "2.0" => 3,
        _ => 4,
    });
    Ok(y)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downmix_columns() -> Result<()> {
        let mut a = Audio::new(vec![vec![0.; 32000]; 12]);
        assert!(apply(&a, "5.1").is_err());
        a.mask = Some(0x2d63f);
        for (i, ch) in a.data.iter_mut().enumerate() {
            ch[i] = 1.;
        }
        let five = apply(&a, "5.1")?;
        let stereo = apply(&a, "2.0")?;
        let mono = apply(&a, "mono")?;
        for side in 0..2 {
            for i in 0..12 {
                let expected = if i == side {
                    1.
                } else if i == 2 || i == 8 + side {
                    K
                } else if [4 + side, 6 + side, 10 + side].contains(&i) {
                    0.5
                } else {
                    0.
                };
                assert!((stereo.data[side][i] - expected).abs() < 1e-6);
                assert_eq!(
                    mono.data[0][i],
                    (stereo.data[0][i] + stereo.data[1][i]) * 0.5
                );
            }
        }
        assert_eq!(five.data[3][3], 1.);
        assert_eq!(crate::meter(&five, false)?["layout"], "5.1");
        Ok(())
    }
}

/// Report sides separately from rear. An unpaired centre contributes to
/// the front and ear layers, never to left/right skew.
pub fn soundfield(a: &Audio) -> Result<serde_json::Value> {
    ensure!(
        a.channels() == 12 && a.mask == Some(0x2d63f),
        "expected 7.1.4"
    );
    let p: Vec<_> = a.data.iter().map(|x| crate::power(x)).collect();
    let sum = |ii: &[usize]| ii.iter().map(|&i| p[i]).sum::<f64>();
    let front = sum(&[0, 1, 2, 8, 9]);
    let rear = sum(&[4, 5, 10, 11]);
    let side = sum(&[6, 7]);
    let left = sum(&[0, 4, 6, 8, 10]);
    let right = sum(&[1, 5, 7, 9, 11]);
    let height = sum(&[8, 9, 10, 11]);
    let ear = sum(&[0, 1, 2, 4, 5, 6, 7]);
    let ratio = |a: f64, b: f64| (b > 0.).then(|| a / b);
    let full = ear + height;
    Ok(
        serde_json::json!({"order":INPUT,"power":p,"front":front,"rear":rear,"side":side,"front_rear_ratio":ratio(front,rear),"lr_skew":ratio(right-left,right+left),"ear":ear,"height":height,"ear_height_ratio":ratio(ear,height),"height_fraction":ratio(height,full),"center_fraction":ratio(p[2],full),"lr_fraction":ratio(p[0]+p[1],full),"lfe":p[3]}),
    )
}
#[test]
fn soundfield_layout() -> Result<()> {
    let mut a = Audio::new(vec![vec![0.; 20]; 12]);
    a.mask = Some(0x2d63f);
    a.data[3].fill(1.);
    assert!(soundfield(&a)?["height_fraction"].is_null());
    a.data[8].fill(1.);
    let v = soundfield(&a)?;
    assert_eq!(v["height_fraction"], 1.);
    assert_eq!(v["lr_skew"], -1.);
    a.data.swap(8, 11);
    let v = soundfield(&a)?;
    assert_eq!(v["rear"], 1.);
    assert_eq!(v["lr_skew"], 1.);
    Ok(())
}
