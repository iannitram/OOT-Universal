"""Static audit probe for Android on-device compiler sandbox invariants (Wave 37)."""

from __future__ import annotations

from collections.abc import Iterable

FORBIDDEN_ENV_KEYS = (
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
)

FORBIDDEN_ENV_PREFIXES = ("LD_", "DYLD_")

WRITABLE_SHARED_PREFIXES: tuple[tuple[str, ...], ...] = (
    ("sdcard",),
    ("storage", "emulated"),
    ("mnt", "sdcard"),
    ("data", "local", "tmp"),
)


def _parse_posix_abs_segments(path: str) -> tuple[str, ...] | None:
    if (
        not isinstance(path, str)
        or not path.startswith("/")
        or "\\" in path
        or any(ch in path for ch in ("\x00", "\r", "\n"))
    ):
        return None
    segs: list[str] = []
    for seg in path.split("/")[1:]:
        if seg == "":
            continue
        if seg in (".", ".."):
            return None
        segs.append(seg)
    if not segs:
        return None
    return tuple(segs)


def _is_writable_shared_storage(path: str) -> bool:
    segs = _parse_posix_abs_segments(path)
    if segs is None:
        return False
    lower = tuple(s.lower() for s in segs)
    return any(lower[: len(prefix)] == prefix for prefix in WRITABLE_SHARED_PREFIXES)


def _is_strict_subpath(child: str, parent: str) -> bool:
    child_segs = _parse_posix_abs_segments(child)
    parent_segs = _parse_posix_abs_segments(parent)
    if child_segs is None or parent_segs is None:
        return False
    return (
        len(child_segs) > len(parent_segs)
        and child_segs[: len(parent_segs)] == parent_segs
    )


def _is_strict_int(val: object) -> bool:
    return type(val) is int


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

    if _is_writable_shared_storage(binary_path):
        violations.append("wx: binary_path on writable shared storage")
    if not _is_strict_subpath(binary_path, read_only_bin_root):
        violations.append("wx: binary_path outside read_only_bin_root")

    if _is_writable_shared_storage(scratch_dir):
        violations.append("isolation: scratch_dir on writable shared storage")
    if not _is_strict_subpath(scratch_dir, private_data_root):
        violations.append("isolation: scratch_dir outside private_data_root")

    if not _is_strict_int(jobs) or not (1 <= jobs <= 4):
        violations.append("resource: jobs out of bounds (1..=4)")
    if not _is_strict_int(timeout_secs) or not (1 <= timeout_secs <= 600):
        violations.append("resource: timeout_secs out of bounds (1..=600)")
    if not _is_strict_int(memory_budget_bytes) or not (
        1 <= memory_budget_bytes <= 2 * 1024 * 1024 * 1024
    ):
        violations.append("resource: memory_budget_bytes out of bounds")

    for key in env_keys:
        if key in FORBIDDEN_ENV_KEYS or key.startswith(FORBIDDEN_ENV_PREFIXES):
            violations.append(f"env: forbidden variable {key}")

    return violations
