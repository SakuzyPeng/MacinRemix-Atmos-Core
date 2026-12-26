//! Per-invocation concurrency budget. A worker may call another parallel
//! stage, but never starts a second pool. Jobs always return in input order.
use crate::{check, checked_directory, profile};
use anyhow::{Result, ensure};
use std::{
    cell::Cell,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const MIB: usize = 1024 * 1024;

thread_local! {
    static LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
}

pub fn with_limit<T>(limit: Option<usize>, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            LIMIT.set(self.0);
        }
    }
    let _reset = Reset(LIMIT.replace(limit));
    f()
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    jobs: usize,
    reason: &'static str,
}

impl Plan {
    pub fn jobs(self) -> usize {
        self.jobs
    }

    fn serial(reason: &'static str) -> Self {
        Self { jobs: 1, reason }
    }

    fn cap(&mut self, n: usize, reason: &'static str) {
        if n < self.jobs {
            self.jobs = n.max(1);
            self.reason = reason;
        }
    }

    fn choose(
        count: usize,
        cores: usize,
        limit: Option<usize>,
        memory: Option<usize>,
        scratch: usize,
    ) -> Self {
        let mut plan = Self {
            jobs: count.max(1),
            reason: "tasks",
        };
        // Keep a core for the host and avoid using a very large input count
        // as a thread count. Missing headroom information means sequential.
        plan.cap(cores.saturating_sub(1), "cpu");
        if let Some(n) = limit {
            plan.cap(n, "jobs");
        }
        match memory {
            Some(free) => plan.cap(free.saturating_sub(512 * MIB) / scratch.max(1), "memory"),
            None => plan.cap(1, "unknown_memory"),
        }
        plan
    }

    /// Scratch is the incremental peak per active task, excluding buffers
    /// that must be retained regardless of parallelism.
    pub fn cpu(count: usize, frames: usize, scratch: usize) -> Self {
        if count < 2 || frames < 96_000 {
            return Self::serial("small");
        }
        if LIMIT.get() == Some(1) {
            return Self::serial("jobs");
        }
        let mut plan = Self::choose(count, cores(), LIMIT.get(), available_memory(), scratch);
        plan.cap(8, "cpu");
        plan
    }

    /// Renderers do their own threading. With two lanes, keep the two
    /// binaural paths together, and the two speaker paths together.
    pub fn render(work: &Path, frames: usize, qc: bool) -> Result<Self> {
        let dir = checked_directory(work)?;
        Self::render_for(
            frames,
            qc,
            cores(),
            LIMIT.get(),
            available_memory(),
            available_disk(&dir),
        )
    }

    fn render_for(
        frames: usize,
        qc: bool,
        cores: usize,
        limit: Option<usize>,
        memory: Option<usize>,
        free: Option<usize>,
    ) -> Result<Self> {
        let pcm = frames.saturating_mul(12 * 4);
        ensure!(
            free.is_none_or(|v| v >= pcm),
            "insufficient work space for a 7.1.4 render"
        );
        // In QC a path can hold output, muted and baseline buffers as well
        // as the Triple Balance reference. Also budget the renderer process.
        let scratch = pcm
            .saturating_mul(if qc { 4 } else { 1 })
            .saturating_add(384 * MIB);
        let mut plan = Self::choose(4, cores, limit, memory, scratch);
        plan.cap(
            free.unwrap_or(0) / pcm.saturating_add(64 * MIB),
            "work_space",
        );
        plan.cap(cores / 2, "cpu");
        if limit.is_none() && cores < 16 {
            plan.cap(2, "renderer_threads");
        }
        Ok(plan)
    }

    /// Partition into contiguous lanes. Collect in lane order so the
    /// first error is deterministic even if several workers fail together.
    pub fn map<T: Send, U: Send>(
        self,
        label: &str,
        values: Vec<T>,
        f: impl Fn(T) -> Result<U> + Sync,
    ) -> Result<Vec<U>> {
        let len = values.len();
        let jobs = self.jobs.min(len).max(1);
        let batch = profile::batch(label, jobs, self.reason);
        let id = batch.id();
        let task = |(index, item)| {
            check()?;
            let _task = id.map(|_| profile::task(id, format!("{label}[{index}]")));
            f(item)
        };
        let values = values.into_iter().enumerate();
        if jobs == 1 {
            return with_limit(Some(1), || values.map(task).collect());
        }
        let mut lanes: Vec<Vec<_>> = (0..jobs).map(|_| Vec::new()).collect();
        for pair in values {
            lanes[pair.0 * jobs / len].push(pair);
        }
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            let mut workers = Vec::with_capacity(jobs);
            for lane in lanes {
                let (stop, task) = (&stop, &task);
                let worker = thread::Builder::new().spawn_scoped(scope, move || {
                    with_limit(Some(1), || {
                        let mut results = Vec::with_capacity(lane.len());
                        for pair in lane {
                            if stop.load(Ordering::Acquire) {
                                break;
                            }
                            match task(pair) {
                                Ok(v) => results.push(v),
                                Err(e) => {
                                    stop.store(true, Ordering::Release);
                                    return Err(e);
                                }
                            }
                        }
                        Ok(results)
                    })
                })?;
                workers.push(worker);
            }
            let mut results = Vec::with_capacity(len);
            for worker in workers {
                let lane = worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("worker panicked in {label}"))??;
                results.extend(lane);
            }
            Ok(results)
        })
    }
}

