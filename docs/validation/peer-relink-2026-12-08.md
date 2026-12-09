# ProjectReLink public-source review — 2026-12-08

## Revisions and provenance

- Selected base: `pixl27/ProjectReLink` v0.7.9.2, `16cba0845075868d211c63674156fa37401d852e`.
- Live `main`: `54c76d55c8182a9eaca0db82a12c438842236038` (2026-12-07; release commit marks v0.7.9.5-rc1 as a prerelease).
- `16cba084..54c76d55` is an ancestor range of 259 commits. This is a source review, not an update of the selected pin.
- Both revisions are in the public ProjectReLink repository under GPL-3.0. Any future reuse must retain its license, notices, and contributor credit. This review adds no donor code.

## Candidate fixes and disposition

| Upstream change | Exact overlap and remaining change | Disposition |
| --- | --- | --- |
| `abdd950e3209f3d5f837a6b993b5fc4c7c633f97` — Linux build fixes | The existing four-file guarded probe patch already contains the commit's `<cmath>` include in `gpu/vk/vk_draw.cpp` and `VK_SCROLL` definition in `host/posix/windows.h`. The remaining change is an `nx2/build.py` guard that makes a standalone build fail with a diagnostic when Vulkan or SPIR-V headers are unavailable, unless `RELINK_ALLOW_NO_VK=1`. | No additional import. The two overlapping hunks are already covered by the exact-pin patch. The remaining build-flow guard is outside `tools/probes/steamos/` and would expand this probe-only scope into recompiler build policy. |
| `68dbc0dff` — Linux POSIX menu and start-screen support | The existing patch already covers the `<cmath>` include in `gpu/vk/vk_main.cpp`, the `HRGN`/`CreateRectRgn`/`SelectClipRgn` POSIX API, clip application to fill and text, and the relevant `windows.h` declarations/constants (`HRGN`, RGB accessors, `FW_HEAVY`, `VK_SCROLL`). The donor commit's implementation and comments are not byte-for-byte identical to this probe's authored patch; the patch helper verifies its own four exact donor files and output hashes. | No additional import. This is the same narrow behavior already represented and synthetically checked by the guarded patch. The shared change is not evidence that the full ReLink Linux runtime works. |
| `207d2447bef905f2258b366f4eb001d7ed32745a` — Linux lambda return type in `gpu/vk/vk_memory.cpp` | Fixes Linux compilation after `mirror_budget()` gained settings-driven/custom and device-policy branches. The Linux compiler deduces incompatible `uint64_t` and `unsigned long long` return types; the donor makes the 256 MiB expression explicitly `uint64_t`. | Do not import into the selected pin. The pinned file has a different `mirror_budget()` implementation and does not contain the changed expression or lambda branches. This is not a patch that can be narrowly applied to the pin. Rebase/upstream upgrade is outside this issue's scope. |
| `db665eb72` — four Vulkan CPU waits removed from the frame | The exact commit changes 23 files across sparse texture binding and lifetime handling, ray tracing passes, temporal/frame-generation paths, XeSS, and related regression tests. It does not change `gpu/vk/vk_replay.cpp` or the pinned `RX_VK_WAIT_GPU` driver-policy expression. | Not a candidate fix for #159's RADV wait-GPU policy. The #159 owner diagnostic is separate: its bounded `RX_VK_WAIT_GPU=0` sample is suggestive but insufficient to claim a rendering fix, and a quiet-host matched 60-frame comparison remains owed. No policy patch or causality claim is included here. |

Other history items include renderer performance, shader, GPU-memory, Windows, builder, input and gameplay changes. They are outside this project's current SteamOS probe boundary; importing them would expand the base or runtime scope.

## Checks and limits

The existing patch helper checks the exact selected revision, four donor file hashes, patch applicability and patched file hashes. The existing synthetic GDI probe covers the POSIX clipping behavior and compiles with strict warnings; its README records the font prerequisites and test boundaries. Freshly rerun against a clean archive of the exact pin on 2026-12-08: the helper verified the four donor hashes and patch application, and the synthetic probe passed under Clang 22.1.8 with its strict warning flags. The Python helper syntax parse and `git diff --check` also passed. These checks validate the already-scoped patch only.

No new source patch is proposed, so no new compile or runtime claim is made. This review did not perform a full native ReLink build, launch a game, or inspect game inputs or generated output. Cherry-pick/apply success would not establish rendering or device correctness.

## Remaining work

- The upstream Linux `mirror_budget()` correction needs a deliberate base-update/rebase decision before it can be reused.
- #159 still owes its quiet-host, matched 60-frame default-versus-`RX_VK_WAIT_GPU=0` diagnostic and any later owner confirmation; its proposed policy change is not included here.
- SteamOS native build and owner-device/runtime acceptance remain separate from this public-source review and the existing synthetic portability check.
