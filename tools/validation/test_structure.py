"""Structure inference paths and sample timestamps."""
import contextlib
import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np
import soundfile as sf

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "mremix-triage"))
import backend


class Timeline(unittest.TestCase):
    def test_same_rounding_for_beats_and_segments(self):
        data = SimpleNamespace(
            beats=np.array([0.005, 3.245]), downbeats=[3.245], bpm=120,
            segments=[SimpleNamespace(label="verse", start=3.245, end=3.5)],
        )
        with (
            tempfile.TemporaryDirectory() as folder,
            contextlib.chdir(folder),
            patch.dict(os.environ, TMPDIR="scratch", MREMIX_MODEL_DIR="models"),
            patch.object(backend.models, "structure", return_value=data) as infer,
        ):
            Path("scratch").mkdir()
            Path("models").mkdir()
            path = Path("source.wav")
            sf.write(path, np.zeros((160000, 2)), 44100)
            result = backend.structure(path)
            infer.assert_called_once_with(path.resolve(), Path("models").resolve())
        self.assertEqual(result["beats"], [221, 143105])
        self.assertEqual(result["downbeats"], [143105])
        self.assertEqual(result["sections"][0]["start"], 143105)
