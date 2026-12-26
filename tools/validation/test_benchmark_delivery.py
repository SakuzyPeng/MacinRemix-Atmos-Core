"""Exercise paired output handling without audio tools or a one-hour benchmark."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import benchmark_delivery as bench


class BenchmarkDelivery(unittest.TestCase):
    def test_reports_and_traces_are_independent_in_both_orders(self):
        calls = []

        @contextlib.contextmanager
        def fake(cmd, cwd, env, **kwargs):
            phase = cmd[1]
            trace = Path(env['MREMIX_PROFILE'])
            with trace.open("x") as f:
                json.dump({"cmd": phase, "spans": []}, f)
            if phase == "compile":
                calls.append(cmd[0].name)
                (cwd / "master.adm.wav").touch()
                (cwd / "build.json").write_text('{"status":"candidate_passed","candidate":{}}')
            elif phase == "qc":
                (cwd / "qc.json").write_text(json.dumps(dict(
                    status="passed", violations=[], candidate={},
                    completed_paths=["tb", "ear", "room", "saf"], codecs=["apac", "cluster"])))
            yield type("Process", (), {"wait": lambda self, timeout: 0})()

        with tempfile.TemporaryDirectory() as directory:
            d = Path(directory)
            for file in ("old", "new", "spec"):
                (d / file).touch()
            args = ["bench", str(d / "spec"), "--baseline", str(d / "old"),
                    "--candidate", str(d / "new"), "--pairs", "2", "--output", str(d / "result")]
            with patch("sys.argv", args), patch.object(bench.subprocess, "Popen", fake), \
                    contextlib.redirect_stdout(io.StringIO()):
                bench.main()
            self.assertEqual(calls, ["old", "new", "new", "old"])
            with zipfile.ZipFile(d / "result" / "reports.zip") as z:
                for label in ("A1", "B1", "B2", "A2"):
                    self.assertEqual(json.loads(z.read(f"{label}-qc.profile.json"))["cmd"], "qc")
                    self.assertEqual(json.loads(z.read(f"{label}-qc.json"))["status"], "passed")
                    self.assertEqual(json.loads(z.read(f"{label}-build.json"))["status"],
                                     "candidate_passed")
