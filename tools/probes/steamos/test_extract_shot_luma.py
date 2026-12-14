import csv
import io
import os
import shutil
import struct
import tempfile
import threading
import unittest
import zlib
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

import extract_shot_luma as extractor


def write_gray_png(path, width, height, pixel):
    """Write an authored 8-bit grayscale PNG; pixel(x, y) returns 0-255."""
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    rows = b"".join(b"\x00" + bytes(pixel(x, y) for x in range(width)) for y in range(height))
    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def write_color_png(path, width, height, rgba, alpha=False):
    """Write an authored 8-bit RGB or RGBA PNG; rgba is a constant (r, g, b, a) tuple."""
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    pixel = bytes(rgba if alpha else rgba[:3])
    rows = (b"\x00" + pixel * width) * height
    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8,
                                                  6 if alpha else 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


class FakeRunner:
    """Returns luma by (file name, cropped) without running ffmpeg."""
    def __init__(self, table, default=None):
        self.table = table
        self.default = default

    def __call__(self, path, crop):
        if self.default is not None:
            return self.default
        return self.table[(Path(path).name, crop is not None)]


class ParseTests(unittest.TestCase):
    def test_parse_crop_accepts_w_h_x_y(self):
        self.assertEqual(extractor.parse_crop("16:8:4:2"), (16, 8, 4, 2))

    def test_parse_crop_rejects_bad_values(self):
        for bad in ("", "1:2:3", "0:8:0:0", "a:b:c:d", "8:8:-1:0", "8:8:0:0:0"):
            with self.assertRaises(ValueError, msg=bad):
                extractor.parse_crop(bad)

    def test_parse_yavg_reads_ffmpeg_metadata(self):
        text = "frame:0 pts:0 pts_time:0\nlavfi.signalstats.YAVG=37.25\n"
        self.assertEqual(extractor.parse_yavg(text), 37.25)

    def test_parse_yavg_refuses_missing_or_nonfinite(self):
        for text in ("", "lavfi.signalstats.YAVG=nan\n", "lavfi.signalstats.YAVG=-1\n",
                     "lavfi.signalstats.YAVG=300\n"):
            with self.assertRaises(ValueError, msg=text):
                extractor.parse_yavg(text)

    def test_count_flashes_counts_only_present_lines(self):
        log = "x\nvk: flash at present\nvk: flash at present 3\nvk: flash elsewhere\n"
        self.assertEqual(extractor.count_flashes(io.StringIO(log)), 2)


class ExtractTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def test_rows_follow_present_numbers_and_shot_spacing(self):
        names = ["vk_000612.png", "vk_000600.png", "vk_000606.png"]
        for name in names:
            (self.root / name).write_bytes(b"x")
        table = {}
        for index, name in enumerate(sorted(names)):
            table[(name, False)] = 10.0 + index
            table[(name, True)] = 50.0 + index
        rows = extractor.extract(self.root, (4, 4, 0, 0), shot_every=6, fps=60.0,
                                 runner=FakeRunner(table))
        self.assertEqual([row[0] for row in rows], [0, 1, 2])
        self.assertEqual([row[1] for row in rows], [0.0, 0.1, 0.2])
        self.assertEqual([row[2] for row in rows], [10.0, 11.0, 12.0])
        self.assertEqual([row[3] for row in rows], [50.0, 51.0, 52.0])

    def test_renderer_side_images_are_refused(self):
        # The renderer writes these beside the periodic shots (flash triplets, interpolation image).
        for extra in ("flash_700_a.png", "vk_000900_made.png", "white_801.png"):
            with self.subTest(extra=extra):
                for name in ("vk_000600.png", "vk_000601.png", extra):
                    (self.root / name).write_bytes(b"x")
                with self.assertRaises(ValueError) as caught:
                    extractor.extract(self.root, (4, 4, 0, 0), 1, 60.0, FakeRunner({}))
                self.assertIn(extra, str(caught.exception))
                for name in ("vk_000600.png", "vk_000601.png", extra):
                    (self.root / name).unlink()

    def test_gap_or_wrong_spacing_between_present_numbers_is_refused(self):
        for names, every in ((("vk_000600.png", "vk_000900.png"), 1),
                             (("vk_000600.png", "vk_000900.png"), 600),
                             (("vk_000300.png", "vk_000600.png", "vk_001200.png"), 300)):
            with self.subTest(names=names, every=every):
                for name in names:
                    (self.root / name).write_bytes(b"x")
                with self.assertRaises(ValueError):
                    extractor.extract(self.root, (4, 4, 0, 0), every, 60.0, FakeRunner({}))
                for name in names:
                    (self.root / name).unlink()

    def test_empty_directory_and_non_png_are_refused(self):
        with self.assertRaises(ValueError):
            extractor.extract(self.root, (4, 4, 0, 0), 1, 60.0, FakeRunner({}))
        (self.root / "notes.txt").write_text("x", encoding="utf-8")
        with self.assertRaises(ValueError):
            extractor.extract(self.root, (4, 4, 0, 0), 1, 60.0, FakeRunner({}))

    def test_too_many_or_oversized_files_are_refused(self):
        (self.root / "vk_000001.png").write_bytes(b"x" * 16)
        with self.assertRaises(ValueError):
            extractor.extract(self.root, (4, 4, 0, 0), 1, 60.0, FakeRunner({}), max_bytes=8)
        with self.assertRaises(ValueError):
            extractor.extract(self.root, (4, 4, 0, 0), 1, 60.0, FakeRunner({}), max_files=0)

    def test_write_csv_matches_comparator_header(self):
        out = self.root / "luma.csv"
        extractor.write_csv(out, [(0, 0.0, 10.0, 50.0), (1, 1 / 60, 10.5, 53.25)])
        text = out.read_text(encoding="utf-8")
        self.assertEqual(text.splitlines()[0], "frame,time_s,full_yavg,region_yavg")
        self.assertEqual(list(csv.reader(io.StringIO(text)))[2],
                         ["1", "0.0167", "10.5000", "53.2500"])

    def test_write_csv_refuses_existing_output(self):
        out = self.root / "luma.csv"
        out.write_text("keep", encoding="utf-8")
        with self.assertRaises(ValueError):
            extractor.write_csv(out, [(0, 0.0, 1.0, 1.0)])
        self.assertEqual(out.read_text(encoding="utf-8"), "keep")

    def test_write_csv_failure_leaves_no_partial_file(self):
        out = self.root / "luma.csv"
        patched = mock.patch.object(extractor.csv, "writer", side_effect=OSError("disk full"))
        with patched, self.assertRaises(ValueError):
            extractor.write_csv(out, [(0, 0.0, 1.0, 1.0)])
        self.assertEqual(list(self.root.iterdir()), [])
        extractor.write_csv(out, [(0, 0.0, 1.0, 1.0)])
        self.assertTrue(out.exists())

    @unittest.skipUnless(os.path.exists("/dev/zero"), "needs a Unix character device")
    def test_read_flash_count_refuses_non_regular_log(self):
        with self.assertRaises(ValueError):
            extractor.read_flash_count("/dev/zero")

    @unittest.skipUnless(hasattr(os, "mkfifo"), "needs named pipes")
    def test_read_flash_count_refuses_fifo_without_blocking(self):
        fifo = self.root / "r.log"
        os.mkfifo(fifo)
        outcome = []

        def attempt():
            try:
                extractor.read_flash_count(fifo)
                outcome.append("read")
            except ValueError:
                outcome.append("refused")

        worker = threading.Thread(target=attempt, daemon=True)
        worker.start()
        worker.join(5)
        hung = worker.is_alive()
        if hung:  # release the blocked open() so the thread can end
            os.close(os.open(fifo, os.O_WRONLY))
            worker.join(5)
        self.assertFalse(hung, "read_flash_count blocked opening a FIFO")
        self.assertEqual(outcome, ["refused"])

    def test_read_flash_count_caps_bytes_actually_read(self):
        log = self.root / "r.log"
        log.write_text("vk: flash at present\n" * 10, encoding="utf-8")
        with mock.patch.object(extractor, "MAX_LOG_BYTES", 50), self.assertRaises(ValueError):
            extractor.read_flash_count(log)
        self.assertEqual(extractor.read_flash_count(log), 10)

    def test_cli_refuses_without_writing_on_error(self):
        out = self.root / "luma.csv"
        with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
            code = extractor.main(["--shots", str(self.root / "missing"), "--crop", "4:4:0:0",
                                   "--output", str(out)])
        self.assertEqual(code, 1)
        self.assertFalse(out.exists())


