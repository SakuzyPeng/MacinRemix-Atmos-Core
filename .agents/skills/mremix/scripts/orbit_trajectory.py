#!/usr/bin/env python3
"""Generate and validate dense 360-degree ADM trajectories for mremix.

Guarantees:
- Coordinates stay within x,y in [-1, 1], z in [0, 1] and outside the listener
  exclusion cube (-0.6, 0.6)^3 on every point and every linear segment
  (exact parity with crates/spec/src/scene.rs `shell` and `clear`).
- Steps are quantized to the 512-frame grid at the project rate and subdivided so that
  no single ramp exceeds 1 second and max per-step coordinate delta stays within
  the configured threshold (default 0.05).
- In `aux` mode (where `mremix aux move` has no `--allow-lr-flip`), every
  X=0 crossing passes explicitly through x == 0.0 so a.x * b.x >= 0 holds for
  every segment.
"""

from __future__ import annotations

import argparse
import json
import math
import shlex
import subprocess
import sys
from itertools import pairwise
from pathlib import Path
from typing import Any

SAMPLE_RATE = 48000
GRID = 512
DEFAULT_STEP = 0.05
Point = tuple[float, float, float]


def grid_at(seconds: float, rate: int = SAMPLE_RATE) -> int:
    # Match time() and move_at(): round to samples, break grid ties down.
    return (math.floor(seconds * rate + 0.5) + GRID // 2 - 1) // GRID


def step_limit(requested: float | None) -> float:
    limit = DEFAULT_STEP if requested is None else requested
    if not 0.0001 <= limit <= 2:
        raise ValueError("max-step must be in [0.0001, 2]")
    return math.floor(limit * 10000 + 1e-9) / 10000


def distance(a: Point, b: Point) -> float:
    return max(abs(x - y) for x, y in zip(a, b))


def in_shell(p: tuple[float, float, float]) -> bool:
    x, y, z = p
    return (
        -1.0 <= x <= 1.0
        and -1.0 <= y <= 1.0
        and 0.0 <= z <= 1.0
        and max(abs(x), abs(y), abs(z)) >= 0.6
    )


def segment_clear(a: tuple[float, float, float], b: tuple[float, float, float]) -> bool:
    """Exact port of `crates/spec/src/scene.rs::clear`."""
    if not in_shell(a) or not in_shell(b):
        return False
    lo, hi = 0.0, 1.0
    for p, q in zip(a, b):
        if p == q:
            if abs(p) >= 0.6:
                return True
            continue
        u = (-0.6 - p) / (q - p)
        v = (0.6 - p) / (q - p)
        lo = max(lo, min(u, v))
        hi = min(hi, max(u, v))
    return lo >= hi


def round_coord(v: float) -> float:
    r = round(v, 4)
    return 0.0 if abs(r) < 1e-9 else max(-1.0, min(1.0, r))


def point_on_shape(frac_turn: float, shape: str, radius: float) -> tuple[float, float]:
    """Uniform perimeter parameterization for clockwise orbit starting at front (0, +radius).

    frac_turn in [0, 1) corresponds to 0..360 deg clockwise:
    0.0 -> front (0, +r), 0.25 -> right (+r, 0), 0.5 -> rear (0, -r), 0.75 -> left (-r, 0).
    """
    u = frac_turn % 1.0
    if shape == "wall":
        # Square perimeter length = 8*r, uniform speed along all 4 walls
        s = u * 8.0 * radius
        r = radius
        if s <= r:  # front wall: (0, r) -> (r, r)
            x, y = s, r
        elif s <= 3.0 * r:  # right wall: (r, r) -> (r, -r)
            x, y = r, r - (s - r)
        elif s <= 5.0 * r:  # rear wall: (r, -r) -> (-r, -r)
            x, y = r - (s - 3.0 * r), -r
        elif s <= 7.0 * r:  # left wall: (-r, -r) -> (-r, r)
            x, y = -r, -r + (s - 5.0 * r)
        else:  # front wall: (-r, r) -> (0, r)
            x, y = -r + (s - 7.0 * r), r
        return round_coord(x), round_coord(y)
    if shape == "circle-wall":
        theta = u * 2.0 * math.pi
        x = max(-1.0, min(1.0, math.sin(theta) * radius))
        y = max(-1.0, min(1.0, math.cos(theta) * radius))
        return round_coord(x), round_coord(y)
    if shape == "octagon":
        # Regular octagon inscribed in [-r, r]^2 with uniform arc-length steps
        r = radius
        c = r * (math.sqrt(2.0) - 1.0)
        verts = [
            (0.0, r),
            (c, r),
            (r, c),
            (r, -c),
            (c, -r),
            (0.0, -r),
            (-c, -r),
            (-r, -c),
            (-r, c),
            (-c, r),
            (0.0, r),
        ]
        seg_lens = [
            math.hypot(verts[i + 1][0] - verts[i][0], verts[i + 1][1] - verts[i][1])
            for i in range(len(verts) - 1)
        ]
        total = sum(seg_lens)
        target = u * total
        acc = 0.0
        for i, sl in enumerate(seg_lens):
            if acc + sl >= target or i == len(seg_lens) - 1:
                t = 0.0 if sl <= 0 else max(0.0, min(1.0, (target - acc) / sl))
                x = verts[i][0] + (verts[i + 1][0] - verts[i][0]) * t
                y = verts[i][1] + (verts[i + 1][1] - verts[i][1]) * t
                return round_coord(x), round_coord(y)
            acc += sl
    raise ValueError(f"Unsupported shape: {shape}")


def generate_orbit(
    *,
    start_sec: float,
    period_sec: float,
    turns: float,
    z: float,
    z_end: float | None,
    shape: str,
    radius: float,
    direction: str,
    start_angle_deg: float,
    ramp_frames_512: int | None,
    max_step: float | None,
    mode: str,
    size: float | None,
    rate: int = SAMPLE_RATE,
) -> list[dict[str, Any]]:
    if not all(
        math.isfinite(v) for v in (start_sec, period_sec, turns, start_angle_deg)
    ):
        raise ValueError("times, turns and angle must be finite")
    if start_sec < 0 or period_sec <= 0 or turns <= 0:
        raise ValueError("start-sec must be nonnegative, period-sec and turns positive")
    if not 0.6 <= radius <= 1.0:
        raise ValueError("radius must be in [0.6, 1.0]")
    z1 = z if z_end is None else z_end
    if not (0 <= z <= 1 and 0 <= z1 <= 1):
        raise ValueError("z and z-end must be in [0, 1]")
    limit = step_limit(max_step)
    ramp_cap = (
        ramp_frames_512
        if ramp_frames_512 is not None
        else (4 if period_sec <= 2.5 else 6)
    )
    max_ramp = rate // GRID
    if not 1 <= ramp_cap <= max_ramp:
        raise ValueError(f"ramp-frames-512 must be in [1, {max_ramp}]")

    # At sample zero the editor sets an initial position and ignores the ramp.
    # Reserve that grid for the anchor without pushing back the requested end.
    start_grid = grid_at(start_sec, rate)
    first = max(1, start_grid)
    last = grid_at(start_sec + period_sec * turns, rate)
    available = last - first
    if available < 1:
        raise ValueError("orbit needs at least one grid after the initial position")

    # Bound each coordinate's speed, including the octagon's straight sides
    # and the spiral height. Include exact wall corners and X=0 waypoints.
    speed = (
        radius
        * {"wall": 8, "circle-wall": math.tau, "octagon": 16 * (math.sqrt(2) - 1)}[
            shape
        ]
    )
    n_steps = max(1, math.ceil(max(speed * turns, abs(z1 - z)) / limit - 1e-10))
    if n_steps > available:
        raise ValueError(
            f"orbit needs {n_steps} steps but only {available} grids fit; increase period-sec or max-step"
        )
    sign = 1 if direction == "cw" else -1
    u0 = (start_angle_deg % 360) / 360
    fractions = {i / n_steps for i in range(n_steps + 1)}
    spacing = 8 if shape == "wall" else 2
    for k in range(math.ceil(turns * spacing) + 1):
        u = (round(u0 * spacing) + sign * k) / spacing
        f = (u - u0) / (sign * turns)
        if 0 < f < 1 and abs(f * n_steps - round(f * n_steps)) > 1e-9:
            fractions.add(f)
    pts = []
    for f in sorted(fractions):
        x, y = point_on_shape(u0 + sign * turns * f, shape, radius)
        pts.append((f, (x, y, round_coord(z + (z1 - z) * f))))
    count = len(pts) - 1
    if count > available:
        raise ValueError(
            f"{count} steps including waypoints exceed {available} grids; increase period-sec or max-step"
        )

    # Leave a legal time slot for every remaining event, including the last.
    scheduled = [(first, pts[0][1])]
    for i, (frac, pos) in enumerate(pts[1:], 1):
        prev, src = scheduled[-1]
        grid = min(last - (count - i), max(prev + 1, first + round(frac * available)))
        # Apply the time cap after the spatial constraints, so requesting
        # one grid per move still allows exact X=0 and corner waypoints.
        for g in range(prev + ramp_cap, grid, ramp_cap):
            ratio = (g - prev) / (grid - prev)
            scheduled.append(
                (g, tuple(round_coord(a + (b - a) * ratio) for a, b in zip(src, pos)))
            )
        scheduled.append((grid, pos))

    events: list[dict[str, Any]] = []
    for (g0, p0), (g1, p1) in pairwise(scheduled):
        ev: dict[str, Any] = {
            "sample": g0 * GRID,
            "ramp_frames_512": g1 - g0,
            "from_xyz": list(p0),
            "xyz": list(p1),
            # The editor also checks the stem's original pan, even when the
            # orbit crosses via x=0 and adjacent coordinates never flip sign.
            "allow_lr_flip": mode == "object",
        }
        if size is not None:
            ev["size"] = size
        events.append(ev)
    if start_grid == 0:
        events[0]["initialize"] = True
    return events


def validate_events(
    events: list[dict[str, Any]], *, mode: str, max_step: float | None, rate: int = SAMPLE_RATE
) -> dict[str, Any]:
    limit = step_limit(max_step)
    errors: list[str] = []
    warnings: list[str] = []
    max_delta = 0.0
    max_ramp_ms = 0.0
    prev_end = GRID
    if not isinstance(events, list) or not events:
        errors.append("expected a nonempty list of moves")
        events = []
    prev_pt: tuple[float, float, float] | None = None

    for i, ev in enumerate(events):
        if not isinstance(ev, dict) or any(
            type(ev.get(key)) is not int for key in ("sample", "ramp_frames_512")
        ):
            errors.append(f"step {i}: sample and ramp_frames_512 must be integers")
            continue
        sample = ev["sample"]
        ramp_g = ev["ramp_frames_512"]
        if "size" in ev and not 0 <= ev["size"] <= 1:
            errors.append(f"step {i}: size must be in [0, 1]")
        ramp_samples = ramp_g * GRID
        ramp_ms = ramp_samples * 1000.0 / rate
        max_ramp_ms = max(max_ramp_ms, ramp_ms)

        if sample % GRID != 0:
            errors.append(f"step {i}: sample {sample} is not aligned to 512-frame grid")
        if sample < GRID:
            errors.append(f"step {i}: sample zero is reserved for the initial position")
        elif sample < prev_end:
            errors.append(
                f"step {i}: overlaps previous move (sample {sample} < {prev_end})"
            )
        if ramp_g < 1:
            errors.append(f"step {i}: ramp_frames_512 must be >= 1")
        if ramp_ms > 1000.0:
            errors.append(
                f"step {i}: ramp {ramp_ms:.1f} ms exceeds 1000 ms (risk of start-of-block jump in mradm)"
            )
        elif ramp_ms > 90.0:
            warnings.append(f"step {i}: ramp {ramp_ms:.1f} ms > 90 ms")

        dst = tuple(float(v) for v in ev["xyz"])
        if len(dst) != 3 or not in_shell(dst):
            errors.append(
                f"step {i}: destination {dst} violates outer shell / listener zone"
            )
            continue

        src = (
            tuple(float(v) for v in ev["from_xyz"])
            if "from_xyz" in ev and ev["from_xyz"] is not None
            else prev_pt
        )
        if src is None or len(src) != 3 or not in_shell(src):
            errors.append(f"step {i}: missing or invalid starting position")
        else:
            if prev_pt is not None and prev_pt != src:
                errors.append(
                    f"step {i}: from_xyz differs from the previous destination"
                )
            if not segment_clear(src, dst):
                errors.append(
                    f"step {i}: segment {src} -> {dst} enters listener exclusion zone (-0.6, 0.6)^3"
                )
            delta = distance(src, dst)
            max_delta = max(max_delta, delta)
            if delta > limit + 1e-10:
                errors.append(
                    f"step {i}: max coordinate step {delta:.4f} > threshold {limit:.4f}"
                )
            if src[0] * dst[0] < 0.0:
                if mode == "aux":
                    errors.append(
                        f"step {i}: aux move crosses X=0 ({src[0]} -> {dst[0]}) without x=0 waypoint"
                    )
                elif not ev.get("allow_lr_flip", False):
                    errors.append(
                        f"step {i}: crosses X=0 ({src[0]} -> {dst[0]}), ensure --allow-lr-flip is set"
                    )

        prev_end = sample + ramp_samples
        prev_pt = dst

    return {
        "valid": len(errors) == 0,
        "steps": len(events),
        "max_step_delta": round(max_delta, 5),
        "max_ramp_ms": round(max_ramp_ms, 2),
        "errors": errors,
        "warnings": warnings,
    }


def approach(
    origin: Point, anchor: Point, end: int, mode: str, limit: float
) -> list[dict[str, Any]]:
    """Reach the first waypoint before the orbit, without crossing the listener."""
    waypoints = [origin]
    if not segment_clear(origin, anchor):
        # Climb vertically, cross the top face, then descend at the anchor.
        waypoints.extend([(origin[0], origin[1], 0.6), (anchor[0], anchor[1], 0.6)])
    waypoints.append(anchor)
    pts = [origin]
    for a, b in pairwise(waypoints):
        if a == b:
            continue
        steps = max(1, math.ceil(distance(a, b) / limit - 1e-10))
        for i in range(1, steps + 1):
            pt = (
                b
                if i == steps
                else tuple(x + (y - x) * i / steps for x, y in zip(a, b))
            )
            prev = pts[-1]
            if mode == "aux" and prev[0] * pt[0] < 0:
                t = prev[0] / (prev[0] - pt[0])
                pts.append((0.0, *(prev[j] + (pt[j] - prev[j]) * t for j in (1, 2))))
            pts.append(pt)

    return [
        {
            "sample": end - (len(pts) - 1 - i) * GRID,
            "ramp_frames_512": 1,
            "from_xyz": list(a),
            "xyz": list(b),
            "allow_lr_flip": mode == "object",
        }
        for i, (a, b) in enumerate(pairwise(pts))
    ]


def follows_source(scene: dict[str, Any], obj: str) -> bool:
    # An object move disables automatic tracking. Only manual events remain
    # in the edited scene, so automatic ramps must not seed the approach.
    parent, _, part = obj.partition(":")
    for group in scene.get("spatial", []):
        if group["name"] == parent:
            return group["targets"][int(part) - 1].get("manual") is None
    for stem in scene["objects"]:
        if stem["stem_id"] == parent:
            target = stem["components"][int(part) - 1] if part.isdigit() else stem
            return target.get("source_pan", {}).get("follow", False)
    return False


def scene_moves(
    events: list[dict[str, Any]],
    mode: str,
    name: str,
    return_index: int,
    input_scene: str,
    work_dir: str | None,
    max_step: float | None,
) -> list[dict[str, Any]]:
    first = events[0]
    anchor = tuple(first["from_xyz"])
    if first.get("initialize") and not Path(input_scene).exists():
        # A zero-start script can also be generated before the scene exists.
        return [dict(first, sample=0, xyz=list(anchor)), *events]

    # Use the editor's resolved position (including default Aux layouts and
    # extracted-object coordinates) rather than assuming an initial anchor.
    cmd = ["mremix", "analyze", input_scene, "--dry-run", "--json", "--offline"]
    if work_dir:
        cmd.extend(["--work-dir", work_dir])
    result = subprocess.run(cmd, check=False, stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise ValueError(f"cannot resolve input scene: {result.stdout.strip()}")
    info = json.loads(result.stdout)
    names = {f"{name} return {return_index}"} if mode == "aux" else {name, f"{name} M"}
    track = next((t for t in info["tracks"] if t["name"] in names), None)
    if track is None:
        raise ValueError("select an existing mono object, component or Aux return")
    scene = json.loads(Path(input_scene).read_text(encoding="utf-8"))
    existing = track["events"]
    if mode == "object" and follows_source(scene, name):
        existing = []
    stop = events[-1]["sample"] + events[-1]["ramp_frames_512"] * GRID
    frames = info["frames"] if mode == "aux" else scene["frames"]
    if stop > frames:
        raise ValueError("orbit extends beyond the scene")
    if any(first["sample"] <= e["sample"] < stop for e in existing):
        raise ValueError("orbit overlaps an existing move")
    if first.get("initialize"):
        return [dict(first, sample=0, xyz=list(anchor)), *events]
    previous = [e for e in existing if e["sample"] < first["sample"]]
    origin = previous[-1] if previous else track
    ready = previous[-1]["sample"] + previous[-1]["ramp"] if previous else GRID
    lead = approach(
        tuple(origin["position"]), anchor, first["sample"], mode, step_limit(max_step)
    )
    moves = lead + events
    if moves[0]["sample"] < ready:
        raise ValueError(
            "insufficient time for the approach; start later or match the existing position"
        )
    report = validate_events(moves, mode=mode, max_step=max_step, rate=scene.get("sample_rate", SAMPLE_RATE))
    if not report["valid"]:
        raise ValueError(report["errors"][0])
    return moves


def emit_shell(
    events: list[dict[str, Any]],
    *,
    mode: str,
    obj: str | None,
    aux: str | None,
    return_index: int,
    input_scene: str,
    output_scene: str,
    work_dir: str | None,
    max_step: float | None = None,
) -> str:
    name = obj if mode == "object" else aux
    if not name or (mode == "aux" and return_index < 1):
        raise ValueError(
            "specify the target --object or --aux and a valid return index"
        )
    moves = scene_moves(
        events, mode, name, return_index, input_scene, work_dir, max_step
    )
    lines = [
        "#!/usr/bin/env sh",
        "set -eu",
        f"CUR={shlex.quote(input_scene)}",
        'TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/mremix_orbit.XXXXXX")',
        "trap 'rm -rf \"$TMP_DIR\"' EXIT",
    ]
    for i, ev in enumerate(moves):
        is_last = i == len(moves) - 1
        nxt = shlex.quote(output_scene) if is_last else f'"$TMP_DIR/step_{i}.json"'
        xyz = ",".join(str(v) for v in ev["xyz"])
        cmd = ["mremix", mode, "move", '"$CUR"', f"--{mode}", shlex.quote(name)]
        if mode == "aux":
            cmd += ["--return", str(return_index)]
        elif ev.get("allow_lr_flip"):
            cmd.append("--allow-lr-flip")
        cmd += ["--sample", str(ev["sample"]), f"--xyz={xyz}"]
        if ev["sample"]:
            cmd += ["--ramp-frames-512", str(ev["ramp_frames_512"])]
        if ev.get("size") is not None:
            cmd += ["--size", str(ev["size"])]
        if work_dir:
            cmd += ["--work-dir", shlex.quote(work_dir)]
        cmd += ["-o", nxt]
        lines.append(" ".join(cmd) + " > /dev/null")
        if i:
            lines.append('unlink "$CUR"')
        if not is_last:
            lines.append(f"CUR={nxt}")
    lines.append(f"mremix scene validate {shlex.quote(output_scene)}")
    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Generate and validate dense 360-degree trajectories for mremix."
    )
    ap.add_argument("--mode", choices=["object", "aux"])
    ap.add_argument("--object", dest="obj", help="Object ID (for --mode object)")
    ap.add_argument("--aux", help="Aux bus ID (for --mode aux)")
    ap.add_argument(
        "--return-index", type=int, default=1, help="1-based aux return index"
    )
    ap.add_argument(
        "--start-sec", type=float, default=0.0, help="Orbit start time in seconds"
    )
    ap.add_argument(
        "--period-sec",
        type=float,
        default=2.4,
        help="Seconds per full 360° turn (recommended 1.5-3.5)",
    )
    ap.add_argument(
        "--turns", type=float, default=1.0, help="Number of turns (can be fractional)"
    )
    ap.add_argument(
        "--z", type=float, default=0.35, help="Starting elevation Z in [0, 1]"
    )
    ap.add_argument(
        "--z-end",
        type=float,
        default=None,
        help="Optional ending elevation Z for spiral",
    )
    ap.add_argument(
        "--shape", choices=["wall", "circle-wall", "octagon"], default="wall"
    )
    ap.add_argument(
        "--radius", type=float, default=1.0, help="Outer shell radius in [0.6, 1.0]"
    )
    ap.add_argument("--direction", choices=["cw", "ccw"], default="cw")
    ap.add_argument(
        "--start-angle-deg",
        type=float,
        default=0.0,
        help="0=front(0,1), 90=right(1,0), 180=rear(0,-1)",
    )
    ap.add_argument(
        "--ramp-frames-512",
        type=int,
        default=None,
        help="Maximum 512-frame grids per move (up to one second)",
    )
    ap.add_argument(
        "--max-step",
        type=float,
        default=None,
        help="Strict coordinate step limit (default 0.05)",
    )
    ap.add_argument("--size", type=float, default=None, help="Optional object size")
    ap.add_argument(
        "--input-scene",
        default="in.json",
        help="Existing scene for resolving the approach when emitting delayed moves",
    )
    ap.add_argument("--output-scene", default="out.json")
    ap.add_argument("--work-dir", default=None)
    ap.add_argument(
        "--emit-json", action="store_true", help="Print trajectory and validation JSON"
    )
    ap.add_argument(
        "--emit-shell", action="store_true", help="Print executable sh commands"
    )
    ap.add_argument(
        "--validate-json",
        type=Path,
        default=None,
        help="Validate an existing trajectory JSON file",
    )
    ap.add_argument("--sample-rate", type=int, choices=(44100, 48000),
                    help="Standalone project rate, defaults to the input scene or 48000")
    args = ap.parse_args()
    def project_rate(document):
        value = document.get("sample_rate") if isinstance(document, dict) else None
        if value is not None and (value not in (44100, 48000) or
                                  args.sample_rate not in (None, value)):
            raise ValueError("invalid or conflicting project sample rate")
        return value or args.sample_rate or SAMPLE_RATE


    if args.validate_json is not None:
        raw = json.loads(args.validate_json.read_text(encoding="utf-8"))
        events = raw["events"] if isinstance(raw, dict) and "events" in raw else raw
        mode = args.mode or (
            raw.get("mode", "object") if isinstance(raw, dict) else "object"
        )
        if mode not in ("object", "aux"):
            raise ValueError("invalid orbit mode")
        limit = args.max_step
        if limit is None and isinstance(raw, dict):
            limit = raw.get("max_step")
        report = validate_events(events, mode=mode, max_step=limit, rate=project_rate(raw))
        print(json.dumps(report, ensure_ascii=False, indent=2))
        return 0 if report["valid"] else 1

    scene = Path(args.input_scene)
    rate = project_rate(None)
    if scene.is_file():
        source = json.loads(scene.read_text(encoding="utf-8"))
        source.setdefault("sample_rate", SAMPLE_RATE)
        rate = project_rate(source)
    args.mode = args.mode or "object"
    events = generate_orbit(
        start_sec=args.start_sec,
        period_sec=args.period_sec,
        turns=args.turns,
        z=args.z,
        z_end=args.z_end,
        shape=args.shape,
        radius=args.radius,
        direction=args.direction,
        start_angle_deg=args.start_angle_deg,
        ramp_frames_512=args.ramp_frames_512,
        max_step=args.max_step,
        mode=args.mode,
        size=args.size,
        rate=rate,
    )
    report = validate_events(events, mode=args.mode, max_step=args.max_step, rate=rate)

    if not report["valid"]:
        print(json.dumps(report, ensure_ascii=False, indent=2), file=sys.stderr)
        return 1

    if args.emit_shell:
        sys.stdout.write(
            emit_shell(
                events,
                mode=args.mode,
                obj=args.obj,
                aux=args.aux,
                return_index=args.return_index,
                input_scene=args.input_scene,
                output_scene=args.output_scene,
                work_dir=args.work_dir,
                max_step=args.max_step,
            )
        )
    else:
        payload = {
            "mode": args.mode,
            "shape": args.shape,
            "direction": args.direction,
            "period_sec": args.period_sec,
            "sample_rate": rate,
            "max_step": step_limit(args.max_step),
            "turns": args.turns,
            "validation": report,
            "events": events,
        }
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, OSError, KeyError, TypeError) as exc:
        print(f"orbit: {exc}", file=sys.stderr)
        raise SystemExit(1)
