# ProjectReLink production boundary inventory

**Audit basis:** public ProjectReLink Git object `16cba0845075868d211c63674156fa37401d852e` (v0.7.9.2), selected in [ADR 0001](../adr/0001-select-projectrelink.md). The imported Git object exists and matches the pin in `PEERS.md`. This is a source and notice review only; no proprietary copy, game asset, generated game source, private analysis or device access was used.

## What U04 proves

The Windows U04 worker compiles the pinned AArch64 emitter/lifter against authored instructions, compiles and loads the resulting DLL, and invokes the generated callback through a versioned Rust-owned function table. `ADD` verifies callback execution; `STR` and `LDR` round-trip eight bytes in Rust-owned scratch memory and reject an out-of-range offset. The worker and Rust publication layer check the resulting DLL and bounded SHA-256 record before promoting a generation. Worker output is staged and removed on failure/cancellation; prior verified output is retained. See [`tools/probes/shared-library/README.md`](../../tools/probes/shared-library/README.md), [`crates/build/src/lib.rs`](../../crates/build/src/lib.rs), and the [base decision](../adr/0001-select-projectrelink.md).

This establishes a narrow Windows C ABI, compiler invocation and publication path for synthetic code. It does not build the game, validate ReLink's full toolchain, prove that a production DLL is portable, execute host services, or establish behavior on SteamOS, macOS, iOS or Android.

## Selected public build pipeline and inputs

At the pin, the documented entry point is `nx2/make_game.py`; it validates an input `.nup` or `romfs`/`exefs`, then calls `nx2/lift.py` and `nx2/build.py`. The latter compiles lifted C with the a64-kit runtime and `host/`, then links the game executable or DLL. This complete flow requires real game input and is outside this repository's safe checks. `nx2/build.py` separately supports a Vulkan-only build, but its renderer and host are still production ReLink code and this audit did not build or run them. The pinned script also has an explicit Linux branch that targets an ELF executable and Vulkan shared library, uses SDL2 and POSIX shims, supports an optional sysroot, and resolves FFmpeg through an explicit prefix or pkg-config. This is source evidence only; SteamOS acceptance remains an owner-device check.

The pinned README and source name Python 3 with `lz4`, `numpy`, `capstone`, `unicorn >=2.1,<2.2`, and `zstandard`; LLVM/Clang via `llvm-mingw` for the Windows target; Vulkan headers and FFmpeg from CPM-layout inputs for the Vulkan backend; and .NET 9 for the launcher. Source also references SDL2, Vulkan, FFmpeg (`avcodec`, `swscale`, `swresample`, `avutil`), and optional NVIDIA NGX SDK. The Windows workflow pins checkout revisions for Vulkan-Headers, SPIR-V-Headers and VulkanMemoryAllocator. These are observed inputs, not a complete dependency closure. The Windows workflow builds the launcher/setup and Vulkan DLL, but does not perform a game build. The README says the player package brings Python, compiler and prebuilt third-party files; local source builds need those separately.

The source repository does not provide a single lockfile that pins every Python package and every optional CPM/prebuilt binary used by a player build. Exact installed package versions, SDK provenance for an arbitrary local build, and reproducibility of all release parts remain unverified. Workflow commit pins establish the checked-out GitHub Actions revisions, not the provenance of release payloads or a complete software bill of materials.

## Notices and file-level reuse ledger

ProjectReLink's root `LICENSE` and `NOTICE.md` declare GPL-3.0-or-later and its Longshot/Hookshot lineage. `third_party/a64-kit/NOTICE.TOTKPort.md` gives selected upstream attributions and license statements; file headers and checked-in license texts provide more specific evidence for some paths. This is a sample ledger of audited paths, not a complete file-level license census. Keep the source's notices with any future import; do not infer every bundled or release-provided component from the root license alone. Evidence at the pin includes:

