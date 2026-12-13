"""Authored synthetic grammar fixtures; these are not runtime captures."""

import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from tools.benchmark.parse_gpu_pass_timing import (
    _parse_log,
    _write_private_json,
    main,
    parse_log,
    validate_metadata,
)

MARKER = "vk: GPU pass timing on (RX_VK_PASS_TIMING=1): every 600 presents the spans of GPU work are logged\n"
LEVEL2_MARKER = "vk: GPU pass timing on (RX_VK_PASS_TIMING=2): every 600 presents the spans of GPU work are logged\n"


def category(kind="m", label="render"):
    return f"vk:     {kind} {label:<9} 2.000 ms  80.0%     1.0 spans      1.0 items     0.00 MB  2000.0 us a span\n"


def top_row(kind="m", label="synthetic-pass", ms="2.000"):
    return f"vk:   {kind}   {ms} ms     1.0 x  2000.0 us      1.0 items   0.00 MB  {label}\n"


def program_row(key="0123456789abcdef"):
    return f"vk:     2.000 ms     1.0 runs  2000.0 us a run      1.0 draws  2000.0 us a draw  prog {key}\n"


def report(*, label="synthetic-pass", category_label="render", cap=25, rows=None, categories=True, programs=None):
    if rows is None:
        rows = [top_row(label=label)]
    text = """vk: GPU pass timing, 600 presents, per frame (each timestamp waits for the GPU to finish what came before it: spans add up to more than an unprofiled frame; read the shares):
vk:   3.00 ms a frame in all (recordings' command buffers + upload command buffers; the present's blit to the window is not timed; the 'GPU time' line of an unprofiled run counts the first kind only)
vk:   recordings' command buffers: 2.50 ms from the first timestamp to the last in 1.0 a frame (2.00 ms in spans, 0.50 ms between them: glue the spans do not name)
vk:   upload command buffers: 0.50 ms in 1.0 a frame (0.25 ms in spans, 0.25 ms between them: texture uploads and decodes, the page table, glue)
vk:   by kind (cb: m = recordings' command buffers, u = upload ones; items: draws of a pass, copies of a copy batch):
"""
    if categories:
        text += category(label=category_label)
    text += f"vk:   the {cap} spans that took the most (ms a frame, spans a frame, us a span, items a frame, MB a frame):\n"
    text += "".join(rows)
    if programs is not None:
        text += "vk:   the 20 programs whose runs of draws took the most (RX_VK_PASS_TIMING=2: a timestamp at each change of program):\n"
        text += "".join(programs)
    return text


