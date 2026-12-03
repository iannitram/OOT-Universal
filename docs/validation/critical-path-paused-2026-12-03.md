# Critical-path owner pause — 2026-12-03

**STOP: owner explicitly requested pause and all work pushed.** Runtime and
verification stopped immediately; no test, build, install or device operation
may resume from this handoff alone. This document checkpoints unfinished work;
its final independent text review was interrupted by the pause.

## Live integration state

Main remains `066a98bcbd04c0b1ec356f9c8ad8900c92de4404`; no PR merged.
Five fresh Luna lanes covered #153, #154, #155, #156 and existing #109.
Independent Sol reviewed code/evidence and required corrections. Claims were
made after live issue/branch audit. Unmerged source is not integrated acceptance.
Prior [resumed handoff](phase-handoff-2026-12-03.md) remains the preceding record.

| Lane | Pushed checkpoint | Review and remaining scope |
| --- | --- | --- |
| #153 physical Vulkan | [#157](https://github.com/iannitram/OOT-Universal/pull/157), `58795faf` | Code, physical evidence and note approved. Mali-G1-Ultra MC12 integrated Vulkan1.3.305; compute/draw readbacks pass,0.64s, cleanup independently verified. Nine mocks. Adreno, presentation and game rendering remain open. |
| #154 emitted instructions | [#158](https://github.com/iannitram/OOT-Universal/pull/158), `3b4acfe8` | Code, physical evidence and note approved. Two distinct executions pass rc0/empty stdout/stderr,0.21s, cleanup independently verified. Eight mocks. Two pinned emitters produced byte-identical binaries; host-only lifter tests are not Android lifter execution. |
| #155 complete ExeFS bodies | [#160](https://github.com/iannitram/OOT-Universal/pull/160), `606832a9` | Final code approved. Targets the unmerged #149 selector branch, not main. Eight independent new tests plus locked workspace build/tests/fmt/strict all-feature Clippy pass. Actual aggregate block enforcement and disjoint/guarded NPDM extents fixed after review. No owner input read; full RomFS/NPDM/owner-copy acceptance remains open. |
| #156 Context storage | Draft [#161](https://github.com/iannitram/OOT-Universal/pull/161), `f73f651f`; code `0f282204` | Code readiness and physical evidence approved. Real Context paths feed Rust settings/build-root helpers; defaults/save/load and suffix/sibling checks pass,4.60s, uninstall independently verified. Three Rust/nine mock tests. Final evidence-note text review and explicit all-features Clippy confirmation remain. Does not compile locally on Android. |
| #109 Z13 runtime | [#147](https://github.com/iannitram/OOT-Universal/pull/147), this handoff | Actual native startup/New Game/controllable Link house observed. Correct rendering blocked by [#159](https://github.com/iannitram/OOT-Universal/issues/159), below. No matched gameplay samples or completed soak. |

All Android runs reconfirmed only the previously authorized physical SM-X840,
arm64-v8a/API37. A second connected target was not mutated. No identifiers/raw
logs/captures or private game material entered Git/CI. Existing #118/#149/#151/
#152 remain separately reviewable; do not merge without explicit owner instruction.

## Current issue: fairy illumination strobing and slowdown (#159)

The owner authorized local Z13 benchmarking, then changed the machine to Turbo.
Read-only platform profile confirmed `performance`; the earlier startup used
`balanced` and is kept separate. Host: SteamOS3.9.5, Radeon8060S/RADV,
Mesa26.2.0-devel, Vulkan1.4.350; current display 1920x1200 at approximately180Hz.
No system display/power setting was changed by the agent.

Selected native source remains ProjectReLink v0.7.9.2
`16cba0845075868d211c63674156fa37401d852e` plus reviewed #151 portability patch.
Original installation was read-only. An isolated private launch copy used an
explicit original image/RomFS and a fresh private user directory, disabled
network/update checks/external Vulkan layers, requested 1280x720 window,
2048x1152 output,100% render resolution,60FPS cap, framegen/upscaling/pacing off.
Only the new test session's own autosave was later loaded; owner source saves
were not read/copied/changed. Raw screenshots and logs stay private.

Sessions:
- Balanced cold startup:180-second bound expired normally (exit124); prepared
  38,809 shader programs in125.4s with151 failures. Startup/present counters are
  not gameplay FPS evidence.
- Turbo default parallel replay:600-second bound expired normally (exit124).
  Reached title, New Game intro and controllable Link house, with visual defects
  and owner-reported fairy-light illumination strobing/slowdown. No crash claimed.
- Turbo serial diagnostic (`RX_VK_PARALLEL=0`):same isolated user/autosave,
  loaded Link house. A private ten-second window clip starts at present time
  145.11s. Owner pause stopped the run at205.7s (supervisor SIGTERM/exit-15),
  before completing a matched comparison, timed windows or soak. It is not a
  fix, stability pass or causal conclusion.

Public-source research:
- `gpu/vk/vk_shader.cpp:1517` intentionally throws `a network left out on this
  card` for omitted cooperative-matrix networks before SPIR-V emission. Private
  log category summaries matched this phrase. This does not identify every
  failure or establish the cause of strobing. Earlier WGSL speculation is not
  the native Vulkan path's established diagnosis.
- `gpu/vk/vk_replay.cpp:1692–1705` describes historical black/exposure flashes
  in parallel segments, defaults up to five replay threads and supports
  `RX_VK_PARALLEL=0`. Sol verified this is a valid controlled diagnostic when
  scene/camera/profile/settings/warm-up are held constant. No binary patch was
  applied for #159 and no game-derived shader dump is needed to resume.
- The verified Longshot reference install is still absent. The exact
  nightly-837-7015105c release page is reachable, but its previously attempted
  asset CDN/checksum route failed; no latest binary was substituted. A partial
  single-base run cannot close the matched comparison requirement.

## Exact continuation after the owner explicitly resumes

1. Refresh main, claims, PR heads/bases/reviews/checks before mutations. Preserve
   #160's dependency on #149 and keep each issue separately reviewable.
2. Finish #161 evidence-note text review and explicit strict all-feature command
   confirmation; do not re-run device acceptance merely to repeat it without a
   reason. The code and actual physical evidence already passed final Sol review.
3. Under #159, use the retained new test autosave, identical camera, Turbo,
   warm caches and exact controls. Compare default parallel replay with serial,
   retaining clips/counters privately. Establish repeatable strobe behavior,
   a defensible metric or owner observation before claiming a cause or fix.
   Record serial as a diagnostic configuration, not the unmodified default.
4. Only after a justified public-source fix: exact-pin patch/provenance, required
   authored regression, independent Sol review/fixes/final re-review and applicable
   local build. Then recheck the same visual scene and slowdown. Do not mask the
   defect by equating frame count with correct output.
5. Complete two matched60s gameplay windows and a separate30-minute soak when
   correct scene/settings/capture prerequisites exist. Longshot comparison,
   Adreno, app-local compiler, production signing, full owner-copy and production
   first boot remain separate. Spec approval stays open.

Private installed outputs, toolchain, raw evidence, diagnostic wrappers, fresh
test state and logs remain local. The earlier native object scratch was reclaimed;
a rebuild is cold. Pushed code/evidence is distinct from those private artifacts.
No new tests/builds or device/runtime operations were started after the pause.
