"""The restoration adapter has one output and never fabricates a complement."""
import sys
from pathlib import Path
import unittest
from unittest.mock import Mock

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "mremix-triage"))
import backend
import models


class Restoration(unittest.TestCase):
    def test_group(self):
        group = backend.select([], "restoration")
        self.assertEqual(group, ["apollo_mp3", "apollo_uni", "apollo_vocals"])
        for key in group:
            m = models.MODELS[key]
            self.assertEqual(m["task"], "restore")
            self.assertEqual(models.output_order(m), ["restored"])
            self.assertEqual(m["model_type"], "apollo")
            self.assertTrue(m["verified"])

    def test_predict_only_one_and_keep_silence(self):
        sep = Mock()
        x = np.array([[0, 1, 0], [0, 0, 0]], dtype="float32")
        raw = x.T + 0.0001
        sep.separate.return_value = {"restored": raw}
        result, audit = models.infer(sep, models.MODELS["apollo_uni"], x)
        sep.separate.assert_called_once_with(x, pbar=False, stems=["restored"])
        self.assertEqual(audit["silent_channels"], [1])
        self.assertGreater(audit["raw_silence_peak"], 0)
        np.testing.assert_array_equal(result["restored"][:, 0], raw[:, 0])
        self.assertFalse(result["restored"][:, 1].any())

    def test_never_mask_invalid_data(self):
        sep = Mock()
        x = np.zeros((2, 9))
        for parts in ({"restored": x.T + np.nan}, {"restored": x},
                      {"restored": x.T, "addition": x.T}):
            sep.separate.return_value = parts
            with self.assertRaises((ValueError, ArithmeticError)):
                models.infer(sep, models.MODELS["apollo_mp3"], x)


if __name__ == "__main__":
    unittest.main()
