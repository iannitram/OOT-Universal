import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_shared_library as harness


class FakeAdb:
    def __init__(self, *, state="device", abilist="arm64-v8a,armeabi-v7a",
                 machine="aarch64", success=harness.SUCCESS_RESULT,
                 missing_exit_code=1, missing_stdout="", fail_push=False,
                 fail_cleanup=False, fail_mkdir=False,
                 missing_diagnostic="expected"):
        self.state = state
        self.abilist = abilist
        self.machine = machine
        self.success = success
        self.missing_exit_code = missing_exit_code
        self.missing_stdout = missing_stdout
        self.fail_push = fail_push
        self.fail_cleanup = fail_cleanup
        self.fail_mkdir = fail_mkdir
        self.missing_diagnostic = missing_diagnostic
        self.commands = []

    def __call__(self, command, **kwargs):
        self.commands.append((command, kwargs))
        args = command[3:]
        status = 0
        stdout = ""
        stderr = ""
        if command[:3] != ["adb", "-s", "device-1"]:
            raise AssertionError(f"unexpected command prefix: {command}")
        if args == ["get-state"]:
            stdout = self.state + "\n"
        elif args == ["shell", "getprop", "ro.product.cpu.abilist"]:
            stdout = self.abilist + "\n"
        elif args == ["shell", "uname", "-m"]:
            stdout = self.machine + "\n"
        elif len(args) == 5 and args[:2] == ["shell", "mkdir"]:
            if self.fail_mkdir:
                status, stderr = 1, "mkdir failed"
        elif args[0] == "push":
            if self.fail_push:
                status, stderr = 1, "push failed"
        elif args[:2] == ["shell", "chmod"]:
            pass
        elif len(args) == 3 and args[0] == "shell" and args[1].endswith("oot-shared-loader"):
            if args[2].endswith("liboot_probe_missing.so"):
                status = self.missing_exit_code
                stdout = self.missing_stdout
                if self.missing_diagnostic == "expected":
                    stderr = f'dlopen failed: library "{args[2]}" not found\n'
                elif self.missing_diagnostic == "repeated-prefix":
                    stderr = f'dlopen failed: dlopen failed: library "{args[2]}" not found\n'
                elif self.missing_diagnostic == "unrelated-dependency":
                    stderr = (
                        'dlopen failed: library "libother.so" not found: '
                        f'needed by "{args[2]}"\n'
                    )
                elif self.missing_diagnostic == "permission":
                    stderr = (
                        f'dlopen failed: library "{args[2]}" is not accessible: '
                        "Permission denied\n"
                    )
            else:
                stdout = self.success + "\n"
        elif args[:3] == ["shell", "rm", "-rf"]:
            if self.fail_cleanup:
                status, stderr = 1, "rm failed"
        else:
            raise AssertionError(f"unexpected command: {command}")
        return subprocess.CompletedProcess(command, status, stdout, stderr)


class AndroidSharedLibraryRunnerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.loader = Path(temp.name) / "oot-shared-loader"
        self.library = Path(temp.name) / "liboot_probe.so"
        self.loader.write_bytes(b"loader fixture")
        self.library.write_bytes(b"library fixture")

    def run_with(self, device, **kwargs):
        token_factory = kwargs.pop("token_factory", lambda: "testtoken")
        monotonic = kwargs.pop("monotonic", lambda: 1.0)
        return harness.run_probe(
            self.loader, self.library, "device-1", runner=device,
            token_factory=token_factory, monotonic=monotonic, **kwargs,
        )

    def test_requires_explicit_serial_and_finite_timeout(self):
        with self.assertRaisesRegex(harness.ProbeError, "explicit"):
            harness.run_probe(self.loader, self.library, "", runner=FakeAdb())
        with self.assertRaisesRegex(harness.ProbeError, "timeout-seconds"):
            harness.run_probe(self.loader, self.library, "device-1", timeout_seconds=float("inf"),
                              runner=FakeAdb())

    def test_requires_online_arm64_before_staging(self):
        for device in (FakeAdb(state="offline"), FakeAdb(abilist="armeabi-v7a"),
                       FakeAdb(machine="armv7l")):
            with self.subTest(device=device.state, abilist=device.abilist, machine=device.machine):
                with self.assertRaises(harness.ProbeError):
                    self.run_with(device)
                self.assertFalse(any(command[0][3:4] == ["shell"] and
                                     command[0][4:5] == ["mkdir"] for command in device.commands))

    def test_runs_exact_success_and_missing_library_rejection_then_cleans(self):
        device = FakeAdb()
        self.run_with(device)
        self.assertTrue(all(command[0][:3] == ["adb", "-s", "device-1"]
                            for command in device.commands))
        commands = [entry[0][3:] for entry in device.commands]
        self.assertEqual(sum(command[0] == "push" for command in commands), 2)
        loader_runs = [command for command in commands
                       if len(command) == 3 and command[0] == "shell"
                       and command[1].endswith("oot-shared-loader")]
        self.assertEqual(len(loader_runs), 2)
        self.assertTrue(loader_runs[0][2].endswith("/liboot_probe.so"))
        self.assertTrue(loader_runs[1][2].endswith("/liboot_probe_missing.so"))
        self.assertTrue(any(command[:3] == ["shell", "rm", "-rf"] for command in commands))
        self.assertTrue(all(entry[1]["timeout"] <= harness.ADB_COMMAND_TIMEOUT_SECONDS
                            for entry in device.commands))

    def test_rejects_wrong_success_and_missing_library_outcome_and_cleans(self):
        for device, message in (
            (FakeAdb(success="PASS: partial"), "exact synthetic success"),
            (FakeAdb(missing_exit_code=0), "command exited 0"),
            (FakeAdb(missing_exit_code=2), "command exited 2"),
            (FakeAdb(missing_stdout="unexpected output\n"), "stdout empty"),
        ):
            with self.subTest(message=message):
                with self.assertRaisesRegex(harness.ProbeError, message):
                    self.run_with(device)
                self.assertTrue(any(entry[0][3:6] == ["shell", "rm", "-rf"]
                                    for entry in device.commands))

    def test_missing_library_diagnostic_names_the_requested_operand(self):
        for diagnostic in ("unrelated-dependency", "permission"):
            device = FakeAdb(missing_diagnostic=diagnostic)
            with self.subTest(diagnostic=diagnostic):
                with self.assertRaisesRegex(harness.ProbeError, "missing library through dlopen"):
                    self.run_with(device)
                self.assertTrue(any(entry[0][3:6] == ["shell", "rm", "-rf"]
                                    for entry in device.commands))

    def test_accepts_repeated_dlopen_prefix_for_exact_requested_operand(self):
        device = FakeAdb(missing_diagnostic="repeated-prefix")
        self.run_with(device)
        loader_runs = [entry[0][3:] for entry in device.commands
                       if len(entry[0][3:]) == 3 and entry[0][3] == "shell"
                       and entry[0][4].endswith("oot-shared-loader")]
        self.assertEqual(len(loader_runs), 2)
        self.assertEqual(
            loader_runs[1][2],
            "/data/local/tmp/oot-shared-library-testtoken/liboot_probe_missing.so",
        )
        self.assertTrue(any(entry[0][3:6] == ["shell", "rm", "-rf"]
                            for entry in device.commands))

    def test_rejects_unsafe_staging_token_before_mutation(self):
        device = FakeAdb()
        with self.assertRaisesRegex(harness.ProbeError, "ASCII letters and digits"):
            self.run_with(device, token_factory=lambda: "../escape;rm")
        def is_mutating(entry):
            args = entry[0][3:]
            return bool(args) and (
                args[0] == "push"
                or (args[0] == "shell" and len(args) > 1
                    and args[1] in ("mkdir", "chmod", "rm"))
            )

        self.assertFalse(any(is_mutating(entry) for entry in device.commands))

    def test_mkdir_failure_does_not_cleanup_unowned_staging_path(self):
        device = FakeAdb(fail_mkdir=True)
        with self.assertRaisesRegex(harness.ProbeError, "could not confirm ownership.*mkdir failed"):
            self.run_with(device)
        self.assertFalse(any(entry[0][3:6] == ["shell", "rm", "-rf"]
                             for entry in device.commands))

    def test_overall_deadline_expiry_still_cleans_owned_staging(self):
        times = iter((0.0, 0.0, 0.0, 0.0, 0.0, 2.0))
        device = FakeAdb()
        with self.assertRaisesRegex(harness.ProbeError, "overall device run timed out"):
            self.run_with(device, timeout_seconds=1, monotonic=lambda: next(times))
        commands = [entry[0][3:] for entry in device.commands]
        self.assertTrue(any(command[:3] == ["shell", "mkdir", "-m"] for command in commands))
        self.assertFalse(any(command[0] == "push" for command in commands))
        self.assertTrue(any(command[:3] == ["shell", "rm", "-rf"] for command in commands))

    def test_push_failure_still_attempts_cleanup(self):
        device = FakeAdb(fail_push=True)
        with self.assertRaisesRegex(harness.ProbeError, "push failed"):
            self.run_with(device)
        self.assertTrue(any(entry[0][3:6] == ["shell", "rm", "-rf"]
                            for entry in device.commands))

    def test_reports_probe_and_cleanup_failures(self):
        device = FakeAdb(success="wrong", fail_cleanup=True)
        with self.assertRaisesRegex(
            harness.ProbeError, "exact synthetic success.*staging cleanup failed.*rm failed"
        ):
            self.run_with(device)

    def test_missing_fixture_fails_before_device_access(self):
        device = FakeAdb()
        with self.assertRaisesRegex(harness.ProbeError, "fixture does not exist"):
            harness.run_probe(self.loader, self.library.with_name("absent.so"), "device-1",
                              runner=device)
        self.assertEqual(device.commands, [])


if __name__ == "__main__":
    unittest.main()
