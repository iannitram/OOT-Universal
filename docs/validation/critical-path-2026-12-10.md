# Critical-path execution and cold-start handoff — December 10, 2026

## Live audit

Starting main: `d43a6213f81ed91e525d826b980a1612647d3344`. A live fetch
confirmed that head, no open PRs, and only main plus the two import branch
heads in the active branch listing. Checkpoint for the map refresh: main
`8fb99cb7`, after [#200](https://github.com/iannitram/OOT-Universal/pull/200) added the SteamOS rendering note. Completed branches remain archived.
Selected base stays ProjectReLink v0.7.9.2,
`16cba0845075868d211c63674156fa37401d852e`; Longshot is the comparison
reference. SPEC.md is unapproved. Root agent/pipeline/spec/roadmap/code map,
glossary, peer ledger, both ADR documents and the December 8 audit were read.

Source inspection reconfirmed eight workspace packages, requested RomFS byte
verification, synthetic emitted-SO generation/publication, persisted relay
session state, Linux authored package checking and the three diagnostic tools.
Production recompiler integration, Rust runtime/renderers and launcher remain
absent. The previous 307 Rust / 78 Python results on `9336859a` are historical.

[#159](https://github.com/iannitram/OOT-Universal/issues/159) was reopened:
its December 9 completed-state closure had no linked fix commit and contradicted
the immediately preceding note leaving captures, visual inspection and any
justified renderer fix/recheck owed. #194 supplied an offline comparator only.
Serial replay already reproduced the lighting defect; 24 wait=0 frames did
not establish a fix. No closure or merged tool can establish correct output.

[#177](https://github.com/iannitram/OOT-Universal/issues/177) and
[#178](https://github.com/iannitram/OOT-Universal/issues/178) were closed only
after comparing their actual acceptance with merged evidence-only #180/#182,
the tracked notes and final independent Sol reviews. Each issue explicitly
allowed a justified evidence-only outcome. Neither closure imports code,
upgrades the base or accepts rendering/packaging on a device.

Starting main [Rust workflow](https://github.com/iannitram/OOT-Universal/actions/runs/48394390812):
Linux, Windows and macOS workspace checks plus Android and iOS-device
cross-checks passed; iOS-simulator was cancelled. Overall workflow: failure,
not green. No manual Windows/Apple job or retry was started. The live main
branch reported unprotected and the repository ruleset list was empty; refresh
both before each merge rather than treating this as lasting permission.

## Ownership and execution order

Each active lane has its own worktree and branch.
Five different Sol reviewers must inspect the actual diff/provenance/evidence,
then re-review each final exact head after fixes. Reviewers do not implement
the changes they approve. Lead alone edits ROADMAP.md, docs/code-map.md and
PEERS.md; those edits travel with the benchmark lane for independent review.

| Lane | Issue | Owned source and evidence | Dependency |
| --- | --- | --- | --- |
| 1 rendering | #159 | tools/probes/steamos and scoped rendering note; renderer patch only after exact allocation and evidence | Quiet performance host (load below 1.5), warm caches, matched stationary scene, Wayland-native compositor capture ([#200 note](steamos-rendering-2026-12-10.md) recorded none) |
| 2 profiling | #169 | New analysis/results and scoped profiling note; existing parse_gpu_pass_timing.py | Lane 1 runtime session ended; no concurrent host build |
| 3 benchmark | #109 | Existing summarizer/validator and focused tests only for real defects; base-benchmark.md | Rendering result and independently verified exact Longshot install before measurements |
| 4 copy | #197 | nup.rs, scoped NPDM module/tests and validation note | Existing selection/streaming limits; no crates/build overlap |
| 5 Android (non-blocking for Linux/SteamOS) | #198 | New app/compiler probe files only if justified; feasibility note | Public execution restrictions, actual app-usable toolchain and reconfirmed authorized tablet |

Runtime order is lane 1, then lane 2, then qualified lane 3. All builders and
lead stop CPU builds, tests, compilation and extraction during capture windows.
Raw captures/logs, private provenance, game inputs/generated code, saves, keys,
serials and credentials remain outside Git/PR/CI. Original installation and
source saves remain read-only; authorized retained isolated test state alone
may be used for Z13 runtime work.

## Remaining acceptance

Rendering, GPU bottleneck attribution and benchmark FPS/soaks are independent.
Rendering is open: #200 recorded no valid capture, so the next step is a
Wayland-native capture path with host load below 1.5.
The GPU profiler serializes replay, accumulates 120-present increments and
prints/reset reports at 600 presents; it perturbs timing and excludes the
present blit. It cannot establish normal-mode FPS or optimization improvement.

Longshot must remain nightly-837-7015105c at
`7015105c64ba1d248dec559ce045b9b0e52c5b85`, with signed checksum-list and exact
artifact-entry verification. No newer-nightly substitute is authorized.
Qualified benchmark runs require alternating candidate order, two matched
60-second windows per candidate and separate 30-minute soaks per available
authorized device. Manifest validation is only caller-record validation.

U03 full owner-copy acceptance still requires remaining required asset bytes,
stable extraction/build-input binding and production use. NPDM integrity and
bounded structure are separate from authenticity/signature verification.
Android host NDK compilation, adb-shell execution, Context paths and APK
packaging do not prove app-process compilation. Adreno/presentation, signing
and actual game execution remain separate gates.

## Resume instructions

Read this note and all five scoped lane notes, then refresh live main, PR heads,
reviews, issue comments, CI, branch protection and rules. Use the canonical
checkout and a fresh worktree per lane; do not recreate an active
lane or replace a requested model silently. Inspect private retained handoffs
and provenance before using installed runtime output. Reconfirm current power,
cache and device state; historical evidence is never a fresh pass.

Before any merge, require independent final-head review and appropriate checks,
refresh head/base/conflicts/CI/rules, and supply expected_head_sha. Failed checks
or required missing checks cannot be bypassed. Optional queued/cancelled checks
must be recorded as such. Archive merged tips before removing completed branches
or worktrees; preserve retained source/output/evidence. Perform one appropriate
combined Linux validation of the integrated source once the lanes are merged.
