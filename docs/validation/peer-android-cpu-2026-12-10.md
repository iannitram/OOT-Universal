# Android CPU-topology policy import — December 10, 2026

Issue [#203](https://github.com/iannitram/OOT-Universal/issues/203).
This increment adapts a missing caller-facing worker budget from public peer
source. It does not collect device telemetry, schedule work or establish an
Android build/performance result.

## Peer and source evidence

The live BananaNative `android` head resolved to
`8b0084c16646e80d8bf6c3b25759522a5b98f879`. Its
[`CpuCores.java`](https://git.eden-emu.dev/Wick3dPhant0m/BananaNative/src/commit/8b0084c16646e80d8bf6c3b25759522a5b98f879/android/app/src/ondevice/java/dev/nxnative/android/CpuCores.java)
last changed in
[`1d2aec48239c37d7cdb9765032ffdb7a7652b079`](https://git.eden-emu.dev/Wick3dPhant0m/BananaNative/commit/1d2aec48239c37d7cdb9765032ffdb7a7652b079).
The isolated `shaderWorkers(long[], int)` decision counts cores whose maximum
clock is at least 75% of the highest supplied clock. With no positive clocks
it uses available cores minus two, with a minimum of one. The donor then caps
its shader workers at four because each worker holds shader-profile tables.

Only the relative-clock classification and unknown-clock fallback are adapted.
**The shader-specific four-worker cap is not imported.** This project has not
established that memory cost for its compiler or pack steps. No donor sysfs
reader, Java framework adapter, scheduler or game-support behavior is copied.

The donor's [MIT license](https://git.eden-emu.dev/Wick3dPhant0m/BananaNative/src/commit/8b0084c16646e80d8bf6c3b25759522a5b98f879/LICENSE)
is byte-identical to the existing retained
[`banananative-MIT.txt`](../../crates/platform-support/licenses/banananative-MIT.txt).
The adapted Rust module retains its SPDX declaration, contributor credit and
notice pointer. Public source hashes checked during this import:

| Source | SHA-256 |
| --- | --- |
| `CpuCores.java` at the exact head above | `e931f6a4d7f8509b5897015b440441521fcc5c9bf17b913b84cc8fcc3b443b63` |
| Root `LICENSE` / retained MIT notice | `60bd43a36da5c41a946db7091deb10c4cb405a4955169ec1bf89008f0c436f2a` |

Droidplay-core's live `main` remained
[`f9c4792d9a86ba67381562739c069f40d037943f`](https://github.com/enjoyerofslop/droidplay-core/commit/f9c4792d9a86ba67381562739c069f40d037943f),
the revision already reviewed in the December 8 audit. Its Android layer-scratch
renderer path remains coupled to that runtime and is not an isolated policy
import for this crate. No renderer code or game-derived material was imported.

## Existing gap and integrated API flow

`AndroidPackReadings::decide` already applies battery and thermal readings to
the caller's requested worker count. It has no topology bound: a cool reading
with eight requested workers returns eight, even if the caller knows only two
cores fit its chosen high-clock policy. The existing lifecycle-aware entry
point likewise accepts its requested count from the caller.

The new [`android_cpu`](../../crates/platform-support/src/android_cpu.rs)
module provides `cpu_worker_limit` and an opt-in
`AndroidPackReadings::decide_with_cpu_topology` entry point. The latter computes
the topology limit, bounds the request, then calls the existing `decide` API.
For example, two 3.2 GHz and two 2.0 GHz readings select two workers; the normal
thermal policy can still reduce those to one, and low battery can still wait.
An explicit request of one stays one. Existing callers retain their behavior.
Lifecycle-aware callers can pass the bounded request to
`decide_with_lifecycle`; this helper does not replace its game/cooldown gates.

The adaptation validates one available CPU set before deciding: 1–256 available
logical CPUs, no more readings than available CPUs, unique indices within that
set, and no allocation. The 256 limit is an input/work budget, not an assertion
about hardware. Missing/zero frequencies are unknown. Partial positive readings
select only the known eligible subset; when every clock is unknown, the donor's
reserve-two fallback applies. Invalid topology is an error before pack policy.

The threshold is `highest - highest / 4`, exactly `ceil(3 * highest / 4)` without
overflow, including at `u64::MAX`. Relative-clock policy cannot prove that a
clock reading is physically plausible. A bad high outlier can conservatively
reduce the selected count; it cannot increase workers beyond the validated
available-core set. The future platform adapter owns telemetry freshness,
physical plausibility, CPU-set indexing and whether this opt-in heuristic fits
its workload. No affinity, live frequency read or performance guarantee is made.

## SteamOS validation

Host: Linux x86-64, Rust `1.100.0 (0ef1bc386 2026-11-09)`, Cargo
`1.100.0 (3acc79c0c 2026-11-05)`. No device was queried or mutated.

| Command | Result |
| --- | --- |
| `cargo test --locked -p oot-platform-support --test android_cpu` | 6 grouped authored regressions passed. |
| `cargo test --locked -p oot-platform-support` | 30 existing unit tests plus the 6 new integration tests passed; no configured skips. |
| `cargo build --locked -p oot-platform-support --all-targets` | Passed. |
| `cargo clippy --locked -p oot-platform-support --all-targets --all-features -- -D warnings` | Passed. |
| `cargo fmt --all --check` | Passed. |
| `git diff --check` | Passed. |

Regressions cover big/little and equal clocks, inclusive/fractional threshold
boundaries, maximum integer clocks, unknown and partial telemetry, outliers,
duplicate/out-of-range IDs, input budgets, request limits and composition with
the existing battery/thermal rules. The legacy cool eight-worker result is
explicitly preserved.

## Still owed

Independent final-head review and hosted checks remain separate from these
local results. A production app must collect fresh topology/readings, opt in,
and own scheduling, cancellation and lifecycle handling. This import does not
establish app-local compiler execution, actual shader compilation, an
optimization, Adreno presentation, signing or game acceptance. The active
compiler feasibility probe remains a separate issue and implementation.
