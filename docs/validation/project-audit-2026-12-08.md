# OOT-Universal audit and handoff — 2026-12-08

The audit and integration-status sections through the original hosted-check
snapshot below preserve the pre-integration record. The December 9 checkpoint
at the end supersedes their statements about pending merges and current main.

Issue #176. Fresh clone audit of main
`bf1706c0d42dece74f5f2dc8044d9c73b4662410`. No open PR existed at audit start.
Owner explicitly resumed audit/planning/delegated work and requested a peer PR
wave before the next five builds. Luna builders and independent Sol reviewers
are requested; earlier Hydrogen/Neon handoff wording does not apply to this wave.
No merge is authorized.

Final checkpoint: December 9, 2026. The peer wave and all five Luna build PRs
finished with final independent Sol source review. The owner then requested
current jobs finish without starting anything new. No additional build, test,
agent, CI retry or follow-on issue was launched for this checkpoint. Final map
and handoff edits remain draft in #181 pending a fresh text review; earlier
audit text was reviewed, but that does not review these final updates.

## Base audit

The selected ProjectReLink v0.7.9.2 tag and local import both resolve to
`16cba0845075868d211c63674156fa37401d852e`. The live tag was read from the
upstream GitHub API; source history/retained license are public Git objects.
Upstream main is `54c76d55c8182a9eaca0db82a12c438842236038` at audit time.
Reviewing this delta does not upgrade the selected base. Preserve root GPLv3,
file-level notices and imported emitter's distinct GPL notices. Longshot remains
a reference; production dependency/license closure and verified comparison
installation remain separate.

No production recompiler subset, Rust runtime, Rust renderer or launcher UI
exists on this main. `import/relink` retains donor history; authored temporary
emitter probes are distinct from production integration. The reviewed four-file
portability patch/native compilation evidence and actual Z13 startup are not
production Rust-runtime proof or correct rendering acceptance.

#159 latest evidence supersedes the original serial hypothesis: serial replay
still reproduced the illumination dropout. A short `RX_VK_WAIT_GPU=0` run did
not reproduce it in 24 frames, which is insufficient to prove a fix. Follow-up
quiet-host 60+ frame confirmation, then only a narrowly justified wait-GPU policy
change or FAST_SYNC diagnostic, remains owed. Do not broadly change amd_igpu():
it also gates ASTC and unswizzle choices. #169 profiles software matrix fallback
and CPU/GPU APU contention separately. #109 still requires correct rendering,
quiet host/warm caches, verified Longshot and matched samples/separate soaks.
No game runtime or device mutation was performed in this audit.

## Roadmap audit

ROADMAP.md now describes the eight-package baseline and merged PRs through #175,
with U00–U14, M1–M19, G1–G6, requirement coverage and separate platform gates
preserved. Removed current-tense descriptions of completed ExeFS verification,
RESTBL schema/entries, automatic synthetic cache recovery, save-session traits,
launcher page/config models, Android Context probes and Steam helpers as unbuilt.
Historical phase documents are retained and labelled as snapshots.

Still unbuilt: complete required asset-byte acceptance, production selected-base
compiler/runtime/renderer/launcher integration, real save-relay adapter/durable
state, Linux package boundary and real Steam/Game Mode acceptance, Adreno and
app-local compiler/build execution, owner/production signing and final product
acceptance. Existing helper tests cannot close these gates.

#156 was stale: merged #161 and its current tracked note establish completed
Context-to-Rust fixture scope, final text review and all-features checks. Closed
#156 with evidence; no mobile compiler, Adreno or signing scope was inferred.

## Code-map audit

Tracked workspace members are root frame-check plus contracts, copy, build,
platform-support, settings-codec, saves and steam. Current source inventory now
includes `verify_nup_exefs`, `verify_nup_resource_table_contents`, keyed build
reuse/recovery, `SaveRelaySession`, Linux save roots, launcher page/config models
and `oot-steam`. The map describes their actual boundaries and points to source
and authored tests. Proposed production paths remain explicitly proposed.

RESTBL required-entry presence is not required-asset payload verification.
RelaySessionState is presently in-memory. Linux emitted ADD/STR/LDR bridge
executes temporarily but does not publish a U04 library generation. Steam VDF
and artwork mutate authored fake directories in tests, not an owner's Steam
profile. Physical Android Vulkan evidence is Mali, not Adreno; SDK, shell-loader,
NativeActivity, Context wiring and compiler execution remain separate.

