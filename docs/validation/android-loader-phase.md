# Android loader preparation — 2026-12-02

## Scope

This continues #115 and PR #118 from head
`85da9c04ac79b7fb8861f390b8289e27b7fa29f0`, reconciled with main
`066a98bcbd04c0b1ec356f9c8ad8900c92de4404` in a fresh worktree.
The selected base remains ProjectReLink v0.7.9.2 at
`16cba0845075868d211c63674156fa37401d852e`; Longshot remains a reference.
The authored C-only loader does not use game inputs or establish production ABI
or app-local compilation acceptance.

## SteamOS verification

SteamOS 3.9.5 x86-64, Python 3.14.6, Ruff 0.17.5. Run from the repository root:

```sh
python3 -B -m unittest tools.probes.android.test_run_android_abi tools.probes.android.test_run_android_shared_library tools.probes.android.test_run_android_vulkan
ruff check tools/probes/android/run_android_shared_library.py tools/probes/android/test_run_android_shared_library.py
git diff --check origin/main
```

All 28 mocked Android checks passed, including 11 shared-library runner tests.
Configured strict Ruff and the diff whitespace check passed. Independent Sol
review identified the diagnostic/token issues below; Luna fixed them and final
Sol re-review approved the finished diff and evidence with no findings. Sol
independently repeated the 28 tests, Ruff and whitespace checks. These are mocks;
their printed PASS messages are not Android device evidence.

The reconciled workspace also passed `cargo build --locked --workspace --all-targets`,
`cargo test --locked --workspace --quiet`, `cargo fmt --all --check` and
`cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`
on SteamOS with Rust/Cargo 1.100.0. The normal workspace test run retains its
nine compiler-dependent ignored checks; those passed separately on audited main.
Changed documentation relative file links resolve.

The runner requires a single ASCII alphanumeric staging token before mutation.
Its missing-library diagnostic must name the requested absent library, rather
than another missing dependency. Regression cases exercise both rejections,
cleanup after deadline expiry, and refusal to clean an unowned path after mkdir
failure. The runner is executable to match its shebang and configured lint.

## Device and acceptance gates

Read-only enumeration found one physical Samsung SM-X840, arm64-v8a, API 37.
No serial or private device identifier is recorded. Owner confirmation that it
is the intended target is pending. No Android build, push, install or runtime
mutation ran during this preparation pass. Runtime remains gated.

Still owed: build the authored loader/library through the authorized Android
route; execute the exact positive and missing-library negative checks through
the bounded explicit-target runner; verify removal of its owned staging path;
and record device type, ABI, API and tool versions without identifiers.

PR #118 records earlier Windows mocked tests and hosted API 24 NDK linkage.
Those establish their recorded scopes only. Newly added regressions were run
on SteamOS; a Windows rerun is outside this phase and was not attempted. Hosted
checks triggered by this PR are outside device acceptance. No Windows, macOS
or iOS jobs were manually started or retried.

NativeActivity execution (#72), Adreno readback, app-local compilation, signing,
owner-copy acceptance, production first boot and spec approval remain separate
open gates. Keep #115 open until its device acceptance is complete; use
`Refs #115` rather than `Closes #115` meanwhile.
