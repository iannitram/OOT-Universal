# SteamOS / Linux x86_64 Validation & Benchmark Report (RADV STRIX_HALO) — 2026-12-30

Refs #109, Refs #159, Refs #169

> All paths, identities, host names, external volume names, and game-derived material in this report are redacted per `R28` and `M10`. No game files, keys, credentials, or raw captures are stored in the repository.

## 1. Environment & Hardware

- **OS:** SteamOS (`x86_64`, `glibc 2.43`)
- **Kernel:** `7.2.15-valve-stable3.9-3-1-neptune-72-g113d0e79f3b2`
- **APU / GPU:** AMD Ryzen AI MAX+ 395 (16 cores / 32 threads, 58 GiB RAM, 18.67 GiB VRAM + 37.33 GiB GTT Vulkan heaps), AMD Radeon 8060S Graphics (`RADV STRIX_HALO`, `INTEGRATED_GPU`)
- **Graphics Stack:** Mesa `26.2.0-devel (git-794b26a23d)`, Vulkan `1.4.350`, native Wayland (`1920x1080`, 4 swapchain images, `mailbox`), `/dev/udmabuf` (`size_limit_mb=64`)
- **Cooperative Matrix & Memory Policy:** `VK_KHR_cooperative_matrix` present without `16x8x16 f16` -> software MMA active with patch `0002` TAAU stand-in (`fd029a317a9a4b94,9dc98871eb7fc101`). Guest memory imported in place (`RX_VK_MIRROR=0`, measured `137–156 GB/s` to VRAM, `107–119 GB/s` from VRAM); patch `0002` `radv_igpu` (`RX_VK_WAIT_GPU=0`) and `direct_ssbo_at` UI snapshotting active.
- **Build Environment:** Rust `1.100.0` (Cargo workspace built in Arch `base-devel` container); pinned `ProjectReLink` `16cba0845075868d211c63674156fa37401d852e` built inside user Flatpak `org.freedesktop.Sdk//26.08` + `org.freedesktop.Sdk.Extension.llvm22//26.08` (`clang 22.1.8`, `LLD 22.1.8`, `SDL2 2.32.74`, FFmpeg 62/60/6/9, isolated Python `3.14.10` venv)
- **Baseline HEAD:** `6f81d02a02b81895ac0c820e39f758bb87eb4fa2`

## 2. Launcher `1.0.8` Packaging, Install & On-Device Provisioning Fix

1. **Preflight & `1.0.8` Release Verification:** `cargo test --locked -p oot-platform-support --test repo_no_game_data` passed (`1 passed`); all 4 release binaries (`oot-launcher`, `oot-launcher-ui`, `oot-package`, `oot-steam`) compiled cleanly (`ldd` 0 missing host libs); `oot-install verify-readiness --require-current-notice`, `oot-install verify`, and `verify_linux_release_manifest.py` passed (`R28`/`M10` clean); side-by-side install verified (`active_version: 1.0.8`, `desktop_entry_present: true`).
2. **Flatpak SDK Online `pip install` Fix (`crates/build/src/provision.rs`):** On real SteamOS (`Flatpak 1.18.4`), `org.freedesktop.Sdk//26.08` does not grant network access by default, causing `InstallPythonPackages` (when `wheel_dir` is `None`) to fail DNS resolution (`Temporary failure in name resolution`). Updated `plan_provisioning` to pass `--share=network` explicitly for online Flatpak SDK `pip install` while keeping `--unshare=network` for `CreatePythonVenv` and offline `wheel_dir` installs, covered by `crates/build/tests/provision.rs`.
3. **Launcher Settings & Built-In `save-relay`:**
   - Configured `--upscaler-mode fsr-vulkan --frame-pacing auto --button-prompts auto --stereo-mode off --sbs-video-swap on` (`settings.json` schema v2 verified).
   - Verified built-in Google Drive `save-relay` authentication and clean pull cycle (`relay.provider=Google Drive`, `relay.status=Configured`, `session_report.exit=Clean`, `sync_status=Synced`, `0` remote `oot-universal` slots present, `0` cloud mutations).
   - Verified Slint desktop GUI (`oot-universal` -> `oot-launcher-ui`) runs cleanly on native Wayland with `0` bytes of stderr.
   - Steam shortcut registration was intentionally skipped for this test run (`oot-steam status` confirmed `absent`, Steam running, untouched).

## 3. Native Game Build (`--jobs 8`) & Warm Shader Cache

