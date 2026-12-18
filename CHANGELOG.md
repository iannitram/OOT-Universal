# Changelog

Newest first. One line per change of stage, release or decision that the next session needs.

- 2026-12-17 Removed iOS (iPhone/iPad) from 1.0 scope in SPEC.md, PIPELINE.md, and README.md.

- 2026-12-12 `verify_nup_exefs` now verifies a present `main.npdm` in the same TOC snapshot and pass (bytes and Zstd blocks counted in the aggregate budgets), so `npdm_validated` can be true. Authored fixtures only.

- 2026-11-26 Audited main at fdd93571; expanded the universal roadmap and code map with work packages, proposed modules/contracts, toolchains, tests and early mobile/ABI/graphics feasibility gates. No new runtime code or base decision.

- 2026-11-26 Owner authorized focused peer-code reuse while the base remains undecided; adapted Relink frame preflight to Rust and added draft roadmap and code map.

- 2026-11-21 Stage Spec. Spec drafted from the interview (SPEC.md), not yet approved: the base is open until I benchmark Relink and Longshot on my devices. Licence decided: GPL-3.0 (LICENSE added). Nothing merged into main from the peers.
- 2026-11-21 Created at Proposal by the project manager from the pipeline template, at my word. Peers linked in PEERS.md and SPEC.md (Prior art): pixl27/ProjectReLink (Relink, best performance for me) and Recomper/Longshot (Longshot, most contributors). Both imported as copies on branches `import/relink` (main 16cba084) and `import/longshot` (main fa2cc03a); nothing merged into main. No LICENSE yet.
