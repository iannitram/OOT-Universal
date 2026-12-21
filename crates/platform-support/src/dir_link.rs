// SPDX-License-Identifier: MIT
//! Cross-platform directory symlinks and Windows NTFS junctions (`mklink /J`).
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`), commit
//! `90cb2aa6ba2caecd6820ddecb2fc1f9c5b008034`
//! (`platform::{is_dir_link, unlink_dir, link_dir}`, `windows::junction_args`,
//! `tests/platform_link_dir.rs`, MIT).
//! Lineage: `iannitram/ACNH-Universal` `crates/core/src/platform.rs` and
//! `tests/platform_link_dir.rs` @ `b7cc8f74405e32454a227ebd36d80239091b688a`
//! (Copyright (c) 2026 iannitram, MIT).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

/// Returns `true` when `path` is a directory symlink (or NTFS junction on Windows).
pub fn is_dir_link(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        if meta.file_type().is_symlink() {
            return true;
        }
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 && meta.is_dir()
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Removes a directory symlink or Windows junction without deleting real
/// directories or regular files.
///
/// Returns `io::ErrorKind::InvalidInput` when `path` is not a link.
pub fn unlink_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let _ = meta;
    if !is_dir_link(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to unlink path that is not a directory link",
        ));
    }
    #[cfg(windows)]
    {
        match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(_) => fs::remove_file(path),
        }
    }
    #[cfg(not(windows))]
    {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(_) => fs::remove_dir(path),
        }
    }
}

fn validate_windows_arg(path: &Path) -> Result<String, &'static str> {
    let text = path.to_str().ok_or("path is not valid UTF-8")?;
    if text.is_empty() {
        return Err("path must not be empty");
    }
    if text.contains('%') {
        return Err("path must not contain '%'");
    }
    if text.contains('"') {
        return Err("path must not contain quotes");
    }
    if text.chars().any(char::is_control) {
        return Err("path must not contain control characters");
    }
    Ok(text.replace('/', "\\"))
}

/// Builds and validates the `cmd.exe` argument vector for creating a Windows
/// NTFS directory junction (`mklink /J`).
///
/// Rejects empty, non-UTF-8, `%`, `"`, and control-character inputs to prevent
/// `cmd.exe` environment expansion and quote injection.
pub fn windows_junction_args(target: &Path, link: &Path) -> Result<Vec<OsString>, &'static str> {
    let link_bs = validate_windows_arg(link)?;
    let target_bs = validate_windows_arg(target)?;
    Ok(vec![
        OsString::from("/D"),
        OsString::from("/V:OFF"),
        OsString::from("/C"),
        OsString::from("mklink"),
        OsString::from("/J"),
        OsString::from(format!("\"{link_bs}\"")),
        OsString::from(format!("\"{target_bs}\"")),
    ])
}

/// Links `link` to the existing directory `target` using a symlink on Unix or
/// an NTFS junction (`mklink /J`) on Windows.
///
/// Safety checks performed before modifying `link`:
/// 1. `target` must exist and be a directory.
/// 2. Containment cycles (`target` inside `link`, or `target == link`) are refused.
/// 3. On Windows, `windows_junction_args` is validated before touching `link`.
/// 4. An existing matching link is left untouched.
/// 5. A mismatched/dangling link is replaced; a regular file at `link` is refused.
pub fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    if !target.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "link target does not exist or is not a directory",
        ));
    }

    let abs_target = std::path::absolute(target)?;
    let abs_link = std::path::absolute(link)?;
    if abs_target == abs_link || abs_target.starts_with(&abs_link) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to create directory link that contains its target",
        ));
    }

    #[cfg(windows)]
    let junction_args = windows_junction_args(&abs_target, &abs_link)
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;

    let canon_target = fs::canonicalize(&abs_target)?;

    if let Ok(meta) = fs::symlink_metadata(link) {
        if is_dir_link(link) {
            if let Ok(existing) = fs::read_link(link) {
                let resolved = if existing.is_absolute() {
                    existing
                } else {
                    abs_link
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(existing)
                };
                if fs::canonicalize(&resolved).is_ok_and(|c| c == canon_target) {
                    return Ok(());
                }
            }
            unlink_dir(link)?;
        } else if meta.is_dir() {
            let canon_link = fs::canonicalize(link)?;
            if canon_target == canon_link || canon_target.starts_with(&canon_link) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to remove directory containing the link target",
                ));
            }
            fs::remove_dir_all(link)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "refusing to replace regular file with directory link",
            ));
        }
    }

    if let Some(parent) = link.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&abs_target, link)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        let mut cmd = Command::new("cmd.exe");
        for arg in junction_args {
            cmd.raw_arg(arg);
        }
        let status = cmd.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("mklink /J failed"))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = abs_target;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "directory links are unsupported on this platform",
        ))
    }
}
