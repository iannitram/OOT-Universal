//! Controller-first, bounded single-directory file picker (E4).
//!
//! Reads only the active directory up to [`PickerLimits::max_entries`] entries,
//! performs no unbounded recursive walks, and refuses symlink escapes and `..`
//! traversal outside the confining root.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::Nav;

/// Default maximum entries loaded from a single directory.
pub const DEFAULT_MAX_ENTRIES: usize = 256;
/// Hard ceiling on configured per-directory entry limit.
pub const MAX_ALLOWED_ENTRIES: usize = 4096;
/// Hard ceiling on raw `read_dir` entries inspected per directory (including symlinks).
pub const MAX_RAW_SCAN_ENTRIES: usize = 4096;

/// Bounds for [`FilePicker`] directory reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PickerLimits {
    max_entries: usize,
}

impl PickerLimits {
    /// Creates bounded limits in `1..=MAX_ALLOWED_ENTRIES`.
    pub fn new(max_entries: usize) -> Result<Self, FilePickerError> {
        if max_entries == 0 || max_entries > MAX_ALLOWED_ENTRIES {
            return Err(FilePickerError::InvalidLimit);
        }
        Ok(Self { max_entries })
    }

    /// Returns the configured maximum number of entries loaded per directory.
    pub const fn max_entries(self) -> usize {
        self.max_entries
    }
}

impl Default for PickerLimits {
    /// Returns [`PickerLimits`] configured with [`DEFAULT_MAX_ENTRIES`].
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }
}

/// Kind of selectable entry in the active directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickerEntryKind {
    Directory,
    File,
}

/// Plain-data entry visible in [`FilePicker`]. Stores only the file name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickerEntry {
    pub name: String,
    pub kind: PickerEntryKind,
}

/// Failures returned by [`FilePicker`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilePickerError {
    InvalidLimit,
    NotDirectory,
    NotAFile,
    SymlinkEscape,
    PathEscape,
    Io(io::ErrorKind),
}

impl fmt::Display for FilePickerError {
    /// Formats a user-facing description of the file picker failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimit => f.write_str("file picker entry limit must be in 1..=4096"),
            Self::NotDirectory => f.write_str("target path is not a directory"),
            Self::NotAFile => f.write_str("target path is not a regular file"),
            Self::SymlinkEscape => f.write_str("symlink escape or symlinked target refused"),
            Self::PathEscape => f.write_str("path traversal outside picker root refused"),
            Self::Io(kind) => write!(f, "file picker I/O error: {kind}"),
        }
    }
}

impl std::error::Error for FilePickerError {}

impl From<io::Error> for FilePickerError {
    /// Converts a standard I/O error into [`FilePickerError::Io`] preserving only its [`io::ErrorKind`].
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// Effect emitted when driving [`FilePicker`] with [`Nav`] actions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilePickerEffect {
    EnteredDirectory,
    SelectedFile(PathBuf),
    Cancelled,
}

struct DirListing {
    entries: Vec<PickerEntry>,
    truncated: bool,
    skipped_symlinks: usize,
}

/// Controller-first bounded directory browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilePicker {
    canonical_root: PathBuf,
    current_dir: PathBuf,
    entries: Vec<PickerEntry>,
    selected_index: usize,
    truncated: bool,
    skipped_symlinks: usize,
    limits: PickerLimits,
}

impl FilePicker {
    /// Opens `root` as the confining root directory without following symlinks.
    pub fn open(root: impl AsRef<Path>, limits: PickerLimits) -> Result<Self, FilePickerError> {
        let root = root.as_ref();
        let meta = fs::symlink_metadata(root)?;
        if meta.file_type().is_symlink() {
            return Err(FilePickerError::SymlinkEscape);
        }
        if !meta.is_dir() {
            return Err(FilePickerError::NotDirectory);
        }
        let canonical_root = fs::canonicalize(root)?;
        let listing = Self::read_dir_entries(&canonical_root, limits)?;
        Ok(Self {
            canonical_root: canonical_root.clone(),
            current_dir: canonical_root,
            entries: listing.entries,
            selected_index: 0,
            truncated: listing.truncated,
            skipped_symlinks: listing.skipped_symlinks,
            limits,
        })
    }

    /// Returns the sorted visible entries for the active directory.
    pub fn entries(&self) -> &[PickerEntry] {
        &self.entries
    }

    /// Returns the currently highlighted index into [`FilePicker::entries`].
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Returns the currently highlighted [`PickerEntry`], or `None` when the directory is empty.
    pub fn selected_entry(&self) -> Option<&PickerEntry> {
        self.entries.get(self.selected_index)
    }

    /// Returns `true` if the picker is currently positioned at the confining root directory.
    pub fn at_root(&self) -> bool {
        self.current_dir == self.canonical_root
    }

    /// Returns `true` if the active directory listing exceeded entry or raw-scan limits.
    pub const fn truncated(&self) -> bool {
        self.truncated
    }

    /// Returns the count of symlinked entries skipped while reading the active directory.
    pub const fn skipped_symlinks(&self) -> usize {
        self.skipped_symlinks
    }

