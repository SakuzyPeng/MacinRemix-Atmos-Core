use crate::{id, unique};
use anyhow::{Context, Result, ensure};
use mr_io::{self as io, Audio};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Stem {
    pub stem_id: String,
    pub path: String,
    pub sha256: String,
    pub label: String,
    pub parent_id: Option<String>,
    pub exclusive: Option<String>,
    pub origin: Value,
    pub metrics: Value,
    pub q: Option<f64>,
    pub eligible: bool,
    pub eligibility_reason: String,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub scope: String,
    pub sample_rate: u32,
    pub frames: usize,
    pub clean_source: String,
    pub clean_source_sha256: String,
    pub source_sha256: String,
    pub preparation: Value,
    pub structure: Value,
    pub stems: Vec<Stem>,
    pub calibration: Value,
}
impl Manifest {
    pub fn from_path(p: &Path) -> Result<Self> {
        let m: Self = io::load(p)?;
        ensure!(
            m.schema_version == 1
                && m.scope == "frozen"
                && io::project_rate(m.sample_rate)
                && m.frames > 0,
            "unsupported manifest (M0 is replay-only)"
        );
        ensure!(
            unique(m.stems.iter().map(|s| &s.stem_id)),
            "duplicate stem_id"
        );
        for s in &m.stems {
            id(&s.stem_id)?;
            if s.eligible {
                ensure!(
                    s.eligibility_reason == "explicit"
                        || (s.eligibility_reason == "calibrated"
                            && !m.calibration.is_null()
                            && s.q.is_some_and(|q| (0.35..=1.).contains(&q))),
                    "unverified eligibility {}",
                    s.stem_id
                );
            }
        }
        m.validate_structure()?;
        Ok(m)
    }
    pub fn validate_structure(&self) -> Result<()> {
        if !self.structure.is_null() {
            ensure!(
                self.structure["source_sha256"] == self.clean_source_sha256
                    && self.structure["frames"] == self.frames
                    && self
                        .structure
                        .get("sample_rate")
                        .is_none_or(|r| r == self.sample_rate),
                "timeline belongs to another source"
            );
            let mut end = 0;
            let mut ids = std::collections::BTreeSet::new();
            for sec in self.structure["sections"]
                .as_array()
                .context("missing sections")?
            {
                let a = sec["start"].as_u64().context("missing section start")?;
                let b = sec["end"].as_u64().context("missing section end")?;
                ensure!(
                    ids.insert(sec["id"].as_str().context("missing section name")?)
                        && a >= end
                        && a < b
                        && b <= self.frames as u64,
                    "bad section"
                );
                end = b;
            }
        }
        Ok(())
    }
    pub fn find(&self, k: &str) -> Result<&Stem> {
        self.stems
            .iter()
            .find(|s| s.stem_id == k)
            .with_context(|| format!("unknown stem {k}"))
    }
    pub fn read(&self, p: &Path, k: Option<&str>) -> Result<Audio> {
        let (name, hash) = if let Some(k) = k {
            let s = self.find(k)?;
            (&s.path, &s.sha256)
        } else {
            (&self.clean_source, &self.clean_source_sha256)
        };
        let path = io::inside(io::parent(p), name)?;
        io::verify(&path, hash)?;
        let a = Audio::read(&path)?;
        a.project_stereo()?;
        ensure!(
            a.rate == self.sample_rate && a.frames() == self.frames,
            "unaligned {name}"
        );
        Ok(a)
    }
    pub fn verify(&self, p: &Path) -> Result<()> {
        let check = |name: &str, hash: &str| -> Result<()> {
            let path = io::inside(io::parent(p), name)?;
            io::verify(&path, hash)?;
            let header = io::bwf::Reader::new(std::fs::File::open(&path)?)?.info();
            ensure!(
                header.format.sample_rate == self.sample_rate
                    && header.frames == self.frames as u64
                    && header.format.channels == 2
                    && matches!(header.format.channel_mask, None | Some(0 | 3)),
                "frozen audio clock or layout mismatch: {name}"
            );
            Ok(())
        };
        let files = std::iter::once((&self.clean_source, &self.clean_source_sha256))
            .chain(self.stems.iter().map(|s| (&s.path, &s.sha256)))
            .collect::<Vec<_>>();
        io::parallel::Plan::cpu(files.len(), self.frames, 256 * 1024).map(
            "frozen:verify",
            files,
            |(name, hash)| check(name, hash),
        )?;
        Ok(())
    }
    pub fn disjoint(&self, keys: &[String]) -> Result<()> {
        ensure!(unique(keys.iter()), "repeated prior");
        let mut groups = std::collections::BTreeSet::new();
        let mut files = std::collections::BTreeSet::new();
        for k in keys {
            let s = self.find(k)?;
            ensure!(files.insert(&s.sha256), "identical PCM sources");
            if let Some(g) = &s.exclusive {
                ensure!(groups.insert(g), "conflicting estimates in {g}")
            }
            let mut next = s.parent_id.as_ref();
            let mut seen = std::collections::BTreeSet::new();
            while let Some(t) = next {
                ensure!(
                    !keys.contains(t) && seen.insert(t),
                    "overlapping parent/child or cycle {t}"
                );
                next = self.find(t).ok().and_then(|v| v.parent_id.as_ref());
            }
        }
        Ok(())
    }
}
