"""Parse the selected ProjectReLink GPU pass timing log format into safe JSON."""

import argparse
import json
import math
import re
from pathlib import Path

PIN = "16cba0845075868d211c63674156fa37401d852e"
MAX_INPUT_BYTES = 16 * 1024 * 1024
MAX_METADATA_BYTES = 64 * 1024
MAX_LINES = 100_000
MAX_LINE_LENGTH = 4096
MAX_REPORTS = 32
NUMBER = r"([-+]?(?:\d+(?:\.\d*)?|\.\d+))"
MARKER = re.compile(r"vk: GPU pass timing on \(RX_VK_PASS_TIMING=-?\d+\): every 600 presents the spans of GPU work are logged")
HEADER = re.compile(r"vk: GPU pass timing, (\d+) presents, per frame \(each timestamp waits for the GPU to finish what came before it: spans add up to more than an unprofiled frame; read the shares\):")
ALL = re.compile(r"vk:   " + NUMBER + r" ms a frame in all \(recordings' command buffers \+ upload command buffers; the present's blit to the window is not timed; the 'GPU time' line of an unprofiled run counts the first kind only\)")
COMMAND = re.compile(r"vk:   recordings' command buffers: " + NUMBER + r" ms from the first timestamp to the last in " + NUMBER + r" a frame \(" + NUMBER + r" ms in spans, " + NUMBER + r" ms between them: glue the spans do not name\)")
UPLOAD = re.compile(r"vk:   upload command buffers: " + NUMBER + r" ms in " + NUMBER + r" a frame \(" + NUMBER + r" ms in spans, " + NUMBER + r" ms between them: texture uploads and decodes, the page table, glue\)")
DROPPED = re.compile(r"vk:   (\d+) spans not timed \(a command buffer's timestamps ran out\)")
BY_KIND = "vk:   by kind (cb: m = recordings' command buffers, u = upload ones; items: draws of a pass, copies of a copy batch):"
ROWS_HEADER = re.compile(r"vk:   the \d+ spans that took the most \(ms a frame, spans a frame, us a span, items a frame, MB a frame\):")
CATEGORY = re.compile(r"vk:     ([mu]) (.{1,9}) +" + NUMBER + r" ms +" + NUMBER + r"% +" + NUMBER + r" spans +" + NUMBER + r" items +" + NUMBER + r" MB +" + NUMBER + r" us a span")
ROW = re.compile(r"vk:   ([mu]) +" + NUMBER + r" ms +" + NUMBER + r" x +" + NUMBER + r" us +" + NUMBER + r" items +" + NUMBER + r" MB +(.+)")
PROGRAM_HEADER = "vk:   the 20 programs whose runs of draws took the most (RX_VK_PASS_TIMING=2: a timestamp at each change of program):"
PROGRAM = re.compile(r"vk: +" + NUMBER + r" ms +" + NUMBER + r" runs +" + NUMBER + r" us a run +" + NUMBER + r" draws +" + NUMBER + r" us a draw +prog [0-9a-f]{16}")
METADATA_KEYS = {
    "build_revision", "device_model", "driver_version", "mesa_version", "loadavg_1m",
    "platform_profile", "runtime_cache_warm", "mesa_cache_warm", "same_build",
    "same_device", "presents", "profiling_setting",
}
SAFE_TOKEN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._+ -]{0,79}")


def _number(match, index):
    value = float(match.group(index))
    if not math.isfinite(value) or value < 0:
        raise ValueError("report contains a negative or non-finite value")
    return value


def _near(actual, expected, description):
    if not math.isclose(actual, expected, rel_tol=0.015, abs_tol=0.025):
        raise ValueError(f"inconsistent {description} summary")


