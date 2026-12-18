# OOT-Universal 1.0 Handoff

**Last updated:** 2026-12-18  
**Baseline `main`:** `7abfdb59` (Waves 2–11 merged, including Wave 11B PR `#375` `f880db15` and Wave 11A PR `#376` `7abfdb59`)  
**1.0 Scope:** 5 devices across 4 platforms — AMD handheld & Strix Halo tablet (SteamOS/Linux), RTX 3090 Ti desktop (Windows 11), Apple Silicon Mac (macOS), and Adreno Android device (SM-X840). iOS (iPhone/iPad, `M17`) was removed from 1.0 scope in PR `#372` (`0ced18bf`) and scrubbed from the Rust workspace in PR `#376` (`7abfdb59`).  
**Active Wave 12 Branches:** `chore/wave-12a-neon-ios-residuals-notices` (Issue `#379`, Neon — residual iOS cfg/comments scrub & `R30` `save-relay`/NOTICE sync) & `chore/wave-12b-hydrogen-ios-probes-docs` (Issue `#380` / PR `#381`, Hydrogen — obsolete iOS probe retirement & validation guide scrub)  
**1.0 Sign-Off Dossier:** [`docs/validation/1.0-release-signoff-dossier.md`](docs/validation/1.0-release-signoff-dossier.md)

## 1. Completed & Merged on `main`

### Prior Baseline (2026-12-15)
- **PR #324**, **PR #327**, **PR #328**
- **PR #330** (`af765f836ecfe09b686b79fb2f82da1d8493492f`, closes `#316`): `droidplay-core` SPIR-V shuffle-XOR pass and Adreno 830 layer-scratch predicate.
- **PR #331** (`95678d5aefaae51c544c06d969f40fdeb9861328`, closes `#310`): `Sacrappy/HeyListen` `/dev/udmabuf` preflight and session failure hints.
- Closed 18 already-satisfied `[in-progress]` issues (`#197`, `#203`, `#204`, `#211`, `#213`, `#220`, `#221`, `#226`, `#228`, `#230`, `#234`, `#245`, `#254`, `#256`, `#258`, `#260`, `#266`, `#268`).

### Wave 2 — Linux / SteamOS Desktop & Handheld Completion (5/5 Merged)
- **PR #325** (`d022b1f9d2abbffe48376d9dc7504594de9ac8f5`, closes `#315`): Apple Metal flags/cache-key/`.app` bundle verifier (`nxnative`, active for macOS `M16`); the `NX2Apple` `.mobileprovision` parser & 3-step signing classifier were later superseded/removed with iOS in Wave 11 (`#372`/`#376`).
- **PR #332** (`b2bf7bbca6e809250de6da4abe3efdd5c5ed64c7`, refs `#292`): `docs/code-map.md` reconciliation for `oot_saves::prune_backups` (`R14`), `oot_saves::run_after_verified_backup` (`M19`), and `oot-install uninstall --purge-builds`.
- **PR #333** (`eeac54fb00025700dd27c25240f9f2602ec87003`): `oot-launcher` headless wiring for `ProductionSetupService`, `--synthetic-setup`, `--nup`/`--source` aliases, `--prepare-shaders` (`RuntimeShaderPrepHook`), `--import-legacy-saves`, `AppEffect::Saves`, and Windows NTFS retry hardening in `options_ini::apply_file`.
- **PR #334** (`1bf58a368caea850a7ab79e575763acead2e1b85`): `oot-launcher-ui` Slint GUI wiring for `--game-mode`/`SteamDeck=1` direct `Continue` routing, `AppEffect::{Session,Saves,Steam,StartSetup}`, startup `run_legacy_save_import`, `--synthetic-setup` precedence, and `GamepadPoller` pause/drain/resume.
- **PR #329** (`bb7d8cd98d0d15cabd3d4f1df5b08a01704646e1`, refs `#292`): `licenses/NOTICE.txt` and `crates/build/tests/linux_notices.rs` embedding verbatim root GNU GPL-3.0, intact SIL OFL 1.1, full `oot-launcher-ui` (`Slint`/`gilrs`/`winit`/`ICU`) dependency closure, and peer provenance notices.

