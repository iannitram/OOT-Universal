#!/usr/bin/env python3
"""Run the authored in-app TinyCC fixture on the explicitly selected tablet."""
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

PACKAGE = "dev.ootuniversal.compilerprobe"
PROCESS = f"{PACKAGE}:compiler"
COMPONENT = f"{PACKAGE}/android.app.NativeActivity"
TAG = "OotCompilerProbe"
PREFIX = "OOT_COMPILER_RESULT="


class ProbeError(RuntimeError):
    """The selected compiler fixture did not meet its execution contract."""


def _run(command: Sequence[str], timeout: float,
         runner: Callable[..., subprocess.CompletedProcess[str]]) -> str:
    try:
        result = runner(list(command), capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if result.returncode:
        detail = (result.stderr or result.stdout).strip()
        raise ProbeError(f"command exited {result.returncode}: {Path(command[0]).name}: {detail}")
    return result.stdout


def _allow_no_match(command: Sequence[str], timeout: float,
                    runner: Callable[..., subprocess.CompletedProcess[str]]) -> str:
    try:
        result = runner(list(command), capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if result.returncode == 1 and not result.stdout.strip() and not result.stderr.strip():
        return ""
    if result.returncode:
        detail = (result.stderr or result.stdout).strip()
        raise ProbeError(f"command exited {result.returncode}: {Path(command[0]).name}: {detail}")
    return result.stdout


def _result(logcat: str, nonce: str) -> tuple[int, str] | None:
    pattern = rf"^I/{TAG}\([ \t]*([1-9][0-9]*)\):[ \t]*{re.escape(PREFIX + nonce + ':')}(PASS|FAIL)$"
    match = re.search(pattern, logcat, re.MULTILINE)
    return (int(match.group(1)), match.group(2)) if match else None


def _started_pid(logcat: str, nonce: str) -> int | None:
    pattern = rf"^I/{TAG}\([ \t]*([1-9][0-9]*)\):[ \t]*OOT_COMPILER_STARTED={re.escape(nonce)}$"
    match = re.search(pattern, logcat, re.MULTILINE)
    return int(match.group(1)) if match else None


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
    token_factory: Callable[[], str] = lambda: secrets.token_hex(16),
) -> None:
    if not isinstance(serial, str) or not re.fullmatch(r"[A-Za-z0-9._:-]+", serial):
        raise ProbeError("an explicit valid ADB serial is required")
    if not math.isfinite(timeout_seconds) or not 5 <= timeout_seconds <= 600:
        raise ProbeError("timeout-seconds must be between 5 and 600")
    apk = apk.resolve()
    if not apk.is_file():
        raise ProbeError(f"APK does not exist: {apk}")
    digest = hashlib.sha256(apk.read_bytes()).hexdigest()
    badging = _run([aapt2, "dump", "badging", str(apk)], 10, runner)
    package_line = next((line for line in badging.splitlines() if line.startswith("package: name='")), "")
    if not package_line.startswith(f"package: name='{PACKAGE}' "):
        raise ProbeError(f"APK package must be {PACKAGE}")
    if "native-code: 'arm64-v8a'" not in badging.splitlines():
        raise ProbeError("APK must contain the arm64-v8a ABI")

    deadline = monotonic() + timeout_seconds

    def call(*args: str, timeout: float = 10, allow_no_match: bool = False) -> str:
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError("overall compiler device run timed out")
        command = [adb, "-s", serial, *args]
        run = _allow_no_match if allow_no_match else _run
        return run(command, min(timeout, remaining), runner)

    def stop_worker() -> None:
        _run([adb, "-s", serial, "shell", "am", "force-stop", "--user", user, PACKAGE], 15, runner)
        stop_deadline = monotonic() + 15
        while monotonic() < stop_deadline:
            process = _allow_no_match([adb, "-s", serial, "shell", "pidof", PROCESS], 5, runner).strip()
            if not process:
                return
            if not re.fullmatch(r"[1-9][0-9]*(?:[ \t]+[1-9][0-9]*)*", process):
                raise ProbeError("compiler worker PID response was ambiguous after force-stop")
            sleep(0.2)
        raise ProbeError("compiler worker process survived force-stop deadline")

    if call("get-state").strip() != "device":
        raise ProbeError("selected ADB serial is not an online device")
    model = call("shell", "getprop", "ro.product.model").strip()
    abi = call("shell", "getprop", "ro.product.cpu.abilist").strip().split(",")
    machine = call("shell", "uname", "-m").strip()
    api = call("shell", "getprop", "ro.build.version.sdk").strip()
    emulator = call("shell", "getprop", "ro.kernel.qemu").strip()
    if model != "SM-X840" or "arm64-v8a" not in abi or machine != "aarch64" or api != "37" or emulator == "1":
        raise ProbeError("selected device is not the authorized physical SM-X840 ARM64 API 37 target")
    user = call("shell", "am", "get-current-user").strip()
    if not re.fullmatch(r"[0-9]+", user):
        raise ProbeError("could not determine the current Android user")
    installed = call("shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE)
    if f"package:{PACKAGE}" in installed.splitlines():
        raise ProbeError("refusing to replace a pre-existing compiler probe installation")
    if call("shell", "pidof", PROCESS, allow_no_match=True).strip():
        raise ProbeError("refusing to run while a compiler probe process is already present")

    owned = False
    passed = False
    primary_error: ProbeError | None = None
    nonce = token_factory()
    if not re.fullmatch(r"[0-9a-f]{32}", nonce):
        raise ProbeError("run nonce must be 32 lowercase hexadecimal characters")
    try:
        install_output = call("install", "-R", "--user", user, str(apk.resolve()), timeout=45)
        if install_output.splitlines() not in (["Success"], ["Performing Streamed Install", "Success"]):
            raise ProbeError("install result was ambiguous; fixture ownership was not assumed")
        owned = True
        launch = call("shell", "am", "start", "--user", user, "-W", "-n", COMPONENT,
                      "--es", "oot_compiler_run_id", nonce, timeout=30)
        if "Status: ok" not in launch.splitlines() or any(
            line.startswith(("Error:", "Warning:")) for line in launch.splitlines()
        ):
            raise ProbeError("NativeActivity launch failed")
        while monotonic() < deadline:
            result = _result(call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S"), nonce)
            if result is not None:
                _, status = result
                if status != "PASS":
                    raise ProbeError("in-app compiler fixture reported failure")
                passed = True
                break
            sleep(min(0.35, max(0.0, deadline - monotonic())))
        if not passed:
            raise ProbeError("timed out waiting for the exact in-app compiler result")
        stop_worker()

        cancel_nonce = token_factory()
        if not re.fullmatch(r"[0-9a-f]{32}", cancel_nonce) or cancel_nonce == nonce:
            raise ProbeError("cancellation run nonce must be a distinct 32-character lowercase hex value")
        call("shell", "am", "start", "--user", user, "-n", COMPONENT,
             "--es", "oot_compiler_run_id", cancel_nonce,
             "--ez", "oot_compiler_cancel_test", "true", timeout=15)
        cancel_start_deadline = min(deadline, monotonic() + 15)
        worker_pid = None
        while monotonic() < cancel_start_deadline:
            logcat = call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S")
            started_pid = _started_pid(logcat, cancel_nonce)
            process = call("shell", "pidof", PROCESS, allow_no_match=True).strip()
            if started_pid is not None and process:
                if not re.fullmatch(r"[1-9][0-9]*", process) or int(process) != started_pid:
                    raise ProbeError("cancellation process did not match the exact NativeActivity PID")
                worker_pid = started_pid
                break
            sleep(min(0.15, max(0.0, cancel_start_deadline - monotonic())))
        if worker_pid is None:
            raise ProbeError("cancellation fixture did not reach its bounded worker process")

        # The authored fixture deliberately loops for input 99. Prove the
        # isolated app process remains alive, then hard-cancel it through Android.
        cancel_until = min(deadline, monotonic() + 2.0)
        while monotonic() < cancel_until:
            process = call("shell", "pidof", PROCESS, allow_no_match=True).strip()
            if process != str(worker_pid):
                raise ProbeError("cancellation worker exited before the timeout kill")
            if _result(call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S"), cancel_nonce) is not None:
                raise ProbeError("non-returning cancellation fixture unexpectedly produced a result")
            sleep(min(0.2, max(0.0, cancel_until - monotonic())))
        stop_worker()
        if _result(call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S"), cancel_nonce) is not None:
            raise ProbeError("cancelled worker produced a completion result after process termination")
    except ProbeError as exc:
        primary_error = exc
    finally:
        if owned:
            cleanup_errors: list[str] = []
            try:
                stop_worker()
            except ProbeError as cleanup_error:
                cleanup_errors.append(str(cleanup_error))
            try:
                removed = _run([adb, "-s", serial, "shell", "pm", "uninstall", "--user", user, PACKAGE], 20, runner)
                if removed.splitlines() != ["Success"]:
                    cleanup_errors.append("owned compiler fixture uninstall failed")
            except ProbeError as cleanup_error:
                cleanup_errors.append(str(cleanup_error))
            try:
                remaining = _run([adb, "-s", serial, "shell", "pm", "list", "packages", "--user", user,
                                  "-u", PACKAGE], 10, runner)
                if f"package:{PACKAGE}" in remaining.splitlines():
                    cleanup_errors.append("owned compiler fixture cleanup verification failed")
            except ProbeError as cleanup_error:
                cleanup_errors.append(str(cleanup_error))
            if cleanup_errors:
                cleanup_error = ProbeError("; ".join(cleanup_errors))
                if primary_error is None:
                    raise cleanup_error
                print(f"cleanup also failed: {cleanup_error}", file=sys.stderr)
    if primary_error is not None:
        raise primary_error
    print(f"PASS: authored C compiled and returned 40; isolated worker cancellation and package cleanup verified; APK SHA-256 {digest}")


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", type=Path, default=Path("target/android-compiler/OotCompilerProbe.apk"))
    parser.add_argument("--serial", required=True, help="explicit previously authorized tablet serial")
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--aapt2", default="aapt2")
    parser.add_argument("--timeout-seconds", type=float, default=90)
    args = parser.parse_args(argv)
    try:
        run_probe(args.apk, args.serial, adb=args.adb, aapt2=args.aapt2, timeout_seconds=args.timeout_seconds)
    except ProbeError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