fn cores() -> usize {
    thread::available_parallelism().map_or(1, usize::from)
}

#[cfg(target_os = "macos")]
fn available_memory() -> Option<usize> {
    let out = std::process::Command::new("/usr/bin/vm_stat")
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let page: usize = text
        .split_once("page size of ")?
        .1
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let count = |name: &str| -> Option<usize> {
        text.lines()
            .find_map(|line| line.strip_prefix(name))?
            .trim()
            .trim_end_matches('.')
            .parse()
            .ok()
    };
    // Reclaimable file pages are a conservative bound on inactive memory.
    let reclaim = count("Pages inactive:")?.min(count("File-backed pages:")?);
    count("Pages free:")?
        .checked_add(reclaim)?
        .checked_mul(page)
}

#[cfg(target_os = "linux")]
fn available_memory() -> Option<usize> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<usize>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn available_memory() -> Option<usize> {
    None
}

#[cfg(unix)]
fn available_disk(work: &Path) -> Option<usize> {
    let out = std::process::Command::new("df")
        .arg("-Pk")
        .arg(work)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    std::str::from_utf8(&out.stdout)
        .ok()?
        .lines()
        .last()?
        .split_whitespace()
        .nth(3)?
        .parse::<usize>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(not(unix))]
fn available_disk(_: &Path) -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn budgets_respect_limits_and_missing_signals() {
        let choose = |cores, n, mb: Option<usize>| {
            Plan::choose(8, cores, n, mb.map(|v| v * MIB), 512 * MIB).jobs
        };
        assert_eq!(choose(12, Some(2), Some(3000)), 2);
        assert_eq!(choose(12, Some(4), Some(1024)), 1);
        assert_eq!(choose(12, None, Some(1536)), 2);
        assert_eq!(choose(1, None, Some(3072)), 1);
        assert_eq!(choose(12, Some(8), None), 1);
    }

    #[test]
    fn render_budget_accounts_for_work_disk_and_live_buffers() -> Result<()> {
        let frames = 13_896_960;
        let big = Some(usize::MAX);
        let policy = |qc, limit, ram, disk| {
            Plan::render_for(frames, qc, 12, limit, ram, disk).map(|v| v.jobs())
        };
        assert_eq!(policy(true, None, big, big)?, 2);
        assert_eq!(policy(true, Some(1), big, big)?, 1);
        assert_eq!(policy(false, Some(8), big, big)?, 4);
        assert_eq!(policy(false, None, big, None)?, 1);
        assert_eq!(policy(false, None, big, Some(900 * MIB))?, 1);
        assert_eq!(policy(true, Some(4), Some(3200 * MIB), big)?, 1);
        assert_eq!(policy(false, None, Some(3200 * MIB), big)?, 2);
        assert!(policy(false, None, big, Some(1)).is_err());
        Ok(())
    }

    #[test]
    fn ordered_tasks_do_not_nest_and_join_on_error() -> Result<()> {
        let plan = Plan {
            jobs: 2,
            reason: "test",
        };
        let result = plan.map("squares", (0..5).collect(), |i| {
            assert_eq!(Plan::cpu(8, 100_000, 1024).jobs, 1);
            Ok(i * i)
        })?;
        assert_eq!(result, [0, 1, 4, 9, 16]);
        let barrier = Barrier::new(2);
        let e = plan
            .map("fail", vec![0, 1, 2, 3], |i| -> Result<()> {
                assert!(i == 0 || i == 2);
                barrier.wait();
                anyhow::bail!("failed {i}")
            })
            .unwrap_err();
        assert_eq!(e.to_string(), "failed 0");
        assert!(LIMIT.get().is_none());
        Ok(())
    }
}
