# Universal build roadmap

## Historical audit baseline — 2026-12-08

The original audit main was `bf1706c0d42dece74f5f2dc8044d9c73b4662410`. The selected base
remains ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`;
the live upstream tag was verified on this audit. Longshot remains a reference.
The project is in **Spec** and SPEC.md remains unapproved. No base upgrade,
production-runtime import or owner acceptance is implied by the merged probes.

At that baseline, eight Rust workspace packages were present: frame-check, contracts, copy,
build, platform-support, settings-codec, saves and steam. They provide authored
validation and integration helpers; production launcher, Rust runtime and native
Rust renderers remain unbuilt. See [code map](docs/code-map.md) and the
[base/source audit and handoff](docs/validation/project-audit-2026-12-08.md).

Partial means a named subset exists. Planned means its production implementation
is absent. A requirement is complete only when its separate acceptance passes.
Historical December 2–3 snapshots remain in linked validation records; their
paused/unmerged statements do not describe this main revision.

## Current integration checkpoint — 2026-12-10

Checkpoint main: `8fb99cb7`, after [#200](https://github.com/iannitram/OOT-Universal/pull/200) added the SteamOS
rendering note. The December 10 audit started at `d43a6213`, where documentation
PR #181 was already merged. Main has since reached `b033768b` through
[#209](https://github.com/iannitram/OOT-Universal/pull/209), which only split the Apple legs into their own workflow.
The previous combined validation on `9336859a` is historical, not a fresh
result for this phase. See the [current handoff](docs/validation/critical-path-2026-12-10.md).
The selected ProjectReLink v0.7.9.2 pin is unchanged. Peer/build PRs #180,
#182–#183 and #189–#193, plus SteamOS diagnostic-tool PRs #194–#196, are
integrated. They add peer findings and one MIT-licensed Android lifecycle-aware
pack-policy API, requested RomFS payload verification, Linux emitted-SO fixture
generation/publication, durable save-session state, a Linux synthetic archive
verifier, a narrow cfg-specific Windows Clippy repair, and three diagnostic
tools. They do not add the selected base's production runtime, Rust renderers,
launcher, game-library integration or owner-device acceptance.

The #189 fix addresses the recorded Windows Clippy source failure. December 8
and December 9 check snapshots below remain dated evidence; inspect current
main checks for later decisions. Cancelled Apple jobs are not passes. The
selected pin remains `16cba0845075868d211c63674156fa37401d852e`; #180/#182
imported no code. #183's opt-in adaptation retains its MIT provenance and does
not implement a live Android scheduler or app-local compiler.

## Progress through December 9, 2026

### Merged on main

| Package | Completed increment and source evidence |
| --- | --- |
| U01 / G1–G3 | Selected-pin inventory and authored shared-library ABI bridge. Linux now runs the pinned emitted ADD/STR/LDR callbacks through Rust: [#174](https://github.com/iannitram/OOT-Universal/pull/174). The Windows staged DLL remains distinct. |
| U03 | Exact canonical/patch selection, full selected ExeFS NSO streaming verification and resource-table frame/content validation are merged: [#149](https://github.com/iannitram/OOT-Universal/pull/149), [#162](https://github.com/iannitram/OOT-Universal/pull/162), [#166](https://github.com/iannitram/OOT-Universal/pull/166). RESTBL required-entry presence does not prove asset payloads. |
| U04 | Verified keyed-generation automatic reuse and corrupt-cache recovery, including keyed setup: [#167](https://github.com/iannitram/OOT-Universal/pull/167); Linux emitted-SO fixture staging/verification/publication: [#191](https://github.com/iannitram/OOT-Universal/pull/191). Production compiler/runtime integration remains open. |
| U08 | XDG save-root helper and trait-backed lifecycle: [#168](https://github.com/iannitram/OOT-Universal/pull/168); durable session state wrapper: [#190](https://github.com/iannitram/OOT-Universal/pull/190). Live save-relay adapter and six-device round trips remain separate. |
| U09 | Pure page switching/Saves/About models and validated typed runtime launch configuration: [#173](https://github.com/iannitram/OOT-Universal/pull/173). No toolkit or running launcher. |
| U10 | `oot-steam` bounded VDF upsert and artwork helpers with fake-directory tests: [#175](https://github.com/iannitram/OOT-Universal/pull/175). No owner Steam-profile or Game Mode acceptance. |
| U12 / G2/G4/G5 | Physical authored loader, NativeActivity, emitted instruction and Context storage probes pass; physical Mali compute/offscreen draw passes. [#118](https://github.com/iannitram/OOT-Universal/pull/118), [#152](https://github.com/iannitram/OOT-Universal/pull/152), [#157](https://github.com/iannitram/OOT-Universal/pull/157), [#158](https://github.com/iannitram/OOT-Universal/pull/158), [#161](https://github.com/iannitram/OOT-Universal/pull/161). Adreno and app-local compilation remain unverified. |
| U00 / #189 | Fixed Unix-only imports in build setup tests, resolving the recorded Windows strict-Clippy source failure. |
| U03 / #193 | `verify_nup_romfs_assets` streams requested raw/Zstd RomFS records under count, byte, block and window limits. This is authored fixture validation, not full owner-copy acceptance. |
| U04 / #191 | Linux emitted-SO fixture worker verifies and publishes a generation. It uses authored emitted instructions and does not produce a production game library. |
| U08 / #190 | `PersistedSaveRelaySession` persists session state atomically before returning launch outcomes. Calls on each save/state pair must be serialized; state/store failures require reopening; directory-sync failure can report published-but-uncertain durability. No real relay transport is included. |
| U10 / #192 | Linux synthetic package smoke creates an allowlisted archive from a locally built fixture; the standalone verifier does not execute supplied archives. Real packaging/Steam integration remains open. |
| U12 / #183 | Adds opt-in `PackLifecycleDecision` / `decide_with_lifecycle`; the old policy API remains. This is policy logic only, not live Android scheduling or app-local compilation. |
| SteamOS diagnostics / #194–#196 | Adds fail-closed strobe sample comparison, bounded GPU timing parsing and matched benchmark validation. These tools support #159/#169/#109 evidence; they do not resolve rendering, profiling or benchmark acceptance. |

### Separate acceptance and evidence gates

| Gate | Verified boundary | Still owed |
| --- | --- | --- |
| Native compilation/linkage | Reviewed four-file portability patch and native x86-64 build/ELF linkage are recorded in [native evidence](docs/validation/steamos-native-build.md). | Production Rust runtime/build integration and license/dependency closure. |
| Correct SteamOS rendering | Actual Z13 title/New Game/Link house was reached. [#159](https://github.com/iannitram/OOT-Universal/issues/159) records strobe reproduction, serial replay failing to remove it, and a short wait-GPU diagnostic. [#200](https://github.com/iannitram/OOT-Universal/pull/200) ([note](docs/validation/steamos-rendering-2026-12-10.md)) recorded no valid capture: the Spectacle viewport was black, the recording produced no file, host load was 1.13–2.27 against the `<1.5` gate, and no Wayland-native ScreenCast path was established. The fail-closed [strobe comparison procedure](docs/validation/steamos-strobe-2026-12-09.md) is the tooling for the matched check. | Wayland-native compositor capture with host load under 1.5, quiet-host extended confirmation, justified fix and visual recheck. A 24-frame non-reproduction is not a fix. |
| GPU optimization | [#169](https://github.com/iannitram/OOT-Universal/issues/169) separates software cooperative matrices and APU CPU/GPU contention from correctness. The [pass-timing procedure](docs/validation/steamos-gpu-profiling-2026-12-09.md) is the diagnostic to run. | Quiet-host per-pass profiling before any shader/MMA optimization. |
| SteamOS benchmark | [#109](https://github.com/iannitram/OOT-Universal/issues/109) records partial diagnostic timings only. | Correct rendering, quiet host/warm caches, verified Longshot reference, matched 60s samples and separate 30-minute soaks. |
| Android | Preserve named physical probe evidence. Prove Adreno hardware/presentation and an app-local compiler; then owner-copy build, lifecycle, controller, signing and game checks. |
| Hosted main checks | The audit-baseline Windows strict-Clippy failure was fixed by #189. The Apple legs now run in their own `Rust checks (Apple)` workflow ([#208](https://github.com/iannitram/OOT-Universal/issues/208), [#209](https://github.com/iannitram/OOT-Universal/pull/209)); `Rust checks` gates Linux, Windows and Android. Post-A1 main `b033768b`: runs 49063028110 (`Rust checks`) and 49063028017 (`Rust checks (Apple)`) both succeeded. Earlier main `8fb99cb7` run 48573855276 failed only on cancelled macOS legs. | Check the live head rollup of both workflows on each new head. A cancelled Apple job is still not a pass; no Windows/macOS/iOS job was manually started or retried. |
| Owner/product gates | Selected base is owner-approved; spec remains unapproved. | Full owner-copy acceptance, production first boot, game/playthrough, controller, save round trips and release/signing acceptance. |

## Peer review completed — December 9

The owner requested the peer wave first: [#177](https://github.com/iannitram/OOT-Universal/issues/177)
ProjectReLink missing fixes; [#178](https://github.com/iannitram/OOT-Universal/issues/178)
Linux peers; [#179](https://github.com/iannitram/OOT-Universal/issues/179) Android lifecycle.
Luna prepares focused code/provenance PRs, Sol reviews their diffs and evidence,
findings were fixed and final re-review completed before integration. PRs #180
and #182 are evidence-only and add no copied code. PR #183 adds the narrow
opt-in MIT-licensed Android pack lifecycle policy described above. Retain exact
donor provenance and keep the selected base separate from these adaptations.

### Integrated build increments

All five build PRs passed final Sol source review after corrections and have
been retargeted to and merged into main. Their hosted check snapshot and the
cancelled Apple jobs are recorded in the dated audit handoff. A combined Linux
integration validation on main `9336859a` passed: Rust 1.100.0 / Clang 22.1.8,
locked workspace all-target/all-feature build and test (307 passed, 11
configured ignored, zero failures), fmt, strict all-feature Clippy, the
compiler-gated Linux SO suite (1 passed), the combined Python diagnostic/package
suite (78 passed), and Ruff. The first Python invocation needed the documented
`PYTHONPATH=tools/benchmark:tools/probes/steamos` and passed on rerun. This is
host Linux evidence, not device or runtime acceptance.

| Issue | PR / source boundary |
| --- | --- |
| #184 | [#189](https://github.com/iannitram/OOT-Universal/pull/189): cfg-specific imports only; merged. |
| #185 | [#193](https://github.com/iannitram/OOT-Universal/pull/193): bounded requested RomFS payload verifier; merged. |
| #186 | [#191](https://github.com/iannitram/OOT-Universal/pull/191): Linux emitted synthetic SO staging, verification and publication; merged. |
| #187 | [#190](https://github.com/iannitram/OOT-Universal/pull/190): bounded durable relay-state store/wrapper; merged. |
| #188 | [#192](https://github.com/iannitram/OOT-Universal/pull/192): Linux authored archive packaging/verifier; merged. |

The [handoff](docs/validation/project-audit-2026-12-08.md) records exact heads,
review findings and remaining acceptance. These increments update the main
inventory but do not complete production U03/U04/U08/U10 gates.

## Decisions and feasibility gates

| Gate | Verified to date | Exit evidence still needed |
| --- | --- | --- |
| G1 Base and provenance | The [selection ADR](docs/adr/0001-select-projectrelink.md) records the exact source pin, [Windows benchmark](docs/validation/base-benchmark.md#windows-desktop-evidence), and [source inventory](docs/validation/projectrelink-production-boundary.md). `C12` ([Linux licence census](licenses/NOTICE-linux.md), [NOTICE bundle](licenses/NOTICE.txt), [notice tests](crates/build/tests/linux_notices.rs)) closes the Linux `relink`/`relink_vk.so` census pending owner `R30` sign-off. | The [Z13 native build](docs/validation/steamos-native-build.md) and the [Link's-house run](docs/validation/critical-path-paused-2026-12-03.md) are recorded. Validate SteamOS on the owner handhelds. Remaining license/notice closure: owner `R30` sign-off on `C12` plus Rust crate and RedTunic notices in `licenses/NOTICE.txt` and non-Linux legs. Spec approval remains a separate owner action. |
| G2 ARM64 recompiler output | Both pins pass authored host emitter/lifter cases. Two per-instruction fixture variants also executed on physical Android ARM64; their machine-code outputs are byte-identical. Linux and Windows emitted ADD/STR/LDR ABI bridges pass. | Android lifted branch/caller/callee execution, guest mapping/TLS/threading and production coverage. |
| G3 Rust ABI/runtime contract | Authored versioned C/Rust callbacks, bounded scratch and emitted ADD/STR/LDR bridge run on Linux and Windows. | Production host-call interfaces, ownership/concurrency/shutdown contracts and real generated-library integration. |
| G4 Native graphics path | Hosted Lavapipe/Apple Paravirtual and physical Android Mali authored compute/offscreen draw readbacks pass. | Adreno, presentation/recovery, production shaders/resources and correct Z13 rendering under #159. |
| G5 Per-device build and signing | Physical authored ARM64 loader, NativeActivity and Context-to-Rust paths/settings probes pass; SDK/package checks are separate. | App-local compiler and build execution; owner/production signing, mobile lifecycle and physical Apple provisioning/re-sign. |
| G6 Shared integrations and UI | Pure focus, setup and relay decision models, [ADR 0003](docs/adr/0003-launcher-toolkit.md) (`Slint 1.18.1` `GPL-3.0-only` + `gilrs` `0.11.2`), and headless desktop UI (`ui_headless`) and synthetic controller (`input_map`) tests in `oot-launcher-ui` without a display server or physical controller. The [save-relay contract audit](docs/validation/save-relay-launcher-contract.md) and [Slint candidate audit](docs/validation/slint-controller-candidate.md) record the pinned interfaces and licenses. | Mobile focus/controller integration and physical controller/display verification. |

[ADR convention](docs/adr/README.md), [ProjectReLink selection](docs/adr/0001-select-projectrelink.md), and [launcher toolkit selection](docs/adr/0003-launcher-toolkit.md).

The [Slint candidate audit](docs/validation/slint-controller-candidate.md) records the sibling adapter and Windows headless tests for G6; [ADR 0003](docs/adr/0003-launcher-toolkit.md) selects Slint 1.18.1 + gilrs 0.11.2 for desktop, leaving mobile and physical-controller verification open.

## Work packages

| Package | Landed on the audited baseline | Remaining work and acceptance | Depends on |
| --- | --- | --- | --- |
| U00 Build evidence and repository guardrails · partial | Rust 1.100.0 pin, workspace matrix, Windows synthetic ZIP smoke (`build-windows-smoke.yml`), Linux application package CI (`build-linux-package.yml`), Linux `relink`/`relink_vk.so` census (`C12`: `licenses/NOTICE-linux.md`, `licenses/NOTICE.txt`, `crates/build/tests/linux_notices.rs`, `R30` provisional), and deterministic USTAR verification. | Keep CI green per merge; wire the 3 missing Python suites (`test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) into `linux-probes.yml`; add a clean-env smoke execution to `build-linux-package.yml`; add Rust crate and RedTunic notices to `licenses/NOTICE.txt`; Windows/other-platform application release allowlists, owner sign-off on `licenses/NOTICE.txt` (`R30`), and Spec approval remain open. | Repository policy |
| U01 Portability and base decisions · partial | G2 translation, native ABI, Vulkan and Metal harnesses, mobile SDK link and packaging probes. See the gates above. | Complete G1–G6 where they gate delivery. Record native and owner-device results separately. | Owner access for G1 and physical checks |
| U02 Workspace and shared contracts · partial | Dependency-free identity, target and settings types. Schema v1 JSON with bounded reads and atomic writes. Settings stores for Windows, Linux and explicit Android app-private files paths. | Add platform adapters, migration and any contracts required by the selected ABI and launcher. Prove controller mappings and device capability validation in their callers. | U00, G3 for ABI contracts |
| U03 Copy/version gate and asset validation · partial | Exact supported title/update/build, complete selected ExeFS NSO and `main.npdm` verification, nested resource-table integrity, bounded RESTBL checks, whole-RomFS streaming verification, verified ExeFS/RomFS extraction (`extract_nup` + `verify_extracted_copy_cancellable`), `AcceptedCopy` token, stable source guard, and `CopyRefusalReason` mapping. | Full owner-copy acceptance and extraction on the owner's copy. | U02, G1 |
| U04 Local build orchestration · partial | Pinned source staging (`16cba0845075868d211c63674156fa37401d852e` + hash-verified patch series), Linux toolchain preflight & consent-gated Flatpak SDK/venv provisioner (`R5`), game-free `relink_vk.so` builder, `ProductionCacheKey`, `build_relink_game` (`make_game.py` worker + ELF/artifact verification + accepted-input binding), and rollback generation eviction/pruning — tested with fake scripts/workers (`relink_vk.so` Flatpak SDK compile and `build_relink_game` real compile unrun). | Real `relink_vk.so` and `build_relink_game` compile on the owner's copy per handheld (`O6`), plus Windows/macOS/Android production build orchestration. | U03, G1–G3, G5 on mobile |
| U05 Rust runtime and C ABI · deferred for Linux/SteamOS | Under ADR 0002, Linux/SteamOS ships the pinned ProjectReLink C/C++ host runtime behind the Rust launcher; U01 probe remains reference. | Deferred for Linux/SteamOS leg (ADR 0002); required for non-Linux legs and if Rust runtime is later pursued. | G3, U02, U04 |
| U06 Render interface and Vulkan backend · deferred for Linux/SteamOS | Under ADR 0002, Linux/SteamOS ships the pinned ProjectReLink Vulkan renderer (`relink_vk.so`) compiled on device; U01 graphics probes exist. | Deferred for Linux/SteamOS leg (ADR 0002); `#159` RADV investigation continues on the pinned renderer, and non-Linux Vulkan backends remain open. | G4, U05 contracts |
| U07 Metal backend · planned | U01 standalone macOS Metal probe exercises compute and draw. | Implement the Rust Metal backend, shader translation, resource synchronization and presentation. Prove first frame on Mac and signed iOS builds. | G4, U05 contracts |
| U08 Saves and safe session lifecycle · partial | Verified backup/restore/update gate, XDG root resolution + `import_legacy_saves` (fake-tested), `SaveRootLock`, `PersistedSaveRelaySession`, `LocalOnlyBackend`, `SaveRelayCli` (`envelope`, `manifest`, `cli`), `prune_backups` retention, and Linux `oot-session` runner (`run_continue`) tested against fake CLIs and fake runtimes (`systemd-run` descriptor inheritance and fork self-relaunch unverified on device). | Wire `prune_backups` into `oot-session` and `import_legacy_saves` into session/launcher; provision pinned `save-relay` binary (`D12`/`D13`, owner permission), sign in, prove `systemd-run` / fork self-relaunch on device, and prove six-device save round trips (`O7`/`O8`). | U02, G6, U05 filesystem boundary |
| U09 Controller-first launcher and settings · partial | Pure view models, `SettingsService` (`RELINK_NO_UPDATE_CHECK=1`, `HOS_FPS_CAP`, resolution scale `0..=4`, upscaling `0..=2`), `SetupService` + bounded `FilePicker`, `ProductionSetupService` (`crates/launcher/src/services/setup_production.rs`, `#291`, merged on `main` and tested with fakes), `oot-launcher` headless driver, and `oot-launcher-ui` (Slint 1.18.1 GPL-3.0-only + `gilrs` 0.11.2 per ADR 0003) tested headlessly without display server or physical controller. | Agent-owed: wire `ProductionSetupService`, `FilePicker`, `ShaderPrepHook` (`--prepare-shaders`), `import_legacy_saves`, and `AppEffect::Saves` into `oot-launcher`/`oot-launcher-ui`; wire `--game-mode`/`SteamDeck=1`, `Session`/`Saves`/`Steam`/`StartSetup` effects, gamepad pause during gameplay, and Steam UI in `oot-launcher-ui`. Owner-only: launcher-to-gameplay acceptance on owner's copy (`O9`). | U02, G6, U03–U08 |
| U10 Desktop packaging and Steam integration · partial | Deterministic USTAR packager & strict verifier (`crates/package`), per-user install/update/rollback/uninstall (`oot-install`), `oot-steam` VDF/artwork/running-guard, headless `oot-launcher` Steam & Game Mode wiring (`--game-mode`, `SteamDeck=1`), Linux package CI, and [SteamOS desktop fake-Steam proof](docs/validation/steamos-package-fake-steam.md). | Agent-owed: `oot-install` safe update/rollback backup and `--purge-builds`, Steam UI & `--game-mode`/`SteamDeck=1` wiring in `oot-launcher-ui`, and clean-env smoke execution in `build-linux-package.yml`. Windows/macOS/Android packaging plus owner Steam profile registration and Game Mode session acceptance (`O10`) remain. | U04, U08–U09 |
| U11 Apple packaging and lifecycle · blocked by feasibility | U01 has device and simulator links and simulator execution. Apple compiler-target and Mach-O report checks are available as helpers. | Resolve the Mac/iOS build split. Build a native Mac app and prove physical iPhone/iPad install, controller mapping, lifecycle, signing expiry and re-sign. | G2, G5, U04–U05, U07–U09 |
| U12 Android packaging and local build · blocked by feasibility | Physical authored shell loader/NativeActivity/emitter/Context settings probes and Mali offscreen Vulkan; helper paths/power policies. | App-local compiler, Adreno/presentation, owner-copy import/build, lifecycle/controller/audio, signing and real game acceptance. | G2, G4–G5, U04–U06, U08–U09 |
| U13 Upscaling, caches and frame pacing · planned | U02 represents cap and upscaler preferences. | Integrate Vulkan FSR and MetalFX, renderer cache validation and frame pacing. Record native-resolution baselines and soak results. | U06–U07, G6 for reuse |
| U14 Compatibility and completion · planned | Acceptance criteria are in the spec. | Triage the approved base's known play-breaking bugs. Finish the private 100% playthrough and all device, save, performance and release checks. | Playable packages U05–U13 |

