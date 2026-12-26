"""Local inference worker. No auto-download, no retained playback state."""
import contextlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time
import urllib.parse

import models

BASE = set(models.MODELS)
EXTRA = models.HERE / "candidates.lock.json"
if EXTRA.exists():
    extended = json.loads(EXTRA.read_text())
    if extended["base_lock_sha256"] != models.sha256(models.LOCK) or BASE.intersection(extended["models"]):
        raise ValueError("candidate lock incompatible with base model set")
    models.MODELS.update(extended["models"])


def root():
    return models.model_root()


def select(names, group):
    if group:
        if names:
            raise ValueError("select names or a group")
        groups = {"base": list(BASE), "all": list(models.MODELS),
                  "pymss": [k for k, v in models.MODELS.items() if v["engine"] == "pymss"],
                  "extra": [k for k in models.MODELS if k not in BASE],
                  "restoration": [k for k, v in models.MODELS.items() if v.get("task") == "restore"],
                  "mega": [k for k, v in models.MODELS.items() if v["id"].startswith("bs_mega_")]}
        return sorted(groups[group])
    chosen = []
    for name in names:
        key = next((k for k, v in models.MODELS.items() if name in (k, v["id"])), None)
        if key is None:
            raise ValueError(f"unknown model {name}")
        chosen.append(key)
    return list(dict.fromkeys(chosen))


def recover_demix(item, part, offline):
    """Reproduce the pinned conversion, including the original config byte stream."""
    import shutil
    from fractions import Fraction

    config = models.HERE / "htdemucs_config.json"
    if item["path"].endswith(".json"):
        with config.open("rb") as src, part.open("xb") as dest:
            shutil.copyfileobj(src, dest)
        return
    import torch
    import numpy as np
    import mlx.core as mx
    from mlx.utils import tree_flatten
    from demucs_mlx.mlx_convert import convert_state_dict, _load_weights_into_model, BagOfModelsMLX
    from demucs_mlx.mlx_htdemucs import HTDemucsMLX

    origin = models.MODELS["demix"]["converted_from"]
    cached = Path(torch.hub.get_dir()) / "checkpoints" / Path(origin["url"]).name
    if not cached.is_file():
        if offline:
            raise FileNotFoundError("offline and upstream Demucs file missing")
        cached = Path(os.environ["TMPDIR"]) / cached.name
        subprocess.run(["curl", "-fsSL", "--proto", "=https", "--retry", "3",
                        "-o", str(cached), origin["url"]], check=True)
    if models.sha256(cached) != origin["sha256"]:
        raise ValueError("upstream HTDemucs checkpoint mismatch")
    allowed = [(type("HTDemucs", (), {}), "demucs.htdemucs.HTDemucs"), Fraction,
               (np._core.multiarray.scalar, "numpy.core.multiarray.scalar"),
               np.dtype, np.dtypes.Float64DType]
    with torch.serialization.safe_globals(allowed):
        state = torch.load(cached, weights_only=True, map_location="cpu")["state"]
    cfg = json.loads(config.read_bytes())
    model = HTDemucsMLX(**cfg["kwargs"])
    flat = convert_state_dict({k: v.float() for k, v in state.items()}, flatten=True)
    _load_weights_into_model(model, flat)
    bag = BagOfModelsMLX([model], cfg["weights"])
    mx.save_safetensors(str(part), dict(tree_flatten(bag.state_dict())))


