"""Turn renderer screenshots (RX_VK_SHOTS) into a luma CSV for the comparator.

Each vk_<present>.png shot in the shots directory yields one row: the full-frame and fixed-crop
mean luma (ffmpeg signalstats YAVG, 0-255
full range: shots are converted to full-range yuvj444p first, because ffmpeg's
default RGB-to-YUV path is limited range and would squeeze values into 16-235). The CSV header matches what
compare_wait_gpu_samples.py reads. A shot run is evidence about image content
only; it must never be used for FPS or performance claims.
"""

import argparse
import csv
import itertools
import math
import os
import re
import stat
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

HEADER = ("frame", "time_s", "full_yavg", "region_yavg")
MAX_FILES = 600
MAX_FILE_BYTES = 64 * 1024 * 1024
MAX_LOG_BYTES = 256 * 1024 * 1024
FFMPEG_TIMEOUT_SECONDS = 60
FLASH_MARKER = "vk: flash at present"
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
SHOT_NAME = re.compile(r"vk_(\d{6,})\.png", re.IGNORECASE)
YAVG = re.compile(r"lavfi\.signalstats\.YAVG=(\S+)")


def parse_crop(text):
    """Parse 'w:h:x:y' into four ints; width and height must be positive."""
    parts = text.split(":")
    try:
        if len(parts) != 4:
            raise ValueError
        width, height, left, top = (int(part) for part in parts)
    except ValueError:
        raise ValueError(f"crop must be w:h:x:y integers, got {text!r}") from None
    if width <= 0 or height <= 0 or left < 0 or top < 0:
        raise ValueError(f"crop needs positive size and non-negative offset: {text!r}")
    return width, height, left, top


def parse_yavg(text):
    """Return the last YAVG value in ffmpeg metadata output, or refuse."""
    found = YAVG.findall(text)
    if not found:
        raise ValueError("ffmpeg output has no YAVG value")
    try:
        value = float(found[-1])
    except ValueError:
        raise ValueError(f"bad YAVG value {found[-1]!r}") from None
    if not math.isfinite(value) or not 0.0 <= value <= 255.0:
        raise ValueError(f"YAVG out of range: {found[-1]!r}")
    return value


def count_flashes(lines):
    """Count log lines containing the renderer's flash-at-present marker."""
    return sum(1 for line in lines if FLASH_MARKER in line)


def png_size(path):
    """Return (width, height) from the PNG IHDR chunk, or refuse."""
    try:
        with open(path, "rb") as handle:
            head = handle.read(24)
    except OSError as error:
        raise ValueError(f"cannot read {path}: {error}") from error
    if len(head) < 24 or head[:8] != PNG_SIGNATURE or head[12:16] != b"IHDR":
        raise ValueError(f"{path} is not a PNG with a readable header")
    return struct.unpack(">II", head[16:24])


def ffmpeg_luma(path, crop):
    """Mean luma of one image, optionally cropped, using ffmpeg signalstats."""
    chain = []
    if crop is not None:
        width, height, left, top = crop
        # ffmpeg silently clamps an off-image offset; refuse so the region is the one asked for.
        in_w, in_h = png_size(path)
        if left + width > in_w or top + height > in_h:
            raise ValueError(f"crop {width}:{height}:{left}:{top} does not fit the "
                             f"{in_w}x{in_h} shot {Path(path).name}")
        chain.append(f"crop={width}:{height}:{left}:{top}")
    chain.append("format=yuvj444p")
    chain.append("signalstats")
    chain.append("metadata=mode=print:key=lavfi.signalstats.YAVG:file=-")
    # Invoke ffmpeg with `-f image2 -pattern_type none` and explicit `file:` prefix so shot filenames cannot trigger globbing or protocols.
    command = ["ffmpeg", "-nostdin", "-v", "error", "-f", "image2", "-pattern_type", "none",
               "-i", "file:" + os.path.abspath(path),
               "-frames:v", "1", "-vf", ",".join(chain), "-f", "null", "-"]
    try:
        done = subprocess.run(command, capture_output=True, text=True, check=False,
                              timeout=FFMPEG_TIMEOUT_SECONDS)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError(f"cannot run ffmpeg on {path}: {error}") from error
    if done.returncode != 0:
        raise ValueError(f"ffmpeg failed on {path}: {done.stderr.strip()[:200]}")
    return parse_yavg(done.stdout)


