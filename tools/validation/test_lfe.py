import unittest

import numpy as np
from scipy import signal

from lfe import RATE, arrange, build, mono_sub


class LfeTests(unittest.TestCase):
    def setUp(self):
        t = np.arange(3 * RATE + 11) / RATE
        a = np.zeros_like(t)
        for event in (0.55, 1.55, 2.55):
            a += 0.24 * np.exp(-((t - event) / 0.046)**2) * np.cos(2*np.pi*45*t)
        self.kick = np.column_stack([a, a]).astype("float32")
        b = 0.07 * np.cos(2*np.pi*58*t)
        self.bass = np.column_stack([b, b]).astype("float32")
        self.bars = [1.5, 2.5]
        self.config = {
            "schema_version": 1, "delay_samples": 170, "threshold": 0.037, "prominence": 0.021,
            "kick_send": 0.71, "bass_send": 0.29, "duck": 0.76, "floor_hz": 34, "top_hz": 58,
            "accent_strength": 0.72, "downbeat_strength": 0.36, "accents": [2.5],
            "automation": [[0, 0], [0.32, 1], [2.7, 1], [3, 0]], "silent_s": [],
        }

    def test_signal_and_repeatability(self):
        a, events = arrange(self.kick, self.bass, self.bars, self.config)
        b, _ = arrange(self.kick, self.bass, self.bars, self.config)
        np.testing.assert_array_equal(a, b)
        self.assertEqual(a.shape, (len(self.bass),))
        self.assertEqual([e["kind"] for e in events], ["hit", "downbeat", "accent"])
        self.assertFalse(a[:170].any())
        self.assertGreater(float(np.max(abs(a))), 0.04)
        f, p = signal.welch(a, RATE, nperseg=48000)
        self.assertLess(p[f > 120].sum() / p.sum(), 10**(-45/10))

    def test_ducking_and_accent(self):
        x, y = mono_sub(self.kick), mono_sub(self.bass)
        parts, _ = build(x, y, self.bars, self.config)
        full, _ = build(x, y, self.bars, dict(self.config, duck=0))
        self.assertLess(np.linalg.norm(parts[1]), np.linalg.norm(full[1]))
        a, b, c = [np.linalg.norm(parts[2, i:i+2400]) for i in (0, 2400, 4800)]
        self.assertEqual(a, 0)
        self.assertGreater(b, 0)
        self.assertGreater(c, b)

    def test_empty_mix_and_break(self):
        z = np.zeros_like(self.kick)
        out, events = arrange(z, z, [], self.config)
        self.assertFalse(out.any())
        self.assertEqual(events, [])
        cfg = dict(self.config, automation=[[0, 0], [1.4, 0], [1.5, 1], [3, 0]],
                   silent_s=[[0, 1]])
        out, events = arrange(self.kick, self.bass, self.bars, cfg)
        self.assertFalse(out[:RATE].any())
        self.assertEqual(len(events), 2)

    def test_bad_recipes_or_audio(self):
        for params in ({"automation": [[0, 0], [1, 1], [1, 0]]}, {"silent_s": [[0, 2]]},
                       {"floor_hz": 75}, {"delay_samples": -1}, {"kick_send": np.nan},
                       {"unsupported": True}):
            with self.assertRaises(ValueError):
                arrange(self.kick, self.bass, self.bars, dict(self.config, **params))
        for audio in (self.bass[:-1], self.bass * np.nan, self.bass[:, 0]):
            with self.assertRaises(ValueError):
                arrange(self.kick, audio, self.bars, self.config)


if __name__ == "__main__":
    unittest.main()
