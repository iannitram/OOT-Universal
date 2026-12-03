# Android physical Vulkan readback — 2026-12-03

Issue #153 follows the implemented runner in #88 with actual hardware evidence.
Physical target: previously authorized Samsung SM-X840, arm64-v8a, API 37,
reconfirmed before any mutation. Multiple devices were connected; metadata
selection matched only the previously authorized tablet and the runner addressed
that one explicit target throughout. No other target was mutated.

Host: SteamOS 3.9.5 x86-64, Python 3.14.6, Ruff 0.17.5, NDK
30.0.16248370 / Clang 21.0.0, API 24 link target, glslc 2026.2.

```sh
python3 -B -m unittest tools.probes.android.test_run_android_vulkan
ruff check --ignore EXE001 tools/probes/android/run_android_vulkan.py tools/probes/android/test_run_android_vulkan.py
bash -n tools/probes/android/build-android-vulkan.sh
bash tools/probes/android/build-android-vulkan.sh
python3 -B tools/probes/android/run_android_vulkan.py --serial "$AUTHORIZED_TARGET" --compute target/android-arm64-vulkan/vulkan-compute-probe --draw target/android-arm64-vulkan/vulkan-draw-probe --compute-shader target/android-arm64-vulkan/compute.spv --vertex-shader target/android-arm64-vulkan/triangle.vert.spv --fragment-shader target/android-arm64-vulkan/triangle.frag.spv --timeout-seconds 90
git diff --check
```

Nine mocked checks passed. Ruff's existing EXE001 is scoped explicitly because
the verifier has a shebang with mode 100644; reproduction invokes Python.
Fresh shader compilation and ELF64/AArch64 PIE, linker64 and libvulkan.so checks
passed. Device invocation used the documented `run_probes` API with equivalent
explicit arguments and a private per-command result logger.

The runner now requires exactly one selected GPU report from each executable,
with an authoritative integrated/discrete type suffix; misleading tokens in
the free-text device name cannot override the type. Sol found that ambiguity
in the first diff; the correction and CPU/virtual regressions passed final
independent code re-review before mutation.

Both `--hardware` executions selected **Mali-G1-Ultra MC12**, integrated,
Vulkan **1.3.305**. Compute returned the exact mapped `0x13579bdf` result;
the offscreen draw verified the red center and unchanged background corner.
The combined bounded run passed in **0.64 seconds**. Both exited zero; non-fatal
driver stderr was retained privately. Runner removal succeeded and an independent
bounded `test ! -e` confirmed owned staging absent. Sol independently reviewed
the actual private command evidence, exact local hashes and sanitized summary.

| Authored artifact | SHA-256 |
| --- | --- |
| Compute executable | `93ed9831698466400fd3462058cfd4d06dbb22cb9c919f96d12a9b68dc865f39` |
| Draw executable | `ba346660bf4668b506724f1f38c5dbcd6f44dde61d4fcd32a381c777cebd836e` |
| Compute SPIR-V | `58af1bf73f27e2fe7c445547882d50c0aa6d9542e930f4e0d91e61fa60ef2d61` |
| Vertex SPIR-V | `318a063742d0255cac5e4ff5d2d27550c480cc4d75639c086c6a4a22735d2f86` |
| Fragment SPIR-V | `0864b7239f064010f2c495b174bf1fe49762bc582738ff37349350b3447a30ee` |

This completes physical Mali synthetic compute/offscreen readback. It does not
establish Adreno, presentation/surface recovery, production/game rendering,
app-local compilation, signing or owner-copy acceptance. NativeActivity and
shell loader execution remain separately evidenced. No private inputs/raw logs
entered Git/CI; no Windows/macOS/iOS job was manually started or retried.
