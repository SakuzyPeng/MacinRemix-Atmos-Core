//! Resolve original-source groups before joint separation, then apply
//! stem groups to the actual allocation. Raw priors never enter the mix.
use anyhow::{Context, Result};
use mr_dsp::{
    decompose::{self, Split},
    spatial::{self, Extraction},
};
use mr_io::{self as io, Audio};
use mr_spec::{
    frozen::Manifest,
    scene::Scene,
    spatial::{BassRoute, Group},
};
use serde_json::{Value, json};

pub struct Partition {
    pub split: Split,
    pub mono: Vec<Vec<f32>>,
    pub stats: Value,
}

pub(crate) fn identity(s: &Scene) -> Result<String> {
    let groups: Vec<_> = s
        .spatial
        .iter()
        .map(|g| {
            let controls: Vec<_> = g.targets.iter().map(|t| (&t.selection, &t.bass)).collect();
            (g.version, &g.name, &g.stem, g.start, g.end, controls)
        })
        .collect();
    io::identity(&(
        "spatial-v2",
        &s.low_end.mode,
        s.low_end.lowpass,
        &s.low_end.sends,
        &s.manifest_sha256,
        &s.method,
        s.keys(),
        groups,
    ))
}

// Carry the inherited low band through the existing routing, including
// pre-DSP sends. For raw mixes protect all affected crossover bands.
fn extract(
    s: &Scene,
    m: &Manifest,
    group: &Group,
    a: &mut Audio,
    priors: &mut [Audio],
) -> Result<Extraction> {
    let mut hz = 90_f64;
    if let Some(stem) = &group.stem {
        let sub = matches!(
            m.find(stem)?.label.to_ascii_lowercase().as_str(),
            "kick" | "bass" | "sub_synth"
        );
        if sub {
            hz = 0.;
        }
    }
    if s.low_end.mode != "off" {
        for send in &s.low_end.sends {
            if group.stem.as_ref().is_none_or(|k| k == &send.stem_id)
                && (send.db.is_some() || !send.levels.is_empty())
            {
                if let Some(cross) = send.crossover {
                    hz = if group.stem.is_some() {
                        cross
                    } else {
                        hz.max(cross)
                    };
                } else {
                    hz = hz.max(s.low_end.lowpass);
                }
            }
        }
    }
    let inherit: Vec<_> = group
        .targets
        .iter()
        .map(|t| hz > 0. && t.bass == BassRoute::Inherit)
        .collect();
    let selected: Vec<_> = group.targets.iter().map(|t| &t.selection).collect();
    spatial::extract_routed(a, priors, group.start, group.end, &selected, &inherit, hz)
}

pub(crate) fn separate(s: &Scene, m: &Manifest) -> Result<Partition> {
    let keys = s.keys();
    if s.spatial.is_empty() {
        return Ok(Partition {
            split: crate::separate(&s.manifest, m, &keys, &s.method)?,
            mono: vec![],
            stats: Value::Null,
        });
    }
    s.validate(m)?;
    let mut source = m.read(&s.manifest, None)?;
    let mut priors = keys
        .iter()
        .map(|k| m.read(&s.manifest, Some(k)))
        .collect::<Result<Vec<_>>>()?;
    let mut groups = std::collections::BTreeMap::new();
    for g in &s.spatial {
        if g.stem.is_none() {
            groups.insert(&g.name, extract(s, m, g, &mut source, &mut priors)?);
        }
    }
    let mut split = decompose::split(&source, &priors, &s.method)?;
    drop((source, priors));
    let mut mono = vec![];
    let mut stats = json!({});
    for g in &s.spatial {
        let result = if let Some(k) = &g.stem {
            let i = keys
                .iter()
                .position(|v| v == k)
                .context("missing spatial source")?;
            extract(s, m, g, &mut split.stems[i], &mut [])?
        } else {
            groups.remove(&g.name).context("missing spatial group")?
        };
        stats[&g.name] = result.report;
        mono.extend(result.mono);
    }
    Ok(Partition { split, mono, stats })
}

// A standalone LFE source that was not selected as a main object must
// still see the original-source subtraction before it feeds the bus.
pub(crate) fn standalone_send(s: &Scene, m: &Manifest, k: &str) -> Result<Audio> {
    let mut aux = m.read(&s.manifest, Some(k))?;
    if s.spatial.iter().any(|g| g.stem.is_none()) {
        let mut source = m.read(&s.manifest, None)?;
        for g in &s.spatial {
            if g.stem.is_none() {
                extract(s, m, g, &mut source, std::slice::from_mut(&mut aux))?;
            }
        }
    }
    Ok(aux)
}
