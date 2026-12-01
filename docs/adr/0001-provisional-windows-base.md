# 0001 Provisional Windows base

**Status** Provisional for Windows integration. The full G1 base decision remains open for SteamOS handheld evidence.

Use ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e` as the first recompiler to exercise against the Universal Windows build and Rust runtime boundary. The pin matches the existing `import/relink` reference.

On the RTX 3090 Ti, both candidates reached the 60 FPS cap in the same Market scene. ProjectReLink had the lower 99th-percentile frame time in the matched 60-second sample. Longshot had the shorter worst frame in that sample. ProjectReLink also follows the C++/Python-to-C build boundary in the current spec. The benchmarked Longshot nightly uses a Rust builder and emits LLVM IR. Keep it available for the SteamOS comparison. [Windows benchmark results](../validation/base-benchmark.md#windows-desktop-evidence)

ProjectReLink completed its 30-minute Windows soak. Longshot's rerun encountered Windows low virtual memory and the desktop required a reboot. The Windows stability evidence supports proceeding with ProjectReLink first. [Windows benchmark results](../validation/base-benchmark.md#windows-desktop-evidence)

Start the integration at the recompiler boundary. The Windows DLL probe now invokes the emitted C for an authored AArch64 `ADD` through the Rust function table. The probe reads the emitter and lifter files temporarily from the pinned import's `third_party/a64-kit/lift/`. Use the build probe's private staging and verification contract as the next boundary for generated libraries. Before importing source, record the exact files, dependency licenses, and notices in the reuse ledger, including the a64-kit and Suyu notices, and inventory the selected recompiler's host calls for G3. [Windows DLL probe](../../tools/probes/shared-library/README.md)

Finalize the cross-platform base decision after the SteamOS handheld comparison. Revisit the integration boundary if that comparison favors the maintained Longshot revision. [Spec and benchmark gate](../../SPEC.md#base)
