"""Parse the selected ProjectReLink GPU pass timing log format into safe JSON."""

import argparse
import json
import math
import os
import re
from pathlib import Path

PIN = "16cba0845075868d211c63674156fa37401d852e"
MAX_INPUT_BYTES = 16 * 1024 * 1024
MAX_METADATA_BYTES = 64 * 1024
MAX_LINES = 100_000
MAX_LINE_LENGTH = 4096
MAX_REPORTS = 32
NUMBER = r"([-+]?(?:\d+(?:\.\d*)?|\.\d+))"
MARKER = re.compile(
    r"vk: GPU pass timing on \(RX_VK_PASS_TIMING=-?\d+\): every 600 presents the spans of GPU work are logged"
)
HEADER_PREFIX = "vk: GPU pass timing"
HEADER = re.compile(
    r"vk: GPU pass timing, (\d+) presents, per frame \(each timestamp waits for the GPU to finish what came before it: "
    r"spans add up to more than an unprofiled frame; read the shares\):"
)
ALL = re.compile(
    r"vk:   " + NUMBER + r" ms a frame in all \(recordings' command buffers \+ upload command buffers; "
    r"the present's blit to the window is not timed; the 'GPU time' line of an unprofiled run counts the first kind only\)"
)
COMMAND = re.compile(
    r"vk:   recordings' command buffers: " + NUMBER + r" ms from the first timestamp to the last in " + NUMBER
    + r" a frame \(" + NUMBER + r" ms in spans, " + NUMBER + r" ms between them: glue the spans do not name\)"
)
UPLOAD = re.compile(
    r"vk:   upload command buffers: " + NUMBER + r" ms in " + NUMBER + r" a frame \(" + NUMBER
    + r" ms in spans, " + NUMBER + r" ms between them: texture uploads and decodes, the page table, glue\)"
)
DROPPED = re.compile(r"vk:   (\d+) spans not timed \(a command buffer's timestamps ran out\)")
BY_KIND = "vk:   by kind (cb: m = recordings' command buffers, u = upload ones; items: draws of a pass, copies of a copy batch):"
ROWS_HEADER = re.compile(
    r"vk:   the (\d+) spans that took the most \(ms a frame, spans a frame, us a span, items a frame, MB a frame\):"
)
CATEGORY = re.compile(
    r"vk:     ([mu]) (\S+) +" + NUMBER + r" ms +" + NUMBER + r"% +" + NUMBER + r" spans +"
    + NUMBER + r" items +" + NUMBER + r" MB +" + NUMBER + r" us a span"
)
ROW = re.compile(
    r"vk:   ([mu]) +" + NUMBER + r" ms +" + NUMBER + r" x +" + NUMBER + r" us +" + NUMBER + r" items +"
    + NUMBER + r" MB +(.+)"
)
PROGRAM_HEADER = "vk:   the 20 programs whose runs of draws took the most (RX_VK_PASS_TIMING=2: a timestamp at each change of program):"
PROGRAM_HEADER_PREFIX = "vk:   the 20 programs whose runs of draws took the most"
PROGRAM = re.compile(
    r"vk: +" + NUMBER + r" ms +" + NUMBER + r" runs +" + NUMBER + r" us a run +" + NUMBER + r" draws +"
    + NUMBER + r" us a draw +prog ([0-9a-f]{16})"
)
PROGRAM_LIKE = re.compile(r"vk: +[+-.0-9]")
MMA_PREFIX = "vk: matrix multiplies in software ("
MMA_DIAGNOSTIC = re.compile(r"vk: matrix multiplies in software \(.{1,512}\)")
METADATA_KEYS = {
    "build_revision", "device_model", "driver_version", "mesa_version", "loadavg_1m",
    "platform_profile", "runtime_cache_warm", "mesa_cache_warm", "same_build",
    "same_device", "presents", "profiling_setting",
}
SAFE_TOKEN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._+ -]{0,79}")
# Opt-in transport prefix added by the host logger: "[hos <thread>] ", anchored at line start.
HOST_PREFIX = re.compile(r"\[hos [A-Za-z0-9._:-]{1,64}\] ")


def _number(match, index):
    """Extract regex group `index` as a finite, non-negative float."""
    value = float(match.group(index))
    if not math.isfinite(value) or value < 0:
        raise ValueError("report contains a negative or non-finite value")
    return value


def _near(actual, expected, description):
    """Verify `actual` and `expected` agree within renderer rounding tolerance."""
    if not math.isclose(actual, expected, rel_tol=0.015, abs_tol=0.025):
        raise ValueError(f"inconsistent {description} summary")


