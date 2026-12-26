"""Compare M0 estimates for one stereo stem on a shared 48 kHz timeline."""
import numpy as np
from scipy import fft, ndimage
N = 4096
H = N // 2
METHODS = ('joint_power_mask', 'complex_consistency', 'multichannel_wiener')


def covariance(s):
    """Unique entries of the Hermitian stereo outer product."""
    left, right = s[..., 0], s[..., 1]
    return abs(left)**2, abs(right)**2, left * np.conj(right)


def local(x):
    # Positive direct sums avoid sliding-sum cancellation near a silent band.
    a = ndimage.correlate1d(x, np.full(5, 0.2), axis=0, mode='nearest')
    return ndimage.correlate1d(a, np.full(3, 1/3), axis=1, mode='nearest')


def estimates(x, target, others):
    """One selected prior, the remaining priors, and a complex residual."""
    total = target.copy()
    a, d, b = covariance(target)
    power = a + d
    c00, c11, c01 = a.copy(), d.copy(), b.copy()
    for z in others:
        p, q, c = covariance(z)
        c00 += p
        c11 += q
        c01 += c
        total += z
    epsilon = 1e-16
    p_sum = c00 + c11
    u = np.maximum(0, (abs(x)**2).sum(axis=-1) - p_sum)
    sir_db = 10 * np.log10(np.maximum(power, epsilon) /
                            (np.maximum(p_sum - power, 0) + u + epsilon))
    dominance = np.clip((sir_db - 3) / 9, 0, 1)
    mask = dominance * power / (p_sum + u + epsilon)
    masked = mask[..., None] * x
    # The residual takes the unallocated correction in ambiguous bins.
    err = x - total
    p0, q0, c0 = covariance(err)
    share = dominance * power / (p_sum + p0 + q0 + epsilon)
    corrected = target + share[..., None] * err
    # 5 frames x 3 bins, including the residual covariance, trace-scaled loading.
    aa, dd, bb = local(c00 + p0), local(c11 + q0), local(c01 + c0)
    ridge = 1e-4 * (aa + dd) + 1e-12
    aa += ridge
    dd += ridge
    det = aa * dd - abs(bb)**2
    if np.any(det <= 0) or not np.isfinite(det).all():
        raise ArithmeticError('non-positive or nonfinite determinant')
    v0 = (dd * x[..., 0] - bb * x[..., 1]) / det
    v1 = (aa * x[..., 1] - np.conj(bb) * x[..., 0]) / det
    a, d, b = local(a), local(d), local(b)
    wiener = np.stack([a * v0 + b * v1, np.conj(b) * v0 + d * v1], axis=-1)
    return masked, corrected, wiener


def decompose(source, target, others, *, batch=64, bandlimit=True):
    """WOLA with two frames of covariance context on both sides of each block."""
    length = len(source)
    if not length or batch < 1:
        raise ValueError('empty input or batch')
    tracks = [source, target, *others]
    count = (length + H - 1) // H + 1
    padded = (count - 1) * H + N
    views = []
    for track in tracks:
        if track.shape != (length, 2) or not np.isfinite(track).all():
            raise ValueError('invalid stereo prior or timing')
        arr = np.pad(track, ((H, padded - H - length), (0, 0)))
        view = np.lib.stride_tricks.sliding_window_view(arr, N, axis=0)[::H]
        views.append(view.transpose(0, 2, 1))
    win = np.sqrt(np.hanning(N + 1)[:-1])[:, None]
    freqs = fft.rfftfreq(N, 1 / 48000)

    def ramp(lo, hi):
        return 0.5 - 0.5 * np.cos(np.pi * np.clip((freqs - lo) / (hi - lo), 0, 1))

    # Keep the low-frequency component on the front pair and taper near the model limit.
    band = (ramp(60, 120) * (1 - ramp(19000, 20000)))[:, None] if bandlimit else 1
    out = np.zeros((3, padded, 2), dtype=np.float64)
    norm = np.zeros((padded, 1), dtype=np.float64)
    for start in range(0, count, batch):
        end = min(start + batch, count)
        left, right = max(0, start - 2), min(count, end + 2)
        spectra = (fft.rfft(v[left:right] * win, axis=1) for v in views)
        results = estimates(next(spectra), next(spectra), spectra)
        for j, z in enumerate(results):
            block = fft.irfft(z[start-left:end-left] * band, n=N, axis=1) * win
            for i, y in enumerate(block, start):
                out[j, i*H:i*H+N] += y
                if j == 0:
                    norm[i*H:i*H+N] += win**2
    section = slice(H, H+length)
    if np.min(norm[section]) < 0.999999 or not np.isfinite(out).all():
        raise ArithmeticError('invalid synthesis')
    return (out[:, section] / norm[section]).astype('float32')


def main():
    """Reproduce the three diagnostic stems from existing frame-aligned priors."""
    import argparse
    import json
    from pathlib import Path

    import soundfile as sf

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mixture", type=Path)
    parser.add_argument("target", type=Path)
    parser.add_argument("others", nargs="*", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    paths = [args.mixture, args.target, *args.others]
    if len({p.resolve(strict=True) for p in paths}) != len(paths):
        parser.error("each input path must be unique")
    if args.out.exists():
        parser.error("output directory already exists")

    def read(path):
        x, rate = sf.read(path, dtype="float32", always_2d=True)
        if rate != 48000 or x.shape[1] != 2:
            parser.error(f"expected 48 kHz stereo, got {sf.info(path)}")
        return x

    source = read(args.mixture)
    candidates = decompose(source, read(args.target), [read(p) for p in args.others])
    errors = {}
    for name, stem in zip(METHODS, candidates, strict=True):
        residual = source - stem
        error = np.max(abs(source.astype("float64") - residual - stem))
        if not np.isfinite(error) or error >= 1e-6:
            raise ArithmeticError(f"{name}: reconstruction error {error}")
        errors[name] = float(error)

    args.out.mkdir()
    created = []
    try:
        for name, stem in zip(METHODS, candidates, strict=True):
            dest = args.out / (name + ".wav")
            with sf.SoundFile(dest, "x", 48000, 2, subtype="FLOAT") as f:
                created.append(dest)
                f.write(stem)
    except BaseException:
        for dest in created:
            dest.unlink(missing_ok=True)
        if not any(args.out.iterdir()):
            args.out.rmdir()
        raise
    print(json.dumps({"frames": len(source), "max_reconstruction_error": errors}))


if __name__ == "__main__":
    main()
