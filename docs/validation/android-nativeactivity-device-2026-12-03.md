# Android NativeActivity device verification — 2026-12-03

Closes #72. Built and ran only the authored synthetic C/Rust ABI fixture.
Source baseline: `066a98bcbd04c0b1ec356f9c8ad8900c92de4404`.
Host: SteamOS 3.9.5 x86-64, Rust/Cargo 1.100.0, Python 3.14.6,
Ruff 0.17.5, NDK 30.0.16248370 (Clang 21.0.0), SDK platform 36,
build-tools 35.0.1, OpenJDK 21.0.13. Java was supplied from an existing
user-local JDK; no system installation was needed.

```sh
JAVA_HOME="$LOCAL_JDK" PATH="$LOCAL_JDK/bin:$PATH" bash tools/probes/abi/package_android_apk.sh
python3 -B -m unittest tools.probes.android.test_run_android_abi
ruff check --ignore EXE001 tools/probes/android/run_android_abi.py tools/probes/android/test_run_android_abi.py
bash -n tools/probes/abi/package_android_apk.sh
python3 -B tools/probes/android/run_android_abi.py --apk target/android-apk/OotAbiProbe.apk --serial "$AUTHORIZED_TARGET" --aapt2 "$ANDROID_SDK_ROOT/build-tools/35.0.1/aapt2" --timeout-seconds 90
git diff --check
```

Packaging passed in 8.9 seconds, including manifest/package identity,
NativeActivity entry point, ELF64 ARM64, 16 KiB ELF/APK alignment and synthetic
signature checks. APK SHA-256:
`03010b89d3829902d39a7213cf68b9cfe90eb58eb06fb71f1324f17ca152fff1`.
Nine verifier tests passed. Unfiltered Ruff reports existing EXE001 because the
verifier has a shebang with mode 100644; the command explicitly invokes Python
and scopes that documented exception. No verifier source or tests changed.

Immediately before mutation the connected previously authorized physical
Samsung SM-X840 was reconfirmed as arm64-v8a, API 37. The documented verifier
ran through its Python `run_probe` entry point with equivalent explicit
arguments and a private per-command result logger. It checked fixture absence,
installed without replacement for the current user, launched NativeActivity,
and required the fresh nonce and process-ID matched C/Rust driver PASS result.
The 90-second-bounded run passed in 5.11 seconds. Uninstall succeeded; a separate
bounded `pm list packages --user <current-user> -u` check confirmed fixture
absence. Identifiers and raw outputs remain local; no personal data was read.

Independent Sol reviewed the existing verifier and packaging before mutation,
then re-reviewed actual device evidence and this final record. This is physical
synthetic NativeActivity acceptance only. App-local compilation, owner/production
signing, Adreno rendering, game execution, full owner-copy acceptance, production
first boot and spec approval remain separate. The temporary synthetic signing
key is removed by the packaging script. No Windows/macOS/iOS job was manually
started or retried; hosted checks are outside device acceptance.
