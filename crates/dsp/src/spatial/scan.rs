use super::*;
use serde_json::{Value, json};

#[derive(Debug, Serialize)]
pub(super) struct Event {
    pub sample: usize,
    seconds: f64,
    rise_db: f64,
    leading_channel: Option<&'static str>,
    right_lead_ms: Option<f64>,
    #[serde(flatten)]
    pub cues: Cues,
}

// The envelope uses the original sample clock, including filter state before
// the selected interval. Suppress neighbours before clipping the result.
pub(super) fn events(a: &Audio, start: usize, end: usize) -> Result<Vec<Event>> {
    let frame = |i| io::frames_at(i, 1000, a.rate);
    let ends = io::ms_ends(a.frames(), a.rate);
    let coeff = if a.rate == 48000 {
        0.98
    } else {
        0.98f64.powf(48000. / a.rate as f64)
    };
    let meter = Meter::new(SHORT);
    let mut power = vec![0.; ends.len()];
    for ch in &a.data {
        let mut state = [(0., 0.); 2];
        for (i, &end) in ends.iter().enumerate() {
            let block = &ch[frame(i)..end];
            if i % 1024 == 0 {
                io::check()?
            }
            for &v in block {
                let mut x = f64::from(v);
                for (prev, y) in &mut state {
                    *y = x - *prev + coeff * *y;
                    *prev = x;
                    x = *y;
                }
                power[i] += x * x;
            }
        }
    }
    let energy = |i: usize| power[i..(i + 4).min(power.len())].iter().sum::<f64>() + 1e-11;
    let rise: Vec<_> = (0..power.len())
        .map(|i| {
            let now = energy(i);
            let old = if i >= 12 { energy(i - 12) } else { 1e-11 };
            10. * (now / old).log10()
        })
        .collect();
    let mut result = vec![];
    for (t, &db) in rise.iter().enumerate() {
        if frame(t) >= end || frame(t + 4) <= start || db < 10. || energy(t) < 1e-8 {
            continue;
        }
        if rise[t.saturating_sub(35)..t].iter().any(|&x| x >= db)
            || rise[t + 1..(t + 36).min(rise.len())]
                .iter()
                .any(|&x| x > db)
        {
            continue;
        }
        // The rise window looks ahead by four milliseconds. Anchor the event
        // to the first block within 10 dB of its peak before cropping.
        let window = &power[t..(t + 4).min(power.len())];
        let floor = window.iter().copied().fold(0., f64::max) * 0.1;
        let onset = t + window.iter().position(|&p| p >= floor).unwrap();
        // Resolve the timestamp on the full source before testing either cut.
        // Filter state alone cannot establish an onset, and complementary
        // selections must agree even when the cut is inside this millisecond.
        let block = frame(onset);
        let Some(sample) = (block..ends[onset]).find(|&i| {
            a.data
                .iter()
                .map(|ch| f64::from(ch[i]).powi(2))
                .sum::<f64>()
                >= 1e-12
        }) else {
            continue;
        };
        if !(start..end).contains(&sample) {
            continue;
        }
        let cues = meter.read(a, sample as isize - frame(2) as isize, true);
        let leading_channel = cues.right_lead_samples.map(|d| {
            if d > 0.5 {
                "right"
            } else if d < -0.5 {
                "left"
            } else {
                "simultaneous"
            }
        });
        result.push(Event {
            sample,
            seconds: sample as f64 / f64::from(a.rate),
            rise_db: db,
            leading_channel,
            right_lead_ms: cues.right_lead_samples.map(|d| d / (a.rate as f64 / 1000.)),
            cues,
        });
    }
    Ok(result)
}

