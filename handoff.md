# OOT-Universal 1.0 Handoff

**Last updated:** 2026-12-20  
**Baseline `main`:** `5d5b0764aec56049a75ec0bb83e60bc79719a3b5` (Waves 2–27A merged through PRs `#462` `410736f6`, `#463` `6faf91f7`, `#464` `ba122ad6`, `#470` `fbf50372`, `#471` `d552397e`, and `#477` `5d5b0764`, including Wave 16 `#400` / `#401` `ad55ff21`, Wave 17 PRs `#412` `4cc2c526` & `#413` `7201c788`, Wave 18 PRs `#414` `0f89faa2` & `#420` `ba925612`, Wave 19 PRs `#421` & `#422`, Wave 20 PR `#440`, Waves 21–24 PRs `#441`, `#442`, `#448`, `#454`, `#455`, `#456`, `#462`, Wave 25 PRs `#463` & `#464`, Wave 26 PRs `#470` & `#471`, and Wave 27A PR `#477`; Wave 27B `#476` in integration)  
**1.0 Scope:** 5 devices across 4 platforms — AMD handheld & Strix Halo tablet (SteamOS/Linux), RTX 3090 Ti desktop (Windows 11), Apple Silicon Mac (macOS), and Adreno Android device (SM-X840).  
**1.0 Sign-Off Dossier:** [`docs/validation/1.0-release-signoff-dossier.md`](docs/validation/1.0-release-signoff-dossier.md)

## 1. Completed & Merged on `main`

### Prior Baseline (2026-12-15)
- **PR #324**, **PR #327**, **PR #328**
- **PR #330** (`af765f836ecfe09b686b79fb2f82da1d8493492f`, closes `#316`): `droidplay-core` SPIR-V shuffle-XOR pass and Adreno 830 layer-scratch predicate.
- **PR #331** (`95678d5aefaae51c544c06d969f40fdeb9861328`, closes `#310`): `Sacrappy/HeyListen` `/dev/udmabuf` preflight and session failure hints.
- Closed 18 already-satisfied `[in-progress]` issues (`#197`, `#203`, `#204`, `#211`, `#213`, `#220`, `#221`, `#226`, `#228`, `#230`, `#234`, `#245`, `#254`, `#256`, `#258`, `#260`, `#266`, `#268`).

### Wave 2 — Linux / SteamOS Desktop & Handheld Completion (5/5 Merged)
- **PR #325** (`d022b1f9d2abbffe48376d9dc7504594de9ac8f5`, closes `#315`): Apple Metal flags/cache-key/`.app` bundle verifier (`nxnative`, active for macOS `M16`).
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
- **PR #347** (`0962553d46a21e3ad6d5a0d4ca4321f685f23fd8`, closes `#345`): `macos_paths`, deterministic `.app` bundle packager (`oot-universal.macos-app.v1`), `M19` save-backup-gated installer/rollback/uninstaller (`oot-install *-macos`).
- **PR #348** (`4ff40f9b1c61678e46656c117b60ff2e5aac491f`, closes `#346`): `macos_path`/`macos_store`, `macos_lifecycle`, modularized `oot-launcher` `headless/`, and `oot-launcher-ui` macOS session/saves/settings wiring.

### Wave 5 — Android ARM64 Runtime Planner, Packaging, Session & Launcher Wiring (2/2 Merged)
- **PR #351** (`5975a72f809b0566f2ca94a0180f7b3e3a60ff8a`, closes `#349`): `android_runtime` Vulkan planner & ELF64 validator, deterministic `oot-universal.android-apk.v1` packager/verifier, `M19` sandbox installer/rollback/uninstaller (`oot-install *-android`).
- **PR #352** (`962952b78e82c882f14c385c5cd31f11d4cb100a`, closes `#350`): `android_lifecycle`, `SettingsStore::AndroidFilesDir` (`OOT_ANDROID_FILES_DIR`), and headless Android launcher wiring.

