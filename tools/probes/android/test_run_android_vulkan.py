import subprocess
import tempfile
import unittest
from pathlib import Path

from tools.probes.android import run_android_vulkan as harness


class FakeAdb:
    def __init__(self, *, state="device", abilist="arm64-v8a", machine="aarch64",
                 compute_result=harness.COMPUTE_RESULT, draw_result=harness.DRAW_RESULT,
                 fail_push=False, fail_cleanup=False):
        self.state = state
        self.abilist = abilist
        self.machine = machine
        self.compute_result = compute_result
        self.draw_result = draw_result
        self.fail_push = fail_push
        self.fail_cleanup = fail_cleanup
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
        if args[:1] == ["push"]:
            if self.fail_push:
                return subprocess.CompletedProcess(command, 1, "", "push failed")
            return subprocess.CompletedProcess(command, 0, "1 file pushed\n", "")
        if args[:3] == ["shell", "mkdir", "-m"] or args[:2] == ["shell", "chmod"]:
            return subprocess.CompletedProcess(command, 0, "", "")
        if args[:2] == ["shell", "rm"]:
            if self.fail_cleanup:
                return subprocess.CompletedProcess(command, 1, "", "rm failed")
            return subprocess.CompletedProcess(command, 0, "", "")
        if len(args) >= 2 and args[0] == "shell" and args[1].startswith("/data/local/tmp/oot-vulkan-testtoken/"):
            output = self.compute_result if any(item.endswith("/compute.spv") for item in args) else self.draw_result
            return subprocess.CompletedProcess(command, 0, output + "\n", "")
        raise AssertionError(f"unexpected command: {command}")


class AndroidVulkanRunnerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.paths = []
        for name in ("compute", "draw", "compute.spv", "triangle.vert.spv", "triangle.frag.spv"):
            path = Path(temp.name) / name
            path.write_bytes(b"fixture")
            self.paths.append(path)

    def run_with(self, device, **kwargs):
        return harness.run_probes(*self.paths, "device-1", runner=device,
                                  token_factory=lambda: "testtoken", **kwargs)

    def test_rejects_offline_or_non_arm64_before_staging(self):
        for device in (FakeAdb(state="offline"), FakeAdb(abilist="armeabi-v7a"), FakeAdb(machine="armv7l")):
            with self.subTest():
                with self.assertRaises(harness.ProbeError):
                    self.run_with(device)
                self.assertFalse(any(command[3:4] == ["push"] for command in device.commands))

    def test_requires_explicit_serial(self):
        with self.assertRaisesRegex(harness.ProbeError, "explicit"):
            harness.run_probes(*self.paths, "", runner=FakeAdb())

    def test_stages_both_probes_and_cleans_owned_directory(self):
        device = FakeAdb()
        self.run_with(device)
        commands = [" ".join(command) for command in device.commands]
        self.assertEqual(sum(" push " in f" {command} " for command in commands), 5)
        self.assertTrue(any(" rm -rf /data/local/tmp/oot-vulkan-testtoken" in command for command in commands))

    def test_validates_each_readback_and_cleans_after_failure(self):
        device = FakeAdb(draw_result="wrong")
        with self.assertRaisesRegex(harness.ProbeError, "draw probe"):
            self.run_with(device)
        self.assertTrue(any("rm -rf /data/local/tmp/oot-vulkan-testtoken" in " ".join(command) for command in device.commands))

    def test_push_failure_cleans_staging(self):
        device = FakeAdb(fail_push=True)
        with self.assertRaises(harness.ProbeError):
            self.run_with(device)
        self.assertTrue(any(command[3:5] == ["shell", "rm"] for command in device.commands))


if __name__ == "__main__":
    unittest.main()
