# oot-saves

A local save-backup probe (U08), exercised only against authored fake save directories. It uses `std` only and has its own small SHA-256.

- `back_up(save_dir, backup_root, &BackupLimits) -> Receipt` copies a save directory into `backup_root/staging-<id>`, re-reads every staged file, re-checks the source, renames staging to `generation-<id>`, then replaces `backup_root/receipt`. The receipt is the only pointer to the current backup. A failure before the receipt rename removes staging and leaves the prior generation and receipt unchanged. The previous generation is removed afterwards on a best-effort basis.
- `restore(backup_root, dest_empty_dir, &BackupLimits) -> Receipt` verifies the current generation against the receipt, copies it into an existing empty directory and verifies the result.
- `read_receipt(backup_root, &BackupLimits)` strictly parses the receipt.
Use `run_after_verified_backup` to gate a caller-owned update. Each call publishes into its own private child under the supplied backup root. The update runs only after verification. Success and update failure return the child root and receipt for exact restore, even after another update backs up to the same parent. The caller controls backup retention and must serialize changes to the same save directory.

Run the authored fake-data example with `cargo run --locked -p oot-saves --example guarded_update`. The closure shown there is the boundary where a caller supplies its own update operation; the example uses only synthetic bytes.

Paths must be absolute and free of `..`. The save directory and the backup root must each be a real directory (not a symlink, junction or other reparse point), and neither may contain the other. Files are opened without following a link and the opened handle is rechecked; directory components above the supplied roots are not checked. A process that dies between the generation rename and the receipt rename leaves an unreferenced `generation-<id>` (or `staging-<id>`) behind. It is never treated as the current backup and is not cleaned up by later backups.

Limits (`BackupLimits::default()`): 1024 entries, 16 MiB per file, 64 MiB total, depth 16, names of at most 255 UTF-8 bytes. They are enforced while walking and while copying, so a file that grows during the copy is caught. Unsupported entries (symlinks, reparse points, devices, sockets) fail with their relative path. Names must be valid UTF-8, must not be empty, `.` or `..`, contain `/ \ : < > " | ? *` or control characters, be a Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, with or without an extension), or end in a dot or space. Names that differ only by case within one directory are rejected, so a backup restores the same on Windows and macOS.

Receipt format (UTF-8, `\n` line ends, at most 4 MiB, strictly parsed):

```
oot-saves-receipt v1
generation generation-<id>
entries <n>
dir <relative/path>
file <length> <sha256 lowercase hex> <relative/path>
```

Paths use `/`, are sorted byte-wise with parent directories listed first, and the entry count must match exactly.

## Durable relay session state

`session_store` persists the existing relay baseline, pending-push flag and
dirty-session flag as bounded, schema-versioned JSON. Callers select a trusted
state file outside the actual save directory and open the lifecycle through
`PersistedSaveRelaySession`; a launch outcome is returned only after its dirty
prelaunch state is written and synced. Missing state starts at defaults without
creating files. Invalid or unreadable state fails closed.

If any lifecycle/backend operation or state publication fails, the live wrapper
is poisoned. It returns the original error, then refuses every later lifecycle
operation so changed in-memory state cannot skip crash recovery or replay a
completed transfer. Drop that instance and reopen from the state file. Opening
an existing record republishes and syncs the record it read before returning a
usable wrapper; if this durability confirmation fails, opening fails closed.
Opening a missing record leaves it missing. After reopening, the relay backend
must observe its current revisions through the normal lifecycle before a new
transfer is chosen; this does not roll back remote side effects.

Publication writes an exclusive sibling temporary, syncs it, then renames it
over the state file. On Unix the parent directory is synced after rename. A
failure before rename leaves the previous file intact and cleans up the
temporary. A failure syncing the parent after rename is reported as
`PublishedButDirectorySyncFailed`: the new file is visible, but a power loss
may restore the old name or lose the new name. A successful return confirms
file and directory sync through the OS on Unix. On other platforms the file is
synced before rename, but this implementation does not sync the parent
directory, so successful return cannot confirm rename durability across power
loss. No sync call protects against hardware or filesystem violations of its
reported guarantees.

If a previous process encountered a parent-sync error, reopening reads
whichever record is visible and republishes it with a required successful file
and directory sync. Until that succeeds, no launch or further operation is
authorized. A backend transfer that completed before publication failed is not
undone; the reopened lifecycle reconciles against newly observed local and
remote revisions, while the durable dirty/pending record preserves
conservative recovery.

The backend remains caller supplied; this module adds no transport,
credentials, game metadata, platform save-root discovery or device validation.

## Live relay adapter

`relay::cli::SaveRelayCli` implements `RelayBackend` by spawning the pinned `save-relay` command line (`status|pull|push <game> --manifest <file> --saves-dir <dir> --json`, plus `--resolve` and `--anyway` for an explicit `TransferMode`; a push never carries `--anyway`). It needs absolute paths for the executable, the manifest and the one save folder, and refuses any other save folder. The child gets a cleared environment plus `SaveRelayCli::ENV_ALLOWLIST` (and anything added with `with_env`), null stdin and stderr, stdout bounded to 64 KiB, and a timeout (default 120 s, enforced even while output keeps arriving) after which it is killed. `observe_local` and `observe_remote` share one `status` call for at most `DEFAULT_CACHE_TTL` (2 s); an older answer is never reused.

The CLI's own plan decides what it would do; the adapter turns that into opaque tokens for `decide`: the server revision, and for the local side either the matching server revision (`noop`, `adopt`), a synthetic `local-changed-...` token (local files changed, or `would` is `push`, so `decide` never reports `AlreadyAgreed` while the CLI would push) or the last synced revision. The remote token is the plain server revision, except `conflict-<revision>` when the CLI reports `conflict`, or `held` with local changes and a server revision other than the last synced one, so a conflict reaches the user even when the session baseline already equals the server revision. `decide` is stricter than the CLI when a side of the agreed history is missing; that is the safe direction. Offline, deferred, conflict and held reports from a transfer are typed errors (`RelayCliError`), never a `TransferResult`, so the baseline cannot advance. Exit 4 is `NotSetUp`.

Tests use an authored scripted shell fake (`tests/fixtures/fake-save-relay/save-relay`, Unix only) and a pure table test of every row of the upstream `plan.rs` decision table. A real round trip against the real binary and service is owner-only and not done.