def valid_metadata():
    return {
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


class ParserTests(unittest.TestCase):
    def test_default_summary_redacts_labels_and_local_file_has_lookup_and_diagnostic(self):
        label = "game-derived-secret-label"
        capture = MARKER + "vk: matrix multiplies in software (the cooperative matrices lack 16x8x16 f16)\n" + report(label=label)
        public = parse_log(capture)
        self.assertNotIn(label, json.dumps(public))
        self.assertNotIn("matrix multiplies in software", json.dumps(public))
        self.assertEqual(public["reports"][0]["top_rows"][0]["id"], "pass-1")
        self.assertEqual(public["reports"][0]["categories"][0]["id"], "category-1")
        _, private = _parse_log(capture)
        self.assertEqual(private["reports"][0]["pass_labels"][0]["label"], label)
        self.assertEqual(
            private["startup_software_mma_diagnostics"],
            ["vk: matrix multiplies in software (the cooperative matrices lack 16x8x16 f16)"],
        )

    def test_repeated_report_windows_are_exactly_600_presents(self):
        parsed = parse_log(MARKER + report() + report())
        self.assertEqual(parsed["report_count"], 2)
        self.assertEqual(parsed["total_reported_presents"], 1200)
        with self.assertRaisesRegex(ValueError, "exactly 600"):
            parse_log(MARKER + report().replace("600 presents,", "1200 presents,"))

    def test_rejects_missing_marker_or_report(self):
        with self.assertRaisesRegex(ValueError, "marker"):
            parse_log(report())
        with self.assertRaisesRegex(ValueError, "no complete"):
            parse_log(MARKER)

    def test_rejects_malformed_later_header_after_a_valid_report(self):
        with self.assertRaisesRegex(ValueError, "malformed later"):
            parse_log(MARKER + report() + "vk: GPU pass timing, 600 present, per frame (future format)\n")

    def test_requires_categories_for_ranked_rows_and_caps_top_rows(self):
        with self.assertRaisesRegex(ValueError, "no category rows"):
            parse_log(MARKER + report(categories=False))
        too_many = [top_row(), top_row(label="second-pass")]
        with self.assertRaisesRegex(ValueError, "exceed the printed cap"):
            parse_log(MARKER + report(cap=1, rows=too_many))
        # A report may list fewer rows than its positive cap.
        self.assertEqual(parse_log(MARKER + report(cap=25))["reports"][0]["top_rows"][0]["id"], "pass-1")

    def test_empty_report_requires_zero_totals_and_is_accepted_when_genuinely_zero(self):
        empty = report(rows=[], categories=False)
        empty = empty.replace("3.00 ms a frame in all", "0.00 ms a frame in all")
        empty = empty.replace(
            "2.50 ms from the first timestamp to the last in 1.0 a frame (2.00 ms in spans, 0.50 ms between them:",
            "0.00 ms from the first timestamp to the last in 0.0 a frame (0.00 ms in spans, 0.00 ms between them:",
        )
        empty = empty.replace(
            "0.50 ms in 1.0 a frame (0.25 ms in spans, 0.25 ms between them:",
            "0.00 ms in 0.0 a frame (0.00 ms in spans, 0.00 ms between them:",
        )
        parsed = parse_log(MARKER + empty)
        self.assertEqual(parsed["reports"][0]["all_work_ms_per_frame"], 0)
        self.assertEqual(parsed["reports"][0]["categories"], [])
        self.assertEqual(parsed["reports"][0]["top_rows"], [])

        positive_without_rows = report(rows=[], categories=False)
        with self.assertRaisesRegex(ValueError, "positive work but no category or ranked rows"):
            parse_log(MARKER + positive_without_rows)

    def test_accepts_long_category_names_from_printf_minimum_width(self):
        parsed = parse_log(MARKER + report(category_label="long-category-name"))
        self.assertEqual(parsed["reports"][0]["categories"][0]["id"], "category-1")
        _, local = _parse_log(MARKER + report(category_label="long-category-name"))
        self.assertEqual(local["reports"][0]["category_labels"][0]["label"], "long-category-name")

    def test_level_two_rows_stop_at_unrelated_vk_message(self):
        capture = LEVEL2_MARKER + report(programs=[program_row()]) + "vk: unrelated Vulkan startup message\n"
        parsed = parse_log(capture)
        self.assertEqual(len(parsed["reports"][0]["program_rows"]), 1)
        self.assertNotIn("0123456789abcdef", json.dumps(parsed))
        _, local = _parse_log(capture)
        self.assertEqual(local["reports"][0]["program_keys"][0]["key"], "0123456789abcdef")

    def test_rejects_bad_or_empty_program_sections_and_too_many_rows(self):
        with self.assertRaisesRegex(ValueError, "no rows"):
            parse_log(LEVEL2_MARKER + report(programs=[]))
        with self.assertRaisesRegex(ValueError, "malformed GPU timing program"):
            parse_log(LEVEL2_MARKER + report(programs=["vk:      2.000 bad program row\n"]))
        with self.assertRaisesRegex(ValueError, "exceed the printed cap"):
            parse_log(LEVEL2_MARKER + report(programs=[program_row(f"{index:016x}") for index in range(21)]))

    def test_rejects_truncated_sections_unknown_rows_and_inconsistent_summary(self):
        valid = report()
        cases = (
            (valid.replace("vk:   upload command buffers:", "vk:   unknown future summary:"), "upload-buffer"),
            (valid.replace("vk:   m   2.000", "vk:   m nonsense"), "malformed GPU timing top-span"),
            (valid.replace("3.00 ms a frame in all", "4.00 ms a frame in all"), "inconsistent all-work"),
            (valid.replace("vk:   by kind", "vk:   unknown by-kind heading"), "by-kind"),
        )
        for capture, error in cases:
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                parse_log(MARKER + capture)

    def test_rejects_nonfinite_negative_and_dropped_measurements(self):
        for capture in (
            report().replace("3.00 ms a frame in all", "nan ms a frame in all"),
            report().replace("3.00 ms a frame in all", "-3.00 ms a frame in all"),
            report().replace("vk:   by kind", "vk:   1 spans not timed (a command buffer's timestamps ran out)\nvk:   by kind"),
        ):
            with self.subTest(capture=capture[-80:]), self.assertRaises(ValueError):
                parse_log(MARKER + capture)

    def test_rejects_bounds(self):
        with self.assertRaisesRegex(ValueError, "line exceeding"):
            parse_log("x" * 4097)

    def test_private_writer_sets_mode_0600(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "local-only.json"
            _write_private_json(path, {"labels": ["private"]})
            self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
            self.assertIn("private", path.read_text(encoding="utf-8"))

    def test_private_writer_rejects_existing_files_and_preserves_hardlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "existing-evidence.json"
            alias = Path(directory) / "existing-hardlink.json"
            source.write_text("original evidence\n", encoding="utf-8")
            source.chmod(0o640)
            os.link(source, alias)
            before = (source.read_bytes(), os.stat(source).st_mode & 0o777)
            with self.assertRaises(FileExistsError):
                _write_private_json(alias, {"labels": ["private"]})
            self.assertEqual((source.read_bytes(), os.stat(source).st_mode & 0o777), before)
            self.assertEqual(alias.read_bytes(), before[0])

    def test_cli_output_conflicts_leave_source_and_metadata_unchanged(self):
        capture_text = MARKER + report()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            capture = root / "capture.log"
            metadata = root / "capture.json"
            capture.write_text(capture_text, encoding="utf-8")
            metadata.write_text(json.dumps(valid_metadata()), encoding="utf-8")
            for output in (capture, metadata):
                before = (output.read_bytes(), os.stat(output).st_mode & 0o777)
                with (
                    redirect_stdout(io.StringIO()),
                    redirect_stderr(io.StringIO()),
                    self.assertRaises(SystemExit),
                ):
                    main([str(capture), "--metadata", str(metadata), "--local-only-output", str(output)])
                self.assertEqual((output.read_bytes(), os.stat(output).st_mode & 0o777), before)

    def test_private_writer_removes_its_partial_file_after_write_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "incomplete.json"
            with (
                patch("tools.benchmark.parse_gpu_pass_timing.json.dump", side_effect=OSError("synthetic write failure")),
                self.assertRaisesRegex(OSError, "synthetic write failure"),
            ):
                _write_private_json(path, {"labels": ["private"]})
            self.assertFalse(path.exists())

    def test_metadata_requires_provenance_and_quiet_host_gate(self):
        metadata = valid_metadata()
        self.assertEqual(validate_metadata(metadata)["loadavg_1m"], 1.49)
        for key, value in (("loadavg_1m", 1.5), ("same_device", False), ("device_model", "/private/device")):
            invalid = dict(metadata, **{key: value})
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate_metadata(invalid)


def host_prefixed(text, thread="render-1"):
    return "".join(
        f"[hos {thread}] {line}\n" if line else "\n" for line in text.splitlines()
    )


class HostPrefixTests(unittest.TestCase):
    def test_opt_in_strip_matches_bare_log_output_exactly(self):
        bare = MARKER + report()
        self.assertEqual(
            parse_log(host_prefixed(bare), host_log_prefix=True),
            parse_log(bare),
        )

    def test_prefixed_log_is_rejected_without_the_opt_in(self):
        with self.assertRaisesRegex(ValueError, "marker"):
            parse_log(host_prefixed(MARKER + report()))

    def test_empty_lines_are_allowed_between_prefixed_lines(self):
        prefixed = host_prefixed(MARKER + report()).replace("\n[hos", "\n\n[hos", 1)
        self.assertEqual(parse_log(prefixed, host_log_prefix=True), parse_log(MARKER + report()))

    def test_mixed_prefixed_and_bare_lines_fail_closed(self):
        lines = host_prefixed(MARKER + report()).splitlines(keepends=True)
        lines[3] = lines[3].split("] ", 1)[1]
        with self.assertRaisesRegex(ValueError, "mixed or bare"):
            parse_log("".join(lines), host_log_prefix=True)

    def test_bare_log_with_the_opt_in_fails_closed(self):
        with self.assertRaisesRegex(ValueError, "no host-prefixed"):
            parse_log(MARKER + report(), host_log_prefix=True)

    def test_prefix_must_be_anchored_at_line_start(self):
        text = "".join(
            "junk[hos render-1] " + line + "\n" for line in (MARKER + report()).splitlines()
        )
        with self.assertRaisesRegex(ValueError, "host-prefixed|mixed or bare"):
            parse_log(text, host_log_prefix=True)

    def test_thread_token_is_bounded_and_simple(self):
        for thread in ("two words", "x" * 65, "bad/thread"):
            with self.subTest(thread=thread), self.assertRaisesRegex(ValueError, "host-prefixed|mixed or bare"):
                parse_log(host_prefixed(MARKER + report(), thread=thread), host_log_prefix=True)
        self.assertEqual(
            parse_log(host_prefixed(MARKER + report(), thread="x" * 64), host_log_prefix=True),
            parse_log(MARKER + report()),
        )

    def test_opt_in_with_no_prefixed_lines_fails_closed(self):
        with self.assertRaisesRegex(ValueError, "no host-prefixed"):
            parse_log("", host_log_prefix=True)

    def test_cli_flag_strips_prefix_and_default_rejects_it(self):
        with tempfile.TemporaryDirectory() as directory:
            capture = Path(directory) / "prefixed.log"
            capture.write_text(host_prefixed(MARKER + report()), encoding="utf-8")
            with redirect_stdout(io.StringIO()) as out:
                main([str(capture), "--host-log-prefix"])
            self.assertEqual(json.loads(out.getvalue()), parse_log(MARKER + report()))
            with (
                redirect_stdout(io.StringIO()),
                redirect_stderr(io.StringIO()),
                self.assertRaises(SystemExit),
            ):
                main([str(capture)])


if __name__ == "__main__":
    unittest.main()
