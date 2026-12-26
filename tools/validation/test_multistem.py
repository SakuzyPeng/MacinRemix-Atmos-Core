import unittest

import numpy as np

from decompose import N, decompose
from multistem import route, separate_set


class MultiStemTests(unittest.TestCase):
    def setUp(self):
        self.a, self.b, self.residual = np.random.default_rng(8).normal(
            0, 0.04, (3, N * 4 + 89, 2)
        ).astype("float32")
        self.mix = self.a + self.b + self.residual
        self.priors = {"a": self.a, "b": self.b}

    def test_zero_selection_preserves_both_channels(self):
        self.assertEqual(separate_set(self.mix, {}, []), {})
        out, err = route(self.mix, [])
        np.testing.assert_array_equal(out, self.mix)
        self.assertEqual(err, 0)

    def test_shared_inverse_matches_individual_estimates(self):
        stems = separate_set(self.mix, self.priors, ["a", "b"], batch=4)
        for a, b in [("a", "b"), ("b", "a")]:
            single = decompose(self.mix, self.priors[a], [self.priors[b]])[2]
            np.testing.assert_allclose(stems[a], single, atol=1e-7, rtol=0)
        other = separate_set(self.mix, self.priors, ["b", "a"], batch=1)
        for name in stems:
            np.testing.assert_array_equal(other[name], stems[name])

    def test_center_foldback_and_pair_order(self):
        center = self.a.mean(axis=1)
        out, err = route(self.mix, [self.b], center)
        self.assertEqual(out.shape, (len(self.mix), 5))
        np.testing.assert_array_equal(out[:, 3:], self.b)
        np.testing.assert_allclose(out[:, 2] / np.sqrt(2), center, atol=1e-7)
        np.testing.assert_allclose(
            out[:, :2] + out[:, 2:3] / np.sqrt(2) + out[:, 3:], self.mix, atol=1e-7
        )
        self.assertLess(err, 1e-6)

    def test_low_band_stays_in_front(self):
        t = np.arange(12 * N) / 48000
        x = np.sin(2 * np.pi * 32 * t)
        y = np.column_stack((x, -x)).astype("float32")
        z = separate_set(y, {"bass": y}, ["bass"])["bass"]
        self.assertLess(np.max(np.abs(z[N:-N])), 0.002)
        self.assertLess(route(y, [z])[1], 1e-6)

    def test_short_silence_and_invalid_inputs(self):
        for n in (1, 23, N + 1):
            x = np.zeros((n, 2), dtype="float32")
            self.assertFalse(separate_set(x, {"a": x}, ["a"])["a"].any())
        for names in (["a", "a"], ["unknown"]):
            with self.assertRaises(ValueError):
                separate_set(self.mix, self.priors, names)
        with self.assertRaises(ValueError):
            route(self.mix, [self.a[:-1]])
        with self.assertRaises(ValueError):
            route(self.mix, [], self.a)
        with self.assertRaises(ValueError):
            separate_set(self.mix * np.nan, {}, [])


if __name__ == "__main__":
    unittest.main()
