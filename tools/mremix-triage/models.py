"""Check frozen MacinRemix model assets and test the selected inference backend."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import tempfile
from contextlib import ExitStack, contextmanager
from fractions import Fraction
from importlib import metadata, resources
from pathlib import Path
from unittest.mock import patch

import devices

HERE = Path(__file__).resolve().parent
LOCK = HERE / "models.lock.json"
SETTINGS = json.loads(LOCK.read_text(encoding="utf-8"))
MODELS = SETTINGS["models"]
_VOLUMES = Path("/Volumes")


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def model_root() -> Path:
    """Never create a local directory in place of a disconnected drive."""
    configured = os.environ.get("MREMIX_MODEL_DIR")
    if not configured:
        raise OSError("未设置模型目录，请用 MREMIX_MODEL_DIR 指定。")
    root = Path(configured).expanduser()
    if not root.is_dir():
        raise OSError(f"模型目录不可用 {root}")
    root = root.resolve(strict=True)
    # resolve() can preserve case variants and the APFS Data volume spelling.
    if os.name == "posix" and _VOLUMES.is_dir():
        for volume in (root, *root.parents):
            if volume.parent.samefile(_VOLUMES):
                if not volume.is_mount():
                    raise OSError(f"卷未挂载 {volume}")
                break
    return root


def verify(root: Path, name: str) -> list[Path]:
    checked = []
    for item in MODELS[name]["files"]:
        path = (root / item["path"]).resolve(strict=True)
        if not path.is_relative_to(root) or not path.is_file():
            raise ValueError(f"无效模型路径 {path}")
        if path.stat().st_size != item["bytes"] or sha256(path) != item["sha256"]:
            raise ValueError(f"模型文件大小或 SHA-256 不匹配 {path}")
        checked.append(path)
    return checked


def verify_runtime(device: str) -> dict:
    lock = HERE / ("requirements-macos-arm64.txt" if device == "mlx" else "requirements-torch.txt")
    versions = {"python": sys.version.split()[0]}
    for line in lock.read_text().splitlines():
        package, version = line.split("==")
        installed = metadata.version(package)
        # CUDA and ROCm wheels can include a local build tag such as +cuXXX.
        public = installed.partition("+")[0] if package == "torch" and device != "mlx" else installed
        if public != version:
            raise ValueError(f"{package} 版本不匹配，要求 {version}，当前 {installed}")
        if package in ("torch", "pymss", "pymss-core", "numpy", "soxr", "mlx", "soundfile"):
            versions[package] = installed
    catalog = resources.files("pymss") / "resources" / "model_catalog.json"
    if hashlib.sha256(catalog.read_bytes()).hexdigest() != SETTINGS["pymss_catalog_sha256"]:
        raise ValueError("pymss 随包目录与模型锁不匹配")
    if device in ("cuda", "rocm"):
        import torch
        versions[device] = torch.version.hip if device == "rocm" else torch.version.cuda
    return dict(runtime=sha256(lock), versions=versions)


def runtime(requested: str, allow_cpu: bool = False) -> dict:
    device = devices.resolve(requested, allow_cpu)
    return dict(requested_device=requested, device=device, backend="mlx_full" if device == "mlx" else "torch",
                cpu_fallback=requested == "auto" and device == "cpu",
                precision="float32", **verify_runtime(device))


@contextmanager
def open_separator(name: str, root: Path | None = None, device: str = "auto"):
    """Load a verified local pair, bypassing online catalog lookup and downloads."""
    import torch
    from pymss import MSSeparator

    device = devices.resolve(device)
    entry = MODELS[name]
    if entry["engine"] != "pymss":
        raise ValueError(f"{name} 不是 pymss 模型")
    config, weights = verify(root or model_root(), name)
    # The six-stem .th references its training class as metadata only.
    # Keep torch's restricted loader even when pymss requests weights_only=False.
    allowed = []
    if entry["model_type"] == "htdemucs":
        allowed = [(type("HTDemucs", (), {}), "demucs.htdemucs.HTDemucs"), Fraction]
    with ExitStack() as stack:
        if entry.get("task") == "restore":
            # The checkpoint metadata contains this string subclass. Never let
            # pymss redirect a verified file to an adjacent, unpinned sidecar.
            allowed = [torch.torch_version.TorchVersion]
            stack.enter_context(patch("pymss.separator._apollo_state_dict_path", return_value=str(weights)))
        stack.enter_context(patch.dict(os.environ, {"TORCH_FORCE_WEIGHTS_ONLY_LOAD": "1"}))
        stack.enter_context(torch.serialization.safe_globals(allowed))
        params = SETTINGS["pymss_inference"] | entry.get("inference", {})
        if device != "mlx":
            params.update(use_amp=False, mps_model_backend="torch", mps_attention_backend="torch")
            if device in ("cuda", "rocm"):
                torch.set_float32_matmul_precision("highest")
                torch.backends.cudnn.allow_tf32 = False
        separator = MSSeparator(
            entry["model_type"], str(weights), str(config), device=device,
            store_dirs={}, inference_params=params,
        )
    with separator:
        if entry.get("task") == "restore":
            params = entry["inference"]
            if (separator.config.audio.chunk_size != params["chunk_size"]
                    or separator.config.inference.overlap_size != params["overlap_size"]):
                raise ValueError(f"{name} 推理分块与清单不匹配")
        model = separator.model
        if torch.device(separator.device).type != devices.torch_device(device):
            raise RuntimeError(f"{name}: expected {device}, got {separator.device}")
        backend = getattr(model, "mps_model_backend", "torch")
        if device == "mlx":
            if backend != "mlx_full" or getattr(model, "mps_model_compute_dtype", None) != torch.float32:
                raise RuntimeError(f"{name} 未使用 MLX FP32")
        elif backend != "torch" or separator.config.inference.get("use_amp") is not False:
            raise RuntimeError(f"{name}: expected Torch FP32")
        if list(separator.config.training.instruments) != entry.get("config_outputs", entry["outputs"]):
            raise ValueError(f"{name} 输出标签或顺序不匹配")
        cfg = separator.config
        rate = cfg.audio.get("sample_rate", cfg.training.get("samplerate"))
        if rate != entry["sample_rate"]:
            raise ValueError(f"{name} 采样率不匹配")
        target = cfg.training.target_instrument
        if ([target] if target else list(cfg.training.instruments)) != entry["predicted"]:
            raise ValueError(f"{name} 预测声部与清单不匹配")
        yield separator


def structure(audio: Path, root: Path | None = None):
    """Run Harmonix with the already converted local four-stem Demucs."""
    import allin1_mlx

    allin1_mlx.configure()
    from demucs_mlx import model_converter
    from demucs_mlx.mlx_convert import load_mlx_model

    root = root or model_root()
    verify(root, "structure")
    verify(root, "demix")

    def load(name):
        if name != MODELS["demix"]["id"]:
            raise ValueError(f"意外的曲式预分轨模型 {name}")
        return load_mlx_model(name, cache_dir=str(root / "demucs-mlx"),
                              auto_convert=False, verbose=False)

    # demucs-mlx 1.4.14 has no directory option on its public Separator.
    with patch.object(model_converter, "get_mlx_model", load):
        return allin1_mlx.analyze(
            str(audio), model=MODELS["structure"]["id"],
            mlx_weights_dir=root / "all-in-one-mlx", demix_seed=20261216,
            multiprocess=False, mlx_in_memory=True, visualize=False, sonify=False,
        )


def signal(frames):
    import numpy as np

    t = np.arange(frames) / 48000
    phase = t % 0.5
    kick = np.cos(2 * np.pi * (65 * phase - 27 * phase**2)) * np.exp(-25 * phase)
    tone = np.sin(2 * np.pi * 220 * t) + 0.5 * np.sin(2 * np.pi * 330 * t)
    left = 0.08 * tone + 0.3 * kick
    right = 0.1 * np.cos(2 * np.pi * 440 * t) + 0.25 * kick
    return np.column_stack((left, right)).astype("float32")


def output_order(entry):
    """pymss returns the predicted stem first, then the named complement."""
    return entry["predicted"] + [x for x in entry["outputs"] if x not in entry["predicted"]]


def infer(separator, entry, x):
    """Apollo predicts one signal. Do not synthesize the YAML's addition track."""
    if entry.get("task") != "restore":
        return separator.separate(x, pbar=False), {}
    import numpy as np

    parts = separator.separate(x, pbar=False, stems=["restored"])
    if list(parts) != ["restored"]:
        raise ValueError("unexpected restoration outputs")
    y = parts["restored"]
    if y.shape != x.T.shape or not np.isfinite(y).all():
        raise ArithmeticError("invalid restoration output")
    # Apollo may emit a small learned bias on digital silence. Check the raw
    # samples first, then preserve each completely silent input channel.
    silent = ~np.any(x, axis=1)
    peak = float(np.max(np.abs(y[:, silent]), initial=0))
    if silent.any():
        y = y.copy()
        y[:, silent] = 0
        parts["restored"] = y
    return parts, dict(silent_channels=np.flatnonzero(silent).tolist(), raw_silence_peak=peak)


