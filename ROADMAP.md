# Universal build roadmap

## Project status — 2026-12-01

The project remains in **Spec**. The owner selected [ProjectReLink v0.7.9.2 at `16cba084`](docs/adr/0001-select-projectrelink.md) on 2026-12-01. Both candidates averaged about 60 FPS in the Windows Market capture. ProjectReLink completed the 30-minute soak. Spec approval and SteamOS handheld validation remain open. [Benchmark evidence](docs/validation/base-benchmark.md#windows-desktop-evidence)

**The project has a synthetic build and ABI foundation.** The public CLI `oot-frame-check` checks the framing of one standard Zstandard frame. Shared crates exercise copy identity, bounded fixture extraction, local build staging, settings, saves and launcher state.

The selected ProjectReLink source is pinned on `import/relink`. The Windows DLL probe reads the emitter from that ref and exercises emitted code with the Rust ABI stub. Longshot remains a reference on `import/longshot`. Production recompiler integration, runtime, renderer, launcher, save-relay integration, packaging and game boot remain open. [Provenance ledger](PEERS.md#projectrelink-recompiler-probe-inputs)

### Historical audit evidence

The initial audit covered [PR #3](https://github.com/iannitram/OOT-Universal/pull/3) at `fdd935716260547c91875617ccbb043bd940b959`. Current checks and outstanding device work are listed under the work packages below.

| Evidence | What it establishes | What it does not establish |
|---|---|---|
| `cargo test --locked`: four library tests and one CLI integration test | Synthetic frame metadata, truncation, invalid fields, block limits and basic CLI behavior | Asset decompression, full copy verification or game compatibility |
| PR #3 review: Linux build/fmt/strict Clippy; ten `zstd`-generated frames and malformed-input smoke checks | The small preflight works on those inputs | A permanent comprehensive codec test suite; smoke cases are not all checked-in tests |
| PR #3 review: local Windows MSVC, Apple silicon macOS, arm64 iOS and Android `cargo check` | The checker type-checks for those targets | Native execution, linking, packaging, renderer support or mobile game compilation |
| `.github/workflows/rust.yml` | Desktop Rust test/lint and Android/iOS target-check jobs are configured | Green hosted CI: [merged-main run](https://github.com/iannitram/OOT-Universal/actions/runs/45897135519) failed all six jobs before any steps, at GitHub billing |

Statuses below mean **present** (source exists), **partial** (only the named subset exists), **planned** (no implementation) or **blocked** (named prerequisite unresolved). A requirement is done only when its own acceptance checks pass; a Rust target check is not a platform port.

## Decisions and feasibility gates

These gates precede a broad runtime or UI rewrite. Record outcomes in numbered ADRs under `docs/adr/`, including a reproducible synthetic probe and target/tool versions. Proposed choices below are not installed dependencies or approved decisions.

| Gate | Work and tools | Required exit evidence |
|---|---|---|
| G1 Base and provenance — partial | Owner choice, exact source pin and Windows benchmark are recorded. Inspect ProjectReLink's `nx2/build.py`, generated-C assumptions, `host/`, `gpu/` and build manifests. | SteamOS handheld validation, selected build dependency and license inventory, applicable upstream tests and a file-level reuse ledger for the production subset. |
| G2 ARM64 recompiler output — partial | Both import revisions pass the authored instruction and function probes. Continue with the pinned ProjectReLink source and identify AVX2 intrinsics, pointer/address assumptions, threading/TLS and host-specific calls. | Desktop ARM64 execution and mobile SDK links are demonstrated for synthetic fixtures. Record the portable replacements needed for production and validate them at the recompiler boundary. |
| G3 Rust ABI/runtime contract — partial | Hosted Windows exercises emitted `ADD`, `STR` and `LDR` through the version 1 Rust ABI stub, including rejected out-of-bounds access. Inventory ProjectReLink's calling conventions and host services. | Define and validate the production contract for fixed-width types, opaque handles, ownership, memory, callbacks, error handling and shutdown. |
| G4 Native graphics path | Determine shader input/translation stages, mesh-shader dependence, texture formats and synchronization semantics. Probe Vulkan on Adreno and Metal on Apple silicon with synthetic shaders. | One representative draw and compute operation per backend; explicit fallback or blocker for unsupported mesh/features. A Vulkan wrapper cannot implement a Metal shader translator. |
| G5 Per-device build and signing | Android: prove an app-accessible local compiler/toolchain and output loader, memory/storage budget and lifecycle recovery. iOS: prove per-device artifact creation on the Mac, linking into a signed app and cable install. | Synthetic local game-library build and load on Android; signed synthetic C/Rust app on an iPhone/iPad. Resolve the spec's wording conflict before implementation: M6 says each device builds, while its iOS platform row uses the Mac toolchain. No remote build hub is implied. |
| G6 Shared integrations and UI | Inspect actual save-relay/launcher/FSR APIs and licenses at pinned revisions; choose UI and controller backends after desktop/mobile focus tests. Slint is a candidate, not a selection. | Small runnable integration probes, compatibility/licensing record and UI ADR; no copying whole sibling applications. |

The iOS path must establish code-signing, application sandbox access, local game-library inclusion, signature-expiry reporting and re-sign workflow on a free Apple ID. Do not assume desktop-style dynamic loading, on-device compilation, JIT entitlements or unattended signing. App Store distribution is not a 1.0 requirement; App Store review rules are not evidence that cable-installed development signing will or will not work.

## Base code

Use the [pinned ProjectReLink revision](docs/adr/0001-select-projectrelink.md) and inventory its recompiler, host interfaces, applicable tests and dependency licenses. The Windows DLL probe exercises emitted memory operations against Rust-owned scratch memory. Keep copy identification, asset validation, build orchestration, runtime services, renderer contracts, saves and launcher state reusable across every platform.

The foundation pins Rust and includes a synthetic C/Rust ABI probe, shared Cargo contracts, a pure copy identity gate and a synthetic staged build. Platform helpers and the G2 probe extend this synthetic evidence. Real copy inspection and asset validation, selected-recompiler integration, runtime services and game boot still need implementation.

| Package | Depends on | Code and tools to build | Acceptance gate | Musts |
|---|---|---|---|---|
| U00 Build evidence and repository guardrails — partial | Rust 1.100.0 pin; local-check and synthetic-fixture policy | Rustup and both hosted jobs use the same pinned release; reproduce desktop checks from `docs/validation/local-checks.md`. A [hosted matrix run](https://github.com/iannitram/OOT-Universal/actions/runs/45928137542) has passed; add release allowlist checks as release tooling arrives. | Local desktop checks pass; hosted desktop and mobile target checks execute and pass; no game input or compiled game library in CI artifacts. Existing checker alone does not satisfy M4. | M4, M10 |
| U01 Portability and base decisions — partial | ProjectReLink selected; owner access for SteamOS validation | Added the base-neutral C/Rust ABI smoke probe at `tools/probes/abi/`. The [G2 probe](tools/probes/g2/README.md) checks synthetic ADD, conditional branch, bounded store/load and vector immediate cases with both pinned candidate emitters on hosted Windows x86-64 and macOS ARM64. Both synthetic variants link with the Android and iOS SDKs. Both pinned upstream lifters discover and emit authored functions that pass native branching, direct and indirect dispatch, and return-address checks. The base ADR and emitter provenance are recorded. The production dependency and license inventory and remaining feasibility gates are open. | Desktop CI runs the C/Rust callback, ownership and bounded scratch checks on macOS ARM64 and Linux x86-64. The C/Rust driver and both emitted C fixtures link for Android ARM64 and separate iOS device and simulator targets. The lifted functions run on desktop. The Windows DLL probe exercises emitted ProjectReLink code through the Rust ABI stub. The production ABI and game lifting remain open. A [software Vulkan probe](tools/probes/vulkan/README.md) verifies compute dispatch and offscreen triangle drawing with mapped readback on hosted Linux. Both Vulkan probes link for Android ARM64 via the API 24 NDK and have an explicit mode to select a compatible hardware GPU. An explicit-target ADB runner prepares and checks both hardware readback fixtures. Android Vulkan execution remains open pending an authorized ARM64 target. A [Metal harness](tools/probes/metal/README.md) verifies compute and offscreen triangle readback on the hosted Apple Paravirtual device. The [simulator probe](tools/probes/abi/README.md) signs and verifies an ARM64 UIKit app, installs it on a fresh iOS Simulator and checks the C/Rust driver result from the app sandbox. Android CI builds and verifies a test-signed ARM64 NativeActivity APK. The Android runtime verifier is ready to check the driver's completion on an ARM64 ADB target. Android runtime execution and physical iOS validation remain open. | M6, M11–M13, M16–M18 |
| U02 Workspace and shared contracts — partial | U00 policy; G3 contract draft | Workspace now preserves the root checker and adds dependency-free `oot-contracts` copy-identity syntax and target-profile types. The versioned in-memory settings contract covers resolution, 30/60 FPS, upscaler choice and extras. The bounded schema v1 JSON codec round-trips those values and can atomically replace an explicit settings file. Windows resolves and persists the per-user settings file under Local AppData. An absent file supplies defaults. Linux resolves and persists settings under the XDG config location. Android settings use a fixed path under the app-private files directory supplied by the platform. Android framework wiring, other platform locations and migration remain open. | Root CLI remains callable; workspace packages check/test/lint with no game-dependent build scripts. Schema v1 JSON round trips, bounded reads and atomic replacement pass. Launcher wiring and migration remain open. | M4–M8, M10–M11 |
| U03 Copy/version gate and asset validation — partial helper only | U02; selected base metadata format from U01 | The pure identity gate checks exact program/update/build values. A synthetic acceptance token binds the two exact validated fixture byte slices. Bounded stream capture can retain its own validated bytes after the original inputs are gone. The synthetic Zstandard decoder checks single-frame structure, compressed input size, window size, decoded size, and the optional content checksum. Compressed authored assets pass through these checks before the exact fixture bytes can form an owned snapshot. A fixed directory loader validates identity before reading the two authored fixture files into an owned snapshot. Real copy inspection and bounded extraction remain. | Fake copies accept only `0400486024DEC000` / `v131072` / `e0f3ccfa`; reject traversal, wrong identity and damaged required assets before installing anything. Preflight is not the acceptance authority. | M6–M7, M10 |
| U04 Local build orchestration — partial | U03, G1–G3; G5 for mobile | Added the bounded host-only synthetic probe in `crates/build/`: direct compiler invocation for a bundled C fixture, runnable self-check, private staging and same-filesystem generation publication. An additional entry point stages both files from an owned `oot-copy` snapshot and publishes the generation after the native fixture reads back the exact bytes. Real build orchestration still needs the selected recompiler, G3 ABI and mobile gates. Retain C++/Python only inside the base recompiler boundary. | Hosted Windows verifies distinct runnable generations from concurrent builds. It checks that compiler failure, staged executable rejection and cancellation during direct compiler or executable execution preserve a prior generation. A versioned SHA-256 manifest records each newly verified synthetic executable and lets callers detect changes. A synthetic shared library loads on hosted Linux and calls through a versioned function table into the Rust ABI probe. The Windows DLL bridge tests emitted ProjectReLink code and Rust-owned scratch memory through the versioned table. The standalone native probes link for Android ARM64. Compiler and probe launch failures have distinct diagnostics. Windows process-tree containment covers synthetic compiler and probe descendants through cancellation and staging cleanup. A base-neutral cache key now covers the staged fixture bytes, target, compiler identity, fixed options and ABI and schema versions. An opt-in build publishes a bounded key receipt with the verified artifact. A caller can verify a selected generation against its expected key and executable bytes. Automatic cache reuse, real generated libraries and game target builds remain open. | M6, M11, M19 |
| U05 Rust runtime and C ABI — planned | G3, U02; U04 needed for game boot only | Start with the reference ABI stub for U04 synthetic linking. Then implement memory/address translation, threads/synchronization, timing, filesystem/save calls, input, audio/video services and diagnostic/error boundary. Derive the exact required host-call inventory from the chosen base. | Synthetic ABI conformance and service tests; boot at each incremental replacement on owner copy. Do not remove an existing service until equivalent behavior is proved. | M9, M11 |
| U06 Render interface and Vulkan backend — planned | G4, U05 contracts | Rust render command/resource model; Vulkan binding and surface integration, shader translation, textures, barriers, pipeline cache and presentation. `ash` is a candidate. | Synthetic draw/compute/readback tests, validation clean, then owner first frame on Windows and SteamOS; Adreno feature audit. | M3, M9, M12, M14–M15, M18 |
| U07 Metal backend — planned | G4, U05 contracts; can parallel U06 after shared interface | Rust Metal bindings, shader translation to supported Metal input, texture conversions, resource synchronization and presentation. Evaluate bindings and shader tools against the probe, not API names alone. | Synthetic draw/compute/readback on Mac, then signed iOS first frame and lifecycle test; no Vulkan backend masquerading as native Metal. | M12, M16–M17 |
| U08 Saves and safe session lifecycle — partial | U02, G6; U05 filesystem boundary | Added the bounded local backup probe in `crates/saves/`: it publishes a verified generation and receipt for an authored fake save directory, rejects unsupported entries and out-of-bound input, preserves the prior backup when a copy or verification fails, and restores exact bytes into an empty directory. A pure relay decision probe distinguishes first sync, one-sided changes, conflicts, missing sides and offline defer against fake revisions. The save-relay adapter and manifest, per-platform save roots and operational sync remain open. Sync before launch and after clean exit, and preserve dirty state after a crash. Save progress parser or explicit unavailable state. | Fake relay and filesystem tests; safe offline retry; backup/restore and version migration tests; owner save round trip on all six devices. Never sync caches, keys or game libraries. | M2, M5, M19 |
| U09 Controller-first launcher and settings — partial | U02, G6; wire U03–U08 as available | The dependency-free contracts probes model Continue and Settings with synthetic controller actions and validated settings. Setup tracks copy verification and synthetic build with typed failure, cancellation and retry. Launcher pages, controller mappings, persistence and the toolkit ADR remain open. | Synthetic tests cover bidirectional focus wraparound, confirm, Back with focus restoration and draft discard, and the exact settings payload on Apply. Setup tests cover ordered progress, retries and rejection of stale attempt events. Fake save and runner lifecycle tests, runtime delivery and owner navigation on every platform remain open. | M5, M8 |
| U13 Upscaling, caches and frame pacing — planned | U06–U07; G6 for reused FSR code | FSR Rust-renderer integration on Vulkan, MetalFX on Apple, cache stamps keyed by backend/device/driver/shader/tool version, warm-up and invalidation, 30/60 caps and frame-time capture. | Native-resolution baseline before upscaling; 30-minute handheld soaks at target resolution; device-specific cache invalidation tests. Frame generation is not required for 1.0. | M3, M8, M13 |
| U14 Compatibility and completion — planned | Relevant playable packages U05–U13 | Chosen-base open-bug inventory at approval, one test/repro per defect, private playthrough journal, completion criteria and release checklist. | All known play-breaking issues fixed or owner-ruled nonreproducible; M1 100% playthrough and all device/save/performance checks complete. | M1–M3, M9–M10 |

Uxx identifies a work package. Mxx refers to a requirement in [SPEC.md](SPEC.md). U10 is the shared desktop packaging package and has separate Windows and SteamOS checks. U11 has separate macOS and iOS checks.

Critical path: establish toolchain and portability evidence (U00–U01), then extend contracts and local setup (U02–U04), reach runtime and renderer milestones (U05–U07), and finish platform packages, performance, and the device acceptance checks. Saves and launcher work can proceed against fakes once shared contracts exist. Start mobile feasibility probes during U01.

## Android

| Package | Depends on | Code and tools to build | Acceptance gate | Musts |
|---|---|---|---|---|
| U12 Android packaging and local build — blocked by feasibility | G2, G4–G5, U04–U06, U08–U09 | Android app shell/entry, SDK/NDK linkage, Gradle package, Storage Access Framework import, validated app-local compiler and generated-library loading; controller and surface lifecycle. | Adreno device builds from owner copy and plays; rotation/background/surface loss and storage pressure preserve state. Host NDK compilation alone is not on-device compilation. | M6, M18–M19 |

- Prove the Android ARM64 path with a synthetic C/Rust library first. Use the Android SDK, NDK and Gradle for host builds and `adb` for installation and device logs. Separately prove the compiler and loader that can run on the phone under the app's storage and execution rules.
- Compare Android lifecycle and power handling with the [peer survey](PEERS.md#adjacent-apple-and-android-projects). BananaNative lists version 2.0 on its separate stack. Verify our supported update and local build path independently.
- The BananaNative-derived policy now accepts raw Android battery and thermal readings through a tested adapter. The future local build scheduler still needs to collect those readings at step boundaries. The synthetic build can derive a private staging and publication root from the app's no-backup directory. Live platform wiring, Storage Access Framework input, Adreno Vulkan capability checks, controller mapping, audio, and surface/background recovery remain open. Measure storage, memory and build time on the target device.
- Gate delivery on an owner-copy build and successful play on Adreno. Confirm save preservation across process death and updates. A host-built APK and a Rust target check cover earlier stages.

## iOS and iPadOS

| Package | Depends on | Code and tools to build | Acceptance gate | Musts |
|---|---|---|---|---|
| U11 Apple packaging and lifecycle — blocked by feasibility | G2, G5, U04–U05, U07–U09 | Apple silicon Mac app; target-specific C linking, Xcode SDK/signing, iOS bundle, cable install/re-sign support, sandbox imports, controller APIs and pause/resume. | Native Mac play; iPhone/iPad install, all mapped buttons, resume and re-sign after actual expiry. Mac-generated artifact remains private and per-device; no build hub or redistribution. | M6, M16–M17, M19 |

- Use the imported nxnative macro check to audit the M1 compiler feature floor. Start with a synthetic Rust/C app linked with Xcode and the iOS SDK. Keep simulator and device targets separate. Prove physical-device installation and execution before adopting a game-library packaging approach.
- The [peer survey](PEERS.md#adjacent-apple-and-android-projects) includes a user-reported Xcode install with a free Apple ID on an iPhone 18 Pro running nxnative. Use that report as a feasibility lead and repeat the tests with our build and signing route.
- Resolve the M6 and iOS platform-row wording with the owner. The current platform row puts the Apple toolchain on the Mac. Prove local build, link, provisioning, cable installation, expiry reporting, and one-step re-signing with the owner's free Apple ID.
- Implement native Metal and MetalFX where supported, Game Controller input, sandboxed imports, and pause/resume and save recovery. Gate on mapped Xbox, PlayStation or MFi input, play on an iPhone or iPad, and re-signing after expiry.

## macOS

- U11 shares source with iOS and has its own desktop validation. Build and link for Apple silicon with Xcode command-line tools, SDK, Clang, and Rust's `aarch64-apple-darwin` target. Verify selected recompiler output and desktop host ABI without Rosetta.
- Use the imported NX2Apple Mach-O path check as one bundle validation step, then verify resolved libraries and signatures on a Mac. Bring up native Metal presentation and MetalFX after synthetic shader and resource tests. Add bundle paths, controller and audio support, game-library loading, and save-safe updates.
- Gate on an owner-copy build, installed native app, controller play and save round trip on an Apple silicon Mac.

## Windows

| Package | Depends on | Code and tools to build | Acceptance gate | Musts |
|---|---|---|---|---|
| U10 Desktop packaging and Steam integration — planned | U04–U06, U08–U09 | Linux/SteamOS bundle and Windows package, native paths, updater, controller mapping, Steam shortcut and owner-provided/permitted artwork. Add application release allowlists. | Clean installs/updates with saves intact; Game Mode hour on both handhelds; Windows controller hour; packages contain no game material. | M10, M14–M15, M19 |

- Use the pinned Rust MSVC toolchain, Visual Studio Build Tools and Windows SDK, or record a compatible selected-base toolchain. Validate DLL loading, wide paths, runtime redistributables, Vulkan capability errors, and controller/audio selection.
- The hosted Windows DLL probe passes the emitted ProjectReLink callback and scratch-memory checks. The synthetic Windows packaging check verifies and runs an archive containing only the authored executable and its artifact record. A standalone verifier checks the two-entry allowlist and bounded extracted bytes against the record.
- Package the launcher and runtime with a clean install and rollback path. Verify accurate errors for missing toolchains or unsupported hardware. Gate on a native owner-copy build, settings reaching the runtime, save-safe update, and a controller play hour on the RTX 3090 Ti.

## Linux (SteamOS)

- U10 shares packaging ownership with Windows. Bring up the pinned ProjectReLink recompiler with the native toolchain, then validate Vulkan loader and driver behavior, paths, controller input and audio on SteamOS. Record frame times and soak results on both handhelds.
- The RedTunic adaptation adds an XDG desktop Exec quoting helper on this branch. Desktop entry installation and Steam registration remain separate work. Evaluate Longshot's Linux build and AppImage tooling as source references. Check portability, package dependency boundaries and licensing independently of the peer renderer. Validate clean installs in the distribution format chosen for this project.
- Register the launcher and permitted artwork with Steam, preserve unrelated entries, and test Game Mode launch and built-in controls. Gate on both handhelds, a one-hour play check, 30-minute frame-time soaks at native screen size, and save/update recovery.

## Requirement coverage and immediate queue

| Must | Work packages | Audited status |
|---|---|---|
| M1 100% completion | U14 | Planned |
| M2 one save everywhere | U08, U14 | Planned |
| M3 handheld frame rate | U06, U13, U14 | Planned |
| M4 verified merges | U00, all packages | Partial: hosted matrix has passed; each merge still requires its checks |
| M5 Continue screen | U08–U09 | Planned |
| M6 per-device build | U01, U03–U04, U11–U12 | Partial: frame preflight, staged host build and mobile ABI link probes; per-device game-library builds pending |
| M7 exact supported version | U03 | Partial: pure identity gate present; copy inspection remains planned |
| M8 settings and extras | U09, U13 | Planned |
| M9 known play-breaking bugs | U05–U07, U14 | Planned |
| M10 no game material | U00, U03, U10, U14 | Ongoing review; automated release gate planned |
| M11 Rust and C ABI | U01–U02, U04–U05 | Synthetic ReLink DLL bridge passes on Windows; production runtime and build integration planned |
| M12 native renderers | U06–U07 | Planned |
| M13 upscaling | U13 | Planned |
| M14 handheld Steam integration | U10 | Planned |
| M15 Windows controller play | U10 | Planned |
| M16 native Mac | U11 | Planned; feasibility gate open |
| M17 signed iOS/controller/re-sign | U11 | Planned; feasibility gate open |
| M18 Android local build/play | U12 | Planned; feasibility gate open |
| M19 safe updates | U04, U08, U10–U12 | Planned |

Next, inventory the pinned ProjectReLink recompiler's dependencies and host calls (U01/G1–G3). Use the private staging and verification path in U04 to build and publish a generated synthetic library. Validate ProjectReLink on SteamOS handhelds in parallel with the synthetic work. Real copy acceptance in U03 precedes any game installation.

## References for proposed tools

Tool documentation was checked during this audit; it is guidance, not proof that our port works. [Rust iOS target documentation](https://doc.rust-lang.org/stable/rustc/platform-support/apple-ios.html) explains target/SDK requirements. [Android NDK CMake documentation](https://developer.android.com/ndk/guides/cmake) covers host-driven native app builds, not our unproved on-device compiler. [Slint platform/licensing FAQ](https://slint.dev/faqs) establishes it as a candidate to probe. Use exact selected versions in implementation ADRs.
