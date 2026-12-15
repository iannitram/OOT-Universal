# Apple U11 peer helper adaptations — 2026-12-14

Scoped provenance and validation record for the pure-Rust Apple helper modules split into [#315](https://github.com/iannitram/OOT-Universal/issues/315). No crate calls these library helpers yet, so `U11` roadmap status remains unchanged.

## Provenance & license boundary

- **`oot_platform_support::apple_provisioning` & `apple_signing`** (`MIT`, `Copyright (c) 2026 seedds`, `Copyright (c) 2026 jhaizhou`, retained in [`crates/platform-support/licenses/nx2apple-MIT.txt`](../../crates/platform-support/licenses/nx2apple-MIT.txt)): adapted from [`LNPANDY/NX2Apple`](https://github.com/LNPANDY/NX2Apple/tree/02a1faf68adad8dc86a0c5ed73464816c28f32b9) `AppSignature.swift`, `BuildFailureClassifier.swift`, and `ShellInstall.swift` (`MobileProvisionProfile::parse_from_bytes`, `classify_apple_signing_error`, `plan_three_step_signing_attempts`, `decide_next_signing_step`).
- **`oot_platform_support::apple_metal`** (`MIT`, `Copyright (c) 2026 seedds`, retained in [`crates/platform-support/licenses/nxnative-MIT.txt`](../../crates/platform-support/licenses/nxnative-MIT.txt)): adapted from [`seedds/nxnative`](https://github.com/seedds/nxnative/tree/6304ee3c50f92b400dc1fc8dd4e2c35950b70c69) `dmsh_mtlcache.py`, `ios_metal.py`, `vol_space.py` (`a886c5a19464`), and `pack_app.py` (`d589b0f25d07`) (`apple_metal_compiler_flags`, `canonicalize_metal_cache_key`, `check_scratch_volume_space`, `audit_macos_app_bundle_dir`).

## Host verification

- `cargo fmt --all --check`: passed (exit `0`).
- `cargo clippy --locked -p oot-platform-support --all-targets -- -D warnings`: passed (exit `0`).
- `cargo test --locked -p oot-platform-support --test apple_lifecycle_and_metal`: passed (`4` integration tests).
- Physical macOS and iOS signed device installation, provisioning renewal, and Metal runtime integration remain open on owner hardware.
