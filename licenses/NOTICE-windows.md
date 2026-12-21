# Windows Build File-Level Licence and Notice Census

**Audit basis:** Pinned ProjectReLink `16cba0845075868d211c63674156fa37401d852e` (`v0.7.9.2`) and workspace `Cargo.lock` (`--target x86_64-pc-windows-msvc`).  
**Packaging notice bundle:** [`licenses/NOTICE.txt`](NOTICE.txt)  
**Licence sign-off:** provisional, owner to confirm (R30).

This census covers every source tree, header package, static/SDK library, runtime-loaded DLL, on-device compiler toolchain component, embedded asset, and workspace Rust crate that the Windows build compiles, links, or packages for on-device game outputs (`relink-game.exe`, `relink_vk.dll`, `image.bin` — never shipped prebuilt under `R28`) and packaged Windows application binaries (`oot-universal.exe`, `oot-launcher-ui.exe`, `oot-steam.exe`, `oot-install.exe`, plus optional `SDL2.dll` and `SDL3.dll`).

---

## 1. Combined Distribution Boundary, `R28` On-Device Rule & Exclusions

- **Combined work licence:**
  - On-device compiled game outputs (`relink-game.exe` standalone PE executable and `relink_vk.dll` Vulkan backend DLL) combine `GPL-2.0-or-later` and `GPL-3.0-or-later` components and are governed as a combined work under **GPL-3.0-or-later** (root [`LICENSE`](../LICENSE)).
  - Packaged Windows release binaries (`oot-universal.exe`, `oot-launcher-ui.exe`, `oot-steam.exe`, `oot-install.exe` in `oot-universal.windows-app.v1`) are distributed under **GPL-3.0-only** (compatible with the project notice bundle in [`licenses/NOTICE.txt`](NOTICE.txt)).
- **`RELINK_VK_PREBUILT_OFF=1` and `R28` packaging allowlist:**
  - `relink-game.exe` (and legacy `relink.exe`), `relink_vk.dll`, `oot_game.dll`, and `image.bin` are compiled or generated on the owner's device from the owner's verified game copy and are **never shipped prebuilt** (`R28`, `SPEC M10`).
  - In pinned `nx2/build.py` (lines 975–977, 1061–1076), leaving `RELINK_VK_PREBUILT` unset and setting `RELINK_VK_PREBUILT_OFF=1` disables `tools/prebuilt/relink_vk.dll` adoption so all **212** Windows `vk_jobs` translation units compile on device.
  - `oot_platform_support::windows_paths::WindowsReleaseAllowlist` and `FORBIDDEN_NAMES` explicitly reject `relink-game.exe`, `relink.exe`, `relink_vk.dll`, `relink_vk.so`, `oot_game.dll`, and `image.bin` with `ForbiddenGameOrKeyMaterial`.
- **`RELINK_NGX_SDK` stays unset (NGX / DLSS off):**
  - When `RELINK_NGX_SDK` is unset, `NGX_SDK` evaluates to `""` in `nx2/build.py` (lines 215, 1007, 1043–1048, 1235), excluding `-DRELINK_NGX`, NVIDIA NGX SDK headers, `nvsdk_ngx_s.lib`, `gpu/vk/vk_ngx_msvc_rt.cpp`, and `vk_ngx_mingw_msvc_shims.o` from compilation and linkage.
- **`WGPU_NATIVE` stays unset (WebGPU renderer off):**
  - `third_party/wgpu-native` is not vendored in pinned `16cba0845075868d211c63674156fa37401d852e` (`gpu/PROVENANCE.md`). With `WGPU_NATIVE` unset (`have_wgpu == False`, `wgpu == False` at `nx2/build.py` lines 871, 959–971, 1176, 1187), `gpu_sources()`, `wgpu_native.dll.lib`, `wgpu_native.dll`, and `gpu/render/{rx_nvn.cpp,rx_present_fx.cpp,rx_core.cpp,renderdoc_app.h}` are excluded from compilation, linkage, and staging, while `host/rx_nowgpu.c` compiles stub `wgr_*` entrypoints so only the Vulkan backend (`RX_BACKEND=vulkan`) renders.

---

## 2. Compiled & Embedded Component Census (Windows On-Device Build)

### 2.1 `host_srcs` (`nx2/build.py` lines 867–875, compiled into `relink-game.exe`)

On Windows (`LINUX = False`, `RX_PGO` unset, `WGPU_NATIVE` unset so `have_wgpu = False`), `nx2/build.py` compiles **exact `41` C source files** under `host/` (plus **8 `host/*.h` headers**, header-included `gpu/render/{rx_nvn.h,nvn_api.h}` and `gpu/vk/{dlss_math.h,vk_api.h}`, and the linked Win32 manifest resource from `nx2/win_manifest.py`), while excluding `host/pgo_rt.c` and all `host/posix/*.c` / `host/posix/*.h` files:

