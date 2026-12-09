# Universal build roadmap

## Audited position — 2026-12-08

Audited main: `bf1706c0d42dece74f5f2dc8044d9c73b4662410`. The selected base
remains ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`;
the live upstream tag was verified on this audit. Longshot remains a reference.
The project is in **Spec** and SPEC.md remains unapproved. No base upgrade,
production-runtime import or owner acceptance is implied by the merged probes.

**Eight Rust workspace packages are present:** frame-check, contracts, copy,
build, platform-support, settings-codec, saves and steam. They provide authored
validation and integration helpers; production launcher, Rust runtime and native
Rust renderers remain unbuilt. See [code map](docs/code-map.md) and the
[base/source audit and handoff](docs/validation/project-audit-2026-12-08.md).

Partial means a named subset exists. Planned means its production implementation
is absent. A requirement is complete only when its separate acceptance passes.
Historical December 2–3 snapshots remain in linked validation records; their
paused/unmerged statements do not describe this main revision.

## Progress through December 8, 2026

### Merged on main

| Package | Completed increment and source evidence |
| --- | --- |
| U01 / G1–G3 | Selected-pin inventory and authored shared-library ABI bridge. Linux now runs the pinned emitted ADD/STR/LDR callbacks through Rust: [#174](https://github.com/iannitram/OOT-Universal/pull/174). The Windows staged DLL remains distinct. |
| U03 | Exact canonical/patch selection, full selected ExeFS NSO streaming verification and resource-table frame/content validation are merged: [#149](https://github.com/iannitram/OOT-Universal/pull/149), [#162](https://github.com/iannitram/OOT-Universal/pull/162), [#166](https://github.com/iannitram/OOT-Universal/pull/166). RESTBL required-entry presence does not prove asset payloads. |
| U04 | Verified keyed-generation automatic reuse and corrupt-cache recovery, including keyed setup: [#167](https://github.com/iannitram/OOT-Universal/pull/167). Linux emitted shared-library staging/publication remains absent. |
| U08 | XDG save-root helper and trait-backed pre-launch/exit/conflict/offline session lifecycle: [#168](https://github.com/iannitram/OOT-Universal/pull/168). State persistence and live save-relay adapter remain separate. |
| U09 | Pure page switching/Saves/About models and validated typed runtime launch configuration: [#173](https://github.com/iannitram/OOT-Universal/pull/173). No toolkit or running launcher. |
| U10 | `oot-steam` bounded VDF upsert and artwork helpers with fake-directory tests: [#175](https://github.com/iannitram/OOT-Universal/pull/175). No owner Steam-profile or Game Mode acceptance. |
| U12 / G2/G4/G5 | Physical authored loader, NativeActivity, emitted instruction and Context storage probes pass; physical Mali compute/offscreen draw passes. [#118](https://github.com/iannitram/OOT-Universal/pull/118), [#152](https://github.com/iannitram/OOT-Universal/pull/152), [#157](https://github.com/iannitram/OOT-Universal/pull/157), [#158](https://github.com/iannitram/OOT-Universal/pull/158), [#161](https://github.com/iannitram/OOT-Universal/pull/161). Adreno and app-local compilation remain unverified. |

### Separate acceptance and evidence gates

| Gate | Verified boundary | Still owed |
| --- | --- | --- |
| Native compilation/linkage | Reviewed four-file portability patch and native x86-64 build/ELF linkage are recorded in [native evidence](docs/validation/steamos-native-build.md). | Production Rust runtime/build integration and license/dependency closure. |
| Correct SteamOS rendering | Actual Z13 title/New Game/Link house was reached. [#159](https://github.com/iannitram/OOT-Universal/issues/159) records strobe reproduction, serial replay failing to remove it, and a short wait-GPU diagnostic. | Quiet-host extended confirmation, justified fix and visual recheck. A 24-frame non-reproduction is not a fix. |
| GPU optimization | [#169](https://github.com/iannitram/OOT-Universal/issues/169) separates software cooperative matrices and APU CPU/GPU contention from correctness. | Quiet-host per-pass profiling before any shader/MMA optimization. |
| SteamOS benchmark | [#109](https://github.com/iannitram/OOT-Universal/issues/109) records partial diagnostic timings only. | Correct rendering, quiet host/warm caches, verified Longshot reference, matched 60s samples and separate 30-minute soaks. |
| Android | Preserve named physical probe evidence. Prove Adreno hardware/presentation and an app-local compiler; then owner-copy build, lifecycle, controller, signing and game checks. |
| Hosted main checks | Linux/macOS and mobile Rust cross-checks succeeded at the audit SHA. Windows tests passed, then strict Clippy failed on cfg-specific unused imports in `crates/build/tests/setup.rs`. | Narrow source correction and head-specific CI evidence. No Windows/macOS/iOS job was started or retried in this audit. |
| Owner/product gates | Selected base is owner-approved; spec remains unapproved. | Full owner-copy acceptance, production first boot, game/playthrough, controller, save round trips and release/signing acceptance. |

## Peer review before the next five builds

The owner requested the peer wave first: [#177](https://github.com/iannitram/OOT-Universal/issues/177)
ProjectReLink missing fixes; [#178](https://github.com/iannitram/OOT-Universal/issues/178)
Linux peers; [#179](https://github.com/iannitram/OOT-Universal/issues/179) Android lifecycle.
Luna prepares focused code/provenance PRs, Sol reviews their diffs and evidence,
findings are fixed and final re-review is required. No merge authorization is
implied. Import only useful isolated licensed public code; retain exact donors
and keep selected-base changes separate from validation-tool adaptations.

### Proposed build increments, not merged on main

All build PRs use #189 (`dec8/ci-imports`) as their shared dependency. The cfg
fix has passed independent Sol source review and automatic Windows tests and
Clippy. All five build PRs passed final Sol source review after corrections.
Hosted readiness remains separate; the December 9 handoff records exact heads,
cancelled Apple checks and the documentation PR's registry-network failure.

| Issue | PR / source boundary |
| --- | --- |
| #184 | [#189](https://github.com/iannitram/OOT-Universal/pull/189): cfg-specific imports only. |
| #185 | [#193](https://github.com/iannitram/OOT-Universal/pull/193): bounded requested RomFS payload verifier; ten focused regressions, locked workspace gates and final Sol source review passed. |
| #186 | [#191](https://github.com/iannitram/OOT-Universal/pull/191): Linux emitted synthetic SO staging, verification and publication; native failure/cancellation/ELF regressions and final Sol source review passed. |
| #187 | [#190](https://github.com/iannitram/OOT-Universal/pull/190): bounded durable relay-state store/wrapper; strict codec, alias and persistence-failure recovery corrections passed final Sol source review. |
| #188 | [#192](https://github.com/iannitram/OOT-Universal/pull/192): Linux authored archive packaging/verifier; fifteen Python regressions, actual fixture packaging and final Sol source review passed. |

The [handoff](docs/validation/project-audit-2026-12-08.md) records exact heads,
review findings and remaining acceptance. These proposals do not change the
main inventory or complete production U03/U04/U08/U10 gates.

## Decisions and feasibility gates

| Gate | Verified to date | Exit evidence still needed |
| --- | --- | --- |
| G1 Base and provenance | The [selection ADR](docs/adr/0001-select-projectrelink.md) records the exact source pin and [Windows benchmark](docs/validation/base-benchmark.md#windows-desktop-evidence). The [source inventory](docs/validation/projectrelink-production-boundary.md) records build and license evidence, host service families and upstream fixture results. | Validate SteamOS on the owner handhelds. Resolve the remaining license and dependency closure for the production subset. Spec approval remains a separate owner action. |
| G2 ARM64 recompiler output | Both pins pass authored host emitter/lifter cases. Two per-instruction fixture variants also executed on physical Android ARM64; their machine-code outputs are byte-identical. Linux and Windows emitted ADD/STR/LDR ABI bridges pass. | Android lifted branch/caller/callee execution, guest mapping/TLS/threading and production coverage. |
| G3 Rust ABI/runtime contract | Authored versioned C/Rust callbacks, bounded scratch and emitted ADD/STR/LDR bridge run on Linux and Windows. | Production host-call interfaces, ownership/concurrency/shutdown contracts and real generated-library integration. |
| G4 Native graphics path | Hosted Lavapipe/Apple Paravirtual and physical Android Mali authored compute/offscreen draw readbacks pass. | Adreno, presentation/recovery, production shaders/resources and correct Z13 rendering under #159. |
| G5 Per-device build and signing | Physical authored ARM64 loader, NativeActivity and Context-to-Rust paths/settings probes pass; SDK/package checks are separate. | App-local compiler and build execution; owner/production signing, mobile lifecycle and physical Apple provisioning/re-sign. |
| G6 Shared integrations and UI | Pure focus, setup and relay decision models are available for adapter tests. The [save-relay contract audit](docs/validation/save-relay-launcher-contract.md) and [Slint candidate audit](docs/validation/slint-controller-candidate.md) record the pinned interfaces and licenses. | Select a toolkit and test desktop and mobile focus with candidate controller backends. Record the choice in an ADR. |

[ADR convention](docs/adr/README.md) and [ProjectReLink selection](docs/adr/0001-select-projectrelink.md).

The [Slint candidate audit](docs/validation/slint-controller-candidate.md) records the sibling adapter and Windows headless tests for G6. Controller-device and toolkit selection checks remain open.

## Work packages

| Package | Landed on the audited baseline | Remaining work and acceptance | Depends on |
| --- | --- | --- | --- |
| U00 Build evidence and repository guardrails · partial | Rust 1.100.0 pin, workspace matrix, synthetic fixture policy and scoped Windows ZIP allowlist. | Keep CI green per merge. Extend the allowlist to application releases, verify artifact contents and licenses, and keep private inputs out of release and validation paths. | Repository policy |
| U01 Portability and base decisions · partial | G2 translation, native ABI, Vulkan and Metal harnesses, mobile SDK link and packaging probes. See the gates above. | Complete G1–G6 where they gate delivery. Record native and owner-device results separately. | Owner access for G1 and physical checks |
| U02 Workspace and shared contracts · partial | Dependency-free identity, target and settings types. Schema v1 JSON with bounded reads and atomic writes. Settings stores for Windows, Linux and explicit Android app-private files paths. | Add platform adapters, migration and any contracts required by the selected ABI and launcher. Prove controller mappings and device capability validation in their callers. | U00, G3 for ABI contracts |
| U03 Copy/version gate and asset validation · partial | Exact supported title/update/build, complete selected ExeFS NSO record verification, nested resource-table integrity and bounded RESTBL schema/required-entry checks. | Verify requested RomFS payload records, remaining required assets/NPDM, stable extraction and binding build input to accepted bytes; full owner-copy acceptance remains open. | U02, G1 |
| U04 Local build orchestration · partial | Synthetic private staging, cancellation, generation publication/verification, keyed automatic reuse/corrupt recovery and setup; Windows emitted DLL staging; Linux emitted SO bridge probe. | Linux emitted-SO staged publication, production ABI/compiler integration and actual owner-copy builds/save preservation per platform. | U03, G1–G3, G5 on mobile |
| U05 Rust runtime and C ABI · planned | U01 probe is the starting reference. | Implement the selected base's memory, threads, timing, filesystem, input, audio/video and error services. Prove incremental boot with the owner copy. | G3, U02, U04 for game boot |
| U06 Render interface and Vulkan backend · planned | U01 Linux software and Android link probes exercise stand-alone graphics cases. | Define renderer semantics, implement native Vulkan, translate shaders and guest graphics state, and prove first frame, presentation and recovery on Windows, SteamOS and Adreno. | G4, U05 contracts |
| U07 Metal backend · planned | U01 standalone macOS Metal probe exercises compute and draw. | Implement the Rust Metal backend, shader translation, resource synchronization and presentation. Prove first frame on Mac and signed iOS builds. | G4, U05 contracts |
| U08 Saves and safe session lifecycle · partial | Verified backup/restore/update gate, XDG root resolution and trait-backed pre-launch/clean-exit/conflict/crash/offline decisions. | Persist dirty/baseline/pending state, implement live relay adapter, integrate runtime lifetime and prove six-device save round trips. | U02, G6, U05 filesystem boundary |
| U09 Controller-first launcher and settings · partial | Pure Continue/Settings/Saves/About/page switching, typed runtime launch config and keyed synthetic setup models. | Toolkit/ADR, actual UI/controller adapters, real services/runtime and settings delivery. | U02, G6, U03–U08 as available |
| U10 Desktop packaging and Steam integration · partial | Windows synthetic ZIP; Linux XDG/Exec helpers; oot-steam bounded shortcut VDF/artwork operations tested against authored fake trees. | Linux synthetic archive boundary, production packaging/update/rollback, real Steam registration and Game Mode/controller acceptance. | U04–U06, U08–U09 |
| U11 Apple packaging and lifecycle · blocked by feasibility | U01 has device and simulator links and simulator execution. Apple compiler-target and Mach-O report checks are available as helpers. | Resolve the Mac/iOS build split. Build a native Mac app and prove physical iPhone/iPad install, controller mapping, lifecycle, signing expiry and re-sign. | G2, G5, U04–U05, U07–U09 |
| U12 Android packaging and local build · blocked by feasibility | Physical authored shell loader/NativeActivity/emitter/Context settings probes and Mali offscreen Vulkan; helper paths/power policies. | App-local compiler, Adreno/presentation, owner-copy import/build, lifecycle/controller/audio, signing and real game acceptance. | G2, G4–G5, U04–U06, U08–U09 |
| U13 Upscaling, caches and frame pacing · planned | U02 represents cap and upscaler preferences. | Integrate Vulkan FSR and MetalFX, renderer cache validation and frame pacing. Record native-resolution baselines and soak results. | U06–U07, G6 for reuse |
| U14 Compatibility and completion · planned | Acceptance criteria are in the spec. | Triage the approved base's known play-breaking bugs. Finish the private 100% playthrough and all device, save, performance and release checks. | Playable packages U05–U13 |

## Platform acceptance

| Route | Next evidence |
| --- | --- |
| Windows | The staged synthetic ReLink DLL passes the native ABI and publication checks. Build and validate the production library on Windows. Verify installed-app rollback, runtime settings, Vulkan and controller/audio selection. Run the one-hour controller test on the RTX 3090 Ti. |
| Linux / SteamOS | Validate ProjectReLink on the owner handhelds. Verify the toolchain, Vulkan loader, controller and audio on SteamOS. Test clean installation, Steam Game Mode registration and permitted artwork. Run one hour of play and a 30-minute frame-time soak on each handheld. |
| Android | Preserve named physical probe evidence. Prove Adreno hardware/presentation and an app-local compiler; then owner-copy build, lifecycle, controller, signing and game checks. |
| macOS | Validate the chosen compiler target and dynamic-library resolution on Apple silicon. Prove native app install, build, Metal presentation, controller play and save round trip. |
| iPhone / iPad | Establish per-device artifact provisioning and physical cable install using the owner's free Apple ID. Verify controller mappings and save-safe resume, then re-sign after the seven-day expiry. |

## Requirement coverage

| Must | Packages | Evidence and remaining acceptance |
| --- | --- | --- |
| M1 100% completion | U14 | Planned. Owner playthrough and completion log pending. |
| M2 One save everywhere | U08, U14 | Partial: backup and trait-backed lifecycle exist. Durable state, real relay and six-device restart round trips remain. |
| M3 Handheld frame rate | U06, U13, U14 | Planned. Native-size handheld frame-time soaks remain. |
| M4 Verified merges | U00, all packages | Audit SHA has five successful hosted checks and one Windows Clippy source failure. Correct it narrowly; production launcher/runtime checks remain absent. |
| M5 Continue screen | U08–U09 | Partial: all named pure page models, launch config and synthetic setup exist. Actual toolkit/UI/controller and live services remain. |
| M6 Per-device build | U01, U03–U04, U11–U12 | Partial. Host fixtures and mobile link/package probes pass. Each required game-library build route and the Mac/iOS split remain open. |
| M7 Exact supported version | U03 | Partial: exact tuple, full selected ExeFS NSOs and resource-table contents verified with authored data. Full required asset payloads, NPDM and owner-copy acceptance remain. |
| M8 Settings and extras | U02, U09, U13 | Partial. Validated settings, file stores and a synthetic Apply payload exist. Controller mappings, capabilities and runtime delivery remain. |
| M9 Known play-breaking bugs | U05–U07, U14 | Planned. Freeze the bug inventory after base choice and check each defect on owner devices. |
| M10 No game material | U00, U03, U10, U14 | Ongoing. Authored-fixture policy and the Windows validation archive allowlist are in use. Application release auditing remains. |
| M11 Rust and C ABI | U01–U02, U04–U05 | Partial. U04 publishes a verified Windows synthetic DLL from the pinned ReLink emitter. Production build, runtime and launcher integration remain. |
| M12 Native renderers | U06–U07 | Partial evidence from the U01 graphics probes. Both Rust backends, presentation and game drawing remain planned. |
| M13 Upscaling | U13 | Planned. Vulkan FSR and MetalFX sessions remain. |
| M14 Handheld Steam integration | U10 | Partial: bounded VDF/artwork helpers exist; owner Steam profile, controller and Game Mode session acceptance remain. |
| M15 Windows controller play | U10 | Planned. Synthetic native builds and ZIP checks precede the controller session. |
| M16 Native Mac | U11 | Blocked by production build and app feasibility. Native tooling probes precede owner-copy play. |
| M17 Signed iOS play and re-sign | U11 | Blocked by physical-device signing and lifecycle feasibility. Simulator app evidence is available. |
| M18 Android local build and play | U12 | Blocked by app-local compiler and hardware validation. ARM64 APK packaging and verifier code are available. |
| M19 Safe updates | U04, U08, U10–U12 | Partial. Synthetic builds preserve prior generations on tested failures. Local backup and restore work on fake saves. The synthetic update gate preserves an exact restore point across subsequent backups. Launcher update wiring and owner-device checks remain. |


## What to do next

1. Owner requested that current jobs finish without starting more. The peer wave and five Luna build PRs have completed final Sol source review. No new build, test, agent, CI retry or follow-on issue is queued by this handoff.
2. When integration is authorized, refresh exact PR heads/checks, take #189 first, then retarget the independent peer/build PRs to main and assess readiness again. Final documentation checkpoint #181 remains draft pending a fresh text review; no additional reviewer job was started after the stop instruction. Cancelled checks and the recorded registry-network failure need separate resolution before claiming all checks green.
3. Keep #159 correctness, #169 profiling and #109 matched benchmarking separate; do not run host builds during device measurements.
4. Join accepted copy bytes, selected recompiler, Rust ABI/runtime and native graphics only after their actual dependencies; never promote synthetic/device-subset evidence to full owner acceptance.
