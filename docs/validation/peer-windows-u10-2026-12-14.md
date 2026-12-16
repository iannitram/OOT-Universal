# Windows U10 peer and layout helper adaptations — 2026-12-14

Scoped provenance and validation record for the pure-Rust Windows helper modules split into [#314](https://github.com/iannitram/OOT-Universal/issues/314). No crate calls these library helpers yet, so `U10` roadmap status remains unchanged.

## Provenance & license boundary

- **`oot_platform_support::windows_paths`** (`GPL-3.0-or-later`, authored here): pure `%LOCALAPPDATA%` / `%APPDATA%` folder layout resolver and deterministic release-directory allowlist verifier (rejecting symlinks and Win32 `FILE_ATTRIBUTE_REPARSE_POINT` non-surrogate reparse tags).
- **`oot_platform_support::windows_fossilize`** (`GPL-3.0-or-later`, covered by root [`LICENSE`](../../LICENSE)): adapted from [`pixl27/ProjectReLink` `host/steam_shader_env.h`](https://github.com/pixl27/ProjectReLink/blob/6522f22aff59a933339404b77c321ff93d752c86/host/steam_shader_env.h) (reviewed at `54c76d55c8182a9eaca0db82a12c438842236038`). Provides `sanitize_windows_launch_env`, `compute_fossilize_overlay`, and `classify_steam_shader_env` while keeping the selected runtime base pinned at `16cba0845075868d211c63674156fa37401d852e`.

## Host verification

- `cargo fmt --all --check`: passed (exit `0`).
- `cargo clippy --locked -p oot-platform-support --all-targets -- -D warnings`: passed (exit `0`).
- `cargo test --locked -p oot-platform-support --test windows_desktop`: passed (`4` integration tests).
- Real Windows launch verification with Steam shader pre-caching enabled remains open on owner hardware.
