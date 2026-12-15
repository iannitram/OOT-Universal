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
STARTED_PREFIX = "OOT_COMPILER_STARTED="
INVOKING_PREFIX = "OOT_COMPILER_INVOKING="
PREFIX = "OOT_COMPILER_RESULT="
CANCEL_DWELL_SECONDS = 2.0
FORCE_STOP_TIMEOUT_SECONDS = 15.0
WORKER_EXIT_GRACE_SECONDS = 15.0
UNINSTALL_GRACE_SECONDS = 20.0
CLEANUP_VERIFY_TIMEOUT_SECONDS = 10.0
RECONCILE_TIMEOUT_SECONDS = 10.0


class ProbeError(RuntimeError):
    """The selected compiler fixture did not meet its execution contract."""


def _run(
    command: Sequence[str], timeout: float,
    runner: Callable[..., subprocess.CompletedProcess[str]],
) -> str:
    """Execute `command` under `timeout`, raising `ProbeError` on non-zero exit or timeout."""
    try:
        result = runner(list(command), capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ProbeError(f"command failed or timed out: {Path(command[0]).name}: {exc}") from exc
    if result.returncode:
        detail = (result.stderr or result.stdout).strip()
        raise ProbeError(f"command exited {result.returncode}: {Path(command[0]).name}: {detail}")
    return result.stdout


def _allow_no_match(
    command: Sequence[str], timeout: float,
    runner: Callable[..., subprocess.CompletedProcess[str]],
) -> str:
    """Execute `command`, treating an empty exit-code-1 response (e.g. `pidof`) as no match."""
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


def _marker_pid(logcat: str, marker_prefix: str, nonce: str) -> int | None:
    """Extract the positive integer logcat PID for an exact `<marker_prefix><nonce>` line."""
    pattern = rf"^I/{TAG}\([ \t]*([1-9][0-9]*)\):[ \t]*{re.escape(marker_prefix + nonce)}$"
    match = re.search(pattern, logcat, re.MULTILINE)
    return int(match.group(1)) if match else None


def _started_pid(logcat: str, nonce: str) -> int | None:
    """Return the PID that emitted `OOT_COMPILER_STARTED=<nonce>`, or `None`."""
    return _marker_pid(logcat, STARTED_PREFIX, nonce)


def _invoking_pid(logcat: str, nonce: str) -> int | None:
    """Return the PID that emitted `OOT_COMPILER_INVOKING=<nonce>` right before call, or `None`."""
    return _marker_pid(logcat, INVOKING_PREFIX, nonce)


def _result(logcat: str, nonce: str) -> tuple[int, str] | None:
    """Return `(pid, 'PASS' | 'FAIL')` for `OOT_COMPILER_RESULT=<nonce>:...`, or `None`."""
    pattern = rf"^I/{TAG}\([ \t]*([1-9][0-9]*)\):[ \t]*{re.escape(PREFIX + nonce + ':')}(PASS|FAIL)$"
    match = re.search(pattern, logcat, re.MULTILINE)
    return (int(match.group(1)), match.group(2)) if match else None


def _package_listed(output: str) -> bool:
    """Return `True` if `pm list packages` output contains an exact `package:<PACKAGE>` line."""
    return f"package:{PACKAGE}" in output.splitlines()


def _reconcile_unowned_install(
    adb: str, serial: str, user: str,
    runner: Callable[..., subprocess.CompletedProcess[str]],
) -> str:
    """Read-only package check after ambiguous or timed-out `adb install` without assuming ownership."""
    try:
        user_list = _run(
            [adb, "-s", serial, "shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE],
            RECONCILE_TIMEOUT_SECONDS, runner,
        )
        all_list = _run(
            [adb, "-s", serial, "shell", "pm", "list", "packages", "--user", "all", "-u", PACKAGE],
            RECONCILE_TIMEOUT_SECONDS, runner,
        )
        path_out = _allow_no_match(
            [adb, "-s", serial, "shell", "pm", "path", "--user", user, PACKAGE],
            RECONCILE_TIMEOUT_SECONDS, runner,
        ).strip()
    except ProbeError as reconcile_exc:
        return f"read-only reconciliation failed: {reconcile_exc}; residual package state unknown"

    present_user = _package_listed(user_list) or bool(path_out)
    if present_user or _package_listed(all_list):
        scope = f"user {user}" if present_user else "another Android user"
        return (
            f"read-only reconciliation: package present on device ({scope}); "
            "manual inspection required because install ownership was not confirmed"
        )
    return "read-only reconciliation: package absent across all users on device"


def run_probe(
    apk: Path, serial: str, *, adb: str = "adb", aapt2: str = "aapt2",
    timeout_seconds: float = 90,
    runner: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    monotonic: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
    token_factory: Callable[[], str] = lambda: secrets.token_hex(16),
) -> None:
    """Validate APK and SM-X840 target, verify compile/execute and pre-call cancellation, and clean up."""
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
    if any(line.startswith("launchable-activity:") for line in badging.splitlines()):
        raise ProbeError("APK must not expose an unguarded launchable-activity entry")

    deadline = monotonic() + timeout_seconds

    def call(*args: str, timeout: float = 10, allow_no_match: bool = False) -> str:
        """Run `adb -s <serial>` bounded by both `timeout` and the remaining overall `deadline`."""
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError("overall compiler device run timed out")
        run = _allow_no_match if allow_no_match else _run
        return run([adb, "-s", serial, *args], min(timeout, remaining), runner)

    def stop_worker() -> None:
        """Force-stop the probe package and verify `:compiler` exits within its independent grace window."""
        _run([adb, "-s", serial, "shell", "am", "force-stop", "--user", user, PACKAGE],
             FORCE_STOP_TIMEOUT_SECONDS, runner)
        stop_deadline = monotonic() + WORKER_EXIT_GRACE_SECONDS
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
    installed_current = call("shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE)
    installed_all = call("shell", "pm", "list", "packages", "--user", "all", "-u", PACKAGE)
    if _package_listed(installed_current) or _package_listed(installed_all):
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
        try:
            install_output = call("install", "-R", "--user", user, str(apk.resolve()), timeout=45)
        except ProbeError as install_exc:
            residual = _reconcile_unowned_install(adb, serial, user, runner)
            raise ProbeError(
                f"install failed or timed out; fixture ownership was not assumed ({install_exc}; {residual})"
            ) from install_exc
        if install_output.splitlines() not in (["Success"], ["Performing Streamed Install", "Success"]):
            residual = _reconcile_unowned_install(adb, serial, user, runner)
            raise ProbeError(f"install result was ambiguous; fixture ownership was not assumed ({residual})")
        owned = True

        launch = call("shell", "am", "start", "--user", user, "-W", "-n", COMPONENT,
                      "--es", "oot_compiler_run_id", nonce, timeout=30)
        if "Status: ok" not in launch.splitlines() or any(
            line.startswith(("Error:", "Warning:")) for line in launch.splitlines()
        ):
            raise ProbeError("NativeActivity launch failed")
        normal_worker_pid: int | None = None
        while monotonic() < deadline:
            process = call("shell", "pidof", PROCESS, allow_no_match=True).strip()
            if process:
                if not re.fullmatch(r"[1-9][0-9]*", process):
                    raise ProbeError("normal compiler worker PID response was ambiguous")
                observed_pid = int(process)
                if normal_worker_pid is not None and observed_pid != normal_worker_pid:
                    raise ProbeError("normal compiler worker PID changed unexpectedly")
                normal_worker_pid = observed_pid
            logcat = call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S")
            result = _result(logcat, nonce)
            if result is not None:
                result_pid, status = result
                if status != "PASS":
                    raise ProbeError("in-app compiler fixture reported failure")
                if normal_worker_pid is None or result_pid != normal_worker_pid:
                    raise ProbeError("normal compiler result PID did not match the active :compiler worker PID")
                if _started_pid(logcat, nonce) != result_pid or _invoking_pid(logcat, nonce) != result_pid:
                    raise ProbeError("normal compiler log markers did not match the :compiler worker PID")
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
        worker_pid: int | None = None
        saw_activity_start_only = False
        while monotonic() < cancel_start_deadline:
            logcat = call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S")
            started_pid = _started_pid(logcat, cancel_nonce)
            invoking_pid = _invoking_pid(logcat, cancel_nonce)
            process = call("shell", "pidof", PROCESS, allow_no_match=True).strip()
            if started_pid is not None and invoking_pid is None:
                saw_activity_start_only = True
            if invoking_pid is not None and process:
                if not re.fullmatch(r"[1-9][0-9]*", process) or int(process) != invoking_pid or started_pid != invoking_pid:
                    raise ProbeError("cancellation pre-invocation marker did not match the exact :compiler PID")
                worker_pid = invoking_pid
                break
            sleep(min(0.15, max(0.0, cancel_start_deadline - monotonic())))
        if worker_pid is None:
            if saw_activity_start_only:
                raise ProbeError("cancellation activity started but never reached pre-invocation marker")
            raise ProbeError("cancellation fixture did not reach its pre-invocation worker marker")

        dwell_until = monotonic() + CANCEL_DWELL_SECONDS
        if dwell_until > deadline:
            raise ProbeError("overall compiler device run timed out before completing required cancellation dwell")
        while monotonic() < dwell_until:
            if call("shell", "pidof", PROCESS, allow_no_match=True).strip() != str(worker_pid):
                raise ProbeError("cancellation worker exited before the dwell completed")
            if _result(call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S"), cancel_nonce) is not None:
                raise ProbeError("non-returning cancellation fixture unexpectedly produced a result")
            sleep(min(0.2, max(0.0, dwell_until - monotonic())))
        if call("shell", "pidof", PROCESS, allow_no_match=True).strip() != str(worker_pid):
            raise ProbeError("cancellation worker exited before force-stop")
        if _result(call("logcat", "-d", "-v", "brief", "-s", f"{TAG}:V", "*:S"), cancel_nonce) is not None:
            raise ProbeError("non-returning cancellation fixture produced a result before force-stop")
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
                removed = _run([adb, "-s", serial, "shell", "pm", "uninstall", "--user", user, PACKAGE],
                               UNINSTALL_GRACE_SECONDS, runner)
                if removed.splitlines() != ["Success"]:
                    cleanup_errors.append("owned compiler fixture uninstall failed")
            except ProbeError as cleanup_error:
                cleanup_errors.append(str(cleanup_error))
            try:
                rem_u = _run([adb, "-s", serial, "shell", "pm", "list", "packages", "--user", user, "-u", PACKAGE],
                             CLEANUP_VERIFY_TIMEOUT_SECONDS, runner)
                rem_all = _run([adb, "-s", serial, "shell", "pm", "list", "packages", "--user", "all", "-u", PACKAGE],
                               CLEANUP_VERIFY_TIMEOUT_SECONDS, runner)
                if _package_listed(rem_u) or _package_listed(rem_all):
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
    print(
        f"PASS: authored C compiled and returned 40; isolated worker pre-call cancellation and "
        f"package cleanup verified (user {user} and --user all); APK SHA-256 {digest}"
    )


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point returning `0` on verified probe execution and cleanup or `1` on failure."""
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
