use super::*;
use mr_spec::spatial::{BassRoute, Group, Target};

fn controls(r: &Request, t: &mut Target) -> Result<()> {
    let low = r.get("bass-route");
    ensure!(
        !r.has("frequency") || low == Some("crossover"),
        "--frequency needs --bass-route crossover"
    );
    ensure!(
        !r.has("send-db") || matches!(low, Some("crossover" | "send")),
        "--send-db needs --bass-route crossover or send"
    );
    if let Some(mode) = low {
        t.bass = match mode {
            "inherit" => BassRoute::Inherit,
            "full" => BassRoute::Full,
            "crossover" => BassRoute::Crossover {
                hz: r.val("frequency", 80.)?,
                send_db: r.val("send-db", 0.)?,
            },
            "send" => BassRoute::Send {
                send_db: r.val("send-db", -6.)?,
            },
            _ => bail!("invalid spatial bass route"),
        };
    }
    t.selection.strength = r.val("strength", t.selection.strength)?;
    t.selection.threshold = r.val("confidence", t.selection.threshold)?;
    Ok(())
}

pub(super) fn add(r: &Request, s: &mut Scene, m: &Manifest) -> Result<Value> {
    let name = mr_spec::id(r.need("object")?)?.to_owned();
    let stem = r.get("stem").map(str::to_owned);
    let (start, end) = crate::source::range(r, s.frames, m.sample_rate, Some(&m.structure))?;
    let a = if let Some(k) = &stem {
        let i = s
            .objects
            .iter()
            .position(|o| o.stem_id == *k)
            .context("select an active stem")?;
        mr_engine::mix::decompose(s, m, None)?.stems.swap_remove(i)
    } else {
        m.read(&s.manifest, None)?
    };
    let paths = mr_dsp::spatial::estimate(&a, start, end)?;
    ensure!(
        !paths.is_empty(),
        "no reliable spatial target in selection, keep original routing"
    );
    let selected = if let Some(v) = r.get("select") {
        let ids = v
            .split(',')
            .map(str::parse::<usize>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            mr_spec::unique(ids.iter()) && ids.iter().all(|i| (1..=paths.len()).contains(i)),
            "invalid spatial candidate index"
        );
        ids
    } else {
        (1..=paths.len()).collect()
    };
    let mut targets = vec![];
    for (i, path) in paths.into_iter().enumerate() {
        if selected.contains(&(i + 1)) {
            let mut t = Target::new(path);
            controls(r, &mut t)?;
            targets.push(t);
        }
    }
    let g = Group {
        version: 1,
        name,
        stem,
        start,
        end,
        targets,
    };
    let info = json!({"name":g.name,"stem":g.stem,"interval":[start,end],
        "targets":g.tracks(s.frames,s.sample_rate).enumerate().map(|(i,t)|{
            let p=&g.targets[i].selection.path.observations;
            json!({"id":t.name,"position":t.position,"moves":t.events.len(),
                "observations":p.len(),"mean_confidence":p.iter().map(|o|o.confidence).sum::<f64>()/p.len() as f64})
        }).collect::<Vec<_>>()});
    s.spatial.push(g);
    Ok(info)
}

pub(super) fn edit(r: &Request, s: &mut Scene, m: &Manifest) -> Result<bool> {
    let (name, part) = target(r.need("object")?);
    let Some(i) = s.spatial.iter().position(|g| g.name == name) else {
        return Ok(false);
    };
    if r.cmd == "object remove" {
        ensure!(
            part.is_none(),
            "remove the group or use --strength 0 on a single spatial target"
        );
        s.spatial.remove(i);
        s.muted.retain(|v| target(v).0 != name);
        if s.solo.as_deref().is_some_and(|v| target(v).0 == name) {
            s.solo = None;
        }
        return Ok(true);
    }
    let group = &mut s.spatial[i];
    let idx = part
        .context("select a spatial target as NAME:1")?
        .parse::<usize>()?;
    let t = group
        .targets
        .get_mut(idx.checked_sub(1).context("indices start at 1")?)
        .context("unknown spatial target")?;
    ensure!(
        !r.has("topology") && !r.has("left-xyz") && !r.has("right-xyz"),
        "spatial targets are mono"
    );
    t.allow_lr_flip |= r.has("allow-lr-flip");
    if r.cmd == "object move" {
        let requested = time(r, m, s.frames)?;
        let mut p = t.track(String::new(), s.frames, s.sample_rate).position;
        move_at(
            r,
            requested,
            std::slice::from_mut(&mut p),
            &mut t.size,
            &mut t.moves,
        )?;
        t.manual = Some(p);
    } else {
        controls(r, t)?;
        t.gain_db = r.val("gain-db", t.gain_db)?;
        t.size = r.val("size", t.size)?;
        if r.has("follow") {
            ensure!(!r.has("xyz"), "choose --follow or --xyz");
            t.manual = None;
            t.moves.clear()
        } else if let Some(v) = r.get("xyz") {
            t.manual = Some(xyz(v)?);
        }
    }
    Ok(true)
}
