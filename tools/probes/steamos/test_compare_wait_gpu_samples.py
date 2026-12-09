import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import compare_wait_gpu_samples as comparator
from compare_wait_gpu_samples import compare


class PairedSampleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.shared = {
            "scene": "stationary-link-house",
            "camera": "same-fixed-camera",
            "profile": "performance",
            "resolution": "1280x720-window/2048x1152-output",
            "render_scale": "100%",
            "fps_cap": "60",
            "upscaler": "off",
            "frame_generation": "off",
            "warm_cache": True,
            "capture_backend": "wayland-native",
        }
        self.paths = []
        for name, policy, digest, load in (("default", "default", "a" * 64, 1.0),
                                           ("wait", "wait_gpu_0", "b" * 64, 1.2)):
            meta = self.root / f"{name}.json"
            meta.write_text(json.dumps(self.shared | {
                "policy": policy, "capture_sha256": digest, "host_load": load,
            }), encoding="utf-8")
            samples = self.root / f"{name}.csv"
            samples.write_text(
                "frame,time_s,full_yavg,region_yavg\n" +
                "".join(f"{frame},{frame / 60:.4f},{37 + (frame % 2) * 0.2},{53 + (frame % 2) * 0.4}\n"
                        for frame in range(60)), encoding="utf-8")
            self.paths.append((meta, samples))

    def tearDown(self):
        self.temp.cleanup()

    def test_accepts_paired_sixty_frame_samples_and_counts_luma_jumps(self):
        result = compare(*self.paths[0], *self.paths[1])
        self.assertEqual(result["frames"], 60)
        self.assertEqual(result["default_region_jumps_gt_3"], 0)

    def test_counts_real_luma_jumps_and_respects_strict_thresholds(self):
        for path, full_values, region_values in (
            (self.paths[0][1], [10.0, 11.5, 13.01, 11.5], [50.0, 53.0, 56.01, 53.0]),
            (self.paths[1][1], [30.0, 31.51, 30.0, 31.51], [80.0, 83.01, 80.0, 83.01]),
        ):
            rows = []
            for frame in range(60):
                source = min(frame, 3)
                full, region = full_values[source], region_values[source]
                rows.append(f"{frame},{frame / 60:.4f},{full},{region}\n")
            path.write_text("frame,time_s,full_yavg,region_yavg\n" + "".join(rows), encoding="utf-8")
        result = compare(*self.paths[0], *self.paths[1])
        self.assertEqual(result["default_full_jumps_gt_1_5"], 2)
        self.assertEqual(result["default_region_jumps_gt_3"], 2)
        self.assertEqual(result["wait_gpu_0_full_jumps_gt_1_5"], 3)
        self.assertEqual(result["wait_gpu_0_region_jumps_gt_3"], 3)

    def test_rejects_host_load_gate(self):
        meta, _ = self.paths[1]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["host_load"] = 1.5
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "below 1.5"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_boolean_or_string_host_load(self):
        for invalid in (True, "0.8"):
            with self.subTest(host_load=invalid):
                meta, _ = self.paths[0]
                data = json.loads(meta.read_text(encoding="utf-8"))
                data["host_load"] = invalid
                meta.write_text(json.dumps(data), encoding="utf-8")
                with self.assertRaisesRegex(TypeError, "host_load must be a JSON number"):
                    compare(*self.paths[0], *self.paths[1])

    def test_rejects_mismatched_camera(self):
        meta, _ = self.paths[1]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["camera"] = "different"
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "camera"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_capture_backend_that_is_not_wayland_native(self):
        meta, _ = self.paths[0]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["capture_backend"] = "x11grab"
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "wayland-native"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_short_capture(self):
        _, samples = self.paths[1]
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" +
                           "".join(f"{frame},{frame / 60:.4f},37,53\n" for frame in range(24)), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "at least 60 frames"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_sixty_frames_over_nearly_one_minute(self):
        _, samples = self.paths[0]
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" +
                           "".join(f"{frame},{frame},37,53\n" for frame in range(60)), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid or non-contiguous"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_different_capture_lengths(self):
        _, samples = self.paths[1]
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" +
                           "".join(f"{frame},{frame / 60:.4f},37,53\n" for frame in range(61)), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "same number of frames"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_paired_sequences_with_different_cadence(self):
        _, samples = self.paths[1]
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" +
                           "".join(f"{frame},{frame / 60 * 1.4:.4f},37,53\n" for frame in range(60)),
                           encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "sampling spans"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_paired_sequences_with_different_frame_timing(self):
        _, samples = self.paths[1]
        def warped_time(frame):
            if frame <= 30:
                return frame / 30 * 0.95
            return 0.95 + (frame - 30) * ((59 / 60 - 0.95) / 29)

        samples.write_text("frame,time_s,full_yavg,region_yavg\n" +
                           "".join(f"{frame},{warped_time(frame):.4f},37,53\n"
                                   for frame in range(60)), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "timestamps differ"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_non_performance_profile(self):
        meta, _ = self.paths[0]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["profile"] = "balanced"
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "profile must be performance"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_non_hex_capture_hash(self):
        meta, _ = self.paths[0]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["capture_sha256"] = "z" * 64
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "SHA-256 hex digest"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_unknown_metadata_fields(self):
        meta, _ = self.paths[0]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["runtime_confirmed"] = True
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "unexpected metadata fields"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_duplicate_json_fields(self):
        meta, _ = self.paths[0]
        raw = meta.read_text(encoding="utf-8")
        meta.write_text(raw[:-1] + ', "scene": "duplicate"}', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "duplicate JSON field"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_non_finite_json_numbers(self):
        meta, _ = self.paths[0]
        raw = meta.read_text(encoding="utf-8").replace('"host_load": 1.0', '"host_load": NaN')
        meta.write_text(raw, encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid JSON number"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_missing_csv_cells(self):
        _, samples = self.paths[0]
        rows = [f"{frame},{frame / 60:.4f},37,53\n" for frame in range(60)]
        rows[10] = "10,0.1667,37\n"
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" + "".join(rows), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid sample"):
            compare(*self.paths[0], *self.paths[1])

    def test_bounds_actual_bytes_read_for_metadata_and_csv(self):
        meta, samples = self.paths[0]
        with (patch.object(comparator, "MAX_METADATA_BYTES", 16),
              self.assertRaisesRegex(ValueError, "input exceeds 16-byte limit")):
            compare(meta, samples, *self.paths[1])
        with (patch.object(comparator, "MAX_SAMPLE_BYTES", 16),
              self.assertRaisesRegex(ValueError, "input exceeds 16-byte limit")):
            compare(*self.paths[0], *self.paths[1])

    def test_cli_refuses_invalid_pair_without_printing_summary(self):
        meta, _ = self.paths[0]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["host_load"] = True
        meta.write_text(json.dumps(data), encoding="utf-8")
        stdout, stderr = io.StringIO(), io.StringIO()
        with (patch.object(sys, "argv", ["compare", str(meta), str(self.paths[0][1]),
                                          str(self.paths[1][0]), str(self.paths[1][1])]),
              redirect_stdout(stdout), redirect_stderr(stderr),
              self.assertRaises(SystemExit) as error):
            comparator.main()
        self.assertEqual(error.exception.code, 1)
        self.assertEqual(stdout.getvalue(), "")
        self.assertIn("Comparison rejected", stderr.getvalue())

    def test_rejects_extra_csv_columns(self):
        _, samples = self.paths[0]
        samples.write_text("frame,time_s,full_yavg,region_yavg,other\n" +
                           "".join(f"{frame},{frame / 60:.4f},37,53,0\n" for frame in range(60)), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "expected frame,time_s"):
            compare(*self.paths[0], *self.paths[1])

    def test_rejects_nonmonotonic_timestamps(self):
        _, samples = self.paths[0]
        rows = [f"{frame},{frame / 60:.4f},37,53\n" for frame in range(60)]
        rows[20] = "20,0.1,37,53\n"
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" + "".join(rows), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "invalid or non-contiguous"):
            compare(*self.paths[0], *self.paths[1])


if __name__ == "__main__":
    unittest.main()
