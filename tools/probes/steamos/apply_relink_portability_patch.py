#!/usr/bin/env python3
"""Verify and apply the scoped Linux patch to the four pinned ReLink files."""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

MANIFEST = Path(__file__).with_name("patches.manifest")
HEX64 = re.compile(r"[0-9a-f]{64}")


def load_manifest(path: Path = MANIFEST) -> tuple[str, list[dict]]:
    """Read the pin and the ordered patch series (the file crates/build relink_source.rs also reads)."""
    pin = None
    patches: list[dict] = []
    saw_format = False
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        words = line.split()
        if not saw_format:
            if words != ["format", "oot-relink-patches.v1"]:
                raise ValueError("patch manifest: unknown format")
            saw_format = True
        elif words[0] == "pin" and len(words) == 2 and not patches and pin is None:
            pin = words[1]
        elif words[0] == "patch" and len(words) == 3 and pin and HEX64.fullmatch(words[2]):
            patches.append({"name": words[1], "sha256": words[2], "before": {}, "after": {}})
        elif words[0] in ("before", "after") and len(words) == 3 and patches and HEX64.fullmatch(words[2]):
            patches[-1][words[0]][words[1]] = words[2]
        else:
            raise ValueError(f"patch manifest: cannot read line: {line}")
    if not pin or not re.fullmatch(r"[0-9a-f]{40}", pin) or not patches:
        raise ValueError("patch manifest: missing pin or patches")
    for patch in patches:
        if "/" in patch["name"] or not patch["before"] or set(patch["before"]) != set(patch["after"]):
            raise ValueError("patch manifest: inconsistent patch entry")
    return pin, patches


PIN, PATCHES = load_manifest()
# Donor hashes: what each file must hash to in the unmodified pin (the first patch's "before").
DONOR_SHA256 = PATCHES[0]["before"]


def sha256(path: Path) -> str:
    """Compute the lowercase hexadecimal SHA-256 digest of `path` in 1 MiB chunks."""
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def revision(source: Path) -> str | None:
    """Return `HEAD` commit SHA if `source` is a git checkout, or `None` for plain directories."""
    if not (source / ".git").exists():
        return None
    # Query git directly rather than parsing `.git/HEAD` so worktrees and packed refs resolve accurately.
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
    """Verify `source` matches `PIN` (when a git repo) and all unmodified donor SHA-256 hashes."""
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


TOUCHED = sorted({path for patch in PATCHES for path in patch["before"]})


def stage_patch(source: Path, patch_dir: Path) -> tuple[tempfile.TemporaryDirectory[str], Path]:
    """Copy touched files to a temp dir, verify patch/before/after hashes, and apply onto isolated staging copies via `git apply`."""
    temporary = tempfile.TemporaryDirectory(prefix="oot-relink-portability-")
    staging = Path(temporary.name)
    try:
        for relative in TOUCHED:
            destination = staging / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source / relative, destination)

        for patch in PATCHES:
            name = patch["name"]
            patch_bytes = (patch_dir / name).read_bytes()
            if hashlib.sha256(patch_bytes).hexdigest() != patch["sha256"]:
                raise ValueError(f"patch file hash mismatch for {name}")
            for relative, expected in patch["before"].items():
                if sha256(staging / relative) != expected:
                    raise ValueError(f"{relative} does not match the expected hash before {name}")
            # Apply the verified patch onto the isolated temporary staging copies.
            result = subprocess.run(
                ["git", "apply", "-"],
                check=False,
                cwd=staging,
                input=patch_bytes,
                capture_output=True,
            )
            if result.returncode:
                detail = (result.stdout + result.stderr).decode("utf-8", "replace").strip()
                raise ValueError(f"the scoped patch {name} did not apply cleanly: {detail}")
            for relative, expected in patch["after"].items():
                if sha256(staging / relative) != expected:
                    raise ValueError(f"patched file hash mismatch for {relative}")
    except BaseException:
        temporary.cleanup()
        raise
    return temporary, staging


def apply_staged(source: Path, staging: Path) -> None:
    """Atomically replace the verified target files in `source` from `staging`, preserving file modes."""
    pending: list[tuple[Path, Path]] = []
    try:
        for relative in TOUCHED:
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
    """CLI entrypoint validating ReLink donor hashes and either checking or applying the portability patch."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="exact public ReLink source root")
    parser.add_argument("--apply", action="store_true", help="apply after all provenance and patch checks pass")
    args = parser.parse_args()

    source = args.source.resolve()
    patch_dir = Path(__file__).parent
    try:
        verify_donors(source)
        temporary, staging = stage_patch(source, patch_dir)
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
