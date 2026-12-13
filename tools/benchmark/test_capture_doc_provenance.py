"""Guards the provenance wording of the 2026-12-10 SteamOS capture record."""

import unittest
from pathlib import Path

DOC = (
    Path(__file__).resolve().parents[2]
    / "docs"
    / "validation"
    / "steamos-gpu-profiling-2026-12-10.md"
)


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


if __name__ == "__main__":
    unittest.main()