    /// Applies one controller [`Nav`] input.
    pub fn press(&mut self, nav: Nav) -> Result<Option<FilePickerEffect>, FilePickerError> {
        match nav {
            Nav::Up | Nav::Left => {
                self.move_selection(-1);
                Ok(None)
            }
            Nav::Down | Nav::Right => {
                self.move_selection(1);
                Ok(None)
            }
            Nav::Confirm => {
                let Some(entry) = self.entries.get(self.selected_index).cloned() else {
                    return Ok(None);
                };
                match entry.kind {
                    PickerEntryKind::Directory => self.enter_child(&entry.name).map(Some),
                    PickerEntryKind::File => self
                        .select_file(&entry.name)
                        .map(|path| Some(FilePickerEffect::SelectedFile(path))),
                }
            }
            Nav::Back => {
                if self.at_root() {
                    return Ok(Some(FilePickerEffect::Cancelled));
                }
                let Some(parent) = self.current_dir.parent() else {
                    return Ok(Some(FilePickerEffect::Cancelled));
                };
                let canonical_parent = fs::canonicalize(parent)?;
                if !canonical_parent.starts_with(&self.canonical_root) {
                    return Err(FilePickerError::PathEscape);
                }
                self.switch_to_dir(canonical_parent).map(Some)
            }
            Nav::Menu | Nav::PageNext | Nav::PagePrev => Ok(None),
        }
    }

    /// Enters a direct child directory by name, refusing symlinks and escapes.
    pub fn enter_child(&mut self, name: &str) -> Result<FilePickerEffect, FilePickerError> {
        let canonical = self.resolve_direct_child(name)?;
        let meta = fs::metadata(&canonical)?;
        if !meta.is_dir() {
            return Err(FilePickerError::NotDirectory);
        }
        self.switch_to_dir(canonical)
    }

    /// Resolves a direct regular file child by name, refusing symlinks and escapes.
    pub fn select_file(&self, name: &str) -> Result<PathBuf, FilePickerError> {
        let canonical = self.resolve_direct_child(name)?;
        let meta = fs::metadata(&canonical)?;
        if !meta.is_file() {
            return Err(FilePickerError::NotAFile);
        }
        Ok(canonical)
    }

    /// Resolves a direct child `name` under `current_dir`, rejecting traversal tokens and symlinks.
    fn resolve_direct_child(&self, name: &str) -> Result<PathBuf, FilePickerError> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0', ':']) {
            return Err(FilePickerError::PathEscape);
        }
        let candidate = self.current_dir.join(name);
        let meta = fs::symlink_metadata(&candidate)?;
        if meta.file_type().is_symlink() {
            return Err(FilePickerError::SymlinkEscape);
        }
        let canonical = fs::canonicalize(&candidate)?;
        if !canonical.starts_with(&self.canonical_root) {
            return Err(FilePickerError::SymlinkEscape);
        }
        Ok(canonical)
    }

    /// Replaces the active directory listing with `target` and resets the selection cursor to `0`.
    fn switch_to_dir(&mut self, target: PathBuf) -> Result<FilePickerEffect, FilePickerError> {
        let listing = Self::read_dir_entries(&target, self.limits)?;
        self.current_dir = target;
        self.entries = listing.entries;
        self.selected_index = 0;
        self.truncated = listing.truncated;
        self.skipped_symlinks = listing.skipped_symlinks;
        Ok(FilePickerEffect::EnteredDirectory)
    }

    /// Reads up to `limits.max_entries` regular files and directories from `dir` without following symlinks.
    ///
    /// Bounds raw `read_dir` iterations to `MAX_RAW_SCAN_ENTRIES` so symlink-heavy directories cannot stall.
    fn read_dir_entries(dir: &Path, limits: PickerLimits) -> Result<DirListing, FilePickerError> {
        let mut entries = Vec::new();
        let mut truncated = false;
        let mut skipped_symlinks = 0usize;
        let max_raw_scan = limits
            .max_entries
            .saturating_mul(4)
            .min(MAX_RAW_SCAN_ENTRIES);

        for (raw_scanned, item) in fs::read_dir(dir)?.enumerate() {
            if raw_scanned >= max_raw_scan {
                truncated = true;
                break;
            }
            let item = item?;
            let file_type = item.file_type()?;
            if file_type.is_symlink() {
                skipped_symlinks += 1;
                continue;
            }
            let kind = if file_type.is_dir() {
                PickerEntryKind::Directory
            } else if file_type.is_file() {
                PickerEntryKind::File
            } else {
                continue;
            };
            if entries.len() >= limits.max_entries {
                truncated = true;
                break;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            entries.push(PickerEntry { name, kind });
        }

        entries.sort_by(|a, b| {
            let rank = |k: PickerEntryKind| match k {
                PickerEntryKind::Directory => 0u8,
                PickerEntryKind::File => 1u8,
            };
            rank(a.kind)
                .cmp(&rank(b.kind))
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
                .then_with(|| a.name.cmp(&b.name))
        });

        Ok(DirListing {
            entries,
            truncated,
            skipped_symlinks,
        })
    }

    /// Moves `selected_index` by `delta` with Euclidean wrap-around across [`Self::entries`].
    fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.selected_index = 0;
            return;
        }
        let len = self.entries.len() as isize;
        self.selected_index = (self.selected_index as isize + delta).rem_euclid(len) as usize;
    }
}
