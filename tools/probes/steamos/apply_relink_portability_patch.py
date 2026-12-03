#!/usr/bin/env python3
"""Verify and apply the scoped Linux patch to the four pinned ReLink files."""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

PIN = "16cba0845075868d211c63674156fa37401d852e"
DONOR_SHA256 = {
    "gpu/vk/vk_draw.cpp": "3e2d06fa69a3e84e3df506dc8f3dc14d251571d4ab5f47fa6f5951a2344e7b60",
    "gpu/vk/vk_main.cpp": "8e667cda81499caee7c7960c160324f9c05ee625414ab59b8db8dc3ce5645a3d",
    "host/posix/windows.h": "2338329423e777282e26001795953b8e170a55a7a24b62b4374854571a93a56e",
    "host/posix/gdi_posix.c": "c569157e80c50ddf82a9020f9fecb061ce6dea94f3037cc38e2fe118aed571d8",
}
PATCHED_SHA256 = {
    "gpu/vk/vk_draw.cpp": "64bdfdd1eb6f85f92913d89a860f5f69d9c958a23bc6e5204ff533a800df5767",
    "gpu/vk/vk_main.cpp": "12106419abb520526bf3f08cc52afdcc9d68482f7410a17ae062fb59eda9380e",
    "host/posix/windows.h": "48ba1ce028ef650c0a4321b795696fdd5cda23c4382e48e334ec579cf59fa0cb",
    "host/posix/gdi_posix.c": "48130e5b0a919c09e3cb1cd3ee2ab97c9724a321fb0d81a9ffcb78cba5a4c578",
}


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def revision(source: Path) -> str | None:
    if not (source / ".git").exists():
        return None
    result = subprocess.run(
        ["git", "-C", str(source), "rev-parse", "HEAD"],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode:
        raise ValueError("source repository revision could not be read")
    return result.stdout.strip()


def verify_donors(source: Path) -> None:
    source_revision = revision(source)
    if source_revision is not None and source_revision != PIN:
        raise ValueError("source checkout is not the selected public ReLink revision")

    mismatches = []
    for relative, expected in DONOR_SHA256.items():
        path = source / relative
        if not path.is_file():
            mismatches.append(f"{relative}: missing")
            continue
        actual = sha256(path)
        if actual != expected:
            mismatches.append(f"{relative}: expected {expected}, found {actual}")
    if mismatches:
        raise ValueError("pinned donor verification failed: " + "; ".join(mismatches))


def stage_patch(source: Path, patch_file: Path) -> tuple[tempfile.TemporaryDirectory[str], Path]:
    temporary = tempfile.TemporaryDirectory(prefix="oot-relink-portability-")
    staging = Path(temporary.name)
    for relative in DONOR_SHA256:
        destination = staging / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / relative, destination)

    with patch_file.open("rb") as stream:
        result = subprocess.run(
            ["git", "apply", "-"],
            check=False,
            cwd=staging,
            input=stream.read(),
            capture_output=True,
        )
    if result.returncode:
        temporary.cleanup()
        detail = (result.stdout + result.stderr).decode("utf-8", "replace").strip()
        raise ValueError(f"the scoped patch did not apply cleanly: {detail}")

    for relative, expected in PATCHED_SHA256.items():
        actual = sha256(staging / relative)
        if actual != expected:
            temporary.cleanup()
            raise ValueError(f"patched file hash mismatch for {relative}")
    return temporary, staging


def apply_staged(source: Path, staging: Path) -> None:
    pending: list[tuple[Path, Path]] = []
    try:
        for relative in DONOR_SHA256:
            destination = source / relative
            mode = stat.S_IMODE(destination.stat().st_mode)
            with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as stream:
                temporary = Path(stream.name)
                pending.append((temporary, destination))
                stream.write((staging / relative).read_bytes())
                stream.flush()
                os.fsync(stream.fileno())
            os.chmod(temporary, mode)
        for temporary, destination in pending:
            os.replace(temporary, destination)
    finally:
        for temporary, _ in pending:
            temporary.unlink(missing_ok=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="exact public ReLink source root")
    parser.add_argument("--apply", action="store_true", help="apply after all provenance and patch checks pass")
    args = parser.parse_args()

    source = args.source.resolve()
    patch_file = Path(__file__).with_name("relink-linux-portability.patch")
    try:
        verify_donors(source)
        temporary, staging = stage_patch(source, patch_file)
        try:
            if args.apply:
                apply_staged(source, staging)
                print(f"PASS: applied the reviewed patch to four verified files from ReLink {PIN}")
            else:
                print(f"PASS: verified four ReLink {PIN} donor hashes and patch applicability; no source changes made")
        finally:
            temporary.cleanup()
    except (OSError, ValueError) as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