### Wave 6 — Upscaling & Live Save-Relay Wiring (2/2 Merged)
- **PR #356** (`ac98bca7ca2f61ccd77943a9f3d8b6f441f0952b`, closes `#355`, `U13`/`M13`): Settings schema v2 (`UpscalingConfig`, `UpscalerMode`, `UpscalerQuality`, `FramePacingMode`), v1→v2 codec migration, `UpscalerCapability` (`FsrVulkan`, `MetalFxSpatial`, `MetalFxTemporal`), build-flag/cache-key & runtime env plumbing (`UpscalingBuildOption`, `OOT_UPSCALER=*`, `RX_VK_FSR_ENABLE`, `OOT_METALFX_BUILD`, `OOT_METALFX_*`, `RX_VK_UPSCALE`), and Slint UI selector.
- **PR #357** (`fd0aa8eee8ee9daa969f8d1fb1480a33bc7b84e7`, closes `#354`, `D12`/`D13`/`U08`): Pinned `save-relay` (`https://github.com/iannitram/save-relay`, rev `a6ce1ee948a9e9f5a61065b1f1ed95fdb0eeee50`, `v1.0.0-rc.4`, MIT, `default-features = false`), `tools/update-save-relay.sh`, `EmbeddedSaveRelayBackend`, `MobileRelayBackend<T>` + `RetryBackoffPolicy` (`relay/retry.rs`), `verify_save_relay_binary` (`relay/provision.rs`), and `SelectedRelayBackend` auto-selection wired into `oot-launcher` and `oot-launcher-ui`.

### Wave 7 — macOS ARM64 Build/Metal (Merged)
- **PR #360** (`442e371fce26aa05d57aa511fb99a9565676172a`, closes `#358`, `U04`/`U07`/`U11`/`M16`): `macos_toolchain.rs` (Apple Silicon M1 floor), `macos_relink_game.rs` (Mach-O `arm64` verifier, C2 progress, C10 keyed receipts, C11 retention), `MacosProductionSetupService` & `MacosRuntimeShaderPrepHook` (`setup_production_macos.rs`), and Metal `U07` invocation hooks (`apple_metal.rs`, `relink_invocation.rs`).

### Wave 8 — Android ARM64 Build/Runtime/SAF & APK/Mobile UI/Cross-Platform Steam (2/2 Merged)
- **PR #364** (`309fee8e3651a9113229375d901db8c2859973d9`, closes `#362`, `U04`/`U10`/`M15`/`M18`/`#198`): `android_toolchain.rs`, `android_relink_game.rs` (ELF64 LE `aarch64` `ET_DYN` verifier, `:compiler` sandbox root boundary `#198`, C10/C11), `AndroidProductionSetupService` & `AndroidRuntimeShaderPrepHook`, `prepare_android_native_library_handoff` (`MainApp`-only `dlopen("librelink_game.so")`), and zero-`unsafe` `SafFdSource` `StableSource` (`crates/copy/src/android_saf.rs`).
- **PR #365** (`24ae49c7b1c7f96e00476a36903c08e9c4ffeed6`, closes `#363`, `U12`/`M15`/`M16`/`M18`): Adds `crates/package/src/android/apk.rs` (deterministic stored `.apk` ZIP packager/verifier, 4 KiB `.so` alignment, `R28`/`M10` contraband blocklist, `aapt2`/`zipalign`/`apksigner`/`adb` hooks, `M19` `upgrade_android_apk_with_verified_backup`), Windows & macOS Steam discovery + `NativeProcessSteamProbe` (`crates/steam/src/{locate,running,register}.rs`), `MobileShellController` (`crates/launcher-ui/src/mobile.rs`, Android `NativeActivity` after Wave 11 `#376`), and sibling `oot-launcher-ui` GUI delegation (`crates/launcher/src/main.rs`).

### Wave 9 — 1.0 Docs Reconciliation & Sign-Off Dossier (Merged)
- **PR #367** (`51ba428071d77281ca2ea68cc86fb8ef5fccfe04`, closes `#366`): Reconciled `ROADMAP.md`, `docs/code-map.md` (including the `save-relay` Integration & Easy-Update Guide), `handoff.md`, and created [`docs/validation/1.0-release-signoff-dossier.md`](docs/validation/1.0-release-signoff-dossier.md).

### Wave 10B & Scope/CI Maintenance (Merged)
- **PR #370** (`d48659f7`, closes `#369`, refs `#292`): `chore(wave-10b): M10/R28 Linux release manifest verifier & Wave 8B/9 dossier sync` (with Carbon review hardening; adds `tools/probes/build/{verify_linux_release_manifest,test_verify_linux_release_manifest}.py`; verified `.github/workflows/{linux-probes,build-linux-package}.yml` patches for `#292` items 1 & 4 remain ready for a `workflow`-scoped GitHub token push).
- **PR #371** (`b192a7b2`): `fix(ci): resolve cross-compile, macOS test failures, and Linux ETXTBSY flake`.
- **PR #372** (`0ced18bf`): `chore: narrow SPEC and core docs to the 5-device / 4-platform 1.0 scope`.

