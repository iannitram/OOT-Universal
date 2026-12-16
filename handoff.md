# OOT-Universal 1.0 Handoff

**Last updated:** 2026-12-16  
**Baseline `main`:** `ae92872c2eb73785faeea69feaf2256fb788dae7`

## 1. Completed & Merged on `main`

### Prior Baseline (2026-12-15)
- **PR #324**, **PR #327**, **PR #328**
- **PR #330** (`af765f836ecfe09b686b79fb2f82da1d8493492f`, closes `#316`): `droidplay-core` SPIR-V shuffle-XOR pass and Adreno 830 layer-scratch predicate.
- **PR #331** (`95678d5aefaae51c544c06d969f40fdeb9861328`, closes `#310`): `Sacrappy/HeyListen` `/dev/udmabuf` preflight and session failure hints.
- Closed 18 already-satisfied `[in-progress]` issues (`#197`, `#203`, `#204`, `#211`, `#213`, `#220`, `#221`, `#226`, `#228`, `#230`, `#234`, `#245`, `#254`, `#256`, `#258`, `#260`, `#266`, `#268`).

### Wave 2 — Linux / SteamOS Desktop & Handheld Completion (5/5 Merged)
- **PR #325** (`d022b1f9d2abbffe48376d9dc7504594de9ac8f5`, closes `#315`): Apple `.mobileprovision` parser & 7-day renewal classifier (`NX2Apple`), `xcodebuild`/`codesign`/`devicectl` signing classifier & 3-step retry planner, and Metal flags/cache-key/`.app` bundle verifier (`nxnative`). 7/7 CI green + Dual Carbon PASS.
- **PR #332** (`b2bf7bbca6e809250de6da4abe3efdd5c5ed64c7`, refs `#292`): `docs/code-map.md` reconciliation for `oot_saves::prune_backups` (`R14`), `oot_saves::run_after_verified_backup` (`M19`), and `oot-install uninstall --purge-builds`. 6/6 CI green + Dual Carbon PASS.
- **PR #333** (`eeac54fb00025700dd27c25240f9f2602ec87003`): `oot-launcher` headless wiring for `ProductionSetupService`, `--synthetic-setup`, `--nup`/`--source` aliases, `--prepare-shaders` (`RuntimeShaderPrepHook`), `--import-legacy-saves` (`LinuxSaveLayout::import_legacy_saves`), `AppEffect::Saves` (`BackupSlot`, `RestoreBackup`, `RetrySync`, `ExitToContinue`), and Windows NTFS retry hardening in `options_ini::apply_file`. 9/9 CI green + Dual Carbon PASS.
- **PR #334** (`1bf58a368caea850a7ab79e575763acead2e1b85`): `oot-launcher-ui` Slint GUI wiring for `--game-mode`/`SteamDeck=1` direct `Continue` routing, `AppEffect::{Session,Saves,Steam,StartSetup}`, startup `run_legacy_save_import`, `--synthetic-setup` precedence, and `GamepadPoller` pause/drain/resume during gameplay. 6/6 CI green + Dual Carbon PASS.
- **PR #329** (`bb7d8cd98d0d15cabd3d4f1df5b08a01704646e1`, refs `#292`): `licenses/NOTICE.txt` and `crates/build/tests/linux_notices.rs` embedding verbatim root GNU GPL-3.0, intact SIL OFL 1.1, full `oot-launcher-ui` (`Slint`/`gilrs`/`winit`/`ICU`) dependency closure, and `RedTunic`/`HeyListen`/`BananaNative`/`droidplay-core`/`NX2Apple`/`nxnative` provenance notices. 11/11 CI green + Dual Carbon PASS.

### Wave 3 — Windows x86_64 Session, Launcher & Packaging (Merged)
- **PR #338** (`7e3511d5b47c2bf81b9d95d5fa8604d9f0d8a94c`, closes `#335`, delivers `#336` `U08`/`U09`): `oot_session::windows_lifecycle` (`WindowsSessionLayout`, `run_windows_continue`, `classify_windows_exit`), Steam Fossilize Vulkan launch-environment sanitization (`oot_platform_support::windows_fossilize`), and Windows `oot-launcher` / `oot-launcher-ui` `Continue`, `Saves`, and `SettingsStore::WindowsLocalAppData` wiring with `M10` path redaction. 7/7 CI green + Dual Carbon PASS.
- **PR #337** (`48947db5bd34ded6b71982997bacc46136017d3b`, closes `#336`, delivers `#335` `U10`/`M19`): `oot_package::windows` deterministic Windows release-directory packager (`oot-universal.windows-app.v1`), `WindowsReleaseAllowlist` + SHA-256 + `EMBEDDED_NOTICE` verifier, zero-privilege `<install_root>/current/` swap installer, `oot_saves::run_after_verified_backup` save-backup-gated updater/rollback (`M19`), save/settings-preserving uninstaller (`--purge-builds`), and `oot-install` `*-windows` CLI subcommands. 7/7 CI green + Dual Carbon PASS.

## 2. Current U04 Windows Builds Stack (Pushed, Awaiting CI Gate & Merge)
- **PR #342 (`u04/windows-build-orchestration`, closes `#339`)**:
  - Cross-platform process-group / Windows Job-Object worker (`worker.rs`), Windows `RX_CPM` git-SHA header provisioning (`prepare_cpm.rs`), `probe_windows_toolchain` (`llvm-mingw`/Clang 22+, Python 3 modules, `RX_CPM` headers, non-Linux FFmpeg prefix, AVX2, free disk), pure-Rust `PE32+` `x86_64` `.exe`/`.dll` verifier (`validate_windows_pe`), game-free `relink_vk.dll` builder, and `build_windows_relink_game` (`relink-game.exe`, `relink_vk.dll`, `image.bin`, allowlisted sidecars, `RELINK_VK_PREBUILT_OFF=1`, `RELINK_NGX_SDK` unset, C10 receipts, C11 retention).
  - **Status:** CI fixes pushed (`worker.rs` verbatim prefix strip in Windows `TempDir::new()` and hermetic fake `df` in `tests/windows_toolchain.rs`). Awaiting hosted CI green, Dual Independent Carbon Review, and squash-merge.
