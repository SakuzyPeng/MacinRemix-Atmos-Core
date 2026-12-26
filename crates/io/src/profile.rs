//! Opt-in hierarchical timing probe controlled by `MREMIX_PROFILE`.
//!
//! Disabled by default with a single `OnceLock` check so normal runs pay
//! virtually zero overhead and keep byte-identical JSON and audio outputs.
use serde::Serialize;
use serde_json::json;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    thread,
    time::Instant,
};

#[derive(Clone, Debug)]
enum Mode {
    Disabled,
    Stderr,
    File(PathBuf),
}

struct Config {
    mode: Mode,
    origin: Instant,
}

#[derive(Clone, Debug, Default, Serialize)]
struct SpanRecord {
    id: usize,
    parent: Option<usize>,
    name: String,
    thread: String,
    start_ms: f64,
    dur_ms: f64,
    dispatch: Option<usize>,
    schedule: Option<(usize, &'static str)>,
}

#[derive(Default)]
struct Recorder {
    next_id: usize,
    records: Vec<SpanRecord>,
    workers: Vec<serde_json::Value>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();
static RECORDER: OnceLock<Mutex<Recorder>> = OnceLock::new();

thread_local! {
    static STACK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn config() -> &'static Config {
    CONFIG.get_or_init(|| {
        let mode = match env::var("MREMIX_PROFILE") {
            Ok(v) => {
                let s = v.trim();
                if s.is_empty() || s == "0" || s.eq_ignore_ascii_case("false") {
                    Mode::Disabled
                } else if s == "1"
                    || s.eq_ignore_ascii_case("true")
                    || s.eq_ignore_ascii_case("stderr")
                {
                    Mode::Stderr
                } else {
                    Mode::File(PathBuf::from(s))
                }
            }
            Err(_) => Mode::Disabled,
        };
        Config {
            mode,
            origin: Instant::now(),
        }
    })
}

fn recorder() -> &'static Mutex<Recorder> {
    RECORDER.get_or_init(|| Mutex::new(Recorder::default()))
}

pub fn enabled() -> bool {
    !matches!(config().mode, Mode::Disabled)
}

/// Breakdown inside the already measured Python call. Never add this to
/// the span totals or serialize it as part of candidate provenance.
pub fn worker(model: &str, elapsed_ms: f64, detail: serde_json::Value) {
    let measured = detail
        .as_object()
        .into_iter()
        .flat_map(|v| v.values())
        .filter_map(|v| v.as_f64())
        .sum::<f64>();
    let item = json!({"model":model, "process_ms":elapsed_ms,
        "startup_and_exit_ms":(elapsed_ms-measured).max(0.),"stages_ms":detail});
    eprintln!("[MREMIX PROFILE] {item}");
    recorder().lock().unwrap().workers.push(item);
}

pub fn output_path() -> Option<&'static Path> {
    match &config().mode {
        Mode::File(path) => Some(path),
        _ => None,
    }
}

pub struct Guard {
    inner: Option<ActiveSpan>,
    // A guard must pop the same thread's stack that it pushed.
    _local: std::marker::PhantomData<std::rc::Rc<()>>,
}