### Wave 11 — 5-Device Scope Cleanup & Docs Reconciliation (2/2 Merged)
- **PR #375** (`f880db15`, closes `#374`, Hydrogen): 5-device docs reconciliation across `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, `PEERS.md`, `peer-apple-u11-2026-12-14.md`, and `1.0-release-signoff-dossier.md`.
- **PR #376** (`7abfdb59`, closes `#373`, refs `#377`, Neon + Carbon review/fix `00984627`): Pruned legacy out-of-scope modules, CLI subcommands, and tests from the Rust workspace (`-8,399/+146` lines), fixed macOS scratch-dir canonicalization in `upscaling_settings.rs`, and resolved `clippy::doc_lazy_continuation` in `crates/settings-codec/src/lib.rs`.

### Wave 12 — `R30` Notice Sync, Probe Cleanup & Roadmap Reconciliation (3/3 Merged)
- **PR #382** (`d017999e`, refs `#378`, Carbon): Synced `ROADMAP.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md` to post-Wave-11 `main` (`docs/code-map.md` still owed under `#378`).
- **PR #383** (`e594b217`, refs `#379`, Neon): Cleaned residual `cfg!`/test fixtures in `crates/copy` and `crates/saves`, recorded `save-relay` (`v1.0.0-rc.4`) in `licenses/NOTICE-linux.md` and `licenses/NOTICE-windows.md`, and pruned stale assertions in `crates/build/tests/linux_notices.rs`.
- **PR #381** (`48006dcc`, closes `#380`, Hydrogen): Retired obsolete probe scripts under `tools/probes/abi/` and updated active probe READMEs and validation guides.

### Wave 13 — Android `U13` Env Hardening, Launcher CLI Overrides & macOS Cache Wiring (2/2 Merged)
- **PR #388** (`ed88511d`, closes `#386`, `U13`/`M13`): Added `android_vulkan_upscaling_env` and `build_scrubbed_child_env` `MANAGED_UPSCALING_ENV_KEYS` scrubbing/validation in `crates/session/src/android_lifecycle.rs` (re-exported in `crates/session/src/lib.rs`), rejecting non-Android MetalFX keys and malformed Vulkan FSR values while keeping `RELINK_NO_UPDATE_CHECK=1` (`R11`) forced last.
- **PR #389** (`04cb304d`, closes `#387`, `U13`/`M16`): Wired launcher `U13` CLI upscaling overrides and tests (`crates/launcher`), wired macOS `metal_cache_dir` into the macOS session path, and scrubbed remaining `M17`/iOS TODO comments in `crates/launcher` and `crates/launcher-ui`.

### Wave 14 — Slint `U13` UI Bindings, Android Shader Cache Wiring & Non-Monolithic `#379` Scrub (2/2 Merged)
- **PR #392** (`439ad4ee`, closes `#390`, `U13`/`M13`): Wired `U13` upscaling mode, quality, sharpness, and frame-pacing bindings into the Slint launcher UI (`crates/launcher-ui/src/ui_bridge.rs`, `ui/{main,pages}.slint`) with headless UI test coverage (`crates/launcher-ui/tests/u13_upscaling_ui.rs`).
- **PR #393** (`2d0332e3`, closes `#391`, refs `#379`, `M18`): Wired Android `shader_cache_dir` in `crates/launcher/src/headless/session.rs` (plus `crates/launcher/tests/upscaling_settings.rs`) and finished the non-monolithic `#379` iOS/`M17` wording scrub across `crates/{build,contracts,copy,platform-support,saves}`.