def _parse_report(lines, start):
    header = HEADER.fullmatch(lines[start])
    if not header:
        raise ValueError("unknown GPU timing report header")
    presents = int(header.group(1))
    if presents < 600:
        raise ValueError("GPU timing report is incomplete (fewer than 600 presents)")

    pos = start + 1
    if pos >= len(lines) or not (match := ALL.fullmatch(lines[pos])):
        raise ValueError("incomplete or unknown GPU timing all-work summary")
    total_ms = _number(match, 1)
    pos += 1
    if pos >= len(lines) or not (match := COMMAND.fullmatch(lines[pos])):
        raise ValueError("incomplete or unknown GPU timing command-buffer summary")
    command_ms, command_recs, command_spans, command_gap = (_number(match, i) for i in range(1, 5))
    pos += 1
    if pos >= len(lines) or not (match := UPLOAD.fullmatch(lines[pos])):
        raise ValueError("incomplete or unknown GPU timing upload-buffer summary")
    upload_ms, upload_recs, upload_spans, upload_gap = (_number(match, i) for i in range(1, 5))
    pos += 1

    dropped = 0
    if pos < len(lines) and (match := DROPPED.fullmatch(lines[pos])):
        dropped = int(match.group(1))
        pos += 1
    if pos >= len(lines) or lines[pos] != BY_KIND:
        raise ValueError("missing GPU timing by-kind section")
    pos += 1
    categories = 0
    while pos < len(lines) and lines[pos].startswith("vk:     "):
        match = CATEGORY.fullmatch(lines[pos])
        if not match or not match.group(2).strip():
            raise ValueError("unknown GPU timing category row")
        # Parse and validate all printed values; labels deliberately do not leave this parser.
        for index in range(3, 9):
            _number(match, index)
        categories += 1
        pos += 1
    if pos >= len(lines) or not ROWS_HEADER.fullmatch(lines[pos]):
        raise ValueError("missing or unknown GPU timing top-spans section")
    pos += 1
    top_rows = []
    while pos < len(lines) and lines[pos].startswith("vk:   ") and not HEADER.fullmatch(lines[pos]):
        if lines[pos] == PROGRAM_HEADER:
            pos += 1
            while pos < len(lines) and lines[pos].startswith("vk: ") and not HEADER.fullmatch(lines[pos]):
                match = PROGRAM.fullmatch(lines[pos])
                if not match:
                    raise ValueError("unknown GPU timing program row")
                for index in range(1, 6):
                    _number(match, index)
                pos += 1
            break
        match = ROW.fullmatch(lines[pos])
        if not match or not match.group(7).strip():
            raise ValueError("unknown GPU timing top-span row")
        for index in range(2, 7):
            _number(match, index)
        top_rows.append({
            "rank": len(top_rows) + 1,
            "ms_per_frame": _number(match, 2),
            "spans_per_frame": _number(match, 3),
            "us_per_span": _number(match, 4),
            "items_per_frame": _number(match, 5),
            "mb_per_frame": _number(match, 6),
        })
        pos += 1
    if not top_rows:
        raise ValueError("GPU timing report has no complete top-span rows")

    _near(total_ms, command_ms + upload_ms, "all-work")
    _near(command_ms, command_spans + command_gap, "command-buffer")
    _near(upload_ms, upload_spans + upload_gap, "upload-buffer")
    if command_recs > presents or upload_recs > presents:
        raise ValueError("GPU timing recording count exceeds presents")
    if dropped > 0:
        # Dropped spans make the report unsuitable for complete pass attribution.
        raise ValueError("GPU timing report dropped spans; pass attribution is incomplete")

    return {
        "presents": presents,
        "all_work_ms_per_frame": total_ms,
        "command_buffers": {
            "active_ms_per_frame": command_ms,
            "recordings_per_frame": command_recs,
            "spans_ms_per_frame": command_spans,
            "between_spans_ms_per_frame": command_gap,
        },
        "upload_buffers": {
            "active_ms_per_frame": upload_ms,
            "recordings_per_frame": upload_recs,
            "spans_ms_per_frame": upload_spans,
            "between_spans_ms_per_frame": upload_gap,
        },
        "top_rows": top_rows[:10],
        "top_rows_reported": len(top_rows),
        "category_rows": categories,
        "dropped_spans": dropped,
    }, pos


