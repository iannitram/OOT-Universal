// SPDX-License-Identifier: MIT
//! Linux and SteamOS XDG private save-root path resolution.
//!
//! Resolves the launcher-owned private save directory under
//! `$XDG_DATA_HOME/oot-universal/saves` or, when `XDG_DATA_HOME` is unset or
//! empty, `$HOME/.local/share/oot-universal/saves`.
//!
//! [`LinuxSaveLayout`] adds the backup root, the state files under
//! `$XDG_STATE_HOME/oot-universal`, folder creation and the one-time import of
//! the base runtime's default `$XDG_DATA_HOME/relink` saves.
//!
//! Both inputs are strictly validated: non-UTF-8 values, NUL bytes, relative
//! paths, filesystem roots, and `..` traversal components are rejected.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Errors returned while resolving the Linux/SteamOS private save root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSavePathError {
    /// Neither `XDG_DATA_HOME` nor `HOME` was set.
    MissingHome,
    /// `HOME` was set to an empty string.
    EmptyRoot,
    /// The supplied base directory is not UTF-8.
    NonUtf8,
    /// The supplied base directory contains a NUL byte.
    NulByte,
    /// The supplied base directory is relative rather than absolute.
    RelativeRoot,
    /// The supplied base directory is the filesystem root (`/`).
    FilesystemRoot,
    /// The supplied base directory contains a `..` traversal component.
    Traversal,
}

impl std::fmt::Display for LinuxSavePathError {
    // Formats a plain-language diagnostic for Linux XDG path resolution errors.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingHome => {
                f.write_str("neither XDG_DATA_HOME nor HOME is set for Linux save root resolution")
            }
            Self::EmptyRoot => f.write_str("Linux save base directory is empty"),
            Self::NonUtf8 => f.write_str("Linux save base directory is not valid UTF-8"),
            Self::NulByte => f.write_str("Linux save base directory contains a NUL byte"),
            Self::RelativeRoot => f.write_str("Linux save base directory must be absolute"),
            Self::FilesystemRoot => f.write_str(
                "Linux save base directory must name a directory below the filesystem root",
            ),
            Self::Traversal => f.write_str("Linux save base directory contains `..` traversal"),
        }
    }
}

impl std::error::Error for LinuxSavePathError {}

/// Resolve the Linux/SteamOS private save root from the current process
/// environment (`XDG_DATA_HOME` and `HOME`).
pub fn resolve_linux_save_root_from_env() -> Result<PathBuf, LinuxSavePathError> {
    let xdg = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    resolve_linux_save_root(xdg.as_deref(), home.as_deref())
}

/// Resolve the Linux/SteamOS private save root from explicit `XDG_DATA_HOME`
/// and `HOME` values.
///
/// Follows the XDG Base Directory Specification: if `xdg_data_home` is `Some`
/// and non-empty, it is validated and `<xdg_data_home>/oot-universal/saves` is
/// returned. If `xdg_data_home` is `None` or empty, `home` is validated and
/// `<home>/.local/share/oot-universal/saves` is returned.
///
/// An invalid non-empty `xdg_data_home` (e.g., relative, non-UTF-8, or
/// containing `..`) returns an error immediately rather than falling back to
/// `home`.
pub fn resolve_linux_save_root(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, LinuxSavePathError> {
    Ok(resolve_linux_data_home(xdg_data_home, home)?
        .join("oot-universal")
        .join("saves"))
}

/// Resolve the validated XDG data home (`XDG_DATA_HOME`, else
/// `$HOME/.local/share`) from explicit values, with the same rules as
/// [`resolve_linux_save_root`].
pub fn resolve_linux_data_home(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, LinuxSavePathError> {
    if let Some(xdg) = xdg_data_home {
        if !xdg.is_empty() {
            return validate_linux_base_dir(xdg);
        }
    }

    let home = home.ok_or(LinuxSavePathError::MissingHome)?;
    let base = validate_linux_base_dir(home)?;
    Ok(base.join(".local").join("share"))
}

/// Leaf name of the launcher-owned folder below each XDG base directory.
const APP_DIR: &str = "oot-universal";
/// Name of the base runtime's default save folder below `XDG_DATA_HOME`.
const LEGACY_RUNTIME_DIR: &str = "relink";
/// Name of the one-time import backup folder inside the backup root.
const LEGACY_BACKUP_DIR: &str = "legacy-relink-import";
/// Sibling staging folder used to publish an import atomically.
const IMPORT_STAGING_DIR: &str = ".saves-import-staging";
/// Most nested directory levels the legacy import will follow.
const IMPORT_MAX_DEPTH: usize = 16;
/// Most directory entries the legacy import will visit.
const IMPORT_MAX_ENTRIES: usize = 20_000;
/// Most file bytes the legacy import will copy (each file is copied twice).
const IMPORT_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// State file that marks an import attempt in progress; see
/// [`LinuxSaveLayout::import_legacy_saves`].
const IMPORT_PENDING_FILE: &str = "legacy-relink-import.pending";

/// Every path the launcher owns for Linux/SteamOS save handling.
///
/// Nothing here touches the filesystem until [`LinuxSaveLayout::ensure_layout`]
/// or [`LinuxSaveLayout::import_legacy_saves`] is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSaveLayout {
    /// `$XDG_DATA_HOME/oot-universal`, the launcher-owned data folder.
    pub data_dir: PathBuf,
    /// `<data_dir>/saves`, passed to the runtime with `--user`.
    pub saves: PathBuf,
    /// `<data_dir>/save-backups`, never inside `saves`.
    pub backups: PathBuf,
    /// `$XDG_STATE_HOME/oot-universal`, home of the small state files.
    pub state_dir: PathBuf,
    /// `<state_dir>/save-session.json`.
    pub session_state: PathBuf,
    /// `<state_dir>/save.lock`.
    pub lock: PathBuf,
    /// `<state_dir>/save-relay.json`.
    pub relay_manifest: PathBuf,
    /// `<state_dir>/legacy-relink-import.json`, written once an import finished.
    pub legacy_import_marker: PathBuf,
    /// `$XDG_DATA_HOME/relink`, where the base runtime saves by default.
    pub legacy_runtime_dir: PathBuf,
}

/// Errors from creating the layout or importing the base default folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxLayoutError {
    /// The saves folder and the backup root are nested or equal.
    Overlap,
    /// The state folder lies inside the saves folder or the backup root.
    StateInsideSaves,
    /// A path that must be a plain directory or file is a symlink.
    Symlink(PathBuf),
    /// A path that must be a directory is something else.
    NotDirectory(PathBuf),
    /// A filesystem call failed.
    Io {
        path: PathBuf,
        kind: std::io::ErrorKind,
    },
    /// An import already finished once; it never runs twice.
    AlreadyImported,
    /// The base default folder does not exist.
    NoLegacyFolder,
    /// The launcher saves folder already holds files; nothing is overwritten.
    DestinationNotEmpty,
    /// The import backup folder already exists.
    BackupExists,
    /// The base default folder is deeper or larger than the import allows.
    TooLarge,
    /// The staged copy did not match the backup copy.
    VerifyFailed,
}

