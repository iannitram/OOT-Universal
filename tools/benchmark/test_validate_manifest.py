"""Focused fail-closed tests for the redacted comparison record."""

import copy
import io
import json
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

from validate_manifest import MAX_BYTES, ManifestError, main, validate_manifest


def window(candidate, index):
    return {
        "attestation": "caller-reported",
        "capture_method": "RX_VK_FRAME_LOG",
        "metric": "RX_VK_FRAME_LOG",
        "requested_start_s": 90,
        "requested_stop_s": 150,
        "observed_start_s": 90,
        "observed_stop_s": 150,
        "observed_interval_span_s": 60,
        "average_fps": 59.9,
        "p99_ms": 18.2,
        "max_ms": 30.4,
        "frame_count": 3595,
        "record_reference": f"redacted-{candidate}-run-{index}",
    }


def make_manifest():
    settings = {
        "device_model": "ROG Flow Z13",
        "os_version": "SteamOS 3.9.5",
        "gpu": "Radeon 8060S",
        "driver": "Mesa fixture version",
        "scene_route": "stationary Link house view",
        "render_resolution": "1280x720",
        "output_resolution": "1920x1080",
        "refresh_hz": 60,
        "frame_cap": 60,
        "upscaling": "off",
        "frame_generation": "off",
        "frame_pacing": "off",
        "capture_method": "RX_VK_FRAME_LOG",
        "capture_version": "renderer build record",
        "metric": "RX_VK_FRAME_LOG",
        "power_profile": "performance",
        "idle_host": {
            "attestation": "caller-reported",
            "loadavg_source": "/proc/loadavg",
            "one_minute_load": 0.25,
            "no_competing_builds": True,
            "record_reference": "redacted-host-record",
        },
        "warm_cache": {
            "status": "warm",
            "attestation": "caller-reported",
            "method": "same scene completed before capture",
            "record_reference": "redacted-cache-record",
        },
        "render_correctness": {
            "attestation": "caller-reported",
            "default_vs_rx_vk_wait_gpu_0": "confirmed",
            "frames_per_mode": 60,
            "record_reference": "redacted-visual-record",
        },
    }
    candidates = {
        "projectrelink": {
            "source_commit": "16cba0845075868d211c63674156fa37401d852e",
            "source_url": "https://github.com/pixl27/ProjectReLink/tree/16cba0845075868d211c63674156fa37401d852e",
            "artifact_name": "ProjectReLink-local-build",
            "artifact_sha256": "a" * 64,
            "build_record": "redacted-local-build-record",
            "patch_records": ["redacted-reviewed-patch-record"],
        },
        "longshot": {
            "source_commit": "7015105c64ba1d248dec559ce045b9b0e52c5b85",
            "source_url": "https://git.magicbean.dev/MagicBeanDev/Longshot/releases/tag/nightly-837-7015105c",
            "artifact_name": "nightly-837-7015105c-linux-x64",
            "artifact_sha256": "c" * 64,
            "build_record": "redacted-release-record",
            "patch_records": [],
            "provenance": {
                "signed_manifest_sha256": "d" * 64,
                "signature_result": "verified",
                "verification_record": "redacted-verification-record",
                "verification_method": "release-keyring and sha256sum",
                "signer_key_id": "fixture-key-id",
                "attestation": "caller-reported",
            },
        },
    }
    return {
        "schema_version": 1,
        "attestation_scope": "caller-reported; not independently verified",
        "candidates": candidates,
        "settings": settings,
        "runs": {
            name: {
                "settings": copy.deepcopy(settings),
                "windows": [window(name, 1), window(name, 2)],
                "soak": {
                    "attestation": "caller-reported",
                    "duration_s": 1800,
                    "outcome": "completed_no_crash_or_hang",
                    "record_reference": f"redacted-{name}-separate-soak-record",
                },
            }
            for name in candidates
        },
    }


