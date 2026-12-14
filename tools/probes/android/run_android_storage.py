#!/usr/bin/env python3
"""Run the synthetic app-private storage probe on one explicit ARM64 target."""
from __future__ import annotations

import argparse
import hashlib
import math
import re
import secrets
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from pathlib import Path

PACKAGE = "dev.ootuniversal.storageprobe"
COMPONENT = f"{PACKAGE}/android.app.NativeActivity"
TAG = "OotStorageProbe"
PREFIX = "OOT_STORAGE_RESULT="


class ProbeError(RuntimeError):
    pass


def _run(
    command: Sequence[str], timeout: float, runner: Callable[..., subprocess.CompletedProcess[str]],
    *, allow_no_match: bool = False,
) -> str:
    """Execute `command` with `timeout`, raising `ProbeError` on failure unless `allow_no_match`."""
    try:
        # Capture stdout/stderr without shell expansion so logcat and pm checks stay bounded.
        result = runner(list(command), capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if allow_no_match and result.returncode == 1 and not result.stdout.strip() and not result.stderr.strip():
        return ""
    if result.returncode:
        raise ProbeError(f"command exited {result.returncode}: {Path(command[0]).name}: {(result.stderr or result.stdout).strip()}")
    return result.stdout


def _result(logcat: str, pid: int, nonce: str) -> str | None:
    """Extract `PASS` or `FAIL` for `pid` and `nonce` from `logcat` output."""
    pattern = rf"^I/{TAG}\([ \t]*{pid}\):[ \t]*{re.escape(PREFIX + nonce + ':')}(PASS|FAIL)$"
    match = re.search(pattern, logcat, re.MULTILINE)
    return match.group(1) if match else None


def run_probe(
    apk: Path, serial: str, *, adb: str = "adb", aapt2: str = "aapt2", timeout_seconds: float = 120,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    monotonic: Callable[[], float] = time.monotonic, sleep: Callable[[float], None] = time.sleep,
) -> None:
    """Verify the storage probe APK, install/run it on `serial`, await the PID/nonce result, and uninstall."""
    if not serial.strip():
        raise ProbeError("an explicit non-empty ADB serial is required")
    if not math.isfinite(timeout_seconds) or timeout_seconds <= 0:
        raise ProbeError("timeout-seconds must be greater than zero")
    apk = apk.resolve()
    if not apk.is_file():
        raise ProbeError(f"APK does not exist: {apk}")
    digest = hashlib.sha256(apk.read_bytes()).hexdigest()
    # Inspect APK package metadata offline with aapt2 before touching the target device.
    badging = _run([aapt2, "dump", "badging", str(apk)], 10, runner)
    package = re.search(r"^package: name='([^']+)'", badging, re.MULTILINE)
    if package is None or package.group(1) != PACKAGE:
        raise ProbeError(f"APK package must be {PACKAGE}")
    if "native-code: 'arm64-v8a'" not in badging.splitlines():
        raise ProbeError("APK must contain the arm64-v8a native library")

    deadline = monotonic() + timeout_seconds

    def call(*args: str, timeout: float = 10, allow_no_match: bool = False) -> str:
        """Invoke `adb -s <serial>` capped by the remaining overall deadline."""
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError("overall device run timed out")
        return _run([adb, "-s", serial, *args], min(timeout, remaining), runner,
                    allow_no_match=allow_no_match)

    if call("get-state").strip() != "device":
        raise ProbeError("selected ADB serial is not online")
    abilist = {item.strip() for item in call("shell", "getprop", "ro.product.cpu.abilist").split(",")}
    machine = call("shell", "uname", "-m").strip()
    if "arm64-v8a" not in abilist or machine != "aarch64":
        raise ProbeError("selected target is not ARM64")
    user = call("shell", "am", "get-current-user").strip()
    if not re.fullmatch(r"[0-9]+", user):
        raise ProbeError(f"could not determine current user: {user!r}")
    listed = call("shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE)
    if f"package:{PACKAGE}" in listed.splitlines():
        raise ProbeError("refusing to replace existing package installation")
    if call("shell", "pidof", PACKAGE, allow_no_match=True).strip():
        raise ProbeError("refusing to run while a fixture process is already present")

    owned = False
    passed = False
    primary_error: ProbeError | None = None
    try:
        installed = call("install", "-R", "--user", user, str(apk), timeout=45)
        if installed.splitlines() not in (["Success"], ["Performing Streamed Install", "Success"]):
            raise ProbeError("install result was ambiguous; fixture ownership was not assumed")
        owned = True
        nonce = secrets.token_hex(16)
        launch = call("shell", "am", "start", "--user", user, "-W", "-n", COMPONENT,
                      "--es", "oot_storage_run_id", nonce)
        if "Status: ok" not in launch.splitlines() or any(
            line.startswith(("Error:", "Warning:")) for line in launch.splitlines()
        ):
            raise ProbeError("NativeActivity launch failed")
        pid = None
        while monotonic() < deadline:
            found = call("shell", "pidof", PACKAGE, allow_no_match=True).strip()
            if found:
                if not re.fullmatch(r"[1-9][0-9]*", found):
                    raise ProbeError("expected one app process ID")
                pid = int(found)
                break
            sleep(min(.2, max(0.0, deadline - monotonic())))
        if pid is None:
            raise ProbeError("app process did not start")
        while monotonic() < deadline:
            result = _result(call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:I", "*:S"), pid, nonce)
            if result == "FAIL":
                raise ProbeError("storage helper reported failure")
            if result == "PASS":
                passed = True
                break
            sleep(min(.4, max(0.0, deadline - monotonic())))
        if not passed:
            raise ProbeError("timed out waiting for exact PID and nonce result")
    except ProbeError as exc:
        primary_error = exc
    finally:
        if owned:
            try:
                removed = _run([adb, "-s", serial, "shell", "pm", "uninstall", "--user", user, PACKAGE], 20, runner)
                if removed.splitlines() != ["Success"]:
                    raise ProbeError("owned fixture uninstall failed")
                remaining = _run([adb, "-s", serial, "shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE], 10, runner)
                if f"package:{PACKAGE}" in remaining.splitlines():
                    raise ProbeError("owned fixture cleanup verification failed")
            except ProbeError as cleanup_error:
                if primary_error is None:
                    raise
                print(f"cleanup also failed: {cleanup_error}", file=sys.stderr)
    if primary_error is not None:
        raise primary_error
    print(f"PASS: storage probe completed and package cleanup verified; APK SHA-256 {digest}")


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint parsing APK/serial flags and returning `0` on pass or `1` on failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", required=True, type=Path)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--aapt2", default="aapt2")
    parser.add_argument("--timeout-seconds", type=float, default=120)
    args = parser.parse_args(argv)
    try:
        run_probe(args.apk, args.serial, adb=args.adb, aapt2=args.aapt2, timeout_seconds=args.timeout_seconds)
    except ProbeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
