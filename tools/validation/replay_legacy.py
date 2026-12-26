"""Pinned M0 recipe compatibility. Never execute code supplied by a media directory."""
import json
from pathlib import Path
import subprocess
import sys

import numpy as np
import soundfile as sf

from decompose import METHODS, decompose
from replay_ensemble import read, digest, assemble


def replay(manifest_path, recipe_path, scene_path, output, writer, stage):
    recipe = json.loads(recipe_path.read_bytes())
    manifest = json.loads(manifest_path.read_bytes())
    scene = json.loads(scene_path.read_bytes())
    if (manifest["scope"] != "m0_diagnostic" or recipe["schema_version"] != 1
            or digest(manifest_path) != recipe["manifest_sha256"]
            or digest(scene_path) != recipe["scene_sha256"]
            or scene["frames"] != manifest["frames"] or output.exists()):
        raise ValueError("invalid or mismatched M0 replay inputs")
    root = manifest_path.resolve().parent
    stems = {s["stem_id"]: s for s in manifest["stems"]}
    if len(stems) != len(manifest["stems"]):
        raise ValueError("duplicate stem")

    def stem(key):
        s = stems[key]
        return read(root, s["path"], s["sha256"], scene["frames"])

    if stage in ("source", "stems") or "target" in recipe:
        x = read(root, manifest["clean_source"], manifest["clean_source_sha256"], scene["frames"])
        if stage == "source":
            sf.write(output, x, 48000, format="WAV", subtype="FLOAT")
            return
        if stage == "stems":
            output.mkdir()
            for i, key in enumerate(stems):
                sf.write(output / f"{i:03d}.wav", stem(key), 48000, subtype="FLOAT")
            (output / "ids.json").write_text(json.dumps(list(stems)))
            return
        y = decompose(x, stem(recipe["target"]), [stem(k) for k in recipe["other_priors"]])[
            METHODS.index(recipe["method"])]
        pcm = np.column_stack((x-y, y)).astype("<f4")
    else:
        pcm, _ = assemble(manifest_path, recipe, scene)
    if stage == "mix":
        sf.write(output, pcm, 48000, format="WAV", subtype="FLOAT")
        return
    if stage != "adm":
        raise ValueError("M0 supports source, stems, mix or adm")
    with subprocess.Popen([writer, scene_path, output], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as process:
        with process.stdin as stream:
            stream.write(memoryview(pcm).cast("B"))
        receipt = process.stdout.read()
        if process.wait() or digest(output) != recipe["adm_sha256"]:
            raise ValueError("M0 output hash mismatch")
        print(receipt.decode().strip())


if __name__ == "__main__":
    replay(*(Path(s) for s in sys.argv[1:5]), *sys.argv[5:])