| File / Group | Count | Declared provenance / file-header licence | Windows build role & notes |
| --- | --- | --- | --- |
| `host/*.c` shared with Linux (excluding `pgo_rt.c`) | 38 `.c` | Base ProjectReLink (`GPL-3.0-or-later`) / TOTKPort `a64-kit/hos/` (`GPL-3.0-or-later`); specific embedded attributions below | Host OS / HLE runtime (`relink-game.exe`). |
| `host/display.c` | 1 `.c` | TOTKPort `hos/display.c` + ProjectReLink (`GPL-3.0-or-later`) | Native Win32 window, DPI, cursor capture, and fullscreen surface (`HWND`); Windows-only (excluded on Linux). |
| `host/mf_av1.c` | 1 `.c` | ProjectReLink (`GPL-3.0-or-later`) | Windows Media Foundation AV1 MFT decoder (`Microsoft.AV1VideoExtension`) for `host/nn_video.c`; Windows-only (excluded on Linux). |
| `host/rx_nowgpu.c` | 1 `.c` | ProjectReLink / EvilOOT (`GPL-3.0-or-later`) | Stub `wgr_*` symbols when `WGPU_NATIVE` is absent so `relink-game.exe` links cleanly with Vulkan-only rendering; Windows-only. |
| `host/mingw_msvc_shims.c` | (1 of 38 above) | ProjectReLink (`GPL-3.0-or-later`) | Active under `__MINGW32__` (`llvm-mingw`): supplies `_fltused`, `__security_cookie`, `__security_check_cookie`, and `__report_rangecheckfailure` expected by MSVC-compiled static FFmpeg archives. Empty translation unit under MSVC. |
| `host/msvc_oldnames.c` | (1 of 38 above) | ProjectReLink (`GPL-3.0-or-later`) | Active under `_MSC_VER && !__MINGW32__`: emits `/alternatename` linker directives (`close`, `fdopen`, `isatty`, `tempnam`) replacing legacy `oldnames.lib` for static FFmpeg. Dummy `typedef` under `llvm-mingw`. |
| `host/nvdrv.c` | (1 of 38 above) | suyu `nvdrv` (`GPL-2.0-or-later`) + switchbrew "NV services" + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`. |
| `host/nn_hid.c` | (1 of 38 above) | ReLink (`GPL-3.0-or-later`) + Eden `sdl_driver.cpp` rumble mapping (`GPL-3.0`) + MacNativeGames `2d0f0f0` (`MIT`) + `totk-pc-recomp` (`MIT`) | Compiled in `host_srcs`. |
| `host/mods.c` | (1 of 38 above) | SkyboundTotk (`NotRexed/SkyboundTotk a64-kit/hos/mods.c`, `MIT`) + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`. |
| `host/nvn_native.c` | (1 of 38 above) | d2r-mobile / MacNativeGames NVN layer (`MIT`) + ReLink (`GPL-3.0-or-later`) | Includes `gpu/render/rx_nvn.h` (`MIT`/`zlib`) and `gpu/render/nvn_api.h` (`MIT`, `Copyright (c) 2020 h1k421`). |
| `host/nvn_layout.c` | (1 of 38 above) | d2r-mobile / MacNativeGames (`MIT`) + deko3d `dk_image.cpp` (`zlib`, Copyright (C) 2018-2020 fincs) + ReLink (`GPL-3.0-or-later`) | Includes `gpu/render/rx_nvn.h` (`nvn_api.h`). |
| `host/hos_thread.c` | (1 of 38 above) | MacNativeGames / `totk-pc-recomp` design attribution (`MIT`) + ReLink (`GPL-3.0-or-later`) | Compiled in `host_srcs`. |
| `host/zstd_native.c` | (1 of 38 above) | ReLink-authored (`GPL-3.0-or-later`); transcription of lifted guest loop | Uses no `third_party/zstd` code. |
| `host/*.h` | 8 `.h` | ReLink (`GPL-3.0-or-later`) | `hos.h`, `hos_mapped_pages.h`, `hos_motion.h`, `hos_paths.h`, `hos_relaunch.h`, `hos_sdl.h`, `hos_stick.h`, `prompts.h`. (`host/posix/*.c` and `host/posix/*.h` are **excluded** on Windows.) |
| `gpu/render/rx_nvn.h`, `gpu/render/nvn_api.h` | 2 `.h` (header-included) | `nvn_api.h`: `MIT` (`Copyright (c) 2020 h1k421`, adapted by `jhaizhou`, `d2r-mobile` / `MacNativeGames`); `rx_nvn.h`: `MIT` + `deko3d` layout declarations (`zlib`) | Header-included by `host/{nvn_native.c,nvn_layout.c}` and `gpu/vk/{vk_api.h,vk_formats.cpp,vk_replay.cpp}`; `gpu/render` included in `vdeps`. (`gpu/render/{rx_nvn.cpp,rx_present_fx.cpp,rx_core.cpp,renderdoc_app.h}` remain excluded when `WGPU_NATIVE` is unset.) |
| `nx2/win_manifest.py` → `relink_manifest.res` | 1 `.res` (linked) | ProjectReLink (`GPL-3.0-or-later`) | Generates Win32 `RT_MANIFEST` resource (`ReLink.Game`, `activeCodePage=UTF-8`, `requestedExecutionLevel=asInvoker`) linked into `relink-game.exe` (`nx2/build.py` line 1174). |

