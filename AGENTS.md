# Rules for agents in this repo

Everything you need to work here is in this repo. The full pipeline and rules live in the pipeline repo (private): `PIPELINE.md`, `RULES.md`, `RUBRIC.md`, `roles/`; this is the short copy.

1. **Find the stage** in `PIPELINE.md`. The spec is `SPEC.md`, the plan `ROADMAP.md`, the code map `docs/code-map.md`.
2. **Work from an issue.** Take one that is not `in-progress` and not blocked; add `in-progress` before you start. Its body is your brief; an Easy issue has a "Qwen brief" section with the expected results and the code map snippet.
3. **Your own platform's issues first.** Mac, Windows and Linux all matter: say which you built on.
4. **Prove it**: build it, run the issue's tests and lint, then open the PR with that output in its body (R40; the reviewer checks the expected results).
5. **Label the PR** `by:<machine>` and `model:<model>`, and write `Closes #N` (a PR that meets only part of the issue writes `Refs #N` and a `Still owed:` entry naming what is left).
6. **A failed job** gets a comment on the issue saying what happened, and the issue moves up one size (Easy -> Medium -> Hard).
7. **Use the project's words** from `GLOSSARY.md` and the decisions in `docs/adr/`.
8. **No private details** in code, commits or PR text: no names, e-mail addresses, home paths or machine names. Commit as the no-reply identity.

**Upstream and peers:** see `PEERS.md` at the repo root. When I say "upstream", I mean the repo in its Upstream section; reuse a peer's code only as that file allows.

## Shared Foundations (`universal-libs`, `save-relay`, pipeline repo)

Before designing or writing platform, launcher, packaging, controller, or save-sync code, pull and check our shared repos first (do not reinvent what already exists):

1. **`universal-libs`** (`<dev root>/universal-libs`, private — tag `v0.5.0+`):
   - **Crates:** reuse MIT crates (`universal-core`, `universal-linux`, `universal-windows`, `universal-android`, `switch`) vendored into this public GPL-3.0 repo via `python3 -I <dev root>/universal-libs/tools/port_kit.py vendor . --license mit --include-switch` with MIT `NOTICE` intact (never vendor GPL-2.0-only `ps4` into a GPL-3.0 repo).
   - **Templates & drift check:** keep non-Rust build/CI/packaging/no-game-data scripts in sync with `python3 -I <dev root>/universal-libs/tools/port_kit.py check .` (and `sync .`).
   - **Platform checklists & bug classes (`switch` -> `windows, android, linux`):** read `docs/port-checklist.md`, `docs/play-tests.md`, `docs/platforms/windows.md`, `docs/platforms/linux-steamos.md`, `docs/platforms/android.md`, `docs/platforms/android-mali.md`, and `docs/bug-classes/switch-android.md` (`SA1`–`SA7`).
   - **Upstream reusable fixes:** whenever you solve a game-neutral platform/driver/packaging issue here, note or extract it back into `universal-libs` so sibling ports inherit it.
2. **`iannitram/save-relay`** (`<dev root>/save-relay`, public):
   - Reuse `save-relay` for save sync and thin-app prepared game-file installs (`README.md`, `docs/assets.md`, `docs/hub.md`; on Android pin `save-relay-<ver>-aarch64-linux-android.aar` or `-java.aar` per `docs/android.md`, never both).
3. **Pipeline repo (private):**
   - Factory rules (`RULES.md`), local merge (`tools/merge-pr/merge_pr.py`), release gate (`tools/releasecheck.py`), interactive dev-build overlay (`reference/dev-overlay-loop.md`), and shared launcher UI tokens (`design/system/`).
