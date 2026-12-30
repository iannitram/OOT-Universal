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

/// Whether `id` is a volume's file-system id as the provider uses it as a root: hex digits and
/// dashes (`7EFF-EC74` for FAT and exFAT, a longer UUID for others), with at least one digit.
fn is_volume_id(id: &str) -> bool {
    id.bytes().any(|b| b.is_ascii_hexdigit())
        && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Whether `rest` is a relative path that stays inside its root: no `..` or `.` part, no empty part
/// between slashes, and not absolute.
fn is_plain_relative(rest: &str) -> bool {
    rest.is_empty()
        || rest
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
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
/// - Anything else (`raw:/...`, `msf:123`, `downloads`, an id with `..` in its path) is `None`.
pub fn saf_tree_path(tree_id: &str, primary_root: &Path) -> Option<PathBuf> {
    let (root, rest) = tree_id.split_once(':').unwrap_or((tree_id, ""));
    if !is_plain_relative(rest) {
        return None;
    }
    let base = match root {
        "primary" => primary_root.to_path_buf(),
        "home" => primary_root.join("Documents"),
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
    let root = primary_root.trim_end_matches('/');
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
