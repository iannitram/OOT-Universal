# no-game-data

The checks that keep game data out of a Universal port: no game files, dumps, keys, shaders, packs, recompiled code or game folders in a commit, in CI or in a release. Every port runs them as its pre-commit hook and in CI (potn-dev `reference/universal-apps.md`, rule 4). This is shell tooling a port copies, not a crate. MIT ([LICENSE](LICENSE)); from ACNH-Universal's checks at b7cc8f74, made game-neutral.

| File | What it does |
|---|---|
| `check_no_game_data.sh` | The commit check: the staged files (the hook), or with `--tracked` every tracked file (CI). |
| `check_release_files.sh` | The release check: one path per line on stdin (an archive listing, an AppDir's `find` output). |
| `game_data_rules.sh` | Reads the settings and loads the rule families. Sourced, never run. |
| `rules-switch.sh` | Switch: NSP/XCI/NCA/NSO and the other dump, key, shader, pack and font types; `gen/`, `exefs/`, `romfs/`, `aoc/`, `private/`, `refs/`; recompiled function bodies and key lines. |
| `rules-ps4.sh` | PS4: `.pkg`, `.sfo`, `.self`, `.sprx`, `.prx`, `eboot.bin`; `sce_sys/`, `sce_module/`. |
| `no-game-data.conf.example` | Every setting, all commented out. |

## In a port

1. Copy this folder to `tools/no-game-data/` and the test to `tests/no_game_data_test.sh` (fix its `root=` line to point at the copy).
2. Copy `no-game-data.conf.example` to `no-game-data.conf` at the repo root. Pick the families for the game's console, and add an `allow:` line for each binary file the repo really carries (its icon, its licensed fonts). An allowed name is matched as written: case counts and a `*` stays in one folder.
3. Install the hook: `ln -s ../../tools/no-game-data/check_no_game_data.sh .git/hooks/pre-commit`.
4. In CI, run `bash tools/no-game-data/check_no_game_data.sh --tracked` and the test. In the release job, pipe the package's file list into `check_release_files.sh`.

`NO_GAME_DATA_CONF` names another settings file, and `NO_GAME_DATA_FAMILIES` overrides the families. With no settings file both families load and nothing is allowed. A new console family is one more `rules-<family>.sh` with `rules_<family>_ext`, `_dir` and `_content` functions.

The test makes synthetic plain-text decoys only, never a real game file. Under Git Bash on Windows the hook-symlink case is skipped unless the system can make a real symlink; the Linux CI runner always runs it.
