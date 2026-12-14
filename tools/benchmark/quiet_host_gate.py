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
    fields = Path(path).read_text(encoding="ascii").split()
    if not fields:
        raise ValueError("loadavg is empty")
    load = float(fields[0])
    if not math.isfinite(load) or load < 0:
        raise ValueError("loadavg is not a finite nonnegative number")
    return load


def read_platform_profile(path=PROFILE_PATH):
    return Path(path).read_text(encoding="ascii").strip()


def _utc_now():
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def _sample(phase, offset, read_load, read_profile):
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
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def _violations(samples, max_load):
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
    samples = [_sample("before", 0.0, read_load, read_profile)]
    interrupted = False
    launched = False
    command_code = None
    proc = None
    try:
        proc = popen(command)
        launched = True
        while True:
            try:
                command_code = proc.wait(timeout=interval)
                break
            except subprocess.TimeoutExpired:
                samples.append(_sample("during", mono() - started, read_load, read_profile))
    except KeyboardInterrupt:
        interrupted = True
    except OSError:
        pass
    finally:
        if interrupted and proc is not None:
            command_code = _stop_and_collect(proc)
        stopped = mono()
        stop_utc = utc_now()
        samples.append(_sample("after", stopped - started, read_load, read_profile))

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
    try:
        _stop(proc)
        return proc.poll() if hasattr(proc, "poll") else proc.wait(timeout=5)
    except (OSError, subprocess.TimeoutExpired):
        return None


def metadata_fragment(result):
    """Measured host fields for the benchmark metadata, or None if the gate broke."""
    if not result["gate_held"] or result["platform_profiles"] != [REQUIRED_PROFILE]:
        return None
    load = result["max_loadavg_1m"]
    return {
        "loadavg_1m": load,
        "host_load": load,
        "platform_profile": REQUIRED_PROFILE,
        "profile": REQUIRED_PROFILE,
    }


def merge_metadata(base, fragment):
    """Overlay measured values on caller metadata; measured values always win."""
    merged = dict(base)
    merged.update(fragment)
    return merged


def _write_json(path, value):
    path = Path(path)
    temp = path.with_name(path.name + ".tmp")
    fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(value, handle, indent=2, sort_keys=True)
        handle.write("\n")
    os.replace(temp, path)


def _read_base(path):
    raw = Path(path).read_bytes()
    if len(raw) > MAX_BASE_BYTES:
        raise ValueError("merge metadata exceeds the 64 KiB limit")
    data = json.loads(raw.decode("utf-8"))
    if not isinstance(data, dict):
        raise TypeError("merge metadata must be a JSON object")
    return data


def main(argv=None, *, read_load=read_loadavg_1m, read_profile=read_platform_profile):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--sidecar", type=Path, required=True, help="start/stop and samples JSON, always written")
    parser.add_argument("--metadata-out", type=Path, help="measured metadata JSON, written only if the gate held")
    parser.add_argument("--merge", type=Path, help="caller metadata JSON; measured fields overwrite it")
    parser.add_argument("--interval", type=float, default=1.0, help="seconds between samples while running")
    parser.add_argument("command", nargs=argparse.REMAINDER, help="-- command [args...]")
    args = parser.parse_args(argv)
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a command is required after --")
    if not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("--interval must be positive")
    if args.merge and not args.metadata_out:
        parser.error("--merge needs --metadata-out")
    base = _read_base(args.merge) if args.merge else {}

    previous = signal.getsignal(signal.SIGTERM)
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        result = run_gate(command, read_load=read_load, read_profile=read_profile,
                          interval=args.interval)
    finally:
        signal.signal(signal.SIGTERM, previous)
    _write_json(args.sidecar, result)
    if args.metadata_out:
        fragment = metadata_fragment(result)
        if fragment is not None:
            _write_json(args.metadata_out, merge_metadata(base, fragment))
    for item in result["violations"]:
        print(f"quiet host gate: {item}", file=sys.stderr)
    return result["exit_code"]


if __name__ == "__main__":
    sys.exit(main())
