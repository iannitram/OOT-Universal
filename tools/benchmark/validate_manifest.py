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
CAPTURE_METRICS = {"PresentMonV1": "MsBetweenPresents", "RX_VK_FRAME_LOG": "RX_VK_FRAME_LOG"}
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
    """Raise `ManifestError(message)` when `condition` is false."""
    if not condition:
        raise ManifestError(message)


def _only_keys(value, allowed, name):
    """Verify `value` is a dict containing no keys outside `allowed`."""
    _require(isinstance(value, dict), f"{name} must be an object")
    unknown = set(value) - set(allowed)
    _require(not unknown, f"{name} has unknown fields: {', '.join(sorted(unknown))}")


def _number(value, name, *, minimum=0, maximum=1_000_000_000):
    """Validate that `value` is a finite numeric scalar within `[minimum, maximum]`."""
    _require(isinstance(value, (int, float)) and not isinstance(value, bool), f"{name} must be numeric")
    if isinstance(value, float):
        _require(math.isfinite(value), f"{name} must be finite")
    _require(value <= maximum, f"{name} must be <= {maximum}")
    try:
        number = float(value)
    except OverflowError as error:
        raise ManifestError(f"{name} is outside finite numeric bounds") from error
    _require(math.isfinite(number) and number >= minimum, f"{name} must be finite and >= {minimum}")
    _require(number <= maximum, f"{name} must be <= {maximum}")
    return number


def _text(value, name):
    """Require `value` to be a non-empty string and return its stripped form."""
    _require(isinstance(value, str) and bool(value.strip()), f"{name} is required")
    return value.strip()


def _validate_candidate(name, candidate):
    """Validate candidate commit pin, artifact digest, patch records, and provenance metadata."""
    _only_keys(candidate, {"source_commit", "source_url", "artifact_name", "artifact_sha256", "build_record", "patch_records", "patch_status", "provenance"}, f"{name} candidate")
    expected = CANDIDATES[name]
    _require(candidate.get("source_commit") == expected["commit"], f"{name} source commit is not the selected pin")
    _require(candidate.get("source_url") == expected["source_url"], f"{name} source URL is not the selected source")
    _text(candidate.get("artifact_name"), f"{name} artifact name")
    artifact_digest = candidate.get("artifact_sha256")
    _require(isinstance(artifact_digest, str) and HASH_RE.fullmatch(artifact_digest) is not None,
             f"{name} artifact SHA-256 must be 64 lowercase hex characters")
    _text(candidate.get("build_record"), f"{name} build record reference")
    _require(isinstance(candidate.get("patch_records"), list), f"{name} patch_records must be a list")
    _require(all(isinstance(ref, str) and ref.strip() for ref in candidate["patch_records"]),
             f"{name} patch record references must be nonempty strings")
    if name == "projectrelink":
        _require("provenance" not in candidate, "ProjectReLink uses local-build provenance, not the Longshot release signature route")
        patch_status = candidate.get("patch_status")
        _require(patch_status in {"patched", "unpatched"}, "ProjectReLink patch_status must be patched or unpatched")
        if patch_status == "patched":
            _require(bool(candidate["patch_records"]), "patched ProjectReLink builds require patch records")
        else:
            _require(not candidate["patch_records"], "unpatched ProjectReLink builds cannot list patch records")
        return
    provenance = candidate.get("provenance")
    _only_keys(provenance, {"signed_manifest_sha256", "signature_result", "verification_record", "signer_key_id", "verification_method", "attestation", "artifact_entry_match", "artifact_entry_sha256"}, "longshot provenance")
    manifest_digest = provenance.get("signed_manifest_sha256")
    _require(isinstance(manifest_digest, str) and HASH_RE.fullmatch(manifest_digest) is not None,
             "longshot signed-manifest SHA-256 must be 64 lowercase hex characters")
    _require(provenance.get("signature_result") == "verified",
             "longshot signed-manifest verification must be recorded as verified")
    _text(provenance.get("verification_record"), "longshot verification record reference")
    _text(provenance.get("signer_key_id"), "longshot signer key id")
    _text(provenance.get("verification_method"), "longshot verification method")
    _require(provenance.get("attestation") == "caller-reported",
             "longshot provenance attestation must be labeled caller-reported")
    _require(provenance.get("artifact_entry_match") == "matched",
             "longshot exact candidate digest must be recorded as matching a signed artifact entry")
    _require(provenance.get("artifact_entry_sha256") == artifact_digest,
             "longshot signed artifact entry digest must match the candidate digest")