### Wave 15 — Interactive Slint `U13` Controls & macOS MetalFX Env Hardening (2/2 Merged)
- **PR #396** (`0e9fb84a`, closes `#394`, `U13`/`M13`): Interactive `U13` upscaling & frame-pacing Slint controls (`SettingsPage` 5-button row, `MainWindow` callback forwarding, `UiIntent` + `LauncherUiController::dispatch_intent`/`bind`, and 3 headless Slint interactive tests).
- **PR #397** (`301f19b6`, closes `#395`, `U13`/`M13`/`M16`): macOS `U13` MetalFX env hardening (`macos_metalfx_upscaling_env`, `build_scrubbed_child_env` `MANAGED_UPSCALING_ENV_KEYS` scrubbing/validation, `R11` forced last, 4 unit tests) and Wave 14 sign-off docs sync.

### Wave 16 — Merged
- **Wave 16 (`#400`, `#401`)** (`ad55ff211ce75c0cca165f0cb2ab36924ccd00cf`).

### Wave 17 — All-Platform `save-relay` Auto-Discovery & Packaging (`#412` `4cc2c526`, `#413` `7201c788`, 2/2 Merged)
- **`#402` (Wave 17.2)**: Bumped `save-relay` to `fe0615c703a27c59b9ec7abd56fe958af761978a` (`v1.0.0-rc.4`, picking up `#844` Google Drive `headRevisionId` etag fix & `#842` Linux `/etc/hostname` hardening); added `discover_bundled_save_relay` (Linux/Windows/macOS), fail-closed `try_resolve_env_defaults` in `oot-launcher` and `oot-launcher-ui`, and Android `libsave_relay.so` lifecycle hooks (`on_pause`/`on_resume`/`on_destroy`) + `MobileRelaySyncStatus`.
- **`#403` (Wave 17.4)**: Adapted `iannitram/universal-libs` @ `b9766eba18fad132cf24f34225b66f62abd141dc` (`MIT`) pure-Rust modules into `crates/platform-support`: `android_driver_trial.rs`, `pad_choice.rs`, `macos_build_platform.rs` (license retained in `crates/platform-support/licenses/universal-libs-MIT.txt`).
- **`#404` (Wave 17.4)**: Ported `MagicBeanDev/Longshot` `linux_pressure.rs` (`/proc/meminfo` pressure monitor & hysteresis policy, commit `bda37021b27156a4d1815ca3be342aacd6788919`, PR `#4025`) and `linux_udmabuf.rs` 64 MiB container sysfs fallback (commit `2e9affb42c731a9af1195d33cd8ab6c92377382b`, PR `#4308`).
- **`#378` & `#379` (Wave 17.5)**: Synced `PEERS.md`, `docs/code-map.md`, `ROADMAP.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 18 — Peer Hardening, Apple Metal, Android ADPF/DriverFile, `R28` Contraband Scanner & `#378`/`#379` Closure (`#414` `0f89faa2`, `#420` `ba925612`, 2/2 Merged)
- **`#405`–`#407` (Neon track)**: `vk_readback_early`, `vk_rt_fetch`, and `deck_haptics` modules in `crates/platform-support` plus license notice sync.
- **`#408` (Wave 18.3, Helium)**: `linux_apu_memory.rs` (AMD APU unified-VRAM preflight accounting, `ProjectReLink`) and `release_tag.rs` (up-to-4-segment prerelease comparator & `R11` `RELINK_NO_UPDATE_CHECK=1` gate).
- **`#409` (Wave 18.3, Helium)**: `audio_knee.rs` (`HeyListen` bit-identical hard clamp `<= 100%` + monotonic `tanh` soft-saturation knee `> 100%`).
- **`#410` (Wave 18.4, Helium)**: Extended `apple_metal.rs` with pure-Rust MSL `rewrite_discard_late` (`nxnative`) and refused Metal binary pipeline archive invalidation planner (`ocarina`).
- **`#411` (Wave 18.4, Helium)**: `android_driver_file.rs` (ELF64 `ET_DYN` validator & collision-safe `.so` selector), `android_adpf.rs` (ADPF API tiers, CPU cluster affinity, `GameModeHint`, frame budget), and `no_game_data.rs` + `tests/repo_no_game_data.rs` (`R28`/`M10`).
- **Wave 18.5**: Synced `PEERS.md`, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 19 — Input Layout, Frame Pacing, Vulkan/Metal Policies & Packager Preflight Verifiers (Merged via PRs `#421` & `#422`)
- **`#415` & `#417` (Neon track)**: `pad_layout.rs` (`universal-libs` @ `b9766eba18fad132cf24f34225b66f62abd141dc` + `droidplay-core` @ `f73b0bbb65450b7c45ec4fe28cbc085d934960df`, MIT), `frame_pacing.rs` (`universal-libs`, MIT), and `vk_image_budget.rs` (`droidplay-core` @ `5dd44f1ac221c082858aab8dd2ffbd2646420a88`, MIT).
- **`#416` & `#418` (Helium track)**: `metal_rt_lossy.rs` (`RedSolos/ocarina` @ `af07b1df5bdb8aeff76c8bcfd816be4295d5e06f`, MIT), `metal_pin.rs` (`LNPANDY/NX2Apple` @ `90f2e6e22654aee88d3df09bcbcab86af4633dfd`, MIT), and `oot-package` preflight verifier wiring (`no_game_data`, Android ELF64 16 KiB `PT_LOAD`, macOS arm64 `LC_BUILD_VERSION`, plus `crates/package/tests/preflight_verifiers.rs`).
- **`#419` (Carbon review & closure)**: Tightened truncated Mach-O 64-bit fail-closed check in `crates/package/src/macos/mod.rs`; synced `licenses/NOTICE.txt`, `licenses/NOTICE-linux.md`, `licenses/NOTICE-windows.md`, `linux_notices.rs`, `windows_notices.rs`, `PEERS.md`, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 20 — GPU/CPU/Screen-Fit Classifiers, Android Screen/Fold/Extended Preflight & Metal View Cache (Merged via PR `#440`)
- **`#423` & `#424` (Neon track)**: `gpu_caps.rs` (`universal-libs` `v0.4.0` GPU facts & `#169` cooperative-matrix shape picker + `ProjectReLink` `81cd7fda540e3465b7228b7c5c29c3ee91744a35` AMD non-OOM `VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT` retry), `cpu_level.rs` (`x86-64-v1`/`v2`/`v3` & ARMv8.1 `atomics`), and `screen_fit.rs` (4-platform `1280x800` scaler, SteamOS `game_mode`, `sdl_video_driver_hint`, `fit_aspect_viewport`).
- **`#425` & `#426` (Helium track)**: `android_screen.rs` (600 dp orientation, 20–500 Hz refresh rate, `ANativeWindow_setFrameRate` gate), `android_fold.rs` (`FoldState` & hinge-safe `safe_game_viewport`), `metal_texview_cache.rs` (`RedSolos/ocarina` `bd3a19fdd8e214c75d4abe62822a2f0127d2f4df` secondary Metal view cache), and `plan_android_extended_vulkan_runtime` in `android_runtime.rs`.
- **`#427` (Carbon review & closure, PRs `#428`/`#429`, merged via PR `#440`)**: Fixed `VB_MAX` single-entry eviction & backward frame-reset handling in `metal_texview_cache.rs`, added dual ELF64 `ET_DYN` + 16 KiB `PT_LOAD` validation in `android_runtime.rs`, added non-finite scale guard in `screen_fit.rs`, and synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 21 — Display Runtime, Aspect, Envflag, Output Guard & Metal Shared-Page Guard (Merged via PRs `#441`, `#442`, `#448`)
- **`#430` & `#431` (Neon track)**: `display_runtime.rs` (`universal-libs` `92a97e4b`, `Debounce`, `DynamicResolution`, `natural_extent`, `needs_rebuild`), `aspect.rs` (`a5518d3b`, Hor+/Vert+, ortho, safe edges, letterbox, render size, safe region), `envflag.rs` (`f899d94a`, unified boolean env parser), and `crates/platform-support/tests/wave21_neon.rs`.
- **`#432` & `#433` (Helium track)**: `output_guard.rs` (`f8f06654`, `35cd7b49`, fail-closed git/game/data/synced-cloud/`RUNNER_TEMP` guard wired into `oot-package` with `crates/package/tests/output_guard_preflight.rs`), `metal_shared_page_guard.rs` (`RedSolos/ocarina` `453d6757`, PR `#2136`, two-phase 16 KiB shared-page dirty-pool tracker), and `crates/platform-support/tests/wave21_helium.rs`.
- **`#434` (Carbon review & closure)**: Reconciled `crates/platform-support/src/lib.rs` exports (keeping `#[cfg(target_os = "linux")]` on `linux_launch`), hardened `Debounce` (`saturating_add` + backward clock clamp), `DynamicResolution` (backward clock reset), `aspect` (non-finite `letterbox` / `f64` `render_size`), `output_guard` (Windows drive-root skip + `..` tail resolution + live `host_git` test), and `metal_shared_page_guard` (`checked_add` + single Phase-1 hash cache), and synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 22 — Android Placement/Perf/GameMode/ELF64 Proof, Toolchain Preflight & Metal Framegen Cadence (Merged via PRs `#441`, `#442`, `#448`)
- **`#435` & `#436` (Neon track)**: `android_placement.rs` (`universal-libs` `e2724c0d`, lineage `ACNH-Universal` `5d403cb8`, MIT), `android_perf_hint.rs` (`1a74d023`, lineage `b7cc8f74`, MIT), `android_game_mode.rs` (`0315d5f5`, lineage `b7cc8f74`, MIT), `android_proof.rs` (`universal-libs` `v0.4.0` `b9766eba`, MIT), `android_runtime.rs` wiring, and `crates/platform-support/tests/wave22_neon.rs`.
- **`#437` & `#438` (Helium track)**: `toolchain_check.rs` (`universal-libs` `f4e47bcb`, lineage `b7cc8f74`, MIT), `metal_framegen_cadence.rs` (`RedSolos/ocarina` `80d92a13`, cherry-picked from `342c94ed`, MIT), `oot_package::toolchain_preflight` (`crates/package/src/{lib,toolchain_preflight}.rs`, `crates/package/tests/toolchain_preflight.rs`), and `crates/platform-support/tests/wave22_helium.rs`.
- **`#439` (Carbon review & closure)**: Reconciled `crates/platform-support/src/lib.rs` exports (keeping `#[cfg(target_os = "linux")]` on `linux_launch`), hardened `android_proof::elf_load_align_ok` (reject non-power-of-two non-zero `p_align`), hardened `android_perf_hint` (finite/positive `session_target_ns` clamped to `i64::MAX`, non-finite `busy_share` guard + clamp in `pick_threads`, `saturating_add(1)` in `settle_threads`, backward-clock reset in `ThreadScan::rescan`), hardened `metal_framegen_cadence` (`saturating_add`/`saturating_sub` timestamps), added Windows `;` `PATH` regression test in `toolchain_check.rs`, carried `crates/build/src/relink_game.rs` `GameGenerationLock::drop` flock unlock race fix (`#421`), and synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 23 — Android GPU/DeviceTargets/Thermal, Vblank Pacing, Windows Timing & Compile Budget (Merged via PRs `#454` & `#455`)
- **`#443` & `#444` (Neon track)**: `android_gpu.rs` (`universal-libs` `e878a308`, MIT), `device_targets.rs` (`4bdfc1aa`, `potn-dev#384`, MIT), `android_thermal.rs` (`34c044be`, MIT), `android_runtime.rs` wiring, and `crates/platform-support/tests/wave23_neon.rs`.
- **`#445` & `#447` (Helium track)**: `vblank_pacing.rs` (`3b52cf8e`, MIT), `windows_timing.rs` (`37d70d33`, MIT), `compile_budget.rs` (`ac5ebddf`, MIT), `oot_build_probe::job_budget` (`crates/build/src/{job_budget,lib}.rs`, `crates/build/tests/compile_budget_probe.rs`), and `crates/platform-support/tests/wave23_helium.rs`.
- **`#446` (Carbon review & closure)**: Reconciled `crates/platform-support/src/lib.rs` exports (keeping `#[cfg(target_os = "linux")]` on `linux_launch`), parsed `/proc/meminfo` kB as `u64` then `usize::try_from(kb / 1024).unwrap_or(usize::MAX)` in `compile_budget.rs` & `job_budget.rs`, switched Windows keystore joining to `\` in `compile_budget.rs`, clamped `android_thermal.rs` `sample_parse` values to `i32::MIN..=i32::MAX` and reset `dyn_changed_ns` on backward clock in `decide`, added regression assertions, and synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 24 — Linux Bench, Input Script, Mach-O/App-Bundle Preflight, Build Version, Stage Stamp & FFI Header Audit (`#449`–`#453`, 2/2 Merged via PRs `#456` & `#462` `410736f6`)
- **`#449` & `#453` (Neon track)**: `linux_bench.rs` (`universal-libs` `ecf952f4`, MIT), `input_script.rs` (`d751b0db`, `56952383`, idea lineage `ACNH-Universal` `52a64238ebc8`, MIT), `macos_mach.rs`, `macos_app_bundle.rs`, and `oot_package::macos_bundle_preflight` (`ca0ab9e3`, `ea31294e`, `434b9378`, MIT), plus `crates/platform-support/tests/wave24_neon.rs` and `crates/package/tests/macos_bundle_preflight.rs`.
- **`#450` & `#451` (Helium track)**: `build_version.rs` + `oot_package::version_preflight` (`322aaaaa`, MIT), `stage_stamp.rs`, `ffi_header.rs`, & `oot_build_probe::abi_and_stage` (`c777a1ca`, `cd94661c`, `5b47dd61`, MIT), plus `crates/platform-support/tests/wave24_helium.rs`, `crates/package/tests/version_preflight.rs`, and `crates/build/tests/abi_and_stage_probe.rs`.
- **`#452` (Carbon review & closure, PR `#462` `410736f6`)**: Reconciled exports in `crates/platform-support/src/lib.rs`, `crates/package/src/lib.rs`, and `crates/build/src/lib.rs`; hardened `stage_stamp.rs` and `crates/build/src/abi_and_stage.rs` with `AtomicU64` monotonic `.tmp` uniqueness and trailing-dot rejection (with 32x loop regression tests); added explicit `size < 24` dylib command guard and missing-NUL / `sizeofcmds` truncation regression tests in `macos_mach.rs`; synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 25 — CLI Scanner, 4-Platform Game Root, Linkage Preflight & SPDX Licence Collector (`#457`–`#461`, 2/2 Merged via PR `#463` `6faf91f7` & PR `#464` `ba122ad6`)
- **`#457` & `#458` (Neon track)**: `cli_scanner.rs` (`universal-libs` `11d8efa9`, `3b0157b6`, MIT), `game_root.rs` (`58d6295c`, MIT, 4-platform 1.0 scope), and `crates/platform-support/tests/wave25_neon.rs`.
- **`#459` & `#460` (Helium track)**: `player_assemble.rs` (`34a0e686`, `7b3a12fa`, `6667a5b6`, MIT) + `oot_package::linkage_preflight`, `spdx_licences.rs` (`9865fbaf`, MIT) + `oot_package::licence_preflight`, and `crates/platform-support/tests/wave25_helium.rs` / `crates/package/tests/{linkage_preflight,licence_preflight}.rs`.
- **`#461` (Carbon review & closure, PR `#464` `ba122ad6`)**: Reconciled exports in `crates/{platform-support,package}/src/lib.rs`; fixed `DT_RUNPATH` precedence over `DT_RPATH` and PE `SizeOfOptionalHeader`/file-backed RVA span clamping in `player_assemble.rs`; removed redundant lookup branch/import in `linkage_preflight.rs`; obfuscated synthetic test emails via `concat!` (`M10`); synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 26 — Streaming SHA-256/`fsutil`, Atomic I/O & Fleet Ledger, Dir Links, Run Logs, Staged Backups & Pinned Build Tools (`#465`–`#469`, 2/2 Merged via PR `#470` `fbf50372` & PR `#471` `d552397e`)
- **`#465` & `#468` (Neon track)**: `fsutil.rs` (`universal-libs` `0d88f99d`, MIT), `atomic_io.rs` (`aa61feb0`, `craft-libs` `f3327e14`, MIT), `dir_link.rs` (`90cb2aa6`, MIT), and `crates/platform-support/tests/wave26_neon.rs`.
- **`#466` & `#467` (Helium track)**: `run_logs.rs` (`2b18fc6c`, `67d1856a`, MIT) + `crates/platform-support/tests/wave26_panic_hook.rs`, `staged_backup.rs` (`73bd1838`, MIT), `buildtools_pins.rs` & `oot_build_probe::pinned_tools` (`cc2b9fe0`, MIT), and `crates/platform-support/tests/wave26_helium.rs` / `crates/build/tests/pinned_tools_probe.rs`.
- **`#469` (Carbon review & closure)**: Reconciled exports in `crates/{platform-support,build}/src/lib.rs`; added Unix `(dev, ino)` hard-link identity check in `fsutil::copy_and_sha256` before truncating (with regression test in `wave26_neon.rs`) and cross-OS Windows/Unix fake-tool harness in `pinned_tools_probe.rs`; synced `PEERS.md`, `licenses/NOTICE*`, notice tests, `ROADMAP.md`, `docs/code-map.md`, `handoff.md`, and `docs/validation/1.0-release-signoff-dossier.md`.

