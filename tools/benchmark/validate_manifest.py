"""Validate redacted paired benchmark records; attestations remain caller-reported."""

import argparse
import json
import math
import os
import re
import stat
from pathlib import Path

VERSION = 1
WINDOW_SECONDS = 60.0
SOAK_SECONDS = 1800.0
MAX_BYTES = 256 * 1024
HASH_RE = re.compile(r"^[0-9a-f]{64}$")
CANDIDATES = {
    "projectrelink": {
        "commit": "16cba0845075868d211c63674156fa37401d852e",
        "source_url": "https://github.com/pixl27/ProjectReLink/tree/16cba0845075868d211c63674156fa37401d852e",
    },
    "longshot": {
        "commit": "7015105c64ba1d248dec559ce045b9b0e52c5b85",
        "source_url": "https://git.magicbean.dev/MagicBeanDev/Longshot/releases/tag/nightly-837-7015105c",
    },
}


class ManifestError(ValueError):
    """The supplied manifest is incomplete or does not establish a comparison."""


def _require(condition, message):
    if not condition:
        raise ManifestError(message)


def _only_keys(value, allowed, name):
    _require(isinstance(value, dict), f"{name} must be an object")
    unknown = set(value) - set(allowed)
    _require(not unknown, f"{name} has unknown fields: {', '.join(sorted(unknown))}")


def _number(value, name, *, minimum=0, maximum=1_000_000_000):
    _require(isinstance(value, (int, float)) and not isinstance(value, bool), f"{name} must be numeric")
    _require(math.isfinite(value) and value >= minimum, f"{name} must be finite and >= {minimum}")
    _require(value <= maximum, f"{name} must be <= {maximum}")
    return float(value)


def _text(value, name):
    _require(isinstance(value, str) and bool(value.strip()), f"{name} is required")
    return value.strip()


def _validate_candidate(name, candidate):
    _only_keys(candidate, {"source_commit", "source_url", "artifact_name", "artifact_sha256", "build_record", "patch_records", "provenance"}, f"{name} candidate")
    expected = CANDIDATES[name]
    _require(candidate.get("source_commit") == expected["commit"], f"{name} source commit is not the selected pin")
    _require(candidate.get("source_url") == expected["source_url"], f"{name} source URL is not the selected source")
    _text(candidate.get("artifact_name"), f"{name} artifact name")
    _require(HASH_RE.fullmatch(str(candidate.get("artifact_sha256", ""))) is not None,
             f"{name} artifact SHA-256 must be 64 lowercase hex characters")
    _text(candidate.get("build_record"), f"{name} build record reference")
    _require(isinstance(candidate.get("patch_records"), list), f"{name} patch_records must be a list")
    _require(all(isinstance(ref, str) and ref.strip() for ref in candidate["patch_records"]),
             f"{name} patch record references must be nonempty strings")
    if name == "projectrelink":
        _require("provenance" not in candidate, "ProjectReLink uses local-build provenance, not the Longshot release signature route")
        return
    provenance = candidate.get("provenance")
    _only_keys(provenance, {"signed_manifest_sha256", "signature_result", "verification_record", "signer_key_id", "verification_method", "attestation"}, "longshot provenance")
    _require(HASH_RE.fullmatch(str(provenance.get("signed_manifest_sha256", ""))) is not None,
             "longshot signed-manifest SHA-256 must be 64 lowercase hex characters")
    _require(provenance.get("signature_result") == "verified",
             "longshot signed-manifest verification must be recorded as verified")
    _text(provenance.get("verification_record"), "longshot verification record reference")
    _text(provenance.get("signer_key_id"), "longshot signer key id")
    _text(provenance.get("verification_method"), "longshot verification method")
    _require(provenance.get("attestation") == "caller-reported",
             "longshot provenance attestation must be labeled caller-reported")


