# ProjectReLink production boundary inventory

**Audit basis:** public ProjectReLink Git object `16cba0845075868d211c63674156fa37401d852e` (v0.7.9.2), selected in [ADR 0001](../adr/0001-select-projectrelink.md). The imported Git object exists and matches the pin in `PEERS.md`. This is a source and notice review only; no proprietary copy, game asset, generated game source, private analysis or device access was used.

## What U04 proves

The Windows U04 worker compiles the pinned AArch64 emitter/lifter against authored instructions, compiles and loads the resulting DLL, and invokes the generated callback through a versioned Rust-owned function table. `ADD` verifies callback execution; `STR` and `LDR` round-trip eight bytes in Rust-owned scratch memory and reject an out-of-range offset. The worker and Rust publication layer check the resulting DLL and bounded SHA-256 record before promoting a generation. Worker output is staged and removed on failure/cancellation; prior verified output is retained. See [`tools/probes/shared-library/README.md`](../../tools/probes/shared-library/README.md), [`crates/build/src/lib.rs`](../../crates/build/src/lib.rs), and the [base decision](../adr/0001-select-projectrelink.md).

This establishes a narrow Windows C ABI, compiler invocation and publication path for synthetic code. It does not build the game, validate ReLink's full toolchain, prove that a production DLL is portable, execute host services, or establish behavior on SteamOS, macOS, iOS or Android.

## Selected public build pipeline and inputs

At the pin, the documented entry point is `nx2/make_game.py`; it validates an input `.nup` or `romfs`/`exefs`, then calls `nx2/lift.py` and `nx2/build.py`. The latter compiles lifted C with the a64-kit runtime and `host/`, then links the game executable or DLL. This complete flow requires real game input and is outside this repository's safe checks. `nx2/build.py` separately supports a Vulkan-only build, but its renderer and host are still production ReLink code and this audit did not build or run them.

Build dependencies declared in the pinned README and source include Python 3 with `lz4`, `numpy`, `capstone`, `unicorn >=2.1,<2.2`, and `zstandard`; LLVM/Clang via the `llvm-mingw` toolchain (Windows target); Vulkan headers and FFmpeg from CPM-layout inputs for the Vulkan backend; and .NET 9 for the launcher. Source also references SDL2, Vulkan, FFmpeg (`avcodec`, `swscale`, `swresample`, `avutil`), optional NVIDIA NGX SDK, and pinned workflow checkouts for Vulkan-Headers, SPIR-V-Headers and VulkanMemoryAllocator. The Windows workflow builds the launcher/setup and Vulkan DLL, but does not perform a game build. The README says the player package brings Python, compiler and prebuilt third-party files; local source builds need those separately.

The source repository does not provide a single lockfile that pins every Python package and every optional CPM/prebuilt binary used by a player build. Exact installed package versions, SDK provenance for an arbitrary local build, and reproducibility of all release parts remain unverified. Workflow commit pins establish the checked-out GitHub Actions revisions, not the provenance of release payloads or a complete software bill of materials.

## Notices and file-level reuse ledger

ProjectReLink's root `LICENSE` and `NOTICE.md` declare GPL-3.0-or-later and its Longshot/Hookshot lineage. `third_party/a64-kit/NOTICE.TOTKPort.md` and adjacent file notices identify mixed licenses and origins. Keep the source's full notices and per-file notices with any future import; do not flatten the ledger to one root license. Evidence at the pin includes:

| Source location | Declared provenance/license in pinned source | Reuse status here |
|---|---|---|
| `third_party/a64-kit/lift/a64emit.cpp`, `third_party/a64-kit/lift/suyu/arm64_to_c.h` | Emitter GPL-2.0-or-later file notice; suyu translator GPL-2.0-or-later with upstream source commit in `third_party/a64-kit/NOTICE.TOTKPort.md` | Emitter/lifter inputs are read transiently by the synthetic Windows probe; no donor source is copied into this repo. |
| `third_party/a64-kit/lift/a64emit.py`, `third_party/a64-kit/lift/a64_lift.py` | a64-kit/TOTKPort provenance and ProjectReLink GPL-3.0-or-later notice | Transient probe inputs only. |
| `third_party/a64-kit/gpu/third_party/suyu/` and `gpu/third_party/suyu/` | Mixed GPL-2.0-or-later and GPL-3.0-or-later per-file notices | Not imported. Renderer dependency/license closure needs a fresh file-level review before use. |
| `third_party/wgpu-native/` | MIT or Apache-2.0 per its `LICENSE.md` | Not imported. Binary provenance/build configuration not independently audited. |
| `third_party/zstd/` | BSD per adjacent `LICENSE` | Not imported. |
| `third_party/opus/` | BSD-3-Clause per `COPYING` | Not imported. |
| `third_party/sdl2/` | License text at `third_party/sdl2/LICENSE.txt` | Not imported. |
| `gpu/third_party/astcenc/` | License text at `LICENSE.txt` | Not imported. |
| `gpu/vk/sirit/`, `gpu/vk/third_party/ffx_api/` | License texts adjacent to source | Not imported. |
| `host/nvn_native.c`, `host/nvn_layout.c`, `gpu/render/rx_nvn.*` | MIT and zlib origins documented in `third_party/a64-kit/NOTICE.TOTKPort.md` | Title-specific host implementation; excluded. |
| `host/totk_zstd.c`, `gpu/render/rx_core.cpp` | MIT origins documented in the notice | Title-specific adaptations; excluded. |
| `host/hos_thread.c` | MIT-origin design attribution in the notice | Not imported. |
| `host/totk_ultrawide*.c` | GPL-3.0 location reference, code declared as ReLink-authored in the notice | Title-specific; excluded. |

