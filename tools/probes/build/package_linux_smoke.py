#!/usr/bin/env python3
"""Build and publish the authored two-file Linux synthetic validation tar."""

from __future__ import annotations

import argparse
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

try:
    from .verify_linux_package import PackageError, verify_file
except ImportError:  # Direct script invocation from this directory.
    from verify_linux_package import PackageError, verify_file

ROOT = Path(__file__).resolve().parents[3]
ALLOWED = ("artifact.manifest", "probe")


def _regular_allowlist(generation: Path) -> dict[str, bytes]:
    """Read and validate the expected regular files in `generation`, returning only `ALLOWED` members."""
    entries = list(generation.iterdir())
    expected_generation = {*ALLOWED, "fixture.c"}
    if {entry.name for entry in entries} != expected_generation or len(entries) != len(expected_generation):
        raise RuntimeError("fresh generation does not have the expected fixture and verified outputs")
    generation_files: dict[str, bytes] = {}
    for name in expected_generation:
        path = generation / name
        if path.is_symlink() or not path.is_file():
            raise RuntimeError(f"generation member is not a regular file: {name}")
        generation_files[name] = path.read_bytes()
    if generation_files["fixture.c"] != (ROOT / "crates/build/fixtures/synthetic.c").read_bytes():
        raise RuntimeError("generation source differs from the authored synthetic fixture")
    # The source is checked as the known local fixture, then excluded from the package.
    return {name: generation_files[name] for name in ALLOWED}


def _tar_bytes(members: dict[str, bytes]) -> bytes:
    """Serialize `members` into a deterministic, root-owned USTAR tar archive ending at two zero blocks."""
    if tuple(members) != ALLOWED:
        raise RuntimeError("package stage does not match the exact allowlist order")
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name in ALLOWED:
            info = tarfile.TarInfo(name)
            info.size = len(members[name])
            info.mode = 0o644 if name == "artifact.manifest" else 0o755
            info.uid = info.gid = info.mtime = 0
            info.uname = info.gname = ""
            archive.addfile(info, io.BytesIO(members[name]))
    # Python's tarfile pads to a 10 KiB record; this format ends at the first
    # required pair of zero blocks to keep the physical representation fixed.
    end = 0
    for name in ALLOWED:
        size = len(members[name])
        end += 512 + ((size + 511) // 512) * 512
    end += 2 * 512
    return output.getvalue()[:end]


def _publish_new(output: Path, data: bytes) -> None:
    """Atomically write `data` to a new file at `output` via `mkstemp` + `os.link`, refusing overwrites."""
    output = output.absolute()
    if not output.parent.is_dir():
        raise RuntimeError("output parent directory must already exist")
    if os.path.lexists(output):
        raise FileExistsError(f"refusing to replace existing output: {output}")
    fd, temporary_name = tempfile.mkstemp(prefix=".oot-linux-package-", suffix=".tmp", dir=output.parent)
    temporary = Path(temporary_name)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        # A hard link publishes atomically and fails if another writer won.
        os.link(temporary, output)
    finally:
        temporary.unlink(missing_ok=True)


def _extract_verified_members(extracted: Path, members: dict[str, bytes]) -> None:
    """Exclusively write verified `members` into a private (`0700`) directory with fixed file modes."""
    extracted.mkdir(mode=0o700)
    for name, payload in members.items():
        destination = extracted / name
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        fd = os.open(destination, flags, 0o644 if name == "artifact.manifest" else 0o755)
        with os.fdopen(fd, "wb") as stream:
            stream.write(payload)


def _run(command: list[str], *, cwd: Path, env: dict[str, str] | None = None) -> None:
    """Run `command` in `cwd`, raising `subprocess.CalledProcessError` on non-zero exit."""
    # Execute without a shell and fail immediately if the build or verify step exits non-zero.
    subprocess.run(command, cwd=cwd, env=env, check=True)


def package(output: Path, *, clang: str | None = None) -> Path:
    """Build the synthetic smoke generation, verify and tar it, re-verify extraction, and publish `output`."""
    compiler = clang or shutil.which("clang")
    if not compiler:
        raise RuntimeError("clang is required for the authored native smoke build")
    compiler_path = str(Path(compiler).resolve(strict=True))
    output = output.absolute()
    with tempfile.TemporaryDirectory(prefix="oot-linux-package-") as scratch_name:
        scratch = Path(scratch_name)
        build_root = scratch / "build-output"
        _run(
            [
                "cargo", "+1.100.0", "run", "--locked", "--manifest-path",
                "crates/build/Cargo.toml", "--example", "smoke", "--", compiler_path,
                str(build_root),
            ],
            cwd=ROOT,
        )
        generations = sorted(build_root.glob("generation-*"))
        if len(generations) != 1 or not generations[0].is_dir():
            raise RuntimeError("expected exactly one fresh synthetic generation")
        generation = generations[0]
        _run(
            ["cargo", "+1.100.0", "run", "--locked", "--manifest-path",
             "crates/build/Cargo.toml", "--example", "verify", "--", str(generation)],
            cwd=ROOT,
        )
        members = _regular_allowlist(generation)
        archive_data = _tar_bytes(members)
        archive_path = scratch / "package.tar"
        archive_path.write_bytes(archive_data)
        # Read back the serialized archive through the same non-executing verifier
        # used for caller-supplied packages. Bind it to the local build before run.
        verified_members = verify_file(archive_path)
        if verified_members != members:
            raise RuntimeError("serialized package differs from the locally verified generation")

        extracted = scratch / "private-extraction"
        _extract_verified_members(extracted, verified_members)
        _run(
            ["cargo", "+1.100.0", "run", "--locked", "--manifest-path",
             "crates/build/Cargo.toml", "--example", "verify", "--", str(extracted)],
            cwd=ROOT,
        )
        clean_env = {"PATH": os.defpath, "LANG": "C", "LC_ALL": "C"}
        # Run the extracted probe in a scrubbed environment and check its exact stdout marker.
        result = subprocess.run(
            [str(extracted / "probe")], cwd=extracted, env=clean_env,
            check=True, capture_output=True, text=True,
        )
        if result.stdout != "synthetic-build-ok\n" or result.stderr:
            raise RuntimeError("verified local fixture returned unexpected output")
        _publish_new(output, archive_data)
    return output


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint building and publishing the Linux synthetic smoke package tar."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new tar path; existing paths are never replaced")
    parser.add_argument("--clang", help="clang executable to use (default: PATH lookup)")
    args = parser.parse_args(argv)
    try:
        result = package(args.output, clang=args.clang)
    except (OSError, RuntimeError, subprocess.CalledProcessError, PackageError) as exc:
        print(f"Linux synthetic package failed: {exc}", file=sys.stderr)
        return 1
    print(f"Linux synthetic package passed: {result}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