def _parse_report(lines, start):
    """Parse one 600-present GPU timing block starting at `start` into public and local-only dicts."""
    header = HEADER.fullmatch(lines[start])
    if not header:
        raise ValueError("unknown GPU timing report header")
    presents = int(header.group(1))
    if presents != 600:
        raise ValueError("pinned GPU timing reports must summarize exactly 600 presents")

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
    categories = []
    local_categories = []
    while pos < len(lines) and lines[pos].startswith("vk:     "):
        match = CATEGORY.fullmatch(lines[pos])
        if not match:
            raise ValueError("unknown GPU timing category row")
        values = [_number(match, i) for i in range(3, 9)]
        identity = f"category-{len(categories) + 1}"
        categories.append({
            "id": identity,
            "kind": match.group(1),
            "ms_per_frame": values[0],
            "share_of_active_pct": values[1],
            "spans_per_frame": values[2],
            "items_per_frame": values[3],
            "mb_per_frame": values[4],
            "us_per_span": values[5],
        })
        local_categories.append({"id": identity, "kind": match.group(1), "label": match.group(2)})
        pos += 1

    if pos >= len(lines) or not (match := ROWS_HEADER.fullmatch(lines[pos])):
        raise ValueError("missing or unknown GPU timing top-spans section")
    row_cap = int(match.group(1))
    if row_cap < 1:
        raise ValueError("GPU timing top-span cap must be positive")
    pos += 1
    top_rows = []
    local_passes = []
    while pos < len(lines):
        line = lines[pos]
        if line.startswith(PROGRAM_HEADER_PREFIX) and line != PROGRAM_HEADER:
            raise ValueError("unknown GPU timing program-section header")
        if line == PROGRAM_HEADER:
            break
        if line.startswith(("vk:   m ", "vk:   u ")):
            match = ROW.fullmatch(line)
            if not match or not match.group(7).strip():
                raise ValueError("malformed GPU timing top-span row")
            if len(top_rows) >= row_cap:
                raise ValueError("GPU timing top-span rows exceed the printed cap")
            for index in range(2, 7):
                _number(match, index)
            identity = f"pass-{len(top_rows) + 1}"
            top_rows.append({
                "id": identity,
                "kind": match.group(1),
                "ms_per_frame": _number(match, 2),
                "spans_per_frame": _number(match, 3),
                "us_per_span": _number(match, 4),
                "items_per_frame": _number(match, 5),
                "mb_per_frame": _number(match, 6),
            })
            local_passes.append({"id": identity, "kind": match.group(1), "label": match.group(7).strip()})
            pos += 1
            continue
        if PROGRAM_LIKE.match(line):
            raise ValueError("GPU timing program row appeared without its section header")
        break

    if top_rows and not categories:
        raise ValueError("GPU timing ranked passes have no category rows")
    if categories and not top_rows:
        raise ValueError("GPU timing categories have no ranked pass rows")

    program_rows = []
    local_programs = []
    if pos < len(lines) and lines[pos] == PROGRAM_HEADER:
        pos += 1
        while pos < len(lines) and PROGRAM_LIKE.match(lines[pos]):
            match = PROGRAM.fullmatch(lines[pos])
            if not match:
                raise ValueError("malformed GPU timing program row")
            if len(program_rows) >= 20:
                raise ValueError("GPU timing program rows exceed the printed cap")
            for index in range(1, 6):
                _number(match, index)
            identity = f"program-{len(program_rows) + 1}"
            program_rows.append({
                "id": identity,
                "ms_per_frame": _number(match, 1),
                "runs_per_frame": _number(match, 2),
                "us_per_run": _number(match, 3),
                "draws_per_frame": _number(match, 4),
                "us_per_draw": _number(match, 5),
            })
            local_programs.append({"id": identity, "key": match.group(6)})
            pos += 1
        if not program_rows:
            raise ValueError("GPU timing program section has no rows")

    if not categories and not top_rows:
        related_totals = (
            total_ms,
            command_ms,
            command_recs,
            command_spans,
            command_gap,
            upload_ms,
            upload_recs,
            upload_spans,
            upload_gap,
        )
        if any(value != 0 for value in related_totals) or program_rows:
            raise ValueError("GPU timing report has positive work but no category or ranked rows")

    _near(total_ms, command_ms + upload_ms, "all-work")
    _near(command_ms, command_spans + command_gap, "command-buffer")
    _near(upload_ms, upload_spans + upload_gap, "upload-buffer")
    if command_recs > presents or upload_recs > presents:
        raise ValueError("GPU timing recording count exceeds presents")
    if dropped > 0:
        raise ValueError("GPU timing report dropped spans; pass attribution is incomplete")

    return {
        "public": {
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
            "categories": categories,
            "top_rows": top_rows,
            "program_rows": program_rows,
            "dropped_spans": dropped,
        },
        "local_only": {
            "category_labels": local_categories,
            "pass_labels": local_passes,
            "program_keys": local_programs,
        },
        "next": pos,
    }


def _strip_host_prefix(lines):
    """Remove the anchored host prefix from every non-empty line, or fail closed."""
    if not any(HOST_PREFIX.match(line) for line in lines if line):
        raise ValueError("no host-prefixed lines found for --host-log-prefix")
    stripped = []
    for line in lines:
        if not line:
            stripped.append(line)
            continue
        match = HOST_PREFIX.match(line)
        if not match:
            raise ValueError("mixed or bare lines under --host-log-prefix; refusing to guess")
        stripped.append(line[match.end():])
    return stripped