class ManifestTests(unittest.TestCase):
    def test_complete_matched_fixture_passes_and_retains_two_windows(self):
        result = validate_manifest(make_manifest())
        self.assertIn("not independently verified", result["attestation_scope"])
        self.assertEqual(result["windows_per_candidate"], 2)
        self.assertEqual(result["soaks_per_candidate"], 1)

    def test_rejects_bad_windows_metadata_and_provenance(self):
        cases = []
        data = make_manifest()
        data["runs"]["longshot"]["windows"][0]["observed_stop_s"] = 149
        cases.append((data, "does not cover the requested window"))
        data = make_manifest()
        data["runs"]["longshot"]["windows"][0]["requested_stop_s"] = float("nan")
        cases.append((data, "must be finite"))
        data = make_manifest()
        data["runs"]["longshot"]["windows"][0]["observed_interval_span_s"] = 12
        cases.append((data, "insufficient observed interval span"))
        data = make_manifest()
        data["candidates"]["longshot"]["provenance"].pop("signed_manifest_sha256")
        cases.append((data, "signed-manifest SHA-256"))
        data = make_manifest()
        data["candidates"]["longshot"]["source_commit"] = "latest"
        cases.append((data, "not the selected pin"))
        data = make_manifest()
        data["settings"].pop("driver")
        cases.append((data, "settings.driver"))
        for manifest, message in cases:
            with self.subTest(message=message), self.assertRaisesRegex(ManifestError, message):
                validate_manifest(manifest)

    def test_rejects_missing_repeat_soak_and_noncomparable_settings(self):
        data = make_manifest()
        data["runs"]["projectrelink"]["windows"].pop()
        with self.assertRaisesRegex(ManifestError, "exactly two"):
            validate_manifest(data)
        data = make_manifest()
        data["runs"]["longshot"].pop("soak")
        with self.assertRaisesRegex(ManifestError, "soak must be an object"):
            validate_manifest(data)
        data = make_manifest()
        data["runs"]["longshot"]["settings"]["driver"] = "different driver"
        with self.assertRaisesRegex(ManifestError, "settings differ"):
            validate_manifest(data)
        data = make_manifest()
        data["runs"]["longshot"]["soak"]["duration_s"] = 1799
        with self.assertRaisesRegex(ManifestError, ">= 1800"):
            validate_manifest(data)

    def test_rejects_reused_capture_and_soak_records_and_unknown_fields(self):
        data = make_manifest()
        data["runs"]["projectrelink"]["windows"][1]["record_reference"] = "redacted-projectrelink-run-1"
        with self.assertRaisesRegex(ManifestError, "distinct capture"):
            validate_manifest(data)
        data = make_manifest()
        data["runs"]["longshot"]["soak"]["record_reference"] = "redacted-longshot-run-1"
        with self.assertRaisesRegex(ManifestError, "separate record"):
            validate_manifest(data)
        data = make_manifest()
        data["unexpected"] = True
        with self.assertRaisesRegex(ManifestError, "unknown fields"):
            validate_manifest(data)

    def test_rejects_bool_version_and_duplicate_or_nonfinite_json(self):
        data = make_manifest()
        data["schema_version"] = True
        with self.assertRaisesRegex(ManifestError, "integer 1"):
            validate_manifest(data)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "strict.json"
            for raw, message in (
                (b'{"schema_version":1,"schema_version":1}', "duplicate JSON field"),
                (b'{"schema_version":NaN}', "nonfinite JSON constant"),
            ):
                path.write_bytes(raw)
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as raised:
                    main([str(path)])
                self.assertEqual(raised.exception.code, 1, message)

    def test_cli_refusal_emits_no_validity_output(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "bad.json"
            data = make_manifest()
            data["runs"]["longshot"]["windows"].pop()
            path.write_text(json.dumps(data), encoding="utf-8")
            output = io.StringIO()
            with (
                redirect_stdout(output),
                redirect_stderr(io.StringIO()),
                self.assertRaises(SystemExit) as raised,
            ):
                main([str(path)])
            self.assertEqual(raised.exception.code, 1)
            self.assertEqual(output.getvalue(), "")

    def test_cli_enforces_manifest_size_bound(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "oversized.json"
            path.write_bytes(b" " * (MAX_BYTES + 1))
            with (
                redirect_stdout(io.StringIO()),
                redirect_stderr(io.StringIO()),
                self.assertRaises(SystemExit) as raised,
            ):
                main([str(path)])
            self.assertEqual(raised.exception.code, 1)


if __name__ == "__main__":
    unittest.main()
