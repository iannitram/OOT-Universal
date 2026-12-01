"""Summarize one PresentMon v1 capture of a steady gameplay session."""

import argparse
import csv
import math
from pathlib import Path


def read_intervals(capture):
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
        if source is None:
            source = identity
            continue  # The first interval can start before the capture.
        if identity != source:
            raise ValueError("capture contains multiple processes or swap chains")
        try:
            interval = float(row["msbetweenpresents"])
        except ValueError as error:
            raise ValueError(f"invalid frame interval at line {rows.line_num}") from error
        if not math.isfinite(interval) or interval <= 0:
            raise ValueError(f"invalid frame interval at line {rows.line_num}")
        intervals.append(interval)

    if not intervals:
        raise ValueError("capture must contain at least two presents")
    return intervals


def summarize(intervals):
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, help="PresentMon CSV captured with --v1_metrics")
    args = parser.parse_args()
    try:
        with args.capture.open(encoding="utf-8-sig", newline="") as capture:
            metrics = summarize(read_intervals(capture))
    except (OSError, ValueError, OverflowError, csv.Error) as error:
        parser.exit(1, f"Capture error: {error}\n")
    for label, value in metrics.items():
        formatted = f"{value:.3f}" if isinstance(value, float) else str(value)
        print(f"{label}: {formatted}")


if __name__ == "__main__":
    main()
