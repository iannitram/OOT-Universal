"""Synthetic grammar checks; these fixtures are not runtime captures."""

import json
import unittest

from tools.benchmark.parse_gpu_pass_timing import parse_log, validate_metadata


def report(presents=600, label="synthetic-pass"):
    return f"""vk: GPU pass timing, {presents} presents, per frame (each timestamp waits for the GPU to finish what came before it: spans add up to more than an unprofiled frame; read the shares):
vk:   3.00 ms a frame in all (recordings' command buffers + upload command buffers; the present's blit to the window is not timed; the 'GPU time' line of an unprofiled run counts the first kind only)
vk:   recordings' command buffers: 2.50 ms from the first timestamp to the last in 1.0 a frame (2.00 ms in spans, 0.50 ms between them: glue the spans do not name)
vk:   upload command buffers: 0.50 ms in 1.0 a frame (0.25 ms in spans, 0.25 ms between them: texture uploads and decodes, the page table, glue)
vk:   by kind (cb: m = recordings' command buffers, u = upload ones; items: draws of a pass, copies of a copy batch):
vk:     m render      2.000 ms  80.0%     1.0 spans      1.0 items     0.00 MB  2000.0 us a span
vk:     u upload     0.250 ms  50.0%     1.0 spans      1.0 items     0.00 MB   250.0 us a span
vk:   the 25 spans that took the most (ms a frame, spans a frame, us a span, items a frame, MB a frame):
vk:   m   2.000 ms     1.0 x  2000.0 us      1.0 items   0.00 MB  {label}
"""


class ParserTests(unittest.TestCase):
    def test_parses_full_report_without_emitting_labels(self):
        result = parse_log(
            "vk: GPU pass timing on (RX_VK_PASS_TIMING=1): every 600 presents the spans of GPU work are logged\n"
            + report(label="game-derived-secret-label")
        )
        encoded = json.dumps(result)
        self.assertNotIn("game-derived-secret-label", encoded)
        self.assertEqual(result["report_count"], 1)
        self.assertEqual(result["reports"][0]["all_work_ms_per_frame"], 3.0)
        self.assertEqual(result["reports"][0]["top_rows"][0]["rank"], 1)
        self.assertTrue(result["timing_excludes_present_blit"])
        self.assertTrue(result["timestamps_serialize_profiled_replay"])

    def test_accepts_multiple_complete_reports(self):
        text = "vk: GPU pass timing on (RX_VK_PASS_TIMING=2): every 600 presents the spans of GPU work are logged\n"
        result = parse_log(text + report() + report(1200))
        self.assertEqual(result["report_count"], 2)
        self.assertEqual(result["total_reported_presents"], 1800)

    def test_rejects_missing_marker_report_and_short_report(self):
        for text, error in (
            (report(), "marker"),
            ("vk: GPU pass timing on (RX_VK_PASS_TIMING=1): every 600 presents the spans of GPU work are logged\n", "no complete"),
            ("vk: GPU pass timing on (RX_VK_PASS_TIMING=1): every 600 presents the spans of GPU work are logged\n" + report(599), "fewer than 600"),
        ):
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                parse_log(text)

    def test_rejects_truncated_sections_unknown_rows_and_inconsistent_summary(self):
        marker = "vk: GPU pass timing on (RX_VK_PASS_TIMING=1): every 600 presents the spans of GPU work are logged\n"
        valid = report()
        cases = (
            (valid.replace("vk:   upload command buffers:", "vk:   unknown future summary:"), "upload-buffer"),
            (valid.replace("vk:   m   2.000", "vk:   m nonsense"), "unknown GPU timing top-span"),
            (valid.replace("3.00 ms a frame in all", "4.00 ms a frame in all"), "inconsistent all-work"),
            (valid.replace("the 25 spans that took the most", "the 26 spans that took the most").split("vk:   m   2.000")[0], "no complete top-span rows"),
        )
        for capture, error in cases:
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                parse_log(marker + capture)

    def test_rejects_nonfinite_negative_and_dropped_measurements(self):
        marker = "vk: GPU pass timing on (RX_VK_PASS_TIMING=1): every 600 presents the spans of GPU work are logged\n"
        for capture in (
            report().replace("3.00 ms a frame in all", "nan ms a frame in all"),
            report().replace("3.00 ms a frame in all", "-3.00 ms a frame in all"),
            report().replace("vk:   by kind", "vk:   1 spans not timed (a command buffer's timestamps ran out)\nvk:   by kind"),
        ):
            with self.subTest(capture=capture[-80:]), self.assertRaises(ValueError):
                parse_log(marker + capture)

    def test_rejects_bounds(self):
        with self.assertRaisesRegex(ValueError, "line exceeding"):
            parse_log("x" * 4097)

    def test_metadata_requires_provenance_and_quiet_host_gate(self):
        metadata = {
            "build_revision": "16cba0845075868d211c63674156fa37401d852e",
            "device_model": "synthetic-device",
            "driver_version": "synthetic-driver",
            "mesa_version": "synthetic-mesa",
            "loadavg_1m": 1.49,
            "platform_profile": "performance",
            "runtime_cache_warm": True,
            "mesa_cache_warm": True,
            "same_build": True,
            "same_device": True,
            "presents": 600,
            "profiling_setting": "RX_VK_PASS_TIMING=1",
        }
        self.assertEqual(validate_metadata(metadata)["loadavg_1m"], 1.49)
        for key, value in (("loadavg_1m", 1.5), ("same_device", False), ("device_model", "/private/device")):
            invalid = dict(metadata, **{key: value})
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate_metadata(invalid)


if __name__ == "__main__":
    unittest.main()