impl std::fmt::Display for LinuxLayoutError {
    // Formats a plain-language diagnostic for layout creation or legacy import failures.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Overlap => f.write_str("saves folder and backup root must not overlap"),
            Self::StateInsideSaves => {
                f.write_str("state folder must not lie inside the saves folder or backup root")
            }
            Self::Symlink(path) => write!(f, "{} is a symlink", path.display()),
            Self::NotDirectory(path) => write!(f, "{} is not a directory", path.display()),
            Self::Io { path, kind } => write!(f, "{}: {kind}", path.display()),
            Self::AlreadyImported => f.write_str("the base default saves were already imported"),
            Self::NoLegacyFolder => f.write_str("no base default save folder to import"),
            Self::DestinationNotEmpty => {
                f.write_str("launcher saves folder is not empty; import refused")
            }
            Self::BackupExists => f.write_str("an import backup folder already exists"),
            Self::TooLarge => f.write_str("base default save folder is too deep or too large"),
            Self::VerifyFailed => f.write_str("imported files did not match the backup"),
        }
    }
}

impl std::error::Error for LinuxLayoutError {}

/// What a finished legacy import copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyImportReport {
    /// Regular files copied into the saves folder.
    pub files: usize,
    /// Bytes copied into the saves folder.
    pub bytes: u64,
    /// Entries left out: symlinks, special files, and cache or key names.
    pub skipped: usize,
}

/// Resolve the save layout from the current process environment
/// (`XDG_DATA_HOME`, `XDG_STATE_HOME`, `HOME`).
pub fn resolve_linux_save_layout_from_env() -> Result<LinuxSaveLayout, LinuxSavePathError> {
    let data = std::env::var_os("XDG_DATA_HOME");
    let state = std::env::var_os("XDG_STATE_HOME");
    let home = std::env::var_os("HOME");
    resolve_linux_save_layout(data.as_deref(), state.as_deref(), home.as_deref())
}

