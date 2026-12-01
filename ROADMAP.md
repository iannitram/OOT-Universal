# Universal build roadmap

## Audited position — 2026-12-01

This update checks `main` at [`aa201329`](https://github.com/iannitram/OOT-Universal/commit/aa201329c92568383658e4be04d5ef5f1dd2eead). The November 30 workspace audit covered [`47c8ba39`](https://github.com/iannitram/OOT-Universal/commit/47c8ba3987de82cdf9bfd2dedff249bda6c730f6). The project is in **Spec**. The owner selected ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`. Longshot remains a reference. Spec approval and SteamOS validation are open. See [SPEC.md](SPEC.md), [PIPELINE.md](PIPELINE.md) and [PEERS.md](PEERS.md).

The owner has directed the selected ReLink path to remain the common code-generation standard across Windows, Linux, iOS and Android. These targets still need native platform integration; the direction itself is not build or device acceptance evidence. See [ADR 0001](docs/adr/0001-select-projectrelink.md).

**The repository has a tested synthetic foundation.** Seven Rust workspace packages cover frame preflight, shared contracts, copy checks, staged builds, platform helpers, settings persistence and save backup. The workspace also has pure models for save-relay decisions and launcher focus and setup. Standalone probes exercise parts of translation, the C/Rust ABI, native toolchains, graphics and packaging. The [code map](docs/code-map.md) lists the source and evidence.

The playable path still needs owner-copy acceptance, production integration of the selected recompiler, a game runtime and renderer, a launcher, live save-relay and application packages. The Windows ZIP, Android APK and iOS Simulator app are authored validation fixtures. Each proof below states the platform and what ran.

| Evidence | Recorded result |
| --- | --- |
| Workspace | On the November 30 baseline, hosted Linux, Windows and macOS passed workspace tests, formatting and strict Clippy. Android ARM64 and iOS device and simulator ARM64 passed Rust target checks. [Rust checks](https://github.com/iannitram/OOT-Universal/actions/runs/46544228142) |
| Windows synthetic build | On the November 30 baseline, native Clang tests covered staged publication and keyed generation verification. The job verified the two-entry ZIP and ran the extracted executable. [Windows staged build](https://github.com/iannitram/OOT-Universal/actions/runs/46544228135) |
| Specialized probes | The path-filtered workflows have separate proof for native desktop ABI and translation, SDK linking, software Vulkan, paravirtual Metal and iOS Simulator launch. Their runs are listed in the [code map](docs/code-map.md#hosted-verification). |

**Partial** means a named subset exists. **Planned** means the package has no implementation of its own. **Blocked** means an identified prerequisite prevents delivery. A requirement is complete when its acceptance checks pass. An SDK link, simulator launch and owner-device session are different checks.

## Progress through December 1, 2026

### Landed on main

| Package | Completed increment |
| --- | --- |
| U01 / G1–G3 | Recorded the owner’s choice of ProjectReLink v0.7.9.2 and the Windows benchmark. Verified authored ADD, STR and LDR through the version 1 Rust ABI in the standalone Windows DLL bridge. [PR #110](https://github.com/iannitram/OOT-Universal/pull/110) |
| U08 | Gated a caller-owned update on verified save backup. Each update keeps its own restore point. Windows tests restored the exact pre-update bytes after a later backup ran. [PR #116](https://github.com/iannitram/OOT-Universal/pull/116) |
| U09 / U10 validation | Connected authored fixture acceptance to the staged executable build. The setup runner reports progress, copy rejection, build failure and cancellation, and supports retry. Hosted Windows passed the native setup and synthetic ZIP checks. [PR #117](https://github.com/iannitram/OOT-Universal/pull/117) · [Merged-main Windows run](https://github.com/iannitram/OOT-Universal/actions/runs/46742324957) |

### Verified in open pull requests

| Package | Completed evidence | Remaining acceptance |
| --- | --- | --- |
| U04 Windows DLL | The pinned ReLink emitter builds an authored DLL through private U04 staging. The worker loads and self-tests the DLL through the Rust ABI. U04 verifies the digest and publishes the generation. Failed workers, digest rejection and cancellation preserve the previous verified generation. Hosted Windows publication passed in the open PR. [PR #119](https://github.com/iannitram/OOT-Universal/pull/119) · [Current Windows publication job](https://github.com/iannitram/OOT-Universal/actions/runs/46758826817/job/143041650919) | The separate [iOS ABI SDK link](https://github.com/iannitram/OOT-Universal/actions/runs/46758826871) passed. Rust/macOS, iOS device/simulator and G2 macOS checks remain pending on the current head. Merge, production library generation, runtime integration and owner-copy build acceptance remain. |
| U01 / G1–G3 source inventory | Recorded build entry points, dependency and license evidence, host-service families and applicable upstream tests at the pin. The version and NUP verification fixtures passed on Windows. Five upstream path cases stopped at fixture symlink creation. [PR #121](https://github.com/iannitram/OOT-Universal/pull/121) | Complete the production dependency and license review, trace the required host calls and define the ABI. Validate SteamOS on the owner handhelds. [Issue #109](https://github.com/iannitram/OOT-Universal/issues/109) |
| U03 NUP title and ExeFS | Read-only preflight verifies the bounded table of contents and requires a unique exact program and update match. The raw and Zstandard paths check the selected ExeFS `main` NSO build ID. The full-record mode checks logical length, SHA-256 and the Zstandard checksum when present. Authored fixtures cover the success and rejection paths. [Title preflight #122](https://github.com/iannitram/OOT-Universal/pull/122) · [Raw NSO #125](https://github.com/iannitram/OOT-Universal/pull/125) · [Compressed NSO #126](https://github.com/iannitram/OOT-Universal/pull/126) · [ExeFS integrity #128](https://github.com/iannitram/OOT-Universal/pull/128) | Merge the dependent stack and validate the required assets before accepting an owner copy. |
| U03 RomFS record | [PR #130](https://github.com/iannitram/OOT-Universal/pull/130) checks the required versioned resource-table path and metadata. The open [PR #138](https://github.com/iannitram/OOT-Universal/pull/138) reuses the checked NUP selection and verifies the selected record’s complete logical length and recorded SHA-256. For an outer Zstandard record it consumes exactly the selected stored extent and checks the outer checksum when present. It then verifies exactly one bounded standard inner Zstandard frame, checks its declared content size when present, validates its checksum when present, requires complete decoding with no trailing bytes, and enforces input, window, block and decoded-output limits. This establishes frame and byte integrity for that record; it does not establish the table schema or entries. | The next increment is [issue #139](https://github.com/iannitram/OOT-Universal/issues/139), which checks the selected direct ExeFS module set and each NSO0 prefix. Full module bodies and non-main build IDs, NPDM contents, the rest of the required asset set, owner-copy acceptance and production first boot each need separate evidence. |
| U12 Android loader | The explicit-target ARM64 loader verifier passed mocked ADB tests and hosted NDK linkage. [PR #118](https://github.com/iannitram/OOT-Universal/pull/118) · [Hosted NDK run](https://github.com/iannitram/OOT-Universal/actions/runs/46738882671/job/142970197745) | Run the shared-library loader and NativeActivity APK on an authorized ARM64 target. Adreno readback and app-local compilation have separate checks. [Loader issue #115](https://github.com/iannitram/OOT-Universal/issues/115) · [APK issue #72](https://github.com/iannitram/OOT-Universal/issues/72) |

The previous combined Windows verification checkout passed 180 default workspace tests, 14 native compiler-dependent cases, 24 mocked Android tests, strict Clippy and formatting. A separate [iOS synthetic ABI SDK link](https://github.com/iannitram/OOT-Universal/actions/runs/46758826871) passed for PR #119. On that current PR head, Rust macOS host checks, iOS device and simulator target checks, and the G2 macOS ARM64 probe remain queued; other open PR heads also have their own queued or canceled Apple checks. These statuses are distinct from the successful Windows publication, source review, merge state and owner-device acceptance. [Combined evidence](https://github.com/iannitram/OOT-Universal/pull/130) · [Current Windows DLL publication job](https://github.com/iannitram/OOT-Universal/actions/runs/46758826817/job/143041650919)

The selected resource-table record and bounded inner-frame check are in PR #138. Issue #139 is the next copy-acceptance increment. Complete required asset-set acceptance, owner-copy acceptance and production first boot remain separate open gates. SteamOS base validation and Spec approval remain separate open gates too. Production recompiler and runtime integration, launcher packaging and signing also remain open.

Current hosted status: #119's Windows DLL publication and separate iOS ABI SDK link passed. Its Rust/macOS, iOS device/simulator and G2 macOS checks remain pending. Independent open increments are build-cache selection [#140](https://github.com/iannitram/OOT-Universal/pull/140), fake-service launcher/session [#141](https://github.com/iannitram/OOT-Universal/pull/141), save-relay contract [#142](https://github.com/iannitram/OOT-Universal/pull/142), and controller/focus adapter [#143](https://github.com/iannitram/OOT-Universal/pull/143). They remain separate from #139's U03 sequence.

## Decisions and feasibility gates

The gate and work-package tables below use the audited main baseline. Open PR evidence is recorded above.

| Gate | Verified to date | Exit evidence still needed |
| --- | --- | --- |
| G1 Base and provenance | The [selection ADR](docs/adr/0001-select-projectrelink.md) records the exact source pin and [Windows benchmark](docs/validation/base-benchmark.md#windows-desktop-evidence). | Validate SteamOS on the owner handhelds. Inventory build dependencies, licenses, applicable upstream tests and the file-level reuse boundary. Spec approval remains a separate owner action. |
| G2 ARM64 recompiler output | Both pinned candidate emitters and lifters pass authored instruction, branch and call cases on hosted Windows x86-64 and macOS ARM64. Both instruction fixture variants link against Android and iOS SDKs. The selected ProjectReLink emitter also passes the Windows DLL ABI bridge. | Audit guest address mapping, threading/TLS and instruction coverage needed by the selected base. Prove mobile execution for the relevant emitted code. |
| G3 Rust ABI/runtime contract | The standalone C/Rust driver checks versioned calls, callbacks and bounded scratch access. A separate Linux and Windows loader calls the Rust probe through a function table. On Windows, the ProjectReLink-emitted fixture exercises ADD, STR and LDR through that table. | Extract the selected base's calling conventions and host-service inventory. Record the production ABI, ownership and shutdown contracts. |
| G4 Native graphics path | Compute and offscreen draw pass on hosted Linux Lavapipe and an Apple Paravirtual device. Android ARM64 Vulkan probes link and have a runner tested with mocked ADB for an explicit hardware target. | Run Android hardware readback on an authorized target. Validate physical GPU capabilities, shader and resource requirements, presentation and recoverable device or surface loss. |
| G5 Per-device build and signing | Hosted CI packages a test-signed Android ARM64 NativeActivity APK and launches an ad hoc signed ABI app in an ARM64 iOS Simulator. Separate device SDK link checks pass. | Finish the authorized Android ARM64 APK launch in [#72](https://github.com/iannitram/OOT-Universal/issues/72). Prove an app-accessible Android compiler and loader. Confirm the Mac/iOS build boundary in M6, then prove physical iPhone/iPad provisioning, cable install and re-sign after expiry. |
| G6 Shared integrations and UI | Pure focus, setup and relay decision models are available for adapter tests. | Audit pinned save-relay, sibling launcher and FSR APIs and licenses. Test desktop and mobile focus with candidate UI and controller backends. Record the choice in an ADR. |

[ADR convention](docs/adr/README.md) and [ProjectReLink selection](docs/adr/0001-select-projectrelink.md).

## Work packages

| Package | Landed on the audited baseline | Remaining work and acceptance | Depends on |
| --- | --- | --- | --- |
| U00 Build evidence and repository guardrails · partial | Rust 1.100.0 pin, workspace matrix, synthetic fixture policy and scoped Windows ZIP allowlist. | Keep CI green per merge. Extend the allowlist to application releases, verify artifact contents and licenses, and keep private inputs out of release and validation paths. | Repository policy |
| U01 Portability and base decisions · partial | G2 translation, native ABI, Vulkan and Metal harnesses, mobile SDK link and packaging probes. See the gates above. | Complete G1–G6 where they gate delivery. Record native and owner-device results separately. | Owner access for G1 and physical checks |
| U02 Workspace and shared contracts · partial | Dependency-free identity, target and settings types. Schema v1 JSON with bounded reads and atomic writes. Settings stores for Windows, Linux and explicit Android app-private files paths. | Add platform adapters, migration and any contracts required by the selected ABI and launcher. Prove controller mappings and device capability validation in their callers. | U00, G3 for ABI contracts |
| U03 Copy/version gate and asset validation · partial | Structural Zstandard CLI, exact identity gate, bounded synthetic decoding and owned snapshots from streams and an authored fixed directory. | Inspect the selected base's real metadata and required assets. Validate bounded extraction and bind the build to accepted bytes. Reject unsupported or damaged owner copies before installing. | U02, G1 |
| U04 Local build orchestration · partial | Host C fixture builds, private staging, cancellable compiler and probe execution, runnable self-check, atomic generation publication, executable byte verification and opt-in cache-key receipts. | Build, load, self-test and publish a ProjectReLink-generated DLL from an authored fixture through this staging path in [#111](https://github.com/iannitram/OOT-Universal/issues/111). Integrate the production ABI and implement verified cache lookup, reuse and recovery. Prove an owner-copy build and save preservation on each route. | U03, G1–G3, G5 on mobile |
| U05 Rust runtime and C ABI · planned | U01 probe is the starting reference. | Implement the selected base's memory, threads, timing, filesystem, input, audio/video and error services. Prove incremental boot with the owner copy. | G3, U02, U04 for game boot |
| U06 Render interface and Vulkan backend · planned | U01 Linux software and Android link probes exercise stand-alone graphics cases. | Define renderer semantics, implement native Vulkan, translate shaders and guest graphics state, and prove first frame, presentation and recovery on Windows, SteamOS and Adreno. | G4, U05 contracts |
| U07 Metal backend · planned | U01 standalone macOS Metal probe exercises compute and draw. | Implement the Rust Metal backend, shader translation, resource synchronization and presentation. Prove first frame on Mac and signed iOS builds. | G4, U05 contracts |
| U08 Saves and safe session lifecycle · partial | Bounded local backup and verified restore with a receipt. A caller-owned update can run after backup verification, with an isolated restore point for each update. Pure relay decisions distinguish first sync, edits, conflicts, missing sides and offline defer. | Build the save-relay adapter and manifests, per-platform save roots and progress reporting. Wire pull before launch, push after clean exit, and recovery after crash or offline use. Verify restart and round trips across all owner devices. | U02, G6, U05 filesystem boundary |
| U09 Controller-first launcher and settings · partial | Pure Continue/Settings focus and typed Apply effects. The setup runner connects authored directory acceptance to the staged executable build. It reports ordered progress, failure and cancellation and supports explicit retry. | Choose and test a toolkit. Build Continue, Setup, Settings, Saves and About pages. Connect real work, settings, save metadata and runtime. Verify navigation and settings delivery on each device. | U02, G6, U03–U08 as available |
| U10 Desktop packaging and Steam integration · partial | Windows synthetic ZIP tooling. Linux XDG settings and desktop Exec quoting are available as helpers. | Deliver Windows and SteamOS application packages, updates and rollback. Install a Steam shortcut and permitted artwork. Verify Game Mode and controller play on the owner devices with saves intact. | U04–U06, U08–U09 |
| U11 Apple packaging and lifecycle · blocked by feasibility | U01 has device and simulator links and simulator execution. Apple compiler-target and Mach-O report checks are available as helpers. | Resolve the Mac/iOS build split. Build a native Mac app and prove physical iPhone/iPad install, controller mapping, lifecycle, signing expiry and re-sign. | G2, G5, U04–U05, U07–U09 |
| U12 Android packaging and local build · blocked by feasibility | U01 has ARM64 linkage, APK packaging and ADB verification tools. Helpers interpret power and thermal readings and resolve private build and settings paths. | Prove APK execution, Adreno hardware readback and an app-accessible local compiler. Add owner-copy import, native loading, controller/audio and surface lifecycle. Prove build, play and recovery on the owner device. | G2, G4–G5, U04–U06, U08–U09 |
| U13 Upscaling, caches and frame pacing · planned | U02 represents cap and upscaler preferences. | Integrate Vulkan FSR and MetalFX, renderer cache validation and frame pacing. Record native-resolution baselines and soak results. | U06–U07, G6 for reuse |
| U14 Compatibility and completion · planned | Acceptance criteria are in the spec. | Triage the approved base's known play-breaking bugs. Finish the private 100% playthrough and all device, save, performance and release checks. | Playable packages U05–U13 |

## Platform acceptance

| Route | Next evidence |
| --- | --- |
| Windows | Run the staged generated-DLL check in #111. The standalone emitted ABI bridge has passed. Verify installed-app rollback, runtime settings, Vulkan and controller/audio selection. Run the one-hour controller test on the RTX 3090 Ti. |
| Linux / SteamOS | Validate ProjectReLink on the owner handhelds. Verify the toolchain, Vulkan loader, controller and audio on SteamOS. Test clean installation, Steam Game Mode registration and permitted artwork. Run one hour of play and a 30-minute frame-time soak on each handheld. |
| Android | Separate emulator and hardware evidence. Run the authored APK and hardware Vulkan probes on authorized targets. Measure memory, storage and build time for app-local compilation. Verify import, suspend/resume, process death and update recovery. |
| macOS | Validate the chosen compiler target and dynamic-library resolution on Apple silicon. Prove native app install, build, Metal presentation, controller play and save round trip. |
| iPhone / iPad | Establish per-device artifact provisioning and physical cable install using the owner's free Apple ID. Verify controller mappings and save-safe resume, then re-sign after the seven-day expiry. |

## Requirement coverage

| Must | Packages | Evidence and remaining acceptance |
| --- | --- | --- |
| M1 100% completion | U14 | Planned. Owner playthrough and completion log pending. |
| M2 One save everywhere | U08, U14 | Partial. Local backup/restore and fake relay decisions exist. Live save-relay and six-device restart round trips remain. |
| M3 Handheld frame rate | U06, U13, U14 | Planned. Native-size handheld frame-time soaks remain. |
| M4 Verified merges | U00, all packages | Partial. Hosted workspace coverage passed on the November 30 baseline. The audited main Windows staged-build run also passed. Production launcher and runtime builds remain unavailable. Historical billing and runner cancellations are separate from source failures. |
| M5 Continue screen | U08–U09 | Partial. Fake Continue/Settings and native synthetic setup checks pass. Save details, launch and device navigation remain. |
| M6 Per-device build | U01, U03–U04, U11–U12 | Partial. Host fixtures and mobile link/package probes pass. Each required game-library build route and the Mac/iOS split remain open. |
| M7 Exact supported version | U03 | Partial. Pure checks enforce the supported tuple for supplied IDs. Real metadata and asset acceptance remain. |
| M8 Settings and extras | U02, U09, U13 | Partial. Validated settings, file stores and a synthetic Apply payload exist. Controller mappings, capabilities and runtime delivery remain. |
| M9 Known play-breaking bugs | U05–U07, U14 | Planned. Freeze the bug inventory after base choice and check each defect on owner devices. |
| M10 No game material | U00, U03, U10, U14 | Ongoing. Authored-fixture policy and the Windows validation archive allowlist are in use. Application release auditing remains. |
| M11 Rust and C ABI | U01–U02, U04–U05 | Partial. The pinned ReLink emitter passes the Windows synthetic DLL ABI bridge. Production build, runtime and launcher integration remain. |
| M12 Native renderers | U06–U07 | Partial evidence from the U01 graphics probes. Both Rust backends, presentation and game drawing remain planned. |
| M13 Upscaling | U13 | Planned. Vulkan FSR and MetalFX sessions remain. |
| M14 Handheld Steam integration | U10 | Partial helper evidence. Steam shortcut installation, artwork and Game Mode play remain. |
| M15 Windows controller play | U10 | Planned. Synthetic native builds and ZIP checks precede the controller session. |
| M16 Native Mac | U11 | Blocked by production build and app feasibility. Native tooling probes precede owner-copy play. |
| M17 Signed iOS play and re-sign | U11 | Blocked by physical-device signing and lifecycle feasibility. Simulator app evidence is available. |
| M18 Android local build and play | U12 | Blocked by app-local compiler and hardware validation. ARM64 APK packaging and verifier code are available. |
| M19 Safe updates | U04, U08, U10–U12 | Partial. Synthetic builds preserve prior generations on tested failures. Local backup and restore work on fake saves. The synthetic update gate preserves an exact restore point across subsequent backups. Launcher update wiring and owner-device checks remain. |

## Baseline implementation sequence

1. Build and publish the authored ReLink DLL via U04 (#111), then inventory the selected toolchain and host interfaces (#112). Track SteamOS validation under [#109](https://github.com/iannitram/OOT-Universal/issues/109).
2. Run [#72](https://github.com/iannitram/OOT-Universal/issues/72) when an authorized Android ARM64 target is available. Treat APK execution, Adreno readback and app-local compilation as separate checks.
3. Continue base-independent work where it removes a named gap. The next candidates are verified build-cache selection, a fake-service launcher/session contract, and pinned save-relay and toolkit adapter probes.
4. After G1 and the relevant feasibility exits, join the real copy gate and staged build to the selected recompiler and Rust ABI. Bring up native graphics and device packaging from that path before recording owner acceptance.
