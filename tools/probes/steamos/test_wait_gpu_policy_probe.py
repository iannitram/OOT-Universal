"""Unit test runner compiling and executing the strict C11 wait_gpu_policy probe."""

import pathlib
import shutil
import subprocess
import tempfile
import unittest


class TestWaitGpuPolicyProbe(unittest.TestCase):
    def test_c11_wait_gpu_policy_probe(self) -> None:
        cc = shutil.which("cc") or shutil.which("gcc") or shutil.which("clang")
        if cc is None:
            self.skipTest("no C compiler available on PATH")

        probe_dir = pathlib.Path(__file__).resolve().parent
        src = probe_dir / "test_wait_gpu_policy.c"
        self.assertTrue(src.is_file(), f"missing probe source: {src}")

        with tempfile.TemporaryDirectory(prefix="oot-wait-gpu-") as tmp:
            exe = pathlib.Path(tmp) / "test_wait_gpu_policy"
            compile_res = subprocess.run(
                [
                    cc,
                    "-std=c11",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-pedantic",
                    "-I",
                    str(probe_dir),
                    str(src),
                    "-o",
                    str(exe),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                compile_res.returncode,
                0,
                f"C11 compile failed:\nstdout={compile_res.stdout}\nstderr={compile_res.stderr}",
            )
            run_res = subprocess.run(
                [str(exe)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                run_res.returncode,
                0,
                f"probe execution failed:\nstdout={run_res.stdout}\nstderr={run_res.stderr}",
            )
            self.assertIn("OK", run_res.stdout)


if __name__ == "__main__":
    unittest.main()