def _parse_log(text, host_log_prefix=False):
    """Parse bounded GPU pass timing log text into `(public_summary, local_only_lookup)`."""
    encoded = text.encode("utf-8")
    if len(encoded) > MAX_INPUT_BYTES:
        raise ValueError("input exceeds the 16 MiB limit")
    lines = text.splitlines()
    if len(lines) > MAX_LINES:
        raise ValueError("input exceeds the line-count limit")
    if host_log_prefix:
        lines = _strip_host_prefix(lines)
    if any(len(line) > MAX_LINE_LENGTH for line in lines):
        raise ValueError("input contains a line exceeding 4096 characters")
    if not any(MARKER.fullmatch(line) for line in lines):
        raise ValueError("missing exact GPU pass timing enabled marker")

    diagnostics = []
    reports = []
    local_reports = []
    index = 0
    while index < len(lines):
        line = lines[index]
        if line.startswith(MMA_PREFIX):
            if not MMA_DIAGNOSTIC.fullmatch(line):
                raise ValueError("malformed software-matrix startup diagnostic")
            diagnostics.append(line)
        if line.startswith(HEADER_PREFIX) and not MARKER.fullmatch(line):
            if not line.startswith("vk: GPU pass timing,"):
                raise ValueError("malformed later GPU timing report header")
            if not HEADER.fullmatch(line):
                raise ValueError("malformed later GPU timing report header")
            if len(reports) >= MAX_REPORTS:
                raise ValueError("input exceeds the 32-report limit")
            parsed = _parse_report(lines, index)
            reports.append(parsed["public"])
            local_reports.append(parsed["local_only"])
            index = parsed["next"]
            continue
        index += 1

    if not reports:
        raise ValueError("no complete 600-present GPU timing report found")
    public = {
        "format": "ProjectReLink-v0.7.9.2-gpu-pass-timing",
        "source_revision": PIN,
        "reports": reports,
        "report_count": len(reports),
        "total_reported_presents": sum(report["presents"] for report in reports),
        "profiling_is_diagnostic_only": True,
        "timing_excludes_present_blit": True,
        "timestamps_serialize_profiled_replay": True,
    }
    local = {
        "disclosure": "LOCAL ONLY: contains private pass/category labels, program keys, and fallback diagnostics; do not commit or share",
        "reports": local_reports,
        "startup_software_mma_diagnostics": diagnostics,
    }
    return public, local


def parse_log(text, host_log_prefix=False):
    """Return only the redacted public summary; raw labels are intentionally omitted."""
    return _parse_log(text, host_log_prefix=host_log_prefix)[0]


def validate_metadata(data):
    """Validate the capture provenance sidecar object and return a sorted canonical copy."""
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
    """JSON `object_pairs_hook` that rejects duplicate object keys."""
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate metadata field {key}")
        result[key] = value
    return result


def _write_private_json(path, value):
    """Exclusively create `path` with `0600` permissions (no symlink follow) and write `value` as JSON."""
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    # Open with O_CREAT|O_EXCL (and O_NOFOLLOW when available) so existing files or symlinks are rejected.
    fd = os.open(path, flags, 0o600)
    created = os.fstat(fd)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            fd = -1
            json.dump(value, output, separators=(",", ":"), sort_keys=True)
            output.write("\n")
    except BaseException:
        if fd >= 0:
            os.close(fd)
        try:
            current = os.stat(path, follow_symlinks=False)
            if (current.st_dev, current.st_ino) == (created.st_dev, created.st_ino):
                os.unlink(path)
        except OSError:
            pass
        raise


def main(argv=None):
    """CLI entrypoint parsing a GPU pass timing capture and printing redacted JSON."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="captured log in the selected pinned format")
    parser.add_argument("--metadata", type=Path, help="optional JSON capture provenance sidecar")
    parser.add_argument(
        "--host-log-prefix",
        action="store_true",
        help="strip an anchored '[hos <thread>] ' prefix from every line; fails if lines are mixed or bare",
    )
    parser.add_argument(
        "--local-only-output",
        type=Path,
        metavar="FILE",
        help="write private label/diagnostic lookup JSON here with mode 0600; never share it",
    )
    args = parser.parse_args(argv)
    try:
        with args.log.open("rb") as capture:
            raw_log = capture.read(MAX_INPUT_BYTES + 1)
        if len(raw_log) > MAX_INPUT_BYTES:
            raise ValueError("input exceeds the 16 MiB limit")
        text = raw_log.decode("utf-8", errors="strict")
        public, local = _parse_log(text, host_log_prefix=args.host_log_prefix)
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
            if metadata["presents"] < public["total_reported_presents"]:
                raise ValueError("metadata presents do not cover all parsed reports")
            public["capture"] = metadata
        if args.local_only_output:
            _write_private_json(args.local_only_output, local)
        print(json.dumps(public, separators=(",", ":"), sort_keys=True))
    except (OSError, UnicodeError, json.JSONDecodeError, ValueError, TypeError, OverflowError) as error:
        parser.exit(1, f"GPU timing parse error: {error}\n")


if __name__ == "__main__":
    main()