/// Resolve the save layout from explicit values. An unset or empty
/// `XDG_STATE_HOME` falls back to `<home>/.local/state`; an invalid non-empty
/// value is an error, as for `XDG_DATA_HOME`.
pub fn resolve_linux_save_layout(
    xdg_data_home: Option<&OsStr>,
    xdg_state_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<LinuxSaveLayout, LinuxSavePathError> {
    let data_base = match xdg_data_home.filter(|value| !value.is_empty()) {
        Some(xdg) => validate_linux_base_dir(xdg)?,
        None => validate_linux_base_dir(home.ok_or(LinuxSavePathError::MissingHome)?)?
            .join(".local")
            .join("share"),
    };
    let state_base = match xdg_state_home.filter(|value| !value.is_empty()) {
        Some(xdg) => validate_linux_base_dir(xdg)?,
        None => validate_linux_base_dir(home.ok_or(LinuxSavePathError::MissingHome)?)?
            .join(".local")
            .join("state"),
    };
    let data_dir = data_base.join(APP_DIR);
    let state_dir = state_base.join(APP_DIR);
    Ok(LinuxSaveLayout {
        saves: data_dir.join("saves"),
        backups: data_dir.join("save-backups"),
        session_state: state_dir.join("save-session.json"),
        lock: state_dir.join("save.lock"),
        relay_manifest: state_dir.join("save-relay.json"),
        legacy_import_marker: state_dir.join("legacy-relink-import.json"),
        legacy_runtime_dir: data_base.join(LEGACY_RUNTIME_DIR),
        data_dir,
        state_dir,
    })
}

impl LinuxSaveLayout {
    /// Create the launcher folders with mode 0700 (Unix), refusing symlinks
    /// and overlapping roots. Safe to call repeatedly.
    pub fn ensure_layout(&self) -> Result<(), LinuxLayoutError> {
        if self.saves.starts_with(&self.backups) || self.backups.starts_with(&self.saves) {
            return Err(LinuxLayoutError::Overlap);
        }
        if self.state_dir.starts_with(&self.saves) || self.state_dir.starts_with(&self.backups) {
            return Err(LinuxLayoutError::StateInsideSaves);
        }
        for dir in [&self.data_dir, &self.saves, &self.backups, &self.state_dir] {
            ensure_private_dir(dir)?;
        }
        for file in [
            &self.session_state,
            &self.lock,
            &self.relay_manifest,
            &self.legacy_import_marker,
        ] {
            if let Ok(meta) = std::fs::symlink_metadata(file) {
                if meta.file_type().is_symlink() {
                    return Err(LinuxLayoutError::Symlink(file.clone()));
                }
            }
        }
        Ok(())
    }

    /// Copy the base runtime's default save folder into the launcher saves
    /// folder, once, after backing it up. Never silent: the caller must ask
    /// for it. The base folder is left untouched.
    ///
    /// Symlinks, special files and cache or key names are left out, as the
    /// save relay would refuse them. The launcher saves folder must be empty;
    /// nothing is overwritten. The base folder is first copied under
    /// `<backups>/legacy-relink-import` and again into a staging folder; both
    /// copies are checked file by file against each other before the staging
    /// folder is renamed onto the saves folder. The one-time marker is
    /// published last, by renaming a pre-written state file.
    ///
    /// A failure removes what this call created. A crash or kill leaves a
    /// pending state file; the next call either finishes the publish (the
    /// saves folder was already renamed into place) or discards the partial
    /// backup and staging folder and starts again. A backup folder without a
    /// pending state file is not ours and is never removed.
    pub fn import_legacy_saves(&self) -> Result<LegacyImportReport, LinuxLayoutError> {
        self.ensure_layout()?;
        if std::fs::symlink_metadata(&self.legacy_import_marker).is_ok() {
            return Err(LinuxLayoutError::AlreadyImported);
        }
        let backup = self.backups.join(LEGACY_BACKUP_DIR);
        let staging = self.data_dir.join(IMPORT_STAGING_DIR);
        let pending = self.state_dir.join(IMPORT_PENDING_FILE);
        if self.recover_interrupted_import(&pending, &backup, &staging)? {
            return Err(LinuxLayoutError::AlreadyImported);
        }
        match std::fs::symlink_metadata(&self.legacy_runtime_dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(LinuxLayoutError::Symlink(self.legacy_runtime_dir.clone()))
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(LinuxLayoutError::NotDirectory(
                    self.legacy_runtime_dir.clone(),
                ))
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(LinuxLayoutError::NoLegacyFolder)
            }
            Err(err) => return Err(io_error(&self.legacy_runtime_dir, &err)),
        }
        if dir_has_entries(&self.saves)? {
            return Err(LinuxLayoutError::DestinationNotEmpty);
        }
        if std::fs::symlink_metadata(&backup).is_ok() {
            return Err(LinuxLayoutError::BackupExists);
        }
        remove_tree_if_present(&staging)?;

        let mut plan = ImportPlan::default();
        plan.walk(&self.legacy_runtime_dir, Path::new(""), 0)?;

        let discard = || {
            let _ = std::fs::remove_dir_all(&staging);
            let _ = std::fs::remove_dir_all(&backup);
            let _ = std::fs::remove_file(&pending);
        };
        std::fs::write(&pending, b"").map_err(|e| io_error(&pending, &e))?;
        let report = match self.stage_import(&plan, &backup, &staging, &pending) {
            Ok(report) => report,
            Err(err) => {
                discard();
                return Err(err);
            }
        };
        if let Err(err) = std::fs::rename(&staging, &self.saves) {
            discard();
            return Err(io_error(&self.saves, &err));
        }
        // The saves folder is in place; from here the backup must stay.
        std::fs::rename(&pending, &self.legacy_import_marker)
            .map_err(|e| io_error(&self.legacy_import_marker, &e))?;
        Ok(report)
    }

    /// Copy twice, verify, and record the marker text in the pending file.
    fn stage_import(
        &self,
        plan: &ImportPlan,
        backup: &Path,
        staging: &Path,
        pending: &Path,
    ) -> Result<LegacyImportReport, LinuxLayoutError> {
        plan.copy_to(&self.legacy_runtime_dir, backup)?;
        plan.copy_to(&self.legacy_runtime_dir, staging)?;
        plan.verify(backup)?;
        plan.verify(staging)?;
        plan.verify_same(backup, staging)?;
        let report = LegacyImportReport {
            files: plan.files.len(),
            bytes: plan.bytes,
            skipped: plan.skipped,
        };
        let marker = format!(
            "{{\"files\":{},\"bytes\":{},\"skipped\":{}}}\n",
            report.files, report.bytes, report.skipped
        );
        write_atomic(pending, marker.as_bytes())?;
        Ok(report)
    }

    /// Deal with a pending state file left by an interrupted import. Returns
    /// true when the interrupted import had already put the saves folder in
    /// place and only the marker was missing (now published).
    fn recover_interrupted_import(
        &self,
        pending: &Path,
        backup: &Path,
        staging: &Path,
    ) -> Result<bool, LinuxLayoutError> {
        let meta = match std::fs::symlink_metadata(pending) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(io_error(pending, &err)),
        };
        if meta.file_type().is_symlink() {
            return Err(LinuxLayoutError::Symlink(pending.to_path_buf()));
        }
        if !meta.is_file() {
            return Err(LinuxLayoutError::Io {
                path: pending.to_path_buf(),
                kind: std::io::ErrorKind::InvalidInput,
            });
        }
        // A non-empty pending file means the copies were verified; with the
        // staging folder gone and saves populated, the rename had happened.
        let published = meta.len() > 0
            && std::fs::symlink_metadata(staging).is_err()
            && std::fs::symlink_metadata(backup).is_ok()
            && dir_has_entries(&self.saves)?;
        if published {
            std::fs::rename(pending, &self.legacy_import_marker)
                .map_err(|e| io_error(&self.legacy_import_marker, &e))?;
            return Ok(true);
        }
        remove_tree_if_present(staging)?;
        remove_tree_if_present(backup)?;
        std::fs::remove_file(pending).map_err(|e| io_error(pending, &e))?;
        Ok(false)
    }
}

