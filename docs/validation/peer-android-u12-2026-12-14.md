# Android U12 peer helper adaptations — 2026-12-14

Scoped provenance and validation record for the three pure-Rust Android helper modules split into [#313](https://github.com/iannitram/OOT-Universal/issues/313). No crate wires these library modules into a live Android runtime yet, so `U12` roadmap status remains unchanged.

## Provenance & license boundary

- **Donor repository**: [`Wick3dPhant0m/BananaNative`](https://git.eden-emu.dev/Wick3dPhant0m/BananaNative/src/commit/bf88eb129dc87d83700d59c93a8dd2c598ce8b91) (`MIT`, `Copyright (c) 2026 seedds` and `Copyright (c) 2026 Swap2-Native contributors`, retained verbatim in [`crates/platform-support/licenses/banananative-MIT.txt`](../../crates/platform-support/licenses/banananative-MIT.txt)).
- **Excluded paths**: All GPL-3.0 paths listed in the donor's `android/NOTICE.md` were excluded from inspection and adaptation.
- **Adapted modules**:
  1. `oot_platform_support::android_saf_copy` — adapted from `CopyPlan.java` and `PickedPath.java` at `bf88eb129dc87d83700d59c93a8dd2c598ce8b91` (`plan_saf_copy`, `sanitize_display_name`, `check_saf_free_space`, `verify_copied_bytes`).
  2. `oot_platform_support::android_pad` — adapted from `PadOrder.java` and `PadMap.java` at `9362bc00a47e` / `bf88eb129dc87d83700d59c93a8dd2c598ce8b91` (`classify_pad_tier`, `select_player_one`, `classify_face_button_preset`, `resolve_face_button_layout`).
  3. `oot_platform_support::android_thread_name` — adapted from `plat_thread_name.h` at `05475a52e333` / `bf88eb129dc87d83700d59c93a8dd2c598ce8b91` (`sanitize_thread_name`, `sanitize_thread_name_bytes`).

## Host verification

- `cargo fmt --all --check`: passed (exit `0`).
- `cargo clippy --locked -p oot-platform-support --all-targets -- -D warnings`: passed (exit `0`).
- `cargo test --locked -p oot-platform-support android_`: passed (`android_saf_copy`, `android_pad`, `android_thread_name` unit and integration suites).
- Physical Android SAF, controller, and NDK caller integration remain open.