def _validate_settings(settings):
    _only_keys(settings, {
        "device_model", "os_version", "gpu", "driver", "scene_route", "render_resolution",
        "output_resolution", "refresh_hz", "frame_cap", "upscaling", "frame_generation",
        "frame_pacing", "capture_method", "capture_version", "metric", "power_profile",
        "idle_host", "warm_cache", "render_correctness",
    }, "matched settings")
    required = (
        "device_model", "os_version", "gpu", "driver", "scene_route", "render_resolution",
        "output_resolution", "upscaling", "frame_generation",
        "frame_pacing", "capture_method", "capture_version", "metric", "power_profile",
    )
    for key in required:
        _text(settings.get(key), f"settings.{key}")
    _number(settings.get("refresh_hz"), "settings.refresh_hz", minimum=1)
    _require(_number(settings.get("frame_cap"), "settings.frame_cap", minimum=1) == 60,
             "settings.frame_cap must be 60")
    _require(settings["upscaling"].lower() == "off", "upscaling must be off for this comparison")
    _require(settings["frame_generation"].lower() == "off", "frame generation must be off for this comparison")
    _require(settings["frame_pacing"].lower() == "off", "frame pacing must be off for this comparison")
    _require(settings["power_profile"].lower() in {"performance", "turbo"}, "power profile must be performance or turbo")
    _require(settings["metric"] in {"MsBetweenPresents", "RX_VK_FRAME_LOG"}, "unsupported capture metric")
    idle = settings.get("idle_host")
    _only_keys(idle, {"attestation", "loadavg_source", "one_minute_load", "no_competing_builds", "record_reference"}, "idle_host")
    _require(idle.get("attestation") == "caller-reported", "idle_host attestation must be caller-reported")
    _require(idle.get("loadavg_source") == "/proc/loadavg", "idle host load must cite /proc/loadavg")
    _require(_number(idle.get("one_minute_load"), "idle_host.one_minute_load") < 1.5,
             "one-minute host load must be below 1.5")
    _require(idle.get("no_competing_builds") is True, "no competing builds must be recorded")
    _text(idle.get("record_reference"), "idle_host.record_reference")
    cache = settings.get("warm_cache")
    _only_keys(cache, {"status", "attestation", "method", "record_reference"}, "warm_cache")
    _require(cache.get("status") == "warm", "warm shader/cache state is required")
    _require(cache.get("attestation") == "caller-reported", "warm-cache attestation must be caller-reported")
    _text(cache.get("method"), "warm_cache.method")
    _text(cache.get("record_reference"), "warm_cache.record_reference")
    correctness = settings.get("render_correctness")
    _only_keys(correctness, {"attestation", "default_vs_rx_vk_wait_gpu_0", "frames_per_mode", "record_reference"}, "render_correctness")
    _require(correctness.get("attestation") == "caller-reported", "render-correctness attestation must be caller-reported")
    _require(correctness.get("default_vs_rx_vk_wait_gpu_0") == "confirmed",
             "default versus RX_VK_WAIT_GPU=0 correctness confirmation is required")
    _require(_number(correctness.get("frames_per_mode"), "render_correctness.frames_per_mode", minimum=60) >= 60,
             "render correctness confirmation needs at least 60 frames per mode")
    _text(correctness.get("record_reference"), "render_correctness.record_reference")


