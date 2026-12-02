# SteamOS and Android phase — 2026-12-02

## Audited state

The fresh checkout started at main `066a98bcbd04c0b1ec356f9c8ad8900c92de4404`.
The selected base remains ProjectReLink v0.7.9.2 at
`16cba0845075868d211c63674156fa37401d852e`; Longshot is a reference.
The live issue audit found #109 and #115 in progress and #72 open without a claim.
The only open PR was #118, head `85da9c04ac79b7fb8861f390b8289e27b7fa29f0`,
targeting main. It had no submitted reviews or review threads and GitHub reported
a merge conflict. Its recorded hosted checks were successful; those checks do
not establish execution on this SteamOS host or the connected Android target.

## SteamOS build verification

Host: SteamOS 3.9.5, x86-64. Rust/Cargo 1.100.0, Clang 22.1.8,
Python 3.14.6, GCC 16.1.1 (`cc`, used by both standalone C probe scripts).
Clang was selected explicitly for the nine compiler-dependent build checks.
The following commands passed on the audited main revision:

```sh
cargo build --locked --workspace --all-targets
cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
OOT_BUILD_TEST_COMPILER=/usr/bin/clang cargo test --locked -p oot-build-probe -- --ignored
bash tools/probes/abi/run_native.sh
bash tools/probes/shared-library/run-linux.sh
```

The normal workspace run leaves nine compiler-dependent checks ignored. The
explicit native run above passed all nine: compressed snapshot (one), native
failure/cache/publication checks (seven), and setup (one). The standalone ABI
driver passed. The shared-library script passed the exact transform/version,
missing-symbol and unload checks, rejected a missing library, and passed the
C-library-to-Rust function-table bridge. All inputs were authored fixtures.

The six benchmark summarizer tests also passed with
`python3 -B -m unittest discover -s tools/benchmark`; configured strict Python
lint passed with `ruff check tools/benchmark` (Ruff 0.17.5) after an import
formatting fix. No tests were added. `git diff --check` passed.

Independent Sol review and final re-review approved the completed SteamOS
diff and evidence with no findings. Sol independently repeated all six summary
tests, configured Ruff and the diff whitespace check.

These results prove synthetic build and loader behavior on this host. They do
not establish a playable runtime, handheld frame rate, controller/audio behavior,
Game Mode integration or owner-copy acceptance. No Windows, macOS or iOS jobs
were started or retried. Automatically triggered hosted jobs remain out of scope.

## Separate acceptance gates

| Gate | Status and evidence still required |
| --- | --- |
| Spec approval | Open; SPEC.md still says not yet. |
| SteamOS runtime acceptance | Open under #109; requires owner-selected candidate installs, isolated save, matched conditions, frame samples and a separate 30-minute soak. See [benchmark procedure](base-benchmark.md#steamos-owner-device-evidence). |
| Android loader execution | Open under #115 / #118; target confirmation is pending. Read-only enumeration found one physical Samsung SM-X840, arm64-v8a, API 37. No serial or private identifier is recorded here. No device mutations or Android builds ran in this preparation pass. |
| Android NativeActivity execution | Open under #72; requires separate authorized APK launch and cleanup evidence. |
| Android app-local compilation | Open; host NDK linkage or loader execution does not establish it. |
| Signing | Open; synthetic test signing is not owner or production signing acceptance. |
| Owner-copy acceptance | Open; private inputs were not accessed during this pass. |
| Production first boot | Open; synthetic fixtures do not establish it. |

## Continuation

Continue the existing #109 and #115 claims; do not duplicate them. Recheck issue
comments and PR heads before device work or publishing more changes. Confirm the
connected target with the owner before mutations and use the documented bounded,
explicit-target runner. Keep raw captures, game inputs, saves, keys and generated
game outputs outside Git and CI. Publish only the permitted conditions and summary.
