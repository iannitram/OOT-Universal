# Android app-local compiler feasibility — 2026-12-10

Issue [#198](https://github.com/iannitram/OOT-Universal/issues/198) asks
whether the selected-base C output can be compiled and executed from the
Android application sandbox. This is a bounded feasibility probe, not selected-
base acceptance: an authored standalone C fixture now compiles and runs in an
app process on the authorized tablet.

## Finding

Existing Android loader and G2 evidence covers authored native libraries and
translated synthetic instructions; Context storage evidence covers app-private
paths. None provides an in-app compiler. This probe adds a separate ARM64
TinyCC `libtcc` build and packages it into a dedicated NativeActivity APK. The
host NDK Clang emits Android-target objects; it is not the compiler executed by
the app.

TinyCC `libtcc` is the pinned compiler candidate for this probe. The upstream
`mob` ref was read as
`79ba990875c3c316f8cd06672896063e38f40887` on 2026-12-10; the relevant files
are `libtcc.h`, `libtcc.c`, `tccrun.c`, `tccelf.c` and ARM64 backend files.
`libtcc.h` exposes an in-process state API, source compilation, memory
output/relocation and symbol lookup; the README lists AArch64 code generation.
At this pin, `libtcc.c` is LGPL version 2 or later; the compiled shared
library includes the `tccpp.c`, `tccgen.c`, `tccdbg.c`, `tccasm.c`, `tccelf.c`,
`tccrun.c`, `arm64-gen.c`, `arm64-link.c` and `arm64-asm.c` objects. Their
source headers and `COPYING` identify LGPL-2.1; the `RELICENSING` file records
the ARM64 and `arm-gen.c` contributor declarations. The probe packages these
license/provenance texts with its APK. The packaging script verifies a clean
checkout at the exact commit and builds from a temporary `git archive` copy,
so configure/build artifacts do not modify the caller's source tree.

The pinned library and probe APK build for ARM64. On the authorized physical
SM-X840, the app compiled the fixed authored C asset in memory, relocated its
code, looked up the function, and returned the expected value `40` for input
`11`. The fixture uses `-nostdlib` because it has no external runtime
references; this does not establish that larger selected-base output can build
without a separately packaged TinyCC runtime archive or support libraries.

The first on-device attempt failed: TinyCC sought `libtcc1.a`, which the probe
had not packaged. The runner treated that as a failure and performed its owned
force-stop/uninstall cleanup. The fixture was then explicitly put into
`-nostdlib` mode and rebuilt; the successful rerun and cleanup are recorded
below.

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
tuple identified the authorized tablet. Immediately before each install, the
runner checked the explicit target tuple and refused an existing package or
process. The runner passed the authored compile/call result, then tested a
deliberately nonreturning fixture invocation in the isolated `:compiler`
process. It verified the exact process PID, force-stopped it, checked that the
PID disappeared, uninstalled its owned package, and verified package absence.
An independent post-run read-only check again confirmed the authorized target,
package absence, and worker absence. The final APK SHA-256 was
`73dbaa2b0d7c7c32fa8e31fa3f027d08f7b748edecaf9b37e500711f7ee66211`.

## Implemented probe shape

The issue-scoped files under `tools/probes/android-compiler/` contain the
provenance/notice record, authored C fixture, JNI bridge and NativeActivity,
manifest, and deterministic ARM64 APK packaging script. The host runner and
five focused tests are under `tools/probes/android/`. The fixture uses
`tcc_new`, a bounded error callback, `tcc_set_output_type(TCC_OUTPUT_MEMORY)`,
`tcc_compile_string`, `tcc_relocate`, `tcc_get_symbol`, and `tcc_delete`. It
does not invoke `exec`, an adb shell compiler, or a compiler from `filesDir`.

At the inspected pin, `tccrun.c`'s default relocation allocation uses TCC's
allocator and changes code pages with `mprotect(PROT_READ|PROT_EXEC)`; its
ARM64 path calls `__clear_cache`. This supports an initial in-memory probe
without a generated shared object or `ASharedMemory` patch. It is still an
unverified Android app-domain operation on this device. TCC also has a
`CONFIG_SELINUX` dual-mapping branch backed by a temporary file, which should
not be enabled for this probe without first resolving its path and app-private
storage semantics.

The probe runs its NativeActivity in the dedicated same-UID `:compiler`
process. The host runner bounds the operation, verifies the exact worker PID,
and tests hard cancellation by asking the authored C fixture to loop on a
special test input, then `force-stop`s the package and verifies that the worker
PID is gone. The normal path bounds source bytes, compiler diagnostics and
result logs, compiles only the fixed asset, and frees the `TCCState` with
`tcc_delete`. This proves process-level cancellation for the probe; a
production app still needs its own lifecycle-aware cancel control, potentially
through a dedicated same-UID service process. An in-process interrupt by
itself is not a hard cancellation mechanism for native compiler code.

The device runner requires one explicit target serial and re-checks model,
ARM64 ABI, API level and non-emulator status immediately before mutation. It
refuses ambiguity, a pre-existing fixture installation/process, and any target
mismatch; installation ownership must be explicit before uninstall cleanup.

## Acceptance remains open

This finding demonstrates the bounded compiler path and its cancellation and
cleanup on the physical ARM64 target. U12 remains open for selected-base C
coverage and required compiler runtime/library closure; product lifecycle and
controller integration; Adreno/presentation; owner-copy behavior; production
signing/distribution and license review; and game acceptance. The TinyCC probe
APK uses a generated local test key and is not a production artifact. Five
host-run runner tests pass; package and native-device evidence are described
above. No game code, inputs, saves, or other device were used.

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