/// The filtered file list of the base default folder.
#[derive(Default)]
struct ImportPlan {
    dirs: Vec<PathBuf>,
    files: Vec<(PathBuf, u64)>,
    skipped: usize,
    visited: usize,
    bytes: u64,
}

impl ImportPlan {
    /// Recursively walks `root/rel` up to `IMPORT_MAX_DEPTH`, collecting regular
    /// files and directories while skipping symlinks, special files, and
    /// relay-forbidden names, and enforcing entry-count and byte budgets.
    fn walk(&mut self, root: &Path, rel: &Path, depth: usize) -> Result<(), LinuxLayoutError> {
        if depth > IMPORT_MAX_DEPTH {
            return Err(LinuxLayoutError::TooLarge);
        }
        let dir = root.join(rel);
        for entry in std::fs::read_dir(&dir).map_err(|e| io_error(&dir, &e))? {
            let entry = entry.map_err(|e| io_error(&dir, &e))?;
            self.visited += 1;
            if self.visited > IMPORT_MAX_ENTRIES {
                return Err(LinuxLayoutError::TooLarge);
            }
            let name = entry.file_name();
            let child = rel.join(&name);
            // `entry.file_type()` does not follow symlinks, so symlinks and special files are skipped.
            let kind = entry.file_type().map_err(|e| io_error(&entry.path(), &e))?;
            if (!kind.is_dir() && !kind.is_file())
                || is_import_excluded_name(&name.to_string_lossy())
            {
                self.skipped += 1;
            } else if kind.is_dir() {
                self.dirs.push(child.clone());
                self.walk(root, &child, depth + 1)?;
            } else {
                let len = entry
                    .metadata()
                    .map_err(|e| io_error(&entry.path(), &e))?
                    .len();
                self.bytes = self.bytes.saturating_add(len);
                if self.bytes > IMPORT_MAX_BYTES {
                    return Err(LinuxLayoutError::TooLarge);
                }
                self.files.push((child, len));
            }
        }
        Ok(())
    }

    /// Creates private directories under `to` and copies and fsyncs every planned file from `from`.
    fn copy_to(&self, from: &Path, to: &Path) -> Result<(), LinuxLayoutError> {
        make_private_dir(to)?;
        for dir in &self.dirs {
            make_private_dir(&to.join(dir))?;
        }
        for (file, _) in &self.files {
            let dest = to.join(file);
            std::fs::copy(from.join(file), &dest).map_err(|e| io_error(&dest, &e))?;
            std::fs::File::open(&dest)
                .and_then(|f| f.sync_all())
                .map_err(|e| io_error(&dest, &e))?;
        }
        Ok(())
    }

    /// Checks via `symlink_metadata` that every planned file exists in `copy`
    /// as a plain regular file of the expected byte size.
    fn verify(&self, copy: &Path) -> Result<(), LinuxLayoutError> {
        for (file, size) in &self.files {
            match std::fs::symlink_metadata(copy.join(file)) {
                Ok(meta) if meta.is_file() && meta.len() == *size => {}
                _ => return Err(LinuxLayoutError::VerifyFailed),
            }
        }
        Ok(())
    }
}

impl ImportPlan {
    /// Every planned file holds the same bytes in both trees.
    fn verify_same(&self, a: &Path, b: &Path) -> Result<(), LinuxLayoutError> {
        for (file, _) in &self.files {
            if !files_equal(&a.join(file), &b.join(file))? {
                return Err(LinuxLayoutError::VerifyFailed);
            }
        }
        Ok(())
    }
}

/// Reads until `buf` is filled or EOF is reached, returning total bytes read.
fn read_full(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match std::io::Read::read(file, &mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Compares the full contents of regular files `a` and `b` in 64 KiB chunks.
fn files_equal(a: &Path, b: &Path) -> Result<bool, LinuxLayoutError> {
    let mut fa = std::fs::File::open(a).map_err(|e| io_error(a, &e))?;
    let mut fb = std::fs::File::open(b).map_err(|e| io_error(b, &e))?;
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        let na = read_full(&mut fa, &mut ba).map_err(|e| io_error(a, &e))?;
        let nb = read_full(&mut fb, &mut bb).map_err(|e| io_error(b, &e))?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

/// Write `content` to a sibling temp file, sync it, then rename over `path`.
fn write_atomic(path: &Path, content: &[u8]) -> Result<(), LinuxLayoutError> {
    let tmp = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut file, content)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| io_error(path, &e))
}

/// Returns `true` if `dir` contains at least one directory entry.
fn dir_has_entries(dir: &Path) -> Result<bool, LinuxLayoutError> {
    let mut entries = std::fs::read_dir(dir).map_err(|e| io_error(dir, &e))?;
    Ok(entries.next().is_some())
}

/// Remove a directory tree we created; a symlink there is refused.
fn remove_tree_if_present(path: &Path) -> Result<(), LinuxLayoutError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(LinuxLayoutError::Symlink(path.to_path_buf()))
        }
        Ok(_) => std::fs::remove_dir_all(path).map_err(|e| io_error(path, &e)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(path, &err)),
    }
}