def fetch(item, offline):
    base = root()
    dev = base.stat().st_dev
    path = base / item["path"]
    if not path.resolve().is_relative_to(base) or path.is_symlink():
        raise ValueError("path escapes model store")

    def valid(p):
        return (p.is_file() and p.stat().st_size == item["bytes"] and
                models.sha256(p) == item["sha256"])

    if valid(path):
        return
    local = item["path"].startswith("demucs-mlx/")
    if path.exists() or (offline and not local):
        raise ValueError(f"offline, missing or conflicting model file {path.name}")
    part = path.with_name(path.name + ".mremix.part")
    if part.is_symlink():
        raise ValueError("refuse symlink in staging area")
    rel = urllib.parse.quote("/".join(Path(item["path"]).parts[1:]))
    if local:
        import tempfile
        path.parent.mkdir(exist_ok=True, parents=True)
        with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
            stage = Path(tmp) / path.name
            recover_demix(item, stage, offline)
            if not valid(stage) or root().stat().st_dev != dev:
                raise ValueError("reconstructed Demucs artifact does not match the lock")
            os.link(stage, path)
        return
    if item["path"].startswith("pymss/"):
        rev = models.SETTINGS["pymss_weights_revision"]
        urls = [f"https://huggingface.co/pymss-project/pymss-models/resolve/{rev}/{rel}",
                f"https://www.modelscope.cn/models/pymss-project/pymss-models/resolve/master/{rel}"]
    elif item["path"].startswith("all-in-one-mlx/"):
        rev = models.SETTINGS["all_in_one_revision"]
        urls = [f"https://raw.githubusercontent.com/ssmall256/all-in-one-mlx/{rev}/mlx-weights/{rel}"]
    else:
        raise ValueError("unknown artifact family")
    for i in range(4):
        if root().stat().st_dev != dev:
            raise OSError("model volume changed")
        path.parent.mkdir(parents=True, exist_ok=True)
        if not valid(part):
            p = subprocess.run(["curl", "-fsSL", "--proto", "=https", "--connect-timeout", "10",
                                "--speed-limit", "1024", "--speed-time", "30",
                                "-C", "-", "-o", str(part), urls[i % len(urls)]], check=False)
            if not valid(part):
                if p.returncode in (0, 33, 36):
                    part.unlink(missing_ok=True)
                time.sleep(i + 1)
                continue
        os.link(part, path)
        part.unlink()
        return
    raise OSError(f"cannot obtain verified bytes for {item['path']}")


def inventory(req, work):
    op = req["cmd"].split()[1]
    args = req["opts"]
    picked = select(req["inputs"], args.get("group"))
    if not picked:
        if op in ("fetch", "info"):
            raise ValueError("provide model name or --group base|extra|mega|restoration|pymss|all")
        picked = list(models.MODELS)
    dry = "dry-run" in args
    runtime = None
    if op == "test" or "device" in req:
        runtime = inference_runtime(req, picked)
    result = {}
    for name in picked:
        m = models.MODELS[name]
        base = root()
        installed = all((base / f["path"]).is_file() and
                        (base / f["path"]).stat().st_size == f["bytes"] for f in m["files"])
        r = dict(id=m["id"], engine=m["engine"], outputs=m["outputs"], rate=m["sample_rate"],
                 predicted=m.get("predicted"), bytes=sum(f["bytes"] for f in m["files"]),
                 size_match=installed, mlx_tested=m.get("verified", name in BASE))
        if m["engine"] == "pymss":
            r["approved"] = m.get("verified", name in BASE)
            r["result_order"] = models.output_order(m)
            r["family"] = m["model_type"]
            r["task"] = m.get("task", "separate")
            r["purpose"] = Path(m["files"][0]["path"]).parent.name
        if op == "info":
            r.update(m)
        if not dry and op in ("verify", "test", "fetch"):
            if op == "fetch":
                for f in m["files"]:
                    fetch(f, "offline" in args)
            models.verify(base, name)
            r.update(size_match=True, hash_verified=True)
            if op == "test":
                if m["engine"] == "pymss":
                    r["test"] = models.check_separator(base, name, runtime["device"])
                else:
                    r["test"] = models.check_structure(base, work)
        result[name] = r
    report = dict(models=result, dry_run=dry)
    if runtime is not None:
        report["inference"] = runtime
    return report


def inference_runtime(req, names):
    requires_mlx = any(models.MODELS[k]["engine"] != "pymss" for k in names)
    requested = req.get("device", "auto")
    allow_cpu = req.get("allow_cpu_fallback", False) is True
    if requires_mlx:
        # The frozen Harmonix assets are MLX-specific. Don't offer CPU or
        # another Torch device for an asset that cannot run on it.
        if requested not in ("auto", "mlx"):
            raise ValueError("Harmonix/demix require MLX; select --group pymss for portable models")
        runtime = models.runtime("mlx")
        runtime["requested_device"] = requested
        return runtime
    return models.runtime(requested, allow_cpu)


