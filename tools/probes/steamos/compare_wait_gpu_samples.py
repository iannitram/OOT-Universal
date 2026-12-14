"""Fail-closed comparison of paired SteamOS WAIT_GPU image samples."""

import argparse
import csv
import io
import itertools
import json
import math
from pathlib import Path

MATCH_FIELDS = (
    "scene", "camera", "profile", "resolution", "render_scale", "fps_cap",
    "upscaler", "frame_generation", "warm_cache", "capture_backend",
)
MIN_FRAMES = 60
MAX_LOAD = 1.5
MAX_METADATA_BYTES = 32 * 1024
MAX_SAMPLE_BYTES = 10 * 1024 * 1024
MAX_FRAME_GAP_SECONDS = 0.5
MIN_CAPTURE_SPAN_SECONDS = 0.5
MAX_CAPTURE_SPAN_SECONDS = 6.0
MAX_PAIRED_TIMESTAMP_DELTA_SECONDS = 0.25
METADATA_FIELDS = set(MATCH_FIELDS) | {"host_load", "policy", "capture_sha256"}


def read_metadata(path):
    """Read and strictly validate a bounded capture metadata JSON sidecar."""
    try:
        raw = read_bounded(path, MAX_METADATA_BYTES)
        data = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object,
                          parse_constant=reject_json_constant)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"cannot read metadata {path}: {error}") from error
    required = set(MATCH_FIELDS) | {"host_load", "policy", "capture_sha256"}
    if not isinstance(data, dict) or not required <= data.keys():
        raise ValueError(f"{path}: missing required metadata fields")
    if data.keys() != METADATA_FIELDS:
        raise ValueError(f"{path}: unexpected metadata fields")
    if data["policy"] not in ("default", "wait_gpu_0"):
        raise ValueError(f"{path}: policy must be default or wait_gpu_0")
    for field in ("scene", "camera", "resolution", "render_scale", "fps_cap", "upscaler", "frame_generation"):
        if not isinstance(data[field], str) or not data[field].strip():
            raise ValueError(f"{path}: {field} must be a nonempty string")
    if data["profile"] != "performance":
        raise ValueError(f"{path}: profile must be performance")
    if data["render_scale"] != "100%" or data["fps_cap"] != "60":
        raise ValueError(f"{path}: render_scale must be 100% and fps_cap must be 60")
    if data["upscaler"] != "off" or data["frame_generation"] != "off":
        raise ValueError(f"{path}: upscaler and frame_generation must be off")
    if data["capture_backend"] != "wayland-native":
        raise ValueError(f"{path}: capture must use wayland-native backend")
    if data["warm_cache"] is not True:
        raise ValueError(f"{path}: cache must be warm")
    if (not isinstance(data["capture_sha256"], str) or len(data["capture_sha256"]) != 64
            or any(char not in "0123456789abcdef" for char in data["capture_sha256"].lower())):
        raise ValueError(f"{path}: capture_sha256 must be a SHA-256 hex digest")
    load = data["host_load"]
    if isinstance(load, bool) or not isinstance(load, (int, float)):
        raise TypeError(f"{path}: host_load must be a JSON number")
    if (isinstance(load, float) and not math.isfinite(load)) or load < 0:
        raise ValueError(f"{path}: host_load must be finite and nonnegative")
    data["host_load"] = load
    data["capture_sha256"] = data["capture_sha256"].lower()
    return data


def unique_object(pairs):
    """JSON `object_pairs_hook` rejecting duplicate object keys."""
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON field: {key}")
        result[key] = value
    return result


def reject_json_constant(value):
    """JSON `parse_constant` hook rejecting `NaN`, `Infinity`, and `-Infinity`."""
    raise ValueError(f"invalid JSON number: {value}")


def read_bounded(path, maximum):
    """Read up to `maximum` bytes from `path`, raising `ValueError` if exceeded."""
    with path.open("rb") as source:
        data = source.read(maximum + 1)
    if len(data) > maximum:
        raise ValueError(f"{path}: input exceeds {maximum}-byte limit")
    return data


