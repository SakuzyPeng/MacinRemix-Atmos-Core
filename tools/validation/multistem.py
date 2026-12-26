"""Shared stereo Wiener filter and complementary front routing for listening experiments."""

import numpy as np
from scipy import fft

from decompose import H, N, covariance, local


def wiener_block(mix, priors, selected):
    """Use a single regularized inverse for every selected track, including highly correlated ones."""
    remaining = mix.copy()
    power = np.zeros(mix.shape, dtype=np.float64)
    cross = np.zeros(mix.shape[:-1], dtype=np.complex128)
    matrices = {}
    for key, prior in priors:
        remaining -= prior
        l, r, c = covariance(prior)
        power[..., 0] += l
        power[..., 1] += r
        cross += c
        if key in selected:
            matrices[key] = (l, r, c)
    l, r, c = covariance(remaining)
    a = local(power[..., 0] + l)
    d = local(power[..., 1] + r)
    b = local(cross + c)
    loading = 1e-4 * (a + d) + 1e-12
    a += loading
    d += loading
    det = a * d - abs(b)**2
    if np.any(det <= 0) or not np.isfinite(det).all():
        raise ArithmeticError("invalid spatial covariance")
    v0 = (d * mix[..., 0] - b * mix[..., 1]) / det
    v1 = (a * mix[..., 1] - np.conj(b) * mix[..., 0]) / det
    for key in selected:
        l, r, c = matrices[key]
        b = local(c)
        yield key, np.stack([local(l) * v0 + b * v1, np.conj(b) * v0 + local(r) * v1], axis=-1)


def separate_set(mix, priors, selected, batch=48):
    """Inputs are synchronized float stereo at 48 kHz. Priors must be disjoint tree leaves."""
    selected = tuple(selected)
    n = len(mix)
    if mix.shape != (n, 2) or not np.isfinite(mix).all():
        raise ValueError("invalid working input")
    if n < 1 or batch < 1 or len(set(selected)) != len(selected) or not set(selected) <= priors.keys():
        raise ValueError("invalid input length, batch, or selection")
    if not selected:
        return {}
    count = (n + H - 1) // H + 1
    length = (count - 1) * H + N

    def frames(x):
        if x.shape != (n, 2) or not np.isfinite(x).all():
            raise ValueError("input must be finite, aligned stereo")
        pad = np.pad(x, ((H, length - n - H), (0, 0)))
        return np.lib.stride_tricks.sliding_window_view(pad, N, axis=0)[::H].transpose(0, 2, 1)

    original = frames(mix)
    tracks = {k: frames(x) for k, x in priors.items()}
    win = np.sqrt(np.hanning(N + 1)[:-1])[:, None]
    frequencies = fft.rfftfreq(N, 1 / 48000)

    def transition(lo, hi):
        return (1 - np.cos(np.pi * np.clip((frequencies - lo) / (hi - lo), 0, 1))) / 2

    band = (transition(60, 120) * (1 - transition(19000, 20000)))[:, None]
    outputs = {k: np.zeros((length, 2), np.float64) for k in selected}
    for start in range(0, count, batch):
        end = min(count, start + batch)
        lo, hi = max(0, start - 2), min(count, end + 2)
        block = fft.rfft(original[lo:hi] * win, axis=1)
        estimates = ((k, fft.rfft(v[lo:hi] * win, axis=1)) for k, v in tracks.items())
        for k, spec in wiener_block(block, estimates, selected):
            data = fft.irfft(spec[start-lo:end-lo] * band, n=N, axis=1) * win
            # Adjacent periodic Hann windows sum to unity at this half-window hop.
            for i, frame in enumerate(data, start):
                outputs[k][i*H:i*H+N] += frame
    for k, out in outputs.items():
        if not np.isfinite(out).all():
            raise ArithmeticError("invalid synthesized stem")
        outputs[k] = out[H:H+n].astype("float32")
    return outputs


def route(mix, pairs, center=None):
    """Emit residual LR, optional common vocal (equal-power C), then the movable pairs."""
    pairs = tuple(pairs)
    n = len(mix)
    if mix.shape != (n, 2) or not n or not np.isfinite(mix).all():
        raise ValueError("invalid working input")
    if any(x.shape != mix.shape or not np.isfinite(x).all() for x in pairs):
        raise ValueError("invalid pair")
    if center is not None and (center.shape != (n,) or not np.isfinite(center).all()):
        raise ValueError("invalid center")
    reconstruction = np.zeros((n, 2), dtype=np.float64)
    channels = []
    if center is not None:
        mono = (center.astype(np.float64) * np.sqrt(2)).astype(np.float32)
        reconstruction += mono[:, None].astype(np.float64) / np.sqrt(2)
        channels.append(mono)
    for pair in pairs:
        value = pair.astype(np.float32, copy=False)
        reconstruction += value
        channels.append(value)
    residual = (mix - reconstruction).astype(np.float32)
    error = abs((reconstruction + residual) - mix)
    peak = float(error.max())
    if not peak < 1e-6:
        raise ArithmeticError("reconstruction tolerance exceeded")
    return np.column_stack([residual, *channels]), peak
