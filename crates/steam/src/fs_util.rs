use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const CREATE_ATTEMPTS: usize = 128;

/// Returns `true` if `metadata` is a symlink or a Windows reparse point.
pub(crate) fn is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || is_reparse_point(metadata)
}

/// Checks Windows `FILE_ATTRIBUTE_REPARSE_POINT` (0x400) so junctions/symlinks are rejected.
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Non-Windows stub: non-Windows platforms expose symlinks via `FileType::is_symlink`.
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

/// Confirms on Unix that the opened handle matches the pre-open `(dev, ino)` pair.
#[cfg(unix)]
pub(crate) fn same_file_identity(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == opened.dev() && before.ino() == opened.ino()
}

/// Non-Unix stub: Windows relies on `FILE_FLAG_OPEN_REPARSE_POINT` at open time.
#[cfg(not(unix))]
pub(crate) fn same_file_identity(_before: &fs::Metadata, _opened: &fs::Metadata) -> bool {
    true
}

/// Rejects empty paths and any `..` parent-traversal component.
pub(crate) fn reject_parent_traversal(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path must not be empty",
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path must not contain parent directory traversal (`..`)",
        ));
    }
    Ok(())
}

/// Opens a regular file without following symlinks, re-verifying file identity on the open handle.
pub(crate) fn open_regular_file(path: &Path) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if is_link_like(&before) || !before.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // `FILE_FLAG_OPEN_REPARSE_POINT` prevents following junctions/symlinks on open.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    // Re-check handle metadata against `before` to prevent TOCTOU symlink swaps.
    let opened = file.metadata()?;
    if is_link_like(&opened) || !opened.is_file() || !same_file_identity(&before, &opened) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path changed or is not a regular file",
        ));
    }
    Ok(file)
}

/// Ensures `path` exists as a real non-symlink directory, creating parent directories if needed.
pub(crate) fn ensure_real_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => verify_real_dir(&metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path)?;
            // Re-stat with `symlink_metadata` after creation to catch concurrent replacement.
            let metadata = fs::symlink_metadata(path)?;
            verify_real_dir(&metadata)
        }
        Err(error) => Err(error),
    }
}

/// Checks that `metadata` describes an actual directory and not a symlink or non-directory.
fn verify_real_dir(metadata: &fs::Metadata) -> io::Result<()> {
    if is_link_like(metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory must not be a symbolic link",
        ));
    }
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "path exists and is not a directory",
        ));
    }
    Ok(())
}

/// Ensures `destination` is either absent or a real regular file (refusing symlinks/directories).
pub(crate) fn check_destination_regular_or_absent(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_link_like(&metadata) || !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "destination exists and is not a regular file",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Atomically replaces `destination`; `Err` always means it was not replaced.
///
/// The parent-directory fsync after the rename is best effort here: a failure
/// does not turn a committed write into an error. Callers that need to report
/// it use [`stage_and_commit_synced`].
pub(crate) fn stage_and_commit<F>(
    destination: &Path,
    staging_prefix: &str,
    write_fn: F,
) -> io::Result<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    stage_and_commit_lenient(destination, staging_prefix, write_fn, sync_dir)
}

/// Internal helper for [`stage_and_commit`] that commits via [`stage_and_commit_synced`] and
/// discards a post-rename directory fsync error.
fn stage_and_commit_lenient<F>(
    destination: &Path,
    staging_prefix: &str,
    write_fn: F,
    sync: fn(&Path) -> io::Result<()>,
) -> io::Result<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    let _ = stage_and_commit_synced(destination, staging_prefix, write_fn, sync)?;
    Ok(())
}