def read_frames(path):
    """Read and validate a contiguous luma CSV (`frame,time_s,full_yavg,region_yavg`)."""
    frames = []
    try:
        raw = read_bounded(path, MAX_SAMPLE_BYTES)
        source = io.StringIO(raw.decode("utf-8"), newline="")
        rows = csv.DictReader(source, strict=True)
        if rows.fieldnames != ["frame", "time_s", "full_yavg", "region_yavg"]:
            raise ValueError(f"{path}: expected frame,time_s,full_yavg,region_yavg CSV")
        for index, row in enumerate(rows):
            if index >= 100_000:
                raise ValueError(f"{path}: sample exceeds 100000-frame limit")
            if set(row) != {"frame", "time_s", "full_yavg", "region_yavg"} or None in row:
                raise ValueError(f"{path}: malformed sample row {index + 2}")
            try:
                frame = int(row["frame"])
                timestamp = float(row["time_s"])
                full = float(row["full_yavg"])
                region = float(row["region_yavg"])
            except (TypeError, ValueError) as error:
                raise ValueError(f"{path}: invalid sample at row {index + 2}") from error
            previous_time = frames[-1][0] if frames else None
            valid_cadence = (math.isfinite(timestamp) and
                             ((previous_time is None and timestamp == 0) or
                              (previous_time is not None and
                               0 < timestamp - previous_time <= MAX_FRAME_GAP_SECONDS)))
            if frame != index or not valid_cadence or not all(
                    math.isfinite(v) and 0 <= v <= 255 for v in (full, region)):
                raise ValueError(f"{path}: invalid or non-contiguous sample at row {index + 2}")
            frames.append((timestamp, full, region))
    except (OSError, UnicodeDecodeError, csv.Error) as error:
        raise ValueError(f"cannot read samples {path}: {error}") from error
    if len(frames) < MIN_FRAMES:
        raise ValueError(f"{path}: need at least {MIN_FRAMES} frames; found {len(frames)}")
    span = frames[-1][0]
    if not MIN_CAPTURE_SPAN_SECONDS <= span <= MAX_CAPTURE_SPAN_SECONDS:
        raise ValueError(f"{path}: rapid capture span must be {MIN_CAPTURE_SPAN_SECONDS:g}–{MAX_CAPTURE_SPAN_SECONDS:g} seconds")
    return frames


def compare(default_meta, default_csv, wait_meta, wait_csv):
    """Validate paired `default` vs `wait_gpu_0` captures and count full/region luma jumps."""
    default = read_metadata(default_meta)
    wait = read_metadata(wait_meta)
    if default["policy"] != "default" or wait["policy"] != "wait_gpu_0":
        raise ValueError("provide default metadata first and wait_gpu_0 metadata second")
    for field in MATCH_FIELDS:
        if default[field] != wait[field]:
            raise ValueError(f"paired metadata mismatch: {field}")
    if default["host_load"] >= MAX_LOAD or wait["host_load"] >= MAX_LOAD:
        raise ValueError(f"host load must be below {MAX_LOAD:g} for both captures")
    a, b = read_frames(default_csv), read_frames(wait_csv)
    if len(a) != len(b):
        raise ValueError("paired captures must have the same number of frames")
    span_a, span_b = a[-1][0], b[-1][0]
    if abs(span_a - span_b) > max(0.25, 0.10 * max(span_a, span_b)):
        raise ValueError("paired captures have different sampling spans")
    if any(abs(left[0] - right[0]) > MAX_PAIRED_TIMESTAMP_DELTA_SECONDS
           for left, right in zip(a, b)):
        raise ValueError("paired frame timestamps differ by more than 0.25 seconds")
    if default["capture_sha256"] == wait["capture_sha256"]:
        raise ValueError("paired captures must have distinct capture hashes")
    return {
        "frames": len(a),
        "default_full_jumps_gt_1_5": count_jumps([row[1] for row in a], 1.5),
        "default_region_jumps_gt_3": count_jumps([row[2] for row in a], 3.0),
        "wait_gpu_0_full_jumps_gt_1_5": count_jumps([row[1] for row in b], 1.5),
        "wait_gpu_0_region_jumps_gt_3": count_jumps([row[2] for row in b], 3.0),
    }


def count_jumps(values, threshold):
    """Count consecutive sample pairs whose absolute difference exceeds `threshold`."""
    return sum(abs(current - previous) > threshold
               for previous, current in itertools.pairwise(values))


def main():
    """CLI entrypoint comparing paired `default` and `wait_gpu_0` metadata/sample CSVs."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("default_metadata", type=Path)
    parser.add_argument("default_samples", type=Path)
    parser.add_argument("wait_gpu_0_metadata", type=Path)
    parser.add_argument("wait_gpu_0_samples", type=Path)
    args = parser.parse_args()
    try:
        print(json.dumps(compare(args.default_metadata, args.default_samples,
                                args.wait_gpu_0_metadata, args.wait_gpu_0_samples), indent=2))
    except (ValueError, TypeError, OSError, csv.Error, OverflowError, KeyError) as error:
        parser.exit(1, f"Comparison rejected: {error}\n")


if __name__ == "__main__":
    main()
