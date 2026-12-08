# OOT-Universal audit and handoff — 2026-12-08

Issue #176. Fresh clone audit of main
`bf1706c0d42dece74f5f2dc8044d9c73b4662410`. No open PR existed at audit start.
Owner explicitly resumed audit/planning/delegated work and requested a peer PR
wave before the next five builds. Luna builders and independent Sol reviewers
are requested; earlier Hydrogen/Neon handoff wording does not apply to this wave.
No merge is authorized.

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
not reproduce it in24 frames, which is insufficient to prove a fix. Follow-up
quiet-host60+ frame confirmation, then only a narrowly justified wait-GPU policy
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
A narrow cfg import correction belongs in its own next-wave issue/PR.

## Peer PR wave first

| Issue | Builder ownership | Review gate |
| --- | --- | --- |
| #177 selected-base upstream delta | tools/probes/steamos and peer-relink record | Exact pin/license/commit evidence, useful guarded patch if justified, authored synthetic regression, independent Sol PR review and final re-review. |
| #178 RedTunic/Longshot Linux tooling | desktop_exec.rs and peer-linux record | No duplicate Steam helpers; isolated licensed adaptation or evidence-only blocker, Sol review. |
| #179 BananaNative/droidplay lifecycle | android_pack.rs and peer-android record | Preserve policy contract, separate compiler/Adreno gates, exact provenance and Sol review. |

Builders create their own focused PRs. A justified evidence-only PR is preferable
to copying unsuitable coupled code; it is not an imported feature. All three source review gates completed before the five build lanes started:
- #180 `483056ff`: evidence-only; selected-pin overlaps already covered by the
  portability patch. Upstream mirror-budget fix depends on newer code. Sol
  required exact overlap classification and removal of an unrelated sync claim;
  both corrected and final source re-review passed.
- #182 `a60e12d6`: evidence-only Linux audit. Desktop quoting unchanged; Steam
  helpers already merged. RedTunic clean extracted-package validation is a useful
  pattern for #188, not a copied coupled AppImage implementation. Sol passed.
- #183 `d3d4ddf8`: opt-in `PackLifecycleDecision` / `decide_with_lifecycle`
  proposal adapted from MIT BananaNative; existing decide API unchanged. Game
  active pause, critical/emergency/shutdown protection and severe-hold/override
  are explicit; Rust unknown-reading policy intentionally differs from donor.
  Sol required privacy/provenance precision and boundary assertions; all fixed
  and final source re-review passed. Not integrated into main.

Hosted status remains separate: the peers inherit main's known Windows Clippy
failure; previous test steps passed. Final checks can be pending. No source pass
is a merge authorization or a claim that all checks are green.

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
