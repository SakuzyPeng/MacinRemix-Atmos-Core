//! Post-DSP taps belong to logical objects and groups. Split component
//! tracks only exist after this graph has finished.
use crate::scene::Object;
use anyhow::{Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

pub fn order<'a>(
    objects: &'a [Object],
    edges: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Vec<&'a str>> {
    let mut deps = BTreeMap::<&str, Vec<&str>>::new();
    let mut groups = BTreeSet::new();
    for obj in objects {
        let k = obj.stem_id.as_str();
        deps.entry(k).or_default();
        if let Some(g) = obj.group.as_deref() {
            groups.insert(g);
            deps.entry(g).or_default().push(k);
        }
    }
    for (bus, source) in edges {
        ensure!(
            deps.contains_key(source),
            "unknown post_dsp source {source} for {bus}"
        );
        // Final buses are sinks, already scheduled after every group.
        if !matches!(bus, "front" | "master" | "lfe") {
            let Some(req) = deps.get_mut(bus) else {
                bail!("unknown destination {bus}")
            };
            req.push(source);
        }
    }
    fn visit<'a>(
        bus: &'a str,
        deps: &BTreeMap<&'a str, Vec<&'a str>>,
        stack: &mut Vec<&'a str>,
        out: &mut Vec<&'a str>,
    ) -> Result<()> {
        if out.contains(&bus) {
            return Ok(());
        }
        if let Some(i) = stack.iter().position(|&v| v == bus) {
            bail!("post_dsp cycle {} -> {bus}", stack[i..].join(" -> "));
        }
        stack.push(bus);
        for &next in &deps[bus] {
            visit(next, deps, stack, out)?;
        }
        stack.pop();
        out.push(bus);
        Ok(())
    }
    let mut result = Vec::new();
    let mut stack = Vec::new();
    for name in objects.iter().map(|o| o.stem_id.as_str()).chain(groups) {
        visit(name, &deps, &mut stack, &mut result)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tasks_are_stable_and_acyclic() -> Result<()> {
        let mut objects = vec![
            Object::new("bass", "stereo_pair")?,
            Object::new("kick", "center_mid")?,
            Object::new("pad", "stereo_pair")?,
        ];
        for o in &mut objects[..2] {
            o.group = Some("band".into());
        }
        assert_eq!(order(&objects, [])?, ["bass", "kick", "pad", "band"]);
        assert_eq!(
            order(
                &objects,
                [
                    ("bass", "kick"),
                    ("band", "kick"),
                    ("pad", "band"),
                    ("master", "pad")
                ]
            )?,
            ["kick", "bass", "band", "pad"]
        );
        for pair in [
            ("bass", "band"),
            ("band", "band"),
            ("bass", "bass"),
            ("pad", "kick:1"),
            ("master", "missing"),
            ("pad", "front"),
        ] {
            assert!(order(&objects, [pair]).is_err());
        }
        let err = order(&objects, [("bass", "kick"), ("kick", "bass")]).unwrap_err();
        assert!(err.to_string().contains("bass -> kick -> bass"));
        Ok(())
    }
}
