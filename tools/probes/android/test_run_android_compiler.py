from __future__ import annotations

import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_compiler as harness


class FakeAdb:
    def __init__(self, *, installed: bool = False, wrong_model: bool = False,
                 install_output: str = "Performing Streamed Install\nSuccess\n",
                 fail_uninstall: bool = False):
        self.installed = installed
        self.wrong_model = wrong_model
        self.install_output = install_output
        self.fail_uninstall = fail_uninstall
        self.process: str | None = None
        self.commands: list[list[str]] = []
        self.normal_log = ""
        self.cancel_log = ""

    def __call__(self, command, **kwargs):
        self.commands.append(command)
        out = ""
        status = 0
        if command[0] == "aapt2":
            out = (f"package: name='{harness.PACKAGE}' versionCode='1' versionName='0.1'\n"
                   "native-code: 'arm64-v8a'\n")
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
            elif args == ["shell", "getprop", "ro.kernel.qemu"]:
                out = "0\n"
            elif args == ["shell", "am", "get-current-user"]:
                out = "0\n"
            elif args == ["shell", "pm", "list", "packages", "--user", "0", "-u", harness.PACKAGE]:
                out = f"package:{harness.PACKAGE}\n" if self.installed else ""
            elif args == ["shell", "pidof", harness.PROCESS]:
                if self.process:
                    out = self.process + "\n"
                else:
                    status = 1
            elif args[:4] == ["install", "-R", "--user", "0"]:
                self.installed = True
                out = self.install_output
            elif args[:3] == ["shell", "am", "start"]:
                nonce = args[args.index("--es") + 2]
                cancel = "--ez" in args
                if cancel:
                    self.process = "502"
                    self.cancel_log = f"I/{harness.TAG}( 502): OOT_COMPILER_STARTED={nonce}\n"
                else:
                    self.process = "501"
                    self.normal_log = f"I/{harness.TAG}( 501): {harness.PREFIX}{nonce}:PASS\n"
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
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.apk = Path(self.temp.name) / "compiler.apk"
        self.apk.write_bytes(b"authored synthetic compiler APK")
        self.clock = [0.0]

    def run_probe(self, device: FakeAdb, **kwargs):
        def sleep(seconds):
            self.clock[0] += seconds

        nonce = iter(("1" * 32, "2" * 32))
        return harness.run_probe(
            self.apk, "device-1", runner=device, monotonic=lambda: self.clock[0], sleep=sleep,
            token_factory=lambda: next(nonce), **kwargs,
        )

    def test_exact_compile_result_cancellation_and_owned_cleanup(self):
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

    def test_wrong_target_refuses_before_install(self):
        device = FakeAdb(wrong_model=True)
        with self.assertRaisesRegex(harness.ProbeError, "not the authorized physical"):
            self.run_probe(device)
        self.assertFalse(any(command[3:4] == ["install"] for command in device.commands))

    def test_preexisting_install_is_never_replaced(self):
        device = FakeAdb(installed=True)
        with self.assertRaisesRegex(harness.ProbeError, "refusing to replace"):
            self.run_probe(device)
        self.assertFalse(any("install" in command for command in device.commands))
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_ambiguous_install_is_never_uninstalled(self):
        device = FakeAdb(install_output="Success\nextra output\n")
        with self.assertRaisesRegex(harness.ProbeError, "ambiguous"):
            self.run_probe(device)
        self.assertTrue(device.installed)
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_cleanup_failure_prevents_pass(self):
        device = FakeAdb(fail_uninstall=True)
        with self.assertRaisesRegex(harness.ProbeError, "uninstall failed"):
            self.run_probe(device)
        self.assertTrue(device.installed)


if __name__ == "__main__":
    unittest.main()
