"""Unit tests for evaluate_mma_bottleneck.py."""

import unittest

from evaluate_mma_bottleneck import evaluate_bottleneck, redact_host_paths


def _quiet_host(**overrides):
    base = {
        "load_1m": 0.42,
        "platform_profile": "performance",
        "warm_caches": True,
    }
    base.update(overrides)
    return base


class EvaluateMmaBottleneckTests(unittest.TestCase):
    def test_stop_rule_under_60fps_budget(self):
        report = {
            "present_count": 600,
            "total_gpu_ms": 6000.0,
            "passes": [
                {"label": "taau_upscale", "gpu_ms": 1200.0},
                {"label": "9dc98871eb7fc101", "gpu_ms": 600.0},
            ],
            "notes": "captured from /home/alice/captures/gprof.txt",
        }
        result = evaluate_bottleneck(report, _quiet_host())
        self.assertEqual(result["avg_gpu_ms_per_frame"], 10.0)
        self.assertEqual(result["recommendation"], "stop_no_mma_patch_needed")
        self.assertAlmostEqual(result["attributed_share"]["taau_upscale"], 0.2)
        self.assertAlmostEqual(result["attributed_share"]["9dc98871eb7fc101"], 0.1)
        self.assertNotIn("/home/alice", result["notes"])
        self.assertIn("<redacted-path>", result["notes"])

    def test_over_budget_with_software_mma_triggers_investigation(self):
        report = {
            "present_count": 600,
            "total_gpu_ms": 12000.0,
            "passes": [{"label": "fd029a317a9a4b94_software_mma", "gpu_ms": 4800.0}],
        }
        result = evaluate_bottleneck(report, _quiet_host())
        self.assertEqual(result["avg_gpu_ms_per_frame"], 20.0)
        self.assertTrue(result["software_mma_active"])
        self.assertEqual(
            result["recommendation"],
            "investigate_rdna_wmma_lane_conversion",
        )

    def test_over_budget_without_software_mma_flags_non_mma(self):
        report = {"present_count": 600, "total_gpu_ms": 10800.0, "passes": []}
        result = evaluate_bottleneck(report, _quiet_host())
        self.assertEqual(result["recommendation"], "investigate_non_mma_gpu_bottleneck")

    def test_fails_closed_on_noisy_host_wrong_presents_and_bad_numbers(self):
        valid = {"present_count": 600, "total_gpu_ms": 6000.0}
        with self.assertRaisesRegex(ValueError, "load_1m"):
            evaluate_bottleneck(valid, _quiet_host(load_1m=1.5))
        with self.assertRaisesRegex(ValueError, "platform_profile"):
            evaluate_bottleneck(valid, _quiet_host(platform_profile="balanced"))
        with self.assertRaisesRegex(ValueError, "warm_caches"):
            evaluate_bottleneck(valid, _quiet_host(warm_caches=False))
        with self.assertRaisesRegex(ValueError, "present_count"):
            evaluate_bottleneck({"present_count": 599, "total_gpu_ms": 6000.0}, _quiet_host())
        with self.assertRaisesRegex(ValueError, "finite"):
            evaluate_bottleneck({"present_count": 600, "total_gpu_ms": float("nan")}, _quiet_host())
        with self.assertRaisesRegex(ValueError, "non-negative"):
            evaluate_bottleneck({"present_count": 600, "total_gpu_ms": -1.0}, _quiet_host())

    def test_redact_host_paths_covers_unix_and_windows(self):
        sample = (
            r"a /home/user/x b /Users/dev/y c C:\Users\name\z "
            r"d C:/Users/fwd/p e c:\users/mix\q f \\?\C:\Users\verb\r"
        )
        redacted = redact_host_paths(sample)
        for leak in ("user/x", "dev/y", "name\\z", "fwd/p", "mix\\q", "verb\\r"):
            self.assertNotIn(leak, redacted)