Exact **41** `host/*.c` files compiled on Windows: `display.c`, `hos_hostcall.c`, `hos_main.c`, `hos_mem.c`, `hos_relaunch.c`, `hos_sdl.c`, `hos_setjmp.c`, `hos_svc.c`, `hos_thread.c`, `hos_update.c`, `mf_av1.c`, `mingw_msvc_shims.c`, `mkw_glue.c`, `mods.c`, `mods_exefs.c`, `mouse_native.c`, `msvc_oldnames.c`, `names_native.c`, `nn_applet.c`, `nn_audio.c`, `nn_audio_in.c`, `nn_codec.c`, `nn_diag.c`, `nn_fs.c`, `nn_gs.c`, `nn_hid.c`, `nn_libc.c`, `nn_os_sync.c`, `nn_syncpt.c`, `nn_vi.c`, `nn_video.c`, `no_wgpu_stubs.c`, `nvdrv.c`, `nvn_layout.c`, `nvn_native.c`, `oot_wheel.c`, `pad_sdl.c`, `prompts.c`, `rx_backend.c`, `rx_nowgpu.c`, `zstd_native.c`.

Excluded on non-PGO Windows builds: `host/pgo_rt.c` (only when `RX_PGO=gen` or `RX_VK_PGO=gen`), `host/posix/{win32_posix.c,display_sdl.c,linux_stubs.c,prof.c,gdi_posix.c}`, and `host/posix/*.h`.

### 2.2 `a64-kit rt` (`third_party/a64-kit/rt/` and lifted runtime in `relink-game.exe`)

| File / Source | Licence / provenance | Windows build role |
| --- | --- | --- |
| `third_party/a64-kit/rt/a64.h`, `third_party/a64-kit/rt/a64_rt.c` (rewritten via `nx2/rtgen.py`) | `GPL-2.0-or-later` / `GPL-3.0-or-later` (`third_party/a64-kit/lift/suyu/arm64_to_c.h`, `third_party/a64-kit/NOTICE.TOTKPort.md`) | Compiled into `relink-game.exe`; `a64.h` included by `host_srcs` and lifted C. |
| Generated lift runtime files (`a64_table.c`, `a64_hooks.c`, `a64_suyu.c`, `a64_stubs.c`, `hos_image.c`, `nvn2_exports.c`, `code_*.c`), including `nx2/oot_wide.py` patches | `GPL-2.0-or-later` / `GPL-3.0-or-later` (from `suyu/arm64_to_c.h` + `nx2/lift.py`); `nx2/oot_wide.py` (`oot_wide.install(L, img)`) injects widescreen/ultrawide C referencing sites from `NX2navi` (`MIT`, `"The matrix-update, UI and movie sites: Copyright (c) 2026 Ivan0xFF"`) | Compiled on device into `relink-game.exe`. |

### 2.3 `opus` (`third_party/opus/`, libopus 1.5.2, compiled into `relink-game.exe`)

- **Files compiled:** **137 `.c` files** listed in `third_party/opus/sources.txt` (`celt/`, `silk/`, `silk/float/`, `src/`), plus **64 `.h` headers** included via `-I` (`third_party/opus/include` included by `host/nn_codec.c`). Four demo/test `.c` files in `third_party/opus/` are not listed in `sources.txt` and are not compiled.
- **Licence:** **BSD-3-Clause** (`third_party/opus/COPYING` + IETF royalty-free patent licence disclosures IPR 1524, 1914, 1526; copyright notices from Xiph.Org Foundation, Skype Limited, CSIRO, Jean-Marc Valin, Timothy B. Terriberry, Gregory Maxwell, Mark Borgerding, Erik de Castro Lopo, Koen Vos, Vidyo, Google Inc., Octasic Inc., Mozilla Corporation, Amazon, and Parrot).

### 2.4 `vk_jobs` (`nx2/build.py` lines 229–242, 978–1055, compiled into `relink_vk.dll`)

