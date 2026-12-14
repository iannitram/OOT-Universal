"""Run a command under a measured quiet-host gate (Linux/SteamOS).

The gate samples /proc/loadavg (1 minute) and the ACPI platform profile before
the command starts, at every interval while it runs, and after it stops. It
holds only if every sample reads below the load limit and the profile stays
"performance". The sidecar (start/stop wall clock, every sample, verdict) is
written even when the run is interrupted, and the metadata fragment that the
benchmark tools expect is written only from a gate that held, so a caller can
no longer attest to a quiet host it never measured.
"""

import argparse
import json
import math
import os
import signal
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path

LOADAVG_PATH = Path("/proc/loadavg")
PROFILE_PATH = Path("/sys/firmware/acpi/platform_profile")
MAX_LOAD = 1.5
REQUIRED_PROFILE = "performance"
MAX_BASE_BYTES = 64 * 1024

EXIT_OK = 0
EXIT_GATE_BROKEN = 3
EXIT_COMMAND_FAILED = 4
EXIT_INTERRUPTED = 130


def read_loadavg_1m(path=LOADAVG_PATH):
    """Read and validate the 1-minute load average from `/proc/loadavg`."""
    fields = Path(path).read_text(encoding="ascii").split()
    if not fields:
        raise ValueError("loadavg is empty")
    load = float(fields[0])
    if not math.isfinite(load) or load < 0:
        raise ValueError("loadavg is not a finite nonnegative number")
    return load


def read_platform_profile(path=PROFILE_PATH):
    """Read the stripped ACPI platform profile name from sysfs."""
    return Path(path).read_text(encoding="ascii").strip()


def _utc_now():
    """Return the current UTC wall-clock timestamp formatted in ISO-8601."""
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def _sample(phase, offset, read_load, read_profile):
    """Capture one loadavg and platform-profile sample for `phase` at `offset` seconds."""
    entry = {"phase": phase, "t_s": round(offset, 3), "loadavg_1m": None, "platform_profile": None}
    try:
        entry["loadavg_1m"] = float(read_load())
    except (OSError, ValueError, TypeError):
        entry["load_error"] = "unreadable"
    try:
        entry["platform_profile"] = read_profile()
    except (OSError, ValueError):
        entry["profile_error"] = "unreadable"
    return entry


def _stop(proc):
    """Terminate `proc` gracefully, escalating to `SIGKILL` after a 5-second timeout."""
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def _violations(samples, max_load):
    """Return human-readable violation strings for any unreadable, overloaded, or non-performance sample."""
    found = []
    for item in samples:
        label = f"{item['phase']} sample at {item['t_s']}s"
        if "load_error" in item or item["loadavg_1m"] is None or not math.isfinite(item["loadavg_1m"]):
            found.append(f"{label}: loadavg unreadable")
        elif item["loadavg_1m"] >= max_load:
            found.append(f"{label}: loadavg_1m {item['loadavg_1m']} is not below {max_load}")
        if "profile_error" in item or item["platform_profile"] is None:
            found.append(f"{label}: platform profile unreadable")
        elif item["platform_profile"] != REQUIRED_PROFILE:
            found.append(f"{label}: platform profile {item['platform_profile']} is not {REQUIRED_PROFILE}")
    return found


def run_gate(command, *, read_load=read_loadavg_1m, read_profile=read_platform_profile,
             popen=subprocess.Popen, utc_now=_utc_now, mono=time.monotonic,
             interval=1.0, max_load=MAX_LOAD):
    """Run command and return the sidecar record, including its exit_code."""
    started = mono()
    start_utc = utc_now()
    samples = []
    interrupted = False
    launched = False
    command_code = None
    proc = None

    def take(phase, offset):
        """Record one gate sample, marking `interrupted` if a signal lands mid-read."""
        # A signal can land inside a sensor read; record it as an interrupted, unreadable sample.
        nonlocal interrupted
        try:
            samples.append(_sample(phase, offset, read_load, read_profile))
        except KeyboardInterrupt:
            interrupted = True
            samples.append({"phase": phase, "t_s": round(offset, 3), "loadavg_1m": None,
                            "platform_profile": None, "load_error": "unreadable",
                            "profile_error": "unreadable"})

    try:
        take("before", 0.0)
        if not interrupted:
            # Launch the gated child command and sample host sensors on each wait timeout.
            proc = popen(command)
            launched = True
            while True:
                try:
                    command_code = proc.wait(timeout=interval)
                    break
                except subprocess.TimeoutExpired:
                    take("during", mono() - started)
                    if interrupted:
                        break
    except KeyboardInterrupt:
        interrupted = True
    except (OSError, ValueError, TypeError):
        # Launch failures (missing binary, bad argv) are recorded as "could not be launched".
        launched = proc is not None
    finally:
        if proc is not None and (interrupted or command_code is None):
            command_code, stop_interrupted = _stop_and_collect(proc)
            interrupted = interrupted or stop_interrupted
        stopped = mono()
        stop_utc = utc_now()
        take("after", stopped - started)

    violations = _violations(samples, max_load)
    if not launched:
        violations.append("command could not be launched")
    if interrupted:
        violations.append("run was interrupted")
    loads = [s["loadavg_1m"] for s in samples if s["loadavg_1m"] is not None]
    gate_held = not violations
    if interrupted:
        exit_code = EXIT_INTERRUPTED
    elif any("loadavg" in v or "profile" in v for v in violations):
        exit_code = EXIT_GATE_BROKEN
    elif not launched or command_code != 0:
        exit_code = EXIT_COMMAND_FAILED
    else:
        exit_code = EXIT_OK
    return {
        "format": "oot-quiet-host-gate-1",
        "start_utc": start_utc,
        "stop_utc": stop_utc,
        "wall_seconds": round(stopped - started, 3),
        "interval_seconds": interval,
        "max_load_limit": max_load,
        "required_profile": REQUIRED_PROFILE,
        "samples": samples,
        "max_loadavg_1m": max(loads) if loads else None,
        "platform_profiles": sorted({s["platform_profile"] for s in samples if s["platform_profile"]}),
        "interrupted": interrupted,
        "command_exit_code": command_code,
        "gate_held": gate_held,
        "violations": violations,
        "exit_code": exit_code,
    }


