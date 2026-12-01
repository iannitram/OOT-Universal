# Synthetic shared-library loader probe

The authored library retains its fixed-width transform and version exports for
the Android C-only loader. On Linux, the shared object adds the separate
`bridge_library.c` scenario. `bridge_loader.c` dynamically loads it and passes a
version 1 function table from `runtime_bridge.c`.
The host links this bridge to the standalone Rust ABI static library. The C
library calls the Rust create, callback, scratch read/write, and shutdown
functions only through that table; it also checks null and out-of-bounds
requests are rejected without corrupting scratch data. The shared library has
no unresolved Rust ABI symbols and no direct Rust dependency. The original
`loader.c` remains the Android loader and does not require Rust.

On Windows x86-64, `run-windows.ps1` builds the same bridge scenario as a DLL
and host executable. The host requires an absolute path, loads it with
`LoadLibraryExW`, resolves exports with `GetProcAddress`, and unloads it with
`FreeLibrary`. It checks the library version, a missing export, null and
incompatible runtime tables, and the successful Rust ABI scenario. Its DLL
path contains Unicode and spaces to exercise wide path handling.

On Linux, run from the repository root:

```sh
bash tools/probes/shared-library/run-linux.sh
```

The script requires Rust 1.100.0, builds in a temporary directory, and removes
its outputs on exit. Hosted Linux CI runs both the original loader checks and
the C-library-to-Rust-ABI bridge scenario. From the repository root on Linux
x86-64 with the NDK installed, run
`bash tools/probes/android/build-android-shared-library.sh`. The Android
workflow uses API 24 and checks ELF metadata, symbols and explicit loader
linkage. Android device execution remains open until run on an authorized target.

The synthetic loader can be run on one explicitly selected ARM64 device with
`python3 -B -m tools.probes.android.run_android_shared_library` and `--serial`,
`--loader target/android-arm64/oot-shared-loader`, and
`--library target/android-arm64/liboot_probe.so`. The runner stages both files
in a fresh device directory, checks the exact transform/version/symbol result,
verifies that a missing library is rejected by `dlopen`, and removes its owned
staging directory. Each ADB command and the overall run is bounded. Unit tests
mock ADB; link evidence and authorized-device runtime evidence remain separate.

On Windows x86-64 with Rust 1.100.0 and LLVM Clang installed, run from the
repository root with `./tools/probes/shared-library/run-windows.ps1`. The
script falls back to the LLVM installation under `Program Files` when
`clang.exe` is not on `PATH`; hosted Windows CI runs the same script.
