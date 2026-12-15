# Android app-local compiler feasibility — 2026-12-10 (updated 2026-12-14)

Issue [#198](https://github.com/iannitram/OOT-Universal/issues/198) asks
whether the selected-base C output can be compiled and executed from the
Android application sandbox. This is a bounded feasibility probe (`Refs #198`),
not selected-base acceptance: an authored standalone C fixture compiled and ran
in an app process on the authorized physical SM-X840 tablet during the bounded
December 10 run at `2c2c7ab7`, and the probe harness has been hardened on
2026-12-14 for the four Sol review findings below (physical SM-X840 rerun of the
updated APK remains `Still owed`).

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
are `libtcc.h`, `tcc.h`, `libtcc.c`, `tccrun.c`, `tccelf.c`, and the ARM64
backend files. `libtcc.h` exposes an in-process state API, source compilation,
memory output/relocation and symbol lookup; the README lists AArch64 code
generation. At this pin, the ARM64 `libtcc.c` amalgamation closure carries
distinct file-level license terms:

- `libtcc.c`, `tcc.h`, `tccpp.c`, `tccgen.c`, `tccdbg.c`, `tccasm.c`,
  `tccelf.c`, and `tccrun.c` carry Fabrice Bellard's LGPL version 2 or later
  header (`LGPL-2.0-or-later`), while `COPYING` supplies the LGPL-2.1 license
  text.
- `libtcc.h`, `arm64-link.c`, and `arm64-asm.c` carry no separate file-level
  license header and fall under the repository's `COPYING` (LGPL-2.1) and the
  contributor declarations in `RELICENSING`.
- `arm64-gen.c` (SHA-256
  `57d352df0cbe6c230d574914ee77fd496bbfc16885a91c45c05e65362611311e`) carries
  Edmund Grimley Evans's permissive notice (`Copyright (c) 2014-2015 Edmund
  Grimley Evans`: copying and distribution with or without modification
  permitted in any medium without royalty provided the copyright and permission
  notices are preserved, offered as-is without warranty). That verbatim notice
  is preserved in
  [`TINYCC_PROVENANCE.md`](../../tools/probes/android-compiler/TINYCC_PROVENANCE.md)
  and packaged into `assets/licenses/TinyCC-arm64-gen-NOTICE` alongside
  `TinyCC-PROVENANCE.md`, `TinyCC-COPYING`, and `TinyCC-RELICENSING`.

The packaging script verifies a clean checkout at the exact commit and builds
from a temporary `git archive` copy, so configure/build artifacts do not modify
the caller's source tree. Output APK bytes are not bit-for-bit deterministic
across runs because `zip` records build-time entry timestamps and `apksigner`
signs with a freshly generated ephemeral local test keystore per build.

At commit `2c2c7ab7`, the pinned library and probe APK built for ARM64 and ran
on the authorized physical SM-X840: the app compiled the fixed authored C asset
in memory, relocated its code, looked up the function, and returned the expected
value `40` for input `11`. The fixture uses `-nostdlib` because it has no
external runtime references; this does not establish that larger selected-base
output can build without a separately packaged TinyCC runtime archive or support
libraries.

The first December 10 on-device attempt failed: TinyCC sought `libtcc1.a`, which
the probe had not packaged. The runner treated that as a failure and performed
its owned force-stop/uninstall cleanup. The fixture was then explicitly put into
`-nostdlib` mode and rebuilt; the bounded December 10 rerun and cleanup are
recorded below.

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
  read, write and execute permissions. At the inspected pin, `tccrun.c` did not
  need an `ASharedMemory` patch for the bounded December 10 check on the
  physical SM-X840 (API 37, `targetSdkVersion="34"`): TinyCC's default
  in-memory allocator, `mprotect(PROT_READ|PROT_EXEC)` transition, and ARM64
  `__clear_cache` flush succeeded for the self-contained `-nostdlib` fixture in
  the app domain. That single-device result does not establish behavior under
  stricter future target-SDK enforcement, other OEM SELinux policies, or larger
  multi-translation-unit selected-base code generation.
- Any compiled C executes with the app's sandbox identity and permissions.
  This probe must use only a small authored fixture, never game-derived code or
  inputs. Store distribution and dynamic-code policy review remain separate
  from the local sideload feasibility check.

## Device status (December 10 run at `2c2c7ab7` vs December 14 review fixes)

Retained private evidence records earlier Android loader, NativeActivity,
storage, G2 and Mali Vulkan checks on the authorized physical ARM64 SM-X840 at
API 37 (reported by those prior probe records).
On 2026-12-10, after the owner confirmed reconnection, a fresh read-only ADB
inventory found one connected device matching the physical SM-X840,
`arm64-v8a`, API 37, non-emulator tuple. In that `2c2c7ab7` run (APK SHA-256
`73dbaa2b0d7c7c32fa8e31fa3f027d08f7b748edecaf9b37e500711f7ee66211`), the runner
checked `--user <current>` package absence (`pm list packages --user <user> -u`),
verified the normal compile/call result (`40`), launched the nonreturning mode,
force-stopped `:compiler`, uninstalled the owned package for `--user <current>`,
and checked current-user package and worker absence.

Independent Sol review of `2c2c7ab7` identified four gaps before accepting the
cancellation and device-wide cleanup claims; the 2026-12-14 revision implements
all four fixes in code and host tests:

1. **Pre-invocation marker, full dwell, and normal-path PID binding**:
   `NativeActivity.c` now emits `OOT_COMPILER_INVOKING=<nonce>` immediately
   before calling the relocated function (after asset read,
   `tcc_compile_string`, `tcc_relocate`, and `tcc_get_symbol` succeed), in
   addition to `OOT_COMPILER_STARTED=<nonce>`. `run_android_compiler.py` binds
   `OOT_COMPILER_STARTED`, `OOT_COMPILER_INVOKING`, and `OOT_COMPILER_RESULT`
   PIDs to the active `:compiler` `pidof` worker on the normal path, requires
   `OOT_COMPILER_INVOKING` to match `:compiler` on the cancellation path
   (rejecting activity-start-only traces), and requires the full `2.0 s` dwell
   without clamping to an expiring deadline.
2. **Restricted nonreturning entry point**: `AndroidManifest.xml` removes the
   exported `MAIN`/`LAUNCHER` intent-filter and gates `NativeActivity` with
   `android:permission="android.permission.DUMP"`, which `com.android.shell`
   (UID `2000`, `adb shell am start -n`) holds while unprivileged third-party
   apps cannot acquire it. On API 34+ (including the API 37 target),
   `NativeActivity.c` also checks `Activity.getLaunchedFromUid()` (`0`, `1000`,
   `2000`, or same-app UID) before honoring `oot_compiler_cancel_test` when the
   launcher shares its identity. `adb shell am start` does not share it, so the
   method returns `Process.INVALID_UID` (`-1`) there and the probe relies on the
   manifest `DUMP` gate (review fix: refusing `-1` would have blocked the ADB
   cancellation run on the API 37 target), and the packaging script and host runner reject APKs exposing `launchable-activity`.
3. **Owned-install cleanup, install reconciliation, all-user absence, and
   independent grace budgets**: Uninstall cleanup stays strictly gated on
   confirmed install ownership. If `adb install` fails, times out, or prints
   ambiguous output, the runner leaves `owned = False` and executes a read-only
   reconciliation (`pm list packages --user <user>`, `--user all`, and
   `pm path --user <user>`, each under a `10 s` independent timeout) to report
   whether a residual package landed on the device. Pre-install and post-cleanup
   checks query both `--user <user>` and `--user all`. Owned cleanup runs
   outside the overall `--timeout-seconds` deadline with independent grace
   budgets: `15 s` for `am force-stop`, `15 s` for `:compiler` `pidof` exit
   polling, `20 s` for `pm uninstall`, and `10 s` per `pm list packages`
   verification query.
4. **Accurate license closure and packaging claims**: `TINYCC_PROVENANCE.md`
   and `package_android_compiler.sh` preserve and bundle the verbatim
   `arm64-gen.c` permissive notice alongside `COPYING` and `RELICENSING`, and
   remove the inaccurate deterministic-APK wording.

## Implemented probe shape

The issue-scoped files under `tools/probes/android-compiler/` contain the
provenance/notice record, authored C fixture, JNI bridge and NativeActivity,
permission-gated manifest, and ARM64 APK packaging script. The host runner and
11 focused unit tests are under `tools/probes/android/`. The fixture uses
`tcc_new`, a bounded error callback, `tcc_set_output_type(TCC_OUTPUT_MEMORY)`,
`tcc_compile_string`, `tcc_relocate`, `tcc_get_symbol`, and `tcc_delete`. It
does not invoke `exec`, an adb shell compiler, or a compiler from `filesDir`.

At the inspected pin, `tccrun.c`'s default relocation allocation uses TCC's
allocator and changes code pages with `mprotect(PROT_READ|PROT_EXEC)`; its
ARM64 path calls `__clear_cache`. On the December 10 SM-X840 check at
`2c2c7ab7`, that path executed the bounded authored fixture in the app process
without a generated shared object or `ASharedMemory` patch. TCC also has a
`CONFIG_SELINUX` dual-mapping branch backed by a temporary file, which is not
enabled for this probe.

The probe runs its NativeActivity in the dedicated same-UID `:compiler`
process. Process-level `force-stop` cancellation in the probe does not replace
the production app's need for its own lifecycle-aware cancel control (such as a
dedicated same-UID service process), because an in-process interrupt alone is
not a hard cancellation mechanism for native compiler code.

## Still owed

- **Physical SM-X840 rerun of the post-review APK (`Refs #198`)**: No physical
  tablet is attached in the Linux build environment used for the 2026-12-14
  fixes, so rebuilding the `android.permission.DUMP`-gated APK with
  `OOT_COMPILER_INVOKING` and re-verifying normal execution, pre-invocation
  dwell cancellation, and `--user all` cleanup on the authorized SM-X840 remain
  owed before closing `#198`.
- **Broader U12 closure**: Selected-base C coverage and required compiler
  runtime/library closure (`libtcc1.a` / libc symbols), product lifecycle and
  controller integration, Adreno/presentation, owner-copy behavior, production
  signing/distribution and license review, and game acceptance remain open.

## Sources

- Android 10 target behavior: [Android 10 behavior changes — removed execute
  permission for app home directory](https://developer.android.com/about/versions/10/behavior-changes-10#execute-permission)
- Android 14 target behavior: [Android 14 behavior changes — safer dynamic
  code loading](https://developer.android.com/about/versions/14/behavior-changes-14#safer-dynamic-code-loading)
- NDK memory API: [ASharedMemory](https://developer.android.com/ndk/reference/group/memory#asharedmemory_create)
- NDK host/target toolchain: [Use the NDK with other build systems](https://developer.android.com/ndk/guides/other_build_systems)
- Candidate compiler API: [TinyCC `libtcc.h` at the inspected pin](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/libtcc.h)
- Candidate runtime memory protection and ARM64 cache flush: [TinyCC `tccrun.c` at the inspected pin](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/tccrun.c)
- Candidate ARM64 code generator permissive notice: [TinyCC `arm64-gen.c` at the inspected pin](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/arm64-gen.c)
- Candidate compiler source and license: [TinyCC `libtcc.c`](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/libtcc.c), [TinyCC `RELICENSING`](https://github.com/TinyCC/tinycc/blob/79ba990875c3c316f8cd06672896063e38f40887/RELICENSING), [TinyCC repository and README](https://github.com/TinyCC/tinycc/tree/79ba990875c3c316f8cd06672896063e38f40887)
- Candidate revision metadata: [`mob` at `79ba990875c3c316f8cd06672896063e38f40887`](https://github.com/TinyCC/tinycc/commit/79ba990875c3c316f8cd06672896063e38f40887)
- Android security guidance: [Dynamic Code Loading](https://developer.android.com/privacy-and-security/risks/dynamic-code-loading)
