# Android peer audit — 2026-12-08

Issue [#179](https://github.com/iannitram/OOT-Universal/issues/179) asks for current public lifecycle, power, and path/build evidence from BananaNative and droidplay-core, compared with the recorded BananaNative pin. This audit is against local base `bf1706c0d42dece74f5f2dc8044d9c73b4662410`. No game data, title-derived assets, generated code, or signatures were inspected or imported.

## Revisions and provenance

| Peer | Public revision checked | License and evidence | Scope |
|---|---|---|---|
| [BananaNative](https://git.eden-emu.dev/Wick3dPhant0m/BananaNative) | `android` at `64159838d676097e3f5b982d75edf06f3013ce79` (branch API, 2026-12-08). `PackPolicy.java` last changed at `100f810d712b6d45ca1aa7a13cc2fcb4fbef950a`; game-running pause came in `c3170e450464f62c8452e27fd6c21915000fef9c`. | MIT; public repository license and existing [`banananative-MIT.txt`](../../crates/platform-support/licenses/banananative-MIT.txt) retain the notices. The old owner/repository recorded in `PEERS.md` has since transferred to Wick3dPhant0m. | Android pack-step lifecycle, battery and thermal policy. Our project still accepts only program `0400486024DEC000`, update `v131072`, build `e0f3ccfa`; the donor's published game support does not establish compatibility with this gate. |
| [droidplay-core](https://github.com/enjoyerofslop/droidplay-core) | `main` at `f9c4792d9a86ba67381562739c069f40d037943f` (local public clone, 2026-12-08), release tag `v0.8.14`. Relevant merged build refresh is `37f996cc23054def591571bba9c3282292148c47` (2026-11-18). | MIT; the public root [`LICENSE`](https://github.com/enjoyerofslop/droidplay-core/blob/f9c4792d9a86ba67381562739c069f40d037943f/LICENSE) and repository notices govern its other included components. | Desktop-side Android host refresh, app update messaging, and build/test automation. |

The former BananaNative pin `ba6094da4407247cba31e546ea7d51a747a11a0a` remains the source of the existing battery/thermal adapter. The current `PackPolicy.java` now adds two lifecycle cases: a running game pauses Prepare; a critical-or-higher thermal reading pauses until the phone cools to moderate or lower. Severe thermal status limits the next build step to one worker. Battery below 20% while not charging still waits. The current reason function also retains an existing thermal pause at severe status until it is explicitly continued, while critical status cannot be overridden. Commit `100f810d…` addresses retrying embedded rewrites and recovery of automatic pauses. Those service, saved-job and retry mechanics depend on BananaNative's app and are not suitable as crate code.

The imported Rust extension is deliberately a separate opt-in result type and method in [`android_pack.rs`](../../crates/platform-support/src/android_pack.rs). It adapts the independent decisions that fit our caller-supplied framework boundary: game active, critical thermal status, an existing severe thermal hold plus explicit continue, existing low-battery pause, and existing severe one-worker behavior. The old `decide` contract and return enum remain unchanged. Rust preserves that API's established unknown/invalid-reading treatment: absent or out-of-range thermal values are treated as unknown and do not retain a thermal hold; invalid or absent battery/scale and unknown charging status do not cause a battery wait. BananaNative's Java policy accepts scalar battery and thermal values from its Android adapter, so it does not expose the same Option/range-validation contract. The new method does not schedule a job, persist step output, observe Android lifecycle callbacks, or resume after interruption; a future app adapter must provide fresh framework readings and own those operations.

## Build and path findings

DroidPlay commit `37f996cc` refreshes stale or locally modified per-game native hosts from the current desktop source before packing the Android app, offers an Update games action, accounts for phone games absent from the desktop library, and tests host metadata and update paths. The `--keep-hosts` option skips that refresh and packs the library's hosts as they are. The host is compiled on the desktop and bundled/installed in the app. This is useful evidence for version-stamped build artifacts and explicit stale-host remediation, but it does not provide an app-local Android compiler, Android framework lifecycle coordination, or a reusable path/power policy for this project. Its path handling belongs to its desktop builder and package layout; no standalone path helper was identified that could be imported without bringing along those assumptions.

This repo already has an Android settings path adapter that accepts the app-private files directory from its caller, a synthetic Context storage fixture, and separate Android ABI/loader/NativeActivity probes. Those checks establish their recorded synthetic and device boundaries only. They do not establish app-local compiler availability, production signing, Adreno execution, or production first boot. The peer audit adds no such claim and does not alter those gates.

## Change and validation boundary

The only code change is the additive lifecycle-aware policy entry point in `android_pack.rs`, with unit tests for decision precedence and a regression assertion that the legacy decision remains unchanged. No change was made to `PEERS.md` or shared maps; those files are lead-owned. The peer's Android service and desktop builder were not copied.

## Validation

Host: SteamOS Linux x86-64, `rustc 1.100.0`, `cargo 1.100.0`.

| Command | Result |
|---|---|
| `cargo test -p oot-platform-support --locked` | Passed: 30 tests, including the two lifecycle-policy tests. |
| `cargo test --workspace --locked --quiet` | Passed: 285 tests; 10 native-compiler tests ignored because `OOT_BUILD_TEST_COMPILER` was not supplied. |
| `cargo fmt --all -- --check` | Passed. |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passed. |
| `git diff --check` | Passed. |

These are host-side Rust checks. No Android device, SDK, app-local compiler, signing, or Adreno runtime check was run for this increment.
