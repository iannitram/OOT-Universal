// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! iOS / iPadOS app-sandbox settings path resolution with symlink-safe ancestor checks.
//!
//! Mirrors [`crate::macos_path`] for the iOS container layout
//! (`<container_root>/Library/Application Support/OOT-Universal/settings.json`), matching
//! `IosContainerLayout::settings_dir`. Physical UIKit/Foundation container URL wiring
//! remains gated on `M17` hardware verification.

use crate::CodecError;
use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
};

const LIBRARY_DIRECTORY: &str = "Library";
const APPLICATION_SUPPORT_DIRECTORY: &str = "Application Support";
const APPLICATION_DIRECTORY: &str = "OOT-Universal";
const SETTINGS_FILE: &str = "settings.json";

/// Environment variable overriding the iOS app-sandbox container root when launched
/// from an iOS host or headless test harness.
pub const IOS_CONTAINER_ROOT_ENV: &str = "OOT_IOS_CONTAINER_ROOT";

/// Resolves the current process's iOS settings path from `OOT_IOS_CONTAINER_ROOT`
/// (falling back to `HOME`, which iOS sets to the app-sandbox container root).
pub fn resolve_current_container() -> Result<PathBuf, CodecError> {
    let root = env::var_os(IOS_CONTAINER_ROOT_ENV)
        .or_else(|| env::var_os("HOME"))
        .ok_or(CodecError::InvalidPath(
            "iOS container root environment variable is not set",
        ))?;
    ios_settings_path(Path::new(&root))
}

/// Resolves `<container_root>/Library/Application Support/OOT-Universal/settings.json`.
///
/// Rejects empty paths, relative paths, bare filesystem roots, `..` traversal,
/// NUL/newline control bytes, and symlink ancestors (or a symlink target file).
/// All returned [`CodecError::InvalidPath`] diagnostics are path-free (`M10`).
pub fn ios_settings_path(container_root: &Path) -> Result<PathBuf, CodecError> {
    validate_root_dir(container_root, "iOS container root")?;

    let resolved = container_root
        .join(LIBRARY_DIRECTORY)
        .join(APPLICATION_SUPPORT_DIRECTORY)
        .join(APPLICATION_DIRECTORY)
        .join(SETTINGS_FILE);

    reject_symlink_ancestors(&resolved)?;
    Ok(resolved)
}

/// Resolves `<settings_dir>/settings.json` directly from a pre-resolved
/// `IosContainerLayout::settings_dir` directory.
pub fn ios_settings_path_in_settings_dir(settings_dir: &Path) -> Result<PathBuf, CodecError> {
    validate_root_dir(settings_dir, "iOS settings directory")?;
    let resolved = settings_dir.join(SETTINGS_FILE);
    reject_symlink_ancestors(&resolved)?;
    Ok(resolved)
}

/// Validates a root directory path (non-empty, absolute, no NUL/newline, no `..`, not bare root).
fn validate_root_dir(root: &Path, label: &'static str) -> Result<(), CodecError> {
    let raw = root.as_os_str();
    if raw.is_empty() {
        return Err(CodecError::InvalidPath(match label {
            "iOS settings directory" => "iOS settings directory is empty",
            _ => "iOS container root is empty",
        }));
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(CodecError::InvalidPath(
            "iOS settings path contains NUL or newline control bytes",
        ));
    }
    if !root.is_absolute() {
        return Err(CodecError::InvalidPath(
            "iOS settings root must be absolute",
        ));
    }
    if root.components().any(|component| {
        matches!(component, Component::ParentDir)
            || matches!(component, Component::Normal(seg) if seg == "..")
    }) {
        return Err(CodecError::InvalidPath(
            "iOS settings path must not contain `..` traversal",
        ));
    }
    if root.file_name().is_none() {
        return Err(CodecError::InvalidPath(
            "iOS settings root must be below the filesystem root",
        ));
    }
    Ok(())
}

/// Walks every existing component of `settings_path`, rejecting any symlink
/// along the directory chain or on `settings.json` itself.
fn reject_symlink_ancestors(settings_path: &Path) -> Result<(), CodecError> {
    let parent = settings_path
        .parent()
        .ok_or(CodecError::InvalidPath("iOS settings path has no parent"))?;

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
                    "iOS settings path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CodecError::InvalidPath(
                        "iOS settings path contains a symlink ancestor",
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
            "iOS settings file must not be a symlink",
        )),
        Ok(_) | Err(_) => Ok(()),
    }
}
