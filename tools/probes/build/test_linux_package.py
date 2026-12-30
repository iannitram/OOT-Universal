"""Boundary and publication tests for the Linux synthetic package tools."""

from __future__ import annotations

import hashlib
import io
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

try:
    from . import package_linux_smoke as packager
    from .verify_linux_package import (
        MAX_ARCHIVE,
        PackageError,
        verify_bytes,
        verify_file,
    )
except ImportError:  # Direct unittest invocation from this directory.
    import package_linux_smoke as packager
    from verify_linux_package import (
        MAX_ARCHIVE,
        PackageError,
        verify_bytes,
        verify_file,
    )


PROBE = b"synthetic test executable bytes\n"
MANIFEST = (
    "format_version=1\nfixture_id=oot-build-probe.synthetic-c.v1\n"
    f"executable_size={len(PROBE)}\nsha256={hashlib.sha256(PROBE).hexdigest()}\n"
).encode()


def make_tar(entries: list[tuple[tarfile.TarInfo, bytes]]) -> bytes:
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for info, payload in entries:
            info.size = len(payload)
            archive.addfile(info, io.BytesIO(payload))
    end = sum(512 + ((len(payload) + 511) // 512) * 512 for _, payload in entries) + 1024
    return stream.getvalue()[:end]


def regular(name: str, payload: bytes, *, mode: int | None = None) -> tuple[tarfile.TarInfo, bytes]:
    info = tarfile.TarInfo(name)
    info.mode = mode if mode is not None else (0o644 if name == "artifact.manifest" else 0o755)
    info.uid = info.gid = info.mtime = 0
    info.uname = info.gname = ""
    return info, payload


def valid_tar() -> bytes:
    return make_tar([regular("artifact.manifest", MANIFEST), regular("probe", PROBE)])


class VerifierTests(unittest.TestCase):
    def assert_rejected(self, archive: bytes) -> None:
        with self.assertRaises(PackageError):
            verify_bytes(archive)

    def test_accepts_exact_authored_tar(self) -> None:
        self.assertEqual(verify_bytes(valid_tar()), {"artifact.manifest": MANIFEST, "probe": PROBE})

    def test_rejects_missing_extra_duplicate_and_case_changed_members(self) -> None:
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST)]))
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), regular("probe", PROBE), regular("extra", b"x")]))
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), regular("probe", PROBE), regular("probe", PROBE)]))
        self.assert_rejected(make_tar([regular("Artifact.manifest", MANIFEST), regular("probe", PROBE)]))

    def test_rejects_path_forms_and_links(self) -> None:
        for name in ("../probe", "/probe", "dir/probe", "./probe"):
            with self.subTest(name=name):
                self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), regular(name, PROBE)]))
        link = tarfile.TarInfo("probe")
        link.type = tarfile.SYMTYPE
        link.linkname = "artifact.manifest"
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), (link, b"")]))

    def test_rejects_pax_sparse_and_metadata(self) -> None:
        pax = make_tar([regular("artifact.manifest", MANIFEST), regular("probe", PROBE)])
        # A physical PAX extended header must not be hidden by tarfile's logical member view.
        header = bytearray(512)
        header[:8] = b"PaxHeader"
        header[156:157] = b"x"
        self.assert_rejected(bytes(header) + pax[512:])

        sparse = tarfile.TarInfo("probe")
        sparse.type = tarfile.GNUTYPE_SPARSE
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), (sparse, PROBE)]))

        uid = tarfile.TarInfo("probe")
        uid.uid = 501
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), (uid, PROBE)]))

    def test_rejects_size_bounds_truncation_and_bad_tar(self) -> None:
        oversized_manifest = b"x" * 257
        self.assert_rejected(make_tar([regular("artifact.manifest", oversized_manifest), regular("probe", PROBE)]))
        oversized_probe = b"x" * (64 * 1024 * 1024 + 1)
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), regular("probe", oversized_probe)]))
        self.assert_rejected(valid_tar()[:-512])
        self.assert_rejected(b"x" * (MAX_ARCHIVE + 1))
        corrupt_header = bytearray(valid_tar())
        corrupt_header[0] ^= 1
        self.assert_rejected(bytes(corrupt_header))

    def test_rejects_manifest_and_executable_digest_or_size_corruption(self) -> None:
        bad_hash = MANIFEST.replace(hashlib.sha256(PROBE).hexdigest().encode(), b"0" * 64)
        self.assert_rejected(make_tar([regular("artifact.manifest", bad_hash), regular("probe", PROBE)]))
        self.assert_rejected(make_tar([regular("artifact.manifest", MANIFEST), regular("probe", PROBE + b"x")]))
        damaged = bytearray(valid_tar())
        damaged[1024] ^= 1
        self.assert_rejected(bytes(damaged))

    def test_rejects_empty_probe_even_with_matching_manifest(self) -> None:
        empty_manifest = (
            "format_version=1\nfixture_id=oot-build-probe.synthetic-c.v1\n"
            f"executable_size=0\nsha256={hashlib.sha256(b'').hexdigest()}\n"
        ).encode()
        self.assert_rejected(make_tar([regular("artifact.manifest", empty_manifest), regular("probe", b"")]))

    def test_fifo_refusal_is_nonblocking(self) -> None:
        if not hasattr(os, "mkfifo"):
            self.skipTest("FIFO creation is unavailable")
        with tempfile.TemporaryDirectory() as temp:
            fifo = Path(temp) / "package.fifo"
            os.mkfifo(fifo)
            verifier = Path(packager.__file__).with_name("verify_linux_package.py")
            result = subprocess.run(
                [sys.executable, "-B", str(verifier), str(fifo)],
                check=False, capture_output=True, timeout=2,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"regular file", result.stderr)

    def test_refusal_does_not_create_output(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            scratch = Path(temp) / "scratch"
            scratch.mkdir()
            output = Path(temp) / "refused.tar"
            old_tempdir = tempfile.tempdir
            tempfile.tempdir = str(scratch)
            original_run = packager._run
            original_writer = packager._tar_bytes

            def local_generation(command: list[str], *, cwd: Path, env: dict[str, str] | None = None) -> None:
                if "smoke" not in command:
                    return
                root = Path(command[-1])
                generation = root / "generation-local"
                generation.mkdir(parents=True)
                probe = b"locally produced fixture bytes"
                manifest = (
                    "format_version=1\nfixture_id=oot-build-probe.synthetic-c.v1\n"
                    f"executable_size={len(probe)}\nsha256={hashlib.sha256(probe).hexdigest()}\n"
                ).encode()
                (generation / "fixture.c").write_bytes((packager.ROOT / "crates/build/fixtures/synthetic.c").read_bytes())
                (generation / "artifact.manifest").write_bytes(manifest)
                (generation / "probe").write_bytes(probe)

            try:
                fake_clang = Path(temp) / "fake-clang"
                fake_clang.write_bytes(b"")
                packager._run = local_generation
                packager._tar_bytes = lambda _members: b"invalid archive"
                with self.assertRaises(PackageError):
                    packager.package(output, clang=str(fake_clang))
            finally:
                packager._run = original_run
                packager._tar_bytes = original_writer
                tempfile.tempdir = old_tempdir
            self.assertFalse(output.exists())
            self.assertEqual(list(scratch.iterdir()), [])


class PublicationTests(unittest.TestCase):
    def test_no_clobber_and_temp_cleanup(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "package.tar"
            output.write_bytes(b"keep")
            with self.assertRaises(FileExistsError):
                packager._publish_new(output, valid_tar())
            self.assertEqual(output.read_bytes(), b"keep")
            self.assertEqual(list(Path(temp).iterdir()), [output])

    def test_no_clobber_broken_symlink(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "package.tar"
            output.symlink_to(Path(temp) / "absent-target")
            with self.assertRaises(FileExistsError):
                packager._publish_new(output, valid_tar())
            self.assertTrue(output.is_symlink())
            self.assertFalse(output.resolve().exists())
            self.assertEqual(len(list(Path(temp).iterdir())), 1)

    def test_publish_is_new_and_byte_exact(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "package.tar"
            data = valid_tar()
            packager._publish_new(output, data)
            self.assertEqual(output.read_bytes(), data)
            self.assertEqual(list(Path(temp).iterdir()), [output])

    def test_archive_bytes_are_deterministic(self) -> None:
        members = {"artifact.manifest": MANIFEST, "probe": PROBE}
        self.assertEqual(packager._tar_bytes(members), packager._tar_bytes(members))

    def test_private_extraction_uses_members_returned_from_archive_verification(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            archive_path = Path(temp) / "package.tar"
            archive_path.write_bytes(packager._tar_bytes({"artifact.manifest": MANIFEST, "probe": PROBE}))
            verified_members = verify_file(archive_path)
            extracted = Path(temp) / "extracted"
            packager._extract_verified_members(extracted, verified_members)
            self.assertEqual((extracted / "artifact.manifest").read_bytes(), verified_members["artifact.manifest"])
            self.assertEqual((extracted / "probe").read_bytes(), verified_members["probe"])

    def test_failed_build_cleans_private_workspace_and_publishes_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            scratch = Path(temp) / "scratch"
            scratch.mkdir()
            output = Path(temp) / "package.tar"
            previous_tmp = tempfile.tempdir
            tempfile.tempdir = str(scratch)
            try:
                original_run = packager._run

                def fail_run(*args: object, **kwargs: object) -> None:
                    raise RuntimeError("injected build failure")

                fake_clang = Path(temp) / "fake-clang"
                fake_clang.write_bytes(b"")
                packager._run = fail_run  # type: ignore[assignment]
                with self.assertRaisesRegex(RuntimeError, "injected build failure"):
                    packager.package(output, clang=str(fake_clang))
                self.assertFalse(output.exists())
                self.assertEqual(list(scratch.iterdir()), [])
                packager._run = original_run
            finally:
                tempfile.tempdir = previous_tmp


if __name__ == "__main__":
    unittest.main()
