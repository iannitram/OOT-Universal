"""Unit tests for the Android TinyCC compiler probe host runner."""
from __future__ import annotations

import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_compiler as harness


class FakeAdb:
    """Deterministic fake `adb` and `aapt2` command runner for compiler-probe tests."""

    def __init__(
        self, *, installed: bool = False, other_user_installed: bool = False,
        wrong_model: bool = False, install_output: str = "Performing Streamed Install\nSuccess\n",
        install_timeout: bool = False, install_lands_on_timeout: bool = False,
        fail_uninstall: bool = False, cancel_start_only: bool = False,
        normal_result_pid: str = "501", launchable_apk: bool = False,
    ) -> None:
        """Configure device state, simulated logcat markers, and failure modes."""
        self.installed = installed
        self.other_user_installed = other_user_installed
        self.wrong_model = wrong_model
        self.install_output = install_output
        self.install_timeout = install_timeout
        self.install_lands_on_timeout = install_lands_on_timeout
        self.fail_uninstall = fail_uninstall
        self.cancel_start_only = cancel_start_only
        self.normal_result_pid = normal_result_pid
        self.launchable_apk = launchable_apk
        self.process: str | None = None
        self.commands: list[list[str]] = []
        self.normal_log = ""
        self.cancel_log = ""

    def __call__(self, command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        """Simulate `aapt2` and `adb` commands against in-memory tablet state."""
        self.commands.append(command)
        out = ""
        status = 0
        if command[0] == "aapt2":
            extra = "launchable-activity: name='android.app.NativeActivity'\n" if self.launchable_apk else ""
            out = f"package: name='{harness.PACKAGE}' versionCode='1' versionName='0.1'\nnative-code: 'arm64-v8a'\n{extra}"
        elif command[:3] == ["adb", "-s", "device-1"]:
            args = command[3:]
            if args == ["get-state"]:
                out = "device\n"
            elif args == ["shell", "getprop", "ro.product.model"]:
                out = "SM-X840\n" if not self.wrong_model else "SM-X800\n"
            elif args == ["shell", "getprop", "ro.product.cpu.abilist"]:
                out = "arm64-v8a,armeabi-v7a\n"
            elif args == ["shell", "uname", "-m"]:
                out = "aarch64\n"
            elif args == ["shell", "getprop", "ro.build.version.sdk"]:
                out = "37\n"
            elif args in (["shell", "getprop", "ro.kernel.qemu"], ["shell", "am", "get-current-user"]):
                out = "0\n"
            elif args == ["shell", "pm", "list", "packages", "--user", "0", "-u", harness.PACKAGE]:
                out = f"package:{harness.PACKAGE}\n" if self.installed else ""
            elif args == ["shell", "pm", "list", "packages", "--user", "all", "-u", harness.PACKAGE]:
                out = f"package:{harness.PACKAGE}\n" if (self.installed or self.other_user_installed) else ""
            elif args == ["shell", "pm", "path", "--user", "0", harness.PACKAGE]:
                if self.installed:
                    out = f"package:/data/app/{harness.PACKAGE}-1/base.apk\n"
                else:
                    status = 1
            elif args == ["shell", "pidof", harness.PROCESS]:
                if self.process:
                    out = self.process + "\n"
                else:
                    status = 1
            elif args[:4] == ["install", "-R", "--user", "0"]:
                if self.install_timeout:
                    self.installed = self.install_lands_on_timeout
                    raise subprocess.TimeoutExpired(command, timeout=45)
                self.installed = True
                out = self.install_output
            elif args[:3] == ["shell", "am", "start"]:
                nonce = args[args.index("--es") + 2]
                if "--ez" in args:
                    self.process = "502"
                    self.cancel_log = f"I/{harness.TAG}( 502): OOT_COMPILER_STARTED={nonce}\n"
                    if not self.cancel_start_only:
                        self.cancel_log += f"I/{harness.TAG}( 502): OOT_COMPILER_INVOKING={nonce}\n"
                else:
                    self.process = "501"
                    rpid = self.normal_result_pid
                    self.normal_log = (
                        f"I/{harness.TAG}( 501): OOT_COMPILER_STARTED={nonce}\n"
                        f"I/{harness.TAG}( 501): OOT_COMPILER_INVOKING={nonce}\n"
                        f"I/{harness.TAG}({rpid:>4}): {harness.PREFIX}{nonce}:PASS\n"
                    )
                    out = "Status: ok\n"
            elif args == ["shell", "am", "force-stop", "--user", "0", harness.PACKAGE]:
                self.process = None
            elif args[:5] == ["logcat", "-d", "-v", "brief", "-s"]:
                out = self.normal_log + self.cancel_log
            elif args == ["shell", "pm", "uninstall", "--user", "0", harness.PACKAGE]:
                if self.fail_uninstall:
                    out = "Failure [DELETE_FAILED_INTERNAL_ERROR]\n"
                else:
                    self.installed = False
                    out = "Success\n"
            else:
                raise AssertionError(f"unexpected command: {command}")
        else:
            raise AssertionError(f"unexpected command: {command}")
        return subprocess.CompletedProcess(command, status, out, "")


class RunAndroidCompilerTests(unittest.TestCase):
    """Regression suite for Android TinyCC probe target gating, markers, dwell, and cleanup."""

    def setUp(self) -> None:
        """Create a temporary synthetic APK file and virtual monotonic clock."""
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.apk = Path(self.temp.name) / "compiler.apk"
        self.apk.write_bytes(b"authored synthetic compiler APK")
        self.clock = [0.0]

    def run_probe(self, device: FakeAdb, **kwargs: object) -> None:
        """Invoke `harness.run_probe` against `device` using the virtual clock."""
        def sleep(seconds: float) -> None:
            """Advance the simulated monotonic clock by `seconds`."""
            self.clock[0] += seconds

        nonce = iter(("1" * 32, "2" * 32))
        return harness.run_probe(
            self.apk, "device-1", runner=device, monotonic=lambda: self.clock[0],
            sleep=sleep, token_factory=lambda: next(nonce), **kwargs,
        )

    def test_exact_compile_result_cancellation_and_owned_cleanup(self) -> None:
        """Verify end-to-end compile/execute, pre-call dwell cancellation, and owned cleanup."""
        device = FakeAdb()
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.run_probe(device)
        self.assertIn("returned 40", output.getvalue())
        self.assertIn("cancellation", output.getvalue())
        self.assertFalse(device.installed)
        self.assertIsNone(device.process)
        self.assertEqual(sum(command[3:4] == ["install"] for command in device.commands), 1)
        self.assertEqual(sum("uninstall" in command for command in device.commands), 1)
        self.assertEqual(sum("force-stop" in command for command in device.commands), 3)
        self.assertGreaterEqual(self.clock[0], harness.CANCEL_DWELL_SECONDS)

    def test_wrong_target_refuses_before_install(self) -> None:
        """Refuse any device that does not match the authorized physical SM-X840 tuple."""
        device = FakeAdb(wrong_model=True)
        with self.assertRaisesRegex(harness.ProbeError, "not the authorized physical"):
            self.run_probe(device)
        self.assertFalse(any(command[3:4] == ["install"] for command in device.commands))

    def test_preexisting_install_is_never_replaced(self) -> None:
        """Refuse to overwrite or uninstall a pre-existing compiler probe package."""
        device = FakeAdb(installed=True)
        with self.assertRaisesRegex(harness.ProbeError, "refusing to replace"):
            self.run_probe(device)
        self.assertFalse(any("install" in command for command in device.commands))
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_ambiguous_install_is_never_uninstalled(self) -> None:
        """Reconcile residual state on ambiguous install output without assuming ownership."""
        device = FakeAdb(install_output="Success\nextra output\n")
        with self.assertRaisesRegex(harness.ProbeError, r"ambiguous.*reconciliation: package present"):
            self.run_probe(device)
        self.assertTrue(device.installed)
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_cleanup_failure_prevents_pass(self) -> None:
        """Fail the run when post-test uninstall of an owned package fails."""
        device = FakeAdb(fail_uninstall=True)
        with self.assertRaisesRegex(harness.ProbeError, "uninstall failed"):
            self.run_probe(device)
        self.assertTrue(device.installed)

    def test_activity_start_only_trace_without_pre_call_marker_fails(self) -> None:
        """Reject cancellation runs that emit activity-start but never reach pre-invocation."""
        device = FakeAdb(cancel_start_only=True)
        with self.assertRaisesRegex(harness.ProbeError, "never reached pre-invocation marker"):
            self.run_probe(device)
        self.assertFalse(device.installed)
        self.assertIsNone(device.process)

    def test_normal_path_pid_mismatch_is_rejected(self) -> None:
        """Reject normal runs whose completion log PID mismatches the `:compiler` worker PID."""
        device = FakeAdb(normal_result_pid="999")
        with self.assertRaisesRegex(harness.ProbeError, "result PID did not match the active :compiler worker PID"):
            self.run_probe(device)
        self.assertFalse(device.installed)
        self.assertIsNone(device.process)

    def test_short_deadline_cannot_truncate_cancellation_dwell(self) -> None:
        """Fail rather than truncating the 2.0s cancellation dwell when deadline expires."""
        device = FakeAdb()

        def advancing_monotonic() -> float:
            """Advance simulated clock on each query so the 5.0s deadline expires mid-dwell."""
            self.clock[0] += 0.22
            return self.clock[0]

        nonce = iter(("1" * 32, "2" * 32))
        with self.assertRaisesRegex(harness.ProbeError, "timed out"):
            harness.run_probe(
                self.apk, "device-1", timeout_seconds=5.0, runner=device,
                monotonic=advancing_monotonic, sleep=lambda s: None, token_factory=lambda: next(nonce),
            )
        self.assertFalse(device.installed)

    def test_install_timeout_reconciles_residual_state_without_unowned_uninstall(self) -> None:
        """Report reconciled present/absent package state after install timeout without uninstalling."""
        landed = FakeAdb(install_timeout=True, install_lands_on_timeout=True)
        with self.assertRaisesRegex(harness.ProbeError, r"install failed or timed out.*reconciliation: package present"):
            self.run_probe(landed)
        self.assertTrue(landed.installed)
        self.assertFalse(any("uninstall" in command for command in landed.commands))

        absent = FakeAdb(install_timeout=True, install_lands_on_timeout=False)
        with self.assertRaisesRegex(harness.ProbeError, r"install failed or timed out.*reconciliation: package absent"):
            self.run_probe(absent)
        self.assertFalse(absent.installed)
        self.assertFalse(any("uninstall" in command for command in absent.commands))

    def test_other_user_install_is_refused_before_mutation(self) -> None:
        """Refuse installation when `--user all` shows the package installed for another user."""
        device = FakeAdb(installed=False, other_user_installed=True)
        with self.assertRaisesRegex(harness.ProbeError, "refusing to replace"):
            self.run_probe(device)
        self.assertFalse(any(command[3:4] == ["install"] for command in device.commands))
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_unguarded_launchable_apk_is_rejected_before_device_access(self) -> None:
        """Reject APKs exposing a `launchable-activity` before issuing any ADB command."""
        device = FakeAdb(launchable_apk=True)
        with self.assertRaisesRegex(harness.ProbeError, "unguarded launchable-activity"):
            self.run_probe(device)
        self.assertFalse(any(command[0] == "adb" for command in device.commands))


if __name__ == "__main__":
    unittest.main()
