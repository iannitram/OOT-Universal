"""M10/R28 verifier and file-list emitter for Linux application release packages."""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import stat
import sys
from dataclasses import dataclass
from pathlib import Path

BLOCK = 512
MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
MAX_MANIFEST_BYTES = 16 * 1024
MAX_FILE_LIST_BYTES = 256 * 1024

MANIFEST_MEMBER = "package.manifest"
NOTICE_MEMBER = "licenses/NOTICE.txt"
LAUNCHER_MEMBER = "bin/oot-universal"

REQUIRED_MEMBERS = frozenset({MANIFEST_MEMBER, NOTICE_MEMBER, LAUNCHER_MEMBER})
OPTIONAL_MEMBERS = frozenset(
    {
        "bin/oot-launcher-ui",
        "bin/oot-steam",
        "bin/oot-install",
        "icons/hicolor/48x48/apps/oot-universal.png",
        "icons/hicolor/128x128/apps/oot-universal.png",
        "icons/hicolor/256x256/apps/oot-universal.png",
    }
)
ALLOWED_MEMBERS = REQUIRED_MEMBERS | OPTIONAL_MEMBERS

EXPECTED_MODES: dict[str, int] = {
    MANIFEST_MEMBER: 0o644,
    NOTICE_MEMBER: 0o644,
    LAUNCHER_MEMBER: 0o755,
    "bin/oot-launcher-ui": 0o755,
    "bin/oot-steam": 0o755,
    "bin/oot-install": 0o755,
    "icons/hicolor/48x48/apps/oot-universal.png": 0o644,
    "icons/hicolor/128x128/apps/oot-universal.png": 0o644,
    "icons/hicolor/256x256/apps/oot-universal.png": 0o644,
}

# R28: Prebuilt game or renderer binaries are never shipped in release packages.
FORBIDDEN_R28_BASENAMES = frozenset(
    {
        "relink",
        "relink-game",
        "relink-game.exe",
        "relink.exe",
        "relink_vk.so",
        "relink_vk.dll",
        "relink_vk.dylib",
        "relink_metal.dylib",
        "librelink_game.so",
        "librelink_vk.so",
        "oot_game.dll",
        "image.bin",
    }
)

# M10: Game ROM/container/save material is strictly forbidden in release artifacts.
FORBIDDEN_M10_EXTENSIONS = (
    ".nup",
    ".nsp",
    ".xci",
    ".nca",
    ".nso",
    ".npdm",
    ".romfs",
    ".z64",
    ".n64",
    ".v64",
    ".wad",
    ".sav",
    ".srm",
    ".eep",
)

HOST_PATH_LEAK_RE = re.compile(
    r"(?:^|[\s=:'\"])(?:/home/|/Users/|/root/|/tmp/|/var/folders/|(?:\\\\\?\\|//\?/)?[A-Za-z]:[\\/])"
)


class ReleaseManifestError(ValueError):
    """The staged Linux release archive or file list violates R28/M10 or allowlist rules."""


@dataclass(frozen=True)
class ReleaseMember:
    """Verified regular-file entry from a Linux application release archive."""

    path: str
    mode: int
    size: int
    sha256: str


def validate_member_path(path: str) -> None:
    """Reject traversal, R28 prebuilt runtime contraband, M10 game material, and unlisted paths."""
    if not path:
        raise ReleaseManifestError("empty member path is forbidden")
    try:
        path.encode("ascii")
    except UnicodeEncodeError as exc:
        raise ReleaseManifestError(
            f"non-ASCII member path is forbidden: {path!r}"
        ) from exc
    if "\0" in path or "\\" in path or path.startswith("/") or path.endswith("/"):
        raise ReleaseManifestError(f"unsafe or absolute member path rejected: {path!r}")
    segments = path.split("/")
    if any(seg in ("", ".", "..") for seg in segments):
        raise ReleaseManifestError(
            f"path traversal or empty segment rejected: {path!r}"
        )

    basename = segments[-1].lower()
    if basename in FORBIDDEN_R28_BASENAMES:
        raise ReleaseManifestError(
            f"R28 contraband rejected: forbidden prebuilt runtime/renderer binary `{path}`"
        )
    if any(basename.endswith(ext) for ext in FORBIDDEN_M10_EXTENSIONS):
        raise ReleaseManifestError(
            f"M10 contraband rejected: forbidden game or save material `{path}`"
        )
    if path not in ALLOWED_MEMBERS:
        raise ReleaseManifestError(f"unlisted release member rejected: `{path}`")


def _octal(field: bytes, label: str) -> int:
    """Decode a NUL/space-padded USTAR octal header field."""
    if not field or field[0] & 0x80:
        raise ReleaseManifestError(f"invalid {label} encoding")
    text = field.strip(b"\0 ")
    if not text:
        return 0
    if not re.fullmatch(rb"[0-7]+", text):
        raise ReleaseManifestError(f"invalid {label} encoding")
    return int(text, 8)


