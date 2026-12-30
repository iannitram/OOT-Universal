# SteamOS / Linux x86_64 Validation, Visual Glitch Root-Cause Fix & Benchmark Report — 2026-12-30

Refs #109, Refs #159, Refs #169

> All paths, identities, host names, and game-derived material in this report are redacted per `R28` and `M10`. No game files, keys, credentials, or raw captures are stored in the repository.

## 1. Environment & Hardware

- **OS:** SteamOS 3.9.10 (`holo`, x86_64)
- **Kernel:** `7.2.15-valve-stable3.9-3-1-neptune-72-g113d0e79f3b2`
- **APU / GPU:** AMD Ryzen Z1 Extreme (`RADV PHOENIX`, 16 threads, 14 GiB RAM, 512 MiB UMA VRAM carveout)
- **Graphics Stack:** Mesa `26.2.0-devel (git-794b26a23d)`, Vulkan `1.4.350`, Wayland native (`2560x1440`, 4 swapchain images, `mailbox`), `/dev/udmabuf` (`size_limit_mb=64`)
- **Build Environment:** Rust `1.100.0` (Cargo workspace built in Arch `base-devel` container); `ProjectReLink` pinned commit `16cba0845075868d211c63674156fa37401d852e` built inside user Flatpak `org.freedesktop.Sdk//26.08` + `org.freedesktop.Sdk.Extension.llvm22//26.08` (`clang 22.1.8`, Python `3.14.10`)
- **Baseline HEAD:** `1fb1bfe2234ab68078f96b313f90b39cb95cb188`

## 2. Linux-Native Adversarial Review & Build Pipeline Fixes

### Waves 46–47 Linux Review Fixes (`16c73f5b`)
1. **`/var/home/<user>` `M10` redaction (`crates/platform-support/src/app_dirs.rs`):** Extended `match_unix_home_at` to redact `/var/home/<user>` (SteamOS/OSTree/Bazzite) alongside `/home/<user>` and `/Users/<user>` in both `Display` and `Debug` error strings, with regression tests in `wave46_stereo_sbs.rs` and `wave47_android_keystore.rs`.
2. **Linux-native Unix tests:** Added `unix_hardlink_aliasing_and_symlinked_output_root_are_refused` (`wave46_stereo_sbs.rs`) and `linux_launch_env_scrubs_managed_stereo_keys_and_enforces_r11_last` (`crates/session/src/lifecycle.rs`).
3. **Android build script hardening (`tools/android/build_apk.sh`):** Added inline `#` comment stripping, stricter quote/trailing-junk validation in `load_hangar_env_file`, and broken-symlink fail-closed checks (`[ -L ... ] || [ -f ... ]`).
4. **Linux test portability & `.gitattributes`:** Fixed `tools/benchmark/test_quiet_host_gate.py` import path, fixed `tools/probes/build/test_linux_package.py` hardcoded `/usr/bin/clang` assumption on compiler-less SteamOS hosts, and added binary PNG rules to `.gitattributes`.

### Real-Device SteamOS Production-Setup Fixes (`d7b6fc0b` + this series)
1. **Flatpak SDK Python `glibc` isolation (`crates/build/src/provision.rs`):** Running `org.freedesktop.Sdk//26.08`'s `python3` directly on a SteamOS (`glibc 2.43`) host failed with `GLIBC_2.44 not found`. When `ProvisionSpec::python` is `None`, `CreatePythonVenv` and `InstallPythonPackages` now run inside `flatpak run --user --devel --nofilesystem=host --nofilesystem=home` (with `--unshare=network` during venv creation and offline wheelhouse installs), verified by new unit tests.
2. **Writable private staged source for `build_relink_game` (`crates/build/src/relink_renderer.rs`, `crates/build/src/relink_game.rs`):** `nx2/zbic.py` and `third_party/a64-kit/lift/build_emit.py` compile helper shared libraries (`zbic.so`, `liba64emit.so`) inside `<source>/third_party/`. `build_relink_game` now mounts its private staged source directory writable while keeping `cpm`, `extracted`, `read_only_dirs`, and renderer-only builds strictly `:ro`.
3. **Adaptive Linux parallel jobs (`crates/launcher/src/headless/setup.rs`):** `default_linux_build_jobs` scales safely within `2..=4` (`(threads / 4).clamp(2, 4)`), halving full build time on 16-thread handhelds (`36m 37s` at `--jobs 4`, `0` failed, 100.0000% of `17,646,456` instructions translated, `38,809` shader programs) while preserving `2` jobs on 8-thread handhelds.

## 3. Live 3D Gameplay Visual Glitch Investigation & Fix (`Refs #159`)

