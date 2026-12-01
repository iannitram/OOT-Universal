# 0001 Select ProjectReLink

**Status** Accepted by the owner on 2026-12-01. SteamOS validation and the remaining G1 provenance and compatibility checks are open.

Use ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e` as the base. The pin matches the existing `import/relink` reference.

On the RTX 3090 Ti, both candidates reached the 60 FPS cap in the same Market scene. ProjectReLink had the lower 99th-percentile frame time in the matched 60-second sample. Longshot had the shorter worst frame in that sample. ProjectReLink also follows the C++/Python-to-C build boundary in the current spec. The benchmarked Longshot nightly uses a Rust builder and emits LLVM IR. Keep it available for the SteamOS comparison. [Windows benchmark results](../validation/base-benchmark.md#windows-desktop-evidence)

Use the selected ProjectReLink build path as the common code-generation standard across Windows, Linux, iOS and Android. Implement the required platform host interfaces, rendering, packaging and lifecycle natively for each target; do not substitute a separate emulator-based execution path on mobile or Linux. This direction does not establish that ProjectReLink already builds or runs on those targets. Toolchain feasibility, per-platform integration and owner-device acceptance remain open, including SteamOS validation.

ProjectReLink completed its 30-minute Windows soak. Longshot's rerun encountered Windows low virtual memory and the desktop required a reboot. The Windows stability evidence supports proceeding with ProjectReLink first. [Windows benchmark results](../validation/base-benchmark.md#windows-desktop-evidence)

Start the integration at the recompiler boundary. The Windows DLL probe invokes the emitted C for an authored AArch64 `ADD` through the Rust function table. Emitted `STR` and `LDR` use Rust-owned scratch memory through that same table. The probe reads the emitter and lifter files temporarily from the pinned import's `third_party/a64-kit/lift/`. Use the build probe's private staging and verification contract as the next boundary for generated libraries. Before importing source, extend the reuse ledger to cover the selected build dependencies, licenses, and notices, and inventory ProjectReLink's host calls for G3. [Windows DLL probe](../../tools/probes/shared-library/README.md)

Validate ProjectReLink on SteamOS handhelds and keep Longshot as a reference. [Spec and benchmark gate](../../SPEC.md#base)
