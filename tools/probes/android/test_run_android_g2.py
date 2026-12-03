import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_g2 as harness


class FakeAdb:
    def __init__(self, *, state="device", abilist="arm64-v8a", machine="aarch64",
                 relink_exit=0, longshot_exit=0, relink_stdout="", longshot_stdout="",
                 relink_stderr="", longshot_stderr="", fail_mkdir=False,
                 fail_cleanup=False, after_mkdir=None):
        self.state = state
        self.abilist = abilist
        self.machine = machine
        self.exits = {"relink": relink_exit, "longshot": longshot_exit}
        self.stdout = {"relink": relink_stdout, "longshot": longshot_stdout}
        self.stderr = {"relink": relink_stderr, "longshot": longshot_stderr}
        self.fail_mkdir = fail_mkdir
        self.fail_cleanup = fail_cleanup
        self.after_mkdir = after_mkdir
        self.commands = []

    def __call__(self, command, **kwargs):
        self.commands.append(command)
        args = command[3:]
        if args == ["get-state"]:
            return subprocess.CompletedProcess(command, 0, self.state + "\n", "")
        if args == ["shell", "getprop", "ro.product.cpu.abilist"]:
            return subprocess.CompletedProcess(command, 0, self.abilist + "\n", "")
        if args == ["shell", "uname", "-m"]:
            return subprocess.CompletedProcess(command, 0, self.machine + "\n", "")
        if args[:3] == ["shell", "mkdir", "-m"]:
            if self.fail_mkdir:
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if self.after_mkdir:
                self.after_mkdir()
            return subprocess.CompletedProcess(command, 0, "", "")
        if args[:1] == ["push"]:
            return subprocess.CompletedProcess(command, 0, "1 file pushed\n", "")
        if args[:2] == ["shell", "chmod"]:
            return subprocess.CompletedProcess(command, 0, "", "")
        if len(args) == 2 and args[0] == "shell" and args[1].startswith("/data/local/tmp/oot-g2-"):
            candidate = Path(args[1]).name
            return subprocess.CompletedProcess(
                command, self.exits[candidate], self.stdout[candidate], self.stderr[candidate]
            )
        if args[:2] == ["shell", "rm"]:
            return subprocess.CompletedProcess(command, 1 if self.fail_cleanup else 0,
                                               "", "rm failed" if self.fail_cleanup else "")
        if args[:4] == ["shell", "test", "!", "-e"]:
            return subprocess.CompletedProcess(command, 1 if self.fail_cleanup else 0,
                                               "", "staging still exists" if self.fail_cleanup else "")
        raise AssertionError(f"unexpected command: {command}")


class AndroidG2RunnerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.paths = []
        for name in ("relink", "longshot"):
            path = Path(temp.name) / name
            path.write_bytes(b"authored fixture")
            self.paths.append(path)

    def run_with(self, device, **kwargs):
        return harness.run_fixtures(
            *self.paths, "device-1", runner=device,
            token_factory=lambda: "a1b2c3d4e5f60718293a4b5c6d7e8f90", **kwargs
        )

    def cleanup_commands(self, device):
        return [command for command in device.commands if command[3:5] == ["shell", "rm"]]

    def test_success_runs_only_both_fixtures_and_cleans_verified_staging(self):
        device = FakeAdb()
        self.run_with(device)
        self.assertTrue(all(command[:3] == ["adb", "-s", "device-1"]
                            for command in device.commands))
        executed = [command[4] for command in device.commands
                    if command[3] == "shell" and len(command) == 5
                    and command[4].startswith("/data/local/tmp/oot-g2-")]
        self.assertEqual([Path(path).name for path in executed], ["relink", "longshot"])
        self.assertEqual(len([command for command in device.commands if command[3:4] == ["push"]]), 2)
        self.assertEqual(len(self.cleanup_commands(device)), 1)
        self.assertEqual(device.commands[-1][3:5], ["shell", "test"])

    def test_rejects_missing_invalid_explicit_target_or_unsupported_abi_before_staging(self):
        cases = (("", "device", "arm64-v8a", "aarch64"),
                 ("bad;serial", "device", "arm64-v8a", "aarch64"),
                 ("device-1", "offline", "arm64-v8a", "aarch64"),
                 ("device-1", "device", "armeabi-v7a", "aarch64"),
                 ("device-1", "device", "arm64-v8a", "armv7l"))
        for serial, state, abilist, machine in cases:
            with self.subTest(serial=serial, state=state, abilist=abilist, machine=machine):
                device = FakeAdb(state=state, abilist=abilist, machine=machine)
                with self.assertRaises(harness.ProbeError):
                    harness.run_fixtures(*self.paths, serial, runner=device)
                self.assertFalse(any(command[3:5] == ["shell", "mkdir"]
                                     for command in device.commands))

    def test_rejects_invalid_token_without_creating_directory(self):
        for token in ("../escape", "short", "x" * 31, "x" * 33):
            with self.subTest(token=token):
                device = FakeAdb()
                with self.assertRaisesRegex(harness.ProbeError, "staging token"):
                    harness.run_fixtures(*self.paths, "device-1", runner=device,
                                         token_factory=lambda token=token: token)
                self.assertFalse(any(command[3:5] == ["shell", "mkdir"]
                                     for command in device.commands))

    def test_fixture_nonzero_exit_and_any_output_are_rejected_and_cleaned(self):
        cases = (FakeAdb(relink_exit=7), FakeAdb(longshot_exit=9),
                 FakeAdb(relink_stdout="unexpected"), FakeAdb(longshot_stderr="unexpected"))
        for device in cases:
            with self.subTest(device=device):
                with self.assertRaises(harness.ProbeError):
                    self.run_with(device)
                self.assertEqual(len(self.cleanup_commands(device)), 1)

    def test_mkdir_timeout_does_not_cleanup_unowned_staging(self):
        device = FakeAdb(fail_mkdir=True)
        with self.assertRaisesRegex(harness.ProbeError, "could not confirm ownership"):
            self.run_with(device)
        self.assertFalse(self.cleanup_commands(device))

    def test_failure_after_owned_stage_cleans_and_verifies_absence(self):
        device = FakeAdb(relink_exit=1)
        with self.assertRaises(harness.ProbeError):
            self.run_with(device)
        self.assertEqual(len(self.cleanup_commands(device)), 1)
        self.assertEqual(device.commands[-1][3:], [
            "shell", "test", "!", "-e", "/data/local/tmp/oot-g2-a1b2c3d4e5f60718293a4b5c6d7e8f90",
        ])

    def test_cleanup_error_is_reported_with_fixture_error(self):
        device = FakeAdb(relink_exit=1, fail_cleanup=True)
        with self.assertRaisesRegex(harness.ProbeError, "command exited 1.*cleanup or verification failed"):
            self.run_with(device)

    def test_overall_timeout_still_gets_independent_cleanup_budget(self):
        now = [0.0]
        device = FakeAdb(after_mkdir=lambda: now.__setitem__(0, 10.0))
        with self.assertRaisesRegex(harness.ProbeError, "overall device run timed out"):
            self.run_with(device, timeout_seconds=5, monotonic=lambda: now[0])
        self.assertEqual(len(self.cleanup_commands(device)), 1)
        self.assertEqual(device.commands[-1][3:5], ["shell", "test"])


if __name__ == "__main__":
    unittest.main()
