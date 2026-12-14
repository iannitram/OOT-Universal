#!/usr/bin/env python3
"""Run the authored Android ARM64 Vulkan probes on one authorized ADB target."""

from __future__ import annotations

import argparse
import math
import secrets
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from pathlib import Path

COMPUTE_RESULT = "compute dispatch wrote and mapped readback verified: 0x13579bdf"
ADB_COMMAND_TIMEOUT_SECONDS = 15
DRAW_RESULT = "offscreen triangle draw verified: center pixel red; corner pixel remains background"


class ProbeError(RuntimeError):
    pass


def _run(command: Sequence[str], timeout: float, *, runner: Callable[..., subprocess.CompletedProcess[str]]) -> str:
    """Execute `command` with `timeout`, raising `ProbeError` on failure or non-zero exit."""
    try:
        # Run without a shell and capture output so device and readback lines can be validated verbatim.
        completed = runner(list(command), capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip()
        raise ProbeError(f"command exited {completed.returncode}: {Path(command[0]).name}: {detail}")
    return completed.stdout


def _adb(adb: str, serial: str, *args: str) -> list[str]:
    """Build an `adb -s <serial>` argument list targeting one explicit device."""
    return [adb, "-s", serial, *args]


def _require_arm64(abilist: str, machine: str) -> None:
    """Verify the connected Android device supports `arm64-v8a` and reports `aarch64`."""
    if "arm64-v8a" not in {item.strip() for item in abilist.split(",") if item.strip()}:
        raise ProbeError(f"device ABI list does not include arm64-v8a: {abilist.strip()!r}")
    if machine.strip() != "aarch64":
        raise ProbeError(f"device uname -m is not aarch64: {machine.strip()!r}")


def _validate_result(output: str, expected: str, probe: str) -> None:
    """Verify `expected` appears as an exact line in the probe output."""
    if expected not in output.splitlines():
        raise ProbeError(f"{probe} probe did not publish the required readback result")


def _validate_hardware_device(output: str, probe: str) -> None:
    """Verify the probe selected a single integrated or discrete physical Vulkan GPU."""
    device_lines = [line for line in output.splitlines() if line.startswith("Vulkan device: ")]
    if len(device_lines) != 1:
        raise ProbeError(f"{probe} probe did not report exactly one selected Vulkan device")
    # The device name is free text; only the final reported type/API suffix
    # is authoritative, even if the name itself contains "type=" tokens.
    _, separator, suffix = device_lines[0].rpartition(" type=")
    fields = suffix.split()
    if (not separator or len(fields) < 2
            or fields[0] not in {"integrated", "discrete"}
            or not fields[1].startswith("API=")):
        raise ProbeError(f"{probe} probe did not select a physical integrated or discrete GPU")


def run_probes(
    compute: Path,
    draw: Path,
    compute_shader: Path,
    vertex_shader: Path,
    fragment_shader: Path,
    serial: str,
    *,
    adb: str = "adb",
    timeout_seconds: float = 90,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    token_factory: Callable[[], str] = lambda: secrets.token_hex(16),
) -> None:
    """Push the Vulkan compute and draw probes + SPIR-V shaders to `serial`, verify hardware readback, and clean up."""
    if not serial.strip():
        raise ProbeError("an explicit non-empty ADB serial is required")
    if not math.isfinite(timeout_seconds) or timeout_seconds <= 0:
        raise ProbeError("timeout-seconds must be greater than zero")
    inputs = (compute, draw, compute_shader, vertex_shader, fragment_shader)
    for path in inputs:
        if not path.is_file():
            raise ProbeError(f"fixture does not exist: {path}")

    deadline = time.monotonic() + timeout_seconds

    def call(*args: str) -> str:
        """Invoke `adb -s <serial>` capped by `ADB_COMMAND_TIMEOUT_SECONDS` and the overall deadline."""
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ProbeError("overall device run timed out")
        return _run(_adb(adb, serial, *args), min(remaining, ADB_COMMAND_TIMEOUT_SECONDS), runner=runner)

    # The serial is the operator's authorization boundary: never discover or
    # select another device implicitly.
    if call("get-state").strip() != "device":
        raise ProbeError("selected ADB serial is not an online device")
    _require_arm64(call("shell", "getprop", "ro.product.cpu.abilist"), call("shell", "uname", "-m"))

    remote_dir = f"/data/local/tmp/oot-vulkan-{token_factory()}"
    remote_files = {
        "compute": f"{remote_dir}/vulkan-compute-probe",
        "draw": f"{remote_dir}/vulkan-draw-probe",
        "compute_shader": f"{remote_dir}/compute.spv",
        "vertex_shader": f"{remote_dir}/triangle.vert.spv",
        "fragment_shader": f"{remote_dir}/triangle.frag.spv",
    }
    try:
        call("shell", "mkdir", "-m", "700", remote_dir)
    except ProbeError as exc:
        raise ProbeError(f"could not confirm ownership of staging directory {remote_dir}: {exc}") from exc

    probe_error = None
    try:
        for key, local in zip(remote_files, inputs):
            call("push", str(local.resolve()), remote_files[key])
        call("shell", "chmod", "700", remote_files["compute"], remote_files["draw"])
        compute_output = call("shell", remote_files["compute"], "--hardware", remote_files["compute_shader"])
        _validate_hardware_device(compute_output, "compute")
        _validate_result(compute_output, COMPUTE_RESULT, "compute")
        draw_output = call("shell", remote_files["draw"], "--hardware", remote_files["vertex_shader"], remote_files["fragment_shader"])
        _validate_hardware_device(draw_output, "draw")
        _validate_result(draw_output, DRAW_RESULT, "draw")
    except ProbeError as exc:
        probe_error = exc
        raise
    finally:
        # Cleanup needs its own bounded budget even if the probe run timed out.
        try:
            _run(
                _adb(adb, serial, "shell", "rm", "-rf", remote_dir),
                ADB_COMMAND_TIMEOUT_SECONDS,
                runner=runner,
            )
        except ProbeError as exc:
            detail = f"staging cleanup failed for {remote_dir}: {exc}"
            if probe_error is not None:
                raise ProbeError(f"{probe_error}; {detail}") from probe_error
            raise ProbeError(detail) from exc

    print(compute_output.rstrip())
    print(draw_output.rstrip())
    print("PASS: Android ARM64 Vulkan compute and draw readback verified on the selected device")


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint parsing probe/shader/serial flags and returning `0` on pass or `1` on failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--compute", required=True, type=Path)
    parser.add_argument("--draw", required=True, type=Path)
    parser.add_argument("--compute-shader", required=True, type=Path)
    parser.add_argument("--vertex-shader", required=True, type=Path)
    parser.add_argument("--fragment-shader", required=True, type=Path)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--timeout-seconds", type=float, default=90)
    args = parser.parse_args(argv)
    try:
        run_probes(args.compute, args.draw, args.compute_shader, args.vertex_shader,
                   args.fragment_shader, args.serial, adb=args.adb,
                   timeout_seconds=args.timeout_seconds)
    except ProbeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
