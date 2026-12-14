"""Guards the provenance wording of the 2026-12-10 SteamOS capture record."""

import json
import unittest
from pathlib import Path

DOC = (
    Path(__file__).resolve().parents[2]
    / "docs"
    / "validation"
    / "steamos-gpu-profiling-2026-12-10.md"
)
RESULTS = DOC.with_name("steamos-gpu-profiling-2026-12-10-results.json")


def table_row(text, field):
    prefix = f"| {field} |"
    for line in text.splitlines():
        if line.startswith(prefix):
            return line
    raise AssertionError(f"no table row for {field!r}")


class CaptureDocProvenanceTest(unittest.TestCase):
    def test_device_model_is_not_inferred_for_this_capture(self):
        text = DOC.read_text(encoding="utf-8")
        row = table_row(text, "Device model")
        self.assertIn("Not recorded", row)
        self.assertNotIn("Z13", row)

    def test_upload_row_note_matches_results_json(self):
        text = " ".join(DOC.read_text(encoding="utf-8").split())
        reports = json.loads(RESULTS.read_text(encoding="utf-8"))["reports"]
        rows = [
            c for r in reports for c in r["categories"] if c["kind"] == "u"
        ]
        largest = max(c["ms_per_frame"] for c in rows)
        self.assertGreater(largest, 0)
        self.assertIn(f"{largest}", text)
        self.assertNotIn("rows show `ms_per_frame` of 0.0", text)


if __name__ == "__main__":
    unittest.main()
