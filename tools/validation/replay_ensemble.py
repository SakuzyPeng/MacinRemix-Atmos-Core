"""Rebuild a reviewed M0 listening experiment from frozen priors, without inference."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess

import numpy as np
from scipy import signal
import soundfile as sf

from multistem import route, separate_set


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def read(root, name, expected, frames):
    path = (root / name).resolve(strict=True)
    if not path.is_relative_to(root) or digest(path) != expected:
        raise ValueError(f"source mismatch: {name}")
    audio, rate = sf.read(path, dtype="float32", always_2d=True)
    if rate != 48000 or audio.shape != (frames, 2):
        raise ValueError(f"invalid input shape: {name}")
    return audio


def reserve_treble(x, amount, kernel):
    """Leave the specified high-frequency fraction in the original stereo pair."""
    if not 0 <= amount <= 1:
        raise ValueError("invalid treble return")

    def low(track):
        padded = np.pad(track.astype("float64"), (128, 128), mode="reflect")
        return signal.convolve(padded, kernel, mode="valid")

    filtered = low(x) if x.ndim == 1 else np.stack([low(s) for s in x.T], axis=1)
    return ((1 - amount) * x + amount * filtered).astype("float32")


def assemble(manifest_path, recipe, scene):
    if recipe["schema_version"] != 1 or digest(manifest_path) != recipe["manifest_sha256"]:
        raise ValueError("manifest or recipe version mismatch")
    manifest = json.loads(manifest_path.read_bytes())
    if manifest["scope"] != "m0_diagnostic" or manifest["frames"] != scene["frames"]:
        raise ValueError("expected a same-length M0 manifest")
    if [o["name"] for o in scene["objects"]] != recipe["channel_order"]:
        raise ValueError("scene order mismatch")
    root = manifest_path.resolve().parent
    source = read(root, manifest["clean_source"], manifest["clean_source_sha256"], scene["frames"])
    stems = {s["stem_id"]: s for s in manifest["stems"]}
    if len(stems) != len(manifest["stems"]):
        raise ValueError("duplicate stem ID")
    ids = recipe["priors"]
    if len(ids) != len(set(ids.values())):
        raise ValueError("repeated prior")
    priors = {}
    for key, stem_id in ids.items():
        entry = stems[stem_id]
        priors[key] = read(root, entry["path"], entry["sha256"], scene["frames"])
    # The parent is replaced by two complementary estimates before filtering.
    priors["other_minus_strings"] = priors.pop("other") - priors["strings"]
    keys = ("guitar", "piano", "strings", "halo")
    estimates = separate_set(source, priors, ["lead", "halo", "guitar", "piano", "strings"])
    cfg = recipe["routing"]
    kernel = signal.firwin(257, cfg["threshold"], fs=48000, window=("kaiser", 8.6))
    lead = estimates["lead"].mean(axis=1) * np.float32(cfg["center"])
    lead = reserve_treble(lead, cfg["return_high"], kernel)
    pairs = [
        reserve_treble(estimates[k] * np.float32(cfg[k]), cfg["return_high"] * cfg["other_hf"], kernel)
        for k in keys
    ]
    pcm, error = route(source, pairs, lead)
    pcm[:, 2] *= np.float32(10 ** (cfg["center_trim"] / 20))
    for i, key in enumerate(keys):
        pcm[:, 3+2*i:5+2*i] *= np.float32(10 ** (cfg[key + "_trim"] / 20))
    if scene.get("lfe_input", False) != ("lfe" in recipe):
        raise ValueError("LFE input and arrangement must be enabled together")
    if "lfe" in recipe:
        from lfe import arrange

        entry = stems[recipe["lfe"]["kick_id"]]
        kick = read(root, entry["path"], entry["sha256"], scene["frames"])
        lane, _ = arrange(kick, priors["bass"], manifest["structure"]["downbeats"],
                          recipe["lfe"]["parameters"])
        pcm = np.column_stack((pcm, lane))
    return np.ascontiguousarray(pcm, dtype="<f4"), error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("recipe", type=Path)
    parser.add_argument("scene", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--writer", default="mremix-scene")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output exists")
    recipe = json.loads(args.recipe.read_bytes())
    if digest(args.scene) != recipe["scene_sha256"]:
        parser.error("scene hash mismatch")
    pcm, error = assemble(args.manifest, recipe, json.loads(args.scene.read_bytes()))
    with subprocess.Popen([args.writer, args.scene, args.output], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as process:
        with process.stdin as stream:
            stream.write(memoryview(pcm).cast("B"))
        result = process.stdout.read()
        if process.wait():
            raise RuntimeError("ADM writer failed")
    receipt = json.loads(result)
    receipt.update(max_reconstruction_error=error, sha256=digest(args.output))
    print(json.dumps(receipt))
    if receipt["sha256"] != recipe["adm_sha256"]:
        raise ValueError("replay bytes differ from recorded run")


if __name__ == "__main__":
    main()
