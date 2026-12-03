# SteamOS / Android resumed handoff — 2026-12-03

## Live audit and ownership

A new clone and five fresh issue worktrees started from main
`066a98bcbd04c0b1ec356f9c8ad8900c92de4404`. Policy, spec, maps, peer ledger,
glossary and every ADR were read; live open issues, labels, claims/comments,
remote branches, PR heads/bases and formal reviews/checks were audited before
claims resumed. No newer active claim was displaced. All four existing PRs
still target main. Spec approval remains open; selected base stays ProjectReLink
v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`; Longshot is reference.

Five Luna builders worked in waves: #115 parser, #148 selector revalidation,
#150 portability revalidation, #109 startup prerequisites, #72 APK preparation.
No changes were manufactured in completed scopes. Sol independently reviewed
all finished scopes/evidence and final records; these are agent reviews, with
no formal GitHub review submissions. Lead owns maps, device runs and publication.
No PR merged; unmerged work is not main acceptance.

## Android loader — #115 / #118

The narrow parser fix accepts repeated literal `dlopen failed:` wrappers while
retaining exact missing operand, exit 1 and empty stdout. Wrong dependencies
and permission errors remain rejected. The issue-required authored regression
brings the Android mocked suite to 29 passing tests. Scoped Ruff and whitespace
checks passed. Code head before documentation: `1d26df69`.

The authored loader/library were freshly linked with NDK 30.0.16248370,
Clang 21.0.0, API 24. A fresh read-only target check matched the previously
authorized physical Samsung SM-X840, arm64-v8a, API 37. The documented explicit-
target runner passed exact transform/version, missing-symbol, unload and
negative missing-library checks in 0.53 seconds under a 90-second bound.
A separate bounded check confirmed owned staging absent. Raw output stays private.
Sol approved code before execution and actual evidence afterward. See
[the #118 device record](https://github.com/iannitram/OOT-Universal/blob/iannitram/u12-loader-runner/docs/validation/android-loader-device-2026-12-03.md).
Synthetic shell-loader scope is complete pending merge.

## NativeActivity — #72

The existing package/verifier needed no code changes. Fresh authored APK
packaging passed in 8.9 seconds using Rust/Cargo 1.100.0, existing OpenJDK
21.0.13, SDK platform 36/build-tools 35.0.1 and NDK r30. Manifest, ARM64 ELF,
NativeActivity entry, 16 KiB ELF/APK alignment and synthetic signature checks
passed. Nine verifier tests passed; Ruff passed with the documented existing
EXE001 exception (the verifier is invoked explicitly with Python).
APK SHA-256: `03010b89d3829902d39a7213cf68b9cfe90eb58eb06fb71f1324f17ca152fff1`.

After Sol approved the bounded verifier and a fresh target identity check,
the physical NativeActivity run passed in 5.11 seconds under the 90-second
bound. The verifier required current-user fixture absence, non-replacing
installation, cold launch and an exact fresh nonce/PID completion result.
Uninstall succeeded; an independent package check confirmed absence.
Sol independently matched the actual APK hash and private command evidence.
[Separate issue evidence](https://github.com/iannitram/OOT-Universal/blob/resume/nativeactivity-device-20261203/docs/validation/android-nativeactivity-device-2026-12-03.md).
Only authored synthetic C/Rust execution is accepted; production signing,
app-local compilation, Adreno/game rendering and first boot remain open.

## SteamOS — #148, #150 and #109

#149 at `b4ea4857`: all 36 focused NUP checks, locked workspace build/tests,
format and strict all-feature Clippy passed again. Existing nine compiler-
dependent tests remained ignored in this revalidation; they passed in the earlier
record. No changes or regression. Sol repeated focused checks and approved.

#151 at `191ed752`: fresh public donor export at the selected pin matched
the exact patch SHA-256 `786095049d8edadee7a54108d58f7db7f254fb0600bf9700c0ee12a5d433f809`.
Synthetic GDI clipping/lifetime/reset/text probe, strict native warnings, Ruff,
bash syntax and corrupt-donor rejection passed. No change. Sol independently
reproduced scoped checks. Retained sanitized provenance still records the
successful 2886.5-second/653-unit patched full build, 1,146 matched source files
and ELF/SDK/host linkage. This phase did not rebuild or launch that game output.

#109 remains open. Public source establishes `relink --romfs <install-root>
--user <fresh-private-isolated-user-dir>` and fresh `RX_VK_FRAME_LOG` capture.
Explicit user redirection avoids default save lookup/migration. Do not read or
copy owner saves. Approved isolated test scene/save, matched conditions and a
verified Longshot installation remain missing; an owner clarification is pending.
Do not launch, capture or infer FPS/soak acceptance until those prerequisites
are established. Existing six summarizer tests/Ruff evidence covers CSV handling.

## Hosted checks and local handoff

Before publication, #118 `49953452` had 11 successful checks; #147 `b3fa5380`,
#149 `b4ea4857` and #151 `191ed752` each had six successes. No formal reviews
or inline comments were submitted. Final published heads and their current
check snapshots are recorded in PR/issue notes. Automatically triggered hosted
jobs are outside device acceptance. No Windows/macOS/iOS job was manually
started or retried.

Private raw logs, APK/native outputs and identifiers remain outside Git/CI.
Local validation evidence is retained in a private dated root. Installed native
outputs remain directly under install; generated native build scratch was
removed at the prior checkpoint, so any source rebuild is cold. Current free
space measured about 47 GiB, rather than assuming the historical 105 GiB.

Continue from a fresh live audit. Keep #148/#150 complete pending merge,
#115 synthetic loader complete pending merge and #72 synthetic physical execution
separate from app-local compilation/signing. Do not merge without owner
instruction. Next actionable benchmark work waits for owner inputs above.
Preserve spec approval, patched native compilation/linkage, SteamOS runtime/
benchmark, Android loader, NativeActivity, app-local compilation, signing,
full owner-copy acceptance and production first boot as separate gates.