def _stop_and_collect(proc):
    """Stop proc; return (exit code or None, whether another interrupt arrived meanwhile)."""
    interrupted = False
    for _ in range(3):
        try:
            _stop(proc)
            return proc.poll() if hasattr(proc, "poll") else proc.wait(timeout=5), interrupted
        except KeyboardInterrupt:
            interrupted = True
            try:
                proc.kill()
            except (OSError, KeyboardInterrupt):
                pass
        except (OSError, subprocess.TimeoutExpired):
            return None, interrupted
    return None, interrupted


METADATA_FORMATS = {
    # parse_gpu_pass_timing.py --metadata and compare_wait_gpu_samples.py each accept
    # an exact key set, so the fragment carries only the keys of the chosen tool.
    "parse": ("loadavg_1m", "platform_profile"),
    "compare": ("host_load", "profile"),
}


def metadata_fragment(result, fmt):
    """Measured host fields for one tool's metadata, or None if the gate broke."""
    if not result["gate_held"] or result["platform_profiles"] != [REQUIRED_PROFILE]:
        return None
    load_key, profile_key = METADATA_FORMATS[fmt]
    return {load_key: result["max_loadavg_1m"], profile_key: REQUIRED_PROFILE}


def merge_metadata(base, fragment):
    """Overlay measured values on caller metadata; measured values always win."""
    merged = dict(base)
    merged.update(fragment)
    return merged


def _write_json(path, value):
    """Atomically write `value` as formatted JSON via a `0600` sibling temporary file."""
    path = Path(path)
    # mkstemp creates a fresh 0600 file (O_EXCL), so a planted name or symlink is never followed.
    fd, temp = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(value, handle, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp, path)
    except BaseException:
        try:
            os.unlink(temp)
        except OSError:
            pass
        raise


def _read_base(path):
    """Read and validate the caller-supplied base metadata JSON object (<= 64 KiB)."""
    with open(path, "rb") as handle:
        raw = handle.read(MAX_BASE_BYTES + 1)
    if len(raw) > MAX_BASE_BYTES:
        raise ValueError("merge metadata exceeds the 64 KiB limit")
    data = json.loads(raw.decode("utf-8"))
    if not isinstance(data, dict):
        raise TypeError("merge metadata must be a JSON object")
    return data


def main(argv=None, *, read_load=read_loadavg_1m, read_profile=read_platform_profile):
    """CLI entrypoint running a command under the quiet-host gate and writing sidecar/metadata outputs."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--sidecar", type=Path, required=True, help="start/stop and samples JSON, always written")
    parser.add_argument("--metadata-out", type=Path, help="measured metadata JSON, written only if the gate held and the command succeeded")
    parser.add_argument("--metadata-format", choices=sorted(METADATA_FORMATS),
                        help="which tool the metadata is for: parse (parse_gpu_pass_timing.py --metadata) "
                             "or compare (compare_wait_gpu_samples.py)")
    parser.add_argument("--merge", type=Path, help="caller metadata JSON; measured fields overwrite it")
    parser.add_argument("--interval", type=float, default=1.0, help="seconds between samples while running")
    parser.add_argument("command", nargs=argparse.REMAINDER, help="-- command [args...]")
    args = parser.parse_args(argv)
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a command is required after --")
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be positive")
    if args.metadata_out and not args.metadata_format:
        parser.error("--metadata-out needs --metadata-format")
    if args.merge and not args.metadata_out:
        parser.error("--merge needs --metadata-out")
    if args.metadata_out:
        # Never leave metadata from an earlier run where a failed or interrupted run could be mistaken for it.
        Path(args.metadata_out).unlink(missing_ok=True)
    base = _read_base(args.merge) if args.merge else {}

    previous = signal.getsignal(signal.SIGTERM)
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        result = run_gate(command, read_load=read_load, read_profile=read_profile,
                          interval=args.interval)
    finally:
        signal.signal(signal.SIGTERM, previous)
    _write_json(args.sidecar, result)
    if args.metadata_out and result["exit_code"] == EXIT_OK:
        fragment = metadata_fragment(result, args.metadata_format)
        if fragment is not None:
            _write_json(args.metadata_out, merge_metadata(base, fragment))
    for item in result["violations"]:
        print(f"quiet host gate: {item}", file=sys.stderr)
    return result["exit_code"]


if __name__ == "__main__":
    sys.exit(main())