Running the native Linux build on physical `RADV PHOENIX` exposed severe, reproducible live-gameplay visual glitches under default settings (`FLASH_COUNT=501` in 135s of indoor/outdoor gameplay):

1. **Glitch Class 1 — HUD Corruption & Teleporting Icons:** Hearts disappeared, reverted to single empty outlines, or teleported as giant rotated icons to the bottom-right corner; button prompts (`Move (L)`, `Change View (R)`) flickered out every few frames.
2. **Glitch Class 2 — 3D Foliage & Geometry Pop-Out:** In Link's House (through the sunlit window) and outdoors in Kokiri Forest, entire trees, bushes, grass patches, and the wooden bridge vanished for single frames (`581` flash events in 135s even with HUD SSBO snapshotting alone).

### Root Cause
- On integrated GPUs (`deviceType == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU`), `ProjectReLink` disables VRAM buffer mirroring (`RX_VK_MIRROR=0`), so storage buffers (HUD records and 3D culling/foliage buffers) alias live guest RAM via `VK_EXT_external_memory_host`.
- Upstream's `amd_igpu()` heuristic (`gpu/vk/vk_texture.cpp`) only matched `VK_DRIVER_ID_AMD_PROPRIETARY` (Windows) and excluded `VK_DRIVER_ID_MESA_RADV` (Linux/SteamOS). Consequently, `RX_VK_WAIT_GPU` defaulted to `-1` (unbounded frames in flight), allowing the CPU to overwrite guest RAM for frame `N+1` while the GPU was still rendering frame `N`.
- Testing `RX_VK_MIRROR=1` on the 512 MiB UMA APU eliminated HUD and outdoor foliage pop-out, but allocated `720 MiB` of mirrors across 58–71 pools (overflowing the 512 MiB carveout), added `11.84 MiB/frame` of write-backs, and introduced transient white-leaf blowouts (`peak +248`) during doorway transitions under `RX_VK_FAST_SYNC=1`.

### Paired 70-Frame Stationary Luma Verification (`extract_shot_luma.py`, Link's House)

| Policy | Full-Frame `max ΔY` (`>1.5`) | Top-Left HUD `max ΔY` (`>1.0` / `>3.0`) | Fairy Region `max ΔY` (`>1.0`) | Button Prompts `max ΔY` (`>1.0` / `>3.0`) |
|---|---:|---:|---:|---:|
| Unpatched default (`MIRROR=0`, `WAIT_GPU=-1`) | `1.004` (`0`) | `11.610` (`2` / `2`) | `1.980` (`2`) | `5.427` (`2` / `2`) |
| Unpatched `RX_VK_WAIT_GPU=1` | `1.580` (`2`) | `11.075` (`30` / `22`) | `2.206` (`8`) | `7.810` (`34` / `23`) |
| Unpatched `RX_VK_WAIT_GPU=2` | `1.448` (`0`) | `12.503` (`38` / `34`) | `2.382` (`9`) | `7.021` (`37` / `27`) |
| Unpatched `RX_VK_WAIT_GPU=0` | `0.240` (`0`) | `1.674` (`2` / `0`) | `0.848` (`0`) | `0.904` (`0` / `0`) |
| `RX_VK_MIRROR=1` + `RX_VK_WAIT_GPU=1` | `0.142` (`0`) | `0.124` (`0` / `0`) | `0.595` (`0`) | `0.572` (`0` / `0`) |
| **Patched (`0002`, zero env vars)** | **`0.174` (`0`)** | **`0.167` (`0` / `0`)** | **`0.607` (`0`)** | **`0.591` (`0` / `0`)** |

## 4. GPU Pass Profiling (`Refs #169`) & 60s Steady Benchmarks (`Refs #109`)

### GPU Pass Timing (`RX_VK_PASS_TIMING=2`, 600 presents, Link's House, `2560x1440`)
- Software MMA active: `vk: matrix multiplies in software (the cooperative matrices lack 16x8x16 f16)` (RDNA 3 lacks 16x8x16 f16 cooperative matrix shape).
- Serialized profiled total: `42.37 ms/frame` (`m pass`: `22.200 ms` / `52.8%`, `m dispatch`: `17.143 ms` / `40.7%`, `m barrier`: `1.159 ms` / `2.8%`).
- **Single largest GPU span:** `dispatch prog 9dc98871eb7fc101` = **`9.598 ms/frame` (22.7% of total GPU time)**.
- **Root Cause of Software-MMA Death Spiral:** `vk_shader.cpp` kept both `fd029a317a9a4b94` and `9dc98871eb7fc101` (the `2048x1152` dynamic-resolution TAAU network), but `vk_draw.cpp` (`taau_key()` / `taau_stand_in()`) only listed `fd029a317a9a4b94` in default `RX_VK_TAAU_KEYS`. Whenever dynamic resolution selected `9dc98871eb7fc101` (especially under `RX_VK_WAIT_GPU=0`), software-MMA ran at `9.6 ms/frame`, dropping FPS to `21.674` with `630 ms` frame spikes.

