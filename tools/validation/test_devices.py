"""Inference policy and numerical checks without accelerator or model files."""

import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "mremix-triage"))
import backend
import devices
import models


class ModelRoot(unittest.TestCase):
    def test_requires_an_explicit_directory(self):
        with patch.dict(os.environ):
            os.environ.pop("MREMIX_MODEL_DIR", None)
            with self.assertRaisesRegex(OSError, "MREMIX_MODEL_DIR"):
                models.model_root()
            os.environ["MREMIX_MODEL_DIR"] = ""
            with self.assertRaisesRegex(OSError, "MREMIX_MODEL_DIR"):
                models.model_root()

    def test_accepts_local_directory(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, MREMIX_MODEL_DIR=temp):
            self.assertEqual(models.model_root(), Path(temp).resolve())

    @unittest.skipUnless(os.name == "posix", "POSIX mount points")
    def test_refuses_unmounted_volume_even_through_alias(self):
        with tempfile.TemporaryDirectory() as temp:
            base = Path(temp).resolve()
            volume = base / "Volumes" / "offline"
            root = volume / "models"
            root.mkdir(parents=True)
            alias = base / "alias"
            alias.symlink_to(volume.parent, target_is_directory=True)
            for mounts in (volume.parent, alias):
                with (self.subTest(mounts=mounts),
                      patch.object(models, "_VOLUMES", mounts),
                      patch.dict(os.environ, MREMIX_MODEL_DIR=str(root)),
                      patch.object(Path, "is_mount", autospec=True, return_value=False) as check):
                    with self.assertRaisesRegex(OSError, "卷未挂载"):
                        models.model_root()
                    check.assert_called_once_with(volume)
                    check.return_value = True
                    self.assertEqual(models.model_root(), root)


class DeviceSelection(unittest.TestCase):
    def test_no_implicit_cpu_even_when_cuda_is_missing(self):
        with self.assertRaisesRegex(RuntimeError, "--allow-cpu-fallback"):
            devices.choose("auto", [], False)
        self.assertEqual(devices.choose("auto", [], True), "cpu")
        self.assertEqual(devices.choose("cpu", ["mlx"], False), "cpu")
        self.assertEqual(devices.choose("auto", ["cuda"], True), "cuda")
        for device in ["cuda", "rocm", "mps", "mlx"]:
            with self.assertRaisesRegex(RuntimeError, "unavailable"):
                devices.choose(device, [], False)
            with self.assertRaises(ValueError):
                devices.choose(device, [], True)

    def test_hip_is_not_cuda_and_mlx_precedes_mps(self):
        torch = SimpleNamespace(
            backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: False)),
            cuda=SimpleNamespace(is_available=lambda: True),
            version=SimpleNamespace(hip=None, cuda="13"),
        )
        self.assertEqual(devices.accelerators(torch), ["cuda"])
        torch.version.hip, torch.version.cuda = "7", None
        self.assertEqual(devices.accelerators(torch), ["rocm"])
        self.assertEqual(devices.torch_device("rocm"), "cuda")
        torch.cuda.is_available = lambda: False
        torch.backends.mps.is_available = lambda: True
        with (
            patch.object(sys, "platform", "darwin"),
            patch.object(devices, "find_spec") as spec,
        ):
            self.assertEqual(devices.accelerators(torch), ["mlx", "mps"])
            spec.return_value = None
            self.assertEqual(devices.accelerators(torch), ["mps"])

    def test_portable_group_and_file_only_inventory(self):
        keys = backend.select([], "pymss")
        self.assertIn("apollo_mp3", keys)
        self.assertIn("six_stem_alt", keys)
        self.assertNotIn("demix", keys)
        self.assertNotIn("structure", keys)
        with (
            patch.object(backend, "root", return_value=Path(".")),
            patch.object(models, "verify") as verify,
            patch.object(models, "runtime", side_effect=AssertionError),
        ):
            result = backend.inventory(
                {"cmd": "models verify", "inputs": ["vocals"], "opts": {}}, None
            )
            verify.assert_called_once_with(Path("."), "vocals")
            self.assertTrue(result["models"]["vocals"]["hash_verified"])

    def test_inference_routes_refuse_unavailable_gpu_before_loading(self):
        with (
            patch.object(devices, "accelerators", return_value=[]),
            patch.object(models, "open_separator", side_effect=AssertionError),
        ):
            for op, model in [("separate", "vocals"), ("restore", "apollo_mp3")]:
                for extra in [{}, {"allow_cpu_fallback": "false"}, {"device": "cuda"}]:
                    with self.assertRaises(RuntimeError):
                        backend.main(
                            dict(cmd=op, model=model, path="", dest="", **extra)
                        )

    def test_torch_finite_and_device_checks_precede_sanitizing(self):
        import torch

        entry = models.MODELS["six_stem_alt"]
        x = np.ones((2, 8), dtype="float32")
        sep = SimpleNamespace(model=torch.nn.Identity())

        def separate(signal, pbar):
            y = sep.model(torch.from_numpy(signal)).numpy().T
            return {k: np.nan_to_num(y) for k in models.output_order(entry)}

        sep.separate = separate
        _, _, count = models.checked_infer(sep, entry, x, "cpu")
        self.assertEqual(count, 1)
        with self.assertRaisesRegex(RuntimeError, "cuda FP32"):
            models.checked_infer(sep, entry, x, "cuda")
        with self.assertRaisesRegex(ArithmeticError, "network output"):
            models.checked_infer(sep, entry, x * np.nan, "cpu")
        with self.assertRaisesRegex(RuntimeError, "FP32"):
            models.checked_infer(sep, entry, x.astype("float16"), "cpu")
        self.assertFalse(sep.model._forward_hooks)
