#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# From iannitram/potn-dev templates/universal/tools/check_toolchain.py at adf24377 (MIT here); the Rust target
# check was written for iannitram/universal-libs.
"""Checks the tools every Universal app needs to build and test (docs/toolchain.md). Exit 1 names what is missing.

usage: python3 -I tools/check_toolchain.py [--skip-rust] [--skip-apple] [--skip-android] [--require-apple]

  Rust (every OS): rustup with the targets this machine builds (docs/building.md lists all seven): the host's
          own (x86_64- or aarch64-unknown-linux-gnu on Linux, x86_64-pc-windows-msvc on Windows, both apple-darwin
          targets on a Mac), the two iOS targets where the Apple checks run, and aarch64-linux-android unless
          --skip-android.
  Apple (on a Mac): Xcode, the iphoneos and iphonesimulator SDKs, and an installed iOS Simulator runtime.
          Off a Mac the Apple checks are skipped (Xcode runs only on macOS); --require-apple fails them instead.
  Android (every OS): the Android SDK with Google's Android Emulator, platform-tools (adb), at least one system
          image, at least one AVD, the NDK, and a JDK 17 or newer.

The SDK is found from ANDROID_HOME, then ANDROID_SDK_ROOT, then Android Studio's default folder.
"""
import glob
import json
import os
import platform
import re
import shutil
import subprocess
import sys

EXE = ".exe" if os.name == "nt" else ""


def run(cmd, timeout=60, stdout_only=False):
    """(exit code, stdout + stderr), or (None, reason) when the command cannot start. stdout_only for output that
    is parsed: simctl and the emulator print warnings on stderr, which would break the JSON or pass for an AVD."""
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        if stdout_only and p.returncode == 0:
            return p.returncode, p.stdout.strip()
        return p.returncode, (p.stdout + p.stderr).strip()
    except (OSError, subprocess.TimeoutExpired) as e:
        return None, str(e)


class Report:
    def __init__(self):
        self.rows, self.missing = [], 0

    def ok(self, name, detail):
        self.rows.append(f"ok       {name}: {detail}")

    def skip(self, name, why):
        self.rows.append(f"skipped  {name}: {why}")

    def warn(self, name, detail):
        self.rows.append(f"warning  {name}: {detail}")

    def fail(self, name, detail, fix):
        self.missing += 1
        self.rows.append(f"MISSING  {name}: {detail}\n         fix: {fix}")


def host_os():
    """platform.system(), or CHECK_TOOLCHAIN_OS so a test can play another OS."""
    return os.environ.get("CHECK_TOOLCHAIN_OS", platform.system())


def is_mac():
    return host_os() == "Darwin"


ANDROID_TARGET = "aarch64-linux-android"
IOS_TARGETS = ("aarch64-apple-ios", "aarch64-apple-ios-sim")
MAC_TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin")
ALL_TARGETS = ("aarch64-apple-darwin", "aarch64-apple-ios", "aarch64-apple-ios-sim", "aarch64-linux-android",
               "x86_64-apple-darwin", "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu")


def rust_targets(os_name, machine, apple, android):
    """The Rust targets a machine must have: its own OS's, iOS where `apple` (the Apple checks run), Android where
    `android`. A desktop target for another OS is not required: it links only on that OS."""
    targets = []
    if os_name == "Darwin":
        if apple:
            targets += [*MAC_TARGETS, *IOS_TARGETS]
    elif os_name == "Windows":
        targets.append("x86_64-pc-windows-msvc")
    elif machine.lower() in ("aarch64", "arm64"):
        targets.append("aarch64-unknown-linux-gnu")
    else:
        targets.append("x86_64-unknown-linux-gnu")
    if apple and os_name != "Darwin":
        targets += IOS_TARGETS
    if android:
        targets.append(ANDROID_TARGET)
    return targets


def check_rust(r, targets):
    rustup = shutil.which("rustup")
    if not rustup:
        r.fail("rustup", "not on PATH (a distro or Homebrew rustc cannot add targets)",
               "install rustup from https://rustup.rs, then run this check again")
        return
    code, out = run([rustup, "target", "list", "--installed"], stdout_only=True)
    if code != 0:
        r.fail("rustup", out or "`rustup target list --installed` failed",
               "`rustup default stable`, then run this check again")
        return
    installed = {line.strip() for line in out.splitlines() if line.strip()}
    for t in targets:
        if t in installed:
            r.ok(f"Rust target {t}", "installed")
        else:
            r.fail(f"Rust target {t}", "not installed", f"`rustup target add {t}`")
    others = [t for t in ALL_TARGETS if t not in targets and t not in installed]
    if others:
        r.skip("other Rust targets", ", ".join(others) + " (not needed on this machine)")


def check_apple(r):
    code, out = run(["xcode-select", "-p"])
    if code != 0 or "Xcode" not in out:
        r.fail("Xcode", out or "xcode-select found no developer folder",
               "install Xcode from the App Store, open it once, then `sudo xcode-select -s /Applications/Xcode.app`"
               " (the Command Line Tools alone have no iOS SDK or Simulator)")
        return
    code, out = run(["xcodebuild", "-version"])
    if code != 0:
        r.fail("Xcode", out, "open Xcode once and accept the license: `sudo xcodebuild -license accept`")
        return
    r.ok("Xcode", out.splitlines()[0])
    for sdk in ("iphoneos", "iphonesimulator"):
        code, out = run(["xcrun", "--sdk", sdk, "--show-sdk-version"], stdout_only=True)
        if code == 0 and out:
            r.ok(f"{sdk} SDK", out.splitlines()[-1])
        else:
            r.fail(f"{sdk} SDK", out or "not found", "Xcode > Settings > Components: install the iOS platform")
    code, out = run(["xcrun", "simctl", "list", "runtimes", "--json"], stdout_only=True)
    runtimes = []
    if code == 0:
        try:
            runtimes = [x for x in json.loads(out).get("runtimes", [])
                        if x.get("isAvailable") and ("iOS" in x.get("identifier", "") or x.get("platform") == "iOS")]
        except ValueError:
            pass
    if runtimes:
        r.ok("iOS Simulator runtime", ", ".join(x.get("name", x.get("identifier", "?")) for x in runtimes))
    else:
        r.fail("iOS Simulator runtime", out if code != 0 else "no available iOS runtime",
               "`xcodebuild -downloadPlatform iOS`, or Xcode > Settings > Components > iOS")


