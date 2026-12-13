# Local validation and synthetic fixtures

## Rust checks

The repository pins Rust and Cargo to `1.100.0` in `rust-toolchain.toml`. Rustup
selects that release in the repository and the hosted workflow installs the same
release. From the repository root, reproduce the desktop CI checks with:

```sh
rustup show active-toolchain
cargo fmt --all --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

Hosted checks are split into two workflows. Both run on every push to main and
every pull request:

- `Rust checks` (`rust.yml`) gates `test` on `ubuntu-latest` and `windows-latest`
  and `cross-check` for `aarch64-linux-android`.
- `Rust checks (Apple)` (`rust-apple.yml`) gates `test` on `macos-latest` and
  `cross-check` for `aarch64-apple-ios` and `aarch64-apple-ios-sim` on
  `macos-latest`.

Each `cross-check` job runs `cargo check --locked --workspace --target TARGET`.
Run a target check locally after installing that Rust target with
`rustup target add TARGET`. The split exists because hosted macOS arm64 jobs can
queue for hours and be cancelled before a runner is acquired, which otherwise
reddens the Linux, Windows and Android result. No command was removed or
weakened. A cancelled or never-started Apple job is still not a pass: the Apple
legs are unproven for that commit until the job is re-run and succeeds. The current workspace has no target SDK dependencies for a Rust-only
check, which can also run on Linux with the target standard library installed. Linking an
iOS app requires the Apple SDK and toolchain. These checks establish Rust
compilation only. Native linking, packaging, signing, installation and
runtime behavior require separate checks.

## Fixture and artifact rules

Tests, probes, and hosted jobs may use only synthetic inputs created for this
repository: minimal generated source programs, shaders, metadata, and fake
directory/archive layouts. They must not use or retain owner game libraries,
game binaries, extracted game assets, decompiled or generated game code, or
game-derived data. Do not put such material in the repository, test fixtures,
workflow caches, logs, or uploaded artifacts. Keep private local validation
evidence outside tracked files and CI artifacts; report only the check names,
tool versions, and pass/fail results in project records.

Synthetic checks demonstrate only the behavior exercised by their generated
inputs. They do not establish compatibility with an owner copy or prove a
playable build. Hosted billing is managed outside this repository; a billing
failure before workflow steps is not a source or test failure.