## Platform acceptance

| Route | Next evidence |
| --- | --- |
| Windows | The staged synthetic ReLink DLL passes the native ABI and publication checks. Build and validate the production library on Windows. Verify installed-app rollback, runtime settings, Vulkan and controller/audio selection. Run the one-hour controller test on the RTX 3090 Ti. |
| Linux / SteamOS | The patched native build ([native build](docs/validation/steamos-native-build.md)) compiled and reached Z13 Link's-house startup ([#147 handoff](docs/validation/critical-path-paused-2026-12-03.md)), though rendering remains wrong under `#159` (wait-GPU short non-reproduction is not a fix). Separately, `ProductionSetupService` (`crates/launcher/src/services/setup_production.rs`, `#291`) is merged on `main` and tested with fakes, and the [SteamOS desktop fake-Steam proof](docs/validation/steamos-package-fake-steam.md) passed against authored fixtures/fake Steam (`oot-install` deterministic packaging/install/update/rollback/uninstall preserving saves, fake-Steam registration, `--game-mode`, headless Slint/`gilrs`, and `#159`/`#169` authored diagnostic suites). Still owed (agent on `02a44405`): wire `ProductionSetupService`, `FilePicker`, `ShaderPrepHook` (`--prepare-shaders`), `import_legacy_saves`, and `AppEffect::Saves`; wire `--game-mode`/`SteamDeck=1`, `Session`/`Saves`/`Steam`/`StartSetup` effects, gamepad pause during gameplay, and Steam UI in `oot-launcher-ui`; call `prune_backups` from `oot-session`; add safe update/rollback backup and `--purge-builds` to `oot-install`; add Rust crate and RedTunic notices to `licenses/NOTICE.txt`; and wire the 3 missing Python suites (`test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) in `linux-probes.yml` plus a clean-env smoke in `build-linux-package.yml`. Still owed (owner-only `O1`–`O10`): accept/extract the owner's copy (`O5`), build per handheld (`O6`), sign in to save-relay & prove round trips (`O7`/`O8`), launcher-to-gameplay (`O9`), real Steam + Game Mode acceptance (`O10`), `#159` quiet-host captures, justified fix & visual recheck (`O1`/`O2`), `#169` quiet-host profile (`O3`), `#109` benchmark (`O4`), and 1h play / 30m soak. |
| Android | Preserve named physical probe evidence. Prove Adreno hardware/presentation and an app-local compiler; then owner-copy build, lifecycle, controller, signing and game checks. |
| macOS | Validate the chosen compiler target and dynamic-library resolution on Apple silicon. Prove native app install, build, Metal presentation, controller play and save round trip. |
| iPhone / iPad | Establish per-device artifact provisioning and physical cable install using the owner's free Apple ID. Verify controller mappings and save-safe resume, then re-sign after the seven-day expiry. |