- **PR #343 (`u04/windows-notices-allowlist-exe`, closes `#340`)**:
  - File-level Windows build & application binary licence census (`licenses/NOTICE-windows.md`, `licenses/NOTICE.txt` Section 14, `crates/package/tests/windows_notices.rs`), `WindowsReleaseAllowlist` `R28`/`M10` rejection of `relink-game.exe`/`relink.exe`/`image.bin`, and fail-closed `resolve_windows_game_executable` (`relink-game.exe` -> `bin/relink-game.exe` -> `relink.exe`) wired into `oot-launcher` and `oot-launcher-ui`.
  - **Status:** Synced `licenses/NOTICE.txt` and escaped NUL byte fix in `tests/windows_desktop.rs` pushed. Awaiting hosted CI green, Dual Independent Carbon Review, and squash-merge.
- **Branch `u04/windows-setup-and-maps` (implements `#341`)**:
  - End-to-end Windows `ProductionSetupService` & `RuntimeShaderPrepHook` (`crates/launcher/src/services/setup_production_windows.rs`, `services/mod.rs`, `headless.rs`, `crates/launcher/tests/setup_production_windows.rs`) plus `ROADMAP.md`, `docs/code-map.md`, and `handoff.md` reconciliation.
  - **Status:** Pushed on `u04/windows-setup-and-maps`. Once PR `#342` and PR `#343` are squash-merged into `main`, open the `#341` PR against `main`, gate on hosted CI + Dual Independent Carbon Review, and squash-merge.

## 3. Remaining Open Issues (5 post-`#339`/`#340`/`#341`)
- `#292` — `chore(ci,session,package): close Completeness Critic Round 1 CI, backup retention, installer, and NOTICE gaps`
  - Items 2 & 3 (`oot-session` R14 pruning, `oot-package` M19 save-backup gate & `--purge-builds`, and `licenses/NOTICE.txt` closure) are complete on `main` (`#306`, `#332`, `#329`).
  - Remaining: items 1 & 4 updating `.github/workflows/linux-probes.yml` (wire `test_quiet_host_gate.py`, `test_extract_shot_luma.py`, `test_capture_doc_provenance.py`) and `.github/workflows/build-linux-package.yml` (clean-env installed-binary smoke check); requires pushing with a token carrying GitHub `workflow` OAuth scope.
- `#198` — `U12: Prove or bound Android compiler execution inside the application sandbox` (physical SM-X840 rerun of hardened `:compiler` APK still owed)
- `#169` — `SteamOS/RADV: Investigate software cooperative-matrix fallback and AMD iGPU GPU frame-time bottlenecks`
- `#159` — `SteamOS: Fairy illumination strobes during the first Z13 runtime session`
- `#109` — `U01/G1: Prepare and run the pinned base benchmark` (`needs-owner-device`)

## 4. Next Dev Round — Where to Pick Up
1. **Finish Merging the U04 Windows Builds Stack (`#342`, `#343`, `#341`):**
   - Verify 100% hosted CI green on PR `#342` and PR `#343`, post Dual Independent Carbon Reviews bound to their exact 40-hex head SHAs, and squash-merge both onto `main`.
   - Open the `#341` PR from `u04/windows-setup-and-maps` against updated `main`, gate on 100% hosted CI green, post Dual Independent Carbon Review, and squash-merge.
2. **Wave 3 — Windows x86_64 Owner-Device Gate (`M15`, `needs-owner-device`):**
   - Physical Windows 11 / RTX 3090 Ti owner-copy NUP import/extraction, real `relink-game.exe`/`relink_vk.dll` compile via `ProductionSetupService`, Steam Fossilize coexistence check, installed-app update/rollback verification, and 1-hour controller play session.
3. **Wave 4 — macOS & iOS/iPadOS ARM64 (`U04`, `U07`, `U11`, `M16`, `M17`):**
   - Wire merged `#325` Apple provisioning, signing retry, and Metal helpers into macOS `.app` bundle / iOS sideload build & packaging orchestration, Metal backend (`U07`), and macOS/iOS launcher flows (`M16`/`M17` physical Apple Silicon & iPhone/iPad checks remain `needs-owner-device`).
4. **Wave 5 — Android ARM64 (`U04`, `U06`, `U12` / `#198`, `M18`):**
   - Wire merged `#327` (`BananaNative` SAF planner, 5-tier controller ordering, thread names) and `#330` (`droidplay-core` Qualcomm SPIR-V shuffle-XOR & Adreno 830 layer-scratch workarounds) into Android local build orchestration, APK packaging, and Vulkan runtime pipeline, plus `#198` physical SM-X840 verification (`needs-owner-device`).
5. **Wave 6 — Shared 1.0 Polish & Final Dossier (`U00`, `U01`, `U03`, `U05`, `U06`, `U08`, `U13`, `U14`):**
   - Close `#292` workflow items 1 & 4 with a `workflow`-scoped token, provision live `save-relay` (`D12`/`D13`), integrate upscaling hooks (`U13`), obtain owner `R30` sign-off on `licenses/NOTICE.txt`, and assemble the **1.0 Release & Physical-Device Sign-Off Dossier**.