def checked_infer(sep, entry, x, device):
    """Check raw forwards before pymss can sanitize the overlap-add result."""
    import numpy as np

    calls = 0
    sanitize = np.nan_to_num

    def guard(y, *args, **kwargs):
        if not np.isfinite(y).all():
            raise ArithmeticError("nonfinite overlap-add")
        return sanitize(y, *args, **kwargs)

    with ExitStack() as stack:
        stack.enter_context(patch.object(np, "nan_to_num", guard))
        if device == "mlx":
            import mlx.core as mx
            forward = sep.model.mlx_forward_mx

            def checked(batch):
                nonlocal calls
                raw = forward(batch)
                if raw.dtype != mx.float32 or not mx.all(mx.isfinite(raw)).item():
                    raise ArithmeticError("invalid MLX FP32 network output")
                calls += 1
                return raw

            stack.enter_context(patch.object(sep.model, "mlx_forward_mx", checked))
        else:
            import torch

            if device == "mps" and entry["model_type"] == "htdemucs":
                from pymss_core.modules import demucs4ht
                stack.enter_context(patch.object(demucs4ht, "spectro", devices.mps_spectro))
                stack.enter_context(patch.object(demucs4ht, "ispectro", devices.mps_ispectro))

            def observe(module, inputs, raw):
                nonlocal calls
                for t in (inputs[0], raw):
                    if (not isinstance(t, torch.Tensor) or t.device.type != devices.torch_device(device)
                            or t.dtype != torch.float32):
                        raise RuntimeError(f"expected {device} FP32 network tensors")
                if not torch.isfinite(raw).all().item():
                    raise ArithmeticError("nonfinite network output")
                calls += 1

            stack.callback(sep.model.register_forward_hook(observe).remove)
        parts, diagnostics = infer(sep, entry, x)
    if not calls or list(parts) != output_order(entry):
        raise ArithmeticError("backend, channel or label mismatch")
    return parts, diagnostics, calls