### Wave 3 — Windows x86_64 Session, Launcher, Packaging & `U04` Build Orchestration (5/5 Merged)
- **PR #338** (`7e3511d5b47c2bf81b9d95d5fa8604d9f0d8a94c`, closes `#335`): `oot_session::windows_lifecycle`, Steam Fossilize Vulkan env cleanup (`windows_fossilize`), and Windows `oot-launcher` / `oot-launcher-ui` `Continue`/`Saves`/`SettingsStore::WindowsLocalAppData` wiring.
- **PR #337** (`48947db5bd34ded6b71982997bacc46136017d3b`, closes `#336`): `oot_package::windows` deterministic release-directory packager (`oot-universal.windows-app.v1`), `WindowsReleaseAllowlist`, zero-privilege `current/` installer, `M19` save-backup-gated updater/rollback, `--purge-builds` uninstaller, and `oot-install *-windows`.
- **PR #342** (`633bba52b24c1ed3603851823709fc24095e011a`, closes `#339`): Cross-platform worker (`worker.rs`), `RX_CPM` git-SHA provisioning (`prepare_cpm.rs`), `probe_windows_toolchain`, pure-Rust `PE32+` verifier (`validate_windows_pe`), `relink_vk.dll` & `build_windows_relink_game` orchestration (C10/C11).
- **PR #343** (`7b3b8e084d034307988f9587a1d88006555a6715`, closes `#340`): File-level Windows licence census (`licenses/NOTICE-windows.md`, `licenses/NOTICE.txt` Section 14, `windows_notices.rs`), `R28`/`M10` contraband rejection, and fail-closed `resolve_windows_game_executable`.
- **PR #344** (`193c275b3f844dc82292100cfc63a2a576c85550`, closes `#341`): End-to-end `WindowsProductionSetupService` & `WindowsRuntimeShaderPrepHook` parity.

### Wave 4 — macOS ARM64 Packaging, Session & Launcher Wiring (2/2 Merged)
- **PR #347** (`0962553d46a21e3ad6d5a0d4ca4321f685f23fd8`, closes `#345`): `macos_paths`, deterministic `.app` bundle packager (`oot-universal.macos-app.v1`), `M19` save-backup-gated installer/rollback/uninstaller (`oot-install *-macos`). *(The iOS `ios.rs` signing planner included in `#347` was later superseded/removed with iOS in Wave 11 `#372`/`#376`.)*
- **PR #348** (`4ff40f9b1c61678e46656c117b60ff2e5aac491f`, closes `#346`): `macos_path`/`macos_store`, `macos_lifecycle`, modularized `oot-launcher` `headless/`, and `oot-launcher-ui` macOS session/saves/settings wiring.

### Wave 5 — Android ARM64 Runtime Planner, Packaging, Session & Launcher Wiring (2/2 Merged)
- **PR #351** (`5975a72f809b0566f2ca94a0180f7b3e3a60ff8a`, closes `#349`): `android_runtime` Vulkan planner & ELF64 validator, deterministic `oot-universal.android-apk.v1` packager/verifier, `M19` sandbox installer/rollback/uninstaller (`oot-install *-android`).
- **PR #352** (`962952b78e82c882f14c385c5cd31f11d4cb100a`, closes `#350`): `android_lifecycle`, `SettingsStore::AndroidFilesDir` (`OOT_ANDROID_FILES_DIR`), and headless Android launcher wiring.

### Wave 6 — Upscaling & Live Save-Relay Wiring (2/2 Merged)
- **PR #356** (`ac98bca7ca2f61ccd77943a9f3d8b6f441f0952b`, closes `#355`, `U13`/`M13`): Settings schema v2 (`UpscalingConfig`, `UpscalerMode`, `UpscalerQuality`, `FramePacingMode`), v1→v2 codec migration, `UpscalerCapability` (`FsrVulkan`, `MetalFxSpatial`, `MetalFxTemporal`), build-flag/cache-key & runtime env plumbing (`UpscalingBuildOption`, `OOT_UPSCALER=*`, `RX_VK_FSR_ENABLE`, `OOT_METALFX_BUILD`, `OOT_METALFX_*`, `RX_VK_UPSCALE`), and Slint UI selector.
- **PR #357** (`fd0aa8eee8ee9daa969f8d1fb1480a33bc7b84e7`, closes `#354`, `D12`/`D13`/`U08`): Pinned `save-relay` (`https://github.com/iannitram/save-relay`, rev `a6ce1ee948a9e9f5a61065b1f1ed95fdb0eeee50`, `v1.0.0-rc.4`, MIT, `default-features = false`), `tools/update-save-relay.sh`, `EmbeddedSaveRelayBackend`, `MobileRelayBackend<T>` + `RetryBackoffPolicy` (`relay/retry.rs`), `verify_save_relay_binary` (`relay/provision.rs`), and `SelectedRelayBackend` auto-selection wired into `oot-launcher` and `oot-launcher-ui`.