def sdk_root():
    for var in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        if os.environ.get(var):
            return os.environ[var], var
    home = os.path.expanduser("~")
    if os.name == "nt":
        default = os.path.join(os.environ.get("LOCALAPPDATA", home), "Android", "Sdk")
    elif is_mac():
        default = os.path.join(home, "Library", "Android", "sdk")
    else:
        default = os.path.join(home, "Android", "Sdk")
    return default, "Android Studio's default folder"


def check_android(r):
    sdk, where = sdk_root()
    if not os.path.isdir(sdk):
        r.fail("Android SDK", f"no SDK at {sdk} ({where})",
               "install Android Studio (or the command-line tools) and set ANDROID_HOME to the SDK folder")
        return
    r.ok("Android SDK", f"{sdk} ({where})")
    sdkmanager = "`sdkmanager` (cmdline-tools/latest/bin) or Android Studio > SDK Manager"

    emulator = os.path.join(sdk, "emulator", "emulator" + EXE)
    code, out = run([emulator, "-version"]) if os.path.isfile(emulator) else (None, "not installed")
    if code == 0:
        r.ok("Android Emulator", (out.splitlines() or ["?"])[0])
    else:
        r.fail("Android Emulator", out, f'{sdkmanager}: install "emulator"')

    adb = os.path.join(sdk, "platform-tools", "adb" + EXE)
    code, out = run([adb, "version"]) if os.path.isfile(adb) else (None, "not installed")
    if code == 0:
        r.ok("platform-tools (adb)", (out.splitlines() or ["?"])[0])
    else:
        r.fail("platform-tools (adb)", out, f'{sdkmanager}: install "platform-tools"')

    images = sorted(os.path.relpath(d, sdk).replace(os.sep, ";")
                    for d in glob.glob(os.path.join(sdk, "system-images", "*", "*", "*")) if os.path.isdir(d))
    if images:
        r.ok("system image", ", ".join(images))
    else:
        r.fail("system image", "none installed",
               f'{sdkmanager}: install one, e.g. "system-images;android-35;google_apis;arm64-v8a" on Apple silicon,'
               ' "system-images;android-35;google_apis;x86_64" on a PC')

    if os.path.isfile(emulator):
        code, out = run([emulator, "-list-avds"], stdout_only=True)
        avds = [line for line in out.splitlines() if line.strip() and not line.startswith(("INFO", "WARNING"))]
        if code == 0 and avds:
            r.ok("AVD", ", ".join(avds))
        else:
            r.fail("AVD", "no virtual device",
                   "`avdmanager create avd -n universal -k <system image>`, or Android Studio > Device Manager")
        code, out = run([emulator, "-accel-check"])
        if code not in (0, None):
            r.warn("emulator acceleration", (out.splitlines() or ["?"])[-1] + " (the emulator will be very slow)")

    ndks = sorted(os.path.basename(d) for d in glob.glob(os.path.join(sdk, "ndk", "*")) if os.path.isdir(d))
    if ndks:
        r.ok("NDK", ", ".join(ndks))
    else:
        r.fail("NDK", "none installed",
               f'{sdkmanager}: install the "ndk;<version>" your port pins (docs/building.md lists'
               ' ndk;28.2.13676358)')

    java = shutil.which("java")
    if os.environ.get("JAVA_HOME"):
        java = os.path.join(os.environ["JAVA_HOME"], "bin", "java" + EXE)
    code, out = run([java, "-version"]) if java and os.path.isfile(java) else (None, "no java on PATH or JAVA_HOME")
    m = re.search(r'version "(\d+)', out or "")
    if code == 0 and m and int(m.group(1)) >= 17:
        r.ok("JDK", out.splitlines()[0])
    else:
        r.fail("JDK 17+", out.splitlines()[0] if out else "not found",
               "install a JDK 17 or newer (Android Studio's bundled JBR works: point JAVA_HOME at it)")


def main(argv):
    flags = set(argv[1:])
    unknown = flags - {"--skip-rust", "--skip-apple", "--skip-android", "--require-apple"}
    if unknown:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    r = Report()
    apple = "--skip-apple" not in flags and (is_mac() or "--require-apple" in flags)
    if "--skip-rust" in flags:
        r.skip("Rust", "--skip-rust")
    else:
        check_rust(r, rust_targets(host_os(), platform.machine(), apple, "--skip-android" not in flags))
    if "--skip-apple" in flags:
        r.skip("Apple", "--skip-apple")
    elif is_mac():
        check_apple(r)
    elif "--require-apple" in flags:
        r.fail("Xcode", "this is not a Mac", "run the Apple checks on the Mac that builds the Mac and iOS apps")
    else:
        r.skip("Apple", "not a Mac: Xcode and the iOS Simulator run only on macOS")
    if "--skip-android" in flags:
        r.skip("Android", "--skip-android")
    else:
        check_android(r)
    print("\n".join(r.rows))
    if r.missing:
        print(f"\n{r.missing} missing: this machine cannot build and test every platform yet.")
        return 1
    print("\nToolchain complete.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