/// Mirrors the save relay's refused names (`oot-saves` forbidden-name
/// classes), so the import never copies what the relay would later reject.
fn is_import_excluded_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".save-relay-")
        || lower.ends_with(".key")
        || lower.ends_with(".keys")
        || matches!(
            lower.as_str(),
            "cache"
                | "caches"
                | "shader_cache"
                | "shadercache"
                | "shader-cache"
                | "mesa_shader_cache"
                | "key"
                | "keys"
                | "prod.keys"
                | "title.keys"
                | "game_library"
                | "game_libraries"
                | "games"
                | "library"
                | "libraries"
                | "libs"
                | "rom"
                | "roms"
        )
}

/// Converts a `std::io::Error` into `LinuxLayoutError::Io` tagged with `path`.
fn io_error(path: &Path, err: &std::io::Error) -> LinuxLayoutError {
    LinuxLayoutError::Io {
        path: path.to_path_buf(),
        kind: err.kind(),
    }
}

/// Create one directory (and missing parents) with mode 0700 on Unix.
fn make_private_dir(path: &Path) -> Result<(), LinuxLayoutError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).map_err(|e| io_error(path, &e))
}

/// Make `path` an existing, non-symlink directory with mode 0700 on Unix.
fn ensure_private_dir(path: &Path) -> Result<(), LinuxLayoutError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(LinuxLayoutError::Symlink(path.into())),
        Ok(meta) if !meta.is_dir() => Err(LinuxLayoutError::NotDirectory(path.into())),
        Ok(_) => {
            #[cfg(unix)]
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .map_err(|e| io_error(path, &e))?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => make_private_dir(path),
        Err(err) => Err(io_error(path, &err)),
    }
}

