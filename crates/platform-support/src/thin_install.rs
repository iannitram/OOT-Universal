// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Bridge between `save-relay` `GameFilesManifest` JSON (`game_id: "oot-universal"`) and
//! `oot_platform_support::relay_pull` for crash-safe thin-installer pulls (`M18`).

use crate::relay_pull::{
    self, is_kept_path, validate_rel_path, Manifest, PullError, PullProgress, PullSummary, Source,
    SPARE,
};
use std::path::Path;

/// Canonical `save-relay` `game_id` for OOT-Universal thin installs.
pub const OOT_GAME_ID: &str = "oot-universal";

/// Validates that `manifest` targets [`OOT_GAME_ID`] and does not attempt to overwrite any
/// user-owned [`relay_pull::KEEP`] entry (`user/`, `config.ini`, `logs/`) or escape relative
/// app-private game paths (`R28`).
pub fn validate_oot_thin_install_manifest(manifest: &Manifest) -> Result<(), PullError> {
    if manifest.game_id != OOT_GAME_ID {
        return Err(PullError::InvalidManifest(format!(
            "expected game_id '{OOT_GAME_ID}', got '{}'",
            manifest.game_id
        )));
    }
    for entry in &manifest.files {
        let rel = validate_rel_path(&entry.path)?;
        if is_kept_path(&rel) {
            return Err(PullError::UnsafePath(format!(
                "R28: manifest entry refuses to overwrite user-owned path '{rel}'"
            )));
        }
    }
    Ok(())
}

/// Checks whether `available_bytes` satisfies total manifest payload size plus [`SPARE`] headroom.
///
/// Returns the required byte count (`total + SPARE`) on success or [`PullError::InsufficientSpace`]
/// when free space is below the threshold.
pub fn check_thin_install_headroom(
    manifest: &Manifest,
    available_bytes: u64,
) -> Result<u64, PullError> {
    let mut total: u64 = 0;
    for entry in &manifest.files {
        total = total.checked_add(entry.size).ok_or_else(|| {
            PullError::InvalidManifest("manifest total size overflows u64".into())
        })?;
    }
    let needed = total.checked_add(SPARE).ok_or_else(|| {
        PullError::InvalidManifest("manifest size plus spare headroom overflows u64".into())
    })?;
    if available_bytes < needed {
        return Err(PullError::InsufficientSpace {
            needed,
            available: available_bytes,
        });
    }
    Ok(needed)
}

/// Parses a `save-relay` `GameFilesManifest` JSON document and verifies `game_id == "oot-universal"`,
/// relative-path safety, and `R28` `KEEP` path refusal.
pub fn parse_oot_game_files_manifest(bytes: &[u8]) -> Result<Manifest, PullError> {
    let manifest = Manifest::from_json(bytes)?;
    validate_oot_thin_install_manifest(&manifest)?;
    Ok(manifest)
}

/// Pulls an OOT-Universal game-files manifest into `dest` using crash-safe resumable staging.
pub fn pull_oot_game_files<S: Source, F: FnMut(PullProgress)>(
    source: &S,
    manifest: &Manifest,
    dest: &Path,
    available_bytes: Option<u64>,
    on_progress: F,
) -> Result<PullSummary, PullError> {
    validate_oot_thin_install_manifest(manifest)?;
    if let Some(avail) = available_bytes {
        check_thin_install_headroom(manifest, avail)?;
    }
    relay_pull::pull(source, manifest, dest, available_bytes, on_progress)
}
