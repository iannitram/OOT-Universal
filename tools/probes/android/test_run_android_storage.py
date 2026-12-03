import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_storage as harness


class FakeDevice:
    def __init__(self, *, installed=False, package=harness.PACKAGE, result="PASS", bad_cleanup=False,
                 stale_process=False, ambiguous_install=False, fail_install=False,
                 install_output="Performing Streamed Install\nSuccess\n"):
        self.installed = installed
        self.package = package
        self.result = result
        self.bad_cleanup = bad_cleanup
        self.stale_process = stale_process
        self.ambiguous_install = ambiguous_install
        self.fail_install = fail_install
        self.install_output = install_output
        self.commands = []
        self.nonce = None
        self.launched = False

    def __call__(self, command, **kwargs):
        self.commands.append(command)
        out = ""
        status = 0
        if command[0] == "aapt2":
            out = f"package: name='{self.package}' versionCode='1'\nnative-code: 'arm64-v8a'\n"
        elif command[:3] == ["adb", "-s", "device-1"]:
            args = command[3:]
            if args == ["get-state"]: out = "device\n"
            elif args == ["shell", "getprop", "ro.product.cpu.abilist"]: out = "arm64-v8a,armeabi-v7a\n"
            elif args == ["shell", "uname", "-m"]: out = "aarch64\n"
            elif args == ["shell", "am", "get-current-user"]: out = "10\n"
            elif args == ["shell", "pm", "list", "packages", "--user", "10", "-u", harness.PACKAGE]:
                out = f"package:{harness.PACKAGE}\n" if self.installed else ""
            elif args[:4] == ["install", "-R", "--user", "10"]:
                self.installed = True
                if self.fail_install:
                    status = 1; out = "Failure [ambiguous installer outcome]\n"
                elif self.ambiguous_install:
                    out = "Success\nextra output\n"
                else:
                    out = self.install_output
            elif args[:6] == ["shell", "am", "start", "--user", "10", "-W"]:
                self.launched = True; self.nonce = args[args.index("--es") + 2]; out = "Status: ok\n"
            elif args == ["shell", "pidof", harness.PACKAGE]:
                if self.launched: out = "444\n"
                elif self.stale_process: out = "333\n"
                else: status = 1
            elif args == ["logcat", "-d", "-v", "brief", "-s", f"{harness.TAG}:I", "*:S"]:
                if self.launched: out = f"I/{harness.TAG}( 444): {harness.PREFIX}{self.nonce}:{self.result}\n"
            elif args == ["shell", "pm", "uninstall", "--user", "10", harness.PACKAGE]:
                if not self.bad_cleanup: self.installed = False
                out = "Success\n"
            else: raise AssertionError(f"unexpected command: {command}")
        else: raise AssertionError(f"unexpected command: {command}")
        return subprocess.CompletedProcess(command, status, out, "")


class RunAndroidStorageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.apk = Path(self.temp.name) / "storage.apk"
        self.apk.write_bytes(b"synthetic apk")

    def run_with(self, device, **kwargs):
        clock = [0.0]
        harness.run_probe(self.apk, "device-1", runner=device,
                          monotonic=lambda: clock[0],
                          sleep=lambda seconds: clock.__setitem__(0, clock[0] + seconds), **kwargs)

    def test_package_identity_checked_before_device_access(self):
        device = FakeDevice(package="dev.wrong.package")
        with self.assertRaisesRegex(harness.ProbeError, "APK package must"):
            self.run_with(device)
        self.assertFalse(any(command[0] == "adb" for command in device.commands))

    def test_rejects_non_arm64_package_before_device_access(self):
        device = FakeDevice()
        def runner(command, **kwargs):
            if command[0] == "aapt2":
                return subprocess.CompletedProcess(command, 0, f"package: name='{harness.PACKAGE}'\n", "")
            return device(command, **kwargs)
        with self.assertRaisesRegex(harness.ProbeError, "APK must contain"):
            harness.run_probe(self.apk, "device-1", runner=runner)
        self.assertFalse(any(command[0] == "adb" for command in device.commands))

    def test_refuses_existing_install_without_uninstalling(self):
        device = FakeDevice(installed=True)
        with self.assertRaisesRegex(harness.ProbeError, "refusing to replace"):
            self.run_with(device)
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_refuses_stale_process_before_install(self):
        device = FakeDevice(stale_process=True)
        with self.assertRaisesRegex(harness.ProbeError, "process is already present"):
            self.run_with(device)
        self.assertFalse(any("install" in command for command in device.commands))

    def test_exact_nonce_pid_and_owned_cleanup(self):
        device = FakeDevice()
        self.run_with(device)
        self.assertFalse(device.installed)
        launch = next(command for command in device.commands if "am" in command and "start" in command)
        install = next(command for command in device.commands if command[3:4] == ["install"])
        self.assertEqual(install, ["adb", "-s", "device-1", "install", "-R", "--user", "10", str(self.apk.resolve())])
        self.assertEqual(launch[launch.index("-n") + 1], harness.COMPONENT)
        self.assertRegex(device.nonce, r"^[0-9a-f]{32}$")
        self.assertTrue(any("uninstall" in command for command in device.commands))

    def test_nonstreamed_success_also_cleans_owned_fixture(self):
        device = FakeDevice(install_output="Success\n")
        self.run_with(device)
        self.assertFalse(device.installed)

    def test_refused_or_ambiguous_install_is_never_uninstalled(self):
        for device, message in ((FakeDevice(ambiguous_install=True), "install result was ambiguous"),
                                (FakeDevice(fail_install=True), "command exited 1")):
            with self.subTest(message=message), self.assertRaisesRegex(harness.ProbeError, message):
                self.run_with(device)
            self.assertTrue(device.installed)
            self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_primary_failure_is_preserved_when_cleanup_also_fails(self):
        device = FakeDevice(result="FAIL", bad_cleanup=True)
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr), self.assertRaisesRegex(harness.ProbeError, "reported failure"):
            self.run_with(device)
        self.assertIn("cleanup also failed", stderr.getvalue())

    def test_result_requires_exact_pid_nonce_and_line(self):
        nonce = "0123456789abcdef0123456789abcdef"
        good = f"I/{harness.TAG}( 42): {harness.PREFIX}{nonce}:PASS\n"
        self.assertEqual(harness._result(good, 42, nonce), "PASS")
        self.assertIsNone(harness._result(good, 43, nonce))
        self.assertIsNone(harness._result(good.replace(nonce, "0" * 32), 42, nonce))
        self.assertIsNone(harness._result(good.replace(":PASS", ":PASS extra"), 42, nonce))


if __name__ == "__main__":
    unittest.main()
