# Android synthetic loader device verification — 2026-12-03

Issue #115 / PR #118. The repeated Android `dlopen failed:` wrapper is now
accepted while retaining the exact quoted missing operand, exit 1 and empty
stdout requirements. Wrong dependency and permission diagnostics remain rejected.
Only authored synthetic artifacts were built and staged.

Host: SteamOS 3.9.5 x86-64; Python 3.14.6, Ruff 0.17.5;
NDK 30.0.16248370, Clang 21.0.0, Android API 24 link target.
Authorized physical target reconfirmed immediately before execution:
Samsung SM-X840, arm64-v8a, API 37 (not an emulator).

Commands passed:
```sh
python3 -B -m unittest discover -s tools/probes/android
ruff check tools/probes/android/run_android_shared_library.py tools/probes/android/test_run_android_shared_library.py
bash tools/probes/android/build-android-shared-library.sh
python3 -B -m tools.probes.android.run_android_shared_library --serial "$AUTHORIZED_TARGET" --loader target/android-arm64/oot-shared-loader --library target/android-arm64/liboot_probe.so --timeout-seconds 90
git diff --check
```
The documented runner was invoked through its Python `run_probe` entry point
with equivalent explicit arguments and a private logging wrapper. All 29 mocked
Android tests passed. The link script verified ELF64/AArch64, exports and dynamic
loader linkage. The bounded physical run completed in 0.53 seconds: exact
transform(42), version 1, missing symbol rejection and `dlclose` passed; missing
library execution returned exit 1, empty stdout and the exact operand diagnostic.
The runner removed owned staging; a separate bounded ADB `test ! -e` confirmed
its absence. Target identifiers and raw command/log output remain private.

Independent Sol approved the final code before the device run and separately
reviewed the device evidence afterward. GitHub formal review state is separate.
This completes the #115 synthetic loader scope pending merge. NativeActivity
execution (#72), app-local compilation, signing, full owner-copy acceptance,
production first boot and spec approval require their own evidence. Hosted
checks do not establish device acceptance. No Windows/macOS/iOS job was manually
started or retried, and no game inputs or private artifacts entered Git/CI.
