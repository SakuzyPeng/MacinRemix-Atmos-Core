"""Run with python3 -m unittest discover -s .agents/skills/mremix/scripts."""

import json
import math
import os
import shutil
import struct
import subprocess
import tempfile
import unittest
import wave
from pathlib import Path

import orbit_trajectory as orbit


def generate(**overrides):
    args = {
        "start_sec": 0.0,
        "period_sec": 2.4,
        "turns": 1.0,
        "z": 0.35,
        "z_end": None,
        "shape": "wall",
        "radius": 1.0,
        "direction": "cw",
        "start_angle_deg": 0.0,
        "ramp_frames_512": None,
        "max_step": None,
        "mode": "object",
        "size": None,
    }
    return orbit.generate_orbit(**(args | overrides))


class OrbitTests(unittest.TestCase):
    def test_native_grid(self):
        self.assertEqual(orbit.grid_at(3.245, 44100) * orbit.GRID, 143360)
        events = generate(rate=44100, start_sec=1.0, period_sec=3.0)
        self.assertEqual(events[0]["sample"], 86 * 512)
        self.assertEqual(events[-1]["sample"] + events[-1]["ramp_frames_512"] * 512,
                         orbit.grid_at(4.0, 44100) * 512)
        with self.assertRaises(ValueError):
            generate(rate=44100, ramp_frames_512=87)

    def test_limits_and_deadline(self):
        for shape in ("wall", "circle-wall", "octagon"):
            for mode in ("object", "aux"):
                with self.subTest(shape=shape, mode=mode):
                    events = generate(
                        shape=shape,
                        mode=mode,
                        start_sec=1.0,
                        start_angle_deg=19,
                        turns=1.25,
                        direction="ccw",
                        z_end=0.9,
                        ramp_frames_512=1,
                    )
                    report = orbit.validate_events(events, mode=mode, max_step=None)
                    self.assertTrue(report["valid"], report)
                    self.assertLessEqual(report["max_step_delta"], 0.05)
                    self.assertTrue(all(e["ramp_frames_512"] == 1 for e in events))
                    self.assertEqual(events[-1]["sample"] + orbit.GRID, 4 * 48000)
                    self.assertEqual(events[-1]["xyz"][2], 0.9)

    def test_infeasible_period_fails_instead_of_stretching(self):
        with self.assertRaisesRegex(ValueError, "160 steps"):
            generate(period_sec=1.5, max_step=0.05)
        self.assertTrue(generate(period_sec=1.5, shape="circle-wall"))

    def test_geometry_and_grid_errors_are_blocking(self):
        events = generate()
        self.assertEqual(len(events), 160)
        self.assertEqual(events[0]["sample"], orbit.GRID)
        self.assertTrue(all(e["allow_lr_flip"] for e in events))
        for change in ({"sample": 0}, {"sample": 513}, {"xyz": [0.11, 1, 0.35]}):
            report = orbit.validate_events(
                [events[0] | change], mode="object", max_step=None
            )
            self.assertFalse(report["valid"])
        second = events[1] | {"from_xyz": [0, -1, 0.35], "xyz": [0.05, -1, 0.35]}
        report = orbit.validate_events(
            [events[0], second], mode="object", max_step=None
        )
        self.assertFalse(report["valid"])

    def test_crossing_approach(self):
        lead = orbit.approach((0.71, -1, 0.3), (-0.46, 1, 0.35), 48128, "aux", 0.05)
        report = orbit.validate_events(lead, mode="aux", max_step=None)
        self.assertTrue(report["valid"], report)
        self.assertTrue(any(e["xyz"][0] == 0 for e in lead))
        self.assertEqual(lead[-1]["sample"] + orbit.GRID, 48128)

    @unittest.skipUnless(shutil.which("mremix"), "requires mremix on PATH")
    def test_emitted_commands_in_the_editor(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            env = dict(os.environ, MREMIX_WORK_DIR=directory)

            def run(*cmd, script=None):
                subprocess.run(
                    cmd,
                    input=script,
                    text=True,
                    check=True,
                    cwd=root,
                    env=env,
                    stdout=subprocess.DEVNULL,
                )

            with wave.open(str(root / "song.wav"), "wb") as output:
                output.setparams((2, 2, 48000, 0, "NONE", "NONE"))
                period = [math.sin(i * math.tau / 48) for i in range(48)]
                output.writeframes(
                    b"".join(
                        struct.pack("<hh", int(1000 * x), int(4000 * x)) for x in period
                    )
                    * 4000
                )
            run(
                "mremix",
                "stems",
                "freeze",
                "song.wav",
                "right=song.wav",
                "-o",
                "frozen",
            )
            run("mremix", "scene", "init", "frozen/stems_manifest.json", "-o", "s.json")
            run(
                "mremix",
                "object",
                "split",
                "s.json",
                "--object",
                "right",
                "--topology",
                "center_mid",
                "-o",
                "mono.json",
            )
            run(
                "mremix",
                "aux",
                "delay",
                "mono.json",
                "--aux",
                "echo",
                "--object",
                "right",
                "--delay-ms",
                "100",
                "--xyz=0,-1,0.35",
                "-o",
                "rear.json",
            )

            for mode, start in [("object", 0), ("aux", 1)]:
                events = generate(mode=mode, start_sec=start)
                out = root / f"new {mode}.json"
                script = orbit.emit_shell(
                    events,
                    mode=mode,
                    obj="right",
                    aux="echo",
                    return_index=1,
                    input_scene=str(root / "rear.json"),
                    output_scene=str(out),
                    work_dir=directory,
                )
                run("sh", script=script)
                scene = json.loads(out.read_text())
                if mode == "object":
                    track = scene["objects"][0]
                    self.assertEqual(track["positions"][0], events[0]["from_xyz"])
                    self.assertEqual(len(track["moves"]), len(events))
                else:
                    track = scene["aux"][0]["returns"]["1"]
                    self.assertEqual(track["position"], [0, -1, 0.35])
                    self.assertGreater(len(track["moves"]), len(events))
                    self.assertEqual(
                        track["moves"][-len(events) - 1]["positions"][0],
                        events[0]["from_xyz"],
                    )
                for m, e in zip(track["moves"][-len(events) :], events, strict=True):
                    self.assertEqual(
                        (m["sample"], m["ramp"], m["positions"][0]),
                        (e["sample"], e["ramp_frames_512"] * orbit.GRID, e["xyz"]),
                    )
