# Linux peer audit — 2026-12-08

## Result

Evidence-only review for [issue #178](https://github.com/iannitram/OOT-Universal/issues/178).
No donor change was a safe, isolated improvement to `desktop_exec::desktop_exec`.
The helper remains unchanged: it encodes one absolute executable path as the
entire XDG `Exec` key value, including Desktop Entry value escaping, argument
quoting, and field-code escaping. Its inline tests already cover the
multi-layer special-character case and invalid path inputs. The audit found no
reason to change that contract or add a speculative test.

No Steam shortcut or artwork code was copied. Those helpers are already in the
merged `oot-steam` implementation.

## Sources and revisions

| Peer | Recorded donor | Audited public head | License evidence |
|---|---|---|---|
| [spacefarergames/RedTunic](https://github.com/spacefarergames/RedTunic) | `bc199725b73f5c2a1d5c2723978379a511a78e66` | `46978c757c500b62a690ab05d2485915472bc27a` | `NOTICE.md` at the audited head describes GPL-3.0-or-later and credits its Longshot and Hookshot lineage. |
| [MagicBeanDev/Longshot](https://git.magicbean.dev/MagicBeanDev/Longshot) | `7015105c64ba1d248dec559ce045b9b0e52c5b85` | `484c3385f35ccf4b29eb4913795e0689eadc596a` | The project and its RedTunic descendant identify the code as GPL-3.0-or-later. |

The RedTunic head was confirmed through its public Git remote and GitHub
comparison: it is 72 commits ahead of the recorded donor. Among the changed
Linux-specific paths, the additions are in `scripts/linux/appimage.sh`,
`scripts/linux/check_player_build.sh`, and the AppImage player-build/header
tests. These checks exercise an extracted AppImage in a clean environment,
including a game-free build dry run and the optional FSR build. They address
release contents and player-build startup. They do not change
`builder/linux/hookshot_builder.py`'s desktop `Exec` quoting routine and need
an AppImage/build pipeline that this Rust helper does not own.

The maintained Longshot head was confirmed with `git ls-remote` against its
public Forgejo remote. Comparing it with the recorded donor shows substantial
later Linux work, including Linux sandbox changes and tests, launcher-profile
and Steam Deck changes, and a Steam helper removed as integration was
reorganized. Those changes sit across builder, launcher, and runtime
boundaries. They cannot be adapted as a local quoting change without importing
unrelated lifecycle and profile behavior. The existing `oot-steam` code also
covers the relevant Steam shortcut/VDF/artwork functionality, so copying the
peer Steam integration would duplicate completed work.

The current helper's recorded provenance remains
[RedTunic `hookshot_builder.py` at `bc199725`](https://github.com/spacefarergames/RedTunic/blob/bc199725b73f5c2a1d5c2723978379a511a78e66/builder/linux/hookshot_builder.py).
The audited RedTunic head is
[`46978c7`](https://github.com/spacefarergames/RedTunic/tree/46978c757c500b62a690ab05d2485915472bc27a).
The maintained Longshot head is
[`484c338`](https://git.magicbean.dev/MagicBeanDev/Longshot/src/commit/484c3385f35ccf4b29eb4913795e0689eadc596a).

## Follow-up boundary

1. Keep `desktop_exec`'s current single-path contract when its result is wired
   into a real `.desktop` file. Add a regression alongside that integration
   for the complete file-generation path; this audit did not introduce a
   serializer or broaden the helper's API.
2. If Linux packaging is implemented, consider a synthetic, game-free package
   check that runs from the packaged tree in a clean environment. RedTunic's
   AppImage check is a useful validation pattern, but its script is coupled to
   RedTunic's Python builder, assets, and packaging layout and was not copied.
3. Revisit Longshot launcher/profile and systemd-scope work only in an
   explicitly allocated launcher-integration change. Do not move those
   behaviors into this quoting helper.

## Validation

On Linux x86-64 with `rustc 1.100.0 (0ef1bc386 2026-11-09)` and `cargo
1.100.0 (3acc79c0c 2026-11-05)`, the focused helper tests, workspace tests,
format check, and strict all-feature Clippy check passed:

```sh
cargo fmt --all --check
cargo test --locked -p oot-platform-support desktop_exec
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

The focused filter ran 2 tests: 2 passed. The workspace test command passed;
tests that require an explicit native compiler remained ignored by their
existing opt-in guards. No AppImage was built or launched, no Steam profile
was read or written, and no game or owner-private input was used.