def parse_log(text):
    encoded = text.encode("utf-8")
    if len(encoded) > MAX_INPUT_BYTES:
        raise ValueError("input exceeds the 16 MiB limit")
    lines = text.splitlines()
    if len(lines) > MAX_LINES:
        raise ValueError("input exceeds the line-count limit")
    if any(len(line) > MAX_LINE_LENGTH for line in lines):
        raise ValueError("input contains a line exceeding 4096 characters")
    if not any(MARKER.fullmatch(line) for line in lines):
        raise ValueError("missing exact GPU pass timing enabled marker")
    reports = []
    for index, line in enumerate(lines):
        if HEADER.fullmatch(line):
            if len(reports) >= MAX_REPORTS:
                raise ValueError("input exceeds the 32-report limit")
            report, _ = _parse_report(lines, index)
            reports.append(report)
    if not reports:
        raise ValueError("no complete 600-present GPU timing report found")
    return {
        "format": "ProjectReLink-v0.7.9.2-gpu-pass-timing",
        "source_revision": PIN,
        "reports": reports,
        "report_count": len(reports),
        "total_reported_presents": sum(report["presents"] for report in reports),
        "profiling_is_diagnostic_only": True,
        "timing_excludes_present_blit": True,
        "timestamps_serialize_profiled_replay": True,
    }


def validate_metadata(data):
    if not isinstance(data, dict) or set(data) != METADATA_KEYS:
        raise ValueError("metadata must contain exactly the documented capture fields")
    for name in ("build_revision", "device_model", "driver_version", "mesa_version"):
        value = data[name]
        if not isinstance(value, str) or not SAFE_TOKEN.fullmatch(value) or "/" in value or "\\" in value:
            raise ValueError(f"metadata field {name} must be a short path-free token")
    if not re.fullmatch(r"[0-9a-fA-F]{7,40}", data["build_revision"]):
        raise ValueError("metadata build_revision must be a git revision")
    if isinstance(data["loadavg_1m"], bool) or not isinstance(data["loadavg_1m"], (int, float)):
        raise TypeError("metadata loadavg_1m must be numeric")
    load = float(data["loadavg_1m"])
    if not math.isfinite(load) or load < 0 or load >= 1.5:
        raise ValueError("metadata loadavg_1m must be finite and below 1.5")
    if data["platform_profile"] != "performance":
        raise ValueError("metadata platform_profile must be performance")
    for name in ("runtime_cache_warm", "mesa_cache_warm", "same_build", "same_device"):
        if data[name] is not True:
            raise ValueError(f"metadata {name} must be true")
    if isinstance(data["presents"], bool) or not isinstance(data["presents"], int) or data["presents"] < 600:
        raise ValueError("metadata presents must be an integer of at least 600")
    if data["profiling_setting"] not in ("RX_VK_PASS_TIMING=1", "RX_VK_GPU_PROFILE=1"):
        raise ValueError("metadata profiling_setting must name an enabled setting")
    return {key: data[key] for key in sorted(METADATA_KEYS)}


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate metadata field {key}")
        result[key] = value
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="captured log in the selected pinned format")
    parser.add_argument("--metadata", type=Path, help="optional JSON capture provenance sidecar")
    args = parser.parse_args(argv)
    try:
        with args.log.open("rb") as capture:
            raw_log = capture.read(MAX_INPUT_BYTES + 1)
        if len(raw_log) > MAX_INPUT_BYTES:
            raise ValueError("input exceeds the 16 MiB limit")
        text = raw_log.decode("utf-8", errors="strict")
        result = parse_log(text)
        if args.metadata:
            with args.metadata.open("rb") as metadata_file:
                raw_metadata = metadata_file.read(MAX_METADATA_BYTES + 1)
            if len(raw_metadata) > MAX_METADATA_BYTES:
                raise ValueError("metadata exceeds the 64 KiB limit")
            metadata = json.loads(
                raw_metadata.decode("utf-8", errors="strict"),
                object_pairs_hook=_unique_object,
                parse_constant=lambda value: (_ for _ in ()).throw(ValueError(f"invalid JSON number {value}")),
            )
            metadata = validate_metadata(metadata)
            if metadata["presents"] < result["total_reported_presents"]:
                raise ValueError("metadata presents do not cover all parsed reports")
            result["capture"] = metadata
        print(json.dumps(result, separators=(",", ":"), sort_keys=True))
    except (OSError, UnicodeError, json.JSONDecodeError, ValueError, TypeError, OverflowError) as error:
        parser.exit(1, f"GPU timing parse error: {error}\n")


if __name__ == "__main__":
    main()
