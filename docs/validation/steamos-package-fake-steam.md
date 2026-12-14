# SteamOS Desktop-Mode Platform Proof (Fake Steam Root)

Verified on Linux (SteamOS x86_64) against `origin/main` (`baa85d658060`) using an ephemeral temporary directory and authored fixtures only. No real game copy, no real Steam userdata, and no private paths were read or modified.

## Scope & Limits

- **Covered here**: Deterministic Linux application packaging (`oot-install package` / `verify`), per-user install, update, rollback, uninstall with save preservation, installed-launcher Steam registration (`Add to Steam`, `--steam-status`) against a fake Steam tree, `--game-mode` and `SteamDeck=1` launch routing, headless `--continue` + `SettingsService` delivery (`RELINK_NO_UPDATE_CHECK=1`, `HOS_FPS_CAP`) against an authored fake runtime, headless Slint 1.18.1 + `gilrs` 0.11.2 UI/input tests without a display server, and the `#159`/`#169` authored diagnostic test suites.
- **Not covered here (owner-only)**: Accepting/extracting the owner's game copy, on-device `relink` / `relink_vk.so` compilation (Flatpak `org.freedesktop.Sdk//26.08` + `llvm22`), real save-relay sign-in and round trips, real Steam profile registration and Game Mode session, and quiet-host `#159` / `#169` / `#109` captures.

## Results Recorded

1. **Deterministic Linux Package & Verification (`F8`)**:
   - Built `0.1.0` twice via `oot-install package`; both `.tar` archives produced identical SHA-256 `3b062183e1b1fcde4a6bc47fae4958046f0e785c55aafaee54ab291e1ec8ae36` (7 allowlisted files, `manifest_sha256: f5f921173c31e13851e145de7e7b38d47bd5b185042f89676b754b6ef761f15a`).
   - `oot-install verify` passed (`verified: ok`).
2. **Per-User Install (`F9`)**:
   - `oot-install install` staged `0.1.0`, flipped `app/current`, and installed `oot-universal.desktop` + hicolor icons; `oot-install status` reported `active_version: 0.1.0`, `desktop_entry_present: true`.
3. **Installed Launcher -> Fake Steam Registration (`F12`)**:
   - `<xdg_data_home>/oot-universal/app/current/bin/oot-universal --add-to-steam` and `--steam-status` against a fake Steam tree (`user 123456`) reported `steam.state=Registered`, `steam.artwork_complete=true`, `steam.steam_running=false`, and recorded `--game-mode` in `shortcuts.vdf`.
4. **Game Mode Launch Route (`F12` / `M14`)**:
   - Both `--game-mode --print-state` and `SteamDeck=1 --print-state` opened directly on `page=Continue`, `launch_mode=GameMode`, `continue_focus=Continue`.
5. **Headless Continue & Settings Delivery (`E3` / `E5` / `D11`)**:
   - `printf "menu\nconfirm\n" | oot-universal --verified --stdin --continue` against an authored fake runtime delivered `ARGS:image.bin --romfs <PROOF_ROOT>/romfs --user <PROOF_ROOT>/xdg-data/oot-universal/saves`, `NO_UPD:1`, `FPS:0`, and wrote `slot0.sav` (`SHA256=339d0ee3250a2dff94d018c61530f8641de47e5983cf12173132a37fdb356e00`).
6. **Update, Rollback, Uninstall & Save Preservation (`F9` / `F10` / `M19`)**:
   - Installed `0.2.0` (`previous_version: 0.1.0`), rolled back (`active_version: 0.1.0`, `rolled_back_from: 0.2.0`), then ran `oot-install uninstall` against the fake Steam tree (`removed_versions: 2`, `removed_current_link: true`, `removed_desktop_files: 4`).
   - Verified `slot0.sav` survived intact with identical SHA-256 `339d0ee3250a2dff94d018c61530f8641de47e5983cf12173132a37fdb356e00`.
7. **Headless Slint UI + `gilrs` Tests (`E8` / `E9` / `E10`)**:
   - `env -u DISPLAY -u WAYLAND_DISPLAY cargo test --locked -p oot-launcher-ui` passed with no display server: `input_map` 10 passed, `ui_headless` 6 passed, 0 failed.
8. **`#159` / `#169` Authored Diagnostic Suites (`G2`–`G4`)**:
   - `PYTHONPATH=tools/benchmark:tools/probes/steamos python3 -m unittest discover -s tools/benchmark`: 84 tests passed (`OK`).
   - `PYTHONPATH=tools/benchmark:tools/probes/steamos python3 -m unittest discover -s tools/probes/steamos`: 48 tests passed (`OK`).
