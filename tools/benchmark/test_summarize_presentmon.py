import io
import unittest

from summarize_presentmon import read_intervals, summarize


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

    def test_rejects_short_capture_and_wrong_metrics_version(self):
        with self.assertRaisesRegex(ValueError, "at least two presents"):
            read_intervals(io.StringIO(HEADER + "fixture,123,0x1,0\n"))
        with self.assertRaisesRegex(ValueError, "--v1_metrics"):
            read_intervals(io.StringIO("ProcessID,SwapChainAddress,CPUStartTime\n"))