## Requirement coverage

| Must | Packages | Evidence and remaining acceptance |
| --- | --- | --- |
| M1 100% completion | U14 | Planned. Owner playthrough and completion log pending. |
| M2 One save everywhere | U08, U14 | Partial: `SaveRootLock`, `PersistedSaveRelaySession`, `LocalOnlyBackend`, `SaveRelayCli` (`envelope`, `manifest`, `cli`), and `oot-session` runner work against fake CLIs/runtimes. Real `save-relay` binary provisioning (`D12`/`D13`), sign-in, and six-device round trips remain (`O7`/`O8`). |
| M3 Handheld frame rate | U06, U13, U14 | Planned. Native-size handheld frame-time soaks remain. |
| M4 Verified merges | U00, all packages | `Rust checks` (Ubuntu, Windows, Android), `Linux probes`, and `Linux application package CI` gate `main` (Apple legs run in their own workflow per R24). Agent-owed: wire the 3 missing Python suites (`test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) into `linux-probes.yml` and add clean-env smoke execution to `build-linux-package.yml`. |
| M5 Continue screen | U08–U09 | Partial: view models, `SettingsService`, `SetupService` + `FilePicker`, `ProductionSetupService` (`crates/launcher/src/services/setup_production.rs`, `#291`, merged on `main` and tested with fakes), and `oot-launcher` pass headless & fake-Steam E2E checks; `oot-launcher-ui` (Slint 1.18.1 + `gilrs` 0.11.2) passes headless `ui_headless` and synthetic `input_map` tests without a display server or physical controller. Agent-owed: wire `ProductionSetupService`, `FilePicker`, `ShaderPrepHook` (`--prepare-shaders`), `import_legacy_saves`, and `AppEffect::Saves`; wire `--game-mode`/`SteamDeck=1`, `Session`/`Saves`/`Steam`/`StartSetup` effects, gamepad pause during gameplay, and Steam UI in `oot-launcher-ui`. Owner-only: launcher-to-gameplay acceptance (`O9`). |
| M6 Per-device build | U01, U03–U04, U11–U12 | Partial. Linux `stage_relink_source`, `probe_toolchain` / `provision`, `ProductionCacheKey`, `build_relink_game`, and eviction pass with fake workers (`relink_vk.so` Flatpak compile and `build_relink_game` real compile unrun); owner-copy on-device build (`O6`) and Mac/iOS split remain. |
| M7 Exact supported version | U03 | Partial: exact tuple, full selected ExeFS NSOs, `main.npdm`, resource-table contents, whole-RomFS streaming verification, and verified extraction (`extract_nup` + `verify_extracted_copy_cancellable`) pass with authored data. Owner-copy acceptance (`O5`) remains. |
| M8 Settings and extras | U02, U09, U13 | Partial. Validated settings, `SettingsService` (`RELINK_NO_UPDATE_CHECK=1`, `HOS_FPS_CAP`, resolution scale `0..=4`, upscaling filter `0..=2`), and headless Continue delivery pass against fake runtimes. Owner-device gameplay & controller-mapping ruling (`R29`) remain. |
| M9 Known play-breaking bugs | U05–U07, U14 | Planned. Freeze the bug inventory after base choice and check each defect on owner devices. |
| M10 No game material | U00, U03, U10, U14 | Ongoing. Authored-fixture policy, deterministic USTAR allowlist (`crates/package`), and Linux `relink`/`relink_vk.so` census (`C12`: `licenses/NOTICE.txt`, `R30` provisional) are in place; Rust crate and RedTunic notices in `licenses/NOTICE.txt` plus owner `R30` sign-off remain. |
| M11 Rust and C ABI | U01–U02, U04–U05 | Deferred for Linux/SteamOS leg under ADR 0002 (pinned ReLink C/C++ runtime behind Rust launcher); U01/U04 synthetic probes pass. Non-Linux Rust/C ABI integration remains. |
| M12 Native renderers | U06–U07 | Deferred for Linux/SteamOS leg under ADR 0002 (pinned ReLink Vulkan renderer `relink_vk.so` compiled on device); non-Linux native renderers remain. |
| M13 Upscaling | U13 | Deferred for Linux/SteamOS leg under ADR 0002 (base options `0..=2` exposed via `SettingsService`); U13 MetalFX/Vulkan FSR and native-resolution baselines remain. |
| M14 Handheld Steam integration | U10 | Partial: `oot-steam` VDF/artwork/running-guard, launcher Steam actions, and `--game-mode` / `SteamDeck=1` pass against fake Steam roots ([proof](docs/validation/steamos-package-fake-steam.md)). Real Steam profile + Game Mode acceptance (`O10`) remain. |
| M15 Windows controller play | U10 | Planned. Synthetic native builds and ZIP checks precede the controller session. |
| M16 Native Mac | U11 | Blocked by production build and app feasibility. Native tooling probes precede owner-copy play. |
| M17 Signed iOS play and re-sign | U11 | Blocked by physical-device signing and lifecycle feasibility. Simulator app evidence is available. |
| M18 Android local build and play | U12 | Blocked by app-local compiler and hardware validation. ARM64 APK packaging and verifier code are available. |
| M19 Safe updates | U04, U08, U10–U12 | Partial. Build generation eviction/rollback, local save backups (`prune_backups` not yet called by `oot-session`), and per-user install/update/rollback/uninstall preserving saves pass on fake Steam & fake builds ([proof](docs/validation/steamos-package-fake-steam.md)). Agent-owed: `oot-install` safe update/rollback backup and `--purge-builds`; `oot-session` `prune_backups` wiring. Owner-device checks remain. |


## What to do next

1. Establish a Wayland-native compositor capture path for [#159](https://github.com/iannitram/OOT-Universal/issues/159)
   with host load below 1.5; [#200](https://github.com/iannitram/OOT-Universal/pull/200) recorded no valid capture
   ([note](docs/validation/steamos-rendering-2026-12-10.md)). Then execute rendering
   correctness, then actual GPU profiling [#169](https://github.com/iannitram/OOT-Universal/issues/169),
   then qualified matched benchmarks [#109](https://github.com/iannitram/OOT-Universal/issues/109).
   Serialize runtime work on a quiet performance-profile host with warm caches;
   stop CPU builds, tests, compilation and extraction during captures. Use the
   existing comparator, GPU parser and benchmark tools, preserving private raw evidence.
2. #159 was reopened after its December 9 completed-state closure proved unsupported
   by the recorded evidence. Require matched 60+ rapid frames per mode and visual
   inspection before any justified wait-policy patch; preserve exact-pin provenance.
   Serial replay already reproduced the defect. A 24-frame non-reproduction is not a fix.
3. Verify the exact Longshot nightly-837-7015105c signed checksum list and artifact
   entry before installing or timing it. After rendering and comparator gates pass,
   alternate candidate order for two matched 60-second windows per candidate and
   separate 30-minute soaks on each available authorized device. Missing prerequisites
   remain explicit blockers; caller manifest validation is not independent evidence.
4. Complete remaining U03 owner-copy acceptance (`O5`): [#197](https://github.com/iannitram/OOT-Universal/issues/197) (`verify_nup_npdm`), whole-RomFS streaming (`verify_nup_romfs_all`), one-pass `accept_nup`, and verified `extract_nup` are landed on `main` with authored fixtures; run `O5` on the owner's copy separately from production build binding.
5. Non-blocking for the Linux/SteamOS leg: resolve the actual U12 app-local compiler feasibility in
   [#198](https://github.com/iannitram/OOT-Universal/issues/198). Research Android
   execution restrictions, exact compiler provenance/license and app-process execution
   with authored C. Reconfirm the authorized physical ARM64 tablet before mutation;
   keep Adreno/presentation, signing and game acceptance separate.
6. Review each fresh Luna lane independently with a different Sol reviewer, fix
   findings and re-review the final exact head. Refresh conflicts, CI and rules
   before dependency-ordered merges, then validate the integrated source once.
   Lead alone reconciles these maps and PEERS. Audit issues #177/#178 are closed
   against merged evidence-only PRs #180/#182; neither is a runtime fix or base upgrade.

Spec approval remains open. Interactive GUI and production service wiring in `crates/launcher` and `crates/launcher-ui` remain incomplete (see agent-owed items under `U09` and `Linux / SteamOS`), non-Linux Rust runtime and native renderers (deferred for Linux/SteamOS under ADR 0002) remain unbuilt, and real relay transport and owner-device acceptance (`O1`–`O10`) remain unverified as mapped above.

## December 14–15 integration checkpoint

Main incorporates `#306` (`Refs #292`), `#205` (`Refs #203`), `#307` (`Closes #293`, superseding `#295`), the Linux/SteamOS completeness bundle (`Refs #292`), and the cross-platform helper & Android compiler-probe bundle (`Refs #198`, superseding `#199`):

- **Closed / satisfied agent-side Linux & launcher items**: `ProductionSetupService`, `RuntimeShaderPrepHook` (`--prepare-shaders`), `FilePicker`, `--import-legacy-saves`, `AppEffect::{Session, Saves, Steam, StartSetup}`, `--game-mode`/`SteamDeck=1`, `GamepadPoller` gameplay pause + `drain_pending`, Steam shortcut UI, `prepare_cpm_headers` (`RX_CPM`), `bin/oot-launcher-ui` packaging + interactive delegation, `oot-session` post-exit `prune_backups`, `oot-install` pre-update/rollback save backup and `--purge-builds`, `linux_udmabuf` preflight diagnostics, `smoke_installed_linux_package.py`, and full Rust crate + peer notice closure in `licenses/NOTICE.txt`.
- **Cross-platform pure-Rust helpers & Android `U12` probe hardening landed**: `android_cpu` (`#205`), `android_saf_copy`, `android_pad`, `android_thread_name`, hardened `tools/probes/android-compiler` + `run_android_compiler.py` (`Refs #198`), `windows_paths`, `windows_fossilize`, `apple_provisioning`, `apple_signing`, `apple_metal`, `spirv_shuffle_xor`, and `adreno_layer_scratch` (all provenance recorded in [`PEERS.md`](PEERS.md#imported-code)).
- **Still owed (permission- or hardware-gated)**:
  1. **Workflow-scoped push (`#292`)**: Apply the 2 workflow YAML updates (`.github/workflows/linux-probes.yml` wiring the remaining Python suites + `test_run_android_compiler.py`, and `.github/workflows/build-linux-package.yml` invoking `smoke_installed_linux_package.py`) using a token with GitHub `workflow` scope.
  2. **Owner approvals & binary provisioning**: `SPEC.md` + provisional rulings (`R5`, `R10`, `R11`, `R14`, `R15`, `R18`, `R28`–`R30`) sign-off, and `D12`/`D13` pinned `save-relay` binary provisioning.
  3. **Physical-device & quiet-host gates (`O1`–`O11`, `#159`, `#169`, `#109`, `#198`)**: Quiet-host Wayland capture, justified `#159` RADV rendering fix & visual recheck (`O1`/`O2`), `#169` quiet-host GPU pass profile (`O3`), `#109` verified Longshot benchmark & 30m soak (`O4`), owner-copy acceptance/extraction/build/play/relay/Steam Game Mode (`O5`–`O10`), physical SM-X840 tablet rerun of `run_android_compiler.py` (`#198`), and Windows/macOS/iOS/Android production runtime, renderer, signing, and hardware acceptance.
