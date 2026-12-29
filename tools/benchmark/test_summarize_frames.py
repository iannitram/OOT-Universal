import io
import math
import tempfile
import unittest
from unittest.mock import patch

from summarize_frames import main as summarize_main
from summarize_frames import (
    read_intervals,
    read_renderer_intervals,
    summarize,
    summarize_steady_window,
)

HEADER = "Application,ProcessID,SwapChainAddress,MsBetweenPresents\n"


class PresentMonTests(unittest.TestCase):
    def test_average_uses_elapsed_time_and_retains_slow_intervals(self):
        capture = io.StringIO(
            HEADER + "fixture,123,0x1,0\nfixture,123,0x1,10\nfixture,123,0x1,30\n"
        )
        self.assertEqual(
            summarize(read_intervals(capture)),
            {
                "Frame intervals": 2,
                "Observed span (s)": 0.04,
                "Average FPS": 50.0,
                "P99 frame time (ms)": 30.0,
                "Longest frame time (ms)": 30.0,
            },
        )

    def test_does_not_pool_processes_or_swap_chains(self):
        for process, chain in ((456, "0x1"), (123, "0x2")):
            with self.subTest(process=process, chain=chain):
                capture = io.StringIO(HEADER + f"fixture,123,0x1,0\nfixture,{process},{chain},16\n")
                with self.assertRaisesRegex(ValueError, "multiple processes or swap chains"):
                    read_intervals(capture)

    def test_rejects_missing_invalid_and_nonpositive_intervals(self):
        for interval in ("", "NA", "nan", "inf", "0", "-1"):
            with self.subTest(interval=interval):
                capture = io.StringIO(HEADER + f"fixture,123,0x1,0\nfixture,123,0x1,{interval}\n")
                with self.assertRaisesRegex(ValueError, "invalid frame interval"):
                    read_intervals(capture)

    def test_rejects_invalid_ignored_first_interval(self):
        for interval in ("nan", "inf", "-1"):
            with self.subTest(interval=interval):
                capture = io.StringIO(HEADER + f"fixture,123,0x1,{interval}\nfixture,123,0x1,16\n")
                with self.assertRaisesRegex(ValueError, "invalid frame interval"):
                    read_intervals(capture)

    def test_rejects_short_capture_and_wrong_metrics_version(self):
        with self.assertRaisesRegex(ValueError, "at least two presents"):
            read_intervals(io.StringIO(HEADER + "fixture,123,0x1,0\n"))
        with self.assertRaisesRegex(ValueError, "--v1_metrics"):
            read_intervals(io.StringIO("ProcessID,SwapChainAddress,CPUStartTime\n"))

    def test_accepts_realistic_60000_fractional_presentmon_window(self):
        rows = [HEADER, "fixture,123,0x1,0\n"]
        rows.extend("fixture,123,0x1,16.667\n" for _ in range(3600))
        metrics = summarize(read_intervals(io.StringIO("".join(rows))))
        self.assertGreaterEqual(metrics["Observed span (s)"], 59.5)
        self.assertLess(abs(metrics["Average FPS"] - 60), 0.01)


