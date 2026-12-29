"""Unit tests for validate_soak.py."""

import unittest

from validate_soak import validate_soak_record


def _valid_soak(**overrides):
    base = {
        "duration_seconds": 1805.0,
        "steady_avg_fps": 60.1,
        "crashes": 0,
        "hangs": 0,
        "clean_exit": True,
        "warm_caches": True,
        "host_load_max": 0.9,
        "notes": "synthetic 30-minute soak run",
    }
    base.update(overrides)
    return base


class ValidateSoakTests(unittest.TestCase):
    def test_accepts_60fps_target_and_30fps_fallback_floor(self):
        self.assertEqual(
            validate_soak_record(_valid_soak())["soak_acceptance"],
            "pass_60fps_target",
        )
        self.assertEqual(
            validate_soak_record(_valid_soak(steady_avg_fps=30.0))["soak_acceptance"],
            "pass_30fps_fallback_floor",
        )

    def test_rejects_short_unstable_noisy_or_low_fps_runs(self):
        with self.assertRaisesRegex(ValueError, "shorter"):
            validate_soak_record(_valid_soak(duration_seconds=1799.9))
        with self.assertRaisesRegex(ValueError, "crashes"):
            validate_soak_record(_valid_soak(crashes=1))
        with self.assertRaisesRegex(ValueError, "hangs"):
            validate_soak_record(_valid_soak(hangs=1))
        with self.assertRaisesRegex(ValueError, "clean_exit"):
            validate_soak_record(_valid_soak(clean_exit=False))
        with self.assertRaisesRegex(ValueError, "warm_caches"):
            validate_soak_record(_valid_soak(warm_caches=False))
        with self.assertRaisesRegex(ValueError, "host_load_max"):
            validate_soak_record(_valid_soak(host_load_max=1.5))
        with self.assertRaisesRegex(ValueError, "below fallback floor"):
            validate_soak_record(_valid_soak(steady_avg_fps=29.9))

    def test_rejects_unredacted_host_paths_per_m10(self):
        for bad in (
            "/home/dev/logs/soak.csv",
            r"C:\Users\dev\soak.csv",
            "C:/Users/dev/soak.csv",
            r"c:\users/dev\soak.csv",
            r"\\?\C:\Users\dev\soak.csv",
            "//?/C:/Users/dev/soak.csv",
        ):
            with self.assertRaisesRegex(ValueError, "M10"):
                validate_soak_record(_valid_soak(notes=bad))
