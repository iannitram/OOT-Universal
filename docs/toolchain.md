# Toolchain: what builds and tests every Universal app

Check a machine with `python3 -I tools/check_toolchain.py`. It prints one line per tool and exits 1 if any is missing, with the fix for each one. I run it when a machine is set up, at the start of a build or test job that needs these tools, and before I report that a build can't run on a machine. The pins and per-OS build tools are in `universal-libs` `docs/building.md`.

This page and `tools/check_toolchain.py` are managed files in `universal-libs`'s `common` template profile (`tools/port_kit.py init` / `sync`).

## Required

**Rust, on every machine:** rustup (a distro or Homebrew `rustc` cannot add targets) with the targets that machine builds:

- its own: `x86_64-unknown-linux-gnu` on a Linux PC or handheld (`aarch64-unknown-linux-gnu` on an ARM one), `x86_64-pc-windows-msvc` on a Windows PC, `aarch64-apple-darwin` and `x86_64-apple-darwin` on a Mac;
- `aarch64-apple-ios` and `aarch64-apple-ios-sim` where the Apple checks run;
- `aarch64-linux-android` wherever the Android app is built.

A desktop target for another OS is not required: it links only on that OS. `--skip-rust` skips these checks, `--skip-android` drops the Android target and `--skip-apple` the Apple ones.

**On a Mac**, for the Mac and iPhone/iPad apps:

- **Xcode**: the full app, not just the Command Line Tools. Open it once and accept the license.
- **The iOS SDKs**: `iphoneos` for the `.ipa` and `iphonesimulator` for the Simulator builds.
- **An installed iOS Simulator runtime**. Install it with `xcodebuild -downloadPlatform iOS`, or from Xcode > Settings > Components. Xcode alone has none, and without one no Simulator test can run.

**On every build machine**, for the Android app:

- **Google's Android Emulator**: Android Studio, or the SDK command-line tools, with `ANDROID_HOME` set to the SDK folder.
- **SDK packages**: `emulator`, `platform-tools` (adb), at least one system image, the NDK version the port pins ([building.md](building.md) lists the shared one, `ndk;28.2.13676358`) and a JDK 17 or newer.
- **System image**: an `arm64-v8a` image on Apple silicon or an `x86_64` image on a PC.
- **An AVD made from that image**: `avdmanager create avd -n universal -k "system-images;android-35;google_apis;<abi>"`.

The checker only warns about missing hardware acceleration for the emulator, because it works without it, just slowly.

## Which machine runs what

- **Xcode and the iOS Simulator** run only on macOS. Off a Mac, the checker skips the Apple checks; `--require-apple` makes them fail instead.
- **The Android Emulator** runs on macOS, Windows and Linux. A SteamOS handheld or a machine without hardware virtualization can build the Android app but may not run the emulator. I say so in the PR rather than skipping the test silently.
- **The rest of a port's toolchain** (Homebrew libraries, Visual Studio Build Tools and clang-cl, the Linux glibc floor) is in [building.md](building.md). A port that needs more lists it in its own docs, next to its copy of this page.
