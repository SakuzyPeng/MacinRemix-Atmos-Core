use anyhow::{Context, Result, ensure};
use mr_io as io;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    str::FromStr,
};

#[derive(Default, Debug, Clone)]
pub struct Request {
    pub cmd: String,
    pub inputs: Vec<PathBuf>,
    pub opts: BTreeMap<String, String>,
}
impl Request {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.opts.get(k).map(String::as_str)
    }
    pub fn has(&self, k: &str) -> bool {
        self.opts.contains_key(k)
    }
    pub fn need(&self, k: &str) -> Result<&str> {
        self.get(k).with_context(|| format!("missing --{k}"))
    }
    pub fn val<T: FromStr>(&self, k: &str, default: T) -> Result<T> {
        match self.get(k) {
            None => Ok(default),
            Some(v) => v.parse().ok().with_context(|| format!("invalid --{k} {v}")),
        }
    }
    pub fn path(&self, k: &str) -> Result<&Path> {
        Ok(Path::new(self.need(k)?))
    }
    pub fn input(&self) -> Result<&Path> {
        self.inputs
            .first()
            .map(PathBuf::as_path)
            .context("missing input")
    }
    pub fn out(&self) -> Result<&Path> {
        self.path("output")
    }
    pub fn dry(&self) -> bool {
        self.has("dry-run")
    }
    pub fn work(&self) -> Result<PathBuf> {
        io::workdir(self.get("work-dir"))
    }
    pub fn json_arg(&self, k: &str) -> Result<Value> {
        io::json(self.path(k)?)
    }
    pub fn preflight(&self) -> Result<()> {
        if !matches!(self.cmd.as_str(), "doctor" | "monitor info")
            && !self.cmd.starts_with("models ")
        {
            for (i, p) in self.inputs.iter().enumerate() {
                let p = if self.cmd == "stems freeze" && i > 0 {
                    p.to_str()
                        .and_then(|s| s.split_once('='))
                        .map(|(_, path)| Path::new(path))
                        .unwrap_or(p)
                } else {
                    p
                };
                ensure!(p.exists(), "missing input {}", p.display())
            }
        }
        if !self.cmd.starts_with("models ") && self.cmd != "stems freeze" {
            let max = if matches!(
                self.cmd.as_str(),
                "stems combine" | "stems calibrate" | "compare" | "recipe diff"
            ) {
                2
            } else {
                1
            };
            ensure!(
                self.inputs.len() <= max,
                "unexpected extra inputs for {}",
                self.cmd
            );
        }
        ensure!(
            !self.has("prepared") || self.inputs.is_empty(),
            "use --prepared or a source, not both"
        );
        if self.has("peak-hotspots") {
            ensure!(
                (1..=1000).contains(&self.val("peak-hotspots", 0usize)?),
                "peak-hotspots requires 1..1000"
            );
        }
        for k in ["output", "report"] {
            if let Some(p) = self.get(k) {
                io::fresh(Path::new(p))?;
            }
        }
        if let Some(p) = self.get("report") {
            ensure!(
                Some(p) != self.get("output"),
                "report conflicts with output"
            )
        }
        if self.has("work-dir") {
            self.work()?;
        }
        Ok(())
    }
}
pub fn id(s: &str) -> Result<&str> {
    ensure!(
        !s.is_empty()
            && s.len() <= 128
            && s.chars().all(|c| c.is_alphanumeric() || "_-.".contains(c))
            && s != "."
            && s != "..",
        "invalid identifier {s}"
    );
    Ok(s)
}
pub fn unique<T: Ord>(items: impl IntoIterator<Item = T>) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    items.into_iter().all(|i| seen.insert(i))
}
pub mod frozen;
pub mod routing;
pub mod scene;
pub mod spatial;
