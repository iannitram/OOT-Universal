# ProjectReLink public-source review — 2026-12-08

## Revisions and provenance

- Selected base: `pixl27/ProjectReLink` v0.7.9.2, `16cba0845075868d211c63674156fa37401d852e`.
- Live `main`: `54c76d55c8182a9eaca0db82a12c438842236038` (2026-12-07; release commit marks v0.7.9.5-rc1 as a prerelease).
- `16cba084..54c76d55` is an ancestor range of 259 commits. This is a source review, not an update of the selected pin.
- Both revisions are in the public ProjectReLink repository under GPL-3.0. Any future reuse must retain its license, notices, and contributor credit. This review adds no donor code.

## Candidate fixes and disposition

| Upstream change | Relevance | Disposition |
| --- | --- | --- |
| `207d2447bef905f2258b366f4eb001d7ed32745a` — Linux lambda return type in `gpu/vk/vk_memory.cpp` | Fixes Linux compilation after `mirror_budget()` gained settings-driven/custom and device-policy branches. The Linux compiler deduces incompatible `uint64_t` and `unsigned long long` return types; the donor makes the 256 MiB expression explicitly `uint64_t`. | Do not import into the selected pin. The pinned file has a different `mirror_budget()` implementation and does not contain the changed expression or lambda branches. This is not a patch that can be narrowly applied to the pin. Rebase/upstream upgrade is outside this issue's scope. |
| `db665eb7` and related Vulkan replay synchronization history; unresolved owner diagnostic #159 | Candidate family for the reported RADV fairy-light dropout. The latest #159 evidence says `RX_VK_WAIT_GPU=0` had zero dropouts in only a bounded 24-frame check, while serial replay still reproduced a dropout. A later 60-frame default burst ran under heavy concurrent host load; the requested quiet-host 60-frame comparison is still owed. | Do not patch or claim a fix. No quiet-host controlled evidence establishes that changing the RADV wait policy corrects the symptom. Preserve #159's owner-requested follow-up and scope. |
| ReLink Linux port commits `abdd950e` / `68dbc0df` and subsequent SteamOS/Linux changes | Linux/POSIX build and runtime work; the selected pin already has the separate four-file synthetic portability patch documented in `tools/probes/steamos/README.md`. Later platform work spans renderer/build/runtime behavior and cannot be treated as an isolated backport based on commit applicability. | Existing patch/probe remains the bounded evidence. No new import justified by this review. |

The history also contains numerous renderer performance, shader, GPU-memory, Windows, builder, input and gameplay changes. Those are not portable validation utilities for this project's current SteamOS probe boundary; importing them would expand the base or runtime scope.

## Checks and limits

The existing patch helper checks the exact selected revision, four donor file hashes, patch applicability and patched file hashes. The existing synthetic GDI probe covers the POSIX clipping behavior and compiles with strict warnings; its README records the font prerequisites and test boundaries. Freshly rerun against a clean archive of the exact pin on 2026-12-08: the helper verified the four donor hashes and patch application, and the synthetic probe passed under Clang 22.1.8 with its strict warning flags. The Python helper syntax parse and `git diff --check` also passed. These checks validate the already-scoped patch only.

No new source patch is proposed, so no new compile or runtime claim is made. This review did not perform a full native ReLink build, launch a game, or inspect game inputs or generated output. Cherry-pick/apply success would not establish rendering or device correctness.

## Remaining work

- The upstream Linux `mirror_budget()` correction needs a deliberate base-update/rebase decision before it can be reused.
- #159 still owes its quiet-host, matched 60-frame default-versus-`RX_VK_WAIT_GPU=0` diagnostic and any later owner confirmation; its proposed policy change is not included here.
- SteamOS native build and owner-device/runtime acceptance remain separate from this public-source review and the existing synthetic portability check.
