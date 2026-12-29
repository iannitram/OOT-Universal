"""Summarize one frame-time capture from a steady gameplay session."""

import argparse
import csv
import math
from pathlib import Path


def read_intervals(capture):
    """Read and validate `MsBetweenPresents` frame intervals from a PresentMon v1 CSV stream."""
    rows = csv.DictReader(capture, strict=True)
    required = {"processid", "swapchainaddress", "msbetweenpresents"}
    if not rows.fieldnames:
        raise ValueError("capture has no CSV header")
    rows.fieldnames = [name.strip().lower() for name in rows.fieldnames]
    columns = set(rows.fieldnames)
    if not required <= columns or len(columns) != len(rows.fieldnames):
        raise ValueError("expected a PresentMon CSV recorded with --v1_metrics")

    source = None
    intervals = []
    for row in rows:
        if None in row or any(row[column] is None for column in required):
            raise ValueError(f"incomplete CSV record at line {rows.line_num}")
        identity = (row["processid"].strip(), row["swapchainaddress"].strip().lower())
        if not all(identity):
            raise ValueError(f"missing process or swap chain at line {rows.line_num}")
        try:
            interval = float(row["msbetweenpresents"])
        except ValueError as error:
            raise ValueError(f"invalid frame interval at line {rows.line_num}") from error
        if not math.isfinite(interval) or interval < 0:
            raise ValueError(f"invalid frame interval at line {rows.line_num}")
        if source is None:
            source = identity
            continue  # The first interval can start before the capture.
        if identity != source:
            raise ValueError("capture contains multiple processes or swap chains")
        if interval <= 0:
            raise ValueError(f"invalid frame interval at line {rows.line_num}")
        intervals.append(interval)

    if not intervals:
        raise ValueError("capture must contain at least two presents")
    return intervals


def read_renderer_intervals(capture, start, stop):
    """Read and validate `RX_VK_FRAME_LOG` intervals falling within `[start, stop]` seconds."""
    rows = csv.reader(capture, strict=True)
    if next(rows, None) != ["frame", "time_s", "frametime_ms"]:
        raise ValueError("expected an RX_VK_FRAME_LOG CSV")

    previous = None
    last_timestamp = None
    intervals = []
    for expected_frame, row in enumerate(rows):
        try:
            frame, timestamp, interval = int(row[0]), float(row[1]), float(row[2])
        except (IndexError, ValueError) as error:
            raise ValueError(f"invalid renderer record at line {rows.line_num}") from error
        if (
            len(row) != 3
            or frame != expected_frame
            or not math.isfinite(timestamp)
            or not math.isfinite(interval)
            or (previous is None and (timestamp != 0 or interval != 0))
            or (previous is not None and (timestamp < previous or interval <= 0))
        ):
            raise ValueError(f"invalid renderer record at line {rows.line_num}")
        # The selected renderer emits time_s to 4 decimals and frametime_ms to 3.
        if previous is not None and not math.isclose(
            timestamp - previous, interval / 1000, rel_tol=0, abs_tol=1.01e-4
        ):
            raise ValueError(f"renderer timestamp and frame interval disagree at line {rows.line_num}")
        last_timestamp = timestamp
        if timestamp > stop:
            break
        if previous is not None and previous >= start:
            intervals.append(interval)
        previous = timestamp

    if last_timestamp is None or last_timestamp < stop:
        raise ValueError("capture does not cover the requested stop bound")
    if not intervals:
        raise ValueError("capture must contain at least two presents in the selected window")
    return intervals


def summarize(intervals):
    """Compute count, observed span, average FPS, P99, and maximum frame time from `intervals`."""
    count = len(intervals)
    span_ms = math.fsum(intervals)
    ordered = sorted(intervals)
    return {
        "Frame intervals": count,
        "Observed span (s)": span_ms / 1000,
        "Average FPS": 1000 * count / span_ms,
        "P99 frame time (ms)": ordered[math.ceil(count * 0.99) - 1],
        "Longest frame time (ms)": ordered[-1],
    }