def _validate_settings(settings):
    """Validate matched hardware, capture, power-profile, warm-cache, and correctness settings."""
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
    _require(CAPTURE_METRICS.get(settings["capture_method"]) == settings["metric"],
             "capture method and metric must be a supported matching pair")
    _require(settings["os_version"].lower().startswith(("steamos", "linux")),
             "manifest version 1 supports Linux and SteamOS host-load evidence only")
    idle = settings.get("idle_host")
    _only_keys(idle, {"attestation", "loadavg_source", "one_minute_load", "no_competing_builds", "record_reference"}, "idle_host")
    _require(idle.get("attestation") == "caller-reported", "idle_host attestation must be caller-reported")
    _require(idle.get("loadavg_source") == "/proc/loadavg", "Linux/SteamOS idle host load must cite /proc/loadavg")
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
    """Validate a complete version-1 paired benchmark manifest and return a summary status dict."""
    _only_keys(data, {"schema_version", "attestation_scope", "candidates", "settings", "runs"}, "manifest")
    _require(type(data.get("schema_version")) is int and data.get("schema_version") == VERSION,
             f"schema_version must be integer {VERSION}")
    _require(data.get("attestation_scope") == "caller-reported; not independently verified",
             "manifest must label attestations as caller-reported and unverified")
    candidates = data.get("candidates")
    _require(isinstance(candidates, dict) and set(candidates) == set(CANDIDATES),
             "manifest must contain exactly projectrelink and longshot")
    for name in CANDIDATES:
        candidate = candidates[name]
        _require(isinstance(candidate, dict), f"{name} candidate must be an object")
        digest = candidate.get("artifact_sha256")
        _require(isinstance(digest, str) and HASH_RE.fullmatch(digest) is not None,
                 f"{name} artifact SHA-256 must be 64 lowercase hex characters")
    _require(candidates["projectrelink"]["artifact_sha256"] != candidates["longshot"]["artifact_sha256"],
             "candidate artifact SHA-256 values must be distinct")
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
        _validate_settings(record.get("settings"))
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
            boundary_span = observed_stop - observed_start
            _require(abs(boundary_span - WINDOW_SECONDS) <= 0.5,
                     f"{name} window {index} has insufficient observed coverage")
            interval_span = _number(window.get("observed_interval_span_s"), f"{name} window {index} observed_interval_span_s")
            _require(WINDOW_SECONDS - 0.5 <= interval_span <= WINDOW_SECONDS + 0.5,
                     f"{name} window {index} has insufficient observed interval span")
            _require(abs(interval_span - boundary_span) <= 0.5,
                     f"{name} window {index} observed interval span disagrees with boundary timestamps")
            for metric in ("average_fps", "p99_ms", "max_ms"):
                maximum = 120 if metric == "average_fps" else WINDOW_SECONDS * 1000
                _number(window.get(metric), f"{name} window {index} {metric}", minimum=0.000001, maximum=maximum)
            _require(window["average_fps"] <= settings["frame_cap"] + 0.5,
                     f"{name} window {index} average FPS exceeds the 60 FPS cap")
            _require(window["p99_ms"] <= window["max_ms"], f"{name} window {index} p99_ms cannot exceed max_ms")
            frame_count = window.get("frame_count")
            _require(type(frame_count) is int and 2 <= frame_count <= 100_000,
                     f"{name} window {index} frame_count must be an integer from 2 to 100000")
            fps_from_count_and_span = frame_count / interval_span
            rounding_tolerance = 0.001 + window["average_fps"] * 0.0005 / interval_span
            _require(abs(window["average_fps"] - fps_from_count_and_span) <= rounding_tolerance,
                     f"{name} window {index} frame count, interval span and average FPS disagree")
            mean_interval_ms = (interval_span - 0.0005) * 1000 / frame_count
            _require(window["max_ms"] + 0.0005 >= mean_interval_ms,
                     f"{name} window {index} maximum frame time is below the mean interval")
            ref = _text(window.get("record_reference"), f"{name} window {index} record_reference")
            _require(ref not in all_record_refs, f"{name} window {index} must reference a distinct capture record")
            all_record_refs.add(ref)
            capture_refs.add(ref)
        soak = record.get("soak")
        _only_keys(soak, {"attestation", "duration_s", "outcome", "completion", "record_reference"}, f"{name} soak")
        _require(soak.get("attestation") == "caller-reported", f"{name} soak must be labeled caller-reported")
        duration = _number(soak.get("duration_s"), f"{name} soak duration", minimum=0.001, maximum=SOAK_SECONDS)
        outcome = soak.get("outcome")
        completion = soak.get("completion")
        if outcome == "completed_no_crash_or_hang":
            _require(completion == "completed_30m" and duration >= SOAK_SECONDS,
                     f"{name} successful soak must be a completed 1800-second record")
        else:
            _require(
                isinstance(outcome, str) and outcome in {"crash", "hang"}
                and completion == "stopped_on_failure" and duration < SOAK_SECONDS,
                f"{name} early soak failure must record crash/hang and stop before 1800 seconds",
            )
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
    """CLI entrypoint reading a regular manifest JSON file and validating its schema and bounds."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, help="redacted version-1 benchmark JSON")
    args = parser.parse_args(argv)
    try:
        # Open without blocking and verify S_ISREG before reading a bounded byte count.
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
            """JSON `parse_constant` hook rejecting `NaN`, `Infinity`, and `-Infinity`."""
            raise ManifestError(f"nonfinite JSON constant {value} is forbidden")

        def unique_object(pairs):
            """JSON `object_pairs_hook` rejecting duplicate keys in manifest objects."""
            value = {}
            for key, item in pairs:
                if key in value:
                    raise ManifestError(f"duplicate JSON field: {key}")
                value[key] = item
            return value

        data = json.loads(raw.decode("utf-8"), parse_constant=reject_constant, object_pairs_hook=unique_object)
        result = validate_manifest(data)
    except (OSError, UnicodeError, json.JSONDecodeError, ManifestError, ValueError, TypeError, RecursionError) as error:
        parser.exit(1, f"Manifest error: {error}\n")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