This is a minimum ledger for the build and host boundary, not a legal determination or exhaustive third-party SBOM. Before importing any additional file, inspect its exact pinned file header, adjacent license, notice, and transitive linkage; record source revision and attribution at the file/import boundary. GPL obligations and compatibility must be reviewed for the actual combined distribution.

## Generic host service boundary (source map)

The recompiler's `host/` is a console-service compatibility layer, not a portable system abstraction. Public file layout shows these service families and implementation boundaries:

| Service area | Public source locations | Portability implication |
|---|---|---|
| Host lifecycle, dispatch, system calls, guest memory and threads | `host/hos.h`, `host/hos_main.c`, `host/hos_svc.c`, `host/hos_hostcall.c`, `host/hos_mem.c`, `host/hos_mapped_pages.h`, `host/hos_thread.c`, `host/hos_setjmp.c` | Depends on host ABI, address-space/protection behavior, thread scheduling and context transfer; the synthetic callback ABI does not exercise these. |
| Filesystem and content | `host/nn_fs.c`, `host/hos_paths.h`, `host/mods.c`, `host/mods_exefs.c`, `host/zstd_native.c` | Uses host files and title-specific content formats. A portable adapter needs a caller-owned root, path policy, and authenticated/versioned metadata gate; no real-copy acceptance is established by U04. |
| Input, applet, window, display and prompts | `host/nn_hid.c`, `host/nn_applet.c`, `host/nn_vi.c`, `host/display.c`, `host/hos_sdl.c`, `host/pad_sdl.c`, `host/prompts.c` | SDL and Win32/POSIX paths are present in this source. They do not establish mobile lifecycle, controller mapping or native Metal/Vulkan presentation. |
| Audio, video and codec | `host/nn_audio.c`, `host/nn_audio_in.c`, `host/nn_codec.c`, `host/nn_video.c`, `host/mf_av1.c` | Has host-specific and Windows Media Foundation code plus FFmpeg dependencies; no mobile audio/video service adapter is demonstrated. |
| Graphics device and presentation | `host/nvdrv.c`, `host/nvn_native.c`, `host/nvn_layout.c`, `host/rx_backend.c`, `host/rx_nowgpu.c`, `gpu/vk/` | NVN-facing emulation is coupled to ReLink's Vulkan renderer. Replacing the renderer with Rust/Vulkan or Metal requires an explicit service/command contract and independent conformance fixtures. |
| OS, diagnostics, update/relaunch, timing and native shims | `host/nn_os_sync.c`, `host/nn_diag.c`, `host/hos_update.c`, `host/hos_relaunch.c`, `host/hos_sdl.c`, `host/posix/`, `host/mingw_msvc_shims.c`, `host/msvc_oldnames.c`, `host/pgo_rt.c` | Several paths encode Windows or POSIX assumptions. Public source does not show a generalized mobile host contract. |

This mapping is based on names and source organization, not a call-graph audit or proof of service behavior. The complete generated game calls are unavailable by design here. The next integration increment should define narrow Rust-owned interfaces for lifecycle, copy metadata/asset reads, filesystem, input, timing, and renderer submission, then validate each with authored fixtures and fake host implementations before any production integration.

## Applicable tests and the next increment

The upstream tree has a large `nx2/test_*.py` suite and Vulkan C++ tests under `gpu/vk/tests/`; examples include `nx2/test_version.py`, `nx2/test_nup_verify.py`, `nx2/test_nup_paths.py`, `nx2/test_dll.py`, and `gpu/vk/tests/lower_test.cpp`. They are relevant indicators for version parsing, container paths, translation and renderer behavior, but their fixture provenance and whether any test opens title data were not established in this review. No upstream tests were run: there was no clearly self-contained, authored-fixture-only subset identified. Tests for actual `.nup`/ROMFS/ExeFS, lifted code, profile, shader/pipeline data or game output are excluded.

**Minimum next real-copy increment:** metadata-only acceptance from an owner-supplied copy. Define and test a bounded metadata reader that checks the program/update/build identity and required container structure before asset reads or writes. Fixtures must be authored synthetic containers, including malformed, truncated, duplicate, oversized and wrong-version cases. The existing copy gate currently validates a supplied identity tuple and synthetic fixed-byte fixture; it does not parse the real source container or inspect real assets. Only after metadata behavior is independently proven should a separately scoped asset-manifest acceptance step be planned. No title-specific asset extraction or matching belongs in this stage.

**Portable first-boot replacements:** based on this source map, the portable pieces to prototype are service interfaces and Rust-owned storage/input/clock/lifecycle adapters. ReLink's first boot also performs substantial shader/pipeline preparation and cache work in `gpu/vk/` and `nx2/build.py`; no code here proves those routines can be replaced or reused for Metal/iOS/Android. Treat shader compilation, graphics pipeline creation and cache format as platform-specific unknowns. A generic progress/cancellation state machine can be validated with synthetic work only; renderer warm-up and actual first launch remain unverified on every target.

## Explicit unknowns

- Complete dependency versions, source hashes and licenses for all downloaded release parts and arbitrary CPM caches.
- Whether the full Windows production game build is reproducible from source with documented inputs.
- Runtime behavior and exact call coverage of all host services; generated game call sites are intentionally outside this audit.
- Any mobile, macOS, iOS or SteamOS build, renderer, signing, controller, suspend/resume or first-boot performance.
- Compatibility of ReLink shader/pipeline formats or build outputs with the planned Rust runtime/Metal backends.
- A safe and authorized route for parsing actual metadata and assets; this inventory does not inspect or request a copy.
