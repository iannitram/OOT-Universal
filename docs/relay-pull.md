# Relay pull: one download, the rest pulled in the app

**Required for every Universal app.** I download and install one file per device: the `.apk`, the `.ipa`, the Mac `.app` (zipped), or the Windows or Linux folder's zip. At first start the app pulls everything else it needs (the prepared game files) from save-relay's Dropbox app folder into its own private storage. I never download several files by hand. Building on the device from my own game folder, where an app does that (the Windows and Linux folders), stays allowed; anything else the app needs comes through the relay pull. The pull resumes where it stopped: a force-quit, a reboot or a dropped connection costs only what was in flight, never the whole download.

Why: a hand download of about 12 GB of game files failed on an Android phone (the browser and the Dropbox app both stopped partway through the biggest file). The in-app pull with per-file resume works. Reference: the first working version, the Android pull of ACNH-Universal (its GameDownload.java, DropboxAuth.java and stage_dropbox_game.sh).

The behaviour is implemented in Rust in `universal_core::relay_pull` (feature `relay`) and mirrored as a Python reference model in `../tools/relay_pull.py` (tested in `templates/tools/tests/test_relay_pull.py`). Non-Rust ports port those steps to the app's language and keep its state files byte-compatible.

## Where the files come from

- **Source.** save-relay's own Dropbox app, an App folder app. The app signs in to it, so its token can read only that app's folder (`Dropbox/Apps/<save-relay app>/`), never the rest of my Dropbox. Each app reads `<slug>-game/<platform>/` in that folder. `<slug>` is the repo name in lower case. `<platform>` is `android`, `ios`, `mac`, `windows` or `linux`.
- **Staging.** On the build hub, `python3 -I tools/stage_relay_pull.py <prepared folder> <local app folder> <slug> <platform>` copies what Prepare made from my own game folder and writes `manifest.json` last. The Dropbox client uploads it. The script follows links, so the relay holds real files. It skips the player's own files and swaps the folder in whole, so a half-staged folder never looks finished on the hub. The Dropbox client then uploads in its own order, so the app can meet a file that isn't there yet (409 `not_found`) or is still the old one: longer than the list says, it is read only to the listed size and fails its hash (fetched once more, then the pull stops); shorter, Dropbox refuses the `Range` (416). Each stops with a message to try again later and installs nothing.
- **Manifest.** `{"version": 1, "files": [{"path", "size", "sha256"}]}`. Paths are relative and use `/`. The app refuses an entry that is absolute, contains `..`, `\` or an empty part, or names `manifest.json` or the player's own files, and two entries that differ only in case. Those names are matched case-blind, as the Mac, Windows and some Android storage treat them.
- **Sign-in.** OAuth 2 with PKCE and no client secret, using save-relay's app key and the loopback redirect save-relay registered. The redirect is `http://127.0.0.1:53710/`, which a small server in the app answers. Ask for `token_access_type=offline` and scopes `files.metadata.read files.content.read`. Keep the refresh token in private storage: Keychain on iOS and the Mac, private preferences on Android, the app's data root elsewhere. Never put it in a log.
- **Game data rules still hold.** Nothing of the game goes in the repo, a release, CI, a log or a shared or public link. Only my own signed-in apps read it. Each app's SPEC carries the Dropbox exception for these files (`SPEC-musts.md`).

## The resume rule

All state is on disk under the app's data root, so a pull killed at any instant continues on the next start:

| Path | Meaning |
|---|---|
| `game/` | The installed game. It is complete only when `game/manifest.json` is there, and that file is written last. |
| `game.partial/<path>` | A file being fetched. Its length is where the next HTTP `Range: bytes=<length>-` starts. |
| `game.partial/started.txt` | One `<path> <sha256>` line per file: which manifest version that partial file belongs to. |
| `game.partial/verified.txt` | One `<path> <sha256>` line per file: fetched and hash-checked, waiting to move. The last line for a path counts; `<path> -` cancels it when that path starts a new download. |
| `game.partial/previous.json` | The installed manifest, set aside while an update moves into place. A run that finds it knows `game/` is part old, part new, and keeps no file without checking its hash. |

1. **Read the manifest** from the relay, with retries.
2. **Skip what's installed.** Keep a file the installed manifest lists with the same path and hash, at the right size (and, when that list is `previous.json`, whose own hash matches).
3. **Drop stale partials.** Delete a partial file whose `started.txt` hash differs from the new manifest: it belongs to an older version. Every other partial file resumes from its length.
4. **Check free space** for what is left plus a margin, before fetching anything. Stop with a plain message if it won't fit.
5. **Fetch each remaining file** with `Range` from its partial length. Write `started.txt` before the first byte, after cancelling the path's line in `verified.txt` if it has one. An answer that ends short counts as a failed attempt. Check the hash when the file is complete. A mismatch deletes the file and fetches it once more, and a second mismatch stops. A verified file is flushed to disk (fsync), then gets its line in `verified.txt`.
6. **Move into place.** Set `game/manifest.json` aside as `previous.json`, move every verified file into `game/`, write the new `game/manifest.json` (temp file, fsync, rename), then delete `game.partial/`. A file already moved by an earlier, interrupted run is skipped once its hash in `game/` matches.
7. **Never touch the player's files.** `user/`, `config.ini` and `logs/` in `game/` are never in a manifest and never touched. An update fetches only changed files.

## Network and background

- **Retries.** A dropped connection or a 5xx, 408 or 429 is retried with a growing pause (2 s, 4 s, up to 60 s). An attempt that wrote bytes resets the count, and 30 failures in a row stop. A 401 refreshes the token once, then asks me to sign in again. A 409 `not_found` says the files aren't in Dropbox yet (the computer may still be uploading). Any other 4xx stops at once with the answer shown. A `Range` request answered with 200 instead of 206 is a retry, never an append.
- **Unmetered networks only on phones and tablets.** Wi-Fi, including under a VPN. The pull never uses mobile data.
- **Keeps going in the background.**
  - **Android:** a foreground service with a progress notification, type `dataSync`, started before the browser opens for sign-in so the process isn't frozen. At Android 15's daily limit (`onTimeout`) it pauses cleanly, and the next open resumes.
  - **iOS:** a background `URLSession` download task. On the next start the app reconciles what the session finished with `game.partial/`.
  - **Desktop:** the pull runs while the launcher is open, and the next start resumes.
- **Game start.** The game doesn't start while a pull is running when starting it would end the process (Android). The home screen offers Play once `game/manifest.json` is there.
- **Backups.** The pulled game stays out of cloud backup and device transfer: `allowBackup="false"` and data-extraction rules on Android, and no iCloud backup flag on iOS.

## What each app's tests prove

Port the cases in potn-dev's `tests/test_universal_template.py` to the app's test suite with a decoy game (never real game data):

- a fresh pull installs every file and the manifest last
- a pull killed mid-file resumes with `Range` and fetches each byte once
- a pull killed after every chunk still finishes
- a dropped connection is retried in the same run
- a damaged partial file is fetched again
- a check from an older download never vouches for a new one
- a pull killed at every move still finishes, and an update cut short in the move then rolled back on the relay installs no stale file
- a relay file shorter than its list stops, and a body cut short is a retry
- a partial file from an older manifest starts over
- an update fetches only changed files and keeps the player's files
- an up-to-date game fetches only the manifest
- bad manifest entries are refused
- too little space stops before fetching

A device run (`needs-owner-device`) then covers sign-in, a full download, resume after the app is swiped away and after a dropped connection, and the game starting.
