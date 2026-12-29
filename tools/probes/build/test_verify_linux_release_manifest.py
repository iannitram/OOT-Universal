"""Unit tests for the M10/R28 Linux application release manifest verifier."""

from __future__ import annotations

import hashlib
import io
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

try:
    from . import verify_linux_release_manifest as verifier
except ImportError:  # Direct unittest invocation from this directory.
    import verify_linux_release_manifest as verifier


SAMPLE_MANIFEST = (
    b"format_version=1\n"
    b"package_id=oot-universal.linux-app.v1\n"
    b"app_version=0.1.0\n"
    b"r28_note=relink_vk.so compiled on device; not shipped prebuilt (provisional R28)\n"
)
SAMPLE_NOTICE = b"OOT-Universal third-party notices\n"
SAMPLE_BIN = b"\x7fELFsynthetic-launcher\n"
SAMPLE_PNG = b"\x89PNG\r\n\x1a\nsynthetic-icon"


def make_tar(entries: list[tuple[tarfile.TarInfo, bytes]]) -> bytes:
    """Build a deterministic USTAR byte stream matching oot-package layout."""
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for info, payload in entries:
            info.size = len(payload)
            archive.addfile(info, io.BytesIO(payload))
    end = (
        sum(512 + ((len(payload) + 511) // 512) * 512 for _, payload in entries) + 1024
    )
    return stream.getvalue()[:end]


def regular(
    name: str, payload: bytes, *, mode: int | None = None
) -> tuple[tarfile.TarInfo, bytes]:
    """Create a canonical zero-metadata USTAR regular-file entry."""
    info = tarfile.TarInfo(name)
    default_mode = 0o755 if name.startswith("bin/") else 0o644
    info.mode = mode if mode is not None else default_mode
    info.uid = 0
    info.gid = 0
    info.mtime = 0
    info.uname = ""
    info.gname = ""
    return info, payload


def valid_minimal_entries() -> list[tuple[tarfile.TarInfo, bytes]]:
    """Return the minimal required Linux application package entries."""
    return [
        regular("package.manifest", SAMPLE_MANIFEST),
        regular("bin/oot-universal", SAMPLE_BIN),
        regular("licenses/NOTICE.txt", SAMPLE_NOTICE),
    ]


class ReleaseManifestVerifierTests(unittest.TestCase):
    def test_accepts_minimal_and_full_allowlisted_archives(self) -> None:
        members = verifier.verify_archive_bytes(make_tar(valid_minimal_entries()))
        self.assertEqual(
            [m.path for m in members],
            ["bin/oot-universal", "licenses/NOTICE.txt", "package.manifest"],
        )
        self.assertEqual(members[0].sha256, hashlib.sha256(SAMPLE_BIN).hexdigest())

        full_entries = [
            *valid_minimal_entries(),
            regular("bin/oot-install", SAMPLE_BIN),
            regular("bin/oot-launcher-ui", SAMPLE_BIN),
            regular("bin/oot-steam", SAMPLE_BIN),
            regular("icons/hicolor/48x48/apps/oot-universal.png", SAMPLE_PNG),
            regular("icons/hicolor/128x128/apps/oot-universal.png", SAMPLE_PNG),
            regular("icons/hicolor/256x256/apps/oot-universal.png", SAMPLE_PNG),
        ]
        full_members = verifier.verify_archive_bytes(make_tar(full_entries))
        self.assertEqual(len(full_members), 9)
        rendered = verifier.format_release_manifest(full_members)
        self.assertIn("0755", rendered)
        self.assertIn("bin/oot-universal", rendered)
        self.assertIn("licenses/NOTICE.txt", rendered)

    def test_rejects_missing_required_members(self) -> None:
        for omitted in ("package.manifest", "bin/oot-universal", "licenses/NOTICE.txt"):
            with self.subTest(omitted=omitted):
                entries = [e for e in valid_minimal_entries() if e[0].name != omitted]
                with self.assertRaisesRegex(
                    verifier.ReleaseManifestError, "missing required"
                ):
                    verifier.verify_archive_bytes(make_tar(entries))

    def test_rejects_r28_prebuilt_runtime_and_renderer_contraband(self) -> None:
        for bad_path in (
            "bin/relink_vk.so",
            "lib/RELINK_VK.SO",
            "bin/relink",
            "bin/relink-game",
            "bin/relink-game.exe",
            "bin/relink_vk.dll",
            "bin/relink_metal.dylib",
            "lib/librelink_game.so",
            "lib/librelink_vk.so",
            "bin/oot_game.dll",
            "data/image.bin",
        ):
            with self.subTest(bad_path=bad_path):
                entries = [
                    *valid_minimal_entries(),
                    regular(bad_path, SAMPLE_BIN, mode=0o755),
                ]
                with self.assertRaisesRegex(
                    verifier.ReleaseManifestError, "R28 contraband"
                ):
                    verifier.verify_archive_bytes(make_tar(entries))

    def test_rejects_m10_game_and_save_material(self) -> None:
        for bad_path in (
            "data/game.nup",
            "data/copy.NSP",
            "data/dump.xci",
            "data/part.nca",
            "exefs/main.nso",
            "exefs/main.npdm",
            "romfs/assets.romfs",
            "roms/oot.z64",
            "saves/slot0.sav",
        ):
            with self.subTest(bad_path=bad_path):
                entries = [
                    *valid_minimal_entries(),
                    regular(bad_path, b"forbidden", mode=0o644),
                ]
                with self.assertRaisesRegex(
                    verifier.ReleaseManifestError, "M10 contraband"
                ):
                    verifier.verify_archive_bytes(make_tar(entries))

    def test_rejects_unlisted_member_wrong_mode_and_links(self) -> None:
        extra = [*valid_minimal_entries(), regular("bin/extra-tool", SAMPLE_BIN)]
        with self.assertRaisesRegex(
            verifier.ReleaseManifestError, "unlisted release member"
        ):
            verifier.verify_archive_bytes(make_tar(extra))

        bad_mode = [
            regular("package.manifest", SAMPLE_MANIFEST),
            regular("bin/oot-universal", SAMPLE_BIN, mode=0o644),
            regular("licenses/NOTICE.txt", SAMPLE_NOTICE),
        ]
        with self.assertRaisesRegex(verifier.ReleaseManifestError, "unexpected mode"):
            verifier.verify_archive_bytes(make_tar(bad_mode))

        link = tarfile.TarInfo("bin/oot-install")
        link.type = tarfile.SYMTYPE
        link.linkname = "oot-universal"
        with self.assertRaisesRegex(
            verifier.ReleaseManifestError, "only regular files"
        ):
            verifier.verify_archive_bytes(
                make_tar([*valid_minimal_entries(), (link, b"")])
            )

    def test_rejects_traversal_nonzero_metadata_and_host_path_leak(self) -> None:
        for bad_name in (
            "../bin/oot-universal",
            "/bin/oot-universal",
            "./bin/oot-universal",
        ):
            with (
                self.subTest(bad_name=bad_name),
                self.assertRaises(verifier.ReleaseManifestError),
            ):
                verifier.validate_member_path(bad_name)

        info, payload = regular("bin/oot-universal", SAMPLE_BIN)
        info.uid = 1000
        with self.assertRaisesRegex(
            verifier.ReleaseManifestError, "uid, gid, and mtime"
        ):
            verifier.verify_archive_bytes(
                make_tar(
                    [
                        regular("package.manifest", SAMPLE_MANIFEST),
                        (info, payload),
                        regular("licenses/NOTICE.txt", SAMPLE_NOTICE),
                    ]
                )
            )

        leaked_manifest = SAMPLE_MANIFEST + b"source_path=/home/tester/build\n"
        with self.assertRaisesRegex(verifier.ReleaseManifestError, "host path leak"):
            verifier.verify_archive_bytes(
                make_tar(
                    [
                        regular("package.manifest", leaked_manifest),
                        regular("bin/oot-universal", SAMPLE_BIN),
                        regular("licenses/NOTICE.txt", SAMPLE_NOTICE),
                    ]
                )
            )

    def test_verify_file_list_and_cli_roundtrip(self) -> None:
        clean = verifier.verify_file_list(
            [
                "package.manifest",
                "bin/oot-universal",
                "licenses/NOTICE.txt",
                "bin/oot-install",
            ]
        )
        self.assertEqual(
            clean,
            [
                "bin/oot-install",
                "bin/oot-universal",
                "licenses/NOTICE.txt",
                "package.manifest",
            ],
        )

        with self.assertRaisesRegex(verifier.ReleaseManifestError, "R28 contraband"):
            verifier.verify_file_list(
                [
                    "package.manifest",
                    "bin/oot-universal",
                    "licenses/NOTICE.txt",
                    "bin/relink_vk.so",
                ]
            )

        with tempfile.TemporaryDirectory() as temp:
            archive_path = Path(temp) / "release.tar"
            manifest_out = Path(temp) / "release-files.txt"
            archive_path.write_bytes(make_tar(valid_minimal_entries()))
            script = Path(verifier.__file__)
            proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(script),
                    "--archive",
                    str(archive_path),
                    "--emit-manifest",
                    str(manifest_out),
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("bin/oot-universal", proc.stdout)
            self.assertEqual(manifest_out.read_text(encoding="utf-8"), proc.stdout)

            bad_list = Path(temp) / "bad-files.txt"
            bad_list.write_text(
                "package.manifest\nbin/oot-universal\nlicenses/NOTICE.txt\ndata/game.nup\n",
                encoding="utf-8",
            )
            bad_proc = subprocess.run(
                [sys.executable, "-B", str(script), "--file-list", str(bad_list)],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(bad_proc.returncode, 1)
            self.assertIn("M10 contraband", bad_proc.stderr)


    def test_host_path_leak_regex_catches_windows_variants(self) -> None:
        for sample in (
            r"C:\Users\alice\build",
            "C:/Users/alice/build",
            r"\\?\C:\Users\alice\build",
            "//?/C:/Users/alice/build",
            "/home/alice/build",
        ):
            self.assertIsNotNone(verifier.HOST_PATH_LEAK_RE.search(sample), sample)


if __name__ == "__main__":
    unittest.main()