def extract(shots, crop, shot_every, fps, runner=ffmpeg_luma,
            max_files=MAX_FILES, max_bytes=MAX_FILE_BYTES):
    """Return (frame, time_s, full_yavg, region_yavg) rows for a shots directory.

    Only the renderer's periodic vk_<present>.png shots are accepted. Any other PNG
    (flash_* triplets, *_made interpolation images, strays) is refused, and the
    present numbers must advance by exactly shot_every, so a gap or a mixed set can
    never be relabelled as evenly spaced frames.
    """
    if shot_every < 1 or not math.isfinite(fps) or fps <= 0:
        raise ValueError("shot-every must be >= 1 and fps must be positive")
    shots = Path(shots)
    if not shots.is_dir():
        raise ValueError(f"shots directory not found: {shots}")
    found = []
    for path in shots.iterdir():
        if not path.is_file() or path.suffix.lower() != ".png":
            continue
        match = SHOT_NAME.fullmatch(path.name)
        if match is None:
            raise ValueError(f"{path.name} is not a periodic vk_<present>.png shot; "
                             "run without RX_VK_FLASH and RX_VK_SHOT_MADE")
        found.append((int(match.group(1)), path))
    if not found:
        raise ValueError(f"no PNG shots in {shots}")
    if len(found) > max_files:
        raise ValueError(f"{len(found)} shots exceeds the {max_files} limit")
    found.sort(key=lambda item: item[0])
    for (before, _), (after, path) in itertools.pairwise(found):
        if after - before != shot_every:
            raise ValueError(f"{path.name} follows present {before} by {after - before}, "
                             f"not shot-every {shot_every}: shots are missing or mixed")
    rows = []
    for index, (_, path) in enumerate(found):
        if path.stat().st_size > max_bytes:
            raise ValueError(f"{path.name} exceeds {max_bytes} bytes")
        rows.append((index, index * shot_every / fps,
                     runner(path, None), runner(path, crop)))
    return rows


def write_csv(path, rows):
    """Write the comparator CSV atomically; refuse to overwrite an existing file."""
    path = Path(path)
    temp = None
    try:
        if path.exists() or path.is_symlink():
            raise FileExistsError(str(path))
        descriptor, temp_name = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.",
                                                 suffix=".tmp")
        temp = Path(temp_name)
        with os.fdopen(descriptor, "w", encoding="utf-8", newline="") as handle:
            writer = csv.writer(handle, lineterminator="\n")
            writer.writerow(HEADER)
            for frame, time_s, full, region in rows:
                writer.writerow((frame, f"{time_s:.4f}", f"{full:.4f}", f"{region:.4f}"))
            handle.flush()
            os.fsync(handle.fileno())
        os.link(temp, path)  # fails if path appeared meanwhile; never overwrites
    except FileExistsError:
        raise ValueError(f"refusing to overwrite {path}") from None
    except OSError as error:
        raise ValueError(f"cannot write {path}: {error}") from error
    finally:
        if temp is not None:
            temp.unlink(missing_ok=True)


def read_flash_count(path):
    """Safely read a regular renderer log file (bounded to `MAX_LOG_BYTES`) and count flash markers."""
    path = Path(path)
    try:
        # Check before opening: open() on a FIFO blocks until a writer appears.
        if not stat.S_ISREG(os.stat(path).st_mode):
            raise ValueError(f"log {path} is not a regular file")
        with path.open("rb") as handle:
            if not stat.S_ISREG(os.fstat(handle.fileno()).st_mode):
                raise ValueError(f"log {path} is not a regular file")
            data = handle.read(MAX_LOG_BYTES + 1)
    except OSError as error:
        raise ValueError(f"cannot read log {path}: {error}") from error
    if len(data) > MAX_LOG_BYTES:
        raise ValueError(f"log {path} exceeds {MAX_LOG_BYTES} bytes")
    return count_flashes(data.decode("utf-8", errors="replace").splitlines())


def main(argv=None):
    """CLI entrypoint extracting full/crop YAVG luma rows from `RX_VK_SHOTS` PNGs to CSV."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--shots", required=True, help="directory of PNG shots")
    parser.add_argument("--crop", required=True, help="fixed region as w:h:x:y")
    parser.add_argument("--output", required=True, help="new CSV path (not overwritten)")
    parser.add_argument("--shot-every", type=int, default=1,
                        help="presented frames between shots (RX_VK_SHOT_EVERY)")
    parser.add_argument("--fps", type=float, default=60.0,
                        help="nominal rate used only to label time_s; not a measurement")
    parser.add_argument("--log", help="renderer log; counts 'vk: flash at present' lines")
    args = parser.parse_args(argv)
    try:
        crop = parse_crop(args.crop)
        rows = extract(args.shots, crop, args.shot_every, args.fps)
        flashes = read_flash_count(args.log) if args.log else None
        write_csv(args.output, rows)
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"wrote {len(rows)} rows to {args.output}")
    if flashes is not None:
        print(f"flash_at_present_lines={flashes}")
    print("shot runs are image evidence only and never count for FPS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