### Wave 7 — macOS ARM64 Build/Metal (Wave 7A Merged; Wave 7B Superseded/Removed)
- **PR #360** (`442e371fce26aa05d57aa511fb99a9565676172a`, closes `#358`, `U04`/`U07`/`U11`/`M16`): `macos_toolchain.rs` (Apple Silicon M1 floor), `macos_relink_game.rs` (Mach-O `arm64` verifier, C2 progress, C10 keyed receipts, C11 retention), `MacosProductionSetupService` & `MacosRuntimeShaderPrepHook` (`setup_production_macos.rs`), and Metal `U07` invocation hooks (`apple_metal.rs`, `relink_invocation.rs`).
- ~~**PR #361** (`5114830832f2ccfd07914c703634e031eadf83aa`, closes `#359`, `U11`/`M17`/`M19`)~~: **Superseded / Removed from 1.0 scope** when iOS (iPhone/iPad, `M17`) was dropped in PR `#372` (`0ced18bf`) and scrubbed from the workspace in Wave 11A PR `#376` (`7abfdb59`).

### Wave 8 — Android ARM64 Build/Runtime/SAF & APK/Mobile UI/Cross-Platform Steam (2/2 Merged)
- **PR #364** (`309fee8e3651a9113229375d901db8c2859973d9`, closes `#362`, `U04`/`U10`/`M15`/`M18`/`#198`): `android_toolchain.rs`, `android_relink_game.rs` (ELF64 LE `aarch64` `ET_DYN` verifier, `:compiler` sandbox root boundary `#198`, C10/C11), `AndroidProductionSetupService` & `AndroidRuntimeShaderPrepHook`, `prepare_android_native_library_handoff` (`MainApp`-only `dlopen("librelink_game.so")`), and zero-`unsafe` `SafFdSource` `StableSource` (`crates/copy/src/android_saf.rs`).
- **PR #365** (`24ae49c7b1c7f96e00476a36903c08e9c4ffeed6`, closes `#363`, `U12`/`M15`/`M16`/`M18`): Adds `crates/package/src/android/apk.rs` (deterministic stored `.apk` ZIP packager/verifier, 4 KiB `.so` alignment, `R28`/`M10` contraband blocklist, `aapt2`/`zipalign`/`apksigner`/`adb` hooks, `M19` `upgrade_android_apk_with_verified_backup`), Windows & macOS Steam discovery + `NativeProcessSteamProbe` (`crates/steam/src/{locate,running,register}.rs`), `MobileShellController` (`crates/launcher-ui/src/mobile.rs`, Android `NativeActivity` after Wave 11 `#376`), and sibling `oot-launcher-ui` GUI delegation (`crates/launcher/src/main.rs`).

### Wave 9 — 1.0 Docs Reconciliation & Sign-Off Dossier (Merged)
- **PR #367** (`51ba428071d77281ca2ea68cc86fb8ef5fccfe04`, closes `#366`): Reconciled `ROADMAP.md`, `docs/code-map.md` (including the `save-relay` Integration & Easy-Update Guide), `handoff.md`, and created [`docs/validation/1.0-release-signoff-dossier.md`](docs/validation/1.0-release-signoff-dossier.md).

### Wave 10B & Scope/CI Maintenance (Merged)
- **PR #370** (`d48659f7`, closes `#369`, refs `#292`): `chore(wave-10b): M10/R28 Linux release manifest verifier & Wave 8B/9 dossier sync` (with Carbon review hardening; adds `tools/probes/build/{verify_linux_release_manifest,test_verify_linux_release_manifest}.py`; verified `.github/workflows/{linux-probes,build-linux-package}.yml` patches for `#292` items 1 & 4 remain ready for a `workflow`-scoped GitHub token push).
- **PR #371** (`b192a7b2`): `fix(ci): resolve iOS cross-compile, macOS test failures, and Linux ETXTBSY flake`.
- **PR #372** (`0ced18bf`): `chore: scrub iOS (iPhone/iPad) from SPEC and core docs` (establishes the 5-device no-iOS 1.0 scope and removes `M17`).

