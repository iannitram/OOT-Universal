# Changelog

Newest first. One line per change of stage, release or decision that the next session needs.

- 2026-12-28 Waves 31–40 Build, Issue & Foundations Train (stacked PR train over `fa7de8d`): Linux/SteamOS real-build default patches (`relink_source.rs`, `relink_game.rs`, `headless/setup.rs`, `0000-relink-linux-portability.patch`), `#159` Mesa RADV iGPU `WAIT_GPU` policy (`radv_wait_gpu.rs`, C11 `wait_gpu_policy.h` + probe), benchmark MMA bottleneck & soak validators (`evaluate_mma_bottleneck.py`, `summarize_frames.py`, `validate_soak.py`), `oot-contracts` `relink_invocation.rs`, Android ARM64 `SA7` 16 KiB `PT_LOAD` ELF64 verifier (`android_relink_game.rs`), `android_runtime.rs` / `android_lifecycle.rs` Mali updates, `relay_pull.rs` (`universal-libs` `v0.5.0+` @ `4ee2657d`, lineage `potn-dev` `ee82aac0`) + `oot-platform-support` `thin_install.rs` (`save-relay` `v1.0.0-rc.5` `GameFilesManifest`, headroom & `R28` `KEEP` refusal), Android on-device compiler sandbox bounds (`android_compiler_bounds.rs` + `audit_compiler_sandbox.py`), pure-Rust Switch binary foundations (`switch_nso.rs` delegating SHA-256 to `crate::fsutil`, `switch_sarc.rs`, `switch_dump.rs`), `oot-package` `release_readiness.rs` + `oot-install verify-readiness --require-current-notice`, and Wave 40 provenance/notice reconciliation (`PEERS.md`, `licenses/NOTICE*.{txt,md}`). Physical owner-device gates remain open (`#109`, `#159`, `#169`, `#198`, `M15`, `M18`, `R30`, `SPEC.md`).

- 2026-12-28 Baseline sync (`main` @ `fa7de8d`): Wave 30 `#489` + `#490` `universal-libs` `v0.5.0` templates, `SA1`–`SA7` `android_mali.rs`, `16 KiB` `zipalign -P 16` + `appCategory="game"` / `hasFragileUserData`, `save-relay` bump from `v1.0.0-rc.4` (`fe0615c7`) to `v1.0.0-rc.5` (`e570b46b`), positional `PadKind`/`Layout`/`Prompts` prompt bars, `4c44886` adaptive controller HUD/ocarina hot-swap, `733106c` default host settings persistence & pre-verify GUI delegation, `#491` closing `#292` CI probe/manifest/clean-env workflows, and `#109` Dec 27 Windows RTX 3090 Ti 60s+ steady-window baseline capture (`3,559` frames / `60.1` median FPS).

- 2026-12-17 Removed iOS (iPhone/iPad) from 1.0 scope in SPEC.md, PIPELINE.md, and README.md.

- 2026-12-12 `verify_nup_exefs` now verifies a present `main.npdm` in the same TOC snapshot and pass (bytes and Zstd blocks counted in the aggregate budgets), so `npdm_validated` can be true. Authored fixtures only.

- 2026-11-26 Audited main at fdd93571; expanded the universal roadmap and code map with work packages, proposed modules/contracts, toolchains, tests and early mobile/ABI/graphics feasibility gates. No new runtime code or base decision.

- 2026-11-26 Owner authorized focused peer-code reuse while the base remains undecided; adapted Relink frame preflight to Rust and added draft roadmap and code map.

- 2026-11-21 Stage Spec. Spec drafted from the interview (SPEC.md), not yet approved: the base is open until I benchmark Relink and Longshot on my devices. Licence decided: GPL-3.0 (LICENSE added). Nothing merged into main from the peers.
- 2026-11-21 Created at Proposal by the project manager from the pipeline template, at my word. Peers linked in PEERS.md and SPEC.md (Prior art): pixl27/ProjectReLink (Relink, best performance for me) and Recomper/Longshot (Longshot, most contributors). Both imported as copies on branches `import/relink` (main 16cba084) and `import/longshot` (main fa2cc03a); nothing merged into main. No LICENSE yet.
