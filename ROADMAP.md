# Universal build roadmap

## Audited position — 2026-12-02

This phase rechecked `main` at [`066a98bc`](https://github.com/iannitram/OOT-Universal/commit/066a98bcbd04c0b1ec356f9c8ad8900c92de4404). Active PR progress below is separate from that unmodified main baseline. The project is in **Spec**. The owner selected ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`. Longshot remains a reference. Spec approval and SteamOS validation are open. See [SPEC.md](SPEC.md), [PIPELINE.md](PIPELINE.md) and [PEERS.md](PEERS.md).

**The repository has a tested synthetic foundation.** Seven Rust workspace packages cover frame preflight, shared contracts, copy checks, staged builds, platform helpers, settings persistence and save backup. The workspace also has pure models for save-relay decisions and launcher focus and setup. Standalone probes exercise parts of translation, the C/Rust ABI, native toolchains, graphics and packaging. The [code map](docs/code-map.md) lists the source and evidence.

The playable path still needs owner-copy acceptance, production integration of the selected recompiler, a game runtime and renderer, a launcher, live save-relay and application packages. The Windows ZIP, Android APK and iOS Simulator app are authored validation fixtures. Each proof below states the platform and what ran.

| Evidence | At this baseline |
| --- | --- |
| Windows Rust workspace | On Windows x86-64 with Rust/Cargo 1.100.0 and LLVM 23.1.5, the prior Windows phase passed workspace all-targets build, workspace tests, formatting and strict all-features Clippy. PR [#144](https://github.com/iannitram/OOT-Universal/pull/144) records the selected ExeFS census check. |
| Windows native ReLink | On Windows with Clang 23.1.5, the native DLL regression passed and the staged worker preserved prior verified output on failure and cancellation. See [#119](https://github.com/iannitram/OOT-Universal/pull/119). |
| Automatically triggered hosted checks | Checks attached to these PRs are recorded in GitHub but are outside the prior Windows phase. Linux, macOS, iOS and Android hosted results are not Windows acceptance evidence; no such checks were manually started or retried here. |

**Partial** means a named subset exists. **Planned** means the package has no implementation of its own. **Blocked** means an identified prerequisite prevents delivery. A requirement is complete when its acceptance checks pass. An SDK link, simulator launch and owner-device session are different checks.

## SteamOS phase verification — 2026-12-02

The [fresh SteamOS phase evidence](docs/validation/steamos-android-phase.md) records local locked workspace build/tests, formatting, strict all-features Clippy, nine compiler-dependent native checks and the standalone ABI/shared-library probes. These synthetic checks passed on SteamOS 3.9.5. The [historical paused handoff](docs/validation/phase-handoff-2026-12-02.md) records the unmodified native compile failure, successful patched full build and ELF/linkage review, completed guarded cleanup, partial physical Android loader result and PR #149 copy-selector fix. These branch changes are not merged into audited main. At that pause, SteamOS runtime, Android loader and NativeActivity acceptance were open. The resumed checkpoint below records the two completed synthetic Android device gates; SteamOS runtime, signing, owner-copy acceptance and production first boot remain open.

## Progress through December 2, 2026

### Merged on main

| Package | Completed increment |
| --- | --- |
| U01 / G1–G3 | The Windows synthetic ReLink DLL path and pinned source/host-boundary inventory are on main. [#119](https://github.com/iannitram/OOT-Universal/pull/119) · [#145](https://github.com/iannitram/OOT-Universal/pull/145) |
| U03 | Read-only NUP title selection, raw and compressed NSO identity, complete selected-main integrity, required RomFS table metadata and frame verification, and selected ExeFS module prefix census are on main. [#122](https://github.com/iannitram/OOT-Universal/pull/122) · [#125](https://github.com/iannitram/OOT-Universal/pull/125) · [#126](https://github.com/iannitram/OOT-Universal/pull/126) · [#128](https://github.com/iannitram/OOT-Universal/pull/128) · [#130](https://github.com/iannitram/OOT-Universal/pull/130) · [#138](https://github.com/iannitram/OOT-Universal/pull/138) · [#144](https://github.com/iannitram/OOT-Universal/pull/144) |
| U04 | Bounded lookup of verified synthetic build generations is on main. Automatic reuse and recovery remain separate work. [#140](https://github.com/iannitram/OOT-Universal/pull/140) |
| U09 | The pure Continue session contract models pull, launch, clean-exit push, stale events and push retry. Live save-relay and runtime wiring remain open. [#141](https://github.com/iannitram/OOT-Universal/pull/141) |
| G6 | Pinned save-relay and Slint/controller audits are on main. Live integration, toolkit selection and controller-device tests remain open. [#142](https://github.com/iannitram/OOT-Universal/pull/142) · [#143](https://github.com/iannitram/OOT-Universal/pull/143) |

### Remaining in-progress and acceptance gates

| Work | Current evidence | Still owed |
| --- | --- | --- |
| U01 / G1 SteamOS base benchmark | [#109](https://github.com/iannitram/OOT-Universal/issues/109): isolated native toolchain probe passed on the ROG Flow Z13. The pinned base build reached compilation and was stopped at the owner pause after 292.7 seconds. The owner explicitly resumed it; attempt 3 finished after 2294.2 seconds with native renderer compilation errors. [#151](https://github.com/iannitram/OOT-Universal/pull/151) carries #150's reviewed four-file portability patch; renderer and full native compilation passed, with independently reviewed ELF and SDK/host linkage. Guarded cleanup reclaimed 10.8 GiB; approximately 104.7 GiB remained free. | Separately establish launch, matched samples and 30-minute soaks on each required handheld. No FPS or runtime acceptance yet; spec approval remains separate. |
| U12 Android loader | [#118](https://github.com/iannitram/OOT-Universal/pull/118): the parser fix, 29 mocked checks and physical positive/negative ARM64 run now pass; staging cleanup independently verified. | Merged into main. [#72](https://github.com/iannitram/OOT-Universal/issues/72) physical synthetic NativeActivity also passes. App-local compilation and signing remain separate. |
| U03 copy acceptance | The merged checks inspect bounded metadata, the complete selected `main` record, one selected RomFS frame and NSO0 prefixes for direct ExeFS modules. The table schema/entries and non-main module bodies are not checked. | Verify complete module bodies and the rest of the required asset set. Private owner-copy acceptance and production first boot remain separate. |

Automatically triggered PR checks, including successful or canceled non-Windows checks, are recorded as out of scope for the prior Windows phase and are not used as Windows acceptance evidence.

Active branch progress: [#149](https://github.com/iannitram/OOT-Universal/pull/149) fixes exact application/patch title selection (#148), with 36 focused tests, workspace checks and final independent Sol approval. Owner-input metadata, NSO identity, selected-main integrity and required resource-table checks passed on that branch. Full asset acceptance and production first boot remain open. [#147](https://github.com/iannitram/OOT-Universal/pull/147) carries this handoff; [#118](https://github.com/iannitram/OOT-Universal/pull/118) carries the Android runner. No PR was merged in this phase.

## Resumed SteamOS/Android checkpoint — 2026-12-03

Fresh main remains `066a98bc`; no PR was merged. Five Luna issue lanes and
independent Sol reviews continued the existing queue. This section supersedes
the paused device status above while preserving the roadmap hierarchy and gates.

| Issue | Verified increment | Integration / remaining gate |
| --- | --- | --- |
| #148 / #149 | Revalidated 36 focused NUP tests, locked workspace build/tests, formatting and strict all-feature Clippy on SteamOS; no regression or code change. | Exact selector scope complete, pending merge; full copy acceptance separate. |
| #150 / #151 | Fresh pinned public donor and four-file patch hash/probe revalidated with strict synthetic GDI checks; no change. Retained native compilation/linkage evidence was inspected, without rebuilding. | Patch scope complete, pending merge; game launch and runtime acceptance remain open. |
| #115 / #118 | Narrow repeated-prefix parser regression fixed; 29 mocked Android checks passed. Reconfirmed physical SM-X840 ARM64 API 37 passed positive and negative bounded loader execution, with independent staging cleanup verification. | Synthetic loader scope complete, pending merge; app-local compilation and signing separate. |
| #72 | Fresh synthetic APK packaging, nine verifier tests and physical NativeActivity C/Rust completion passed; uninstall independently verified. | Authored APK execution gate complete; no game/Adreno/app-local compilation acceptance. |
| #109 / #147 | Public startup interface and retained build provenance inspected; no launch or capture performed. | Await approved isolated save/scene, matched conditions and verified Longshot install before startup, samples and soaks. |

See the [resumed handoff](docs/validation/phase-handoff-2026-12-03.md) for
commands, independent review and head-specific hosted status. Unmerged work is
not integrated into main. Spec approval, patched native compilation/linkage,
SteamOS runtime/benchmark, Android loader, NativeActivity, app-local compilation,
signing, full owner-copy acceptance and production first boot remain individually
tracked gates. Only the named synthetic Android device gates passed here.

## Native SteamOS portability increment

[#150](https://github.com/iannitram/OOT-Universal/issues/150) addresses the selected public source's native renderer compile failures with a [four-file patch and authored GDI probe](tools/probes/steamos/README.md). The unmodified pinned build failed after 2294.2 seconds. The patch preserves actual rectangle clipping and records affected-file provenance; its [native validation and full build record](docs/validation/steamos-native-build.md) reports a successful 2886.5-second patched build, verified native ELF/linkage and completed safe temporary-space cleanup. A patched build is separate evidence from an unmodified-pin build and does not establish gameplay, performance, full owner-copy acceptance or production first boot.

## NUP title identity correction

[#148](https://github.com/iannitram/OOT-Universal/issues/148) distinguishes the supported application from its exact patch title ID using [pinned public source evidence](docs/validation/nup-patch-title.md). The canonical program, exact update and NSO build gate remain enforced. Metadata selection does not establish owner-copy acceptance or a runnable SteamOS build.

## Decisions and feasibility gates

| Gate | Verified to date | Exit evidence still needed |
| --- | --- | --- |
| G1 Base and provenance | The [selection ADR](docs/adr/0001-select-projectrelink.md) records the exact source pin and [Windows benchmark](docs/validation/base-benchmark.md#windows-desktop-evidence). The [source inventory](docs/validation/projectrelink-production-boundary.md) records build and license evidence, host service families and upstream fixture results. | Validate SteamOS on the owner handhelds. Resolve the remaining license and dependency closure for the production subset. Spec approval remains a separate owner action. |
| G2 ARM64 recompiler output | Both pinned candidate emitters and lifters pass authored instruction, branch and call cases on hosted Windows x86-64 and macOS ARM64. Both instruction fixture variants link against Android and iOS SDKs. The selected ProjectReLink emitter also passes the Windows DLL ABI bridge. | Audit guest address mapping, threading/TLS and instruction coverage needed by the selected base. Prove mobile execution for the relevant emitted code. |
| G3 Rust ABI/runtime contract | The standalone C/Rust driver checks versioned calls, callbacks and bounded scratch access. A separate Linux and Windows loader calls the Rust probe through a function table. On Windows, the ProjectReLink-emitted fixture exercises ADD, STR and LDR through that table. | Trace the required host calls within the mapped service families. Record production calling conventions, ownership and shutdown contracts. |
| G4 Native graphics path | Compute and offscreen draw pass on hosted Linux Lavapipe and an Apple Paravirtual device. Android ARM64 Vulkan probes link and have a runner tested with mocked ADB for an explicit hardware target. | Run Android hardware readback on an authorized target. Validate physical GPU capabilities, shader and resource requirements, presentation and recoverable device or surface loss. |
| G5 Per-device build and signing | Hosted CI packages a test-signed Android ARM64 NativeActivity APK and launches an ad hoc signed ABI app in an ARM64 iOS Simulator. Separate device SDK link checks pass. The authorized physical Android ARM64 synthetic APK launch also passed under [#72](https://github.com/iannitram/OOT-Universal/issues/72), with independently verified uninstall. | Prove an app-accessible Android compiler and loader. Confirm the Mac/iOS build boundary in M6, then prove physical iPhone/iPad provisioning, cable install and re-sign after expiry. |
| G6 Shared integrations and UI | Pure focus, setup and relay decision models are available for adapter tests. The [save-relay contract audit](docs/validation/save-relay-launcher-contract.md) and [Slint candidate audit](docs/validation/slint-controller-candidate.md) record the pinned interfaces and licenses. | Select a toolkit and test desktop and mobile focus with candidate controller backends. Record the choice in an ADR. |

[ADR convention](docs/adr/README.md) and [ProjectReLink selection](docs/adr/0001-select-projectrelink.md).

The [Slint candidate audit](docs/validation/slint-controller-candidate.md) records the sibling adapter and Windows headless tests for G6. Controller-device and toolkit selection checks remain open.

## Work packages

| Package | Landed on the audited baseline | Remaining work and acceptance | Depends on |
| --- | --- | --- | --- |
| U00 Build evidence and repository guardrails · partial | Rust 1.100.0 pin, workspace matrix, synthetic fixture policy and scoped Windows ZIP allowlist. | Keep CI green per merge. Extend the allowlist to application releases, verify artifact contents and licenses, and keep private inputs out of release and validation paths. | Repository policy |
| U01 Portability and base decisions · partial | G2 translation, native ABI, Vulkan and Metal harnesses, mobile SDK link and packaging probes. See the gates above. | Complete G1–G6 where they gate delivery. Record native and owner-device results separately. | Owner access for G1 and physical checks |
| U02 Workspace and shared contracts · partial | Dependency-free identity, target and settings types. Schema v1 JSON with bounded reads and atomic writes. Settings stores for Windows, Linux and explicit Android app-private files paths. | Add platform adapters, migration and any contracts required by the selected ABI and launcher. Prove controller mappings and device capability validation in their callers. | U00, G3 for ABI contracts |
| U03 Copy/version gate and asset validation · partial | Structural Zstandard CLI, exact identity gate, bounded synthetic decoding and owned snapshots from streams and an authored fixed directory. [#120](https://github.com/iannitram/OOT-Universal/issues/120), [#123](https://github.com/iannitram/OOT-Universal/issues/123), [#124](https://github.com/iannitram/OOT-Universal/issues/124), [#127](https://github.com/iannitram/OOT-Universal/issues/127), [#129](https://github.com/iannitram/OOT-Universal/issues/129), [#133](https://github.com/iannitram/OOT-Universal/issues/133) and [#139](https://github.com/iannitram/OOT-Universal/issues/139) are merged. The bounded census reads the 96-byte main header and four-byte NSO0 prefixes for other direct ExeFS modules. The selected RomFS table check establishes frame and byte integrity, not table schema or entries. | Verify complete module bodies and the remaining required asset set. Validate bounded extraction and bind the build to accepted bytes. Reject unsupported or damaged owner copies before installing. | U02, G1 |
| U04 Local build orchestration · partial | Host C fixture builds, private staging, cancellable compiler and probe execution, runnable self-check, atomic generation publication, executable byte verification, cache-key receipts and [bounded verified-generation lookup](https://github.com/iannitram/OOT-Universal/pull/140). On Windows, the synthetic ReLink DLL uses authored ADD, STR and LDR instructions through the Rust ABI. | Integrate the production ABI, implement automatic reuse and recovery, and prove an owner-copy build and save preservation on each route. | U03, G1–G3, G5 on mobile |
| U05 Rust runtime and C ABI · planned | U01 probe is the starting reference. | Implement the selected base's memory, threads, timing, filesystem, input, audio/video and error services. Prove incremental boot with the owner copy. | G3, U02, U04 for game boot |
| U06 Render interface and Vulkan backend · planned | U01 Linux software and Android link probes exercise stand-alone graphics cases. | Define renderer semantics, implement native Vulkan, translate shaders and guest graphics state, and prove first frame, presentation and recovery on Windows, SteamOS and Adreno. | G4, U05 contracts |
| U07 Metal backend · planned | U01 standalone macOS Metal probe exercises compute and draw. | Implement the Rust Metal backend, shader translation, resource synchronization and presentation. Prove first frame on Mac and signed iOS builds. | G4, U05 contracts |
| U08 Saves and safe session lifecycle · partial | Bounded local backup and verified restore with a receipt. A caller-owned update can run after backup verification, with an isolated restore point for each update. Pure relay decisions distinguish first sync, edits, conflicts, missing sides and offline defer. | Build the save-relay adapter and manifests, per-platform save roots and progress reporting. Wire pull before launch, push after clean exit, and recovery after crash or offline use. Verify restart and round trips across all owner devices. | U02, G6, U05 filesystem boundary |
| U09 Controller-first launcher and settings · partial | Pure Continue/Settings focus and typed Apply effects. The setup runner connects authored directory acceptance to the staged executable build. It reports ordered progress, failure and cancellation and supports explicit retry. [#135](https://github.com/iannitram/OOT-Universal/issues/135) models pull, launch, clean exit and push with fake services. | Choose and test a toolkit. Build Continue, Setup, Settings, Saves and About pages. Connect real work, settings, save metadata and runtime. Verify navigation and settings delivery on each device. | U02, G6, U03–U08 as available |
| U10 Desktop packaging and Steam integration · partial | Windows synthetic ZIP tooling. Linux XDG settings and desktop Exec quoting are available as helpers. | Deliver Windows and SteamOS application packages, updates and rollback. Install a Steam shortcut and permitted artwork. Verify Game Mode and controller play on the owner devices with saves intact. | U04–U06, U08–U09 |
| U11 Apple packaging and lifecycle · blocked by feasibility | U01 has device and simulator links and simulator execution. Apple compiler-target and Mach-O report checks are available as helpers. | Resolve the Mac/iOS build split. Build a native Mac app and prove physical iPhone/iPad install, controller mapping, lifecycle, signing expiry and re-sign. | G2, G5, U04–U05, U07–U09 |
| U12 Android packaging and local build · blocked by feasibility | U01 has ARM64 linkage, APK packaging and ADB verification tools. The synthetic shared-library runner checks explicit-path loading and a missing-library rejection. Helpers interpret power and thermal readings and resolve private build and settings paths. | Prove APK execution, Adreno hardware readback and an app-accessible local compiler. Add owner-copy import, native loading, controller/audio and surface lifecycle. Prove build, play and recovery on the owner device. | G2, G4–G5, U04–U06, U08–U09 |
| U13 Upscaling, caches and frame pacing · planned | U02 represents cap and upscaler preferences. | Integrate Vulkan FSR and MetalFX, renderer cache validation and frame pacing. Record native-resolution baselines and soak results. | U06–U07, G6 for reuse |
| U14 Compatibility and completion · planned | Acceptance criteria are in the spec. | Triage the approved base's known play-breaking bugs. Finish the private 100% playthrough and all device, save, performance and release checks. | Playable packages U05–U13 |

## Platform acceptance

| Route | Next evidence |
| --- | --- |
| Windows | The staged synthetic ReLink DLL passes the native ABI and publication checks. Build and validate the production library on Windows. Verify installed-app rollback, runtime settings, Vulkan and controller/audio selection. Run the one-hour controller test on the RTX 3090 Ti. |
| Linux / SteamOS | Validate ProjectReLink on the owner handhelds. Verify the toolchain, Vulkan loader, controller and audio on SteamOS. Test clean installation, Steam Game Mode registration and permitted artwork. Run one hour of play and a 30-minute frame-time soak on each handheld. |
| Android | Separate emulator and hardware evidence. Run the authored NativeActivity APK, shared-library loader and hardware Vulkan probes on authorized ARM64 targets. Track loader runtime evidence in [#115](https://github.com/iannitram/OOT-Universal/issues/115). Measure memory, storage and build time for app-local compilation. Verify import, suspend/resume, process death and update recovery. |
| macOS | Validate the chosen compiler target and dynamic-library resolution on Apple silicon. Prove native app install, build, Metal presentation, controller play and save round trip. |
| iPhone / iPad | Establish per-device artifact provisioning and physical cable install using the owner's free Apple ID. Verify controller mappings and save-safe resume, then re-sign after the seven-day expiry. |

## Requirement coverage

| Must | Packages | Evidence and remaining acceptance |
| --- | --- | --- |
| M1 100% completion | U14 | Planned. Owner playthrough and completion log pending. |
| M2 One save everywhere | U08, U14 | Partial. Local backup/restore and fake relay decisions exist. Live save-relay and six-device restart round trips remain. |
| M3 Handheld frame rate | U06, U13, U14 | Planned. Native-size handheld frame-time soaks remain. |
| M4 Verified merges | U00, all packages | Partial. The current phase has local Windows workspace build, test, format and strict Clippy evidence. Automatically triggered non-Windows hosted checks are tracked separately and are not Windows acceptance evidence. Production launcher and runtime builds remain unavailable. |
| M5 Continue screen | U08–U09 | Partial. Fake Continue/Settings and native synthetic setup checks pass. Save details, launch and device navigation remain. |
| M6 Per-device build | U01, U03–U04, U11–U12 | Partial. Host fixtures and mobile link/package probes pass. Each required game-library build route and the Mac/iOS split remain open. |
| M7 Exact supported version | U03 | Partial. The pure identity gate enforces the supported tuple for supplied IDs. NUP preflight verifies the TOC digest and a unique matching title/update. Authored raw and compressed fixtures verify the NSO build ID and the complete selected `main` record. Authored RomFS fixtures verify the required versioned table record and its inner frame. Table contents, the full asset set and owner-copy acceptance require further evidence. |
| M8 Settings and extras | U02, U09, U13 | Partial. Validated settings, file stores and a synthetic Apply payload exist. Controller mappings, capabilities and runtime delivery remain. |
| M9 Known play-breaking bugs | U05–U07, U14 | Planned. Freeze the bug inventory after base choice and check each defect on owner devices. |
| M10 No game material | U00, U03, U10, U14 | Ongoing. Authored-fixture policy and the Windows validation archive allowlist are in use. Application release auditing remains. |
| M11 Rust and C ABI | U01–U02, U04–U05 | Partial. U04 publishes a verified Windows synthetic DLL from the pinned ReLink emitter. Production build, runtime and launcher integration remain. |
| M12 Native renderers | U06–U07 | Partial evidence from the U01 graphics probes. Both Rust backends, presentation and game drawing remain planned. |
| M13 Upscaling | U13 | Planned. Vulkan FSR and MetalFX sessions remain. |
| M14 Handheld Steam integration | U10 | Partial helper evidence. Steam shortcut installation, artwork and Game Mode play remain. |
| M15 Windows controller play | U10 | Planned. Synthetic native builds and ZIP checks precede the controller session. |
| M16 Native Mac | U11 | Blocked by production build and app feasibility. Native tooling probes precede owner-copy play. |
| M17 Signed iOS play and re-sign | U11 | Blocked by physical-device signing and lifecycle feasibility. Simulator app evidence is available. |
| M18 Android local build and play | U12 | Blocked by app-local compiler and hardware validation. ARM64 APK packaging and verifier code are available. |
| M19 Safe updates | U04, U08, U10–U12 | Partial. Synthetic builds preserve prior generations on tested failures. Local backup and restore work on fake saves. The synthetic update gate preserves an exact restore point across subsequent backups. Launcher update wiring and owner-device checks remain. |

## What to do next

1. Verify complete selected ExeFS module bodies and extend the RomFS asset gate before private owner-copy acceptance. Use the [pinned source inventory](docs/validation/projectrelink-production-boundary.md#applicable-tests-and-the-next-increment) and Windows staged DLL evidence from [#119](https://github.com/iannitram/OOT-Universal/pull/119). Track SteamOS validation under [#109](https://github.com/iannitram/OOT-Universal/issues/109).
2. Record the completed physical synthetic run for [#72](https://github.com/iannitram/OOT-Universal/issues/72); proceed to separately scoped device gates. Treat APK execution, Adreno readback and app-local compilation as separate checks.
3. Continue U04 automatic reuse/recovery and U09 live save-relay/runtime wiring after the named device and production prerequisites are met.
4. After G1 and the relevant feasibility exits, join the real copy gate and staged build to the selected recompiler and Rust ABI. Bring up native graphics and device packaging from that path before recording owner acceptance.

## Owner-paused critical-path checkpoint — 2026-12-03

Five further lanes: physical Mali Vulkan #153/#157 and synthetic Android G2
#154/#158 pass with final independent review; complete ExeFS streaming #155/#160
passes authored/locked checks and final code review, stacked on unmerged #149;
real Context-to-Rust storage #156/#161 (`6f01cdfd`) passes physical execution,
strict `--all-features` Clippy/tests and final Neon text review (marked ready
for review). All are unmerged.

Actual Z13 startup and controllable Link house now exist under #109. Under #159,
matched warm parallel vs serial (`RX_VK_PARALLEL=0`) diagnostics ruled out
parallel replay as the sole/primary cause of the fairy illumination strobe;
a bounded `RX_VK_WAIT_GPU=0` check had 0 dropouts in 24 rapid frames (not yet
proved fixed; needs longer/owner confirmation). No fix, matched gameplay sample
or 30-minute soak is accepted. [Resumed critical-path handoff](docs/validation/critical-path-paused-2026-12-03.md).
