"""Paired release benchmarks on one frozen project. See docs/DEVELOPMENT.md."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
import zipfile


def tree_rss_kib(pid):
    """Sample concurrent RSS, not the sum of independent process high-water marks."""
    tree = {}
    sizes = {}
    ps = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss="], text=True)
    for row in ps.splitlines():
        child, parent, rss = map(int, row.split())
        tree.setdefault(parent, []).append(child)
        sizes[child] = rss
    todo = [pid]
    total = 0
    while todo:
        child = todo.pop()
        total += sizes.get(child, 0)
        todo.extend(tree.get(child, []))
    return total


def disk_bytes(root):
    total = 0
    for folder, _, files in os.walk(root):
        for name in files:
            try:
                total += os.lstat(Path(folder, name)).st_blocks * 512
            except FileNotFoundError:
                pass  # Renderer intermediates can disappear during sampling.
    return total


def timed(binary, root, label, args):
    # A1-qc.json is the verified QC report. Keep the profiling trace separate.
    profile = root / f"{label}.profile.json"
    cmd = [binary, *args, "--offline", "--json", "--work-dir", root / "work"]
    before = disk_bytes(root)
    rss = disk = 0
    with (root / f"{label}.log").open("xb") as log:
        start = time.monotonic()
        with subprocess.Popen(cmd, cwd=root / "outputs", stdout=subprocess.DEVNULL,
                              stderr=log, env={**os.environ, "MREMIX_PROFILE": str(profile)}) as proc:
            while True:
                try:
                    code = proc.wait(timeout=0.8)
                    break
                except subprocess.TimeoutExpired:
                    rss = max(rss, tree_rss_kib(proc.pid))
                    disk = max(disk, disk_bytes(root) - before)
            elapsed = time.monotonic() - start
    if code or not profile.is_file():
        raise RuntimeError(f"{label} failed ({code}), see {log.name}")
    row = dict(label=label, seconds=elapsed, rss_mib=rss / 1024, added_mib=disk / 2**20)
    with (root / "times.jsonl").open("a") as log:
        log.write(json.dumps(row) + "\n")
    print(f"{label}: {elapsed:.3f} s", flush=True)
    return elapsed


def delivery(binary, root, label, spec, jobs):
    args = ["--hrtf-from", "macindecode", "--peak-hotspots", "10", *jobs]
    elapsed = timed(binary, root, label + "-compile",
                    ["compile", spec, "-o", "master.adm.wav", "--report", "build.json", *args])
    elapsed += timed(binary, root, label + "-qc",
                     ["qc", "master.adm.wav", "--build-report", "build.json", "--timeline",
                      "--verify-codecs", "apac,cluster", "-o", "qc.json", *args])
    out = root / "outputs"
    build, qc = [json.loads((out / name).read_bytes()) for name in ("build.json", "qc.json")]
    if (build["status"] != "candidate_passed" or qc["status"] != "passed" or qc["violations"]
            or len(qc["completed_paths"]) != 4 or set(qc["codecs"]) != {"apac", "cluster"}
            or build["candidate"] != qc["candidate"]):
        raise RuntimeError(f"{label}: incomplete delivery")
    (out / "master.adm.wav").unlink()
    for report in ("build.json", "qc.json"):
        dest = root / f"{label}-{report}"
        if dest.exists():
            raise FileExistsError(dest)
        (out / report).rename(dest)
    return elapsed, (build, qc)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="new directory on the work volume")
    parser.add_argument("--pairs", type=int, default=3)
    parser.add_argument("--jobs", type=int, help="optional candidate override")
    args = parser.parse_args()
    if args.pairs < 1 or (args.jobs is not None and args.jobs < 1):
        parser.error("pairs and jobs must be positive")
    root = args.output.absolute()
    spec = args.spec.resolve(strict=True)
    versions = {"A": args.baseline.resolve(strict=True), "B": args.candidate.resolve(strict=True)}
    root.mkdir()
    values = {"A": [], "B": []}
    reference = None
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        # Use the same paths for all versions, including relative manifest paths.
        run = Path(tmp)
        (run / "outputs").mkdir()
        (run / "work").mkdir()
        try:
            timed(versions["A"], run, "warm", ["lfe", "analyze", spec])
            for pair in range(args.pairs):
                for name in ("AB" if pair % 2 == 0 else "BA"):
                    label = f"{name}{pair + 1}"
                    jobs = ["--jobs", str(args.jobs)] if name == "B" and args.jobs else []
                    seconds, result = delivery(versions[name], run, label, spec, jobs)
                    if reference is None:
                        reference = result
                    elif result != reference:
                        raise RuntimeError(f"{label}: build or QC differs, inspect retained reports")
                    values[name].append(seconds)
        finally:
            with zipfile.ZipFile(root / "reports.zip", "x", zipfile.ZIP_DEFLATED) as bundle:
                for item in sorted(run.iterdir()):
                    if item.is_file():
                        bundle.write(item, item.name)
                for item in sorted((run / "outputs").glob("*.json")):
                    bundle.write(item, "incomplete/" + item.name)
    medians = {key: statistics.median(samples) for key, samples in values.items()}
    print(json.dumps(dict(seconds=values, median=medians,
                          saved_s=[a - b for a, b in zip(*values.values(), strict=True)])))


if __name__ == "__main__":
    main()
