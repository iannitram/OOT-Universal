# Windows 11 `x64` Real Build, Shader Pre-Warm & RTX 3090 Ti Boot Validation (2026-12-21)

- **Date:** 2026-12-21
- **Platform / OS:** Windows 11 `x86_64` (`x86_64-pc-windows-msvc`)
- **Hardware Class:** Intel Core i7-13700K, 32 GiB RAM, NVIDIA GeForce RTX 3090 Ti (`Vulkan 1.4`)
- **Pinned Base:** `pixl27/ProjectReLink` `v0.7.9.2` (`16cba0845075868d211c63674156fa37401d852e`)
- **Pinned Save Relay:** `iannitram/save-relay` `v1.0.0-rc.4` (`fe0615c703a27c59b9ec7abd56fe958af761978a`, built-in `features = ["http", "keyring"]`)
- **Launcher Version Tested:** `oot-universal.windows-app.v1` `1.0.0` -> `1.0.1` -> `1.0.2` -> `1.0.3` (side-by-side update via `oot-install`)

> **Privacy / `M10` Note:** All host paths, user directories, dump filenames, machine names, and game-derived file digests are intentionally omitted. Only tool versions, structural sizes, capabilities, and pass/fail outcomes are recorded.

## 1. Windows Toolchain Provisioning (`windows_provision.rs`)
- Provisioned all 5 SHA-256-pinned `v0.7.9.2` builder-part archives (`llvm-mingw`, embedded `python`, `cpm` headers + Windows FFmpeg, `third_party` runtime assets including `SDL2.dll`, `SDL3.dll`, `amd_fidelityfx_vk.dll`, `vcrt/*.dll`, and `work_profile` PGO profiles).
- Verified `.provisioned.v1` marker written cleanly under managed `%LOCALAPPDATA%\OOT-Universal\toolchain\`.

## 2. Real Full-PGO Game Build & Publication (`oot-universal.exe --headless --production-setup`)
- Owner `.nup` accepted (`0400486024DEC000`, `v131072`, build `e0f3ccfa`) and extracted (`186,589` RomFS files).
- Re-running setup reused the already-verified extracted copy (`verify_extracted_copy_cancellable`) and persistent `--work` cache (`lift_kept` + `631` cached `.o` files in `objcache`).
- Initial clean compile telemetry from `build_times.json`: `628` compiled / `630` modules in `837.1 s` (`total_seconds: 974.0 s`).
- Published C10 keyed generation (`generation-*`) verified cleanly (`artifact.manifest` + `artifact.key`):
  - `relink-game.exe`: `478,800,384` bytes (~456.6 MiB) — required raising `MAX_RELINK_EXE_BYTES` above `256 MiB` (`4 GiB`).
  - `relink_shaders.bin`: `539,080,716` bytes (~514.1 MiB) — required raising `MAX_SIDECAR_BYTES` above `512 MiB` (`2 GiB`).
  - `relink_vk.dll`: `8,384,512` bytes (~8.0 MiB).
  - `image.bin`: `100,794,368` bytes (~96.1 MiB).
  - `relink_pipeline_states_shipped.bin`: `6,645,420` bytes; `relink_computes_shipped.bin`: `19,248` bytes; `teleport_places.bin`: `24,328` bytes.
  - All sidecars (`SDL2.dll`, `SDL3.dll`, `amd_fidelityfx_vk.dll`, `LICENSE-FidelityFX.txt`, `vcrt/*.dll`, `relink_exefs_mods.txt`, `language.txt`) and tolerated directories (`romfs/`, `mods/`, `prompts/`, `wheel/`, `.relink_exefs/`) passed verification.

## 3. Shader Preparation (`--prepare-shaders`) on RTX 3090 Ti
- Exit code `0` (`@@done shaders`) in `8m52s`.
- `38,809` shader programs prepared (`46,584` new, `10,328` stage libraries, `10,328` compute variants) in `250.4 s`.
- `12,586` shipped pipeline states processed (`12,432` noted) in `2.4 s`.
- `8,520 / 8,520` noted pipelines warmed in the NVIDIA driver cache in `153.7 s`.
- `2,406 / 2,406` shipped compute programs precompiled (`5,030` compute pipelines).
- `4,631` predicted pipelines built.
- Confirmed `relink_programs.bin` (~6.53 GiB) and `relink_programs.idx` (~1.02 MiB) are written beside the executable at runtime; added `relink_programs.idx` and related runtime-only non-executable files to `WINDOWS_RUNTIME_ONLY_FILES`.

## 4. Live Boot, Frame Render & Launcher Verification
- **Live game smoke test (`relink-game.exe`, 20 s):**
  - `GAME_ALIVE_AFTER_20S=True`, working set `4,629.1 MiB`.
  - Rendered `539` frames cleanly (`RX_VK_FRAME_LOG`, `540` CSV lines including header).
  - Renderer capabilities logged: `NVIDIA GeForce RTX 3090 Ti, Vulkan 1.4`, mesh shaders yes, host memory import yes, pipeline libraries yes, `NVIDIA Reflex` (`VK_NV_low_latency2`) available, `AMD FSR 3.1.4` available (`13 ms` init), `1280x720` mailbox swapchain (`4` images), guest memory imported in place (`alignment 4096`), PCIe link `23.9 GB/s` to VRAM / `12.3 GB/s` from VRAM, `46,590` program keys loaded.
  - Clean window shutdown (`display: window closed, exiting`).
- **Zero-flag auto-discovery (before shader prep & after shader prep + live play):**
  - `oot-universal.exe --headless --print-state` (no path flags) exited `0` with `page=Continue`, `generation_verified=true`, `continue_card.can_continue=true`.
- **Built-in `save-relay` status check:**
  - `oot-universal.exe --headless --relay-status` exited `0` reporting `relay.provider=Nextcloud`, `relay.status=Configured` (zero external `save-relay.exe`).
- **Desktop GUI smoke test (`oot-launcher-ui.exe`):**
  - `GUI_ALIVE_AFTER_5S=True` and clean window close.
- **Side-by-side launcher update (`oot-install`):**
  - Verified sequential updates `1.0.0` -> `1.0.1` -> `1.0.2` -> `1.0.3` with `active_verified: true`.

## 5. Still Owed Under `M15`
- Local Steam shortcut registration + Steam Fossilize coexistence check (`oot-steam`).
- `oot-install rollback-windows` save-preservation check after a real save file exists.
- Full 1-hour physical controller play session (including live controller plug/unplug prompt hot-swap across Xbox/PlayStation/Nintendo pads) and multi-device `save-relay` sync round trips across the 4 active 1.0 devices.

## 6. Adaptive Controller Button Prompts Rebuild & Launcher `1.0.5` (2026-12-26)
- **Embedded ProjectReLink patch series:** Exported LF-only `crates/build/patches/0001-adaptive-controller-prompts.patch` + `patches.manifest` (`oot-relink-patches.v1`, 13 files, `gpu/vk/vk_api.h` untouched to preserve shader-cache compatibility) and verified `stage_relink_source` applies it cleanly against the pinned commit.
- **Launcher updates (`1.0.3` -> `1.0.4` -> `1.0.5`):**
  - `1.0.4`: Added `ControllerPromptFamily` / `classify_controller_family` (`oot-platform-support`), `ButtonPromptsMode` (`Auto` default, `Nintendo`, `Xbox`, `PlayStation`) across `oot-contracts`, `oot-settings-codec`, `oot-launcher` (`--button-prompts`, `settings.button_prompts`), and `oot-launcher-ui` (`SettingsPage` toggle).
  - `1.0.5`: Live boot caught `relink_pipelines_warm.txt.stuck` written during driver warm-up timeout handling; expanded `WINDOWS_RUNTIME_ONLY_FILES` to allowlist `relink_pipelines_warm.txt.stuck`, `relink_exefs_mods_told.txt`, and transient `.tmp` staging files for allowlisted runtime/mutable sidecars (`oot-install status-windows` reports `active_verified: true`).
- **Patched full-PGO rebuild & shader-cache reuse:**
  - `oot-universal.exe --headless --auto-setup --production-setup --grant-toolchain-consent` succeeded (`setup=Ready`, `generation_verified=true`, `relink-game.exe` `478,807,040` bytes, `relink_vk.dll` `8,386,560` bytes, all 5 prompt assets present: `keytex.bin`, `ocarina.bin`, `playstation.otf`, `xbox.otf`, `prompts.txt`).
  - Migrated `relink_programs.bin` (`7,006,781,005` bytes) + `relink_programs.idx` (`1,072,096` bytes) into the new generation: `--prepare-shaders` kept all `46,590` program keys (`38,809` programs prepared with `0 new` in `10.8 s`, `8,520 / 8,520` driver-cache pipelines warmed in `143.1 s`, `5,030` compute pipelines precompiled, total `193.6 s`, exit code `0`).
- **Live RTX 3090 Ti boot verification:**
  - Initial 25 s boot: `GAME_ALIVE_AFTER_25S=True`, `4,970.8 MiB` WS, `623` frames rendered, clean window shutdown.
  - Follow-up 25 s boot with `RX_VK_WARM=0` and `button_prompts=3`: `GAME_ALIVE_AFTER_25S=True`, `3,392.8 MiB` WS, `581` frames rendered, Vulkan 1.4 / FSR 3.1.4 active, clean shutdown.
  - Zero-flag `oot-universal.exe --headless --print-state` returned `page=Continue`, `generation_verified=true`, `settings.button_prompts=auto`, `continue_card.can_continue=true` both before and after live runs (including with `relink_pipelines_warm.txt.stuck` present).

## 7. End-to-End Windows Beta Test & Fixes (`1.0.6` -> `1.0.7`, 2026-12-27)
- **Beta test matrix executed against installed launcher `1.0.6` / `1.0.7` and `generation-fdf9945dc149b1b6`:**
  - **Continue session (`--headless --continue --print-state`):** Nextcloud pre-launch pull → `relink-game.exe` launched with `button_prompts=3` (`relink_options.ini`), `HOS_FPS_CAP=0`, `RELINK_NO_UPDATE_CHECK=1` → booted through Opus audio, NVN window (`2560x1440`), movie decode, and generated `prompts/cache/External.xbox.bfotf.zs` (`14,578` bytes) with `prompts:` auto-detection logs for dialog font, HUD cross, and ocarina notes → clean shutdown → Nextcloud post-exit push (`session_report.exit=Clean`, `session_report.sync_status=Synced`) → post-session `generation_verified=true`.
  - **Side-by-side rollback & reinstall (`oot-install`):** `rollback-windows` (`1.0.6` -> `1.0.5`) and `install-windows` (`1.0.6`, `1.0.7`) verified `active_verified: true` with `saves/` and `generations/` intact.
  - **Bug-report archive (`--bug-report`):** Generated ZIP inspected (`PRIVACY_LEAKS=0`).
- **Bugs caught & fixed (`1.0.7`):**
  1. **Host `settings.json` persistence on Windows/Linux (`crates/launcher/src/headless/setup.rs`):** `init_settings_service` previously returned `Ok(None)` when `--settings-path` / `--config-home` were omitted on Windows and Linux, preventing GUI and CLI settings changes from persisting. Fixed to resolve `SettingsStore::default_for_host()` whenever `config.allow_host_autodiscover()` is `true` (preserving hermetic test isolation under `OOT_NO_HOST_AUTODISCOVER=1`). Verified live via `--button-prompts playstation` -> `%LOCALAPPDATA%\OOT-Universal\settings.json` written and `--button-prompts auto` -> `"button_prompts"` omitted.
  2. **Duplicate generation verification on GUI delegation (`crates/launcher/src/main.rs`):** Moved `try_delegate_to_sibling_gui` ahead of `try_resolve_env_defaults` so zero-flag desktop launches delegate immediately to `oot-launcher-ui.exe` instead of verifying the 186,589-file generation twice (`UI_DELEGATED_ALIVE=True`, `STDERR_BYTES=0`).
