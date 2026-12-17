// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! macOS Application Support settings path resolution with symlink-safe ancestor checks.

use crate::CodecError;
use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
};

const LIBRARY_DIRECTORY: &str = "Library";
const APPLICATION_SUPPORT_DIRECTORY: &str = "Application Support";
const APPLICATION_DIRECTORY: &str = "OOT-Universal";
const SETTINGS_FILE: &str = "settings.json";

/// Resolves the current user's macOS settings path from `HOME`.
pub fn resolve_current_user() -> Result<PathBuf, CodecError> {
    let home = env::var_os("HOME").ok_or(CodecError::InvalidPath("HOME is not set"))?;
    macos_settings_path(Path::new(&home))
}

/// Resolves `<home>/Library/Application Support/OOT-Universal/settings.json`.
///
/// Rejects empty paths, relative paths, bare filesystem roots, `..` traversal,
/// NUL/newline control bytes, and symlink ancestors (or a symlink target file).
pub fn macos_settings_path(home: &Path) -> Result<PathBuf, CodecError> {
    let raw = home.as_os_str();
    if raw.is_empty() {
        return Err(CodecError::InvalidPath("macOS home directory is empty"));
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(CodecError::InvalidPath(
            "macOS home directory contains NUL or newline control bytes",
        ));
    }
    if !home.is_absolute() {
        return Err(CodecError::InvalidPath(
            "macOS home directory must be absolute",
        ));
    }
    if home.components().any(|component| {
        matches!(component, Component::ParentDir)
            || matches!(component, Component::Normal(seg) if seg == "..")
    }) {
        return Err(CodecError::InvalidPath(
            "macOS home directory must not contain `..` traversal",
        ));
    }
    if home.file_name().is_none() {
        return Err(CodecError::InvalidPath(
            "macOS home directory must be below the filesystem root",
        ));
    }

    let resolved = home
        .join(LIBRARY_DIRECTORY)
        .join(APPLICATION_SUPPORT_DIRECTORY)
        .join(APPLICATION_DIRECTORY)
        .join(SETTINGS_FILE);

    reject_symlink_ancestors(&resolved)?;
    Ok(resolved)
}

/// Walks every existing component of `settings_path`, rejecting any symlink
/// along the directory chain or on `settings.json` itself.
fn reject_symlink_ancestors(settings_path: &Path) -> Result<(), CodecError> {
    let parent = settings_path
        .parent()
        .ok_or(CodecError::InvalidPath("settings path has no parent"))?;

    let mut cursor = PathBuf::new();
    for component in parent.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(CodecError::InvalidPath(
                    "macOS settings path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CodecError::InvalidPath(
                        "macOS settings path contains a symlink ancestor",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => {
                // Non-NotFound I/O errors (e.g. NotADirectory on a file ancestor)
                // are left to the store layer so they surface as typed FileError::Io.
                break;
            }
        }
    }

    match fs::symlink_metadata(settings_path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(CodecError::InvalidPath(
            "macOS settings file must not be a symlink",
        )),
        Ok(_) | Err(_) => Ok(()),
    }
}