On Windows (`LINUX = False`, `RELINK_NGX_SDK` unset, `RX_VK_PGO` unset, `RELINK_VK_PREBUILT_OFF=1`), `nx2/build.py` compiles **exact `212` C/C++ translation units** into `relink_vk.dll` (2 fewer than Linux's 214 because Linux appends `host/posix/{win32_posix.c,gdi_posix.c}`, whereas Windows links Win32 `user32`, `gdi32`, and `ole32` directly):

| Subset | Compiled files | Headers / uncompiled | Declared licence(s) in file headers & provenance |
| --- | --- | --- | --- |
| `gpu/vk/eden/` | 143 `.cpp` | 55 `.h`/`.inc` (`logic_operation_three_input_lut3.py` is `WTFPL` and **not** compiled) | **198** C/C++ files total: **123** `GPL-2.0-or-later` (yuzu); **64** `GPL-3.0-or-later` + `GPL-2.0-or-later` (Eden + yuzu); **8** `GPL-3.0-or-later` (7 Eden, with `lower_to_maxwell.h` noting Mesa NAK `sm70_encode.rs` `MIT` reference, plus 1 Orchid `oot_visual_workaround.h` `GPL-3.0-or-later`); **3** ReLink-authored files (`matrix_multiply_nx2.cpp`, `register_map_nx2.cpp`, `mma_layout.h`) under root `GPL-3.0-or-later`. |
| `gpu/vk/sirit/` | 20 `.cpp` (19 non-empty + 0-byte `stream.cpp`) | 3 `.h` (`sirit.h`, `common_types.h`, `stream.h`) | All 22 non-empty `.cpp`/`.h` files carry `3-Clause BSD License` (`BSD-3-Clause`, `Copyright (c) 2019 sirit` / `2021 sirit`), including Eden's mesh-shader additions in `sirit.h` and `misc.cpp`. **Discrepancy flagged for R30:** `gpu/vk/sirit/LICENSE` contains `AGPL-3.0` text and `gpu/vk/sirit/LICENSE.txt` contains `GPL-3.0` text. |
| `gpu/third_party/suyu/video_core/textures/` | 2 `.cpp` (`decoders.cpp`, `astc.cpp`) | 4 `.h` | `GPL-2.0-or-later` / `GPL-3.0-or-later` (yuzu / suyu) + `Apache-2.0` (`Copyright 2016 The University of North Carolina at Chapel Hill`) in `astc.cpp`. |
| `gpu/third_party/astcenc/` (v5.7.0, `baff485`) | 22 `.cpp` | 13 `.h` | `Apache-2.0` (`SPDX-License-Identifier: Apache-2.0` on all 35 files; `LICENSE.txt` preserved). |
| `gpu/vk/*.cpp` (excluding `vk_ngx_msvc_rt.cpp`) | 25 `.cpp` | 51 `.h` + 37 shader `.comp`/`.vert`/`.frag`/`*_spv.h` | ProjectReLink (`GPL-3.0-or-later`), with `totk-pc-recomp` (`MIT`) design in `vk_texture.*`, `vk_xfer.cpp`, `vk_bank.cpp` and Fast Travel mod (`MIT`, `oots2-release`) destination list in `oot_tp_places.h`. (`vk_ngx_msvc_rt.cpp` is excluded when `RELINK_NGX_SDK` is unset.) |
| `gpu/vk/third_party/ffx_api/` | 0 (header-only) | 4 `.h` (`ffx_api.h`, `ffx_api_types.h`, `ffx_upscale.h`, `vk/ffx_api_vk.h`) | `MIT` (`Copyright (C) 2024 Advanced Micro Devices, Inc.`, `LICENSE.txt`). Optional runtime `amd_fidelityfx_vk.dll` (`MIT`, accompanied by `LICENSE-FidelityFX.txt` when present in external `third_party/ffx`) is loaded dynamically via `LoadLibrary` if present and is **never** bundled in OOT-Universal Windows release packages (nor are `vcrt/{msvcp140.dll,vcruntime140.dll,vcruntime140_1.dll}`). |
| `gpu/vk/compat/` & `gpu/compat/` | 0 (header-only) | 23 `.h`/`.hpp` | `GPL-2.0-or-later` / `GPL-3.0-or-later` (yuzu/suyu/Eden/Dolphin/Citra/PPSSPP/Gekko/ReLink), `BSD-3-Clause AND GPL-2.0-or-later` (`bit_field.h`), `CC0-1.0` (`alignment.h`), and `BSL-1.0` (`container_hash.h`, Boost Software License 1.0). |

### 2.5 `stb` Single-File Libraries on Windows

| File | Upstream pin | Windows status | Licence |
| --- | --- | --- | --- |
| `gpu/third_party/stb_dxt/stb_dxt.h` | `nothings/stb` v1.13 (`48fb1c9709f973041a7e6992d720ac625266cdd3`) | **Compiled** into `relink_vk.dll` via `gpu/vk/vk_texture.cpp` | `MIT OR Unlicense` (Public Domain; Sean Barrett 2017) |
| `third_party/stb/stb_truetype.h` | `nothings/stb` v1.26 (`f58f558`) | **Not compiled on Windows** (included only by Linux `host/posix/gdi_posix.c`; Windows `vk_menu.cpp` uses Win32 GDI32 directly) | `MIT OR Unlicense` (retained in `NOTICE.txt` for cross-platform bundle parity) |

### 2.6 Embedded Assets (`vk_menu.cpp` → `relink_vk.dll`)

- `assets/fonts/Rubik-{Regular,Medium,Bold,ExtraBold}.ttf` (embedded into `relink_fonts.h` by `nx2/fonts_embed.py`): **SIL Open Font License 1.1** (`OFL-1.1`, `assets/fonts/OFL-Rubik.txt`, Copyright 2015 The Rubik Project Authors).
- `assets/relink.png` (embedded into `relink_logo.h` by `nx2/logo_rgba.py`): ProjectReLink (`GPL-3.0-or-later`).

### 2.7 Three SHA-Pinned `RX_CPM` Header-Only Packages

| Package | Version / Tag | Pinned Repo & Commit SHA | Licence |
| --- | --- | --- | --- |
| `Vulkan-Headers` | `v1.4.345` | `KhronosGroup/Vulkan-Headers` @ `74d8a6cb930c68ef617b202c3ff3c59d919e086b` | `Apache-2.0` |
| `SPIRV-Headers` | `vulkan-sdk-1.4.341.0` | `KhronosGroup/SPIRV-Headers` @ `04f10f650d514df88b76d25e83db360142c7b174` | `MIT`-style |
| `VulkanMemoryAllocator` | `v3.3.0` | `GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator` @ `1d8f600fd424278486eade7ed3e877c99f0846b1` | `MIT` |

---

## 3. Runtime DLLs, CPM `FFmpeg`, On-Device Compiler Toolchain (`llvm-mingw`) & Win32 System Libraries

| Dependency | Mechanism in Windows build & package | Licence | Shipping / packaging rule |
| --- | --- | --- | --- |
| `SDL2.dll` (`sdl2-compat 2.32.74`) & `SDL3.dll` (`SDL 3.4.20`) | Pinned in `third_party/sdl2/VERSION.txt` (`libsdl-org/sdl2-compat` `release-2.32.74` `win32-x64` and `libsdl-org/SDL` `release-3.4.20` `win32-x64`). `SDL2.dll` (`sdl2-compat`) loads `SDL3.dll` from beside the executable (`nx2/build.py` lines 1198–1210, `nx2/make_game.py` line 50). Permitted optional members in `OPTIONAL_WINDOWS_RELEASE_FILES`. | `zlib` (`third_party/sdl2/LICENSE.txt`, Copyright (C) 1997-2026 Sam Lantinga) | Verbatim `zlib` notice embedded in `licenses/NOTICE.txt` (Sections 12 and 14), satisfying binary attribution whether `SDL2.dll` / `SDL3.dll` are staged beside `relink-game.exe` or packaged in a Windows release directory. |
| CPM `FFmpeg` (`avcodec.lib`, `swscale.lib`, `swresample.lib`, `avutil.lib`; or shared `<lib>-*.dll` under `bin/` on LGPL cross-builds) | Discovered from `RX_CPM/ffmpeg/<ver>` (`nx2/build.py` lines 476–480, 1177–1178, 1192–1197) and linked into `relink-game.exe` for `host/nn_video.c` VP8/VP9/video decoding (while AV1 movies use Windows Media Foundation via `host/mf_av1.c`). `relink_vk.dll` does **not** link FFmpeg. | `LGPL-2.1-or-later` or `GPL-2.0-or-later` / `GPL-3.0-or-later` depending on FFmpeg build options | `relink-game.exe` is compiled on the owner's device (`R28`, never distributed prebuilt) and its combined work is `GPL-3.0-or-later`; if any FFmpeg archive or DLL is ever distributed in a toolchain/CPM bundle, include its exact `ffmpeg -buildconf` notice and matching LGPL/GPL text. |
| `llvm-mingw-20261104-ucrt-x86_64` | Pinned in `scripts/make_setup_parts.py` line 31 (`https://github.com/mstorsjo/llvm-mingw/releases/download/20261104/llvm-mingw-20261104-ucrt-x86_64.zip`, SHA-256 `552191b5754c49a5a20723276a6fc56541ea1922c4c50b7b669022333fc1b40f`, `191,037,046` bytes). Invoked via `RELINK_MINGW` (`third_party/a64-kit/tools/toolchain.py`: `--target=x86_64-w64-mingw32 -fuse-ld=lld -static -lc++ -lunwind`), statically linking `libc++`, `libunwind`, `compiler-rt`, `mingw-w64` UCRT import stubs, and `winpthreads` so no toolchain DLLs ship beside `relink-game.exe` or `relink_vk.dll`. | Clang/LLD/`libc++`/`libunwind`/`compiler-rt`: `Apache-2.0 WITH LLVM-exception`; `mingw-w64` CRT/headers & `winpthreads`: `ZPL-2.1`, `MIT`, `BSD`, and public domain | Fetched on device with user toolchain consent (`R28`); verbatim Apache-2.0 and LLVM Exception texts are embedded in `licenses/NOTICE.txt` (Sections 8 and 14). |
| MSVC / Windows SDK / UCRT & Win32 OS DLLs (`ucrtbase.dll`, `kernel32.dll`, `user32.dll`, `gdi32.dll`, `winhttp.dll`, `winmm.dll`, `advapi32.dll`, `ole32.dll`, `shell32.dll`, `dbghelp.dll`, `bcrypt.dll`, `mfplat.dll`, `vulkan-1.dll`, `vcruntime140*.dll`, `msvcp140.dll`) | Dynamically imported from Windows OS (`HOST_LIBS` + Media Foundation libs + `LoadLibraryA("vulkan-1.dll")`), or linked against a locally installed Visual Studio / Windows 11 SDK only when `RELINK_MSVC=1` (`nx2/make_game.py` line 676). | Microsoft Windows OS / Windows SDK / Visual C++ Runtime / Khronos Vulkan ICD loader (`Apache-2.0` / `MIT`) | **Never bundled or redistributed** in OOT-Universal packages (`nx2/make_game.py` line 676); qualify at runtime as Operating System / Compiler "System Libraries" under GNU GPL v3 Section 1. |
| `save-relay` (`v1.0.0-rc.4`, `iannitram/save-relay` @ `fe0615c703a27c59b9ec7abd56fe958af761978a`) | Embedded pure-Rust library via `oot-saves` and optional companion binary (`save-relay.exe` + `save-relay.exe.sha256`). | `MIT` | Optional companion binary wired in `oot-package` / `oot-install`; MIT attribution recorded in `licenses/NOTICE.txt`. |
| Wave 18 adapted `oot-platform-support` modules | `vk_readback_early.rs`, `vk_rt_fetch.rs` (`3c8fcf6b923e8b7ee598cdd9102a62543b50f390`, `8283a504fe51615bffe6a881122428d58ae2cc71`), `deck_haptics.rs` (`7fb87115b2963d8733b975080c78a45c937ae0f1`, `valve-steamcontroller-Zlib.txt`). | `GPL-3.0-or-later`, `Zlib` | Full attributions and pinned commit SHAs recorded in `licenses/NOTICE.txt`. |

---

## 4. Packaged Windows Rust Application Binaries (`oot-universal.windows-app.v1`)

`oot_package::windows::stage_windows_release_dir` packages up to four Windows Rust PE executables (compiled for `x86_64-pc-windows-msvc` under `GPL-3.0-only`, root [`LICENSE`](../LICENSE)) together with `package.manifest`, `licenses/NOTICE.txt` (`oot_package::EMBEDDED_NOTICE`), and `icons/oot-universal*.{ico,png}`:

- `oot-universal.exe` (required; built from `crates/launcher` binary `oot-launcher`; delegates to sibling `oot-launcher-ui.exe` on interactive graphical runs unless `--headless` or batch CLI flags are passed)
- `oot-launcher-ui.exe` (optional; built from `crates/launcher-ui`, Slint `1.18.1` software renderer + `winit` `0.30.13` + `gilrs` `0.11.2`)
- `oot-steam.exe` (optional; built from `crates/steam`)
- `oot-install.exe` (optional; built from `crates/package`)

### 4.1 Non-GUI Windows Rust Crate Closure (`oot-universal.exe`, `oot-steam.exe`, `oot-install.exe`)

Verified via `cargo tree --locked -p oot-launcher -p oot-steam -p oot-package --target x86_64-pc-windows-msvc -e normal,no-proc-macro`:

- Exact 16 external crates (subset of Section 13 of `licenses/NOTICE.txt`, with Unix-only `libc` omitted on Windows): `ruzstd 0.9.1` (`MIT`), `twox-hash 2.1.5` (`MIT`), `sha2 0.10.9` (`MIT OR Apache-2.0`), `digest 0.10.7` (`MIT OR Apache-2.0`), `block-buffer 0.10.4` (`MIT OR Apache-2.0`), `crypto-common 0.1.7` (`MIT OR Apache-2.0`), `cpufeatures 0.2.17` (`MIT OR Apache-2.0`), `generic-array 0.14.7` (`MIT`), `typenum 1.20.1` (`MIT OR Apache-2.0`), `cfg-if 1.0.5` (`MIT OR Apache-2.0`), `serde 1.0.229` (`MIT OR Apache-2.0`), `serde_core 1.0.229` (`MIT OR Apache-2.0`), `serde_json 1.0.154` (`MIT OR Apache-2.0`), `itoa 1.0.19` (`MIT OR Apache-2.0`), `zmij 1.0.23` (`MIT`), and `memchr 2.8.3` (`Unlicense OR MIT`).
- Adapted peer modules in `oot-platform-support` (linked into `oot-universal.exe`, `oot-launcher-ui.exe`, and `oot-install.exe`), including `crates/platform-support/src/windows_fossilize.rs` adapted from `pixl27/ProjectReLink` `host/steam_shader_env.h` @ `6522f22aff59a933339404b77c321ff93d752c86` (`GPL-3.0-or-later`), plus the cross-platform adapted modules documented in Section 13 of `licenses/NOTICE.txt` (including Wave 19 MIT modules `pad_layout.rs`, `frame_pacing.rs`, `vk_image_budget.rs`, `metal_rt_lossy.rs`, and `metal_pin.rs`, Wave 19.4 `no_game_data` / Android ELF64 16 KiB / macOS arm64 Mach-O preflight verifiers in `oot-package`, Wave 20 modules `gpu_caps.rs`, `cpu_level.rs`, `screen_fit.rs`, `android_screen.rs`, `android_fold.rs`, `metal_texview_cache.rs`, and extended `android_runtime.rs`, Wave 21 MIT modules `display_runtime.rs`, `aspect.rs`, `envflag.rs`, `output_guard.rs` wired into `oot-package`, and `metal_shared_page_guard.rs`, and Wave 22 MIT modules `android_placement.rs` (`e2724c0dbbc0d0e09f7b687751c401389c3fddeb`, `5d403cb8482ff1f558d18790abf856a815b4292d`), `android_perf_hint.rs` (`1a74d0237568b46afbb250d78b856e2802a4acc1`), `android_game_mode.rs` (`0315d5f5a9451b46867888ef4bdf0faef153e678`), `android_proof.rs` (`b9766eba18fad132cf24f34225b66f62abd141dc`), `toolchain_check.rs` + `oot_package::toolchain_preflight` (`f4e47bcb65a96cc15617c1153af1fcac54255f53`), and `metal_framegen_cadence.rs` (`80d92a13282b07a49d2592119c0135dcdfdc4334`), and Wave 23 MIT modules `android_gpu.rs` (`e878a30806f77968fd2a72ff43f97d4f664cc291`), `device_targets.rs` (`4bdfc1aac0d6ca476216d51ee42db6c4516c44b6`, `potn-dev#384`), `android_thermal.rs` (`34c044be346e1a7e271c9aec1c7d81fff3b43943`, `Nycolazs/ACNHRecomp`, `cesar527/ACNHRecomp`), `vblank_pacing.rs` & `windows_timing.rs` (`3b52cf8ee1042862d30210016441cfd4258321d7`, `37d70d33315fb87366830254307a64bbe146e2a2`), and `compile_budget.rs` + `oot_build_probe::job_budget` (`ac5ebddf2aeca7b3f6c97aab997cc1179ec525ee`), and Wave 24 MIT modules `linux_bench.rs` (`ecf952f4e09f8b400c8d7f50244683b64847f005`), `input_script.rs` (`d751b0db5852f7a4e5aa3c204b32a0676e1d0ae0`, `5695238342ae949d198a9d0b67d0baebbaf38d6b`), `macos_mach.rs`, `macos_app_bundle.rs`, & `oot_package::macos_bundle_preflight` (`ca0ab9e35d11ad0a43b530a4b87e98b520fbc98a`, `ea31294e1baf939acffaf97957c923eb217bebd8`, `434b9378e31f618f7d549ea7cfba3f5f945841ba`), `build_version.rs` & `oot_package::version_preflight` (`322aaaaaa3e55e726f6033470867fb987748197a`), and `stage_stamp.rs`, `ffi_header.rs`, & `oot_build_probe::abi_and_stage` (`c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b`, `cd94661cd5e274bf7afdfa5dbc17c45119c9acc7`, `5b47dd61e27f255d181e83ae1bf67313c82a7e4a`), and Wave 25 MIT modules `cli_scanner.rs` (`11d8efa97a1449607c47964aca74d8081c3d6178`, `3b0157b645b7f4046533e916170eb774022886df`), `game_root.rs` (`58d6295c645ed35c263ff12659e37634fe58eccb`), `player_assemble.rs` & `oot_package::linkage_preflight` (`34a0e686e569463c667a416c99fe41ea2ad5ab49`, `7b3a12fae6c93d86edfa3a6766858124e61a6d35`, `6667a5b64fefb5b578577559e9590c0a019f0042`), and `spdx_licences.rs` & `oot_package::licence_preflight` (`9865fbaf36fc6b11f19053085d080036cc8d6a69`), and Wave 26 MIT modules `fsutil.rs` (`0d88f99d5eaac9b09c9f043de0c289f7000a85d4`), `atomic_io.rs` (`aa61feb0949596a9c03f49a81f70c931f1bbc410`, `craft-libs` @ `f3327e14ca55e6ff65ab82e629917b38a6590e3a`, `ArtCraft Team`), `dir_link.rs` (`90cb2aa6ba2caecd6820ddecb2fc1f9c5b008034`), `run_logs.rs` (`2b18fc6c8d4924a57c61aa35b9f066bfb93675cf`, `67d1856a2fcc89562e0f04e8e62eddbf3eeab2cb`, Howard Hinnant public-domain `civil_from_days`), `staged_backup.rs` (`73bd18389b1fe31d080c07c7a636b5fc2bc9dd2f`), and `buildtools_pins.rs` & `oot_build_probe::pinned_tools` (`cc2b9fe01c00ee4cc5161f312b50e64a27718adc`), and Wave 27 MIT modules `app_dirs.rs` (`58d6295c645ed35c263ff12659e37634fe58eccb`, `c3d3763ba060b4d6d61c2c48bd0133d5218490c3`, `6667a5b64fefb5b578577559e9590c0a019f0042`), `settings_store.rs` (`e918628f1b1ef6f14f06e9b9027c853141fe83fa`, `8493996abe474607d857ff86174721037d12252d`, `380cfc96977234823869db94bfd485f58b08117f`, `b401725558ac4a5838c09a358ccab9a16c5b270b`), `device_profile.rs` (`b4f4adfa06786d1d8b642afdcb12b8213b8432bf`, `5c07e57466289c41d5272c94999bbaccc9c9635a`, `6667a5b64fefb5b578577559e9590c0a019f0042`, `potn-dev#384`), `bug_report_zip.rs` (`b91bf2fb1821a863c8521c8e66913c4fa3df1d77`, `f64fef1ab4709cafb368fc658c26cab0404d7ec8`), and `oot-steam` `vdf_compat.rs` (`bc0287ef8c9f5ac38e7cd844535ff87a765fc2fc`, `1ad006f557906f487e50123c3a70ebd37a303926`, `333e784f9264737c218d94039145a8b768e63454`, `b401725558ac4a5838c09a358ccab9a16c5b270b`)).
- **Wave 28 (`#479`–`#483`) 1.0 Software Code-Freeze wiring closure:** Wires the existing Wave 19–27 `oot-platform-support` and `oot_steam::vdf_compat` modules into `oot-universal.exe`, `oot-launcher-ui.exe`, `oot-steam.exe`, `oot-install.exe`, and `oot-session` (`app_dirs_settings.rs`, `device_defaults.rs`, `session_diagnostics.rs`, `staged_backup_hook.rs`, `preflight_closure.rs`, `diagnostics.rs`, `display_defaults.rs`, and `oot-steam` `vdf_compat` wiring). Zero new external crate dependencies added; the exact 16 non-GUI external crates listed above remain unchanged.


### 4.2 Additional Windows GUI Crate Closure (`oot-launcher-ui.exe`)

Verified via `cargo tree --locked -p oot-launcher-ui --target x86_64-pc-windows-msvc -e normal,no-proc-macro`:

| Crate group | Versions | Licence | Notes & attribution |
| --- | --- | --- | --- |
| `slint`, `i-slint-core`, `i-slint-common`, `i-slint-backend-selector`, `i-slint-backend-winit`, `i-slint-renderer-software` | `1.18.1` | `GPL-3.0-only` (selected from `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0`) | Copyright (c) SixtyFPS GmbH; full GNU GPL v3 text in `NOTICE.txt` Section 1. |
| `gilrs`, `gilrs-core` | `0.11.2`, `0.6.8` | `Apache-2.0 OR MIT` | Windows XInput / WinMM controller support (Copyright (c) Arvamer and gilrs Contributors). |
| `winit`, `unicode-linebreak` | `0.30.13`, `0.1.5` | `Apache-2.0` | Win32 windowing and event loop; full Apache-2.0 text in `NOTICE.txt` Section 8. |
| `windows`, `windows-core`, `windows-collections`, `windows-future`, `windows-link`, `windows-numerics`, `windows-result`, `windows-strings`, `windows-sys`, `windows-targets`, `windows-threading`, `windows_x86_64_msvc` | `0.62.2` (`windows`, `windows-core`), `0.3.2` (`windows-collections`, `windows-future`), `0.2.1` (`windows-link`, `windows-threading`), `0.3.1` (`windows-numerics`), `0.4.1` (`windows-result`), `0.5.1` (`windows-strings`), `0.52.0` & `0.61.2` (`windows-sys`), `0.52.6` (`windows-targets`, `windows_x86_64_msvc`) | `MIT OR Apache-2.0` | Microsoft `windows-rs` Win32/COM import bindings (Copyright (c) Microsoft Corporation). |
| `clipboard-win`, `error-code` | `5.5.0`, `3.4.0` | `BSL-1.0` | Pulled in on Windows by `arboard 3.7.0` (Copyright (c) Douman). Full verbatim Boost Software License 1.0 text is embedded in `licenses/NOTICE.txt` Section 14. |
| `muda`, `crossbeam-channel`, `keyboard-types` | `0.19.3`, `0.5.17`, `0.7.0` | `Apache-2.0 OR MIT` / `MIT OR Apache-2.0` | Windows menu, channel, and keyboard event helpers (The Tauri Programme within The Commons Conservancy; The Crossbeam Project Developers; Pyfisch). |
| Cross-platform rendering, font, SVG, image, layout, and ICU4X crates | Same versions as `NOTICE.txt` Section 13 (`arboard 3.7.0`, `softbuffer 0.4.8`, `tiny-skia 0.12.0`, `icu_* 2.4.0`, `parley 0.11.1`, `harfrust 0.12.0`, `swash 0.2.11`, `skrifa 0.44.0`/`0.50.0`, `resvg 0.48.1`, `image 0.25.10`, `png 0.18.1`, `miniz_oxide 0.8.9`/`0.9.1`, `foldhash 0.2.0`, `slotmap 1.1.1`, `moxcms 0.8.2`, `pxfm 0.2.2`, `imgref 1.12.3`, `dpi 0.1.2`, `libm 0.2.16`, `arrayref 0.3.9`, etc.) | `MIT`, `Apache-2.0`, `BSD-3-Clause`, `BSD-2-Clause`, `Unicode-3.0`, `Zlib`, `Unlicense`, `0BSD`, `CC0-1.0` | Linux-only Wayland/X11/DBus/udev/inotify/nix/rustix crates are excluded on `x86_64-pc-windows-msvc`. All governing verbatim licence texts are embedded in `licenses/NOTICE.txt`. |
