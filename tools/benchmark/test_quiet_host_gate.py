import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import quiet_host_gate as gate
from parse_gpu_pass_timing import METADATA_KEYS, validate_metadata


class Clock:
    """Deterministic wall and monotonic clocks that advance on every read."""

    def __init__(self):
        self.ticks = 0

    def mono(self):
        self.ticks += 1
        return float(self.ticks)

    def utc(self):
        return f"2026-01-01T00:00:{self.ticks:02d}Z"


def sequence(values):
    items = list(values)

    def read():
        value = items.pop(0) if len(items) > 1 else items[0]
        if isinstance(value, Exception):
            raise value
        return value

    return read


class FakeProc:
    def __init__(self, timeouts=0, code=0, interrupt=False):
        self.timeouts = timeouts
        self.code = code
        self.interrupt = interrupt
        self.terminated = False

    def wait(self, timeout=None):
        if self.terminated:
            return -15
        if self.timeouts:
            self.timeouts -= 1
            raise subprocess.TimeoutExpired("cmd", timeout)
        if self.interrupt:
            self.interrupt = False
            raise KeyboardInterrupt
        return self.code

    def terminate(self):
        self.terminated = True

    def kill(self):
        self.terminated = True


def run(proc, loads, profiles, **kwargs):
    clock = Clock()
    return gate.run_gate(
        ["fixture-command"], read_load=sequence(loads), read_profile=sequence(profiles),
        popen=lambda command: proc, utc_now=clock.utc, mono=clock.mono, interval=0.01, **kwargs)


