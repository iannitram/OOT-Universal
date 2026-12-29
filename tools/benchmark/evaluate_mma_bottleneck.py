"""Fail-closed #169 quiet-host GPU pass-timing evaluator."""

from __future__ import annotations

import argparse
import json
import math
import re
from pathlib import Path
from typing import Any

REQUIRED_PRESENTS = 600
MAX_QUIET_HOST_LOAD = 1.5
FRAME_BUDGET_MS_60FPS = 16.6

TRACKED_LABELS = (
    "taau_upscale",
    "9dc98871eb7fc101",
    "fd029a317a9a4b94",
    "software_mma",
)

_HOST_PATH_RE = re.compile(
    r"(?:/home/[^\s'\"]+|/Users/[^\s'\"]+|(?:\\\\\?\\|//\?/)?[A-Za-z]:[\\/][Uu][Ss][Ee][Rr][Ss][\\/][^\s'\"]+)"
)


def redact_host_paths(text: str) -> str:
    """Redact local user home directories per M10."""
    return _HOST_PATH_RE.sub("<redacted-path>", text)


def _require_finite_non_negative(value: Any, name: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise TypeError(f"{name} must be a finite non-negative number")
    num = float(value)
    if not math.isfinite(num) or num < 0.0:
        raise ValueError(f"{name} must be finite and non-negative")
    return num


def _check_quiet_host(host_snapshot: dict[str, Any]) -> None:
    if not isinstance(host_snapshot, dict):
        raise TypeError("host snapshot must be a JSON object")
    load = _require_finite_non_negative(host_snapshot.get("load_1m"), "load_1m")
    if load >= MAX_QUIET_HOST_LOAD:
        raise ValueError(
            f"quiet-host gate failed: load_1m={load:.3f} >= {MAX_QUIET_HOST_LOAD:.1f}"
        )
    profile = host_snapshot.get("platform_profile")
    if profile != "performance":
        raise ValueError(
            f"quiet-host gate failed: platform_profile must be 'performance', got {profile!r}"
        )
    if host_snapshot.get("warm_caches") is not True:
        raise ValueError("quiet-host gate failed: warm_caches must be true")


def _extract_label_totals(report: dict[str, Any]) -> dict[str, float]:
    totals: dict[str, float] = {label: 0.0 for label in TRACKED_LABELS}
    entries = report.get("passes")
    if entries is None:
        return totals
    if not isinstance(entries, list):
        raise TypeError("passes must be a list when present")
    for idx, entry in enumerate(entries):
        if not isinstance(entry, dict):
            raise TypeError(f"passes[{idx}] must be an object")
        label = str(entry.get("label", ""))
        gpu_ms = _require_finite_non_negative(entry.get("gpu_ms", 0.0), f"passes[{idx}].gpu_ms")
        lower = label.lower()
        for tracked in TRACKED_LABELS:
            if tracked in lower:
                totals[tracked] += gpu_ms
    return totals


def evaluate_bottleneck(
    report: dict[str, Any],
    host_snapshot: dict[str, Any],
    *,
    software_mma_active: bool = False,
) -> dict[str, Any]:
    """Evaluate a 600-present vk_gprof report under quiet-host rules (#169)."""
    if not isinstance(report, dict):
        raise TypeError("report must be a JSON object")
    _check_quiet_host(host_snapshot)

    present_count = report.get("present_count")
    if isinstance(present_count, bool) or present_count != REQUIRED_PRESENTS:
        raise ValueError(
            f"expected present_count == {REQUIRED_PRESENTS}, got {present_count!r}"
        )

    total_gpu_ms = _require_finite_non_negative(report.get("total_gpu_ms"), "total_gpu_ms")
    avg_gpu_ms = total_gpu_ms / float(REQUIRED_PRESENTS)

    label_totals = _extract_label_totals(report)
    if not software_mma_active and label_totals["software_mma"] > 0.0:
        software_mma_active = True

    attributed_shares: dict[str, float] = {}
    for label, ms in label_totals.items():
        if total_gpu_ms > 0.0:
            attributed_shares[label] = ms / total_gpu_ms
        else:
            attributed_shares[label] = 0.0

    if avg_gpu_ms <= FRAME_BUDGET_MS_60FPS:
        recommendation = "stop_no_mma_patch_needed"
    elif software_mma_active:
        recommendation = "investigate_rdna_wmma_lane_conversion"
    else:
        recommendation = "investigate_non_mma_gpu_bottleneck"

    notes_raw = str(report.get("notes", ""))
    return {
        "present_count": REQUIRED_PRESENTS,
        "total_gpu_ms": round(total_gpu_ms, 6),
        "avg_gpu_ms_per_frame": round(avg_gpu_ms, 6),
        "frame_budget_ms_60fps": FRAME_BUDGET_MS_60FPS,
        "software_mma_active": software_mma_active,
        "attributed_ms": {k: round(v, 6) for k, v in label_totals.items()},
        "attributed_share": {k: round(v, 6) for k, v in attributed_shares.items()},
        "recommendation": recommendation,
        "notes": redact_host_paths(notes_raw),
    }


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint for #169 GPU pass-timing bottleneck evaluation."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report_json", type=Path, help="Parsed pass-timing JSON report")
    parser.add_argument("host_json", type=Path, help="Quiet-host snapshot JSON")
    parser.add_argument(
        "--software-mma-active",
        action="store_true",
        help="Explicitly mark software-MMA fallback as active",
    )
    args = parser.parse_args(argv)
    try:
        report = json.loads(args.report_json.read_text(encoding="utf-8"))
        host = json.loads(args.host_json.read_text(encoding="utf-8"))
        result = evaluate_bottleneck(
            report,
            host,
            software_mma_active=args.software_mma_active,
        )
    except (OSError, ValueError, TypeError, json.JSONDecodeError) as error:
        parser.exit(1, f"Evaluation error: {redact_host_paths(str(error))}\n")
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
