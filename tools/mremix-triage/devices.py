"""Inference device selection. This module is also imported by file-only commands."""

from __future__ import annotations

import sys
from importlib.util import find_spec

DEVICES = ("auto", "mlx", "cuda", "rocm", "mps", "cpu")


def choose(requested: str, accelerators: list[str], allow_cpu: bool) -> str:
    if requested not in DEVICES:
        raise ValueError(f"unknown inference device {requested}")
    if requested != "auto":
        if allow_cpu:
            raise ValueError("--allow-cpu-fallback requires --device auto")
        if requested != "cpu" and requested not in accelerators:
            raise RuntimeError(f"requested device {requested} unavailable, no fallback")
        return requested
    if accelerators:
        return accelerators[0]
    if allow_cpu:
        return "cpu"
    raise RuntimeError(
        "no supported accelerator; specify --device cpu or --allow-cpu-fallback to permit CPU inference"
    )


def accelerators(torch) -> list[str]:
    found = []
    if torch.backends.mps.is_available():
        if sys.platform == "darwin" and find_spec("mlx") is not None:
            found.append("mlx")
        found.append("mps")
    if torch.cuda.is_available():
        # ROCm uses the torch.cuda API. Do not conflate a HIP build with CUDA.
        if torch.version.hip:
            found.append("rocm")
        elif torch.version.cuda:
            found.append("cuda")
    return found


def torch_device(device: str) -> str:
    return {"mlx": "mps", "rocm": "cuda"}.get(device, device)


def resolve(requested: str, allow_cpu: bool = False) -> str:
    import torch

    device = choose(
        requested, [] if requested == "cpu" else accelerators(torch), allow_cpu
    )
    if device == "mlx":
        import mlx.core as mx

        if not mx.metal.is_available() or mx.default_device() != mx.gpu:
            raise RuntimeError("MLX requires a Metal GPU")
    return device


# pymss-core 0.1.20's HTDemucs helper unconditionally moves MPS spectra to
# CPU. The pinned Torch build supports both operations natively. Override
# just these two imports for the duration of the MPS HTDemucs forward pass.
def mps_spectro(x, n_fft, hop_length):
    import torch

    window = torch.hann_window(n_fft, device=x.device, dtype=x.dtype)
    z = torch.stft(
        x.flatten(0, -2),
        n_fft,
        hop_length,
        window=window,
        normalized=True,
        return_complex=True,
    )
    return z.reshape(*x.shape[:-1], *z.shape[-2:])


def mps_ispectro(z, hop_length, length):
    import torch

    n_fft = 2 * (z.shape[-2] - 1)
    window = torch.hann_window(n_fft, device=z.device, dtype=z.real.dtype)
    x = torch.istft(
        z.flatten(0, -3),
        n_fft,
        hop_length,
        window=window,
        length=length,
        normalized=True,
    )
    return x.reshape(*z.shape[:-2], length)
