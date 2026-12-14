#!/usr/bin/env python3
"""Run the synthetic shared-library loader checks on one selected Android ARM64 device."""

from __future__ import annotations

import argparse
import math
import re
import secrets
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from pathlib import Path

ADB_COMMAND_TIMEOUT_SECONDS = 15
SUCCESS_RESULT = (
    "PASS: transform(42) = 324508661; version 1; missing symbol rejected; dlclose passed"
)


class ProbeError(RuntimeError):
    pass


def _run(
    command: Sequence[str],
    timeout: float,
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]],
    expected_returncode: int = 0,
) -> str:
    """Execute `command` with `timeout`, asserting `expected_returncode` and returning stdout (or stderr on non-zero)."""
    try:
        # Capture stdout/stderr directly so both success and dlopen-failure checks see exact output.
        completed = runner(
            list(command), capture_output=True, text=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if completed.returncode != expected_returncode:
        detail = completed.stderr.strip() or completed.stdout.strip()
        raise ProbeError(
            f"command exited {completed.returncode}: {Path(command[0]).name}: {detail}"
        )
    if expected_returncode != 0 and completed.stdout:
        raise ProbeError("expected failing loader command to leave stdout empty")
    return completed.stdout if expected_returncode == 0 else completed.stderr


def _adb(adb: str, serial: str, *args: str) -> list[str]:
    """Build an `adb -s <serial>` argument list targeting one explicit device."""
    return [adb, "-s", serial, *args]


def _require_arm64(abilist: str, machine: str) -> None:
    """Verify the target device reports `arm64-v8a` ABI support and `aarch64` architecture."""
    architectures = {item.strip() for item in abilist.split(",") if item.strip()}
    if "arm64-v8a" not in architectures:
        raise ProbeError(f"device ABI list does not include arm64-v8a: {abilist.strip()!r}")
    if machine.strip() != "aarch64":
        raise ProbeError(f"device uname -m is not aarch64: {machine.strip()!r}")


def _validate_success(output: str) -> None:
    """Verify the loader printed the exact expected `SUCCESS_RESULT` line."""
    if output.splitlines() != [SUCCESS_RESULT]:
        raise ProbeError("loader did not publish the exact synthetic success result")


def _validate_missing_library(output: str, missing_path: str) -> None:
    """Verify stderr reports an Android `dlopen` not-found failure for `missing_path`."""
    lines = output.splitlines()
    expected_prefix = f'dlopen failed: library "{missing_path}" '
    rejected = False
    for line in lines:
        # Android may wrap the linker diagnostic in another "dlopen failed:"
        # prefix. Remove only repeated wrappers before checking the exact path.
        while line.startswith("dlopen failed: dlopen failed:"):
            line = line[len("dlopen failed: "):]
        if (line.startswith(expected_prefix)
                and line[len(expected_prefix):].lower().startswith("not found")):
            rejected = True
            break
    if not rejected:
        raise ProbeError("loader did not reject the missing library through dlopen")


def run_probe(
    loader: Path,
    library: Path,
    serial: str,
    *,
    adb: str = "adb",
    timeout_seconds: float = 90,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    token_factory: Callable[[], str] = lambda: secrets.token_hex(16),
    monotonic: Callable[[], float] = time.monotonic,
) -> None:
    """Push the loader and shared library to an exclusive device dir, run positive/negative `dlopen` checks, and clean up."""
    if not serial.strip():
        raise ProbeError("an explicit non-empty ADB serial is required")
    if not math.isfinite(timeout_seconds) or timeout_seconds <= 0:
        raise ProbeError("timeout-seconds must be greater than zero")
    for path in (loader, library):
        if not path.is_file():
            raise ProbeError(f"fixture does not exist: {path}")

    deadline = monotonic() + timeout_seconds

    def call(*args: str, expected_returncode: int = 0) -> str:
        """Invoke `adb -s <serial>` capped by `ADB_COMMAND_TIMEOUT_SECONDS` and the overall deadline."""
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError("overall device run timed out")
        return _run(
            _adb(adb, serial, *args), min(remaining, ADB_COMMAND_TIMEOUT_SECONDS),
            runner=runner, expected_returncode=expected_returncode,
        )

    if call("get-state").strip() != "device":
        raise ProbeError("selected ADB serial is not an online device")
    _require_arm64(
        call("shell", "getprop", "ro.product.cpu.abilist"),
        call("shell", "uname", "-m"),
    )

    staging_token = token_factory()
    if not isinstance(staging_token, str) or re.fullmatch(r"[A-Za-z0-9]+", staging_token) is None:
        raise ProbeError("staging token must contain only ASCII letters and digits")

    remote_dir = f"/data/local/tmp/oot-shared-library-{staging_token}"
    remote_loader = f"{remote_dir}/oot-shared-loader"
    remote_library = f"{remote_dir}/liboot_probe.so"
    missing_library = f"{remote_dir}/liboot_probe_missing.so"
    try:
        call("shell", "mkdir", "-m", "700", remote_dir)
    except ProbeError as exc:
        # A failed or timed-out mkdir does not prove that this path belongs to
        # this invocation, so avoid deleting a directory we cannot own.
        raise ProbeError(f"could not confirm ownership of staging directory {remote_dir}: {exc}") from exc

    probe_error: ProbeError | None = None
    try:
        call("push", str(loader.resolve()), remote_loader)
        call("push", str(library.resolve()), remote_library)
        call("shell", "chmod", "700", remote_loader)
        call("shell", "chmod", "600", remote_library)

        success = call("shell", remote_loader, remote_library)
        _validate_success(success)

        missing = call("shell", remote_loader, missing_library, expected_returncode=1)
        _validate_missing_library(missing, missing_library)
    except ProbeError as exc:
        probe_error = exc
        raise
    finally:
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

    print(SUCCESS_RESULT)
    print("PASS: missing library rejected by the Android ARM64 loader")


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint parsing loader/library/serial flags and returning `0` on pass or `1` on failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True, help="explicit adb device serial")
    parser.add_argument("--loader", required=True, type=Path, help="Android ARM64 loader executable")
    parser.add_argument("--library", required=True, type=Path, help="Android ARM64 synthetic library")
    parser.add_argument("--adb", default="adb", help="adb executable (default: adb on PATH)")
    parser.add_argument("--timeout-seconds", type=float, default=90)
    args = parser.parse_args(argv)
    try:
        run_probe(args.loader, args.library, args.serial, adb=args.adb,
                  timeout_seconds=args.timeout_seconds)
    except ProbeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
