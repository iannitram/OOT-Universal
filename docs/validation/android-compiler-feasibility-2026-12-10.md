# Android app-local compiler feasibility — 2026-12-10

Issue [#198](https://github.com/iannitram/OOT-Universal/issues/198) asks
whether the selected-base C output can be compiled and executed from the
Android application sandbox. This is a feasibility finding, not acceptance:
no compiler was built into an APK and no authored C was run on Android.

## Finding

There is no current app-usable compiler in this checkout or retained Android
probe evidence. Existing Android loader and G2 evidence covers authored native
libraries and translated synthetic instructions; Context storage evidence covers
app-private paths. None provides an in-app compiler. The host NDK Clang is a
host executable configured to emit Android targets, not a compiler executable
for the Android device. The NDK documentation names host-specific toolchain
directories and target triples, which confirms that an NDK build on the host
does not establish compiler availability inside an installed app.

TinyCC `libtcc` is a concrete candidate for the next increment, not a proven
device solution. The upstream `mob` ref was read as
`79ba990875c3c316f8cd06672896063e38f40887` on 2026-12-10; the relevant files
are `libtcc.h`, `libtcc.c`, `tccrun.c`, `tccelf.c` and ARM64 backend files.
`libtcc.h` exposes an in-process state API, source compilation, memory
output/relocation and symbol lookup; its README lists AArch64 code generation.
`libtcc.c` identifies LGPL version 2.1 or later; the repository reports
LGPL-2.1 and also has `RELICENSING`, so the exact imported file closure and
notices still need review. This project has not imported or packaged it, or
demonstrated that its ARM64 memory relocation works on the authorized tablet.
Only the public ref metadata was queried; no TinyCC source was downloaded.

## Android execution constraints

- For apps targeting Android 10 / API 29 and higher, Android disallows
  `execve()` of files in the writable app home directory. That directly rules
  out the simple design of unpacking a `tcc` executable under `filesDir` and
  launching it. The restriction does not establish that in-process compilation
  is impossible.
- Android 10 also disallows the described writable-file-backed executable
  mapping behavior for libraries opened with `dlopen()`. Android 14 / API 34
  adds a read-only-before-write requirement for files that are dynamically
  loaded. These rules concern executable/dynamically loaded files; they are not
  a blanket prohibition on compiling C or executing code in an app process.
- The NDK's `ASharedMemory` API, available since API 26, documents mappings with
  read, write and execute permissions. That makes an in-memory JIT route
  technically plausible without an executable file in app storage. It does
  not prove that TinyCC uses a compatible allocation path, that a production
  target SDK/device policy will accept it, or that generated code is safe.
  TinyCC relocation behavior, ARM64 instruction-cache synchronization, device
  SELinux policy and target-SDK behavior remain unverified on the intended
  physical device.
- Any compiled C executes with the app's sandbox identity and permissions.
  This probe must use only a small authored fixture, never game-derived code or
  inputs. Store distribution and dynamic-code policy review remain separate
  from the local sideload feasibility check.

## Device status

Retained private evidence records earlier Android loader, NativeActivity,
storage, G2 and Mali Vulkan checks on the authorized physical ARM64 SM-X840 at
API 37 (reported by those prior probe records).
At first check the tablet was disconnected. After the owner reported it
reconnected, a fresh read-only ADB inventory found exactly one connected
device and confirmed the physical SM-X840, `arm64-v8a`, API 37, and
non-emulator tuple. The retained records redact the serial, so serial
continuity could not be compared; the owner's confirmation and unique current
tuple identify the authorized tablet. No APK was installed or device mutated.
These historical and current hardware facts cannot stand in for compiler
execution.

## Proposed next implementation

After source/license review and release of the build lock, add issue-scoped
files under `tools/probes/android-compiler/`: a source/notice record pinned to
the exact TinyCC files, a C fixture, JNI bridge and NativeActivity entry point,
manifest, and deterministic ARM64 APK packaging script. The future focused
tests should cover TCC API error paths, exact output, cancellation and teardown.
The authored fixture should be a tiny function such as
`int fixture(int x) { return x * 3 + 7; }`, called with `11` and expected to
return `40`. From the app's native worker, call `tcc_new`, set an error callback,
call `tcc_set_output_type(TCC_OUTPUT_MEMORY)` before `tcc_compile_string`, then
`tcc_relocate`, `tcc_get_symbol`, invoke the function pointer, verify `40`, and
call `tcc_delete`. This path uses the API demonstrated in `libtcc.h`; do not
invoke `exec`, an adb shell compiler, a compiler from `filesDir`, or claim
success from APK presence alone.

At the inspected pin, `tccrun.c`'s default relocation allocation uses TCC's
allocator and changes code pages with `mprotect(PROT_READ|PROT_EXEC)`; its
ARM64 path calls `__clear_cache`. This supports an initial in-memory probe
without a generated shared object or `ASharedMemory` patch. It is still an
unverified Android app-domain operation on this device. TCC also has a
`CONFIG_SELINUX` dual-mapping branch backed by a temporary file, which should
not be enabled for this probe without first resolving its path and app-private
storage semantics.

Use a dedicated same-UID Android service process for the compiler call so the
controller can request cooperative cancellation and terminate the worker
process at the deadline if native compiler code does not return. Bound source
bytes, compilation time, and result/log bytes. Compile and execute only the
fixed fixture. Keep generated code in memory; remove any source or diagnostic
scratch files in the app-private cache directory after confirming worker exit,
and verify cleanup. Preserve both the primary failure and any cleanup failure.
An in-process interrupt by itself is not a hard cancellation mechanism for
native compiler code.

The future device runner must select exactly the previously authorized physical
SM-X840 by its retained private serial and re-check model, ARM64 ABI, API level
and non-emulator status immediately before mutation. It must refuse ambiguity,
pre-existing fixture installation/process, and any target mismatch; installation
ownership must be explicit before uninstall cleanup. The current zero-device
state means that runner cannot presently complete the device acceptance.

## Acceptance remains open

This finding bounds feasibility and gives a candidate path. U12 is still open
for at least: pinned compiler provenance and license closure; APK integration;
authored C compile-and-call on the physical ARM64 target; real cancellation and
cleanup behavior; and separate Adreno/presentation, owner-copy, lifecycle,
controller, signing and game acceptance. No build, test, extraction, or device
mutation was run for this note.

## Sources

- Android 10 target behavior: [Android 10 behavior changes — removed execute
  permission for app home directory](https://developer.android.com/about/versions/10/behavior-changes-10#execute-permission)
- Android 14 target behavior: [Android 14 behavior changes — safer dynamic
  code loading](https://developer.android.com/about/versions/14/behavior-changes-14#safer-dynamic-code-loading)
- NDK memory API: [ASharedMemory](https://developer.android.com/ndk/reference/group/memory#asharedmemory_create)
- NDK host/target toolchain: [Use the NDK with other build systems](https://developer.android.com/ndk/guides/other_build_systems)
- Candidate compiler API: [TinyCC `libtcc.h` at the inspected pin](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/libtcc.h)
- Candidate runtime memory protection and ARM64 cache flush: [TinyCC `tccrun.c` at the inspected pin](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/tccrun.c)
- Candidate compiler source and license: [TinyCC `libtcc.c`](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/libtcc.c), [TinyCC `RELICENSING`](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/RELICENSING), [TinyCC repository and README](https://github.com/TinyCC/tinycc/tree/79ba990875c3c316f8cd06672896063e38f40887)
- Candidate revision metadata: [`mob` at `79ba990875c3c316f8cd06672896063e38f40887`](https://github.com/TinyCC/tinycc/commit/79ba990875c3c316f8cd06672896063e38f40887)
- Android security guidance: [Dynamic Code Loading](https://developer.android.com/privacy-and-security/risks/dynamic-code-loading)
