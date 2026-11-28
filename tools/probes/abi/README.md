# Synthetic C/Rust ABI probe

This base-neutral probe validates fixed-width `int32_t` arguments/results, a synchronous C callback, a NULL-initialized output slot, a borrowed context, Rust allocation plus caller-owned opaque pointer, null/error handling, and shutdown that frees the allocation and clears the caller's pointer. It also provides 64 zero-initialized scratch bytes per handle with fixed-width `uint64_t` offset/count copy operations. Reads and writes reject invalid ranges before copying; zero-length copies accept a null buffer, rejected reads preserve their destination, nonzero buffers cannot overlap the probe allocation, and separate handles have separate scratch areas. The C header specifies ownership, pointer alignment, and which calls may overlap. The borrowed context must remain valid until shutdown, and callbacks must return normally. The Rust boundary catches Rust panics and returns `OOT_ABI_PANIC`, but cannot catch C exceptions or a panic originating in an `extern "C"` callback. The callback-failure enum is reserved; this probe has no callback failure channel.

This is **not** the selected game's ABI or a claim that either candidate recompiler is compatible. No game-derived signatures/data are used. It does not test pointer bounds for arbitrary invalid non-null addresses, concurrent calls, mobile SDK linking, or a selected-base owner workflow.

From the repository root, run the native Linux probe:

```sh
CARGO_TARGET_DIR=target cargo test --manifest-path tools/probes/abi/Cargo.toml --lib
CARGO_TARGET_DIR=target cargo build --manifest-path tools/probes/abi/Cargo.toml --release
cc -std=c11 -Wall -Wextra -Werror -Itools/probes/abi \
  tools/probes/abi/driver.c \
  target/release/liboot_abi_probe.a -ldl -lpthread -lm -o /tmp/oot-abi-probe
/tmp/oot-abi-probe
```

Run the same native C/Rust ABI driver with the pinned Rust toolchain on macOS
ARM64 or Linux x86-64 using `bash tools/probes/abi/run_native.sh`. The hosted
[`abi-native.yml`](../../.github/workflows/abi-native.yml) workflow asserts each
runner architecture, links with strict C warnings and executes the driver. The
Linux run supplies the Rust static library's system link dependencies; macOS
uses its native linker defaults.

Compile the freestanding C translation unit for both architectures (requires Clang with both targets and its compiler-provided integer headers):

```sh
clang --target=x86_64-unknown-linux-gnu -ffreestanding -c \
  -std=c11 -Wall -Wextra -Werror -Itools/probes/abi tools/probes/abi/layout.c \
  -o /tmp/oot-abi-probe-x86_64.o
clang --target=aarch64-unknown-linux-gnu -ffreestanding -c \
  -std=c11 -Wall -Wextra -Werror -Itools/probes/abi tools/probes/abi/layout.c \
  -o /tmp/oot-abi-probe-aarch64.o
readelf -h /tmp/oot-abi-probe-x86_64.o /tmp/oot-abi-probe-aarch64.o
```

Each Clang command emits a relocatable ELF object. The headers report ELF64 and the corresponding x86-64 or AArch64 machine. It does not link or run ARM64 code. The hosted link probes exercise the same driver and static library with the mobile SDKs. From the repository root, use `bash tools/probes/abi/link_ios.sh` on a Mac with Xcode and the two Rust iOS targets. Use `bash tools/probes/android/build-android-arm64.sh` on Linux x86-64 with the Android NDK and the Rust Android ARM64 target. Set `ANDROID_NDK_HOME` to the NDK directory. Android defaults to API 24.

The iOS script verifies the Mach-O platform and architecture for device and simulator separately. On an ARM64 macOS host with Xcode, `bash tools/probes/abi/package_ios_simulator.sh` builds the simulator Rust static library, compiles the existing C driver as a renamed function, and packages both behind a UIKit app entry point. The script verifies that `CFBundleExecutable` resolves, the executable is arm64 with the `IOSSIMULATOR` build platform, and the app has a valid ad hoc signature. The hosted [`ios-simulator-app.yml`](../../.github/workflows/ios-simulator-app.yml) job discovers an available iOS runtime and iPhone type through `simctl` JSON, creates and boots a fresh simulator, installs and launches the verified app extracted from the archive, then requires the exact sandbox result file from the C/Rust driver to report zero. Runtime discovery, boot and result waiting are bounded. The run deletes the simulator it created and reports unavailable runtime discovery separately in the job summary. The job also uploads `OotAbiSimulator.app.tar.gz` after checking the executable mode and signature on an extracted copy. Use `tar -xzf OotAbiSimulator.app.tar.gz` to restore the signed `.app`. The Android script checks ELF64, AArch64, and the Android dynamic loader. Selected-base linking remains open.

On hosted Ubuntu, `bash tools/probes/abi/package_android_apk.sh` uses the runner's preinstalled SDK (`ANDROID_HOME`) and NDK (`ANDROID_NDK_LATEST_HOME`), selecting and reporting the highest installed SDK platform and build-tools versions. It compiles the existing C driver separately with `main` renamed, links it and the Rust static library into an authored NativeActivity shared library, and packages an `arm64-v8a` APK. It checks the manifest package and NativeActivity, library ABI, exported NativeActivity entry, 16 KiB ELF segment and APK ZIP alignment, and APK signature. The workflow uploads only the APK; its short-lived synthetic keystore and random passwords stay in a temporary directory and are removed on exit. This verifies packaging and host-side linkage only; it does not launch the APK or claim device execution. Owner signing and on-device checks remain open.

To verify the signed synthetic APK on one explicitly selected Android device or emulator, first build it as above, then run:

```sh
python3 tools/probes/android/run_android_abi.py \
  --apk target/android-apk/OotAbiProbe.apk \
  --serial emulator-5554 \
  --aapt2 "$ANDROID_HOME/build-tools/<version>/aapt2" \
  --timeout-seconds 90
python3 -m unittest tools.probes.android.test_run_android_abi
```

The runner checks the APK application ID before touching the device, addresses only the supplied ADB serial, and requires both `arm64-v8a` in Android's ABI list and `aarch64` from `uname -m`. It scopes package checks, install, launch and cleanup to the current Android user. It refuses to replace an existing installation. The explicit NativeActivity launch includes a random per-run identifier; after the driver returns, the fixture logs the exact identifier and result. The runner requires that exact completion line from the launched process ID, with a bounded wait and bounded ADB calls. It never clears device logcat. It uninstalls the APK from the current user after success or failure because the package was confirmed absent before this run. Use a dedicated disposable emulator/device: its logs are read but not cleared. Report emulator and physical-device results separately. This proves execution of the authored synthetic C/Rust fixture only; it does not prove game ABI compatibility, owner signing, on-device compilation or game execution.
