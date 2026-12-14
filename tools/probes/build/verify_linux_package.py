#!/usr/bin/env python3
"""Strict, non-executing verifier for the Linux synthetic package tar."""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import stat
import sys
from pathlib import Path

BLOCK = 512
MAX_ARCHIVE = 128 * 1024 * 1024
MAX_MANIFEST = 256
MAX_PROBE = 64 * 1024 * 1024
MANIFEST_NAME = "artifact.manifest"
PROBE_NAME = "probe"
MANIFEST_RE = re.compile(
    rb"format_version=1\nfixture_id=oot-build-probe\.synthetic-c\.v1\n"
    rb"executable_size=(0|[1-9][0-9]{0,9})\nsha256=([0-9a-f]{64})\n\Z"
)


class PackageError(ValueError):
    """The supplied archive does not match the authored package format."""


def _octal(field: bytes, label: str) -> int:
    """Decode a NUL/space-padded USTAR octal header field, rejecting base-256 extensions."""
    # USTAR numbers are NUL/space padded octal. Base-256 numbers are forbidden.
    if not field or field[0] & 0x80:
        raise PackageError(f"invalid {label} encoding")
    text = field.strip(b"\0 ")
    if not text:
        return 0
    if not re.fullmatch(rb"[0-7]+", text):
        raise PackageError(f"invalid {label} encoding")
    return int(text, 8)


def _header_name(header: bytes) -> str:
    """Decode a plain ASCII USTAR member name, rejecting prefixes and trailing non-NUL bytes."""
    raw_name = header[0:100]
    raw_prefix = header[345:500]
    name = raw_name.split(b"\0", 1)[0]
    prefix = raw_prefix.split(b"\0", 1)[0]
    if b"\0" in raw_name and raw_name[raw_name.index(0) :].strip(b"\0"):
        raise PackageError("noncanonical bytes follow the member name")
    if b"\0" in raw_prefix and raw_prefix[raw_prefix.index(0) :].strip(b"\0"):
        raise PackageError("noncanonical bytes follow the USTAR prefix")
    if prefix:
        raise PackageError("USTAR prefixes are not allowed")
    try:
        return name.decode("ascii")
    except UnicodeDecodeError as exc:
        raise PackageError("member names must be ASCII") from exc


def _parse_member(data: bytes, offset: int) -> tuple[str, bytes, int]:
    """Parse and strictly validate one USTAR regular-file member starting at `offset`."""
    header = data[offset : offset + BLOCK]
    if len(header) != BLOCK:
        raise PackageError("truncated tar header")
    if header == bytes(BLOCK):
        raise PackageError("unexpected tar end marker")
    kind = header[156:157]
    if kind not in (b"\0", b"0"):
        raise PackageError("only regular files are allowed; metadata and links are forbidden")
    if header[257:263] != b"ustar\0" or header[263:265] != b"00":
        raise PackageError("only plain USTAR headers are allowed")
    stored_sum = _octal(header[148:156], "header checksum")
    computed_sum = sum(header[:148]) + (8 * 32) + sum(header[156:])
    if stored_sum != computed_sum:
        raise PackageError("tar header checksum mismatch")
    name = _header_name(header)
    size = _octal(header[124:136], "member size")
    mode = _octal(header[100:108], "member mode")
    uid = _octal(header[108:116], "uid")
    gid = _octal(header[116:124], "gid")
    mtime = _octal(header[136:148], "mtime")
    if uid != 0 or gid != 0 or mtime != 0:
        raise PackageError("uid, gid, and mtime must be zero")
    if header[157:257].strip(b"\0") or header[265:329].strip(b"\0"):
        raise PackageError("owner names and link targets are forbidden")
    if any(header[329:345]):
        raise PackageError("device metadata is forbidden")
    if any(header[500:512]):
        raise PackageError("nonzero reserved header bytes are forbidden")
    if name not in (MANIFEST_NAME, PROBE_NAME):
        raise PackageError(f"unexpected member name: {name!r}")
    expected_mode = 0o644 if name == MANIFEST_NAME else 0o755
    limit = MAX_MANIFEST if name == MANIFEST_NAME else MAX_PROBE
    if mode != expected_mode:
        raise PackageError(f"unexpected mode for {name}")
    if size > limit:
        raise PackageError(f"{name} exceeds its size limit")
    start = offset + BLOCK
    end = start + size
    padded_end = start + ((size + BLOCK - 1) // BLOCK) * BLOCK
    if end > len(data) or padded_end > len(data):
        raise PackageError(f"truncated member: {name}")
    if any(data[end:padded_end]):
        raise PackageError(f"nonzero padding for {name}")
    return name, data[start:end], padded_end


def verify_bytes(data: bytes) -> dict[str, bytes]:
    """Validate the physical tar stream and artifact manifest without executing it."""
    if len(data) > MAX_ARCHIVE:
        raise PackageError("archive exceeds its size limit")
    if len(data) < 4 * BLOCK or len(data) % BLOCK:
        raise PackageError("archive has an invalid or truncated tar length")
    members: dict[str, bytes] = {}
    offset = 0
    for _ in range(2):
        name, payload, offset = _parse_member(data, offset)
        if name in members:
            raise PackageError(f"duplicate member: {name}")
        members[name] = payload
    if set(members) != {MANIFEST_NAME, PROBE_NAME}:
        raise PackageError("archive must contain exactly artifact.manifest and probe")
    if data[offset : offset + 2 * BLOCK] != bytes(2 * BLOCK) or offset + 2 * BLOCK != len(data):
        raise PackageError("archive must end with exactly two zero blocks")
    manifest = members[MANIFEST_NAME]
    if len(manifest) > MAX_MANIFEST:
        raise PackageError("manifest exceeds its size limit")
    match = MANIFEST_RE.fullmatch(manifest)
    if not match:
        raise PackageError("manifest does not match the exact v1 format")
    executable = members[PROBE_NAME]
    if not executable:
        raise PackageError("probe must not be empty")
    expected_size = int(match.group(1))
    if len(executable) != expected_size:
        raise PackageError("executable size does not match manifest")
    if hashlib.sha256(executable).hexdigest().encode("ascii") != match.group(2):
        raise PackageError("executable SHA-256 does not match manifest")
    return members


def verify_file(path: Path) -> dict[str, bytes]:
    """Open `path` without following symlinks, enforce regular-file and size bounds, and verify its tar bytes."""
    try:
        # Refuse symlinks (O_NOFOLLOW) and non-blocking special files before reading bounded bytes.
        flags = os.O_RDONLY | os.O_NONBLOCK | getattr(os, "O_NOFOLLOW", 0)
        descriptor = os.open(path, flags)
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode):
            os.close(descriptor)
            raise PackageError("archive path must be a regular file")
        if metadata.st_size > MAX_ARCHIVE:
            os.close(descriptor)
            raise PackageError("archive exceeds its size limit")
        with os.fdopen(descriptor, "rb") as stream:
            raw = stream.read(MAX_ARCHIVE + 1)
        return verify_bytes(raw)
    except OSError as exc:
        raise PackageError(f"cannot read archive: {exc.strerror or exc}") from exc


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint verifying a Linux synthetic smoke archive without executing its contents."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    args = parser.parse_args(argv)
    try:
        verify_file(args.archive)
    except PackageError as exc:
        print(f"Linux package rejected: {exc}", file=sys.stderr)
        return 1
    print(f"Linux synthetic package verified: {args.archive}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
