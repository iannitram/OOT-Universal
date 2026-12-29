# Linux Build File-Level Licence and Notice Census

**Audit basis:** Pinned ProjectReLink `16cba0845075868d211c63674156fa37401d852e` (`v0.7.9.2`) with the scoped Linux portability patch series ([`tools/probes/steamos/patches.manifest`](../tools/probes/steamos/patches.manifest)).  
**Packaging notice bundle:** [`licenses/NOTICE.txt`](NOTICE.txt)  
**Licence sign-off:** provisional, owner to confirm (R30).

This census covers every source tree, header package, static/SDK library, runtime-loaded shared library, and embedded asset that the Linux build compiles, links, or ships for `relink_vk.so` (standalone renderer via `RX_VK_ONLY=1`) and the full Linux `relink` + `relink_vk.so` + `image.bin` game build.

---

## 1. Combined Distribution Boundary & NGX Exclusion

- **Combined work licence:** `relink` (PIE executable) and `relink_vk.so` (Vulkan backend shared object) link GPL-2.0-or-later and GPL-3.0-or-later components and are distributed as a combined work under **GPL-3.0-or-later** (root [`LICENSE`](../LICENSE)).
- **`RELINK_NGX_SDK` stays unset (NGX off):**
  - In [`crates/build/src/relink_renderer.rs`](../crates/build/src/relink_renderer.rs), `build_env` and `launch` run `nx2/build.py` inside a cleared environment (`clear_env: true`) containing only the ten allowlisted variables (plus `PKG_CONFIG_PATH` / `PKG_CONFIG_LIBDIR` when configured) and never pass `RELINK_NGX_SDK`.
  - In pinned `nx2/build.py`, `NGX_SDK` evaluates to `""` when `RELINK_NGX_SDK` is unset, so `-DRELINK_NGX`, NVIDIA NGX headers, `libnvsdk_ngx.a`, and `vk_ngx_msvc_rt.cpp` are excluded from compilation and linkage.

---

## 2. Compiled & Embedded Component Census (Linux Build)

### 2.1 `host_srcs` (`nx2/build.py` lines 867–875, compiled into `relink`)

On Linux (`LINUX = not toolchain.windows()`), `nx2/build.py` compiles **42 C source files** (plus **15 headers** under `host/` and `host/posix/`) into `relink`:

