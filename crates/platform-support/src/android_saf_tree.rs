// SPDX-License-Identifier: MIT
// Copyright (c) 2026 iannitram
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
// Adapted from iannitram/universal-libs crates/android/src/saf.rs
// (v0.5.0+ @ 3c544c4315b9d536cca45dd7652ce38d79566e42, MIT; lineage: iannitram/ACNH-Universal
// android/java/io/github/acnhrecomp/Picker.java and Home.java at b7cc8f74405e).
// See licenses/universal-libs-MIT.txt for the retained copyright and permission notice.

//! Folders from Android's system folder picker (the Storage Access Framework) as file paths, and back.
//!
//! `android/java/TreePath.java` implements the same rule in Java; both are tested on the same cases.
//!
//! The picker answers with a tree URI. Only trees from the external-storage provider
//! ([`EXTERNAL_STORAGE_AUTHORITY`]) name a place on a disk: their document id is `<root>:<path>`,
//! where the root is `primary` (the device's own shared storage), `home` (its `Documents` folder) or a
//! volume's file-system id (a memory card or a USB drive, mounted at `/storage/<id>`). Trees from any
//! other provider (Downloads, a cloud drive, a media store) have ids such as `raw:/storage/...`,
//! `msf:123` or `downloads`, which are no path: they yield `None` here.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::path::{Path, PathBuf};

/// The authority of Android's external-storage documents provider. A tree URI from any other
/// authority is not a folder on a disk, whatever its document id looks like.
pub const EXTERNAL_STORAGE_AUTHORITY: &str = "com.android.externalstorage.documents";

/// Where removable volumes are mounted: `/storage/<volume id>`.
pub const STORAGE_MOUNTS: &str = "/storage";

/// Maximum total byte length accepted for a SAF tree document ID or resolved path (`PATH_MAX`).
pub const MAX_SAF_TREE_PATH_BYTES: usize = 4096;

/// Maximum byte length of a single relative path component (`NAME_MAX`).
const MAX_SAF_SEGMENT_BYTES: usize = 255;

/// Minimum character length of a removable volume filesystem ID (e.g. FAT `7EFF-EC74`).
const MIN_VOLUME_ID_BYTES: usize = 4;

/// Maximum character length of a removable volume filesystem ID (UUIDs are 36 bytes).
const MAX_VOLUME_ID_BYTES: usize = 64;

/// Whether `id` is a volume's file-system id as the provider uses it as a root: `4..=64` ASCII hex
/// digits and internal single dashes (`7EFF-EC74` for FAT and exFAT, a longer UUID for others),
/// with at least four hex digits and no leading, trailing, or consecutive dashes.
fn is_volume_id(id: &str) -> bool {
    if !(MIN_VOLUME_ID_BYTES..=MAX_VOLUME_ID_BYTES).contains(&id.len())
        || id.starts_with('-')
        || id.ends_with('-')
        || id.contains("--")
    {
        return false;
    }
    let hex_count = id.bytes().filter(|b| b.is_ascii_hexdigit()).count();
    hex_count >= 4 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Whether `rest` is a relative path that stays inside its root: bounded length, no NUL/CR/LF,
/// no Windows backslash `\` or colon `:`, no `..` or `.` part, no empty part between slashes,
/// and not absolute.
fn is_plain_relative(rest: &str) -> bool {
    if rest.len() > MAX_SAF_TREE_PATH_BYTES || rest.contains(['\\', ':', '\0', '\r', '\n']) {
        return false;
    }
    rest.is_empty()
        || rest.split('/').all(|part| {
            !part.is_empty() && part.len() <= MAX_SAF_SEGMENT_BYTES && part != "." && part != ".."
        })
}

/// Validates and strips trailing `/` characters from an Android absolute `primary_root`
/// (rejecting empty strings, bare `"/"`, relative roots, backslashes, NUL/CR/LF, and `..`).
fn normalize_primary_root(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || raw.len() > MAX_SAF_TREE_PATH_BYTES
        || raw.contains(['\\', ':', '\0', '\r', '\n'])
    {
        return None;
    }
    let root = raw.trim_end_matches('/');
    if root.len() <= 1 || !root.starts_with('/') {
        return None;
    }
    root[1..]
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        .then_some(root)
}

/// The folder a picked tree names, from its tree document id
/// (`DocumentsContract.getTreeDocumentId`), or `None` when it is no folder on a disk.
///
/// `primary_root` is `Environment.getExternalStorageDirectory()` (usually `/storage/emulated/0`).
/// The id must come from a URI whose authority is [`EXTERNAL_STORAGE_AUTHORITY`]; the caller checks
/// that first.
///
/// - `primary:` is `primary_root`, `primary:Games/X` is `primary_root/Games/X`.
/// - `home:` is `primary_root/Documents`, `home:X` is `primary_root/Documents/X`.
/// - `7EFF-EC74:X` is `/storage/7EFF-EC74/X`; a volume id with no colon is the volume's top folder.
/// - Anything else (`raw:/...`, `msf:123`, `downloads`, an id with `..`, `\`, `:`, or NUL) is `None`.
pub fn saf_tree_path(tree_id: &str, primary_root: &Path) -> Option<PathBuf> {
    if tree_id.is_empty() || tree_id.len() > MAX_SAF_TREE_PATH_BYTES {
        return None;
    }
    let primary_str = primary_root.to_str()?;
    let normalized_primary = normalize_primary_root(primary_str)?;
    let (root, rest) = tree_id.split_once(':').unwrap_or((tree_id, ""));
    if !is_plain_relative(rest) {
        return None;
    }
    let base = match root {
        "primary" => PathBuf::from(normalized_primary),
        "home" => Path::new(normalized_primary).join("Documents"),
        volume if is_volume_id(volume) => Path::new(STORAGE_MOUNTS).join(volume),
        _ => return None,
    };
    Some(if rest.is_empty() {
        base
    } else {
        base.join(rest)
    })
}

/// The document id that shows `path` in the system's file manager (the inverse of
/// [`saf_tree_path`] for `primary` and volumes), or `None` when the path is not on shared storage,
/// such as the app's own folder, which no other app may open.
///
/// Paths are compared as text with `/` separators, as Android gives them: `primary_root` itself is
/// `primary:`, a path under it `primary:<rest>`, and `/storage/<volume>[/<rest>]` is
/// `<volume>:<rest>` when `<volume>` is a volume id.
pub fn saf_document_id(path: &str, primary_root: &str) -> Option<String> {
    if path.is_empty()
        || path.len() > MAX_SAF_TREE_PATH_BYTES
        || path.contains(['\\', ':', '\0', '\r', '\n'])
    {
        return None;
    }
    let root = normalize_primary_root(primary_root)?;
    if path == root {
        return Some("primary:".into());
    }
    if let Some(rest) = path.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
        return is_plain_relative(rest).then(|| format!("primary:{rest}"));
    }
    let under = path.strip_prefix(STORAGE_MOUNTS)?.strip_prefix('/')?;
    let (volume, rest) = under.split_once('/').unwrap_or((under, ""));
    (is_volume_id(volume) && is_plain_relative(rest)).then(|| format!("{volume}:{rest}"))
}
