import json
import tempfile
import unittest
from pathlib import Path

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

    def test_rejects_host_load_gate(self):
        meta, _ = self.paths[1]
        data = json.loads(meta.read_text(encoding="utf-8"))
        data["host_load"] = 1.5
        meta.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "below 1.5"):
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

    def test_rejects_different_capture_lengths(self):
        _, samples = self.paths[1]
        samples.write_text("frame,time_s,full_yavg,region_yavg\n" +
                           "".join(f"{frame},{frame / 60:.4f},37,53\n" for frame in range(61)), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "same number of frames"):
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
