# OOT-Universal 1.0 Handoff

**Last updated:** 2026-12-15  
**Current `main` HEAD:** `95678d5aefaae51c544c06d969f40fdeb9861328`

## 1. Completed & Merged on `main`
- **PR #324**, **PR #327**, **PR #328**
- **PR #330** (`af765f836ecfe09b686b79fb2f82da1d8493492f`, closes `#316`): `droidplay-core` SPIR-V shuffle-XOR pass and Adreno 830 layer-scratch predicate.
- **PR #331** (`95678d5aefaae51c544c06d969f40fdeb9861328`, closes `#310`): `Sacrappy/HeyListen` `/dev/udmabuf` preflight and session failure hints.
- Closed 18 already-satisfied `[in-progress]` issues (`#197`, `#203`, `#204`, `#211`, `#213`, `#220`, `#221`, `#226`, `#228`, `#230`, `#234`, `#245`, `#254`, `#256`, `#258`, `#260`, `#266`, `#268`).

## 2. Open PRs — Where to Pick Up First

### PR #325 (`split/r2-u11-apple-helpers-315` -> `main`, closes `#315`)
- **Head SHA:** `99348fb75ca816c4091c57fe3cb4130a06c51ea9`
- **Status:** **Ready to merge.**
  - Dual independent Carbon reviews (Correctness + Safety & Provenance) both returned `VERDICT: PASS 99348fb75ca816c4091c57fe3cb4130a06c51ea9` (`0 findings`).
  - All **7/7** GitHub Actions check runs passed (`test` on `ubuntu-latest`, `windows-latest`, `macos-latest`; `cross-check` on `aarch64-apple-ios`, `aarch64-apple-ios-sim`, `aarch64-linux-android`; `Linux package build, install, update, rollback and uninstall`).
- **Next action:** Post the dual Carbon PASS comment on PR #325 and squash-merge into `main`.

### PR #329 (`split/r2-u00-linux-notices-292` -> `main`, refs `#292`)
- **Status:** All 12 earlier Carbon findings fixed and pushed (`licenses/NOTICE.txt`, `crates/build/tests/linux_notices.rs`, `docs/code-map.md`):
  - Full verbatim GPL-3.0 text, intact OFL 1.1 wrapping, accurate SPDX buckets, `dpi`/`libm`/`foldhash` copyrights, `Unicode-3.0` `"sublicense,"`, `droidplay-core` & `android_cpu.rs` attribution, valid license file paths, unified `oot-platform-support` block.
  - Local verification: `cargo fmt --all -- --check` (0), `cargo clippy -p oot-build-probe` (0), `linux_notices` (`3 passed`), `oot-package` (`11 passed`).
- **Next action:** Update PR #329 body/checklist, wait for CI on the new head, run dual Carbon re-review against `origin/main...HEAD`, post PASS verdicts, and squash-merge.

## 3. Pushed Wave 2 Branches (Need PRs + Dual Carbon Review)

1. **`wave2/292-codemap`** (`Refs #292`)
   - `docs/code-map.md` updates documenting `prune_backups` (`crates/session/src/lifecycle.rs`), `run_after_verified_backup` (`crates/package/src/install.rs`), and `--purge-builds` (`crates/package/src/uninstall.rs`), which are already implemented on `main` (`oot-session` `22 passed`, `oot-package` `34 passed`; Linux/Windows clippy `0`, Android check `0`).
2. **`wave2/launcher-headless-wiring`** (`U09`/`U10`)
   - `crates/launcher/src/headless.rs`, `crates/launcher/src/main.rs`, `crates/launcher/tests/headless_e2e.rs`, `docs/code-map.md`.
   - Wires `ProductionSetupService`, `--synthetic-setup`, `--nup`/`--source` aliases, `--prepare-shaders` (`RuntimeShaderPrepHook`), `LinuxSaveLayout::import_legacy_saves`, and `AppEffect::Saves`.
   - Local verification: `cargo test -p oot-launcher --locked` (`97 passed`), `cargo fmt --all -- --check` (0), Linux/Windows clippy `--exclude oot-launcher-ui` (`0`), Android `check` (`0`).
3. **`wave2/launcher-ui-wiring`** (`U09`/`U10`)
   - `crates/launcher/src/headless.rs`, `crates/launcher-ui/src/main.rs`, `crates/launcher-ui/tests/ui_headless.rs`, `docs/code-map.md`.
   - Wires `--game-mode`/`SteamDeck=1` -> `Continue`, `AppEffect::{Session,Saves,Steam,StartSetup}`, `--synthetic-setup`, startup `run_legacy_save_import`, `GamepadPoller` pause/resume during gameplay, and Steam shortcut UI controls.
   - Local verification: `cargo test -p oot-launcher-ui --locked` (`25 passed`: `10` in `input_map`, `15` in `ui_headless`), `cargo fmt --all -- --check` (0), Linux/Windows clippy (`0`), Android `check` (`0`).
   - *Note:* Both `wave2/launcher-headless-wiring` and `wave2/launcher-ui-wiring` modify `crates/launcher/src/headless.rs` and `docs/code-map.md`; rebase whichever PR merges second.

## 4. Remaining Open Issues (6)
- `#315` — `[U11] Apple helpers: provisioning profiles, signing errors, Metal` (addressed by PR #325)
- `#292` — `chore(ci,session,package): close Completeness Critic Round 1 CI, backup retention, installer, and NOTICE gaps` (addressed by PR #329 + `wave2/292-codemap`)
- `#198` — `U12: Prove or bound Android compiler execution inside the application sandbox`
- `#169` — `SteamOS/RADV: Investigate software cooperative-matrix fallback and AMD iGPU GPU frame-time bottlenecks`
- `#159` — `SteamOS: Fairy illumination strobes during the first Z13 runtime session`
- `#109` — `U01/G1: Prepare and run the pinned base benchmark` (`needs-owner-device`)

## 5. Remaining Roadmap Waves
- **Wave 3 — Windows x86_64:** `U04`, `U08`, `U10`, `M15`
- **Wave 4 — macOS & iOS/iPadOS ARM64:** `U07`, `U11`, `M16`, `M17`
- **Wave 5 — Android ARM64:** `U06`, `U12` (`#198`), `M18`
- **Wave 6 — Shared 1.0 Polish & Final Dossier:** `U00`, `U01`, `U03`, `U05`, `U06`, `U08`, `U13`, `U14`, concluding with the **1.0 Release & Physical-Device Sign-Off Dossier** isolating only physical owner-hardware/owner-copy checks with one-command runner invocations.