## Baseline verification and hosted failure

Fresh local SteamOS checks with Rust/Cargo1.100.0, Clang22.1.8,
Python3.14.6 and Ruff0.17.5:

```sh
cargo build --locked --workspace --all-targets
cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

All passed on the audit baseline. Existing compiler-dependent ignored tests
were not promoted to fresh native evidence by the normal workspace run.
No owner files/private logs/keys/saves were accessed.

Live main hosted rollup: five successful Rust matrix checks, one Windows failure.
The recorded Windows job passed tests then failed Clippy because CompilerIdentity
and TargetTriple are unconditional imports in crates/build/tests/setup.rs but
are used only by Unix-gated tests. Exact recorded job:
https://github.com/iannitram/OOT-Universal/actions/runs/47214195840/job/144639222883
No Windows/macOS/iOS job was manually started or retried. This is a source
configuration failure, not billing infrastructure and not device acceptance.
The narrow correction is proposed in issue #184 / PR #189; its automatic
Windows tests, strict Clippy and native build checks now pass. Main itself
remains unchanged until the owner authorizes integration.

## Peer PR wave first

| Issue | Builder ownership | Review gate |
| --- | --- | --- |
| #177 selected-base upstream delta | tools/probes/steamos and peer-relink record | Exact pin/license/commit evidence, useful guarded patch if justified, authored synthetic regression, independent Sol PR review and final re-review. |
| #178 RedTunic/Longshot Linux tooling | desktop_exec.rs and peer-linux record | No duplicate Steam helpers; isolated licensed adaptation or evidence-only blocker, Sol review. |
| #179 BananaNative/droidplay lifecycle | android_pack.rs and peer-android record | Preserve policy contract, separate compiler/Adreno gates, exact provenance and Sol review. |

Builders create their own focused PRs. A justified evidence-only PR is preferable
to copying unsuitable coupled code; it is not an imported feature. All three source review gates completed before the five build lanes started:
- #180 `d73192f2`: evidence-only; selected-pin overlaps already covered by the
  portability patch. Upstream mirror-budget fix depends on newer code. Sol
  required exact overlap classification and removal of an unrelated sync claim;
  both corrected and final source re-review passed.
- #182 `f4fce563`: evidence-only Linux audit. Desktop quoting unchanged; Steam
  helpers already merged. RedTunic clean extracted-package validation is a useful
  pattern for #188, not a copied coupled AppImage implementation. Sol passed.
- #183 `9e4ac4f6`: opt-in `PackLifecycleDecision` / `decide_with_lifecycle`
  proposal adapted from MIT BananaNative; existing decide API unchanged. Game
  active pause, critical/emergency/shutdown protection and severe-hold/override
  are explicit; Rust unknown-reading policy intentionally differs from donor.
  Sol required privacy/provenance precision and boundary assertions; all fixed
  and final source re-review passed. Not integrated into main.

Hosted status remains separate. All peer PRs and this documentation PR are now
stacked on #189 (`dec8/ci-imports`, `c361450f`), which narrowly corrects main's
Windows Clippy failure. Their rebased issue-only binary diffs were verified byte
identical to the previously reviewed diffs. Automatic Windows, Ubuntu and Android
checks pass at these peer heads; the December 9 table below supersedes the
earlier queued-Apple snapshot.
No job was manually retried. No source pass is merge authorization or a claim
that every required check is green.

## Next five issue allocations

After the peer source reviews passed, these five fresh, claimed issue lanes were allocated; none duplicates the peer adaptation:
1. [#184](https://github.com/iannitram/OOT-Universal/issues/184) U00 cfg-specific build-test import correction for known main Clippy failure.
2. [#185](https://github.com/iannitram/OOT-Universal/issues/185) U03 bounded requested RomFS payload verification, beyond RESTBL presence.
3. [#186](https://github.com/iannitram/OOT-Universal/issues/186) U04 Linux emitted synthetic SO staging/verification/publication, preserving Windows API.
4. [#187](https://github.com/iannitram/OOT-Universal/issues/187) U08 bounded durable relay session-state persistence for restart/crash safety.
5. [#188](https://github.com/iannitram/OOT-Universal/issues/188) U10 standalone Linux synthetic archive allowlist/verification and packaging.

Each gets one issue, explicit file ownership, required focused regressions,
locked SteamOS checks, a separate fresh worktree and PR, and independent Sol
review/fixes/final re-review. Lead owns shared maps, dependency order, provenance
and handoff. No unapproved live game/Steam/profile or Android mutations are
needed for these code increments; no production acceptance is inferred.

## Build-wave ownership and review order

| Issue | Exclusive implementation files | Gate |
| --- | --- | --- |
| #184 | build/tests/setup.rs | Narrow cfg repair, no new tests or lint suppression; Sol source review and automatic head-specific CI. |
| #185 | copy/nup.rs, romfs_assets module, bounded decoder only if needed, new tests/example | Exact selected namespace, request/byte/block budgets and guarded full-record verification; Sol review. |
| #186 | build SO module/tests/example, minimal lib wiring, Linux shared-library worker | Actual authored native bridge + failure/cancellation/descendant tests; Windows behavior untouched. |
| #187 | saves session store/wrapper/tests/lib/Cargo, root Cargo.lock exclusively | Durable state before launch outcome, restart/failure tests and strict codec; fake backend only. |
| #188 | new Linux package/verifier/tests and optional Ubuntu-only workflow | Strict archive allowlist and byte checks, never execute a supplied archive, real locally built synthetic smoke. |

Luna builds in waves within concurrency limits. Sol reviews actual PR diffs,
provenance, relevant test evidence and head-specific checks; findings must be
fixed and final re-review recorded. The lead updates this handoff with final PR
heads and dependencies. #184 repairs the inherited matrix failure before merge
readiness can be assessed for branches inheriting it. No PR will be merged here.

## Build PR review checkpoints

Every implementation PR depends on #189 (`dec8/ci-imports`); they are not on
main. The source review gate is distinct from queued hosted checks.

| Issue / PR | Head at checkpoint | Source evidence and review |
| --- | --- | --- |
| #184 / #189 | `c361450f4ccc3c210ba9606e197714c097c96058` | Narrow cfg import repair; four locked gates and Sol pass; automatic Windows tests/Clippy/native checks pass. |
| #185 / #193 | `6216640879eee4d01d3eab98146626c728180f53` | Ten guarded RomFS regressions and four locked gates pass. Unrelated-parent path matching and multiply linked file-row fixes passed [final Sol review](https://github.com/iannitram/OOT-Universal/pull/193#issuecomment-7530539128). |
| #186 / #191 | `f1427b2e47aabc9cad8ae6d4d1f14f72c79b70ec` | Explicit emitted native suite and locked gates pass. Owned scratch/stage isolation, deadline/diagnostic/drain bounds and truncated-ELF/PIE rejection passed [final Sol review](https://github.com/iannitram/OOT-Universal/pull/191#issuecomment-7530539132). |
| #187 / #190 | `e18f7653ec987d484782990d9d1d33bb6f30a075` | Strict codec, ancestor alias and poisoned wrapper recovery fixes passed final Sol review; nine focused tests independently pass. Four locked gates pass. |
| #188 / #192 | `0a894c0dd02bb07b1d8d89e18b0b32b539f5914d` | Fifteen Python regressions, Ruff, real fixture packaging/verification and applicable Rust checks pass. Nonblocking regular-file refusal, extraction from verified archive bytes and empty-probe rejection passed [final Sol review](https://github.com/iannitram/OOT-Universal/pull/192#issuecomment-7530539133). |

#190 persists dirty state before returning a launch outcome and latches errors;
backend or store failure requires reopening to recover. Existing records are
republished/synced before the wrapper becomes usable. A directory-sync error
after rename explicitly reports published-but-uncertain durability; no rollback
of remote transfers is claimed. Callers must serialize operations on the same
save/state pair; this fixture wrapper is not a real relay transport or a
cross-process locking implementation.

#191 assumes a trusted caller-supplied Clang and Linux `/proc` for bounded live
process-group draining; a failed drain preserves staging instead of deleting
possibly live worker files. This remains a synthetic emitted-instruction build,
not a production game shared library. #192's standalone verifier never executes
supplied archives; its smoke executes only the known locally compiled fixture.

## Hosted check snapshot — December 9

All source PR heads above were refreshed live. Main remains
`bf1706c0d42dece74f5f2dc8044d9c73b4662410`; no PR was merged.
These are reported check runs, not an assertion about branch-protection rules.

| PR | Passing reported checks | Other reported results |
| --- | --- | --- |
| #180 | 6 | macOS test and iOS device cross-check cancelled. |
| #182 | 8 | None. |
| #183 | 5 | All three Apple matrix checks cancelled. |
| #189 | 7 | iOS simulator cross-check cancelled. |
| #190 | 5 | iOS simulator cross-check cancelled. |
| #191 | 11 | None. |
| #192 | 8 | None. |
| #193 | 4 | macOS test and iOS device cross-check cancelled. |

Documentation PR #181 at pre-checkpoint head `1941d24b` had four passing checks,
one cancelled iOS simulator check and a macOS failure. The existing
[job log](https://github.com/iannitram/OOT-Universal/actions/runs/48155872594/job/147794925292)
shows Cargo could not resolve/reach `index.crates.io` and download registry
`config.json` while fetching `sha2`, before compilation/tests. This is a
registry network failure, not a demonstrated source failure. It was recorded
on #176 and was not retried. Final documentation-only checkpoint uses
`[skip ci]` to honor the no-new-jobs instruction; it has no new test evidence.
Do not describe cancelled or failed checks as green or declare every PR merge
ready. A future authorized integration needs fresh head/base/check inspection.

The local combined checkout was prepared but its combined build/test run was
not started before the owner stopped new jobs. It was removed as disposable
scratch. Per-PR evidence is available; combined integration remains unverified.

Cleanup reclaimed approximately 2.3 GiB from completed peer/CI Cargo output.
Tracked source and pushed branches remain; active build outputs were preserved.

## Cold-start continuation

1. Read this handoff, `AGENTS.md`, `ROADMAP.md`, `docs/code-map.md`, `PEERS.md`
   and the referenced issue before changing code. Refresh main and every PR's
   exact head/base/review/check state. Do not infer integration from source
   approval or from a branch existing remotely.
2. Owner integration order is #189 first, then independent peer/build PRs after
   retargeting to main and refreshing checks. The documentation PR #181 follows
   the same dependency. No PR was merged during this work. Preserve focused
   issue-only diffs and review any new commits after the recorded head.
3. The selected source pin remains v0.7.9.2. Do not bulk import the 259-commit
   upstream delta. Review #180/#182 for rejected/overlapping candidates and
   #183 for the isolated proposed Android adaptation and license evidence.
4. Correct rendering (#159), GPU profiling (#169) and comparable benchmarks
   (#109) remain separate open runtime work. Latest issue comments and this
   audit supersede the earlier paused handoff's initial serial hypothesis.
   Before a new diagnostic, use quiet host load below 1.5, performance profile,
   warmed caches and the same Link-house camera; verify Wayland capture before
   interpreting pixels. Compare a longer default/control sample with
   `RX_VK_WAIT_GPU=0` (60+ rapid frames); a short non-reproduction is insufficient.
   Only if justified, propose a narrow RADV wait policy fix and review it before
   rebuilding/rechecking. If dropout persists, `RX_VK_FAST_SYNC=0` is the next
   documented diagnostic, not a proved fix. Do not broadly change `amd_igpu()`.
5. Keep physical Android Mali evidence separate from Adreno/presentation and
   app-local compiler acceptance. All new build-wave evidence is authored
   synthetic fixture work, not owner-copy validation, runtime/playthrough,
   actual relay transport, real Steam/Game Mode or release/signing acceptance.
6. Reproduce scoped source checks with the locked workspace build/test, format
   and strict all-features Clippy commands above, plus each PR's explicit
   fixture/native/archive regressions. Ten baseline ignored compiler-gated
   tests remain distinct from explicitly executed new native suites. Do not
   manually start/retry Windows/macOS/iOS jobs under this wave's scope.

## Current integration checkpoint December 9 2026

At this December 9 source checkpoint, all 11 peer/build/diagnostic PRs listed
here are integrated; documentation PR #181 was merged later (main `d43a6213`, December 10). Current
`main` is
`9336859a90935b35edc60ffb6c80747e52f690c9`. The selected base and pin remain
ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`; no
production recompiler subset, Rust runtime, Rust renderer or launcher was added.

