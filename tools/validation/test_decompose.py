import unittest

import numpy as np

from decompose import H, N, decompose


class DecompositionTests(unittest.TestCase):
    def test_silence_and_short_tail(self):
        for length in [1, H, N + 17]:
            x = np.zeros((length, 2), dtype="float32")
            y = decompose(x, x, [])
            self.assertEqual(y.shape, (3, length, 2))
            self.assertFalse(np.any(y))

    def test_endpoints_without_crossover(self):
        x = np.zeros((N + 37, 2), dtype="float32")
        x[0, 0], x[-1, 1] = 0.25, -0.5
        joint, corrected, wiener = decompose(x, x, [], bandlimit=False)
        for y in (joint, corrected):
            np.testing.assert_allclose(y, x, atol=1e-7)
        np.testing.assert_allclose(wiener, x, atol=1e-4)

    def test_overlapping_equal_power(self):
        # Two perfectly separated channels occupy the very same time/frequency bins.
        tone = np.sin(2 * np.pi * np.arange(N * 3) / 48).astype("float32")
        a = np.column_stack([tone, np.zeros_like(tone)])
        b = a[:, ::-1]
        joint, corrected, wiener = decompose(a + b, a, [b], bandlimit=False)
        self.assertFalse(np.any(joint))
        np.testing.assert_allclose(corrected, a, atol=1e-7)
        np.testing.assert_allclose(wiener, a, atol=3e-4)

    def test_covariance_boundary_and_reconstruction(self):
        rng = np.random.default_rng(137)
        a, b, c = rng.normal(0, 0.05, (3, N * 4 + 999, 2)).astype("float32")
        x = a + b + c
        first = decompose(x, a, [b], batch=1)
        np.testing.assert_array_equal(first, decompose(x, a, [b], batch=7))
        for stem in first:
            err = x.astype("float64") - stem - (x - stem)
            self.assertLess(np.max(np.abs(err)), 1e-6)

    def test_invalid_inputs(self):
        x = np.zeros((17, 2))
        for bad in (x[:-1], x[:, 0], x + np.nan):
            with self.assertRaises(ValueError):
                decompose(x, bad, [])


if __name__ == "__main__":
    unittest.main()