def renderer_shot_names(presents, shot_every, shot_from, shot_to):
    """File names the pinned renderer writes: its gate is every Nth present or the FROM..TO window."""
    return [f"vk_{present:06d}.png" for present in range(1, presents + 1)
            if present % shot_every == 0 or shot_from <= present <= shot_to]


class RendererLayoutTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def _make(self, names):
        for name in names:
            (self.root / name).write_bytes(b"x")

    def test_window_with_huge_shot_every_is_one_contiguous_run(self):
        self._make(renderer_shot_names(3000, 1_000_000, 1000, 1060))
        rows = extractor.extract(self.root, (4, 4, 0, 0), 1, 60.0, FakeRunner({}, default=1.0))
        self.assertEqual(len(rows), 61)

    def test_default_shot_every_beside_a_window_is_refused(self):
        self._make(renderer_shot_names(3000, 300, 1000, 1060))
        for every in (1, 300):
            with self.subTest(every=every), self.assertRaises(ValueError):
                extractor.extract(self.root, (4, 4, 0, 0), every, 60.0, FakeRunner({}, default=1.0))

    def test_only_the_ffmpeg_class_is_skipped_without_ffmpeg(self):
        import importlib.util
        from unittest import mock

        spec = importlib.util.spec_from_file_location("shot_luma_no_ffmpeg", __file__)
        module = importlib.util.module_from_spec(spec)
        with mock.patch("shutil.which", return_value=None):
            spec.loader.exec_module(module)
        self.assertTrue(getattr(module.FfmpegTests, "__unittest_skip__", False))
        self.assertTrue(callable(module.renderer_shot_names))
        self.assertFalse(getattr(module.RendererLayoutTests, "__unittest_skip__", False))
        for name in ("test_window_with_huge_shot_every_is_one_contiguous_run",
                     "test_default_shot_every_beside_a_window_is_refused"):
            self.assertFalse(getattr(getattr(module.RendererLayoutTests, name), "__unittest_skip__", False))

    def test_documented_procedure_names_a_shot_every_beyond_the_run(self):
        doc = Path(__file__).resolve().parents[3] / "docs/validation/steamos-strobe-2026-12-09.md"
        text = " ".join(doc.read_text(encoding="utf-8").split())
        self.assertNotIn("the every-frame setting", text)
        self.assertIn("RX_VK_SHOT_EVERY larger than the last present", text)
        self.assertIn("RX_VK_SHOT_FROM", text)
        self.assertIn("RX_VK_SHOT_TO", text)
        self.assertIn("--shot-every 1", text)