| PR | Merged head | Integrated result and boundary |
| --- | --- | --- |
| #180 | `d73192f20c7ef5ffb3adc8a4e7d4d32b492a531e` | Evidence-only selected-pin review; no source import or base upgrade. |
| #182 | `f4fce563ef18dc46c43d0f750fe1eec5b8d6c463` | Evidence-only Linux peer review; no source import. |
| #183 | `9e4ac4f6e90402dbf7d8a4799f02feebd0ae2d12` | Opt-in MIT-derived Android pack lifecycle decision API. Existing policy entry point remains; no live scheduler, framework callbacks, app-local compiler or Adreno acceptance. |
| #189 | `c361450f4ccc3c210ba9606e197714c097c96058` | Cfg-specific build-test imports fix for the recorded Windows Clippy failure. |
| #190 | `e18f7653ec987d484782990d9d1d33bb6f30a075` | Atomic persisted save-session state wrapper. Callers serialize each save/state pair; store errors require reopening; a directory-sync error may follow publication with durability uncertain. No real relay transport or cross-process locking. |
| #191 | `f1427b2e47aabc9cad8ae6d4d1f14f72c79b70ec` | Linux emitted-SO authored fixture generation, verification and publication; not a production game library. |
| #192 | `0a894c0dd02bb07b1d8d89e18b0b32b539f5914d` | Linux allowlisted synthetic archive smoke and verifier; verifier does not execute supplied archives. Not production packaging. |
| #193 | `6216640879eee4d01d3eab98146626c728180f53` | Guarded raw/Zstd requested RomFS record streaming with count/byte/block/window bounds; remaining required assets, NPDM and full copy acceptance remain. |
| #194 | `9a852eeea774f9d92512a1264ecd28ab89981d52` | Fail-closed authored strobe-sample comparison helper for #159. Not proof of corrected rendering. |
| #195 | `2276d1734e9b2d3812d47b27f55f6ebd5ac5dcef` | Bounded SteamOS GPU timing parser for diagnostic samples. |
| #196 | `69483f7ee0d9ab489e10bcec49c4ba66b408c482` | Fail-closed matched benchmark validation helper. Does not satisfy the #109 owner-device matched benchmark/soak. |