pub fn report(a: &Audio, start: usize, end: usize, details: bool) -> Result<Value> {
    a.project_stereo()?;
    ensure!(start < end && end <= a.frames(), "invalid spatial interval");
    let attacks = events(a, start, end)?;
    let long = Meter::new(LONG);
    let hop = LONG / 2;
    let mut count = 0;
    let mut reliable = 0;
    let mut leads = [0usize; 3];
    let mut strongest = None;
    let mut peak = 0.;
    for t in start / hop..end.div_ceil(hop) {
        io::check()?;
        let center = (t * hop + hop / 2).clamp(start, end - 1);
        let cues = long.read(a, center as isize - hop as isize, false);
        count += 1;
        if let Some(d) = cues.right_lead_samples {
            reliable += 1;
            leads[if d < -0.5 {
                0
            } else if d > 0.5 {
                2
            } else {
                1
            }] += 1;
        }
        if cues.energy > peak {
            peak = cues.energy;
            strongest = Some(json!({"center_sample":center,"cues":cues}));
        }
    }
    let mut v = json!({"schema_version":1,"interval":[start,end],"sample_rate":a.rate,
        "window_samples":[SHORT,LONG],"event_count":attacks.len(),
        "windows":count,"reliable_delays":reliable,
        "lead_counts":{"left":leads[0],"simultaneous":leads[1],"right":leads[2]},
        "strongest_window":strongest});
    if details {
        v["events"] = serde_json::to_value(attacks)?;
    }
    Ok(v)
}

#[test]
fn onset_belongs_to_the_audible_selection() -> Result<()> {
    let mut x = vec![vec![0.; 48000]; 2];
    let onset = 24000;
    for (i, v) in std::iter::once((onset - 480, 0.1)).chain(
        tests::noise(1000)
            .into_iter()
            .enumerate()
            .map(|(i, v)| (onset + i, v * 0.2)),
    ) {
        x[1][i] = v;
        x[0][i + 30] = v * 0.6;
    }
    let a = Audio::new(x);
    let start = onset - 240;
    assert!(events(&a, start, onset)?.is_empty());
    assert!(estimate(&a, start, onset)?.is_empty());
    let hit = report(&a, onset, onset + 2400, true)?;
    assert_eq!(hit["event_count"], 1);
    assert_eq!(hit["events"][0]["sample"], onset);
    assert_eq!(hit["events"][0]["seconds"], 0.5);
    assert_eq!(hit["events"], report(&a, 0, a.frames(), true)?["events"]);
    let mut shifted = a;
    for ch in &mut shifted.data {
        ch.rotate_right(12);
    }
    assert!(events(&shifted, start, onset + 12)?.is_empty());
    assert!(estimate(&shifted, start, onset + 12)?.is_empty());
    let cut = onset + 12;
    let full = report(&shifted, 0, shifted.frames(), true)?;
    assert_eq!(full["event_count"], 1);
    assert_eq!(full["events"][0]["sample"], cut);
    assert_eq!(full["events"][0]["seconds"], 0.50025);
    assert_eq!(
        report(&shifted, cut, cut + 2400, true)?["events"],
        full["events"]
    );
    assert!(events(&shifted, cut + 1, shifted.frames())?.is_empty());
    assert!(
        estimate(&shifted, cut, cut + 2400)?
            .iter()
            .flat_map(|path| &path.observations)
            .any(|p| p.onset == Some(cut))
    );
    Ok(())
}

#[test]
fn anchored_events() -> Result<()> {
    let mut x = vec![vec![0.; 65000]; 2];
    for offset in [5001, 15500, 26080] {
        let sig = super::tests::noise(560);
        for (i, v) in sig.iter().enumerate() {
            x[0][offset + i + 32] = v * 0.6;
            x[1][offset + i] = *v;
        }
    }
    let a = Audio::new(x);
    let full = report(&a, 0, a.frames(), true)?;
    let sub = report(&a, 10001, 24000, true)?;
    assert_eq!(full["event_count"], 3);
    assert_eq!(sub["event_count"], 1);
    assert_eq!(full["events"][1], sub["events"][0]);
    for e in full["events"].as_array().unwrap() {
        assert_eq!(e["leading_channel"], "right");
        assert!((e["right_lead_samples"].as_f64().unwrap() - 32.).abs() < 1.);
    }
    Ok(())
}