/// Validates a Linux XDG or `HOME` base path: rejects empty, NUL, non-UTF-8,
/// relative, `..` traversal, and `/` root paths.
fn validate_linux_base_dir(raw: &OsStr) -> Result<PathBuf, LinuxSavePathError> {
    if raw.is_empty() {
        return Err(LinuxSavePathError::EmptyRoot);
    }
    if raw.as_encoded_bytes().contains(&0) {
        return Err(LinuxSavePathError::NulByte);
    }
    let text = raw.to_str().ok_or(LinuxSavePathError::NonUtf8)?;
    if !text.starts_with('/') {
        return Err(LinuxSavePathError::RelativeRoot);
    }
    let path = Path::new(text);
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(LinuxSavePathError::Traversal);
    }
    if path.file_name().is_none() {
        return Err(LinuxSavePathError::FilesystemRoot);
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_xdg_data_home_when_set() {
        let resolved = resolve_linux_save_root(
            Some(OsStr::new("/home/example/.var/app/org.oot/data")),
            Some(OsStr::new("/home/example")),
        )
        .unwrap();
        assert_eq!(
            resolved,
            PathBuf::from("/home/example/.var/app/org.oot/data/oot-universal/saves")
        );
    }

    #[test]
    fn falls_back_to_home_local_share_when_xdg_unset_or_empty() {
        let unset = resolve_linux_save_root(None, Some(OsStr::new("/home/example"))).unwrap();
        assert_eq!(
            unset,
            PathBuf::from("/home/example/.local/share/oot-universal/saves")
        );

        let empty_xdg =
            resolve_linux_save_root(Some(OsStr::new("")), Some(OsStr::new("/home/example")))
                .unwrap();
        assert_eq!(
            empty_xdg,
            PathBuf::from("/home/example/.local/share/oot-universal/saves")
        );
    }

    #[test]
    fn normalizes_trailing_slashes() {
        let resolved =
            resolve_linux_save_root(Some(OsStr::new("/home/example/data/")), None).unwrap();
        assert_eq!(
            resolved,
            PathBuf::from("/home/example/data/oot-universal/saves")
        );
    }

    #[test]
    fn rejects_missing_or_empty_home_when_xdg_unset() {
        assert_eq!(
            resolve_linux_save_root(None, None),
            Err(LinuxSavePathError::MissingHome)
        );
        assert_eq!(
            resolve_linux_save_root(Some(OsStr::new("")), None),
            Err(LinuxSavePathError::MissingHome)
        );
        assert_eq!(
            resolve_linux_save_root(None, Some(OsStr::new(""))),
            Err(LinuxSavePathError::EmptyRoot)
        );
    }

    #[test]
    fn rejects_relative_paths_without_falling_back_to_home() {
        for rel in ["local/share", "./data", "../data", "."] {
            assert_eq!(
                resolve_linux_save_root(Some(OsStr::new(rel)), Some(OsStr::new("/home/example"))),
                Err(LinuxSavePathError::RelativeRoot),
                "expected RelativeRoot for {rel}"
            );
            assert_eq!(
                resolve_linux_save_root(None, Some(OsStr::new(rel))),
                Err(LinuxSavePathError::RelativeRoot),
                "expected RelativeRoot for home={rel}"
            );
        }
    }

    #[test]
    fn rejects_traversal_in_xdg_or_home() {
        for bad in ["/home/example/../other", "/home/example/..", "/.."] {
            assert_eq!(
                resolve_linux_save_root(Some(OsStr::new(bad)), Some(OsStr::new("/home/example"))),
                Err(LinuxSavePathError::Traversal),
                "expected Traversal for {bad}"
            );
            assert_eq!(
                resolve_linux_save_root(None, Some(OsStr::new(bad))),
                Err(LinuxSavePathError::Traversal),
                "expected Traversal for home={bad}"
            );
        }
    }

    #[test]
    fn rejects_filesystem_root() {
        for root in ["/", "//"] {
            assert_eq!(
                resolve_linux_save_root(Some(OsStr::new(root)), Some(OsStr::new("/home/example"))),
                Err(LinuxSavePathError::FilesystemRoot)
            );
            assert_eq!(
                resolve_linux_save_root(None, Some(OsStr::new(root))),
                Err(LinuxSavePathError::FilesystemRoot)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_and_nul_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let non_utf8 = OsStr::from_bytes(b"/home/example\xff/data");
        assert_eq!(
            resolve_linux_save_root(Some(non_utf8), Some(OsStr::new("/home/example"))),
            Err(LinuxSavePathError::NonUtf8)
        );
        assert_eq!(
            resolve_linux_save_root(None, Some(non_utf8)),
            Err(LinuxSavePathError::NonUtf8)
        );

        let with_nul = OsStr::from_bytes(b"/home/example\0/data");
        assert_eq!(
            resolve_linux_save_root(Some(with_nul), Some(OsStr::new("/home/example"))),
            Err(LinuxSavePathError::NulByte)
        );
        assert_eq!(
            resolve_linux_save_root(None, Some(with_nul)),
            Err(LinuxSavePathError::NulByte)
        );
    }
}

#[cfg(all(test, unix))]
mod layout_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Fake {
        root: PathBuf,
    }

    impl Fake {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "oot-save-layout-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn layout(&self) -> LinuxSaveLayout {
            resolve_linux_save_layout(None, None, Some(self.root.as_os_str())).unwrap()
        }

        fn seed_legacy(&self, layout: &LinuxSaveLayout) {
            let legacy = &layout.legacy_runtime_dir;
            fs::create_dir_all(legacy.join("sub")).unwrap();
            fs::write(legacy.join("save.bin"), b"authored-save").unwrap();
            fs::write(legacy.join("sub/more.bin"), b"xy").unwrap();
            fs::create_dir_all(legacy.join("shader_cache")).unwrap();
            fs::write(legacy.join("shader_cache/blob"), b"c").unwrap();
            fs::write(legacy.join("prod.keys"), b"k").unwrap();
            symlink("/nonexistent", legacy.join("link")).unwrap();
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn layout_follows_xdg_with_state_fallback_to_home() {
        let layout = resolve_linux_save_layout(
            Some(OsStr::new("/data")),
            None,
            Some(OsStr::new("/home/example")),
        )
        .unwrap();
        assert_eq!(layout.saves, PathBuf::from("/data/oot-universal/saves"));
        assert_eq!(
            layout.backups,
            PathBuf::from("/data/oot-universal/save-backups")
        );
        let state = PathBuf::from("/home/example/.local/state/oot-universal");
        assert_eq!(layout.session_state, state.join("save-session.json"));
        assert_eq!(layout.lock, state.join("save.lock"));
        assert_eq!(layout.relay_manifest, state.join("save-relay.json"));
        assert_eq!(layout.legacy_runtime_dir, PathBuf::from("/data/relink"));

        let explicit =
            resolve_linux_save_layout(Some(OsStr::new("/data")), Some(OsStr::new("/state")), None)
                .unwrap();
        assert_eq!(
            explicit.lock,
            PathBuf::from("/state/oot-universal/save.lock")
        );
        let empty = resolve_linux_save_layout(
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("/home/example")),
        )
        .unwrap();
        assert_eq!(empty.state_dir, state);
        assert_eq!(
            empty.saves,
            resolve_linux_save_root(None, Some(OsStr::new("/home/example"))).unwrap()
        );
    }

    #[test]
    fn layout_rejects_bad_inputs() {
        assert_eq!(
            resolve_linux_save_layout(None, None, None),
            Err(LinuxSavePathError::MissingHome)
        );
        assert_eq!(
            resolve_linux_save_layout(Some(OsStr::new("/d")), Some(OsStr::new("rel")), None),
            Err(LinuxSavePathError::RelativeRoot)
        );
        assert_eq!(
            resolve_linux_save_layout(Some(OsStr::new("/d")), Some(OsStr::new("/a/../b")), None),
            Err(LinuxSavePathError::Traversal)
        );
    }

    #[test]
    fn leaf_names_avoid_relay_forbidden_classes() {
        let layout =
            resolve_linux_save_layout(Some(OsStr::new("/d")), Some(OsStr::new("/s")), None)
                .unwrap();
        for path in [
            &layout.saves,
            &layout.backups,
            &layout.session_state,
            &layout.lock,
            &layout.relay_manifest,
            &layout.legacy_import_marker,
        ] {
            let name = path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_ascii_lowercase();
            assert!(!name.starts_with(".save-relay-"), "{name}");
            assert!(
                !name.ends_with(".key") && !name.ends_with(".keys"),
                "{name}"
            );
            for bad in [
                "cache", "caches", "key", "keys", "games", "library", "libs", "rom", "roms",
            ] {
                assert_ne!(name, bad);
            }
        }
    }

    #[test]
    fn ensure_layout_creates_private_dirs_and_is_repeatable() {
        let fake = Fake::new();
        let layout = fake.layout();
        layout.ensure_layout().unwrap();
        layout.ensure_layout().unwrap();
        for dir in [
            &layout.data_dir,
            &layout.saves,
            &layout.backups,
            &layout.state_dir,
        ] {
            assert!(dir.is_dir(), "{}", dir.display());
            assert_eq!(mode(dir), 0o700, "{}", dir.display());
        }
        assert!(!layout.lock.exists(), "files are not created");
    }

    #[test]
    fn ensure_layout_tightens_existing_modes() {
        let fake = Fake::new();
        let layout = fake.layout();
        fs::create_dir_all(&layout.saves).unwrap();
        fs::set_permissions(&layout.saves, fs::Permissions::from_mode(0o755)).unwrap();
        layout.ensure_layout().unwrap();
        assert_eq!(mode(&layout.saves), 0o700);
    }

    #[test]
    fn ensure_layout_refuses_symlinked_dirs_and_files() {
        let fake = Fake::new();
        let elsewhere = fake.root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let layout = fake.layout();
        fs::create_dir_all(&layout.data_dir).unwrap();
        symlink(&elsewhere, &layout.saves).unwrap();
        assert_eq!(
            layout.ensure_layout(),
            Err(LinuxLayoutError::Symlink(layout.saves.clone()))
        );
        fs::remove_file(&layout.saves).unwrap();
        layout.ensure_layout().unwrap();
        symlink(elsewhere.join("x"), &layout.lock).unwrap();
        assert_eq!(
            layout.ensure_layout(),
            Err(LinuxLayoutError::Symlink(layout.lock.clone()))
        );
    }

    #[test]
    fn ensure_layout_refuses_a_file_where_a_dir_belongs() {
        let fake = Fake::new();
        let layout = fake.layout();
        fs::create_dir_all(&layout.data_dir).unwrap();
        fs::write(&layout.backups, b"x").unwrap();
        assert_eq!(
            layout.ensure_layout(),
            Err(LinuxLayoutError::NotDirectory(layout.backups.clone()))
        );
    }

    #[test]
    fn ensure_layout_refuses_overlap() {
        let fake = Fake::new();
        let mut layout = fake.layout();
        layout.backups = layout.saves.join("backups");
        assert_eq!(layout.ensure_layout(), Err(LinuxLayoutError::Overlap));
        let mut layout = fake.layout();
        layout.backups = layout.saves.clone();
        assert_eq!(layout.ensure_layout(), Err(LinuxLayoutError::Overlap));
        let mut layout = fake.layout();
        layout.state_dir = layout.saves.join("state");
        assert_eq!(
            layout.ensure_layout(),
            Err(LinuxLayoutError::StateInsideSaves)
        );
        assert!(!layout.saves.exists(), "nothing is created on refusal");
    }

    #[test]
    fn state_may_share_the_data_base() {
        let fake = Fake::new();
        let layout = resolve_linux_save_layout(
            Some(fake.root.as_os_str()),
            Some(fake.root.as_os_str()),
            None,
        )
        .unwrap();
        layout.ensure_layout().unwrap();
        assert!(layout.saves.is_dir() && layout.state_dir.is_dir());
    }

    #[test]
    fn import_backs_up_then_copies_and_marks_done() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        let report = layout.import_legacy_saves().unwrap();
        assert_eq!(
            report,
            LegacyImportReport {
                files: 2,
                bytes: 15,
                skipped: 3
            }
        );
        assert_eq!(
            fs::read(layout.saves.join("save.bin")).unwrap(),
            b"authored-save"
        );
        assert_eq!(fs::read(layout.saves.join("sub/more.bin")).unwrap(), b"xy");
        assert!(!layout.saves.join("prod.keys").exists());
        assert!(!layout.saves.join("shader_cache").exists());
        assert!(!layout.saves.join("link").exists());
        let backup = layout.backups.join(LEGACY_BACKUP_DIR);
        assert_eq!(fs::read(backup.join("save.bin")).unwrap(), b"authored-save");
        assert_eq!(fs::read(backup.join("sub/more.bin")).unwrap(), b"xy");
        assert!(layout.legacy_import_marker.is_file());
        assert!(!layout.data_dir.join(IMPORT_STAGING_DIR).exists());
        // The base folder is untouched.
        assert_eq!(
            fs::read(layout.legacy_runtime_dir.join("save.bin")).unwrap(),
            b"authored-save"
        );
        assert_eq!(mode(&layout.saves), 0o700);
    }

    #[test]
    fn import_runs_only_once() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        layout.import_legacy_saves().unwrap();
        fs::remove_file(layout.saves.join("save.bin")).unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::AlreadyImported)
        );
        assert!(!layout.saves.join("save.bin").exists());
    }

    #[test]
    fn import_refuses_when_nothing_to_import() {
        let fake = Fake::new();
        let layout = fake.layout();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::NoLegacyFolder)
        );
        assert!(!layout.legacy_import_marker.exists());
    }

    #[test]
    fn import_never_overwrites_existing_launcher_saves() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        layout.ensure_layout().unwrap();
        fs::write(layout.saves.join("mine.bin"), b"keep").unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::DestinationNotEmpty)
        );
        assert_eq!(fs::read(layout.saves.join("mine.bin")).unwrap(), b"keep");
        assert!(!layout.backups.join(LEGACY_BACKUP_DIR).exists());
        assert!(!layout.legacy_import_marker.exists());
    }

    #[test]
    fn import_refuses_a_symlinked_base_folder_and_existing_backup() {
        let fake = Fake::new();
        let layout = fake.layout();
        let real = fake.root.join("real");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(layout.legacy_runtime_dir.parent().unwrap()).unwrap();
        symlink(&real, &layout.legacy_runtime_dir).unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::Symlink(layout.legacy_runtime_dir.clone()))
        );
        fs::remove_file(&layout.legacy_runtime_dir).unwrap();
        fake.seed_legacy(&layout);
        layout.ensure_layout().unwrap();
        fs::create_dir_all(layout.backups.join(LEGACY_BACKUP_DIR)).unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::BackupExists)
        );
        assert!(!layout.legacy_import_marker.exists());
    }

    #[test]
    fn import_refuses_a_too_deep_tree() {
        let fake = Fake::new();
        let layout = fake.layout();
        let mut deep = layout.legacy_runtime_dir.clone();
        for _ in 0..=IMPORT_MAX_DEPTH {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f"), b"x").unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::TooLarge)
        );
        assert!(!layout.legacy_import_marker.exists());
        assert!(fs::read_dir(&layout.saves).unwrap().next().is_none());
    }

    #[test]
    fn import_rolls_back_everything_when_a_copy_fails() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        let locked = layout.legacy_runtime_dir.join("sub/more.bin");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&locked).is_ok() {
            // Running with privileges that ignore file modes; cannot fail a copy.
            return;
        }
        assert!(matches!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::Io { .. })
        ));
        assert!(!layout.backups.join(LEGACY_BACKUP_DIR).exists());
        assert!(!layout.data_dir.join(IMPORT_STAGING_DIR).exists());
        assert!(!layout.state_dir.join(IMPORT_PENDING_FILE).exists());
        assert!(!layout.legacy_import_marker.exists());
        assert!(fs::read_dir(&layout.saves).unwrap().next().is_none());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
        layout.import_legacy_saves().unwrap();
    }

    #[test]
    fn import_restarts_after_a_crash_during_the_copy() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        layout.ensure_layout().unwrap();
        let backup = layout.backups.join(LEGACY_BACKUP_DIR);
        let staging = layout.data_dir.join(IMPORT_STAGING_DIR);
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("save.bin"), b"part").unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(layout.state_dir.join(IMPORT_PENDING_FILE), b"").unwrap();
        let report = layout.import_legacy_saves().unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(
            fs::read(layout.saves.join("save.bin")).unwrap(),
            b"authored-save"
        );
        assert_eq!(fs::read(backup.join("save.bin")).unwrap(), b"authored-save");
        assert!(layout.legacy_import_marker.exists());
        assert!(!layout.state_dir.join(IMPORT_PENDING_FILE).exists());
    }

    #[test]
    fn import_restarts_after_a_crash_before_the_publish_rename() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        layout.ensure_layout().unwrap();
        let backup = layout.backups.join(LEGACY_BACKUP_DIR);
        let staging = layout.data_dir.join(IMPORT_STAGING_DIR);
        fs::create_dir_all(&backup).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(layout.state_dir.join(IMPORT_PENDING_FILE), b"{}\n").unwrap();
        layout.import_legacy_saves().unwrap();
        assert_eq!(fs::read(layout.saves.join("sub/more.bin")).unwrap(), b"xy");
        assert!(!staging.exists());
        assert!(layout.legacy_import_marker.exists());
    }

    #[test]
    fn import_finishes_the_marker_after_a_crash_following_the_publish_rename() {
        let fake = Fake::new();
        let layout = fake.layout();
        fake.seed_legacy(&layout);
        layout.ensure_layout().unwrap();
        fs::create_dir_all(layout.backups.join(LEGACY_BACKUP_DIR)).unwrap();
        fs::write(layout.saves.join("save.bin"), b"authored-save").unwrap();
        fs::write(layout.state_dir.join(IMPORT_PENDING_FILE), b"{}\n").unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::AlreadyImported)
        );
        assert!(layout.legacy_import_marker.exists());
        assert!(!layout.state_dir.join(IMPORT_PENDING_FILE).exists());
        assert!(layout.backups.join(LEGACY_BACKUP_DIR).exists());
        assert_eq!(
            fs::read(layout.saves.join("save.bin")).unwrap(),
            b"authored-save"
        );
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::AlreadyImported)
        );
    }

    #[test]
    fn import_refuses_a_tree_over_the_byte_budget() {
        let fake = Fake::new();
        let layout = fake.layout();
        fs::create_dir_all(&layout.legacy_runtime_dir).unwrap();
        let big = fs::File::create(layout.legacy_runtime_dir.join("big.bin")).unwrap();
        big.set_len(IMPORT_MAX_BYTES + 1).unwrap();
        assert_eq!(
            layout.import_legacy_saves(),
            Err(LinuxLayoutError::TooLarge)
        );
        assert!(!layout.backups.join(LEGACY_BACKUP_DIR).exists());
        assert!(!layout.state_dir.join(IMPORT_PENDING_FILE).exists());
        assert!(fs::read_dir(&layout.saves).unwrap().next().is_none());
    }

    #[test]
    fn verify_same_detects_a_same_size_difference() {
        let fake = Fake::new();
        let a = fake.root.join("a");
        let b = fake.root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("f"), b"abcd").unwrap();
        fs::write(b.join("f"), b"abcd").unwrap();
        let plan = ImportPlan {
            files: vec![(PathBuf::from("f"), 4)],
            ..ImportPlan::default()
        };
        plan.verify_same(&a, &b).unwrap();
        fs::write(b.join("f"), b"abce").unwrap();
        assert_eq!(
            plan.verify_same(&a, &b),
            Err(LinuxLayoutError::VerifyFailed)
        );
    }
}
