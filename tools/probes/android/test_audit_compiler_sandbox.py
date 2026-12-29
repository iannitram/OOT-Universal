"""Unit tests for tools/probes/android/audit_compiler_sandbox.py (Wave 37)."""

import unittest

try:
    from tools.probes.android import audit_compiler_sandbox as audit
except ImportError:  # pragma: no cover - direct directory execution
    import audit_compiler_sandbox as audit


class TestAuditCompilerSandbox(unittest.TestCase):
    def test_compliant_spec_passes(self) -> None:
        violations = audit.audit_spec(
            binary_path="/data/app/pkg/lib/arm64/libcc.so",
            read_only_bin_root="/data/app/pkg/lib/arm64",
            scratch_dir="/data/user/0/pkg/cache/build",
            private_data_root="/data/user/0/pkg/cache",
            jobs=4,
            timeout_secs=600,
            memory_budget_bytes=2 * 1024 * 1024 * 1024,
            env_keys=["TMPDIR"],
        )
        self.assertEqual(violations, [])

    def test_rejects_wx_isolation_resource_and_env_violations(self) -> None:
        violations = audit.audit_spec(
            binary_path="/sdcard/Download/cc",
            read_only_bin_root="/data/app/pkg/lib/arm64",
            scratch_dir="/data/user/0/pkg/cache/../escape",
            private_data_root="/data/user/0/pkg/cache",
            jobs=8,
            timeout_secs=1200,
            memory_budget_bytes=4 * 1024 * 1024 * 1024,
            env_keys=["LD_PRELOAD"],
        )
        self.assertTrue(any(v.startswith("wx:") for v in violations))
        self.assertTrue(any(v.startswith("isolation:") for v in violations))
        self.assertTrue(any(v.startswith("resource:") for v in violations))
        self.assertTrue(any(v.startswith("env:") for v in violations))


    def test_rejects_duplicate_slash_case_root_bool_and_env_prefixes(self) -> None:
        violations = audit.audit_spec(
            binary_path="//sdcard/Download/cc",
            read_only_bin_root="/data/app/pkg/lib/arm64",
            scratch_dir="/SDCARD/tmp",
            private_data_root="/data/user/0/pkg/cache",
            jobs=True,
            timeout_secs=60,
            memory_budget_bytes=1024,
            env_keys=["LD_CONFIG_PATH", "DYLD_LIBRARY_PATH"],
        )
        self.assertTrue(any("binary_path on writable shared storage" in v for v in violations))
        self.assertTrue(any("scratch_dir on writable shared storage" in v for v in violations))
        self.assertTrue(any("jobs out of bounds" in v for v in violations))
        self.assertTrue(any("LD_CONFIG_PATH" in v for v in violations))
        self.assertTrue(any("DYLD_LIBRARY_PATH" in v for v in violations))

        eq_violations = audit.audit_spec(
            binary_path="/data/app/pkg/lib/arm64",
            read_only_bin_root="/data/app/pkg/lib/arm64",
            scratch_dir="/data/user/0/pkg/cache",
            private_data_root="/data/user/0/pkg/cache",
            jobs=2,
            timeout_secs=60,
            memory_budget_bytes=1024,
            env_keys=[],
        )
        self.assertTrue(any("binary_path outside" in v for v in eq_violations))
        self.assertTrue(any("scratch_dir outside" in v for v in eq_violations))


if __name__ == "__main__":
    unittest.main()
