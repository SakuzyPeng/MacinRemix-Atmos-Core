#!/usr/bin/env python3
"""Summarize mremix qc.json (and optional build.json) reports for fast gating."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any


def fmt(val: Any, suffix: str = "", digits: int = 2) -> str:
    if val is None:
        return "n/a"
    if isinstance(val, (int, float)):
        return f"{val:.{digits}f}{suffix}"
    return str(val)


def fmt_pct(val: Any, digits: int = 1) -> str:
    if val is None:
        return "n/a"
    if isinstance(val, (int, float)):
        return f"{val * 100.0:.{digits}f}%"
    return str(val)


def max_channel_tp(meter: dict[str, Any] | None) -> float | None:
    if not isinstance(meter, dict):
        return None
    chans = meter.get("channels")
    if isinstance(chans, list):
        vals = [
            c["true_peak_dbtp"]
            for c in chans
            if isinstance(c, dict) and isinstance(c.get("true_peak_dbtp"), (int, float))
        ]
        if vals:
            return max(vals)
    tp = meter.get("true_peak_dbtp")
    return float(tp) if isinstance(tp, (int, float)) else None


def dynamics(meter: dict[str, Any]) -> dict[str, Any]:
    dr = meter.get("dr")
    if isinstance(dr, dict):
        dr = dr.get("drDb", dr.get("roundedDr", dr.get("dr")))
    channels = []
    for i, ch in enumerate(meter.get("channels") or []):
        if not isinstance(ch, dict) or "dr_db" not in ch:
            continue  # Older QC reports only measured aggregate DR.
        channels.append({
            "index": i,
            "label": ch.get("label") or f"ch{i + 1}",
            "dr_db": ch["dr_db"],
            "rms_3s_span_db": (ch.get("rms_3s") or {}).get("span_db"),
            "rms_dbfs": ch.get("rms_dbfs"),
            "true_peak_dbtp": ch.get("true_peak_dbtp"),
            "digital_silence": ch.get("digital_silence"),
        })
    return {"dr": dr, "channels": channels}


def extract_summary(qc: dict[str, Any], build: dict[str, Any] | None) -> dict[str, Any]:
    meas = qc.get("measurements") or {}
    paths = meas.get("paths") or {}
    tracks = meas.get("tracks") or {}

    path_rows: dict[str, dict[str, Any]] = {}
    adm_tp = max_channel_tp(tracks)
    if adm_tp is not None or tracks.get("channels"):
        path_rows["adm"] = {"max_dbtp": adm_tp, **dynamics(tracks)}

    for name in ("triple-balance", "ear", "room-binaural", "saf-binaural"):
        m = paths.get(name)
        if not isinstance(m, dict):
            continue
        path_rows[name] = {
            "integrated_lufs": m.get("integrated_lufs"),
            "max_dbtp": max_channel_tp(m),
            **dynamics(m),
        }

    tb = paths.get("triple-balance") or {}
    sf = tb.get("soundfield") or {}
    cd = tb.get("center_dominance") or {}
    imaging = (qc.get("deltas") or {}).get("imaging") or {}
    downmix = meas.get("downmix") or {}
    codecs_raw = qc.get("codecs") or {}

    codecs_summary: dict[str, Any] = {}
    for cname, cdata in codecs_raw.items():
        if not isinstance(cdata, dict):
            continue
        cimg = cdata.get("imaging") or {}
        codecs_summary[cname] = {
            "max_dbtp": max_channel_tp(cdata.get("meter")),
            **dynamics(cdata.get("meter") or {}),
            "side_retention": (cimg.get("overall") or {}).get("side_retention")
            if isinstance(cimg.get("overall"), dict)
            else cimg.get("side_retention"),
            "ild_retention": (cimg.get("overall") or {}).get("ild_retention")
            if isinstance(cimg.get("overall"), dict)
            else cimg.get("ild_retention"),
            "max_channel_power_delta": cimg.get("max_channel_power_delta"),
        }

    build_summary = None
    if isinstance(build, dict):
        attempts_out = []
        for idx, att in enumerate(build.get("attempts") or [], 1):
            if not isinstance(att, dict):
                continue
            attempts_out.append(
                {
                    "round": idx,
                    "gain_db": att.get("gain_db"),
                    "static_reduction_db": att.get("static_reduction_db"),
                    "max_gr_db": att.get("max_gr_db"),
                    "loudness_delta_lu": att.get("loudness_delta_lu"),
                    "remaining_excess_db": att.get("remaining_excess_db"),
                    "max_dbtp": (att.get("measurement") or {}).get("max_dbtp"),
                }
            )
        probe = build.get("probe") or {}
        proj_hotspots = (probe.get("projected_peak_hotspots") or {}).get("paths") or {}
        top_hotspots: list[dict[str, Any]] = []
        for p_name, evs in proj_hotspots.items():
            if isinstance(evs, list):
                for ev in evs[:2]:
                    if isinstance(ev, dict):
                        top_hotspots.append({"path": p_name, **ev})
        status = build.get("status")
        build_summary = {
            "status": status,
            "candidate_passed": status == "candidate_passed"
            if status is not None
            else build.get("candidate_passed"),
            "attempts": attempts_out,
            "projected_hotspots_sample": top_hotspots[:8],
        }

    max_dbtp = meas.get("max_dbtp")
    center_fraction = sf.get("center_fraction")
    speaker_drs = [
        path_rows[k]["dr"]
        for k in ("triple-balance", "ear")
        if k in path_rows and isinstance(path_rows[k].get("dr"), (int, float))
    ]
    binaural_drs = [
        path_rows[k]["dr"]
        for k in ("room-binaural", "saf-binaural")
        if k in path_rows and isinstance(path_rows[k].get("dr"), (int, float))
    ]
    min_speaker_dr = min(speaker_drs) if speaker_drs else None
    max_binaural_dr = max(binaural_drs) if binaural_drs else None
    speaker_minus_binaural_dr = (
        min_speaker_dr - max_binaural_dr
        if min_speaker_dr is not None and max_binaural_dr is not None
        else None
    )
    peak_gap_to_minus1_db = (
        -1.0 - float(max_dbtp) if isinstance(max_dbtp, (int, float)) else None
    )

    return {
        "status": qc.get("status"),
        "max_dbtp": max_dbtp,
        "loudest_speaker_lufs": meas.get("loudest_speaker_lufs"),
        "max_gr_db": qc.get("max_gr_db"),
        "violations": qc.get("violations") or [],
        "warnings": qc.get("warnings") or [],
        "paths": path_rows,
        "diagnostics": {
            "peak_gap_to_minus1_db": peak_gap_to_minus1_db,
            "center_near_zero": (
                isinstance(center_fraction, (int, float)) and center_fraction < 0.01
            ),
            "min_speaker_dr": min_speaker_dr,
            "max_binaural_dr": max_binaural_dr,
            "speaker_minus_binaural_dr": speaker_minus_binaural_dr,
            "multichannel_dr_below_binaural": (
                speaker_minus_binaural_dr is not None
                and speaker_minus_binaural_dr < -0.5
            ),
        },
        "soundfield": {
            "center_fraction": center_fraction,
            "lr_fraction": sf.get("lr_fraction"),
            "front_rear_ratio": sf.get("front_rear_ratio"),
            "height_fraction": sf.get("height_fraction"),
            "lr_skew": sf.get("lr_skew"),
        },
        "center_dominance": {
            "overall_center_fraction": cd.get("overall_center_fraction"),
            "max_window": cd.get("max_window"),
            "worst_section": max(
                cd.get("sections") or [],
                key=lambda s: s.get("center_fraction") or 0.0,
                default=None,
            ),
        },
        "stereo_imaging": {
            "overall": imaging.get("overall"),
            "top_hotspots": (imaging.get("hotspots") or [])[:5],
        },
        "downmix": {
            k: {
                "integrated_lufs": v.get("integrated_lufs"),
                "max_dbtp": max_channel_tp(v),
                **dynamics(v),
            }
            for k, v in downmix.items()
            if isinstance(v, dict)
        },
        "codecs": codecs_summary,
        "build": build_summary,
    }


def channel_rows(row: dict[str, Any]) -> list[str]:
    if not row["channels"]:
        return []
    lines = ["      #   DR (dB)   3s P90-P10 (dB)   RMS (dBFS)   TP (dBTP)   Channel"]
    for ch in row["channels"]:
        silent = " (silent)" if ch["digital_silence"] else ""
        lines.append(
            f"    {ch['index'] + 1:3d}   {fmt(ch['dr_db']):>7}   "
            f"{fmt(ch['rms_3s_span_db']):>15}   {fmt(ch['rms_dbfs']):>10}   "
            f"{fmt(ch['true_peak_dbtp']):>9}   {ch['label']}{silent}"
        )
    return lines


def render_text(s: dict[str, Any]) -> str:
    lines: list[str] = []
    lines.append(
        f"QC Status: {s['status']} | Max TP: {fmt(s['max_dbtp'], ' dBTP')} | "
        f"Loudest 7.1.4: {fmt(s['loudest_speaker_lufs'], ' LUFS')} | "
        f"Max GR: {fmt(s['max_gr_db'], ' dB')}"
    )
    lines.append(f"Violations: {len(s['violations'])} | Warnings: {len(s['warnings'])}")

    lines.append("\n[Required Paths & ADM]")
    for name, row in s["paths"].items():
        if name == "adm":
            lines.append(f"  - adm: max_tp={fmt(row['max_dbtp'], ' dBTP')}")
        else:
            lines.append(
                f"  - {name:14s}: LUFS={fmt(row['integrated_lufs'])}, "
                f"TP={fmt(row['max_dbtp'], ' dBTP')}, DR={fmt(row['dr'], '', 1)}"
            )
        lines.extend(channel_rows(row))

    sf = s["soundfield"]
    cd = s["center_dominance"]
    lines.append("\n[3D Soundfield (triple-balance)]")
    lines.append(
        f"  C%={fmt_pct(sf['center_fraction'])} | "
        f"L+R%={fmt_pct(sf['lr_fraction'])} | "
        f"Height%={fmt_pct(sf['height_fraction'])} | "
        f"Front/Rear={fmt(sf['front_rear_ratio'])} | "
        f"L/R skew={fmt(sf['lr_skew'], '', 3)}"
    )
    if cd["max_window"]:
        mw = cd["max_window"]
        lines.append(
            f"  Worst C window: {fmt_pct(mw.get('center_fraction'))} "
            f"@ {fmt(mw.get('start_s'), 's', 1)}-{fmt(mw.get('end_s'), 's', 1)}"
        )
    if cd["worst_section"]:
        ws = cd["worst_section"]
        lines.append(
            f"  Worst C section: {ws.get('id')} = {fmt_pct(ws.get('center_fraction'))}"
        )

    ov = s["stereo_imaging"].get("overall")
    if isinstance(ov, dict):
        lines.append("\n[Stereo Imaging vs Original (triple-balance 2.0, >=200 Hz)]")
        lines.append(
            f"  side_retention={fmt_pct(ov.get('side_retention'))} | "
            f"ild_retention={fmt_pct(ov.get('ild_retention'))} | "
            f"collapsed={fmt_pct(ov.get('collapsed_fraction'))} "
            f"(max run {ov.get('max_consecutive_collapsed', 'n/a')} wins)"
        )
        for h in s["stereo_imaging"].get("top_hotspots") or []:
            lines.append(
                f"    hotspot {fmt(h.get('start_s'), 's', 1)}-{fmt(h.get('end_s'), 's', 1)}: "
                f"Side {fmt_pct(h.get('ref_side_fraction'))}->{fmt_pct(h.get('cand_side_fraction'))}, "
                f"ILD {fmt(h.get('ref_ild_db'), 'dB', 1)}->{fmt(h.get('cand_ild_db'), 'dB', 1)}"
            )

    if s["downmix"]:
        lines.append("\n[Downmixes]")
        for k, v in s["downmix"].items():
            lines.append(
                f"  - {k:5s}: LUFS={fmt(v.get('integrated_lufs'))}, "
                f"TP={fmt(v.get('max_dbtp'), ' dBTP')}, DR={fmt(v['dr'])}"
            )
            lines.extend(channel_rows(v))

    if s["codecs"]:
        lines.append("\n[Codec / Clustering Round-Trips]")
        for cname, cv in s["codecs"].items():
            lines.append(
                f"  - {cname:8s}: TP={fmt(cv.get('max_dbtp'), ' dBTP')}, DR={fmt(cv['dr'])}, "
                f"side_ret={fmt_pct(cv.get('side_retention'))}, "
                f"ild_ret={fmt_pct(cv.get('ild_retention'))}, "
                f"max_ch_delta={fmt(cv.get('max_channel_power_delta'), '', 4)}"
            )
            lines.extend(channel_rows(cv))

    if s["build"]:
        lines.append(f"\n[Build Convergence] {s['build']['status'] or 'n/a'}")
        for att in s["build"]["attempts"]:
            lines.append(
                f"  round {att['round']}: gain={fmt(att['gain_db'], ' dB')}, "
                f"static_cut={fmt(att['static_reduction_db'], ' dB')}, "
                f"max_gr={fmt(att['max_gr_db'], ' dB')}, "
                f"tp={fmt(att['max_dbtp'], ' dBTP')}, "
                f"excess={fmt(att['remaining_excess_db'], ' dB')}"
            )

    diag = s.get("diagnostics") or {}
    notes: list[str] = []
    if diag.get("center_near_zero"):
        notes.append(
            "physical center C% < 1.0%: verify whether a centered instrument/vocal is missing its physical C anchor"
        )
    if diag.get("multichannel_dr_below_binaural"):
        notes.append(
            f"multichannel DR inversion: min 7.1.4 DR={fmt(diag['min_speaker_dr'], '', 1)} "
            f"< max binaural DR={fmt(diag['max_binaural_dr'], '', 1)} "
            f"(delta {fmt(diag['speaker_minus_binaural_dr'], ' dB', 1)})"
        )
    gap = diag.get("peak_gap_to_minus1_db")
    if isinstance(gap, (int, float)) and gap > 1.5:
        notes.append(
            f"unused peak headroom: Max TP is {fmt(gap, ' dB')} below the -1.0 dBTP target"
        )
    if notes:
        lines.append("\n[Diagnostic Checks]")
        for note in notes:
            lines.append(f"  ! {note}")

    if s["violations"]:
        lines.append("\n[VIOLATIONS (BLOCKING)]")
        for v in s["violations"]:
            lines.append(f"  ! {json.dumps(v, ensure_ascii=False)}")

    if s["warnings"]:
        lines.append("\n[WARNINGS]")
        for w in s["warnings"]:
            lines.append(f"  * {json.dumps(w, ensure_ascii=False)}")

    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Summarize mremix qc.json and optional build.json."
    )
    ap.add_argument("qc_json", type=Path, help="Path to mremix qc report JSON")
    ap.add_argument(
        "build_json", type=Path, nargs="?", default=None, help="Optional build.json"
    )
    ap.add_argument("--json", action="store_true", help="Emit compact JSON summary")
    args = ap.parse_args()

    qc = json.loads(args.qc_json.read_text(encoding="utf-8"))
    build = (
        json.loads(args.build_json.read_text(encoding="utf-8"))
        if args.build_json is not None
        else None
    )
    summary = extract_summary(qc, build)

    if args.json:
        print(json.dumps(summary, ensure_ascii=False, indent=2))
    else:
        sys.stdout.write(render_text(summary))

    return 0 if summary["status"] == "passed" and not summary["violations"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