def summarize_steady_window(intervals, warmup_frames):
    """Compute steady-window summary metrics after dropping `warmup_frames` leading intervals."""
    if isinstance(warmup_frames, bool) or not isinstance(warmup_frames, int):
        raise TypeError("warmup_frames must be an integer")
    if warmup_frames < 0:
        raise ValueError("warmup_frames must be non-negative")
    if warmup_frames >= len(intervals):
        raise ValueError(
            f"warmup_frames ({warmup_frames}) must be smaller than frame count ({len(intervals)})"
        )
    steady = intervals[warmup_frames:]
    count = len(steady)
    span_ms = math.fsum(steady)
    ordered = sorted(steady)
    mid = count // 2
    median_ms = ordered[mid] if count % 2 == 1 else (ordered[mid - 1] + ordered[mid]) / 2
    return {
        "warmup_frames": warmup_frames,
        "steady_frame_count": count,
        "steady_span_seconds": span_ms / 1000,
        "steady_avg_fps": 1000 * count / span_ms,
        "steady_median_ms": median_ms,
        "steady_p95_ms": ordered[math.ceil(count * 0.95) - 1],
        "steady_p99_ms": ordered[math.ceil(count * 0.99) - 1],
        "steady_max_ms": ordered[-1],
    }


def main(argv=None):
    """CLI entrypoint parsing PresentMon or renderer frame logs and printing summary metrics."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, help="PresentMon v1 or RX_VK_FRAME_LOG CSV")
    parser.add_argument("--renderer-log", action="store_true", help="read RX_VK_FRAME_LOG format")
    parser.add_argument("--start-seconds", type=float, help="first timestamp of the renderer window")
    parser.add_argument("--stop-seconds", type=float, help="last timestamp of the renderer window")
    parser.add_argument(
        "--expected-duration-seconds",
        type=float,
        help="reject captures whose observed interval span is shorter than this duration",
    )
    parser.add_argument(
        "--duration-tolerance-seconds",
        type=float,
        default=0.5,
        help="allow this much endpoint sampling loss for the expected duration (default: 0.5)",
    )
    parser.add_argument(
        "--warmup-frames",
        type=int,
        default=0,
        help="drop this many leading intervals when computing additive steady_window metrics (default: 0)",
    )
    args = parser.parse_args(argv)
    if args.renderer_log:
        start, stop = args.start_seconds, args.stop_seconds
        if start is None or stop is None or not (0 <= start < stop < math.inf):
            parser.error("renderer logs require finite bounds with 0 <= start < stop")
    elif args.start_seconds is not None or args.stop_seconds is not None:
        parser.error("timestamp bounds require --renderer-log")
    if args.expected_duration_seconds is not None and (
        not math.isfinite(args.expected_duration_seconds) or args.expected_duration_seconds <= 0
    ):
        parser.error("expected duration must be finite and positive")
    if not math.isfinite(args.duration_tolerance_seconds) or not (
        0 <= args.duration_tolerance_seconds <= 1
    ):
        parser.error("duration tolerance must be finite and between 0 and 1 second")
    if args.warmup_frames < 0:
        parser.error("warmup frames must be non-negative")
    try:
        with args.capture.open(encoding="utf-8-sig", newline="") as capture:
            intervals = read_renderer_intervals(capture, start, stop) if args.renderer_log else read_intervals(capture)
            metrics = summarize(intervals)
            steady = summarize_steady_window(intervals, args.warmup_frames) if args.warmup_frames > 0 else None
            if (
                args.expected_duration_seconds is not None
                and metrics["Observed span (s)"] + 1e-9
                < args.expected_duration_seconds - args.duration_tolerance_seconds
            ):
                raise ValueError(
                    f"observed span {metrics['Observed span (s)']:.6f}s is shorter than "
                    f"the requested {args.expected_duration_seconds:.6f}s minus "
                    f"{args.duration_tolerance_seconds:.3f}s endpoint tolerance"
                )
    except (OSError, ValueError, TypeError, OverflowError, csv.Error) as error:
        parser.exit(1, f"Capture error: {error}\n")
    for label, value in metrics.items():
        formatted = f"{value:.3f}" if isinstance(value, float) else str(value)
        print(f"{label}: {formatted}")
    if steady is not None:
        for label, value in steady.items():
            formatted = f"{value:.3f}" if isinstance(value, float) else str(value)
            print(f"steady_window.{label}: {formatted}")


if __name__ == "__main__":
    main()
