#!/usr/bin/env python3
"""Install and run the synthetic ABI probe on one explicitly selected device."""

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

PACKAGE = "dev.ootuniversal.abiprobe"
COMPONENT = f"{PACKAGE}/android.app.NativeActivity"
LOG_TAG = "OotAbiProbe"
RESULT_PREFIX = "OOT_ABI_RESULT="


class ProbeError(RuntimeError):
    pass


def _run(
    command: Sequence[str],
    timeout: float,
    *,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    allow_no_match: bool = False,
) -> str:
    """Execute `command` with `timeout`, raising `ProbeError` on non-zero exit unless `allow_no_match`."""
    try:
        # Capture stdout/stderr without shell expansion so device diagnostics stay bounded.
        completed = runner(
            list(command), capture_output=True, text=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if (allow_no_match and completed.returncode == 1
            and not completed.stdout.strip() and not completed.stderr.strip()):
        return ""
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip()
        raise ProbeError(f"command exited {completed.returncode}: {Path(command[0]).name}: {detail}")
    return completed.stdout


def _adb(adb: str, serial: str, *args: str) -> list[str]:
    """Build an `adb -s <serial>` argument list targeting one explicit device."""
    return [adb, "-s", serial, *args]


def _require_arm64(abilist: str, machine: str) -> None:
    """Verify the connected Android target supports `arm64-v8a` and runs `aarch64`."""
    architectures = {item.strip() for item in abilist.split(",") if item.strip()}
    if "arm64-v8a" not in architectures:
        raise ProbeError(f"device ABI list does not include arm64-v8a: {abilist.strip()!r}")
    if machine.strip() != "aarch64":
        raise ProbeError(f"device uname -m is not aarch64: {machine.strip()!r}")


def _result_for_pid(logcat: str, pid: int, run_id: str) -> str | None:
    """Extract `PASS` or `FAIL` for the matching `pid` and `run_id` from `logcat` output."""
    # brief format is `I/Tag( 1234): message`; require the full result line and
    # the PID of this freshly installed app process.
    pattern = re.compile(
        rf"^I/{re.escape(LOG_TAG)}\([ \t]*{pid}\):[ \t]*"
        rf"{re.escape(RESULT_PREFIX + run_id + ':')}(PASS|FAIL)$",
        re.MULTILINE,
    )
    match = pattern.search(logcat)
    return match.group(1) if match else None


def run_probe(
    apk: Path,
    serial: str,
    *,
    adb: str = "adb",
    aapt2: str = "aapt2",
    timeout_seconds: float = 90,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    monotonic: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
) -> None:
    """Verify the APK badging, install onto `serial`, launch `NativeActivity`, and await the PID result."""
    if not serial.strip():
        raise ProbeError("an explicit non-empty ADB serial is required")
    if not math.isfinite(timeout_seconds) or timeout_seconds <= 0:
        raise ProbeError("timeout-seconds must be greater than zero")
    apk = apk.resolve()
    if not apk.is_file():
        raise ProbeError(f"APK does not exist: {apk}")

    # Inspect APK metadata offline with aapt2 before touching the target device.
    badging = _run([aapt2, "dump", "badging", str(apk)], 10, runner=runner)
    package_match = re.search(r"^package: name='([^']+)'", badging, re.MULTILINE)
    if package_match is None or package_match.group(1) != PACKAGE:
        actual = package_match.group(1) if package_match else "<missing>"
        raise ProbeError(f"APK package must be {PACKAGE}; found {actual}")

    deadline = monotonic() + timeout_seconds

    def call(*args: str, timeout: float = 10, allow_no_match: bool = False) -> str:
        """Invoke `adb -s <serial>` capped by the remaining overall run deadline."""
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError("overall device run timed out")
        return _run(
            _adb(adb, serial, *args), min(remaining, timeout),
            runner=runner, allow_no_match=allow_no_match,
        )

    def pidof() -> int | None:
        """Return the single running PID for `PACKAGE`, or `None` if not running."""
        output = call("shell", "pidof", PACKAGE, allow_no_match=True).strip()
        if not output:
            return None
        if not re.fullmatch(r"[1-9][0-9]*", output):
            raise ProbeError(f"expected one NativeActivity process ID, got {output!r}")
        return int(output)

    if call("get-state").strip() != "device":
        raise ProbeError("selected ADB serial is not an online device")
    abilist = call("shell", "getprop", "ro.product.cpu.abilist")
    machine = call("shell", "uname", "-m")
    _require_arm64(abilist, machine)

    current_user_output = call("shell", "am", "get-current-user").strip()
    if not re.fullmatch(r"[0-9]+", current_user_output):
        raise ProbeError(f"could not determine current Android user: {current_user_output!r}")
    user = current_user_output
    known_packages = call("shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE)
    if f"package:{PACKAGE}" in known_packages.splitlines():
        raise ProbeError(f"refusing to replace an existing package installation: {PACKAGE}")

    owns_install = False
    probe_passed = False
    try:
        # Android's package installer defaults to replacement. Disable it at commit.
        install_result = call("install", "-R", "--user", user, str(apk), timeout=45)
        if "Success" not in install_result.splitlines():
            raise ProbeError(f"adb install did not confirm success: {install_result.strip()!r}")
        owns_install = True

        run_id = secrets.token_hex(16)
        if pidof() is not None:
            raise ProbeError("NativeActivity process was already running before launch")
        launch = call("shell", "am", "start", "--user", user, "-W", "-n", COMPONENT,
                      "--es", "oot_abi_run_id", run_id)
        if "Status: ok" not in launch.splitlines() or any(
            line.startswith(("Error:", "Warning:")) for line in launch.splitlines()
        ):
            raise ProbeError(f"NativeActivity did not launch successfully: {launch.strip()!r}")
        pid: int | None = None
        while monotonic() < deadline:
            pid = pidof()
            if pid is not None:
                break
            sleep(min(0.25, max(0.0, deadline - monotonic())))
        if pid is None:
            raise ProbeError("NativeActivity process did not start before timeout")

        while monotonic() < deadline:
            logcat = call("logcat", "-d", "-v", "brief", "-s", f"{LOG_TAG}:I", "*:S")
            result = _result_for_pid(logcat, pid, run_id)
            if result == "FAIL":
                raise ProbeError("synthetic C/Rust ABI driver reported failure")
            if result == "PASS":
                probe_passed = True
                break
            # Fail promptly if the process exited without publishing completion.
            if pidof() != pid:
                raise ProbeError("NativeActivity exited before publishing the ABI result")
            sleep(min(0.5, max(0.0, deadline - monotonic())))
        if not probe_passed:
            raise ProbeError("timed out waiting for exact ABI completion log from the app PID")
    finally:
        if owns_install:
            try:
                # The package was absent at preflight, so this removes only our fixture.
                cleanup = _run(_adb(adb, serial, "shell", "pm", "uninstall", "--user", user,
                                    PACKAGE), 15, runner=runner)
                if "Success" not in cleanup.splitlines():
                    raise ProbeError(f"uninstall did not confirm success: {cleanup.strip()!r}")
            except ProbeError as exc:
                if probe_passed:
                    raise ProbeError(f"probe passed but fixture cleanup failed: {exc}") from exc
                print(f"cleanup failed: {exc}", file=sys.stderr)
    print("PASS: synthetic C/Rust ABI driver completed on the selected Android ARM64 device")


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint parsing `--apk`/`--serial` flags and returning `0` on pass or `1` on failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", required=True, type=Path, help="signed synthetic ABI APK")
    parser.add_argument("--serial", required=True, help="explicit adb device serial")
    parser.add_argument("--adb", default="adb", help="adb executable (default: adb on PATH)")
    parser.add_argument("--aapt2", default="aapt2", help="aapt2 executable (default: aapt2 on PATH)")
    parser.add_argument("--timeout-seconds", type=float, default=90)
    args = parser.parse_args(argv)
    try:
        run_probe(args.apk, args.serial, adb=args.adb, aapt2=args.aapt2,
                  timeout_seconds=args.timeout_seconds)
    except ProbeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