struct ActiveSpan {
    id: usize,
    parent: Option<usize>,
    name: String,
    start: Instant,
    start_ms: f64,
    dispatch: Option<usize>,
    schedule: Option<(usize, &'static str)>,
}

pub fn span(name: impl Into<String>) -> Guard {
    begin(name, None, None)
}

/// Measure from dispatch to join. Pass only the ID across thread boundaries.
pub fn batch(name: &str, jobs: usize, reason: &'static str) -> Guard {
    begin(name, None, Some((jobs, reason)))
}

impl Guard {
    pub fn id(&self) -> Option<usize> {
        self.inner.as_ref().map(|s| s.id)
    }
}

pub fn task(dispatch: Option<usize>, name: impl Into<String>) -> Guard {
    begin(name, dispatch, None)
}

fn begin(
    name: impl Into<String>,
    dispatch: Option<usize>,
    schedule: Option<(usize, &'static str)>,
) -> Guard {
    let cfg = config();
    if matches!(cfg.mode, Mode::Disabled) {
        return Guard {
            inner: None,
            _local: std::marker::PhantomData,
        };
    }
    let start = Instant::now();
    let start_ms = start.duration_since(cfg.origin).as_secs_f64() * 1000.0;
    let id = {
        let mut rec = recorder().lock().unwrap();
        let id = rec.next_id;
        rec.next_id += 1;
        id
    };
    let parent = STACK.with(|s| {
        let mut stack = s.borrow_mut();
        let p = stack.last().copied();
        stack.push(id);
        p
    });
    Guard {
        _local: std::marker::PhantomData,
        inner: Some(ActiveSpan {
            id,
            parent,
            name: name.into(),
            start,
            start_ms,
            dispatch,
            schedule,
        }),
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let Some(active) = self.inner.take() else {
            return;
        };
        let dur_ms = active.start.elapsed().as_secs_f64() * 1000.0;
        STACK.with(|s| {
            let mut stack = s.borrow_mut();
            if stack.last() == Some(&active.id) {
                stack.pop();
            } else if let Some(pos) = stack.iter().rposition(|&x| x == active.id) {
                stack.remove(pos);
            }
        });
        let thread_name = thread::current()
            .name()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{:?}", thread::current().id()));
        let mut rec = recorder().lock().unwrap();
        rec.records.push(SpanRecord {
            id: active.id,
            parent: active.parent,
            name: active.name,
            thread: thread_name,
            start_ms: active.start_ms,
            dur_ms,
            dispatch: active.dispatch,
            schedule: active.schedule,
        });
    }
}

#[derive(Clone, Debug, Serialize)]
struct AggRow {
    name: String,
    count: usize,
    incl_ms: f64,
    self_ms: f64,
    self_pct: f64,
    incl_pct: f64,
}

// Concurrent children can overlap. Charge only their union to elapsed time,
// keeping the sum of individual task durations as a separate workload metric.
fn coverage(children: &mut [&SpanRecord]) -> (f64, f64) {
    children.sort_by(|a, b| a.start_ms.total_cmp(&b.start_ms));
    let (mut end, mut covered, mut work) = (0.0_f64, 0.0, 0.0);
    for r in children {
        let stop = r.start_ms + r.dur_ms;
        covered += (stop - end.max(r.start_ms)).max(0.);
        end = end.max(stop);
        work += r.dur_ms;
    }
    (covered, work)
}

#[derive(Debug, Serialize)]
struct Batch {
    id: usize,
    jobs: usize,
    reason: &'static str,
    elapsed_ms: f64,
    covered_ms: f64,
    task_ms: f64,
}

fn summarize(
    records: &[SpanRecord],
    total_ms: f64,
) -> (BTreeMap<usize, f64>, Vec<AggRow>, Vec<Batch>) {
    let mut children: BTreeMap<usize, Vec<&SpanRecord>> = BTreeMap::new();
    for r in records {
        if let Some(p) = r.parent.or(r.dispatch) {
            children.entry(p).or_default().push(r);
        }
    }
    let mut batches = vec![];
    let mut self_map = BTreeMap::new();
    let mut agg: BTreeMap<String, (usize, f64, f64)> = BTreeMap::new();
    for r in records {
        let (child, work) = children.get_mut(&r.id).map_or((0., 0.), |c| coverage(c));
        if let Some((jobs, reason)) = r.schedule {
            batches.push(Batch {
                id: r.id,
                jobs,
                reason,
                elapsed_ms: r.dur_ms,
                covered_ms: child,
                task_ms: work,
            });
        }
        let self_ms = (r.dur_ms - child).max(0.0);
        self_map.insert(r.id, self_ms);
        let e = agg.entry(r.name.clone()).or_default();
        e.0 += 1;
        e.1 += r.dur_ms;
        e.2 += self_ms;
    }
    let denom = total_ms.max(1e-6);
    let mut rows: Vec<AggRow> = agg
        .into_iter()
        .map(|(name, (count, incl_ms, self_ms))| AggRow {
            name,
            count,
            incl_ms,
            self_ms,
            self_pct: self_ms * 100.0 / denom,
            incl_pct: incl_ms * 100.0 / denom,
        })
        .collect();
    rows.sort_by(|a, b| b.self_ms.total_cmp(&a.self_ms));
    (self_map, rows, batches)
}

fn print_tree(
    id: usize,
    depth: usize,
    by_id: &BTreeMap<usize, &SpanRecord>,
    children: &BTreeMap<Option<usize>, Vec<usize>>,
    self_map: &BTreeMap<usize, f64>,
    total_ms: f64,
) {
    let Some(r) = by_id.get(&id) else {
        return;
    };
    if depth >= 2 && r.dur_ms < 5.0 {
        return;
    }
    let self_ms = self_map.get(&id).copied().unwrap_or(r.dur_ms);
    let pct = r.dur_ms * 100.0 / total_ms.max(1e-6);
    let indent = "  ".repeat(depth);
    eprintln!(
        "  {indent}{:<44} {:8.1} ms (self {:7.1} ms, {:5.1}%)",
        r.name, r.dur_ms, self_ms, pct
    );
    if let Some(kids) = children.get(&Some(id)) {
        for &k in kids {
            print_tree(k, depth + 1, by_id, children, self_map, total_ms);
        }
    }
}

pub fn finish(cmd: &str) {
    let cfg = config();
    if matches!(cfg.mode, Mode::Disabled) {
        return;
    }
    let total_ms = cfg.origin.elapsed().as_secs_f64() * 1000.0;
    let mut records = {
        let rec = recorder().lock().unwrap();
        rec.records.clone()
    };
    records.sort_by_key(|r| r.id);
    let (self_map, rows, batches) = summarize(&records, total_ms);

    let mut by_id = BTreeMap::new();
    let mut children: BTreeMap<Option<usize>, Vec<usize>> = BTreeMap::new();
    for r in &records {
        by_id.insert(r.id, r);
        children
            .entry(r.parent.or(r.dispatch))
            .or_default()
            .push(r.id);
    }

    eprintln!(
        "\n=== [MREMIX PROFILE] cmd=\"{}\" total={:.2}s ({:.1} ms, {} spans) ===",
        cmd,
        total_ms / 1000.0,
        total_ms,
        records.len()
    );
    eprintln!("-- Timeline (children < 5ms omitted at depth >= 2) --");
    if let Some(roots) = children.get(&None) {
        for &root in roots {
            print_tree(root, 0, &by_id, &children, &self_map, total_ms);
        }
    }
    for b in &batches {
        eprintln!(
            "  {} jobs={} ({}) wall={:.1} ms, covered={:.1} ms, tasks={:.1} ms",
            by_id[&b.id].name, b.jobs, b.reason, b.elapsed_ms, b.covered_ms, b.task_ms
        );
    }
    eprintln!("-- Top Hotspots (self_ms can overlap across threads) --");
    eprintln!(
        "  {:<42} {:>5} {:>10} {:>10} {:>7}",
        "Span", "Count", "Self(ms)", "Incl(ms)", "Self%"
    );
    for row in rows.iter().take(25) {
        eprintln!(
            "  {:<42} {:>5} {:>10.1} {:>10.1} {:>6.1}%",
            row.name, row.count, row.self_ms, row.incl_ms, row.self_pct
        );
    }

    if let Mode::File(path) = &cfg.mode {
        let spans_json: Vec<_> = records
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "parent": r.parent,
                    "dispatch": r.dispatch,
                    "name": r.name,
                    "thread": r.thread,
                    "start_ms": r.start_ms,
                    "dur_ms": r.dur_ms,
                    "self_ms": self_map.get(&r.id).copied().unwrap_or(r.dur_ms),
                })
            })
            .collect();
        let payload = json!({
            "cmd": cmd,
            "total_ms": total_ms,
            "spans": spans_json,
            "aggregated": rows,
            "batches": batches,
            "workers": recorder().lock().unwrap().workers,
        });
        if let Ok(bytes) = serde_json::to_vec_pretty(&payload)
            && let Err(e) = fs::File::create_new(path).and_then(|mut f| f.write_all(&bytes))
        {
            eprintln!("[MREMIX PROFILE] failed to write {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_tasks_count_elapsed_time_once() {
        let spans = [
            SpanRecord {
                id: 0,
                dur_ms: 150.,
                schedule: Some((2, "test")),
                ..Default::default()
            },
            SpanRecord {
                id: 1,
                start_ms: 45.,
                dur_ms: 100.,
                dispatch: Some(0),
                ..Default::default()
            },
            SpanRecord {
                id: 2,
                start_ms: 5.,
                dur_ms: 100.,
                dispatch: Some(0),
                ..Default::default()
            },
            SpanRecord {
                id: 3,
                start_ms: 15.,
                dur_ms: 20.,
                parent: Some(2),
                ..Default::default()
            },
        ];
        let (own, _, batches) = summarize(&spans, 150.);
        assert_eq!(own[&0], 10.);
        assert_eq!(own[&2], 80.);
        assert_eq!(batches[0].covered_ms, 140.);
        assert_eq!(batches[0].task_ms, 200.);
    }

    #[test]
    fn summarize_computes_self_and_inclusive_times() {
        let recs = vec![
            SpanRecord {
                id: 0,
                parent: None,
                name: "root".into(),
                thread: "main".into(),
                start_ms: 0.0,
                dur_ms: 100.0,
                ..Default::default()
            },
            SpanRecord {
                id: 1,
                parent: Some(0),
                name: "child".into(),
                thread: "main".into(),
                start_ms: 10.0,
                dur_ms: 30.0,
                ..Default::default()
            },
            SpanRecord {
                id: 2,
                parent: Some(0),
                name: "child".into(),
                thread: "main".into(),
                start_ms: 40.0,
                dur_ms: 50.0,
                ..Default::default()
            },
        ];
        let (self_map, rows, batches) = summarize(&recs, 100.0);
        assert!(batches.is_empty());
        assert!((self_map[&0] - 20.0).abs() < 1e-6);
        assert!((self_map[&1] - 30.0).abs() < 1e-6);
        assert!((self_map[&2] - 50.0).abs() < 1e-6);
        assert_eq!(rows[0].name, "child");
        assert_eq!(rows[0].count, 2);
        assert!((rows[0].incl_ms - 80.0).abs() < 1e-6);
        assert!((rows[0].self_ms - 80.0).abs() < 1e-6);
        assert_eq!(rows[1].name, "root");
        assert!((rows[1].self_ms - 20.0).abs() < 1e-6);
    }
}
