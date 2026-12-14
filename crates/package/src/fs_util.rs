// SPDX-License-Identifier: GPL-3.0-only
//! Safe regular-file and atomic-write helpers (no symlink following).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn is_safe_relative_ascii_path(path: &str) -> bool {
    !path.is_empty()
        && path.is_ascii()
        && !path.contains('\\')
        && !path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

#[cfg(unix)]
pub(crate) enum DirCheckFailure {
    Symlink(std::path::PathBuf),
    NotDir(std::path::PathBuf),
    Io(io::Error),
}

#[cfg(unix)]
pub(crate) fn check_real_dir_if_present(path: &Path) -> Result<(), DirCheckFailure> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link_like(&meta) => Err(DirCheckFailure::Symlink(path.to_path_buf())),
        Ok(meta) if !meta.is_dir() => Err(DirCheckFailure::NotDir(path.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DirCheckFailure::Io(e)),
    }
}

#[cfg(unix)]
pub(crate) fn ensure_real_dir_create(path: &Path) -> Result<(), DirCheckFailure> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link_like(&meta) => Err(DirCheckFailure::Symlink(path.to_path_buf())),
        Ok(meta) if !meta.is_dir() => Err(DirCheckFailure::NotDir(path.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(DirCheckFailure::Io)?;
            let meta = fs::symlink_metadata(path).map_err(DirCheckFailure::Io)?;
            if is_link_like(&meta) {
                return Err(DirCheckFailure::Symlink(path.to_path_buf()));
            }
            if !meta.is_dir() {
                return Err(DirCheckFailure::NotDir(path.to_path_buf()));
            }
            Ok(())
        }
        Err(e) => Err(DirCheckFailure::Io(e)),
    }
}

pub(crate) fn is_link_like(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || is_reparse_point(meta)
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn same_file_identity(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == opened.dev() && before.ino() == opened.ino()
}

#[cfg(not(unix))]
fn same_file_identity(_before: &fs::Metadata, _opened: &fs::Metadata) -> bool {
    true
}

/// Opens a regular file without following symlinks, verifying identity across open.
pub(crate) fn open_regular_file(path: &Path) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if is_link_like(&before) || !before.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if is_link_like(&opened) || !opened.is_file() || !same_file_identity(&before, &opened) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path changed or is not a regular file",
        ));
    }
    Ok(file)
}

/// Reads a regular file up to `max_bytes`, failing if it exceeds `max_bytes` or is not regular.
pub(crate) fn read_regular_bounded(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    let file = open_regular_file(path)?;
    let meta = file.metadata()?;
    if meta.len() > max_bytes as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds limit of {max_bytes} bytes"),
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds limit of {max_bytes} bytes"),
        ));
    }
    Ok(buf)
}

/// Atomically writes `bytes` to `path` via a sibling temporary file + `sync_all` + `rename`.
/// Refuses symlinks or directories already at `path`.
pub(crate) fn write_atomic_regular(
    path: &Path,
    bytes: &[u8],
    #[cfg_attr(not(unix), allow(unused_variables))] mode: u32,
) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link_like(&meta) || meta.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination exists as a symlink or directory",
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path has no parent",
        )
    })?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let mut file = opts.open(&temp)?;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}