### Wave 11 — 5-Device No-iOS Scrub & Docs Reconciliation (2/2 Merged)
- **PR #375** (`f880db15`, closes `#374`, Hydrogen): 5-device docs reconciliation across `ROADMAP.md`, `docs/validation/1.0-release-signoff-dossier.md`, `docs/code-map.md`, `handoff.md`, `PEERS.md`, and `docs/validation/peer-apple-u11-2026-12-14.md`.
- **PR #376** (`7abfdb59`, closes `#373`, refs `#377`, Neon + Carbon review/fix `00984627`): Scrubbed iOS (`M17`) modules (`apple_provisioning`, `apple_signing`, `macos/ios.rs`, `ios_lifecycle`, `ios_path`/`ios_store`), CLI subcommands, and tests from the Rust workspace (`-8,399/+146` lines), fixed macOS scratch-dir canonicalization in `upscaling_settings.rs`, and resolved `clippy::doc_lazy_continuation` in `crates/settings-codec/src/lib.rs`.

### Wave 12 — Residual iOS Scrub, `R30` Notice Sync & Probe Retirement (In Progress)
- **Issue `#378`** (Carbon): Post-Wave-11 `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `1.0-release-signoff-dossier.md` sync.
- **Issue `#379`** (Neon, branch `chore/wave-12a-neon-ios-residuals-notices`): Residual `target_os = "ios"` cfg arms, stale `M17` doc comments, `"ipad-pro"` fixture, and `R30` licence notice closure (`save-relay` MIT + pruned `apple_provisioning`/`apple_signing` citations).
- **Issue `#380` / PR `#381`** (Hydrogen, branch `chore/wave-12b-hydrogen-ios-probes-docs`): Retire obsolete `tools/probes/abi/*ios*` scripts and scrub active iOS validation instructions.

## 2. Remaining Open Issues & Gates
- **`#378` / `#379` / `#380` (PR `#381`)** — Wave 12 residual cleanup and Carbon docs sync.
- **`#292` & `#377`** — Owner `workflow`-scoped push to apply the verified `.github/workflows/{linux-probes,build-linux-package}.yml` patches (`#292` items 1 & 4, plus `test_run_android_compiler.py`) and remove obsolete iOS CI workflows/legs (`.github/workflows/{ios-abi-link,ios-simulator-app}.yml` and `rust-apple.yml:26-42`).
- **`#198`** — `U12: Prove or bound Android compiler execution inside the application sandbox` (physical SM-X840 rerun of hardened `:compiler` APK still owed).
- **`#169`** — `SteamOS/RADV: Investigate software cooperative-matrix fallback and AMD iGPU GPU frame-time bottlenecks` (quiet-host per-pass profiling owed).
- **`#159`** — `SteamOS: Fairy illumination strobes during the first Z13 runtime session` (Wayland-native quiet-host capture, fix & visual recheck owed).
- **`#109`** — `U01/G1: Prepare and run the pinned base benchmark` (`needs-owner-device`).
- **Owner Release Gates (All OPEN, 5-device 1.0 scope)** — `M15` (Windows 11 / RTX 3090 Ti), `M16` (Apple Silicon macOS), `M18` (Android SM-X840), `R30` (5-device live `save-relay` round trips + `licenses/NOTICE.txt` sign-off), and `SPEC.md` approval. *(`M17` removed from 1.0 scope in PR `#372`.)*

> **Verification Distinction:** All Waves 2–12 software and CI work is verified exclusively against authored fixtures, fake toolchains, and fake runtimes. Physical owner-device acceptance remains **OPEN** for all 5 target devices.

## 3. Immediate Owner Sign-Off Steps
1. **Merge Wave 12 (`#378`–`#380`) and push the combined `.github/workflows/` bundle** with a `workflow`-scoped GitHub token (`#292` items 1 & 4 + `#377` iOS workflow retirement), confirming `Rust checks`, `Rust checks (Apple)` (note `R24`), `Linux probes`, and `Linux application package CI` are green on `main`.
2. **Execute the 5-device physical owner-device checklist** in [`docs/validation/1.0-release-signoff-dossier.md`](docs/validation/1.0-release-signoff-dossier.md) (`M15`, `M16`, `M18` & `#198`, `#159`, `#169`, `#109`, and live `save-relay` `R30` 5-device round trips).
3. **Update `save-relay` as needed** via `tools/update-save-relay.sh [<commit-sha>]` (see `docs/code-map.md` § `save-relay Integration & Easy-Update Guide`).
4. **Sign off `licenses/NOTICE.txt` (`R30`) and `SPEC.md`** before tagging `1.0`.