| Source location | Declared provenance/license in pinned source | Reuse status here |
|---|---|---|
| `third_party/a64-kit/lift/a64emit.cpp` | File header says GPL-2.0-or-later and describes its `suyu/arm64_to_c.h` input | The Windows synthetic probe reads it transiently; no donor source is copied into this repo. |
| `third_party/a64-kit/lift/suyu/arm64_to_c.h` | SPDX header says GPL-2.0-or-later; notice names suyu source commit `89c5e72412b28c788557991a86f471ea3332f62a` | Transient probe input only. |
| `third_party/a64-kit/lift/a64emit.py`, `third_party/a64-kit/lift/a64_lift.py` | Paths are covered by the donor root notice; this audit did not verify separate file headers for these scripts | Transient probe inputs only. |
| `gpu/third_party/suyu/` | The notice identifies mixed GPL-2.0-or-later and GPL-3.0-or-later per-file terms. `third_party/a64-kit/gpu/third_party/suyu/` is a legacy notice path absent at the pin. | Current directory present and excluded from this import. Check notices file by file before reuse. |
| `third_party/wgpu-native/`, `third_party/zstd/` | `third_party/a64-kit/NOTICE.TOTKPort.md` describes these components and license locations, but neither path nor the cited `LICENSE.md`/`LICENSE` is present in the pinned Git tree | Not independently verified as source-tree contents; likely release/tool inputs require their own provenance check. |
| `third_party/opus/` | `third_party/a64-kit/NOTICE.TOTKPort.md` identifies libopus 1.5.2 and BSD-3-Clause; `third_party/opus/COPYING` is present, and root `NOTICE.md` names Opus in its summary | Not imported. |
| `third_party/sdl2/` | `third_party/sdl2/LICENSE.txt` is present; exact license terms not summarized here | Not imported. |
| `gpu/third_party/astcenc/` | `gpu/third_party/astcenc/LICENSE.txt` is present; exact terms not summarized here | Not imported. |
| `gpu/vk/sirit/`, `gpu/vk/third_party/ffx_api/` | License texts are present at `gpu/vk/sirit/LICENSE` and `gpu/vk/third_party/ffx_api/LICENSE.txt`; exact terms not summarized here | Not imported. |
| `host/nvn_native.c`, `host/nvn_layout.c`, `gpu/render/rx_nvn.*` | The notice attributes similarly named `a64-kit/hos/...` and `a64-kit/gpu/render/...` files to MIT/zlib sources. Mapping those legacy notice paths to the current `host/` tree was not verified. | Title-specific host implementation; excluded. |
| `gpu/render/rx_core.cpp` and legacy `a64-kit/hos/totk_zstd.c` | The notice records MIT origins. There is no `host/totk_zstd.c` at this pin. | Title-specific adaptations excluded. |
| `host/hos_thread.c` | Notice identifies `a64-kit/hos/hos_thread.c` as an implementation/design attribution under MIT; current-tree path correspondence was not verified. | Not imported. |
| `host/totk_ultrawide*.c` | Notice references `a64-kit/hos/totk_ultrawide*.c`, says GPL-3.0 applies to locations and the code is ReLink-authored; mapping to current-tree `host/` paths was not verified. | Title-specific; excluded. |

This is a partial ledger for selected build and host paths, not a legal determination or exhaustive third-party SBOM. Before importing any additional file, inspect its exact pinned file header, adjacent license, notice, and transitive linkage; record source revision and attribution at the file/import boundary. GPL obligations and compatibility must be reviewed for the actual combined distribution.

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

The pinned source includes clearly game-free fixture tests. On Windows with Python 3.12.10 and `zstandard` 0.25.0, `python -I -B nx2/test_version.py` passed. This tests release naming and a source-tree fingerprint using temporary authored files; despite its filename, it does not check a copy's game version. `python -I -B nx2/test_nup_verify.py` passed. It builds temporary authored `.nup` containers and checks the reader's TOC/table boundaries, title selection, record hashes, codec/extents and read-only CLI behavior; its authored payloads are synthetic, not game bytes. `nx2/test_nup_paths.py` ran 21 tests: 16 passed and 5 failed while creating symlink fixtures with Windows `WinError 1314`, before the corresponding path assertions. Its source uses authored temporary files and link fixtures; Windows privilege limitations prevented a complete result. These runs exercised donor tests only; they do not add real-copy parsing to this repository. Other suites such as `nx2/test_dll.py` and `gpu/vk/tests/lower_test.cpp` were not run or established as safe game-free subsets here.

**Minimum next real-copy increment.** [#120](https://github.com/iannitram/OOT-Universal/issues/120) checks an owner-supplied NUP header and TOC read-only under explicit size and table bounds. It selects one exact program and update record without reading ExeFS or RomFS payloads. A later check must read the NSO header from the selected ExeFS record and confirm the build ID. TOC title and update metadata alone cannot establish that identity. Asset acceptance follows separately. Author synthetic malformed, truncated, duplicate, oversized and wrong-version inputs to prove each step before owner-copy testing. The existing Rust copy gate still checks a supplied identity tuple and synthetic fixture bytes.

**Portable first-boot replacements:** based on this source map, the portable pieces to prototype are service interfaces and Rust-owned storage/input/clock/lifecycle adapters. ReLink's first boot also performs substantial shader/pipeline preparation and cache work in `gpu/vk/` and `nx2/build.py`; no code here proves those routines can be replaced or reused for Metal/iOS/Android. Treat shader compilation, graphics pipeline creation and cache format as platform-specific unknowns. A generic progress/cancellation state machine can be validated with synthetic work only; renderer warm-up and actual first launch remain unverified on every target.

## Explicit unknowns

- Complete dependency versions, source hashes and licenses for all downloaded release parts and arbitrary CPM caches.
- Whether the full Windows production game build is reproducible from source with documented inputs.
- Runtime behavior and exact call coverage of all host services; generated game call sites are intentionally outside this audit.
- Any mobile, macOS, iOS or SteamOS build, renderer, signing, controller, suspend/resume or first-boot performance.
- Compatibility of ReLink shader/pipeline formats or build outputs with the planned Rust runtime/Metal backends.
- A safe and authorized route for parsing actual metadata and assets; this inventory does not inspect or request a copy.
