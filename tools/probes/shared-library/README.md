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

Pass `--emitter relink` (or `--emitter longshot`) to `run-linux.sh` on Linux x86-64,
or `-Emitter relink` (or `-Emitter longshot`) to `run-windows.ps1` on Windows x86-64,
to run the same shared-library scenario with a callback emitted from a synthetic
AArch64 `ADD` instruction. The [G2 probe](../g2/README.md) supplies the C
translation of that instruction from the named pinned import. The shared library
passes the callback to Rust through the versioned table, Rust invokes it, and
the loader verifies the result. The emitted `STR` and `LDR` use Rust-owned
scratch memory through the same table. The shared library checks that offset 56
round-trips eight little-endian bytes and that offset 57 is rejected for both
operations without changing those bytes. Hosted Windows CI runs the ProjectReLink
mode. Each option requires Python, Clang/Clang++, and its named import's Git
objects. The Longshot option refers to the earlier GitHub import. The generated
source and shared library live in the probe's temporary directory and are
removed on exit.

For U04, the `oot-build-probe` crate invokes this script as a worker inside its
existing private staging and generation-publication flow. The worker leaves
only the checked DLL and its bounded SHA-256 record in the stage; Rust verifies
both before same-volume promotion. All generated source, emitters, loader
executables and build scratch are removed first. Cancellation or worker failure
cleans the stage and preserves earlier generations. This is a synthetic
ProjectReLink DLL build, not a production game build.