def _header_name(header: bytes) -> str:
    """Decode a plain ASCII USTAR member name without prefix extensions."""
    raw_name = header[0:100]
    raw_prefix = header[345:500]
    name = raw_name.split(b"\0", 1)[0]
    prefix = raw_prefix.split(b"\0", 1)[0]
    if b"\0" in raw_name and raw_name[raw_name.index(0) :].strip(b"\0"):
        raise ReleaseManifestError("noncanonical bytes follow member name")
    if b"\0" in raw_prefix and raw_prefix[raw_prefix.index(0) :].strip(b"\0"):
        raise ReleaseManifestError("noncanonical bytes follow USTAR prefix")
    if prefix:
        raise ReleaseManifestError("USTAR prefixes are not allowed")
    try:
        return name.decode("ascii")
    except UnicodeDecodeError as exc:
        raise ReleaseManifestError("member names must be ASCII") from exc


def _parse_ustar_member(data: bytes, offset: int) -> tuple[str, int, bytes, int]:
    """Parse and strictly validate one USTAR regular-file member at `offset`."""
    header = data[offset : offset + BLOCK]
    if len(header) != BLOCK:
        raise ReleaseManifestError("truncated tar header")
    kind = header[156:157]
    if kind not in (b"\0", b"0"):
        raise ReleaseManifestError(
            "only regular files are allowed; links and metadata are forbidden"
        )
    if header[257:263] != b"ustar\0" or header[263:265] != b"00":
        raise ReleaseManifestError("only plain USTAR headers are allowed")
    stored_sum = _octal(header[148:156], "header checksum")
    computed_sum = sum(header[:148]) + (8 * 32) + sum(header[156:])
    if stored_sum != computed_sum:
        raise ReleaseManifestError("tar header checksum mismatch")
    name = _header_name(header)
    size = _octal(header[124:136], "member size")
    mode = _octal(header[100:108], "member mode")
    uid = _octal(header[108:116], "uid")
    gid = _octal(header[116:124], "gid")
    mtime = _octal(header[136:148], "mtime")
    if uid != 0 or gid != 0 or mtime != 0:
        raise ReleaseManifestError("uid, gid, and mtime must be zero")
    if header[157:257].strip(b"\0") or header[265:329].strip(b"\0"):
        raise ReleaseManifestError("owner names and link targets are forbidden")
    if (
        _octal(header[329:337], "devmajor") != 0
        or _octal(header[337:345], "devminor") != 0
    ):
        raise ReleaseManifestError("device metadata is forbidden")
    if any(header[500:512]):
        raise ReleaseManifestError("nonzero reserved header bytes are forbidden")

    validate_member_path(name)
    expected_mode = EXPECTED_MODES[name]
    if mode != expected_mode:
        raise ReleaseManifestError(
            f"unexpected mode for `{name}`: expected {expected_mode:04o}, got {mode:04o}"
        )

    start = offset + BLOCK
    end = start + size
    padded_end = start + ((size + BLOCK - 1) // BLOCK) * BLOCK
    if end > len(data) or padded_end > len(data):
        raise ReleaseManifestError(f"truncated member: `{name}`")
    if any(data[end:padded_end]):
        raise ReleaseManifestError(f"nonzero padding for `{name}`")
    return name, mode, data[start:end], padded_end


def _check_manifest_host_paths(manifest_bytes: bytes) -> None:
    """Reject accidental host-path leaks in `package.manifest` (M10)."""
    if len(manifest_bytes) > MAX_MANIFEST_BYTES:
        raise ReleaseManifestError("package.manifest exceeds size limit")
    try:
        text = manifest_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ReleaseManifestError("package.manifest must be valid UTF-8") from exc
    for line in text.splitlines():
        if HOST_PATH_LEAK_RE.search(line):
            raise ReleaseManifestError(
                "M10 violation: host path leak detected in package.manifest"
            )


def verify_archive_bytes(data: bytes) -> list[ReleaseMember]:
    """Verify a Linux application USTAR archive against R28/M10 and allowlist rules."""
    if len(data) > MAX_ARCHIVE_BYTES:
        raise ReleaseManifestError("archive exceeds size limit")
    if len(data) < 4 * BLOCK or len(data) % BLOCK:
        raise ReleaseManifestError("archive has an invalid or truncated tar length")

    members: dict[str, ReleaseMember] = {}
    offset = 0
    manifest_payload: bytes | None = None

    while offset + 2 * BLOCK <= len(data):
        if data[offset : offset + BLOCK] == bytes(BLOCK):
            break
        name, mode, payload, next_offset = _parse_ustar_member(data, offset)
        if name in members:
            raise ReleaseManifestError(f"duplicate member: `{name}`")
        if not payload:
            raise ReleaseManifestError(f"empty member payload rejected: `{name}`")
        if name == MANIFEST_MEMBER:
            manifest_payload = payload
        members[name] = ReleaseMember(
            path=name,
            mode=mode,
            size=len(payload),
            sha256=hashlib.sha256(payload).hexdigest(),
        )
        offset = next_offset

    if data[offset : offset + 2 * BLOCK] != bytes(
        2 * BLOCK
    ) or offset + 2 * BLOCK != len(data):
        raise ReleaseManifestError("archive must end with exactly two zero blocks")

    missing = sorted(REQUIRED_MEMBERS - set(members))
    if missing:
        raise ReleaseManifestError(
            f"missing required release member(s): {', '.join(missing)}"
        )

    if manifest_payload is None:
        raise ReleaseManifestError(
            f"missing required release member(s): {MANIFEST_MEMBER}"
        )
    _check_manifest_host_paths(manifest_payload)

    return [members[key] for key in sorted(members)]


def verify_file_list(paths: list[str]) -> list[str]:
    """Validate a plain list of relative release file paths against R28/M10 and allowlist rules."""
    seen: set[str] = set()
    for raw in paths:
        path = raw.strip()
        if not path:
            continue
        validate_member_path(path)
        if path in seen:
            raise ReleaseManifestError(f"duplicate member in file list: `{path}`")
        seen.add(path)
    missing = sorted(REQUIRED_MEMBERS - seen)
    if missing:
        raise ReleaseManifestError(
            f"missing required release member(s): {', '.join(missing)}"
        )
    return sorted(seen)


def format_release_manifest(members: list[ReleaseMember]) -> str:
    """Format a deterministic M10 file-list manifest with mode, size, and SHA-256."""
    lines = ["# M10 Linux application release file list (verified R28/M10 clean)"]
    for member in members:
        lines.append(f"{member.mode:04o} {member.size} {member.sha256} {member.path}")
    return "\n".join(lines) + "\n"


def _read_regular_bounded(path: Path, max_bytes: int) -> bytes:
    """Read a regular file without following symlinks and enforce a strict byte bound."""
    try:
        flags = (
            os.O_RDONLY
            | getattr(os, "O_NONBLOCK", 0)
            | getattr(os, "O_NOFOLLOW", 0)
        )
        fd = os.open(path, flags)
        try:
            metadata = os.fstat(fd)
            if not stat.S_ISREG(metadata.st_mode):
                raise ReleaseManifestError("input path must be a regular file")
            if metadata.st_size > max_bytes:
                raise ReleaseManifestError("input file exceeds size limit")
        except BaseException:
            os.close(fd)
            raise
        with os.fdopen(fd, "rb") as stream:
            raw = stream.read(max_bytes + 1)
        if len(raw) > max_bytes:
            raise ReleaseManifestError("input file exceeds size limit")
        return raw
    except OSError as exc:
        raise ReleaseManifestError(
            f"cannot read input file: {exc.strerror or exc}"
        ) from exc


def _write_manifest_file(path: Path, rendered: str) -> None:
    """Write the verified manifest without following symlinks."""
    flags = (
        os.O_WRONLY
        | os.O_CREAT
        | os.O_TRUNC
        | getattr(os, "O_NOFOLLOW", 0)
    )
    try:
        fd = os.open(path, flags, 0o644)
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            stream.write(rendered)
    except OSError as exc:
        raise ReleaseManifestError(
            f"cannot write manifest file: {exc.strerror or exc}"
        ) from exc


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint for verifying Linux release archives or file lists and emitting M10 manifests."""
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument(
        "--archive", type=Path, help="Path to a Linux application USTAR .tar archive"
    )
    group.add_argument(
        "--file-list", type=Path, help="Path to a newline-delimited file list"
    )
    parser.add_argument(
        "--emit-manifest",
        type=Path,
        help="Optional output path to write the verified M10 release file list",
    )
    args = parser.parse_args(argv)

    try:
        if args.archive is not None:
            raw = _read_regular_bounded(args.archive, MAX_ARCHIVE_BYTES)
            members = verify_archive_bytes(raw)
            rendered = format_release_manifest(members)
        else:
            raw = _read_regular_bounded(args.file_list, MAX_FILE_LIST_BYTES)
            paths = verify_file_list(raw.decode("utf-8").splitlines())
            rendered = "\n".join(paths) + "\n"
        if args.emit_manifest is not None:
            _write_manifest_file(args.emit_manifest, rendered)
    except (ReleaseManifestError, UnicodeDecodeError) as exc:
        print(f"Linux release manifest rejected: {exc}", file=sys.stderr)
        return 1

    sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
