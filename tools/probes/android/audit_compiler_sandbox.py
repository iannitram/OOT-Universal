"""Static audit probe for Android on-device compiler sandbox invariants (Wave 37)."""

from __future__ import annotations

import pathlib
from collections.abc import Iterable

FORBIDDEN_ENV_KEYS = (
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
)

WRITABLE_SHARED_PREFIXES = (
    "/sdcard",
    "/storage/emulated",
    "/mnt/sdcard",
    "/data/local/tmp",
)


def audit_spec(
    *,
    binary_path: str,
    read_only_bin_root: str,
    scratch_dir: str,
    private_data_root: str,
    jobs: int,
    timeout_secs: int,
    memory_budget_bytes: int,
    env_keys: Iterable[str] = (),
) -> list[str]:
    """Returns a list of violation strings (empty when compliant)."""
    violations: list[str] = []

    if any(binary_path.startswith(p) for p in WRITABLE_SHARED_PREFIXES):
        violations.append("wx: binary_path on writable shared storage")
    if ".." in pathlib.PurePosixPath(binary_path).parts or not binary_path.startswith(
        read_only_bin_root.rstrip("/") + "/"
    ):
        violations.append("wx: binary_path outside read_only_bin_root")

    if any(scratch_dir.startswith(p) for p in WRITABLE_SHARED_PREFIXES):
        violations.append("isolation: scratch_dir on writable shared storage")
    if ".." in pathlib.PurePosixPath(scratch_dir).parts or not scratch_dir.startswith(
        private_data_root.rstrip("/") + "/"
    ):
        violations.append("isolation: scratch_dir outside private_data_root")

    if not (1 <= jobs <= 4):
        violations.append("resource: jobs out of bounds (1..=4)")
    if not (1 <= timeout_secs <= 600):
        violations.append("resource: timeout_secs out of bounds (1..=600)")
    if not (1 <= memory_budget_bytes <= 2 * 1024 * 1024 * 1024):
        violations.append("resource: memory_budget_bytes out of bounds")

    for key in env_keys:
        if key in FORBIDDEN_ENV_KEYS:
            violations.append(f"env: forbidden variable {key}")

    return violations
