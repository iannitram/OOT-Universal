# Android authored G2 execution — 2026-12-03

Issue #154. Both pinned per-instruction emitters were separately invoked and
compiled through the existing host G2 checks, then linked for Android ARM64 API
24. The new exporter retains the verified executables in ignored output.
No game copy or game-derived instruction is used.

Pins: ProjectReLink `16cba0845075868d211c63674156fa37401d852e` and reference
Longshot `fa2cc03aa5c2369dea53856d4b11bdb9d0299b3b`.
Host: SteamOS 3.9.5 x86-64, Python 3.14.6, Ruff 0.17.5,
NDK 30.0.16248370 / Clang 21.0.0. Host compiler Clang 22.1.8.

```sh
bash tools/probes/android/build-android-g2.sh
python3 -B -m unittest tools.probes.android.test_run_android_g2
ruff check tools/probes/android/run_android_g2.py tools/probes/android/test_run_android_g2.py
bash -n tools/probes/android/build-android-g2.sh
python3 -B tools/probes/android/run_android_g2.py --serial "$AUTHORIZED_TARGET" --timeout-seconds 90
git diff --check
```

Eight mocked runner tests, Ruff, shell syntax and diff checks pass. The build
retains the original host emitter/lifter checks and validates exported ELF64
AArch64 PIE/system linker64 metadata. Both 8,472-byte executable outputs are
byte-identical with SHA-256
`1e35f9f0d273abf9f116ef9d2031a22a3f962217af2986a122a15c68a25b19a5`.
Separate emitter provenance does not imply different executed machine code.

After independent Sol readiness approval, the intended previously authorized
physical Samsung SM-X840 was freshly identified as arm64-v8a, API 37.
Another connected target was left untouched. Hashes were rechecked immediately
before staging. The documented `run_fixtures` API ran with equivalent explicit
target/artifact arguments, a 90-second overall bound and 15-second command
bounds, with a private per-command result logger.

Both distinct staged executions returned exactly exit zero and byte-empty
stdout/stderr. The combined device run passed in **0.21 seconds**.
The runner confirmed owned-directory removal and absence; a separate bounded
ADB check independently confirmed absence. Sol reviewed actual per-command
evidence and artifact identity after execution. Raw logs and target identifiers
remain local.

This exercises ADD including wrap, CBZ destinations, bounded little-endian
STR/LDR and one MOVI vector immediate for the authored fixture. Android execution
of the lifted branch/caller/callee scenarios is not established by these two
executables; those run only in the host checks. Broad instruction coverage,
guest address mapping/threading, production Rust ABI integration, app-local
compilation, game compatibility, signing and owner-copy acceptance remain open.
No Windows/macOS/iOS job was manually started or retried. No PR merged.