/// Like [`stage_and_commit`], but separates "not committed" from "committed,
/// directory fsync failed".
///
/// The outer error means the destination was not replaced. The inner result is
/// the parent-directory fsync that runs after the rename: when it is an error
/// the destination has already been replaced, only its durability is unproven.
pub(crate) fn stage_and_commit_synced<F>(
    destination: &Path,
    staging_prefix: &str,
    write_fn: F,
    sync: fn(&Path) -> io::Result<()>,
) -> io::Result<io::Result<()>>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let destination_name = destination.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name")
    })?;

    ensure_real_dir(parent)?;
    check_destination_regular_or_absent(destination)?;
    let existing_permissions = fs::metadata(destination).ok().map(|m| m.permissions());

    // Stage into a unique temporary file, preserve permissions if replacing, sync, then rename.
    let (temporary_path, mut temporary) =
        create_temporary(parent, destination_name, staging_prefix)?;
    let write_result = write_fn(&mut temporary)
        .and_then(|()| match &existing_permissions {
            // Keep the replaced file's mode; brand-new files stay owner-only.
            Some(permissions) => temporary.set_permissions(permissions.clone()),
            None => Ok(()),
        })
        .and_then(|()| temporary.sync_all());
    drop(temporary);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }

    if let Err(error) = fs::rename(&temporary_path, destination) {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    Ok(sync(parent))
}

/// Flushes a directory's entries (new, renamed or removed names) to disk.
///
/// Only checks that the directory exists on platforms where directories cannot
/// be opened for syncing.
#[cfg(unix)]
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Non-Unix directory-sync fallback: checks that `path` exists via `metadata`.
#[cfg(not(unix))]
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    fs::metadata(path).map(|_| ())
}

/// Exclusively creates (`create_new`, `0o600` on Unix) a uniquely named staging file in `parent`,
/// skipping names that collide case-insensitively with `destination_name`.
fn create_temporary(
    parent: &Path,
    destination_name: &OsStr,
    staging_prefix: &str,
) -> io::Result<(PathBuf, File)> {
    for _ in 0..CREATE_ATTEMPTS {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary_name = format!(".{staging_prefix}.{}.{sequence}.tmp", std::process::id());
        if destination_name
            .to_string_lossy()
            .trim_end_matches(['.', ' '])
            .eq_ignore_ascii_case(&temporary_name)
        {
            continue;
        }
        let path = parent.join(temporary_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique staging file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_directory_sync_still_reports_the_commit() {
        fn failing(_: &Path) -> io::Result<()> {
            Err(io::Error::other("injected"))
        }
        let dir = scratch("synced");
        let dest = dir.join("file");
        fs::write(&dest, b"old").unwrap();
        let status =
            stage_and_commit_synced(&dest, "t", |f| io::Write::write_all(f, b"new"), failing)
                .unwrap();
        assert!(status.is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        let plain = stage_and_commit(&dest, "t", |f| io::Write::write_all(f, b"newer"));
        assert!(plain.is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plain_commit_stays_ok_when_only_the_directory_sync_fails() {
        fn failing(_: &Path) -> io::Result<()> {
            Err(io::Error::other("injected"))
        }
        let dir = scratch("lenient");
        let dest = dir.join("file");
        fs::write(&dest, b"old").unwrap();
        stage_and_commit_lenient(&dest, "t", |f| io::Write::write_all(f, b"new"), failing).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    fn scratch(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "oot-steam-fsutil-{tag}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn sync_dir_succeeds_on_a_real_directory_and_fails_on_a_missing_one() {
        let dir = scratch("sync");
        sync_dir(&dir).unwrap();
        assert!(sync_dir(&dir.join("missing")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn stage_and_commit_keeps_existing_mode_and_defaults_new_files_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let existing = dir.join("existing");
        fs::write(&existing, b"old").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o664)).unwrap();
        stage_and_commit(&existing, "t", |f| io::Write::write_all(f, b"new")).unwrap();
        assert_eq!(fs::read(&existing).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
            0o664
        );

        let fresh = dir.join("fresh");
        stage_and_commit(&fresh, "t", |f| io::Write::write_all(f, b"x")).unwrap();
        assert_eq!(
            fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
