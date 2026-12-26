"""Build a mono kick, note and accent layer on the analysis clock."""
import numpy as np
from scipy import signal, ndimage

RATE = 48000
SUB = 2400
FACTOR = RATE // SUB


def mono_sub(x):
    return signal.resample_poly(x.mean(axis=1, dtype=np.float64), 1, FACTOR)


def filtered(x, lo, hi, order=4):
    sos = signal.butter(order, (lo, hi), fs=SUB, output="sos", btype="bandpass")
    return signal.sosfiltfilt(sos, x)


def envelope(x):
    return np.sqrt(np.maximum(0, ndimage.gaussian_filter1d(x**2, SUB * 0.010)))


def build(kick, bass, bars, config):
    t = np.arange(len(kick)) / SUB
    hits = envelope(filtered(kick, 23, 106, 6))
    peaks = signal.find_peaks(hits, height=config["threshold"], distance=round(0.165 * SUB),
                              prominence=config["prominence"])[0]
    times, levels = np.asarray(config["automation"], dtype=np.float64).T
    opening = np.interp(t, times, levels, left=0, right=0)
    gate, accent = np.zeros_like(t), np.zeros_like(t)
    bodies = filtered(kick, 28, 71)
    notes = filtered(bass, 26, 64)
    events = []
    accents = np.asarray(config["accents"])
    bars = np.asarray(bars)
    for p in peaks:
        if opening[p] == 0:
            continue
        start = max(0, p - round(.065 * SUB))
        strong = np.any(np.abs(accents - start / SUB) < .083)
        first = np.any(np.abs(bars - start / SUB) < .076)
        end = min(len(t), start + round(.32 * SUB))
        region = slice(start, end)
        s = t[region] - t[start]
        # Smooth attacks and finite tails keep the space between notes clear.
        g = np.sin(np.minimum(s / .024, 1) * np.pi / 2)**2
        g *= np.cos(np.clip((s - .135) / .165, 0, 1) * np.pi / 2)**2
        level = 1.17 if strong else (1.085 if first else 1.0)
        gate[region] = np.maximum(gate[region], g * level)
        kind = "accent" if strong else ("downbeat" if first else "hit")
        events.append(dict(sample=int(start * FACTOR), kind=kind))
        if not (strong or first):
            continue
        # A short downward sweep, aligned to the kick's phase in the hit window.
        shape = np.sin(np.minimum(s/.034, 1)*np.pi/2)**2 * np.exp(-np.maximum(s-.037, 0)/.084)
        shape *= np.cos(np.clip((s-.175)/.103, 0, 1)*np.pi/2)**2
        hz = config['floor_hz']
        angle = 2*np.pi*(hz*s + (config['top_hz']-hz)*.053*(1-np.exp(-s/.053)))
        oscillator = shape * np.exp(1j*angle)
        phase = np.angle(np.vdot(oscillator, bodies[region]))
        scale = config['accent_strength'] if strong else config['downbeat_strength']
        accent[region] += scale * min(.23, hits[p]) * np.real(oscillator * np.exp(1j*phase))
    weight = config['kick_send'] * bodies * gate
    duck = 1 - config['duck'] * np.minimum(gate, 1)
    clean = np.clip((envelope(notes)-.001)/.006, 0, 1)
    sustain = config['bass_send'] * notes * duck * clean
    return np.stack([weight, sustain, accent]) * opening, events


def bandlimit(y):
    taps = signal.firwin(801, 92, fs=SUB, window=('kaiser', 10.0))
    highpass = signal.butter(6, 23, btype='highpass', fs=SUB, output='sos')
    return signal.fftconvolve(signal.sosfiltfilt(highpass, y), taps, mode='same')


def upsample(y, n, delay):
    pcm = signal.resample_poly(y, FACTOR, 1, window=('kaiser', 10.0))
    z = np.zeros(n, dtype=np.float64)
    z[delay:] = pcm[:n-delay]
    z[abs(z) < 1e-11] = 0
    return z.astype("float32")


def validate(config, frames):
    keys = {"threshold", "prominence", "kick_send", "bass_send", "duck",
            "floor_hz", "top_hz", "accent_strength", "downbeat_strength"}
    if set(config) != keys | {"automation", "accents", "silent_s", "delay_samples", "schema_version"}:
        raise ValueError("unrecognized LFE recipe fields")
    if config["schema_version"] != 1 or frames < RATE:
        raise ValueError("unsupported LFE recipe or duration")
    if any(not np.isfinite(config[k]) or config[k] < 0 for k in keys):
        raise ValueError("expected non-negative finite parameters")
    if not 23 <= config["floor_hz"] < config["top_hz"] <= 90 or config["duck"] > 1:
        raise ValueError("invalid sweep or ducking range")
    delay = config["delay_samples"]
    if type(delay) is not int or not 0 <= delay < frames:
        raise ValueError("invalid LFE delay")
    times, levels = np.asarray(config["automation"], dtype=np.float64).T
    if (len(times) < 2 or times[0] < 0 or times[-1] > frames / RATE
            or levels[0] != 0 or levels[-1] != 0 or not np.all(np.diff(times) > 0)
            or not np.isfinite(levels).all() or np.any(levels < 0)):
        raise ValueError("invalid LFE envelope")
    for start, end in config["silent_s"]:
        if not 0 <= start < end <= frames / RATE:
            raise ValueError("invalid LFE mute interval")
    if any(not 0 <= x < frames / RATE for x in config["accents"]):
        raise ValueError("invalid LFE accent time")


def arrange(kick, bass, bars, config):
    """Author one pre-master lane, leaving every existing object untouched."""
    if (kick.shape != bass.shape or kick.ndim != 2 or kick.shape[1] != 2
            or not np.isfinite(kick).all() or not np.isfinite(bass).all()):
        raise ValueError("expected aligned, finite stereo inputs")
    validate(config, len(kick))
    parts, events = build(mono_sub(kick), mono_sub(bass), bars, config)
    audio = upsample(bandlimit(parts.sum(axis=0)), len(kick), config["delay_samples"])
    for start, end in config["silent_s"]:
        lo, hi = round(start * RATE), round(end * RATE)
        # Hard silence is allowed only where the filter tails have already decayed.
        if np.max(np.abs(audio[lo:hi]), initial=0) > 1e-7:
            raise ValueError("LFE mute would truncate a signal")
        audio[lo:hi] = 0
    if not np.isfinite(audio).all():
        raise ArithmeticError("non-finite LFE")
    return audio, events