The source heads above are the exact merged PR heads. The latest main push
workflow at this checkpoint was still queued; older merge push runs were also
queued. Do not describe main hosted checks as green until the current head's
rollup completes. Per-PR snapshots remain as recorded above: #182, #191 and
#192 had all reported checks pass; #180 had six pass and two Apple cancellations;
#183 had five pass and three Apple cancellations; #189 had seven pass and an
iOS simulator cancellation; #190 had five pass and an iOS simulator
cancellation; #193 had four pass with macOS and iOS-device cancellations. No
manual Apple/Windows jobs or retries were started.

At merge, the three diagnostic PRs #194, #195 and #196 each had Linux tests,
Windows tests and Android cross-check passing; their three optional Apple checks
were queued. This is distinct from their source merges and the queued Rust
workflow on current main.

Combined Linux validation was completed on exactly `9336859a90935b35edc60ffb6c80747e52f690c9`: Rust/Cargo 1.100.0 and Clang 22.1.8; locked workspace all-target/all-feature build and test (307 passed, 11 configured ignored, zero failures); fmt; strict all-target/all-feature Clippy; explicitly enabled Linux synthetic `relink_so` suite (1 passed); combined Python diagnostic/package suite (78 passed); and Ruff. The initial Python call lacked `PYTHONPATH=tools/benchmark:tools/probes/steamos`; the rerun with that path passed. This is host-side evidence, not mobile, device, owner-copy, game-runtime, Steam/Game Mode, or product acceptance.

All remaining peer/build PRs were merged; no integration PR besides this
documentation PR is pending. The four shared maps now reflect the integrated
source while preserving this dated audit baseline. #181 was rebased to current
main before the final edit, and the final documentation diff awaits independent
Sol text review. Recheck main SHA and hosted rollup after publishing this
documentation commit. No additional test/build or manual CI run is part of the
documentation checkpoint.

Outstanding product work is unchanged: render correctness #159 (short
non-reproduction is not a fix), per-pass performance profiling #169, matched
SteamOS benchmark #109, Adreno presentation, app-local compilation, remaining
copy acceptance, real relay transport and six-device save round trips,
production packaging/Steam registration, runtime/renderers/launcher, spec
approval, production signing and owner-copy/game acceptance.
