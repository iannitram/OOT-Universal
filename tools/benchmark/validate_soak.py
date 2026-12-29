"""Fail-closed 30-minute soak validator for #109 / SPEC.md M3."""

from __future__ import annotations

import argparse
import json
import math
import re
from pathlib import Path
from typing import Any

MIN_SOAK_SECONDS = 1800.0
TARGET_FPS_HANDHELD = 60.0
FLOOR_FPS_FALLBACK = 30.0
MAX_HOST_LOAD = 1.5

_UNREDACTED_PATH_RE = re.compile(
    r"(?:/home/[^\s'\"]+|/Users/[^\s'\"]+|(?:\\\\\?\\|//\?/)?[A-Za-z]:[\\/][Uu][Ss][Ee][Rr][Ss][\\/][^\s'\"]+)"
)


def _require_non_negative_float(value: Any, field: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise TypeError(f"{field} must be a finite non-negative number")
    num = float(value)
    if not math.isfinite(num) or num < 0.0:
        raise ValueError(f"{field} must be finite and non-negative")
    return num


def _require_non_negative_int(value: Any, field: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise TypeError(f"{field} must be a non-negative integer")
    if value < 0:
        raise ValueError(f"{field} must be non-negative")
    return value


def _check_no_unredacted_paths(obj: Any, path: str = "root") -> None:
    if isinstance(obj, str):
        if _UNREDACTED_PATH_RE.search(obj):
            raise ValueError(f"unredacted host path found at {path} (M10 violation)")
    elif isinstance(obj, dict):
        for key, value in obj.items():
            _check_no_unredacted_paths(value, f"{path}.{key}")
    elif isinstance(obj, list):
        for idx, item in enumerate(obj):
            _check_no_unredacted_paths(item, f"{path}[{idx}]")


def validate_soak_record(record: dict[str, Any]) -> dict[str, Any]:
    """Validate a 30-minute soak record fail-closed and classify acceptance."""
    if not isinstance(record, dict):
        raise TypeError("soak record must be a JSON object")
    _check_no_unredacted_paths(record)

    duration_s = _require_non_negative_float(record.get("duration_seconds"), "duration_seconds")
    if duration_s < MIN_SOAK_SECONDS:
        raise ValueError(
            f"soak duration {duration_s:.1f}s is shorter than required {MIN_SOAK_SECONDS:.1f}s"
        )

    crashes = _require_non_negative_int(record.get("crashes", 0), "crashes")
    hangs = _require_non_negative_int(record.get("hangs", 0), "hangs")
    if crashes > 0 or hangs > 0:
        raise ValueError(f"soak stability failed: crashes={crashes}, hangs={hangs}")

    if record.get("clean_exit") is not True:
        raise ValueError("soak failed: clean_exit must be true")
    if record.get("warm_caches") is not True:
        raise ValueError("soak failed: warm_caches must be true")

    host_load_max = _require_non_negative_float(record.get("host_load_max"), "host_load_max")
    if host_load_max >= MAX_HOST_LOAD:
        raise ValueError(
            f"quiet-host gate failed: host_load_max={host_load_max:.3f} >= {MAX_HOST_LOAD:.1f}"
        )

    avg_fps = _require_non_negative_float(record.get("steady_avg_fps"), "steady_avg_fps")
    if avg_fps >= TARGET_FPS_HANDHELD:
        acceptance = "pass_60fps_target"
    elif avg_fps >= FLOOR_FPS_FALLBACK:
        acceptance = "pass_30fps_fallback_floor"
    else:
        raise ValueError(
            f"soak FPS {avg_fps:.2f} is below fallback floor {FLOOR_FPS_FALLBACK:.1f}"
        )

    return {
        "duration_seconds": round(duration_s, 3),
        "steady_avg_fps": round(avg_fps, 3),
        "host_load_max": round(host_load_max, 3),
        "crashes": crashes,
        "hangs": hangs,
        "clean_exit": True,
        "warm_caches": True,
        "soak_acceptance": acceptance,
    }


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint for fail-closed 30-minute soak validation."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("soak_json", type=Path, help="Soak summary JSON record")
    args = parser.parse_args(argv)
    try:
        record = json.loads(args.soak_json.read_text(encoding="utf-8"))
        result = validate_soak_record(record)
    except (OSError, ValueError, TypeError, json.JSONDecodeError) as error:
        parser.exit(1, f"Soak validation error: {error}\n")
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