class ReaderTests(unittest.TestCase):
    def test_reads_first_loadavg_field(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "loadavg"
            path.write_text("0.42 0.50 0.60 1/200 999\n", encoding="utf-8")
            self.assertEqual(gate.read_loadavg_1m(path), 0.42)

    def test_rejects_unparseable_or_non_finite_loadavg(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "loadavg"
            for text in ("", "abc 1 2", "nan 1 2", "-1 1 2"):
                with self.subTest(text=text):
                    path.write_text(text, encoding="utf-8")
                    with self.assertRaises(ValueError):
                        gate.read_loadavg_1m(path)

    def test_missing_file_is_an_error(self):
        with tempfile.TemporaryDirectory() as root:
            with self.assertRaises(OSError):
                gate.read_loadavg_1m(Path(root) / "absent")
            with self.assertRaises(OSError):
                gate.read_platform_profile(Path(root) / "absent")

    def test_reads_profile_trimmed(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "profile"
            path.write_text("performance\n", encoding="utf-8")
            self.assertEqual(gate.read_platform_profile(path), "performance")


class GateTests(unittest.TestCase):
    def test_quiet_run_passes_and_samples_before_during_after(self):
        result = run(FakeProc(timeouts=2), [0.2, 0.4, 0.6, 0.3], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_OK)
        self.assertTrue(result["gate_held"])
        self.assertEqual([s["phase"] for s in result["samples"]],
                         ["before", "during", "during", "after"])
        self.assertEqual(result["max_loadavg_1m"], 0.6)
        self.assertEqual(result["platform_profiles"], ["performance"])
        self.assertFalse(result["interrupted"])
        self.assertEqual(result["command_exit_code"], 0)
        self.assertIn("start_utc", result)
        self.assertIn("stop_utc", result)
        self.assertGreater(result["wall_seconds"], 0)

    def test_load_at_the_gate_breaks_it(self):
        result = run(FakeProc(timeouts=1), [0.2, 1.5, 0.2], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_GATE_BROKEN)
        self.assertFalse(result["gate_held"])
        self.assertTrue(any("1.5" in item for item in result["violations"]))

    def test_load_spike_only_after_the_run_breaks_it(self):
        result = run(FakeProc(), [0.2, 9.0], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_GATE_BROKEN)

    def test_profile_change_during_run_breaks_it(self):
        result = run(FakeProc(timeouts=1), [0.1], ["performance", "balanced", "performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_GATE_BROKEN)
        self.assertEqual(result["platform_profiles"], ["balanced", "performance"])

    def test_unreadable_sensor_fails_closed(self):
        result = run(FakeProc(), [0.1, OSError("no sensor")], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_GATE_BROKEN)
        self.assertTrue(any("unreadable" in item for item in result["violations"]))
        self.assertNotIn("no sensor", json.dumps(result))

    def test_interrupt_still_produces_a_result(self):
        proc = FakeProc(interrupt=True)
        result = run(proc, [0.1], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_INTERRUPTED)
        self.assertTrue(result["interrupted"])
        self.assertFalse(result["gate_held"])
        self.assertTrue(proc.terminated)
        self.assertEqual(result["samples"][-1]["phase"], "after")
        self.assertIn("stop_utc", result)

    def test_command_failure_is_reported_separately(self):
        result = run(FakeProc(code=7), [0.1], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_COMMAND_FAILED)
        self.assertEqual(result["command_exit_code"], 7)
        self.assertTrue(result["gate_held"])

    def test_gate_break_outranks_command_failure(self):
        result = run(FakeProc(code=7), [3.0], ["performance"])
        self.assertEqual(result["exit_code"], gate.EXIT_GATE_BROKEN)

    def test_launch_failure_is_recorded(self):
        clock = Clock()

        def boom(command):
            raise OSError("missing")

        result = gate.run_gate(["x"], read_load=sequence([0.1]), read_profile=sequence(["performance"]),
                               popen=boom, utc_now=clock.utc, mono=clock.mono, interval=0.01)
        self.assertEqual(result["exit_code"], gate.EXIT_COMMAND_FAILED)
        self.assertFalse(result["gate_held"])

    def test_real_process_round_trip(self):
        result = gate.run_gate([sys.executable, "-c", "pass"], read_load=lambda: 0.1,
                               read_profile=lambda: "performance", interval=0.05)
        self.assertEqual(result["exit_code"], gate.EXIT_OK)


class MetadataTests(unittest.TestCase):
    def passing(self):
        return run(FakeProc(timeouts=1), [0.2, 0.9, 0.3], ["performance"])

    def test_fragment_uses_measured_values_only_when_the_gate_held(self):
        fragment = gate.metadata_fragment(self.passing())
        self.assertEqual(fragment, {
            "loadavg_1m": 0.9, "host_load": 0.9,
            "platform_profile": "performance", "profile": "performance"})
        self.assertIsNone(gate.metadata_fragment(run(FakeProc(), [2.0], ["performance"])))

    def test_merge_overrides_caller_attestations_and_satisfies_parse_validator(self):
        attested = {
            "build_revision": "abcdef1", "device_model": "fixture", "driver_version": "1",
            "mesa_version": "2", "loadavg_1m": 0.0, "platform_profile": "balanced",
            "runtime_cache_warm": True, "mesa_cache_warm": True, "same_build": True,
            "same_device": True, "presents": 600, "profiling_setting": "RX_VK_PASS_TIMING=1",
            "host_load": 0.0, "profile": "balanced",
        }
        merged = gate.merge_metadata(attested, gate.metadata_fragment(self.passing()))
        self.assertEqual(merged["loadavg_1m"], 0.9)
        self.assertEqual(merged["platform_profile"], "performance")
        self.assertEqual(merged["host_load"], 0.9)
        parse_fields = {key: merged[key] for key in METADATA_KEYS}
        self.assertEqual(validate_metadata(parse_fields)["loadavg_1m"], 0.9)

    def test_fragment_keys_cover_compare_host_fields(self):
        self.assertTrue({"host_load", "profile"} <= set(gate.metadata_fragment(self.passing())))


class CliTests(unittest.TestCase):
    def test_main_writes_sidecar_and_metadata_and_returns_gate_code(self):
        with tempfile.TemporaryDirectory() as root:
            side = Path(root) / "side.json"
            meta = Path(root) / "meta.json"
            base = Path(root) / "base.json"
            base.write_text(json.dumps({"scene": "fixture", "host_load": 0.0}), encoding="utf-8")
            code = gate.main(
                ["--sidecar", str(side), "--metadata-out", str(meta), "--merge", str(base),
                 "--interval", "0.05", "--", sys.executable, "-c", "pass"],
                read_load=lambda: 0.25, read_profile=lambda: "performance")
            self.assertEqual(code, 0)
            self.assertTrue(json.loads(side.read_text(encoding="utf-8"))["gate_held"])
            merged = json.loads(meta.read_text(encoding="utf-8"))
            self.assertEqual(merged["scene"], "fixture")
            self.assertEqual(merged["host_load"], 0.25)

    def test_main_omits_metadata_when_gate_broke_but_keeps_sidecar(self):
        with tempfile.TemporaryDirectory() as root:
            side = Path(root) / "side.json"
            meta = Path(root) / "meta.json"
            code = gate.main(
                ["--sidecar", str(side), "--metadata-out", str(meta), "--interval", "0.05",
                 "--", sys.executable, "-c", "pass"],
                read_load=lambda: 4.0, read_profile=lambda: "performance")
            self.assertEqual(code, gate.EXIT_GATE_BROKEN)
            self.assertFalse(meta.exists())
            self.assertFalse(json.loads(side.read_text(encoding="utf-8"))["gate_held"])

    def test_main_requires_a_command(self):
        with tempfile.TemporaryDirectory() as root, self.assertRaises(SystemExit):
            gate.main(["--sidecar", str(Path(root) / "s.json")])


if __name__ == "__main__":
    unittest.main()