### Packaged Linux Patch (`crates/build/patches/0002-radv-igpu-visual-and-taau-fixes.patch`)
Added to `crates/build/patches/patches-linux.manifest` and embedded in `crates/build/src/relink_source.rs`:
1. **`vk_replay.cpp` (`radv_igpu`):** Defaults `RX_VK_WAIT_GPU=0` on Linux/SteamOS AMD integrated GPUs (`vendorID == 0x1002`, `INTEGRATED_GPU`, `VK_DRIVER_ID_MESA_RADV`) while preserving RADV's working GPU ASTC decode and GPU unswizzle (`RX_VK_WAIT_GPU` env override still respected; discrete GPUs unaffected).
2. **`vk_draw.cpp` (`direct_ssbo_at`):** Snapshots small (`<= 256 KiB`) direct-import read-only 2D/UI storage buffers into the per-recording stream from submit-time captures (zero extra stream allocations, `1673 KiB` peak inside existing 2 MiB stream; overridable via `RX_VK_UI_SSBO_SNAPSHOT=0`).
3. **`vk_draw.cpp` (`taau_key` / `taau_stand_in`):** Includes `9dc98871eb7fc101` alongside `fd029a317a9a4b94` in default software-MMA TAAU stand-in keys (overridable via `RX_VK_TAAU_KEYS`), replacing the `9.6 ms` software-MMA dispatch with `taau_upscale.comp` (`longest submission`: `26.0 ms -> 15.5 ms`).

### Official 60-Second Steady-Window Benchmarks (`RX_VK_FRAME_LOG`, `summarize_frames.py`, `2560x1440` Native Wayland)

| Configuration | Visual Status | 60s Avg FPS | P99 (ms) | Longest (ms) | GPU Time (ms) |
|---|---|---:|---:|---:|---:|
| Unpatched default (`WAIT_GPU=-1`) | **Glitched** (`501` flashes; HUD `11.610`) | `29.008` | `62.025` | `76.007` | `25.4` |
| Unpatched `RX_VK_WAIT_GPU=0` | Clean (`1.674`) | `21.674` | `61.762` | `630.342` | `35.9` |
| `RX_VK_MIRROR=1` + `9dc98871` TAAU | Clean HUD (`0.166`), door leaf flash (`FAST_SYNC=1`) | `24.882` | `50.534` | `62.665` | `30.6` |
| **Patched (`0002`, `WAIT_GPU=0` + `9dc98871` TAAU, run A)** | **Clean indoors & outdoors (`0.167`)** | **`25.373`** | **`54.518`** | **`62.700`** | **`24.9–30.5`** |
| **Patched (`0002`, zero env vars, run B)** | **Clean indoors & outdoors** | **`25.145`** | `75.714` | `393.110` | **`23.0–26.8`** |
| Patched + `RX_VK_RADV_SUBMIT_THREAD=0` | Clean | `23.322` | `77.035` | `249.636` | `24.1–29.1` |
| Patched + `RX_VK_BATCH=0` | Clean | `22.963` | `89.201` | `129.529` | `24.9–27.6` |

- Compared to unpatched `RX_VK_WAIT_GPU=0`, patch `0002` recovers **`+16.0%` to `+17.1%` FPS** (`21.674 -> 25.145–25.373 fps` at native `2560x1440`), cuts worst-case spikes by up to **10x** (`630.3 -> 62.7 ms`), eliminates HUD, interior window, and outdoor Kokiri Forest foliage pop-out glitches with **0 MiB** extra mirror VRAM, and confirms that Mesa's submit thread (`+7.8%`) and RADV command-buffer batching (`+9.5%`) should remain enabled.

## 5. Open Hardware Gates (Not Closed)
- `#159` remains open pending Steam Deck (`RADV VANGOGH`) confirmation and formal quiet-host `<1.5` `performance`-profile `compare_wait_gpu_samples.py` sidecar archiving (this SteamOS image exposes `custom` ACPI profile without `/sys/firmware/acpi/platform_profile` writable under unprivileged user).
- `#169` remains open pending evaluation of native RDNA 3 `16x16x16` WMMA vs `taau_upscale.comp` quality/performance across scenes.
- `#109` remains open pending multi-handheld steady-window baselines (Steam Deck LCD/OLED, ROG Ally/Z1E at 720p/1080p).
- XREAL USB-C DP glasses were not physically attached during this run; software Wave 46 stereo CLI/settings and Unix safety checks passed.