### Wave 27 — Cross-OS App Dirs, INI Settings Store, 8-Device Profiles, Bug Report ZIP & Binary VDF Compat (`#472`–`#476`, Wave 27A Merged via PR `#477` `5d5b0764` + Wave 27B)
- **`#472` & `#473` (Neon track, PR `#477`)**: `app_dirs.rs` (`universal-libs` `58d6295c`, `c3d3763b`, `6667a5b6`, MIT), `settings_store.rs` (`e918628f`, `8493996a`, `380cfc96`, `b4017255`, MIT), and `crates/platform-support/tests/wave27_neon.rs`.
- **`#475` & `#474` (Helium track, PR `#477`)**: `device_profile.rs` (`b4f4adfa`, `5c07e574`, `6667a5b6`, `potn-dev#384`, MIT), `bug_report_zip.rs` (`b91bf2fb`, `f64fef1a`, MIT), `crates/steam/src/vdf_compat.rs` (`bc0287ef`, `1ad006f5`, `333e784f`, `b4017255`, MIT), `crates/platform-support/tests/wave27_helium.rs`, and `crates/steam/tests/wave27_vdf_compat.rs`.
- **`#476` (Carbon review & reconciliation)**: Single-stat `read_file` & stricter key/value validation in `settings_store.rs`, checked integer conversions (`u16`/`u32`/`usize`) & `\`/`/` Windows home redaction in `bug_report_zip.rs`, expanded regression tests (119/119 workspace tests passing; host, Windows, and Android clippy `-D warnings` clean), canonical `lib.rs` reconciliation (83 modules in `oot-platform-support`), and `R30` notices/docs sync.

## 2. Remaining Open Issues & Gates
- **`#292` & `#377`** — Owner `workflow`-scoped push to apply the verified `.github/workflows/{linux-probes,build-linux-package}.yml` patches (`#292` items 1 & 4, plus `test_run_android_compiler.py`) and retire obsolete workflow files/legs (`#377`).
- **`#198`** — `U12: Prove or bound Android compiler execution inside the application sandbox` (physical SM-X840 rerun of hardened `:compiler` APK still owed).
- **`#169`** — `SteamOS/RADV: Investigate software cooperative-matrix fallback and AMD iGPU GPU frame-time bottlenecks` (quiet-host per-pass profiling owed).
- **`#159`** — `SteamOS: Fairy illumination strobes during the first Z13 runtime session` (Wayland-native quiet-host capture, fix & visual recheck owed).
- **`#109`** — `U01/G1: Prepare and run the pinned base benchmark` (`needs-owner-device`).
- **Owner Release Gates (All OPEN, 5-device 1.0 scope)** — `M15` (Windows 11 / RTX 3090 Ti), `M16` (Apple Silicon macOS), `M18` (Android SM-X840), `R30` (5-device live `save-relay` round trips + `licenses/NOTICE.txt` sign-off), and `SPEC.md` approval.

> **Verification Distinction:** All Waves 2–27 software and CI work is verified exclusively against authored fixtures, fake toolchains, fake runtimes, and static/CI checks. Physical owner-device acceptance remains **OPEN** for all 5 target devices.

## 3. Immediate Owner Sign-Off Steps
1. **Push the combined `.github/workflows/` bundle** with a `workflow`-scoped GitHub token (`#292` items 1 & 4 + `#377` obsolete workflow cleanup), confirming `Rust checks`, `Rust checks (Apple)` (note `R24`), `Linux probes`, and `Linux application package CI` are green on `main`.
2. **Execute the 5-device physical owner-device checklist** in [`docs/validation/1.0-release-signoff-dossier.md`](docs/validation/1.0-release-signoff-dossier.md) (`M15`, `M16`, `M18` & `#198`, `#159`, `#169`, `#109`, and live `save-relay` `R30` 5-device round trips).
3. **Update `save-relay` as needed** via `tools/update-save-relay.sh [<commit-sha>]` (see `docs/code-map.md` § `save-relay Integration & Easy-Update Guide`).
4. **Sign off `licenses/NOTICE.txt` (`R30`) and `SPEC.md`** before tagging `1.0`.
