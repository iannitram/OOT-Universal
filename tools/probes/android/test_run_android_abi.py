import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_abi as harness


class FakeDevice:
    def __init__(self, *, abilist="arm64-v8a,armeabi-v7a", machine="aarch64",
                 installed=False, complete=True, exit_after_launch=False,
                 package=harness.PACKAGE):
        self.abilist = abilist
        self.machine = machine
        self.installed = installed
        self.complete = complete
        self.exit_after_launch = exit_after_launch
        self.package = package
        self.commands = []
        self.launch_seen = False
        self.run_id = None
        self.pidof_after_launch = 0

    def __call__(self, command, **kwargs):
        self.commands.append(command)
        if command[0] == "aapt2":
            out = f"package: name='{self.package}' versionCode='1'\n"
        elif command[:3] == ["adb", "-s", "device-1"]:
            args = command[3:]
            out = ""
            if args == ["get-state"]:
                out = "device\n"
            elif args == ["shell", "getprop", "ro.product.cpu.abilist"]:
                out = self.abilist + "\n"
            elif args == ["shell", "uname", "-m"]:
                out = self.machine + "\n"
            elif args == ["shell", "am", "get-current-user"]:
                out = "10\n"
            elif args == ["shell", "pm", "path", harness.PACKAGE]:
                out = f"package:/data/app/{harness.PACKAGE}/base.apk\n" if self.installed else ""
            elif args == ["shell", "pm", "list", "packages", "--user", "10", harness.PACKAGE]:
                out = f"package:{harness.PACKAGE}\n" if self.installed else ""
            elif args[:3] == ["install", "--user", "10"]:
                self.installed = True
                out = "Success\n"
            elif args[:5] == ["shell", "am", "start", "--user", "10"]:
                self.launch_seen = True
                self.run_id = args[args.index("--es") + 2]
                out = "Starting: Intent\nStatus: ok\n"
            elif args == ["logcat", "-d", "-v", "brief", "-s", "OotAbiProbe:I", "*:S"]:
                if self.launch_seen and self.complete:
                    out = f"I/OotAbiProbe( 432): OOT_ABI_RESULT={self.run_id}:PASS\n"
            elif args == ["shell", "pidof", harness.PACKAGE]:
                self.pidof_after_launch += 1
                out = ("" if self.exit_after_launch and self.launch_seen and
                       self.pidof_after_launch > 1 else "432\n")
            elif args[:3] == ["shell", "pm", "uninstall"]:
                self.installed = False
                out = "Success\n"
            else:
                raise AssertionError(f"unexpected command: {command}")
        else:
            raise AssertionError(f"unexpected command: {command}")
        return subprocess.CompletedProcess(command, 0, out, "")


class RunAndroidAbiTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.apk = Path(temp.name) / "probe.apk"
        self.apk.write_bytes(b"apk fixture")

    def run_with(self, device, **kwargs):
        current = [0.0]
        harness.run_probe(self.apk, "device-1", runner=device,
                          monotonic=lambda: current[0],
                          sleep=lambda duration: current.__setitem__(0, current[0] + duration),
                          **kwargs)

    def test_requires_arm64_abi_and_machine(self):
        for device in (FakeDevice(abilist="armeabi-v7a", machine="aarch64"),
                       FakeDevice(machine="armv7l")):
            with self.subTest(device=device.abilist, machine=device.machine):
                with self.assertRaises(harness.ProbeError):
                    self.run_with(device)
                self.assertFalse(any("install" in command for command in device.commands))

    def test_refuses_existing_install_and_does_not_uninstall_it(self):
        device = FakeDevice(installed=True)
        with self.assertRaisesRegex(harness.ProbeError, "refusing to replace"):
            self.run_with(device)
        self.assertTrue(device.installed)
        self.assertFalse(any("uninstall" in command for command in device.commands))

    def test_rejects_wrong_apk_package_before_device_write(self):
        device = FakeDevice(package="dev.other.app")
        with self.assertRaisesRegex(harness.ProbeError, "APK package must"):
            self.run_with(device)
        self.assertFalse(any(command[0] == "adb" for command in device.commands))

    def test_exact_nonce_result_scoped_to_pid_and_cleanup(self):
        device = FakeDevice()
        self.run_with(device)
        command_text = " ".join(" ".join(command) for command in device.commands)
        self.assertIn("am start --user 10 -W -n", command_text)
        self.assertIn("--es oot_abi_run_id", command_text)
        self.assertIn("shell pm uninstall --user 10", command_text)
        self.assertFalse(device.installed)

    def test_missing_result_after_process_exit_fails_and_cleans_up(self):
        device = FakeDevice(complete=False, exit_after_launch=True)
        with self.assertRaisesRegex(harness.ProbeError, "exited before publishing"):
            self.run_with(device)
        self.assertFalse(device.installed)

    def test_result_match_requires_exact_line_and_pid(self):
        run_id = "0123456789abcdef0123456789abcdef"
        self.assertTrue(harness._has_result_for_pid(
            f"I/{harness.LOG_TAG}( 42): OOT_ABI_RESULT={run_id}:PASS\n", 42, run_id))
        self.assertFalse(harness._has_result_for_pid(
            f"I/{harness.LOG_TAG}( 43): OOT_ABI_RESULT={run_id}:PASS\n", 42, run_id))
        self.assertFalse(harness._has_result_for_pid(
            f"I/{harness.LOG_TAG}( 42): OOT_ABI_RESULT={run_id}:PASS EXTRA\n", 42, run_id))
        self.assertFalse(harness._has_result_for_pid(
            f"I/{harness.LOG_TAG}( 42): OOT_ABI_RESULT={'0' * 32}:PASS\n", 42, run_id))

    def test_rejects_nonfinite_timeout(self):
        with self.assertRaisesRegex(harness.ProbeError, "timeout-seconds"):
            harness.run_probe(self.apk, "device-1", timeout_seconds=float("nan"),
                              runner=FakeDevice())


if __name__ == "__main__":
    unittest.main()
