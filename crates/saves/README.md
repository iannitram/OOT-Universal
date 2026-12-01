# oot-saves

A local save-backup probe (U08), exercised only against authored fake save directories. It uses `std` only and has its own small SHA-256.

- `back_up(save_dir, backup_root, &BackupLimits) -> Receipt` copies a save directory into `backup_root/staging-<id>`, re-reads every staged file, re-checks the source, renames staging to `generation-<id>`, then replaces `backup_root/receipt`. The receipt is the only pointer to the current backup. A failure before the receipt rename removes staging and leaves the prior generation and receipt unchanged. The previous generation is removed afterwards on a best-effort basis.
- `restore(backup_root, dest_empty_dir, &BackupLimits) -> Receipt` verifies the current generation against the receipt, copies it into an existing empty directory and verifies the result.
- `read_receipt(backup_root, &BackupLimits)` strictly parses the receipt.
- `run_after_verified_backup(save_dir, backup_root, &BackupLimits, update)` runs a caller-owned update only after `back_up` publishes a verified receipt. Success returns both the update value and receipt. Backup rejection returns before invoking the closure. Update failure carries the published receipt in `UpdateError::Update`, so `restore` can recover the exact pre-update bytes.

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

Not covered: save-relay, per-platform save roots, sync, conflicts, progress extraction and session lifecycle. Portable `std` APIs do not sync parent directories, so a power loss may lose the last rename.
