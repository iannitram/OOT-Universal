#!/usr/bin/env python3
"""Run the two authored G2 fixture binaries on one explicit Android ARM64 target."""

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

ROOT = Path(__file__).resolve().parents[3]
FIXTURE_DIR = ROOT / "target" / "android-arm64-g2"
ADB_COMMAND_TIMEOUT_SECONDS = 15
TOKEN_RE = re.compile(r"[A-Za-z0-9]{32}\Z")
SERIAL_RE = re.compile(r"[A-Za-z0-9._:-]+\Z")


class ProbeError(RuntimeError):
    """The selected target did not satisfy the fixture execution contract."""


def _run(
    command: Sequence[str],
    timeout: float,
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]],
) -> subprocess.CompletedProcess[str]:
    """Execute `command` with `timeout`, raising `ProbeError` on launch failure, timeout, or non-zero exit."""
    try:
        # Run without a shell and capture full output so fixture stdout/stderr checks are exact.
        completed = runner(
            list(command), capture_output=True, text=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip()
        raise ProbeError(f"command exited {completed.returncode}: {Path(command[0]).name}: {detail}")
    return completed


def _adb(adb: str, serial: str, *args: str) -> list[str]:
    """Build an `adb -s <serial>` command targeting one explicit device."""
    return [adb, "-s", serial, *args]


def _require_arm64(abilist: str, machine: str) -> None:
    """Verify the target device reports `arm64-v8a` ABI support and `aarch64` architecture."""
    architectures = {item.strip() for item in abilist.split(",") if item.strip()}
    if "arm64-v8a" not in architectures:
        raise ProbeError(f"device ABI list does not include arm64-v8a: {abilist.strip()!r}")
    if machine.strip() != "aarch64":
        raise ProbeError(f"device uname -m is not aarch64: {machine.strip()!r}")


def run_fixtures(
    relink: Path,
    longshot: Path,
    serial: str,
    *,
    adb: str = "adb",
    timeout_seconds: float = 90,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    token_factory: Callable[[], str] = lambda: secrets.token_hex(16),
    monotonic: Callable[[], float] = time.monotonic,
) -> None:
    """Stage both G2 binaries into an exclusive `/data/local/tmp` dir on `serial`, run them, and verify cleanup."""
    if not isinstance(serial, str) or not SERIAL_RE.fullmatch(serial):
        raise ProbeError("an explicit valid ADB serial is required")
    if not math.isfinite(timeout_seconds) or timeout_seconds <= 0:
        raise ProbeError("timeout-seconds must be greater than zero")
    fixtures = (relink, longshot)
    for fixture in fixtures:
        if not fixture.is_file():
            raise ProbeError(f"fixture does not exist: {fixture}")

    deadline = monotonic() + timeout_seconds

    def call(*args: str) -> subprocess.CompletedProcess[str]:
        """Invoke `adb -s <serial>` bounded by `ADB_COMMAND_TIMEOUT_SECONDS` and the overall deadline."""
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError("overall device run timed out")
        return _run(
            _adb(adb, serial, *args),
            min(remaining, ADB_COMMAND_TIMEOUT_SECONDS),
            runner=runner,
        )

    # The supplied serial is the authorization boundary. Never discover or
    # select a target implicitly.
    if call("get-state").stdout.strip() != "device":
        raise ProbeError("selected ADB serial is not an online device")
    abilist = call("shell", "getprop", "ro.product.cpu.abilist").stdout
    machine = call("shell", "uname", "-m").stdout
    _require_arm64(abilist, machine)

    token = token_factory()
    if not isinstance(token, str) or not TOKEN_RE.fullmatch(token):
        raise ProbeError("staging token must be exactly 32 alphanumeric characters")
    remote_dir = f"/data/local/tmp/oot-g2-{token}"
    remote_relink = f"{remote_dir}/relink"
    remote_longshot = f"{remote_dir}/longshot"

    try:
        call("shell", "mkdir", "-m", "700", remote_dir)
    except ProbeError as exc:
        # mkdir is exclusive; without its confirmed success, ownership is unknown.
        raise ProbeError(f"could not confirm ownership of staging directory {remote_dir}: {exc}") from exc

    probe_error: ProbeError | None = None
    try:
        call("push", str(relink.resolve()), remote_relink)
        call("push", str(longshot.resolve()), remote_longshot)
        call("shell", "chmod", "700", remote_relink, remote_longshot)
        for candidate, remote in (("relink", remote_relink), ("longshot", remote_longshot)):
            completed = call("shell", remote)
            if completed.stdout != "" or completed.stderr != "":
                raise ProbeError(
                    f"{candidate} fixture must produce empty stdout and stderr; "
                    f"got stdout={completed.stdout!r}, stderr={completed.stderr!r}"
                )
    except ProbeError as exc:
        probe_error = exc
        raise
    finally:
        # Cleanup gets its own bounded budget even after the overall deadline.
        try:
            _run(
                _adb(adb, serial, "shell", "rm", "-rf", remote_dir),
                ADB_COMMAND_TIMEOUT_SECONDS,
                runner=runner,
            )
            _run(
                _adb(adb, serial, "shell", "test", "!", "-e", remote_dir),
                ADB_COMMAND_TIMEOUT_SECONDS,
                runner=runner,
            )
        except ProbeError as exc:
            detail = f"staging cleanup or verification failed for {remote_dir}: {exc}"
            if probe_error is not None:
                raise ProbeError(f"{probe_error}; {detail}") from probe_error
            raise ProbeError(detail) from exc

    print("PASS: both authored G2 fixtures returned exit 0 with empty stdout/stderr on selected Android ARM64 target")


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint running the Android ARM64 G2 fixtures and returning `0` on pass or `1` on failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True, help="explicit ADB device serial")
    parser.add_argument("--relink", type=Path, default=FIXTURE_DIR / "relink")
    parser.add_argument("--longshot", type=Path, default=FIXTURE_DIR / "longshot")
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--timeout-seconds", type=float, default=90)
    args = parser.parse_args(argv)
    try:
        run_fixtures(args.relink, args.longshot, args.serial, adb=args.adb,
                     timeout_seconds=args.timeout_seconds)
    except ProbeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