def validate_manifest(data):
    _only_keys(data, {"schema_version", "attestation_scope", "candidates", "settings", "runs"}, "manifest")
    _require(type(data.get("schema_version")) is int and data.get("schema_version") == VERSION,
             f"schema_version must be integer {VERSION}")
    _require(data.get("attestation_scope") == "caller-reported; not independently verified",
             "manifest must label attestations as caller-reported and unverified")
    candidates = data.get("candidates")
    _require(isinstance(candidates, dict) and set(candidates) == set(CANDIDATES),
             "manifest must contain exactly projectrelink and longshot")
    for name in CANDIDATES:
        _validate_candidate(name, candidates[name])

    settings = data.get("settings")
    _validate_settings(settings)
    runs = data.get("runs")
    _require(isinstance(runs, dict) and set(runs) == set(CANDIDATES),
             "runs must contain exactly projectrelink and longshot")
    all_record_refs = set()
    requested_bounds = None
    for name, record in runs.items():
        _only_keys(record, {"settings", "windows", "soak"}, f"{name} run record")
        _require(record.get("settings") == settings, f"{name} settings differ from matched settings")
        windows = record.get("windows")
        _require(isinstance(windows, list) and len(windows) == 2, f"{name} must have exactly two repeat windows")
        capture_refs = set()
        for index, window in enumerate(windows, start=1):
            _only_keys(window, {"attestation", "capture_method", "metric", "requested_start_s", "requested_stop_s", "observed_start_s", "observed_stop_s", "observed_interval_span_s", "average_fps", "p99_ms", "max_ms", "frame_count", "record_reference"}, f"{name} window {index}")
            _require(window.get("attestation") == "caller-reported", f"{name} window {index} must be labeled caller-reported")
            _require(window.get("capture_method") == settings["capture_method"], f"{name} window {index} capture method differs")
            _require(window.get("metric") == settings["metric"], f"{name} window {index} metric differs")
            start = _number(window.get("requested_start_s"), f"{name} window {index} requested_start_s")
            stop = _number(window.get("requested_stop_s"), f"{name} window {index} requested_stop_s")
            _require(stop > start and abs((stop - start) - WINDOW_SECONDS) <= 0.001,
                     f"{name} window {index} must request exactly 60 seconds")
            bounds = (start, stop)
            if requested_bounds is None:
                requested_bounds = bounds
            _require(bounds == requested_bounds, "all candidates and repeats must use identical requested window offsets")
            observed_start = _number(window.get("observed_start_s"), f"{name} window {index} observed_start_s")
            observed_stop = _number(window.get("observed_stop_s"), f"{name} window {index} observed_stop_s")
            _require(abs(observed_start - start) <= 0.5 and abs(observed_stop - stop) <= 0.5,
                     f"{name} window {index} does not cover the requested window")
            _require(observed_stop - observed_start >= WINDOW_SECONDS - 0.5,
                     f"{name} window {index} has insufficient observed coverage")
            interval_span = _number(window.get("observed_interval_span_s"), f"{name} window {index} observed_interval_span_s")
            _require(WINDOW_SECONDS - 0.5 <= interval_span <= WINDOW_SECONDS + 0.5,
                     f"{name} window {index} has insufficient observed interval span")
            for metric in ("average_fps", "p99_ms", "max_ms"):
                maximum = 120 if metric == "average_fps" else WINDOW_SECONDS * 1000
                _number(window.get(metric), f"{name} window {index} {metric}", minimum=0.000001, maximum=maximum)
            _require(window["p99_ms"] <= window["max_ms"], f"{name} window {index} p99_ms cannot exceed max_ms")
            frame_count = window.get("frame_count")
            _require(type(frame_count) is int and 2 <= frame_count <= 100_000,
                     f"{name} window {index} frame_count must be an integer from 2 to 100000")
            ref = _text(window.get("record_reference"), f"{name} window {index} record_reference")
            _require(ref not in all_record_refs, f"{name} window {index} must reference a distinct capture record")
            all_record_refs.add(ref)
            capture_refs.add(ref)
        soak = record.get("soak")
        _only_keys(soak, {"attestation", "duration_s", "outcome", "record_reference"}, f"{name} soak")
        _require(soak.get("attestation") == "caller-reported", f"{name} soak must be labeled caller-reported")
        _require(_number(soak.get("duration_s"), f"{name} soak duration", minimum=SOAK_SECONDS) >= SOAK_SECONDS,
                 f"{name} soak must be at least 1800 seconds")
        _require(soak.get("outcome") in {"completed_no_crash_or_hang", "crash", "hang"},
                 f"{name} soak outcome is invalid")
        soak_ref = _text(soak.get("record_reference"), f"{name} soak record_reference")
        _require(soak_ref not in all_record_refs and soak_ref not in capture_refs,
                 f"{name} soak must have a separate record from its captures")
        all_record_refs.add(soak_ref)
    return {
        "status": "schema_valid",
        "attestation_scope": "caller-reported; not independently verified",
        "benchmark_acceptance": False,
        "windows_per_candidate": 2,
        "soaks_per_candidate": 1,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, help="redacted version-1 benchmark JSON")
    args = parser.parse_args(argv)
    try:
        fd = os.open(args.manifest, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0))
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                raise ManifestError("manifest must be a regular file")
            raw = os.read(fd, MAX_BYTES + 1)
        finally:
            os.close(fd)
        if len(raw) > MAX_BYTES:
            raise ManifestError(f"manifest exceeds {MAX_BYTES} byte limit")

        def reject_constant(value):
            raise ManifestError(f"nonfinite JSON constant {value} is forbidden")

        def unique_object(pairs):
            value = {}
            for key, item in pairs:
                if key in value:
                    raise ManifestError(f"duplicate JSON field: {key}")
                value[key] = item
            return value

        data = json.loads(raw.decode("utf-8"), parse_constant=reject_constant, object_pairs_hook=unique_object)
        result = validate_manifest(data)
    except (OSError, UnicodeError, json.JSONDecodeError, ManifestError, ValueError, RecursionError) as error:
        parser.exit(1, f"Manifest error: {error}\n")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