def decode(path, dest, resample, target=48000):
    import soundfile as sf
    import soxr
    import numpy as np
    x, sr = sf.read(path, dtype="float32", always_2d=True)
    if not len(x) or not np.all(np.isfinite(x)):
        raise ValueError("empty or non-finite input")
    n = len(x)
    if resample and x.shape[1] != 2:
        raise ValueError("expected stereo L/R")
    if resample and dest is None:
        return dict(sample_rate=sr, frames=n)
    if resample and sr != target:
        x = soxr.resample(x, sr, target, quality="VHQ")
    sf.write(dest, x, target if resample else sr, subtype="FLOAT", format="WAV")
    return dict(sample_rate=sr, frames=n, channels=x.shape[1], format=sf.info(path).subtype,
                output_frames=len(x), resampler="soxr VHQ" if resample and sr != target else None,
                version=soxr.__version__, compensated_delay_samples=0)


def convert_ir(path, dest, target):
    import numpy as np
    import soundfile as sf
    import soxr
    x, sr = sf.read(path, dtype="float64", always_2d=True)
    if not len(x) or not np.isfinite(x).all() or not 1 <= x.shape[1] <= 118:
        raise ValueError("invalid impulse response")
    # Resampling a convolution kernel must preserve its integral. Keep the
    # zero-delay tap exact (a unit impulse is an identity at either rate).
    direct = x[0].copy()
    x[0] = 0
    # soxr returns the rounded duration of its input. Give the last nonzero
    # tap room for the VHQ filter tail at the slower of the two clocks.
    # Count existing trailing silence once, using one span for all channels.
    guard = max(512, (512 * sr + target - 1) // target)
    tail = x[-guard:]
    active = np.flatnonzero(np.any(tail != 0, axis=1))
    padding = 0
    if active.size:
        padding = guard - (len(tail) - 1 - int(active[-1]))
    length = max(1, ((len(x) + padding) * target + sr // 2) // sr)
    y = np.zeros((length, x.shape[1]))
    for channel in range(x.shape[1]):
        samples = x[:, channel]
        if padding:
            samples = np.pad(samples, (0, padding))
        lane = soxr.resample(samples, sr, target, quality="VHQ")
        n = min(length, len(lane))
        y[:n, channel] = lane[:n] * (sr / target)
    y[0] += direct
    if not np.isfinite(y.astype("float32")).all():
        raise ValueError("nonfinite converted IR")
    sf.write(dest, y, target, subtype="FLOAT", format="WAV")
    return dict(version=soxr.__version__, frames=len(y))


def project_frame(seconds, rate):
    # Cast numpy timestamps to double before multiplying, as in the editor.
    return math.floor(float(seconds) * rate + 0.5)


def structure(path):
    import soundfile as sf
    import numpy as np
    info = sf.info(path)
    if info.samplerate not in (44100, 48000) or info.channels != 2:
        raise ValueError("structure requires stereo at 44100 or 48000 Hz")
    path = path.resolve()
    model_dir = root()
    with contextlib.chdir(os.environ["TMPDIR"]):
        data = models.structure(path, model_dir)
    sections, counts = [], {}
    for s in data.segments:
        label = str(s.label or "unknown")
        counts[label] = counts.get(label, 0) + 1
        start = max(project_frame(s.start, info.samplerate), 0)
        end = min(project_frame(s.end, info.samplerate), info.frames)
        if start < end:
            sections.append(dict(id=f"{label}_{counts[label]}", start=start, end=end))
    def samples(times):
        if not np.isfinite(times).all() or not (np.diff(times) > 0).all():
            raise ValueError("invalid beat timeline")
        frames = (project_frame(t, info.samplerate) for t in times)
        return [t for t in frames if 0 <= t < info.frames]
    return dict(sample_rate=info.samplerate, frames=info.frames, source_sha256=models.sha256(path),
                bpm=float(data.bpm), beats=samples(data.beats), downbeats=samples(data.downbeats),
                sections=sections, model="harmonix-all", seed=20261216,
                model_lock_sha256=models.sha256(models.LOCK))


def separate(path, dest, name, task, runtime, *, profile_start=None):
    import numpy as np
    import soundfile as sf
    import soxr
    key, = select([name], None)
    m = models.MODELS[key]
    if (m["engine"] != "pymss" or m.get("task", "separate") != task
            or not m.get("verified", key in BASE)):
        raise ValueError(f"model not approved for {task}")
    source, sr = sf.read(path, dtype="float32", always_2d=True)
    if sr not in (44100, 48000) or source.shape[1] != 2 or not np.isfinite(source).all():
        raise ValueError("expected finite 44.1/48 kHz stereo PCM")
    rate = m["sample_rate"]
    x = (source if sr == rate else soxr.resample(source, sr, rate, quality="VHQ")).T.copy()
    loading = time.perf_counter()
    with models.open_separator(key, root(), runtime["device"]) as sep:
        forward = time.perf_counter()
        parts, diagnostics, count = models.checked_infer(sep, m, x, runtime["device"])
        writing = time.perf_counter()
    dest.mkdir(exist_ok=False)
    entries = []
    for label, pcm in parts.items():
        if pcm.shape != x.T.shape or not np.isfinite(pcm).all():
            raise ArithmeticError("invalid separation output")
        y = pcm if sr == rate else soxr.resample(pcm, rate, sr, quality="VHQ")
        delta = len(y) - len(source)
        if abs(delta) > 1 or not np.isfinite(y).all():
            raise ArithmeticError("resampling length or numeric failure")
        if delta < 0:
            y = np.pad(y, ((0, -delta), (0, 0)))
        y = y[:len(source)]
        safe = "".join(c if c.isalnum() else "_" for c in label.lower()).strip("_")
        output = dest / (safe + ".wav")
        if output.exists() or not safe:
            raise ValueError("label collision")
        sf.write(output, y, sr, subtype="FLOAT")
        entries.append(dict(label=label, direct=label in m["predicted"], path=output.name,
                            sha256=models.sha256(output), resampled_excess=delta))
    if task == "restore":
        diagnostics.update(task=task, inference=m["inference"])
    if profile_start is not None:
        diagnostics["_worker_ms"] = dict(setup=(loading - profile_start) * 1000,
                                         load=(forward - loading) * 1000,
                                         inference=(writing - forward) * 1000,
                                         release_and_write=(time.perf_counter() - writing) * 1000)
    return dict(model=key, model_id=m["id"], **diagnostics, model_hashes=[f["sha256"] for f in m["files"]],
                model_rate=rate, **runtime, forward_calls=count,
                frames=len(source), sample_rate=sr, normalize=False, batch_size=1,
                resampler=None if sr == rate else "soxr VHQ", outputs=entries)


def main(q):
    if q["cmd"].startswith("models "):
        return inventory(q, Path(os.environ["TMPDIR"]))
    if q["cmd"] == "info":
        import soundfile as sf
        data = sf.info(q["path"])
        return dict(container=data.format, encoding=data.subtype, channels=data.channels,
                    sample_rate=data.samplerate, frames=data.frames)
    if q["cmd"] == "ir":
        return convert_ir(q["path"], q["dest"], q["rate"])
    if q["cmd"] in ("decode", "resample"):
        return decode(q["path"], q["dest"], q["cmd"] == "resample", q.get("rate", 48000))
    if q["cmd"] == "structure":
        runtime = inference_runtime(q, ["structure"])
        return dict(**structure(Path(q["path"])), inference=runtime)
    if q["cmd"] in ("separate", "restore"):
        start = time.perf_counter() if q.get("_profile") else None
        runtime = inference_runtime(q, select([q["model"]], None))
        return separate(Path(q["path"]), Path(q["dest"]), q["model"], q["cmd"], runtime,
                        profile_start=start)
    raise ValueError("unrecognized worker request")


if __name__ == "__main__":
    with contextlib.redirect_stdout(sys.stderr):
        answer = main(json.loads(sys.argv[1]))
    print(json.dumps(answer, allow_nan=False))