| File / Group | Count | Declared provenance / file-header licence | Linux build role & notes |
| --- | --- | --- | --- |
| `host/*.c` (excluding `display.c`, `mf_av1.c`, `pgo_rt.c`, `rx_nowgpu.c`) | 38 `.c` | Base ProjectReLink (`GPL-3.0-or-later`) / TOTKPort `a64-kit/hos/` (`GPL-3.0-or-later`); specific embedded attributions below | Host OS / HLE runtime (`relink`). `mingw_msvc_shims.c` and `msvc_oldnames.c` compile to empty/dummy units under Linux. |
| `host/nvdrv.c` | 1 | suyu `nvdrv` (`GPL-2.0-or-later`) + switchbrew "NV services" + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`. |
| `host/nn_hid.c` | 1 | ReLink (`GPL-3.0-or-later`) + Eden `sdl_driver.cpp` rumble mapping (`GPL-3.0`) + MacNativeGames `2d0f0f0` (`MIT`) + `totk-pc-recomp` (`MIT`) | Compiled in `host_srcs`. |
| `host/mods.c` | 1 | SkyboundTotk (`NotRexed/SkyboundTotk a64-kit/hos/mods.c`, `MIT`) + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`. |
| `host/nvn_native.c` | 1 | d2r-mobile / MacNativeGames NVN layer (`MIT`) + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`; includes `gpu/render/rx_nvn.h` (`MIT`/`zlib`) and `gpu/render/nvn_api.h` (`MIT`, `Copyright (c) 2020 h1k421`). |
| `host/nvn_layout.c` | 1 | d2r-mobile / MacNativeGames (`MIT`) + deko3d `dk_image.cpp` (`zlib`, Copyright (C) 2018-2020 fincs) + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`; includes `gpu/render/rx_nvn.h` (`nvn_api.h`). |
| `host/hos_thread.c` | 1 | MacNativeGames / `totk-pc-recomp` design attribution (`MIT`) + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`. |
| `host/zstd_native.c` | 1 | ReLink-authored (`GPL-3.0-or-later`); transcription of lifted guest loop | Compiled in `host_srcs`; uses no `third_party/zstd` code. |
| `host/posix/win32_posix.c`, `display_sdl.c`, `linux_stubs.c`, `prof.c` | 4 `.c` | ReLink (`GPL-3.0-or-later`) | Linux POSIX/SDL2 window, thread, memory, and stub shims. |
| `host/*.h` (8) + `host/posix/*.h` (7) | 15 `.h` | ReLink (`GPL-3.0-or-later`); `host/posix/windows.h` patched by `relink-linux-portability.patch` | Includes `hos.h`, `hos_sdl.h`, `posix/windows.h`, `posix/mmsystem.h`, `posix/psapi.h`, `posix/tlhelp32.h`, `posix/xinput.h`, `posix/io.h`, `posix/direct.h`. |
| `gpu/render/rx_nvn.h`, `gpu/render/nvn_api.h` | 2 `.h` (header-included) | `nvn_api.h`: `MIT` (`Copyright (c) 2020 h1k421`, adapted for TOTK by `jhaizhou`, `d2r-mobile` / `MacNativeGames`); `rx_nvn.h`: `d2r-mobile` / `MacNativeGames` (`MIT`) + `deko3d` layout declarations (`zlib`) | **Header-included on Linux** by `host/{nvn_native.c,nvn_layout.c}` and `gpu/vk/{vk_api.h,vk_formats.cpp,vk_replay.cpp}`; `nx2/build.py` includes `gpu/render` in `vdeps`. (`gpu/render/{rx_nvn.cpp,rx_present_fx.cpp,rx_core.cpp,renderdoc_app.h}` remain excluded on Linux.) |

Exact 38 `host/*.c` files compiled on Linux: `hos_hostcall.c`, `hos_main.c`, `hos_mem.c`, `hos_relaunch.c`, `hos_sdl.c`, `hos_setjmp.c`, `hos_svc.c`, `hos_thread.c`, `hos_update.c`, `mingw_msvc_shims.c`, `mkw_glue.c`, `mods.c`, `mods_exefs.c`, `mouse_native.c`, `msvc_oldnames.c`, `names_native.c`, `nn_applet.c`, `nn_audio.c`, `nn_audio_in.c`, `nn_codec.c`, `nn_diag.c`, `nn_fs.c`, `nn_gs.c`, `nn_hid.c`, `nn_libc.c`, `nn_os_sync.c`, `nn_syncpt.c`, `nn_vi.c`, `nn_video.c`, `no_wgpu_stubs.c`, `nvdrv.c`, `nvn_layout.c`, `nvn_native.c`, `oot_wheel.c`, `pad_sdl.c`, `prompts.c`, `rx_backend.c`, `zstd_native.c`.

Excluded from `host_srcs` on non-PGO Linux builds: `host/display.c` (Win32), `host/mf_av1.c` (Windows Media Foundation), `host/rx_nowgpu.c` (WebGPU fallback), `host/pgo_rt.c` (only when `RX_PGO=gen`).

### 2.2 `a64-kit rt` (`third_party/a64-kit/rt/` and generated guest runtime in `relink`)

| File / Source | Licence / provenance | Linux build role |
| --- | --- | --- |
| `third_party/a64-kit/rt/a64.h`, `third_party/a64-kit/rt/a64_rt.c` (rewritten via `nx2/rtgen.py`) | `GPL-2.0-or-later` / `GPL-3.0-or-later` (follows `third_party/a64-kit/lift/suyu/arm64_to_c.h` and `third_party/a64-kit/NOTICE.TOTKPort.md`) | Compiled into `relink`; `a64.h` included by `host_srcs` and lifted C. |
| Generated lift runtime files (`a64_table.c`, `a64_hooks.c`, `a64_suyu.c`, `a64_stubs.c`, `hos_image.c`, `nvn2_exports.c`, `code_*.c`), including `nx2/oot_wide.py` patches | `GPL-2.0-or-later` / `GPL-3.0-or-later` (from `suyu/arm64_to_c.h` + `nx2/lift.py`); `nx2/oot_wide.py` (`oot_wide.install(L, img)`) injects widescreen/ultrawide C referencing sites from `NX2navi` (`MIT`, `"The matrix-update, UI and movie sites: Copyright (c) 2026 Ivan0xFF"`) | Compiled into `relink` during full game build (absent in `RX_VK_ONLY=1` standalone renderer build). |

### 2.3 `opus` (`third_party/opus/`, libopus 1.5.2, compiled into `relink`)

- **Files compiled:** **137 `.c` files** listed in `third_party/opus/sources.txt` (`celt/`, `silk/`, `silk/float/`, `src/`), plus **64 `.h` headers** included via `-I` (`third_party/opus/include` also included by `host/nn_codec.c`). (Four demo/test `.c` files in `third_party/opus/` are not listed in `sources.txt` and are not compiled.)
- **Licence:** **BSD-3-Clause** (`third_party/opus/COPYING` + IETF royalty-free patent licence references: IPR 1524, 1914, 1526). Individual source/header files carry BSD-3-Clause notices from Xiph.Org Foundation, Skype Limited, CSIRO, Jean-Marc Valin, Timothy B. Terriberry, Gregory Maxwell, Mark Borgerding, Erik de Castro Lopo, Koen Vos, Vidyo, Google Inc., Octasic Inc., Mozilla Corporation, Amazon, and Parrot.

### 2.4 `vk_jobs` (`nx2/build.py` lines 978–1056, compiled into `relink_vk.so`)

On Linux (`RX_VK_ONLY=1` standalone build and full build), `nx2/build.py` compiles **214 C/C++ translation units** into `relink_vk.so` (plus headers and embedded assets):

| Subset | Compiled files | Headers / uncompiled | Declared licence(s) in file headers & provenance |
| --- | --- | --- | --- |
| `gpu/vk/eden/` | 143 `.cpp` | 55 `.h`/`.inc` (`logic_operation_three_input_lut3.py` is `WTFPL` and **not** compiled) | **198** C/C++ files total: **123** `GPL-2.0-or-later` (yuzu); **64** `GPL-3.0-or-later` + `GPL-2.0-or-later` (Eden + yuzu); **8** `GPL-3.0-or-later` (7 Eden, with `lower_to_maxwell.h` noting Mesa NAK `sm70_encode.rs` `MIT` reference, plus 1 Orchid `oot_visual_workaround.h` `GPL-3.0-or-later`); **3** ReLink-authored files (`matrix_multiply_nx2.cpp`, `register_map_nx2.cpp`, `mma_layout.h`) under root `GPL-3.0-or-later`. |
| `gpu/vk/sirit/` | 20 `.cpp` (19 non-empty + 0-byte `stream.cpp`) | 3 `.h` (`sirit.h`, `common_types.h`, `stream.h`) | All 22 non-empty `.cpp`/`.h` files carry `3-Clause BSD License` (`BSD-3-Clause`, `Copyright (c) 2019 sirit` / `2021 sirit`), including Eden's mesh-shader additions in `sirit.h` and `misc.cpp`. **Discrepancy flagged for R30:** `gpu/vk/sirit/LICENSE` contains `AGPL-3.0` text and `gpu/vk/sirit/LICENSE.txt` contains `GPL-3.0` text. |
| `gpu/third_party/suyu/video_core/textures/` | 2 `.cpp` (`decoders.cpp`, `astc.cpp`) | 4 `.h` | `GPL-2.0-or-later` / `GPL-3.0-or-later` (yuzu / suyu) + `Apache-2.0` (`Copyright 2016 The University of North Carolina at Chapel Hill`) in `astc.cpp`. |
| `gpu/third_party/astcenc/` (v5.7.0, `baff485`) | 22 `.cpp` | 13 `.h` | `Apache-2.0` (`SPDX-License-Identifier: Apache-2.0` on all 35 files; `LICENSE.txt` preserved). |
| `gpu/vk/third_party/ffx_api/` | 0 (header-only) | 4 `.h` (`ffx_api.h`, `ffx_api_types.h`, `ffx_upscale.h`, `vk/ffx_api_vk.h`) | `MIT` (`Copyright (C) 2024 Advanced Micro Devices, Inc.`, `LICENSE.txt`). Optional runtime `libamd_fidelityfx_vk.so` is `MIT`, loaded via `dlopen` if present (not linked or bundled). |
| `gpu/vk/compat/` & `gpu/compat/` | 0 (header-only) | 23 `.h`/`.hpp` | `GPL-2.0-or-later` / `GPL-3.0-or-later` (yuzu/suyu/Eden/Dolphin/Citra/PPSSPP/Gekko/ReLink), `BSD-3-Clause AND GPL-2.0-or-later` (`bit_field.h`), `CC0-1.0` (`alignment.h`), `BSL-1.0` (`container_hash.h`). |
| `gpu/vk/*.cpp` (excluding `vk_ngx_msvc_rt.cpp`) | 25 `.cpp` | 51 `.h` + 37 shader `.comp`/`.vert`/`.frag`/`*_spv.h` | ReLink (`GPL-3.0-or-later`), with `totk-pc-recomp` (`MIT`) design in `vk_texture.*`, `vk_xfer.cpp`, `vk_bank.cpp`; Fast Travel mod (`MIT`, `oots2-release`) list in `oot_tp_places.h`; `vk_draw.cpp` & `vk_main.cpp` patched by `relink-linux-portability.patch`. |
| `host/posix/win32_posix.c`, `host/posix/gdi_posix.c` | 2 `.c` | `host/posix/*.h` | ReLink (`GPL-3.0-or-later`); `gdi_posix.c` patched by `relink-linux-portability.patch` and compiles `stb_truetype.h`. |

### 2.5 `stb` Single-File Libraries (Compiled into `relink_vk.so`)

| File | Upstream pin | Included by | Licence |
| --- | --- | --- | --- |
| `third_party/stb/stb_truetype.h` | `nothings/stb` v1.26 (`f58f558`) | `host/posix/gdi_posix.c` | `MIT OR Unlicense` (Public Domain; Sean Barrett 2017) |
| `gpu/third_party/stb_dxt/stb_dxt.h` | `nothings/stb` v1.13 (`48fb1c9709f973041a7e6992d720ac625266cdd3`) | `gpu/vk/vk_texture.cpp` | `MIT OR Unlicense` (Public Domain; Sean Barrett 2017) |

### 2.6 Embedded Assets (`vk_menu.cpp` -> `relink_vk.so`)

- `assets/fonts/Rubik-{Regular,Medium,Bold,ExtraBold}.ttf` (generated into `relink_fonts.h` by `nx2/fonts_embed.py`): **SIL Open Font License 1.1** (`OFL-1.1`, `assets/fonts/OFL-Rubik.txt`, Copyright 2015 The Rubik Project Authors).
- `assets/relink.png` (generated into `relink_logo.h` by `nx2/logo_rgba.py`): ProjectReLink (`GPL-3.0-or-later`).

### 2.7 Three CPM Header-Only Packages (`RX_CPM` via `prepare_cpm.sh`)

Prepared on the host by [`tools/probes/steamos/prepare_cpm.sh`](../tools/probes/steamos/prepare_cpm.sh) at exact commit SHAs (upstream license files preserved in each package directory inside `RX_CPM`):

| Package | Version / Tag | Pinned Repo & Commit SHA | Licence |
| --- | --- | --- | --- |
| `Vulkan-Headers` | `v1.4.345` | `KhronosGroup/Vulkan-Headers` @ `74d8a6cb930c68ef617b202c3ff3c59d919e086b` | `Apache-2.0` |
| `SPIRV-Headers` | `vulkan-sdk-1.4.341.0` | `KhronosGroup/SPIRV-Headers` @ `04f10f650d514df88b76d25e83db360142c7b174` | `MIT`-style |
| `VulkanMemoryAllocator` | `v3.3.0` | `GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator` @ `1d8f600fd424278486eade7ed3e877c99f0846b1` | `MIT` |

---

## 3. SDK-Linked, Runtime-Loaded, and Shipped Linux Dependencies

| Dependency | Mechanism in Linux build | Licence | Shipping / packaging rule |
| --- | --- | --- | --- |
| `SDL2` / `SDL3` | `crates/build/src/toolchain.rs` checks `sdl2` via `pkg-config`; at runtime `host/hos_sdl.c` + `host/posix/win32_posix.c` `dlopen` `libSDL3.so.0` or `libSDL2-2.0.so.0`. `nx2/make_game.py` (`BESIDE`) optionally copies `libSDL2-2.0.so.0` if `RELINK_SDL2` is set. | `zlib` (`third_party/sdl2/LICENSE.txt`) | Retain SDL zlib notice in `licenses/NOTICE.txt`; if `libSDL2-2.0.so.0` is bundled, include `third_party/sdl2/LICENSE.txt` / `NOTICE.txt`. |
| `FFmpeg` (`libavcodec`, `libswscale`, `libswresample`, `libavutil`; optional `libdav1d`) | Linked into `relink` for `host/nn_video.c` via `RELINK_FFMPEG` static `.a` prefix or SDK/system `pkg-config`. (`relink_vk.so` does **not** link FFmpeg.) | `LGPL-2.1-or-later` or `GPL-2.0-or-later` / `GPL-3.0-or-later` depending on SDK/host FFmpeg build options | Verify SDK/host FFmpeg build configuration before bundling static or shared FFmpeg binaries; include matching FFmpeg licence/source offer notice. |
| `Vulkan loader` (`libvulkan.so.1`) | Loaded at runtime via `dlopen` (`host/posix/win32_posix.c`). | `Apache-2.0` / `MIT` | System/driver provided; not bundled. |
| `glibc` (`libc.so.6`, `libm.so.6`, `libdl.so.2`, `libpthread.so.0`, `librt.so.1`, `ld-linux-x86-64.so.2`) | Dynamic `DT_NEEDED` closure verified by `relink_renderer.rs` (`DEFAULT_ALLOWED_NEEDED`). | `LGPL-2.1-or-later` | System provided; not bundled. |
| `libstdc++` / `libgcc` | Statically linked into `relink_vk.so` via `-static-libstdc++ -static-libgcc`. | `GPL-3.0-with-GCC-exception` | Runtime library exception applies. |
| `libamd_fidelityfx_vk.so` | Optional runtime `dlopen` in `gpu/vk/vk_fsr.cpp`. | `MIT` | Not linked or bundled by `nx2/build.py` on Linux. |
| `save-relay` (`v1.0.0-rc.4`, `iannitram/save-relay` @ `fe0615c703a27c59b9ec7abd56fe958af761978a`) | Embedded pure-Rust library via `oot-saves` and optional companion binary (`bin/save-relay` + `bin/save-relay.sha256`). | `MIT` | Optional companion binary wired in `oot-package` / `oot-install`; MIT attribution recorded in `licenses/NOTICE.txt`. |
| Wave 18 adapted `oot-platform-support` modules | `vk_readback_early.rs`, `vk_rt_fetch.rs`, `deck_haptics.rs` (`MagicBeanDev/Longshot`, `valve-steamcontroller-Zlib.txt`), `linux_apu_memory.rs`, `release_tag.rs` (`pixl27/ProjectReLink`), `audio_knee.rs` (`Sacrappy/HeyListen`), `apple_metal.rs` (`nxnative`/`ocarina`), `android_driver_file.rs`, `android_adpf.rs`, `no_game_data.rs` (`universal-libs`). | `GPL-3.0-or-later`, `GPL-3.0`, `Zlib`, `MIT` | Full attributions and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 19 adapted `oot-platform-support` modules | `pad_layout.rs` (`universal-libs` @ `b9766eba18fad132cf24f34225b66f62abd141dc`, `droidplay-core` @ `f73b0bbb65450b7c45ec4fe28cbc085d934960df`), `frame_pacing.rs` (`universal-libs` @ `b9766eba18fad132cf24f34225b66f62abd141dc`), `vk_image_budget.rs` (`droidplay-core` @ `5dd44f1ac221c082858aab8dd2ffbd2646420a88`), `metal_rt_lossy.rs` (`RedSolos/ocarina` @ `af07b1df5bdb8aeff76c8bcfd816be4295d5e06f`), `metal_pin.rs` (`LNPANDY/NX2Apple` @ `90f2e6e22654aee88d3df09bcbcab86af4633dfd`). | `MIT` | Full attributions, copyright lines, and pinned commit SHAs recorded in `licenses/NOTICE.txt`; Wave 19.4 also wires `no_game_data`, Android ELF64 16 KiB, and macOS arm64 Mach-O preflight verifiers into `oot-package`. |
| Wave 20 adapted `oot-platform-support` modules | `gpu_caps.rs` (`universal-libs` @ `b9766eba18fad132cf24f34225b66f62abd141dc` + `ProjectReLink` @ `81cd7fda540e3465b7228b7c5c29c3ee91744a35`), `cpu_level.rs`, `screen_fit.rs`, `android_screen.rs`, `android_fold.rs` (`universal-libs` / `ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`), `metal_texview_cache.rs` (`RedSolos/ocarina` @ `bd3a19fdd8e214c75d4abe62822a2f0127d2f4df`), and extended `android_runtime.rs` preflight planner (`#426`). | `MIT`, `GPL-3.0` | Full attributions, copyright lines (`BelmanteGu`, `ACNHRecomp contributors`, `iannitram`, `seedds`), and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 21 adapted `oot-platform-support` & `oot-package` modules | `display_runtime.rs` (`92a97e4bfe1665f303c503754be9b3a87b7456c2`), `aspect.rs` (`a5518d3b77cf23ca569bd71ac42accfa51d7b283`), `envflag.rs` (`f899d94a4cd506c0b541d3baaf6a188a48c08031`), `output_guard.rs` (`f8f06654bacefcfd5aee5bca21ff52b84f93381e`, `35cd7b49b076da492128a704fe69d324754a0a3e`, wired into `oot-package`), and `metal_shared_page_guard.rs` (`RedSolos/ocarina` @ `453d67571750567fd87feebe4c1692af5f756bfb`, PR `#2136`). | `MIT` | Full attributions, copyright lines (`Eliran Zach (thehobbit85)`, `BelmanteGu`, `ACNHRecomp contributors`, `iannitram`, `seedds`), and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 22 adapted `oot-platform-support` & `oot-package` modules | `android_placement.rs` (`e2724c0dbbc0d0e09f7b687751c401389c3fddeb`, `ACNH-Universal` @ `5d403cb8482ff1f558d18790abf856a815b4292d`), `android_perf_hint.rs` (`1a74d0237568b46afbb250d78b856e2802a4acc1`), `android_game_mode.rs` (`0315d5f5a9451b46867888ef4bdf0faef153e678`), `android_proof.rs` (`universal-libs` `v0.4.0` @ `b9766eba18fad132cf24f34225b66f62abd141dc`), `toolchain_check.rs` + `oot_package::toolchain_preflight` (`f4e47bcb65a96cc15617c1153af1fcac54255f53`), and `metal_framegen_cadence.rs` (`RedSolos/ocarina` @ `80d92a13282b07a49d2592119c0135dcdfdc4334`, upstream `PrashantJi02` `342c94ed`). | `MIT` | Full attributions, copyright lines, and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 23 adapted `oot-platform-support` & `oot-build-probe` modules | `android_gpu.rs` (`e878a30806f77968fd2a72ff43f97d4f664cc291`), `device_targets.rs` (`4bdfc1aac0d6ca476216d51ee42db6c4516c44b6`, `potn-dev#384`), `android_thermal.rs` (`34c044be346e1a7e271c9aec1c7d81fff3b43943`, `Nycolazs/ACNHRecomp` `b5ad19ee`, `cesar527/ACNHRecomp`), `vblank_pacing.rs` & `windows_timing.rs` (`3b52cf8ee1042862d30210016441cfd4258321d7`, `37d70d33315fb87366830254307a64bbe146e2a2`, `Nycolazs/ACNHRecomp` `575dec56`), and `compile_budget.rs` + `oot_build_probe::job_budget` (`ac5ebddf2aeca7b3f6c97aab997cc1179ec525ee`). | `MIT` | Full attributions, copyright lines (`BelmanteGu`, `ACNHRecomp contributors`, `iannitram`), and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 24 adapted `oot-platform-support`, `oot-package`, & `oot-build-probe` modules | `linux_bench.rs` (`ecf952f4e09f8b400c8d7f50244683b64847f005`), `input_script.rs` (`d751b0db5852f7a4e5aa3c204b32a0676e1d0ae0`, `5695238342ae949d198a9d0b67d0baebbaf38d6b`), `macos_mach.rs`, `macos_app_bundle.rs`, & `oot_package::macos_bundle_preflight` (`ca0ab9e35d11ad0a43b530a4b87e98b520fbc98a`, `ea31294e1baf939acffaf97957c923eb217bebd8`, `434b9378e31f618f7d549ea7cfba3f5f945841ba`), `build_version.rs` & `oot_package::version_preflight` (`322aaaaaa3e55e726f6033470867fb987748197a`), and `stage_stamp.rs`, `ffi_header.rs`, & `oot_build_probe::abi_and_stage` (`c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b`, `cd94661cd5e274bf7afdfa5dbc17c45119c9acc7`, `5b47dd61e27f255d181e83ae1bf67313c82a7e4a`). | `MIT` | Full attributions, copyright lines (`BelmanteGu`, `ACNHRecomp contributors`, `iannitram and universal-libs contributors`), and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 25 adapted `oot-platform-support` & `oot-package` modules | `cli_scanner.rs` (`11d8efa97a1449607c47964aca74d8081c3d6178`, `3b0157b645b7f4046533e916170eb774022886df`), `game_root.rs` (`58d6295c645ed35c263ff12659e37634fe58eccb`), `player_assemble.rs` & `oot_package::linkage_preflight` (`34a0e686e569463c667a416c99fe41ea2ad5ab49`, `7b3a12fae6c93d86edfa3a6766858124e61a6d35`, `6667a5b64fefb5b578577559e9590c0a019f0042`), and `spdx_licences.rs` & `oot_package::licence_preflight` (`9865fbaf36fc6b11f19053085d080036cc8d6a69`). | `MIT` | Full attributions, copyright lines (`BelmanteGu`, `ACNHRecomp contributors`, `iannitram and universal-libs contributors`), and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 26 adapted `oot-platform-support` & `oot-build-probe` modules | `fsutil.rs` (`0d88f99d5eaac9b09c9f043de0c289f7000a85d4`), `atomic_io.rs` (`aa61feb0949596a9c03f49a81f70c931f1bbc410`, `craft-libs` @ `f3327e14ca55e6ff65ab82e629917b38a6590e3a`), `dir_link.rs` (`90cb2aa6ba2caecd6820ddecb2fc1f9c5b008034`), `run_logs.rs` (`2b18fc6c8d4924a57c61aa35b9f066bfb93675cf`, `67d1856a2fcc89562e0f04e8e62eddbf3eeab2cb`), `staged_backup.rs` (`73bd18389b1fe31d080c07c7a636b5fc2bc9dd2f`), and `buildtools_pins.rs` & `oot_build_probe::pinned_tools` (`cc2b9fe01c00ee4cc5161f312b50e64a27718adc`). | `MIT` | Full attributions (`ArtCraft Team`, Howard Hinnant public-domain `civil_from_days`, `BelmanteGu`, `ACNHRecomp contributors`, `iannitram and universal-libs contributors`) and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 27 adapted `oot-platform-support` & `oot-steam` modules | `app_dirs.rs` (`58d6295c645ed35c263ff12659e37634fe58eccb`, `c3d3763ba060b4d6d61c2c48bd0133d5218490c3`, `6667a5b64fefb5b578577559e9590c0a019f0042`), `settings_store.rs` (`e918628f1b1ef6f14f06e9b9027c853141fe83fa`, `8493996abe474607d857ff86174721037d12252d`, `380cfc96977234823869db94bfd485f58b08117f`, `b401725558ac4a5838c09a358ccab9a16c5b270b`), `device_profile.rs` (`b4f4adfa06786d1d8b642afdcb12b8213b8432bf`, `5c07e57466289c41d5272c94999bbaccc9c9635a`, `6667a5b64fefb5b578577559e9590c0a019f0042`, `potn-dev#384`), `bug_report_zip.rs` (`b91bf2fb1821a863c8521c8e66913c4fa3df1d77`, `f64fef1ab4709cafb368fc658c26cab0404d7ec8`), and `oot-steam` `vdf_compat.rs` (`bc0287ef8c9f5ac38e7cd844535ff87a765fc2fc`, `1ad006f557906f487e50123c3a70ebd37a303926`, `333e784f9264737c218d94039145a8b768e63454`, `b401725558ac4a5838c09a358ccab9a16c5b270b`). | `MIT` | Full attributions (Howard Hinnant public-domain `civil_from_days`, `BelmanteGu`, `ACNHRecomp contributors`, `iannitram and universal-libs contributors`) and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |
| Wave 28 (`#479`–`#483`) 1.0 Software Code-Freeze wiring closure | Wires Wave 19–27 `oot-platform-support` and `oot_steam::vdf_compat` modules into `oot-launcher`, `oot-launcher-ui`, `oot-session`, `oot-steam`, and `oot-package` (`app_dirs_settings.rs`, `device_defaults.rs`, `session_diagnostics.rs`, `staged_backup_hook.rs`, `preflight_closure.rs`, `diagnostics.rs`, `display_defaults.rs`). | `MIT` (existing imports; no new crates) | Zero new external crate dependencies; Linux dependency closures for `oot-launcher`, `oot-launcher-ui`, `oot-steam`, and `oot-package` remain unchanged. |
| 2026-12-21 built-in `save-relay` (`M2`, `crates/saves/Cargo.toml` & `relay/builtin.rs`) | Enables `save-relay` `features = ["http", "keyring"]` on desktop (`cfg(not(any(target_os = "android", target_os = "ios")))`; `features = ["ffi"]` on Android and iOS cross-check targets) and adapts setup/loopback OAuth flows from `iannitram/ACNH-Universal` (`MIT`). Adds transitive crates (exact `Cargo.lock` versions): `ureq 2.12.1`, `rustls 0.23.49`, `rustls-webpki 0.103.17`, `rustls-pki-types 1.16.0`, `ring 0.17.14`, `keyring 4.2.0`, `keyring-core 1.1.0`, `windows-native-keyring-store 1.1.0`, `apple-native-keyring-store 1.0.3`, `zbus-secret-service-keyring-store 1.0.1`. | `MIT OR Apache-2.0`, `Apache-2.0 OR ISC OR MIT`, `Apache-2.0 AND ISC`, `ISC` | All GPL-3.0-compatible permissive licences; verbatim texts embedded in `licenses/NOTICE.txt`. |
| 2026-12-26 Shared Foundations audit (`universal-libs` `v0.5.0+` @ `4ee2657d7fec9f88ab388bb25038e9a4c47a4044` & `save-relay` `v1.0.0-rc.5` @ `e570b46b8facd1b0caed4c88680732a6dee8c99a`) | Bumps `save-relay` from Wave 17 `fe0615c703a27c59b9ec7abd56fe958af761978a` (`v1.0.0-rc.4`) to `e570b46b8facd1b0caed4c88680732a6dee8c99a` (`v1.0.0-rc.5`), upgrades `pad_layout.rs` for positional controller prompts (`Xbox`/`PlayStation`/`Switch`/`SteamDeck`), adds `android_mali.rs` (`SA1`–`SA7`) + `SA7` 16 KiB `zipalign -P 16` APK hardening, and syncs managed `port_kit.py` templates. | `MIT` (zero new external crate dependencies) | Existing `crates/platform-support/licenses/universal-libs-MIT.txt` and `licenses/NOTICE.txt` attributions remain intact. |
| 2026-12-28 Waves 31–40 Train (`universal-libs` `v0.5.0+` @ `4ee2657d7fec9f88ab388bb25038e9a4c47a4044` & `save-relay` `v1.0.0-rc.5` @ `e570b46b8facd1b0caed4c88680732a6dee8c99a`) | Adds `relay_pull.rs` (lineage `potn-dev` `ee82aac0`), `switch_nso.rs`, `switch_sarc.rs`, `switch_dump.rs` (`BelmanteGu`, `ACNHRecomp contributors`), `radv_wait_gpu.rs`, `android_compiler_bounds.rs`, `thin_install.rs`, and `release_readiness.rs`; retains prior pin `fe0615c703a27c59b9ec7abd56fe958af761978a` (`v1.0.0-rc.4`) for provenance. | `MIT` (zero new external crate dependencies) | Verified by `oot-install verify-readiness --require-current-notice` and `linux_notices.rs`. |


---

## 4. Discrepancies Resolved vs. `projectrelink-production-boundary.md`

1. **`third_party/wgpu-native/` (named in `third_party/a64-kit/NOTICE.TOTKPort.md`, absent in pinned Git tree):**
   - `gpu/PROVENANCE.md` confirms `wgpu-native` (`MIT OR Apache-2.0`) is never vendored in the Git tree (Windows downloads it externally or via `WGPU_NATIVE`), and `nx2/build.py` (lines 873, 959) explicitly disables `wgpu` and excludes `host/rx_nowgpu.c` on Linux. It is absent from Linux compilation, linkage, and packaging.
2. **`third_party/zstd/` (named in `third_party/a64-kit/NOTICE.TOTKPort.md`, absent in pinned Git tree):**
   - TOTKPort's `zstddeclib.c` (`BSD-3-Clause`) was removed before the ReLink pin. In the pinned tree, `host/zstd_native.c` is a ReLink-authored native transcription of the lifted sequence loop (uses no `third_party/zstd` code), while `third_party/zbic/` (`BSD OR GPL-2.0` + Atmosphere-NX `GPL-2.0` ZBIC, `third_party/zbic/LICENSE`) is an offline NSO unpack tool (`nx2/zbic.py`) never linked into `relink` or `relink_vk.so`.
3. **Legacy `a64-kit/...` paths in `third_party/a64-kit/NOTICE.TOTKPort.md`:**
   - `a64-kit/lift/suyu/` → `third_party/a64-kit/lift/suyu/` (present, `GPL-2.0-or-later`).
   - `a64-kit/gpu/third_party/suyu/` → `gpu/third_party/suyu/` (present; Linux `vk_jobs` compiles `video_core/textures/{decoders.cpp,astc.cpp}`).
   - `a64-kit/gpu/compat/` → `gpu/compat/` (present; header-only stand-ins).
   - `a64-kit/gpu/render/{rx_nvn.h,nvn_api.h}` → `gpu/render/{rx_nvn.h,nvn_api.h}` (**header-included on Linux** by `host/{nvn_native.c,nvn_layout.c}` and `gpu/vk/{vk_api.h,vk_formats.cpp,vk_replay.cpp}`; MIT / zlib); `a64-kit/gpu/render/{rx_nvn.cpp,rx_present_fx.cpp,renderdoc_app.h,rx_core.cpp}` → `gpu/render/...` (Windows WebGPU path only; **excluded** from Linux builds).
   - `a64-kit/hos/{nvn_native.c,nvn_layout.c,hos_thread.c}` → `host/{nvn_native.c,nvn_layout.c,hos_thread.c}` (present and compiled in Linux `host_srcs`; MIT / zlib attributions preserved).
   - `a64-kit/hos/totk_zstd.c` → absent; replaced by ReLink-authored `host/zstd_native.c`.
   - `a64-kit/hos/totk_ultrawide*.c` → absent; OoT ultrawide/FOV logic lives in lifter scripts `nx2/oot_wide.py` / `nx2/oot_fov.py` (`GPL-3.0-or-later`, with `nx2/oot_wide.py` also carrying `NX2navi` / `Ivan0xFF` `MIT` attribution as recorded in §2.2), not in `host/`.
4. **`gpu/vk/sirit/` notice discrepancy (new finding):**
   - All 22 non-empty source/header files in `gpu/vk/sirit/` carry `3-Clause BSD License` headers, whereas `gpu/vk/sirit/LICENSE` contains `AGPL-3.0` text and `gpu/vk/sirit/LICENSE.txt` contains `GPL-3.0` text. Documented for owner sign-off under R30.
5. **`NOTICE.md` mention of `stb_dxt`:**
   - Confirmed present at `gpu/third_party/stb_dxt/stb_dxt.h` (v1.13, `MIT OR Unlicense`) and compiled into `relink_vk.so` by `gpu/vk/vk_texture.cpp` alongside `third_party/stb/stb_truetype.h` (v1.26, `MIT OR Unlicense`) in `host/posix/gdi_posix.c`.
