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

## Historical integration checkpoint — 2026-12-10

Checkpoint main: `8fb99cb7`, after [#200](https://github.com/iannitram/OOT-Universal/pull/200) added the SteamOS
rendering note. The December 10 audit started at `d43a6213`, where documentation
PR #181 was already merged. Main has since reached `b033768b` through
[#209](https://github.com/iannitram/OOT-Universal/pull/209), which only split the Apple legs into their own workflow.
The previous combined validation on `9336859a` is historical, not a fresh
result for this phase. See the [December 10 handoff](docs/validation/critical-path-2026-12-10.md).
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

## Current integration checkpoint — 2026-12-16

Current phase integrates Wave 2 (Linux/SteamOS launcher, Slint GUI, save-backup
retention/update gates, and `licenses/NOTICE.txt` dependency/peer closure:
[#325](https://github.com/iannitram/OOT-Universal/pull/325),
[#332](https://github.com/iannitram/OOT-Universal/pull/332),
[#333](https://github.com/iannitram/OOT-Universal/pull/333),
[#334](https://github.com/iannitram/OOT-Universal/pull/334),
[#329](https://github.com/iannitram/OOT-Universal/pull/329)), Wave 3 Windows
`x86_64` session, launcher, and deterministic release packaging/installer
([#338](https://github.com/iannitram/OOT-Universal/pull/338),
[#337](https://github.com/iannitram/OOT-Universal/pull/337)), and the `U04`
Windows `x86_64` builds critical path ([#339](https://github.com/iannitram/OOT-Universal/issues/339),
[#340](https://github.com/iannitram/OOT-Universal/issues/340),
[#341](https://github.com/iannitram/OOT-Universal/issues/341)):

- **Windows `x86_64` local build orchestration (`#339`)**: cross-platform
  Job-Object worker containment (`worker.rs`), Windows `RX_CPM` git-SHA header
  provisioning (`prepare_cpm.rs`), `probe_windows_toolchain` (`llvm-mingw`/Clang
  22+, Python 3 modules, `RX_CPM` headers, non-Linux FFmpeg prefix, AVX2, and
  free disk), pure-Rust bounded `PE32+` `x86_64` `.exe`/`.dll` verification
  (`validate_windows_pe`), game-free `relink_vk.dll` builds, and
  `build_windows_relink_game` (`relink-game.exe`, `relink_vk.dll`, `image.bin`,
  allowlisted sidecars, `RELINK_NGX_SDK` unset, `RELINK_VK_PREBUILT_OFF=1`, C10
  keyed receipts, and C11 advisory-locked retention).
- **Windows licence census, `R28` allowlist hardening, and executable resolution
  (`#340`)**: file-level Windows build and application binary licence census
  ([`licenses/NOTICE-windows.md`](licenses/NOTICE-windows.md), Section 14 of
  [`licenses/NOTICE.txt`](licenses/NOTICE.txt), and
  [`windows_notices.rs`](crates/package/tests/windows_notices.rs)),
  `WindowsReleaseAllowlist` rejection of prebuilt `relink-game.exe`,
  `relink.exe`, and `image.bin` (`R28`/`M10`), and fail-closed
  `resolve_windows_game_executable` (`relink-game.exe` -> `bin/relink-game.exe`
  -> `relink.exe`) wired into `oot-launcher` and `oot-launcher-ui`.
- **Windows `ProductionSetupService` & `RuntimeShaderPrepHook` parity (`#341`)**:
  end-to-end Windows setup orchestration (`WindowsProductionSetupService` /
  `ProductionSetupService` on Windows, `WindowsRuntimeShaderPrepHook`, and CLI
  `build_production_setup_service` parity) verified with authored synthetic
  NUPs, fake local git repositories, authored `PE32+` binaries, and fake tool
  scripts across Linux, Windows, and macOS CI.

All verification remains on authored fixtures, fake toolchains, and fake Steam /
runtime trees; owner-copy acceptance, real on-device compiles on owner hardware,
live `save-relay` provisioning, owner `R30` licence sign-off, and `SPEC.md`
approval remain separate open gates.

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
| Native compilation/linkage | Reviewed four-file portability patch and native x86-64 build/ELF linkage are recorded in [native evidence](docs/validation/steamos-native-build.md). Linux (`build_relink_game`) and Windows (`build_windows_relink_game`, `#339`) build orchestration and file-level licence censuses (`licenses/NOTICE-linux.md`, `licenses/NOTICE-windows.md`, `licenses/NOTICE.txt`, `#329`/`#340`) pass against fake workers. | Real on-device owner-copy compilation on Linux/SteamOS and Windows hardware, plus owner `R30` licence sign-off. |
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
| G1 Base and provenance | The [selection ADR](docs/adr/0001-select-projectrelink.md) records the exact source pin, [Windows benchmark](docs/validation/base-benchmark.md#windows-desktop-evidence), and [source inventory](docs/validation/projectrelink-production-boundary.md). `C12` ([Linux licence census](licenses/NOTICE-linux.md), [Windows licence census](licenses/NOTICE-windows.md), [NOTICE bundle](licenses/NOTICE.txt), [Linux notice tests](crates/build/tests/linux_notices.rs), [Windows notice tests](crates/package/tests/windows_notices.rs)) closes the Linux (`relink`/`relink_vk.so`) and Windows (`relink-game.exe`/`relink_vk.dll`), Rust crate (`Slint`/`gilrs`/`winit`/`ICU`/`windows`), and peer adaptation (`RedTunic`, `HeyListen`, `BananaNative`, `droidplay-core`, `NX2Apple`, `nxnative`) notices pending owner `R30` sign-off. | The [Z13 native build](docs/validation/steamos-native-build.md) and the [Link's-house run](docs/validation/critical-path-paused-2026-12-03.md) are recorded. Validate SteamOS on the owner handhelds and Windows on the RTX 3090 Ti. Remaining license/notice closure: owner `R30` sign-off on `licenses/NOTICE.txt` plus macOS/iOS and Android target binary notices when packaged. Spec approval remains a separate owner action. |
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
| U00 Build evidence and repository guardrails · partial | Rust 1.100.0 pin, workspace matrix, Windows synthetic ZIP smoke (`build-windows-smoke.yml`), Linux application package CI (`build-linux-package.yml`), Linux and Windows file-level licence censuses (`licenses/NOTICE-linux.md`, `licenses/NOTICE-windows.md`, `licenses/NOTICE.txt`, `crates/build/tests/linux_notices.rs`, `crates/package/tests/windows_notices.rs`, `R30` provisional), deterministic USTAR verification, and `WindowsReleaseAllowlist` (`R28`/`M10`). | Keep CI green per merge; wire the 3 missing Python suites (`test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) into `linux-probes.yml` and add a clean-env smoke execution to `build-linux-package.yml` (`#292` items 1 & 4, awaiting `workflow`-scoped token); macOS/iOS/Android application release allowlists and notices, owner sign-off on `licenses/NOTICE.txt` (`R30`), and Spec approval remain open. | Repository policy |
| U01 Portability and base decisions · partial | G2 translation, native ABI, Vulkan and Metal harnesses, mobile SDK link and packaging probes. See the gates above. | Complete G1–G6 where they gate delivery. Record native and owner-device results separately. | Owner access for G1 and physical checks |
| U02 Workspace and shared contracts · partial | Dependency-free identity, target and settings types. Schema v1 JSON with bounded reads and atomic writes. Settings stores for Windows, Linux and explicit Android app-private files paths. | Add platform adapters, migration and any contracts required by the selected ABI and launcher. Prove controller mappings and device capability validation in their callers. | U00, G3 for ABI contracts |
| U03 Copy/version gate and asset validation · partial | Exact supported title/update/build, complete selected ExeFS NSO and `main.npdm` verification, nested resource-table integrity, bounded RESTBL checks, whole-RomFS streaming verification, verified ExeFS/RomFS extraction (`extract_nup` + `verify_extracted_copy_cancellable`), `AcceptedCopy` token, stable source guard, and `CopyRefusalReason` mapping. | Full owner-copy acceptance and extraction on the owner's copy. | U02, G1 |
| U04 Local build orchestration · partial | Pinned source staging (`16cba0845075868d211c63674156fa37401d852e` + hash-verified patch series), cross-platform process-group / Windows Job-Object worker containment (`worker.rs`) and `RX_CPM` git-SHA header provisioning (`prepare_cpm.rs`), Linux toolchain preflight & consent-gated Flatpak SDK/venv provisioner (`R5`), Windows `x86_64` toolchain preflight (`probe_windows_toolchain`) & pure-Rust `PE32+` verifier (`validate_windows_pe`), game-free `relink_vk.so` and `relink_vk.dll` builders, `ProductionCacheKey`, `build_relink_game` (Linux) and `build_windows_relink_game` (Windows `relink-game.exe` + `relink_vk.dll` + `image.bin` + sidecars, `RELINK_VK_PREBUILT_OFF=1`, `RELINK_NGX_SDK` unset), C10 keyed receipts, and C11 rollback generation eviction/pruning — tested with fake scripts/workers. | Real `relink_vk.so` / `build_relink_game` compile on the owner's copy per handheld (`O6`) and real `build_windows_relink_game` compile on the Windows 11 / RTX 3090 Ti desktop, plus macOS/iOS and Android production build orchestration. | U03, G1–G3, G5 on mobile |
| U05 Rust runtime and C ABI · deferred for Linux/SteamOS | Under ADR 0002, Linux/SteamOS ships the pinned ProjectReLink C/C++ host runtime behind the Rust launcher; U01 probe remains reference. | Deferred for Linux/SteamOS leg (ADR 0002); required for non-Linux legs where donor C/C++ host runtime does not apply or if Rust runtime is later pursued. | G3, U02, U04 |
| U06 Render interface and Vulkan backend · deferred for Linux/SteamOS | Under ADR 0002, Linux/SteamOS ships the pinned ProjectReLink Vulkan renderer (`relink_vk.so`) compiled on device; Qualcomm SPIR-V shuffle-XOR and Adreno 830 layer-scratch helpers (`#330`) and U01 graphics probes exist. | Deferred for Linux/SteamOS leg (ADR 0002); `#159` RADV investigation continues on the pinned renderer, and Android/mobile Vulkan integration remains open. | G4, U05 contracts |
| U07 Metal backend · planned | U01 standalone macOS Metal probe exercises compute and draw; Apple Metal compiler flags, cache-key canonicalizer, scratch-volume check, and `.app` bundle verifier (`#325`) are landed as helpers. | Implement the Rust Metal backend, shader translation, resource synchronization and presentation. Prove first frame on Mac and signed iOS builds. | G4, U05 contracts |
| U08 Saves and safe session lifecycle · partial | Verified backup/restore/update gate, Linux XDG root resolution + `import_legacy_saves`, Windows `%APPDATA%`/`%LOCALAPPDATA%` session layout, `SaveRootLock`, `PersistedSaveRelaySession`, `LocalOnlyBackend`, `SaveRelayCli` (`envelope`, `manifest`, `cli`), `prune_backups` (`R14`) wired into both Linux `run_continue` and Windows `run_windows_continue` (`#306`, `#338`), and `import_legacy_saves` wired into `oot-launcher` / `oot-launcher-ui` (`#333`, `#334`) — tested against fake CLIs and fake runtimes. | Provision pinned `save-relay` binary (`D12`/`D13`, owner permission), sign in, prove `systemd-run` / fork self-relaunch on Linux and Steam Fossilize launch on Windows hardware, and prove six-device save round trips (`O7`/`O8`). | U02, G6, U05 filesystem boundary |
| U09 Controller-first launcher and settings · partial | Pure view models, `SettingsService` (`RELINK_NO_UPDATE_CHECK=1`, `HOS_FPS_CAP`, resolution scale `0..=4`, upscaling `0..=2`), `SetupService` + bounded `FilePicker`, Linux and Windows `ProductionSetupService` & `RuntimeShaderPrepHook` (`--prepare-shaders`, `#291`, `#333`, `#341`), fail-closed Windows `resolve_windows_game_executable` (`relink-game.exe` -> `bin/relink-game.exe` -> `relink.exe`, `#340`), `oot-launcher` headless/GUI-delegating binary, and `oot-launcher-ui` (Slint 1.18.1 + `gilrs` 0.11.2 per ADR 0003) wiring `--game-mode`/`SteamDeck=1`, `Session`/`Saves`/`Steam`/`StartSetup`/`BrowseCopy`, Linux `/dev/udmabuf` hints (`#331`), Windows Fossilize cleanup (`#338`), and `GamepadPoller` pause/drain/resume (`#334`). | Mobile/macOS launcher integration and owner-device launcher-to-gameplay acceptance on the owner's copy (`O9` on SteamOS, `M15` on Windows). | U02, G6, U03–U08 |
| U10 Desktop packaging and Steam integration · partial | Linux deterministic USTAR packager & strict verifier (`crates/package`), Windows deterministic release-directory packager (`oot-universal.windows-app.v1`) & `WindowsReleaseAllowlist` verifier rejecting prebuilt game/renderer binaries (`#337`, `#340`), per-user Linux and Windows install/update/rollback (`M19` `run_after_verified_backup` save-backup gate) and save-preserving uninstall (`--purge-builds`), `oot-steam` VDF/artwork/running-guard, `oot-launcher` & `oot-launcher-ui` Steam & Game Mode wiring (`--game-mode`, `SteamDeck=1`), Linux package CI, and [SteamOS desktop fake-Steam proof](docs/validation/steamos-package-fake-steam.md). | Agent-owed (blocked on `workflow` token scope, `#292`): clean-env smoke execution in `build-linux-package.yml`. Owner-only: Steam profile registration, Game Mode session acceptance (`O10`), and Windows installed-app/controller session (`M15`). | U04, U08–U09 |
| U11 Apple packaging and lifecycle · blocked by feasibility | U01 has device and simulator links and simulator execution. Apple M1 floor check, `.mobileprovision` parser & 7-day renewal classifier, `xcodebuild`/`codesign`/`devicectl` retry planner, Metal cache-key/`.app` bundle auditor (`#325`), and Mach-O report checks are available as helpers. | Resolve the Mac/iOS build split. Build a native Mac app and prove physical iPhone/iPad install, controller mapping, lifecycle, signing expiry and re-sign. | G2, G5, U04–U05, U07–U09 |
| U12 Android packaging and local build · blocked by feasibility | Physical authored shell loader/NativeActivity/emitter/Context settings probes, Mali offscreen Vulkan, hardened `:compiler` TinyCC `libtcc` probe (`#198`), and `BananaNative` SAF/gamepad/thread-name (`#327`) + `droidplay-core` SPIR-V/Adreno 830 (`#330`) helpers. | Physical SM-X840 rerun of `:compiler` APK (`#198`), selected-base app-local compiler, Adreno/presentation, owner-copy import/build, lifecycle/controller/audio, signing and real game acceptance. | G2, G4–G5, U04–U06, U08–U09 |
| U13 Upscaling, caches and frame pacing · planned | U02 represents cap and upscaler preferences. | Integrate Vulkan FSR and MetalFX, renderer cache validation and frame pacing. Record native-resolution baselines and soak results. | U06–U07, G6 for reuse |
| U14 Compatibility and completion · planned | Acceptance criteria are in the spec. | Triage the approved base's known play-breaking bugs. Finish the private 100% playthrough and all device, save, performance and release checks. | Playable packages U05–U13 |

## Platform acceptance

| Route | Next evidence |
| --- | --- |
| Windows | Authored synthetic ReLink DLL ABI checks, Windows `x86_64` toolchain preflight + `PE32+` `relink-game.exe`/`relink_vk.dll` build orchestration (`#339`), Windows `ProductionSetupService` + `--prepare-shaders` (`#341`), Windows `Continue`/Saves session runner with Steam Fossilize env cleanup (`#338`), deterministic Windows application packager/installer/rollback/uninstall (`#337`), and file-level Windows licence census + `R28` contraband checks (`#340`) pass across CI with authored fixtures and fake workers. Still owed (`M15`, owner hardware): import and compile the owner's copy on Windows 11 / RTX 3090 Ti, verify installed-app rollback, runtime settings, Steam Fossilize coexistence, Vulkan presentation, and controller/audio selection, and complete the one-hour controller play session. |
| Linux / SteamOS | The patched native build ([native build](docs/validation/steamos-native-build.md)) compiled and reached Z13 Link's-house startup ([#147 handoff](docs/validation/critical-path-paused-2026-12-03.md)), though rendering remains wrong under `#159` (wait-GPU short non-reproduction is not a fix). Wave 2 (`#329`, `#332`, `#333`, `#334`) completed `ProductionSetupService`, `FilePicker`, `RuntimeShaderPrepHook` (`--prepare-shaders`), `import_legacy_saves`, `AppEffect::{Session,Saves,Steam,StartSetup}`, `--game-mode`/`SteamDeck=1`, `GamepadPoller` gameplay pause/drain/resume, `/dev/udmabuf` preflight remediation hints (`#331`), `oot-session` `prune_backups` (`R14`), `oot-install` `run_after_verified_backup` (`M19`) + `--purge-builds`, and full `licenses/NOTICE.txt` GPL-3.0/Slint/peer closure. Still owed (`#292` items 1 & 4, requiring `workflow` token scope): wire the 3 missing Python suites (`test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) in `linux-probes.yml` and add a clean-env smoke step in `build-linux-package.yml`. Still owed (owner-only `O1`–`O10`): accept/extract the owner's copy (`O5`), build per handheld (`O6`), sign in to save-relay & prove round trips (`O7`/`O8`), launcher-to-gameplay (`O9`), real Steam + Game Mode acceptance (`O10`), `#159` quiet-host captures, justified fix & visual recheck (`O1`/`O2`), `#169` quiet-host profile (`O3`), `#109` benchmark (`O4`), and 1h play / 30m soak. |
| Android | Preserve named physical probe evidence. Re-verify hardened TinyCC `:compiler` APK on physical SM-X840 (`#198`), prove Adreno hardware/presentation and selected-base app-local compilation; then owner-copy build, lifecycle, controller, signing and game checks. |
| macOS | Wire `#325` provisioning/signing/Metal helpers into `.app` packaging and Metal backend (`U07`). Validate compiler target and dynamic-library resolution on Apple silicon, then prove native app install, build, Metal presentation, controller play and save round trip. |
| iPhone / iPad | Establish per-device artifact provisioning and physical cable install using the owner's free Apple ID (building on `#325` `.mobileprovision` 7-day renewal and signing retry helpers). Verify controller mappings and save-safe resume, then re-sign after the seven-day expiry. |

## Requirement coverage

| Must | Packages | Evidence and remaining acceptance |
| --- | --- | --- |
| M1 100% completion | U14 | Planned. Owner playthrough and completion log pending. |
| M2 One save everywhere | U08, U14 | Partial: `SaveRootLock`, `PersistedSaveRelaySession`, `LocalOnlyBackend`, `SaveRelayCli` (`envelope`, `manifest`, `cli`), and Linux/Windows `oot-session` runners (`run_continue`, `run_windows_continue`) work against fake CLIs/runtimes. Real `save-relay` binary provisioning (`D12`/`D13`), sign-in, and six-device round trips remain (`O7`/`O8`). |
| M3 Handheld frame rate | U06, U13, U14 | Planned. Native-size handheld frame-time soaks remain. |
| M4 Verified merges | U00, all packages | `Rust checks` (Ubuntu, Windows, Android), `Rust checks (Apple)` (macOS, iOS, iOS Sim), `Linux probes`, and `Linux application package CI` gate `main`. Agent-owed (`#292` items 1 & 4, awaiting `workflow` token scope): wire the 3 missing Python suites (`test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) into `linux-probes.yml` and add clean-env smoke execution to `build-linux-package.yml`. |
| M5 Continue screen | U08–U09 | Partial: view models, `SettingsService`, `SetupService` + `FilePicker`, Linux and Windows `ProductionSetupService` + `RuntimeShaderPrepHook` (`--prepare-shaders`), `import_legacy_saves` (Linux), `AppEffect::{Session,Saves,Steam,StartSetup,BrowseCopy}`, `--game-mode`/`SteamDeck=1`, and `GamepadPoller` pause/drain/resume pass headless, Slint `ui_headless`, synthetic `input_map`, and fake-runtime/fake-Steam E2E checks across Linux and Windows (`#333`, `#334`, `#338`, `#340`, `#341`). Mobile/macOS launcher integration and owner-device launcher-to-gameplay acceptance (`O9`, `M15`) remain. |
| M6 Per-device build | U01, U03–U04, U11–U12 | Partial. `stage_relink_source`, `prepare_cpm_headers`, `ProductionCacheKey`, Linux `probe_toolchain` / `provision` / `build_relink_game`, Windows `probe_windows_toolchain` / `validate_windows_pe` / `build_windows_relink_game` (`#339`, `#341`), and C11 generation retention/eviction pass with fake workers; real owner-copy on-device compiles (`O6`, `M15`) and Mac/iOS/Android production build pipelines remain. |
| M7 Exact supported version | U03 | Partial: exact tuple, full selected ExeFS NSOs, `main.npdm`, resource-table contents, whole-RomFS streaming verification, and verified extraction (`extract_nup` + `verify_extracted_copy_cancellable`) pass with authored data. Owner-copy acceptance (`O5`) remains. |
| M8 Settings and extras | U02, U09, U13 | Partial. Validated settings, `SettingsService` (`RELINK_NO_UPDATE_CHECK=1`, `HOS_FPS_CAP`, resolution scale `0..=4`, upscaling filter `0..=2`), and Linux/Windows Continue delivery pass against fake runtimes. Owner-device gameplay & controller-mapping ruling (`R29`) remain. |
| M9 Known play-breaking bugs | U05–U07, U14 | Planned. Freeze the bug inventory after base choice and check each defect on owner devices. |
| M10 No game material | U00, U03, U10, U14 | Ongoing. Authored-fixture policy, Linux deterministic USTAR allowlist, Windows `WindowsReleaseAllowlist` rejecting prebuilt `relink-game.exe`/`relink.exe`/`relink_vk.dll`/`image.bin` (`R28`), and Linux + Windows file-level licence censuses (`licenses/NOTICE-linux.md`, `licenses/NOTICE-windows.md`, `licenses/NOTICE.txt`) are in place; macOS/iOS/Android packaging allowlists and notices plus owner `R30` sign-off remain. |
| M11 Rust and C ABI | U01–U02, U04–U05 | Deferred for Linux/SteamOS leg under ADR 0002 (pinned ReLink C/C++ runtime behind Rust launcher); U01/U04 synthetic probes pass. Non-Linux Rust/C ABI integration remains. |
| M12 Native renderers | U06–U07 | Deferred for Linux/SteamOS leg under ADR 0002 (pinned ReLink Vulkan renderer `relink_vk.so` compiled on device); Metal (`U07`) and mobile Vulkan integration remain. |
| M13 Upscaling | U13 | Deferred for Linux/SteamOS leg under ADR 0002 (base options `0..=2` exposed via `SettingsService`); U13 MetalFX/Vulkan FSR and native-resolution baselines remain. |
| M14 Handheld Steam integration | U10 | Partial: `oot-steam` VDF/artwork/running-guard, launcher & Slint UI Steam actions, and `--game-mode` / `SteamDeck=1` pass against fake Steam roots ([proof](docs/validation/steamos-package-fake-steam.md)). Real Steam profile + Game Mode acceptance (`O10`) remain. |
| M15 Windows controller play | U04, U08–U10 | Partial. Windows `x86_64` toolchain preflight, `PE32+` game/renderer build orchestration (`#339`), `ProductionSetupService` (`#341`), `Continue`/Saves session runner + Steam Fossilize env cleanup (`#338`), and deterministic release packaging/install/rollback/uninstall (`#337`, `#340`) pass with authored fixtures; real owner-copy compile and one-hour RTX 3090 Ti controller session remain. |
| M16 Native Mac | U11 | Blocked by production build and app feasibility. Native tooling probes and `#325` Metal/bundle helpers precede owner-copy play. |
| M17 Signed iOS play and re-sign | U11 | Blocked by physical-device signing and lifecycle feasibility. Simulator app evidence and `#325` provisioning/signing helpers are available. |
| M18 Android local build and play | U12 | Blocked by app-local compiler and hardware validation. ARM64 APK packaging, `#198` `:compiler` probe, and `#327`/`#330` SAF/controller/Vulkan helpers are available. |
| M19 Safe updates | U04, U08, U10–U12 | Partial. Build generation eviction/rollback (Linux and Windows), `oot-session` `prune_backups` (`R14`), and per-user Linux and Windows install/update/rollback (`run_after_verified_backup` save-backup gate) + uninstall (`--purge-builds`) preserving saves pass on fake Steam & fake builds (`#306`, `#332`, `#337`, `#338`, `#339`). Mobile/Apple update lifecycles and owner-device checks remain. |


## What to do next

1. Complete remaining owner-hardware Windows `x86_64` (`M15`) and Linux/SteamOS (`O1`–`O10`) verification separately from host fake-worker tests:
   - On Windows 11 / RTX 3090 Ti: run owner-copy NUP acceptance/extraction, on-device `relink-game.exe`/`relink_vk.dll` compilation, Steam Fossilize launch verification, installed-app update/rollback check, and the 1-hour controller session (`M15`).
   - Establish a Wayland-native compositor capture path for [#159](https://github.com/iannitram/OOT-Universal/issues/159) with host load below 1.5; [#200](https://github.com/iannitram/OOT-Universal/pull/200) recorded no valid capture ([note](docs/validation/steamos-rendering-2026-12-10.md)). Then execute rendering correctness, actual GPU profiling [#169](https://github.com/iannitram/OOT-Universal/issues/169), and qualified matched benchmarks [#109](https://github.com/iannitram/OOT-Universal/issues/109) on a quiet performance-profile host with warm caches.
2. Advance Wave 4 (macOS & iOS/iPadOS ARM64: `U07` Metal backend, `U11` `.app`/IPA packaging & signing lifecycle wiring `#325` helpers) and Wave 5 (Android ARM64: `U12` `#198` physical SM-X840 rerun, app-local build pipeline, and `#327`/`#330` SAF/controller/Adreno wiring).
3. Close remaining `#292` workflow-file items 1 & 4 (`linux-probes.yml` 3 missing Python suites and `build-linux-package.yml` clean-env installed-binary smoke check) once a token with GitHub `workflow` OAuth scope is provided.
4. Obtain owner `R30` sign-off on `licenses/NOTICE.txt` (`licenses/NOTICE-linux.md` + `licenses/NOTICE-windows.md`), provision the live `save-relay` binary (`D12`/`D13`) for six-device round trips (`O7`/`O8`), and assemble the Wave 6 1.0 Release & Physical-Device Sign-Off Dossier.

Spec approval remains open. Linux and Windows desktop/handheld setup, build orchestration, session, packaging, and Slint UI flows are wired and verified against authored fixtures and fake workers; macOS/iOS Metal and app lifecycle (`Wave 4`), Android app-local compilation and Adreno presentation (`Wave 5`), live `save-relay` transport, owner `R30` licence sign-off, and physical owner-device acceptance (`O1`–`O10`, `M15`–`M18`) remain open as mapped above.