class RendererLogTests(unittest.TestCase):
    @staticmethod
    def producer_capture(fps):
        dt = 1 / fps
        rows = ["frame,time_s,frametime_ms\n", "0,0.0000,0.000\n"]
        for frame in range(1, math.ceil(151 * fps)):
            timestamp = f"{frame * dt:.4f}"
            interval = f"{1000 * dt:.3f}"
            rows.append(f"{frame},{timestamp},{interval}\n")
        return "".join(rows)

    def test_accepts_realistic_60fps_and_5994hz_fractional_endpoints(self):
        for fps in (60.0, 59.94):
            with self.subTest(fps=fps):
                capture = io.StringIO(self.producer_capture(fps))
                intervals = read_renderer_intervals(capture, 90.005, 150.005)
                metrics = summarize(intervals)
                self.assertGreaterEqual(metrics["Observed span (s)"], 59.5)
                self.assertLess(metrics["Observed span (s)"], 60)

    def test_cli_accepts_producer_rounded_full_window_with_default_tolerance(self):
        output = io.StringIO()
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8") as capture:
            capture.write(self.producer_capture(60))
            capture.flush()
            with patch("sys.stdout", output), patch("sys.stderr", io.StringIO()):
                summarize_main([
                    "--renderer-log", "--start-seconds", "90.005", "--stop-seconds", "150.005",
                    "--expected-duration-seconds", "60", capture.name,
                ])
        self.assertIn("Average FPS:", output.getvalue())

    def test_uses_only_intervals_entirely_in_the_timed_window(self):
        capture = io.StringIO(
            "frame,time_s,frametime_ms\n0,0,0\n1,1,1000\n2,1.01,10\n3,1.03,20\n4,1.1,70\n"
        )
        self.assertEqual(read_renderer_intervals(capture, 1, 1.05), [10, 20])

    def test_rejects_gaps_in_frame_numbers(self):
        capture = io.StringIO("frame,time_s,frametime_ms\n0,0,0\n2,0.02,20\n")
        with self.assertRaisesRegex(ValueError, "invalid renderer record"):
            read_renderer_intervals(capture, 0, 1)

    def test_rejects_unsorted_renderer_timestamps(self):
        capture = io.StringIO("frame,time_s,frametime_ms\n0,0,0\n1,0.02,20\n2,0.01,10\n")
        with self.assertRaisesRegex(ValueError, "invalid renderer record"):
            read_renderer_intervals(capture, 0, 3)

    def test_rejects_missing_stop_bound_coverage(self):
        capture = io.StringIO("frame,time_s,frametime_ms\n0,0,0\n1,1,1000\n2,1.01,10\n")
        with self.assertRaisesRegex(ValueError, "does not cover the requested stop bound"):
            read_renderer_intervals(capture, 0, 2)

    def test_cli_refuses_insufficient_presentmon_span_without_metrics(self):
        output = io.StringIO()
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8") as capture:
            capture.write(HEADER + "fixture,123,0x1,0\nfixture,123,0x1,1000\n")
            capture.flush()
            with (
                patch("sys.stdout", output),
                patch("sys.stderr", io.StringIO()),
                self.assertRaises(SystemExit) as raised,
            ):
                summarize_main(["--expected-duration-seconds", "60", capture.name])
            self.assertEqual(raised.exception.code, 1)
        self.assertEqual(output.getvalue(), "")


class SteadyWindowTests(unittest.TestCase):
    def test_drops_boot_spike_and_computes_steady_window_metrics(self):
        intervals = [3189.831] + [16.639] * 50
        steady = summarize_steady_window(intervals, warmup_frames=1)
        self.assertEqual(steady["warmup_frames"], 1)
        self.assertEqual(steady["steady_frame_count"], 50)
        self.assertAlmostEqual(steady["steady_median_ms"], 16.639, places=3)
        self.assertAlmostEqual(steady["steady_max_ms"], 16.639, places=3)
        self.assertAlmostEqual(steady["steady_avg_fps"], 1000 / 16.639, places=2)

    def test_rejects_negative_or_oversized_warmup_frames(self):
        with self.assertRaisesRegex(ValueError, "non-negative"):
            summarize_steady_window([16.6, 16.6], -1)
        with self.assertRaisesRegex(ValueError, "smaller than frame count"):
            summarize_steady_window([16.6, 16.6], 2)
        with self.assertRaises(TypeError):
            summarize_steady_window([16.6, 16.6], True)

    def test_cli_emits_steady_window_only_when_requested(self):
        rows = [HEADER, "fixture,123,0x1,0\n", "fixture,123,0x1,3189.831\n"]
        rows.extend("fixture,123,0x1,16.667\n" for _ in range(10))
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8") as capture:
            capture.write("".join(rows))
            capture.flush()
            out_default = io.StringIO()
            with patch("sys.stdout", out_default), patch("sys.stderr", io.StringIO()):
                summarize_main([capture.name])
            self.assertNotIn("steady_window.", out_default.getvalue())

            out_warm = io.StringIO()
            with patch("sys.stdout", out_warm), patch("sys.stderr", io.StringIO()):
                summarize_main(["--warmup-frames", "1", capture.name])
            self.assertIn("steady_window.warmup_frames: 1", out_warm.getvalue())
            self.assertIn("steady_window.steady_frame_count: 10", out_warm.getvalue())
