# Android Context storage bridge — 2026-12-03

Issue #156. A separately named authored NativeActivity fixture obtains actual
`Context.getFilesDir()` and `getNoBackupFilesDir()` via checked JNI calls.
Its Rust static library supplies these roots to the existing Android settings
and build-root helpers. It checks missing-file defaults, atomic settings
save/load and the exact `oot-universal/synthetic-build` suffix with staging
and publication siblings. It does not invoke a compiler.

Both Context roots are validated before any writes. Fixture nonce leaves are
created exclusively; invalid roots and reused nonce paths fail. JNI retrieves
the run nonce first and clears checked exceptions, so subsequent path failures
emit a correlated failure. A separately named current-user APK prevents overlap
with the earlier ABI fixture. All writes belong to this disposable app.

## Local checks

Host: SteamOS 3.9.5 x86-64, Rust/Cargo 1.100.0, Python 3.14.6,
Ruff 0.17.5, NDK 30.0.16248370 / Clang 21.0.0, API 24,
SDK platform 36/build-tools 35.0.1, OpenJDK 21.0.13.

```sh
cargo test --locked --manifest-path tools/probes/android-storage/Cargo.toml
cargo fmt --manifest-path tools/probes/android-storage/Cargo.toml -- --check
cargo clippy --locked --manifest-path tools/probes/android-storage/Cargo.toml --all-targets -- -D warnings
python3 -B -m unittest tools.probes.android.test_run_android_storage
ruff check tools/probes/android/run_android_storage.py tools/probes/android/test_run_android_storage.py
bash -n tools/probes/android-storage/package_android_storage.sh
JAVA_HOME="$LOCAL_JDK" PATH="$LOCAL_JDK/bin:$PATH" bash tools/probes/android-storage/package_android_storage.sh
python3 -B tools/probes/android/run_android_storage.py --apk target/android-storage/OotStorageProbe.apk --serial "$AUTHORIZED_TARGET" --aapt2 "$ANDROID_SDK_ROOT/build-tools/35.0.1/aapt2" --timeout-seconds 120
git diff --check
```

Three Rust tests and nine mocked runner tests passed. The packager uses
explicit tooling environment, verifies ELF64/AArch64 and at least one 16 KiB
LOAD segment, both exported entry symbols, embedded ELF equality, manifest,
APK alignment and temporary synthetic signing. Local keys are removed on exit.

| Authored artifact | SHA-256 |
| --- | --- |
| Native library | `60f5460b8cdcdbda5b58a8ea27f2f325ee9d16411f68299ffd0ee1608002d815` |
| Synthetic APK | `d0df0aa5fff4ad4a94bd5c92215c71889de6b53d67c85be371ef56473403425c` |

## Physical result and review

The previously authorized physical Samsung SM-X840 was freshly reconfirmed:
arm64-v8a, API 37. Another connected target was left untouched.
After Sol readiness approval, the documented `run_probe` API ran with equivalent
explicit arguments and private per-command logging. It required absent fixture
package/process, non-replacing `adb install -R` for the current user, cold
NativeActivity launch and a fresh nonce/PID-matched exact Rust-result PASS.
The bounded run passed in **4.60 seconds**. Uninstall and runner absence check
passed; a separate bounded package query independently confirmed absence.

Sol found missing nonreplacement flags, validation-before-write/nonce ownership,
JNI error sequencing, hard-coded packaging paths and a realistic streamed-ADB
success mismatch. All were fixed with focused required regression checks and
final independent readiness re-review before mutation. Sol independently matched
actual APK/ELF hashes and per-command device evidence after execution. Agent
review does not imply a formal GitHub review submission.

This completes authored Context-to-Rust storage wiring and settings execution.
It is separate from app-local compiler availability, native build execution,
signing acceptance, graphics, game execution and full owner-copy acceptance.
No private paths/identifiers or raw logs/captures entered Git/CI; no
Windows/macOS/iOS job was manually started or retried. No PR merged.

## Owner pause checkpoint

The owner requested pause before final documentation review and publication.
Code readiness and physical evidence have final independent Sol approval;
this evidence note is a pushed checkpoint and still needs final text review.
Do not restart tests, builds or device operations until the owner resumes.