@unittest.skipUnless(shutil.which("ffmpeg"), "ffmpeg not installed")
class FfmpegTests(unittest.TestCase):
    def test_real_signalstats_on_authored_pngs(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            # Left half 40, right half 200; the crop covers only the right half.
            write_gray_png(root / "vk_000001.png", 16, 16, lambda x, y: 40 if x < 8 else 200)
            write_gray_png(root / "vk_000002.png", 16, 16, lambda x, y: 100)
            rows = extractor.extract(root, (8, 16, 8, 0), 1, 60.0)
            self.assertAlmostEqual(rows[0][2], 120.0, delta=3.0)
            self.assertAlmostEqual(rows[0][3], 200.0, delta=3.0)
            self.assertAlmostEqual(rows[1][2], 100.0, delta=3.0)
            self.assertAlmostEqual(rows[1][3], 100.0, delta=3.0)

    def test_crop_outside_the_shot_is_refused_not_clamped(self):
        with tempfile.TemporaryDirectory() as name:
            shot = Path(name) / "s_0.png"
            write_gray_png(shot, 16, 16, lambda x, y: 40 if x < 8 else 200)
            self.assertAlmostEqual(extractor.ffmpeg_luma(shot, (8, 16, 0, 0)), 40.0, delta=3.0)
            self.assertAlmostEqual(extractor.ffmpeg_luma(shot, (8, 16, 8, 0)), 200.0, delta=3.0)
            for crop in ((8, 16, 100, 0), (8, 16, 9, 0), (8, 16, 0, 1), (32, 32, 0, 0)):
                with self.assertRaises(ValueError, msg=str(crop)):
                    extractor.ffmpeg_luma(shot, crop)
            (Path(name) / "bad.png").write_bytes(b"not a png at all, just text")
            with self.assertRaises(ValueError):
                extractor.ffmpeg_luma(Path(name) / "bad.png", (4, 4, 0, 0))
            self.assertAlmostEqual(extractor.ffmpeg_luma(shot, None), 120.0, delta=3.0)

    def test_rgb_and_rgba_shots_use_full_range_luma(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            write_color_png(root / "vk_000001.png", 16, 16, (0, 0, 0, 255))
            write_color_png(root / "vk_000002.png", 16, 16, (255, 255, 255, 255), alpha=True)
            write_color_png(root / "vk_000003.png", 16, 16, (128, 128, 128, 255))
            rows = extractor.extract(root, (8, 8, 0, 0), 1, 60.0)
            self.assertAlmostEqual(rows[0][2], 0.0, delta=1.0)
            self.assertAlmostEqual(rows[1][2], 255.0, delta=1.0)
            self.assertAlmostEqual(rows[1][3], 255.0, delta=1.0)
            self.assertAlmostEqual(rows[2][2], 128.0, delta=1.0)

    @unittest.skipIf(os.name == "nt", "file names with ':' are invalid on Windows")
    def test_protocol_looking_file_name_is_read_as_a_file(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            write_gray_png(root / "s_0.png", 16, 16, lambda x, y: 200)
            write_gray_png(root / "concat:s_0.png", 16, 16, lambda x, y: 10)
            previous = os.getcwd()
            os.chdir(root)
            try:
                value = extractor.ffmpeg_luma(Path("concat:s_0.png"), None)
            finally:
                os.chdir(previous)
            self.assertEqual(round(value), 10)


class CommandTests(unittest.TestCase):
    def test_png_size_reads_ihdr_and_refuses_other_data(self):
        with tempfile.TemporaryDirectory() as name:
            shot = Path(name) / "a.png"
            write_gray_png(shot, 5, 3, lambda x, y: 1)
            self.assertEqual(extractor.png_size(shot), (5, 3))
            shot.write_bytes(b"x" * 40)
            with self.assertRaises(ValueError):
                extractor.png_size(shot)

    def test_ffmpeg_command_pins_file_protocol_and_image_demuxer(self):
        done = mock.Mock(returncode=0, stdout="lavfi.signalstats.YAVG=1.0\n", stderr="")
        with mock.patch.object(extractor.subprocess, "run", return_value=done) as run:
            extractor.ffmpeg_luma(Path("concat:s_0.png"), None)
        command = run.call_args.args[0]
        source = command[command.index("-i") + 1]
        self.assertTrue(source.startswith("file:"), source)
        self.assertTrue(os.path.isabs(source[len("file:"):]), source)
        self.assertEqual(command[command.index("-f") + 1], "image2")


if __name__ == "__main__":
    unittest.main()