def check_separator(root, name, device):
    import numpy as np
    import soxr

    source = signal(96037)
    entry = MODELS[name]
    rate = entry["sample_rate"]
    x = soxr.resample(source, 48000, rate).T.copy()
    with open_separator(name, root, device) as sep:
        result, _, audio_calls = checked_infer(sep, entry, x, device)
        quiet, diagnostics, silent_calls = checked_infer(sep, entry, np.zeros_like(x), device)
        if list(quiet) != list(result) or any(
            v.shape != x.T.shape or np.any(v) for v in quiet.values()
        ):
            raise ValueError(f"{name} 全静音输入结果异常")
        peaks = {}
        for label, pcm in result.items():
            if pcm.shape != x.T.shape or not np.isfinite(pcm).all():
                raise ValueError(f"{name}/{label} 非有限或帧数、声道数异常")
            restored = soxr.resample(pcm, rate, 48000)
            if restored.shape != source.shape or not np.isfinite(restored).all():
                raise ValueError(f"{name}/{label} 返回 48 kHz 后异常")
            peaks[label] = float(np.max(np.abs(pcm)))
        if not any(peaks[k] > 0 for k in MODELS[name]["predicted"]):
            raise ValueError(f"{name} 预测输出全部为零")
        return dict(backend="mlx_full" if device == "mlx" else "torch", device=device, dtype="float32",
                    forward_calls=audio_calls + silent_calls, silence_ok=True,
                    input_frames=len(source), model_frames=x.shape[1], peaks=peaks, **diagnostics)


def check_structure(root, work):
    import numpy as np
    import soundfile as sf

    audio = work / "pulse.wav"
    sf.write(audio, signal(16 * 48000), 48000, subtype="FLOAT")
    result = structure(audio, root)
    if not result.segments or not result.beats or not result.downbeats:
        raise ValueError("曲式结果缺少拍点、小节或段落")
    for times in (result.beats, result.downbeats):
        if not np.isfinite(times).all() or not (np.diff(times) > 0).all():
            raise ValueError("拍点时间异常")
    if not 119 <= result.bpm <= 121:
        raise ValueError(f"120 BPM 合成输入测得 {result.bpm} BPM")
    return dict(backend="mlx", bpm=int(result.bpm), beats=len(result.beats),
                downbeats=len(result.downbeats), segments=len(result.segments))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true", help="运行合成立体声和节拍测试")
    parser.add_argument("--report", type=Path, help="另存一份 JSON 报告，拒绝覆盖")
    args = parser.parse_args()
    if args.report and args.report.exists():
        parser.error("报告文件已存在")
    root = model_root()
    print(f"模型目录 {root}", flush=True)
    results = {}
    if args.smoke:
        verify_runtime(devices.resolve("mlx"))
    with tempfile.TemporaryDirectory(prefix="mremix-check-") as temp:
        work = Path(temp)
        os.environ.update(PYMSS_CATALOG_OFFLINE="1", HF_HUB_OFFLINE="1",
                          NUMBA_CACHE_DIR=str(work / "numba"), MPLCONFIGDIR=str(work / "mpl"))
        for name, entry in MODELS.items():
            if args.smoke and entry["engine"] == "pymss":
                results[name] = check_separator(root, name, "mlx")
            elif args.smoke and name == "structure":
                results[name] = check_structure(root, work)
            else:
                verify(root, name)
                results[name] = {"files_verified": len(entry["files"])}
            print(f"OK {name}  {entry['id']}", flush=True)
    report = {"lock_sha256": sha256(LOCK), "smoke": args.smoke, "models": results}
    if args.smoke:
        report["runtime_sha256"] = sha256(HERE / "requirements-macos-arm64.txt")
    if args.report:
        with args.report.open("x", encoding="utf-8") as stream:
            json.dump(report, stream, indent=2, allow_nan=False)
            stream.write("\n")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, ArithmeticError, RuntimeError, ImportError) as exc:
        sys.exit(str(exc))