- **Staged Patch Series (`patches-linux.manifest`):** Verified all `patch`, `before`, and `after` SHA-256 digests for `0000-relink-linux-portability.patch`, `0001-adaptive-controller-prompts.patch`, and `0002-radv-igpu-visual-and-taau-fixes.patch`.
- **Full Native Build:** Built from owner `v131072` `.nup` dump at `--jobs 8` (`--unshare=network`, `RELINK_KEEP_BUILD_FILES=1` retained outside repo):
  - **Total duration:** `16m 06s` (`14m 34s` compile, `0` failed)
  - **Translation:** `100.0000%` of `17,646,456` instructions (`294,523` functions, `0` unresolved non-weak imports)
  - **Generated Artifacts (outside repo):** `relink` (`473 MiB`), `relink_vk.so` (`20 MiB`), `image.bin` (`97 MiB`), `relink_shaders.bin` (`515 MiB`); `ldd` passed with `0` missing libraries (`relink_vk.so` `DT_NEEDED` limited to `libm.so.6`, `libc.so.6`, `ld-linux-x86-64.so.2`); `oot-universal --headless --verified --runtime ... --print-state` reported `generation_verified=true`.
- **Shader Pre-Warm (`--prepare-shaders`):** Warmed `38,809` shader programs (`46,516` keys) in `124.1 s` -> `relink_programs.bin` (`6.3 GiB`), `relink_programs.idx` (`1.1 MiB`), and post-boot `relink_pipelines.bin` (`28 MiB`). Warm boot shader startup took `0.3 s`.

## 4. Live 3D Visual Verification (`Refs #159`)

Running live 3D gameplay in an isolated temporary `--user` directory with `RX_VK_FLASH=1 RX_VK_SHOT_EVERY=1` and zero manual renderer overrides:

- **Active Patch `0002` Runtime Markers:**
  - `vk: an AMD integrated GPU: each present waits for its frame's GPU work (RX_VK_WAIT_GPU=-1: not)`
  - `vk: direct UI storage buffers copied into the recording stream (RX_VK_UI_SSBO_SNAPSHOT=0: direct)`
  - `vk: typed upscale helper fd029a317a9a4b94,9dc98871eb7fc101`
- **Flash Detector Counts:** `FLASH_COUNT=0`, `REGION_FLASH_COUNT=0` across `15,600+` frames of intro + outdoor Great Deku Tree / Kokiri Forest scenes and dedicated `85 s` + `60 s` playable Link's House indoor/window/doorway sessions.
- **Visual Screenshot Audit:** Confirmed crisp 3-heart top-left HUD, crisp `Move (L) / Change View (R)` bottom button prompts, solid sunlit outdoor foliage through Link's House window/doorway, and zero HUD corruption, foliage pop-out, or lighting/exposure glitches.

## 5. 60-Second Steady-Window Benchmark (`Refs #109`, `Refs #169`)

Captured via `RX_VK_FRAME_LOG` (no `RX_VK_SHOTS` / `RX_VK_FLASH`) in live 3D Link's House at native Wayland `1920x1080` and summarized with `tools/benchmark/summarize_frames.py --renderer-log --start-seconds 65 --stop-seconds 125 --expected-duration-seconds 60`:

| Metric | Value |
| --- | ---: |
| Frame intervals | `3,548` |
| Observed span | `59.979 s` |
| Average FPS | **`59.154 fps`** (`60.0 fps` locked in steady segments) |
| Median frame time | `16.599 ms` |
| P95 frame time | `19.506 ms` |
| P99 frame time | `24.087 ms` |
| Longest frame time | `37.828 ms` |
| GPU time (renderer log) | **`7.8–8.8 ms/frame`** (longest submission `2.4–2.7 ms`) |
| Draws skipped / shader waits | `0` skipped, `0.0 ms` wait |

- **GPU Headroom:** Steady GPU frame time (`7.8–8.8 ms`) stayed under half of the `16.67 ms` 60 fps budget, so `RX_VK_PASS_TIMING=2` bottleneck profiling was not triggered.
- **Host-Load Caveat (Non-Quiet Capture):** Background CI jobs on the host kept `loadavg_1m` elevated (`36.37` before -> `14.28` after). Formal quiet-host (`load < 1.5`) `#109` / `#159` gate closures remain open pending a dedicated quiet-host capture and 30-minute soak.

## 6. Open Hardware Gates (Still Owed)

- `#109`: Quiet-host (`load < 1.5`) 60s steady-window rerun + 30-minute soak on SteamOS handhelds.
- `#159`: Steam Deck (`RADV VANGOGH`) confirmation and quiet-host `compare_wait_gpu_samples.py` sidecar archiving.
- `#169`: Evaluation of native RDNA 3 / 3.5 `16x16x16` WMMA vs `taau_upscale.comp` quality/performance across scenes.
