// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Fail-closed output destination guard preventing build/package outputs from landing
//! inside git repositories, game folders, data roots, synced cloud folders, or outside
//! `RUNNER_TEMP` in CI environments.
//!
//! Adapted from `iannitram/universal-libs` (`crates/universal-core/src/output_guard.rs` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc`, commits
//! `f8f06654bacefcfd5aee5bca21ff52b84f93381e` and
//! `35cd7b49b076da492128a704fe69d324754a0a3e`), ported from `iannitram/ACNH-Universal`
//! (`crates/core/src/{pack_folder,fsutil}.rs` @ `b7cc8f74405e32454a227ebd36d80239091b688a`).
//!
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Target operating system rules applied by [`OutputGuard`] for path comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputGuardOs {
    /// Linux (case-sensitive path comparison).
    Linux,
    /// Windows (case-insensitive comparison and `\\?\` / `\\?\UNC\` prefix stripping).
    Windows,
    /// macOS (case-insensitive path comparison).
    Macos,
    /// Android (case-sensitive path comparison).
    Android,
    /// Apple mobile platform (case-insensitive path comparison).
    Ios,
}

impl OutputGuardOs {
    /// Returns the [`OutputGuardOs`] matching the current compilation target.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "android") {
            Self::Android
        } else if cfg!(target_os = "ios") {
            Self::Ios
        } else {
            Self::Linux
        }
    }

    /// Returns `true` when path-component comparisons should fold ASCII case.
    #[must_use]
    pub const fn case_insensitive(self) -> bool {
        matches!(self, Self::Windows | Self::Macos | Self::Ios)
    }
}

/// Errors returned when an output destination violates [`OutputGuard`] or decoy-tree policy.
///
/// All formatted error strings redact `home` prefixes as `~` (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputGuardError {
    /// Output destination is inside a git work tree or `.git` metadata directory.
    InsideGitRepository {
        /// Redacted destination path.
        path: String,
    },
    /// Git containment could not be verified (fail-closed).
    GitCheckUnknown {
        /// Redacted destination path.
        path: String,
        /// Optional diagnostic from git invocation.
        detail: String,
    },
    /// Output destination lies inside the configured game folder.
    InsideGameFolder {
        /// Redacted destination path.
        path: String,
    },
    /// Output destination lies inside the configured application data root.
    InsideDataRoot {
        /// Redacted destination path.
        path: String,
    },
    /// Output destination lies inside a synced cloud folder.
    InsideSyncedFolder {
        /// Name of the synced folder service (for example `"Dropbox"` or `"OneDrive"`).
        service: String,
        /// Redacted destination path.
        path: String,
    },
    /// CI environment is active (`CI` or `GITHUB_ACTIONS` non-empty) without `RUNNER_TEMP`.
    CiRunnerTempMissing,
    /// CI environment is active and the destination is outside `RUNNER_TEMP`.
    CiOutsideRunnerTemp {
        /// Redacted destination path.
        path: String,
    },
    /// Expected an empty decoy directory tree, but found an unexpected file or symlink.
    NonEmptyDecoyTree {
        /// Redacted offending entry path.
        path: String,
        /// Reason the entry was rejected.
        reason: &'static str,
    },
    /// Filesystem I/O failure while inspecting or normalizing a path.
    Io {
        /// Redacted path being inspected.
        path: String,
        /// Error kind without leaking raw host path strings.
        kind: std::io::ErrorKind,
    },
}

impl fmt::Display for OutputGuardError {
    /// Formats a plain-language, `~`-redacted diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsideGitRepository { path } => {
                write!(
                    f,
                    "output destination `{path}` must not be inside a git repository"
                )
            }
            Self::GitCheckUnknown { path, detail } => {
                if detail.is_empty() {
                    write!(
                        f,
                        "could not verify whether output destination `{path}` is inside a git repository (fail-closed)"
                    )
                } else {
                    write!(
                        f,
                        "could not verify whether output destination `{path}` is inside a git repository: {detail}"
                    )
                }
            }
            Self::InsideGameFolder { path } => {
                write!(
                    f,
                    "output destination `{path}` must not be inside the game folder"
                )
            }
            Self::InsideDataRoot { path } => {
                write!(
                    f,
                    "output destination `{path}` must not be inside the data root"
                )
            }
            Self::InsideSyncedFolder { service, path } => {
                write!(
                    f,
                    "output destination `{path}` must not be inside synced cloud folder ({service})"
                )
            }
            Self::CiRunnerTempMissing => f.write_str(
                "CI environment detected without RUNNER_TEMP; refusing output destination",
            ),
            Self::CiOutsideRunnerTemp { path } => {
                write!(
                    f,
                    "CI output destination `{path}` must reside inside RUNNER_TEMP"
                )
            }
            Self::NonEmptyDecoyTree { path, reason } => {
                write!(f, "decoy tree entry `{path}` rejected: {reason}")
            }
            Self::Io { path, kind } => {
                write!(f, "output guard I/O error at `{path}`: {kind:?}")
            }
        }
    }
}

impl std::error::Error for OutputGuardError {}

/// Outcome of probing whether a directory belongs to a git repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitTree {
    /// Directory is inside a git work tree or `.git` metadata directory.
    Inside,
    /// Directory is confirmed outside any git repository.
    Outside,
    /// Git status could not be determined (treated as failure by [`OutputGuard`]).
    Unknown(String),
}

/// Callback type executing `git <args>` and returning `(success, stdout, stderr)`.
pub type GitRun<'a> = &'a mut dyn FnMut(&[&str]) -> Option<(bool, String, String)>;

/// Probes whether `existing` is inside a git work tree or `.git` directory.
///
/// Checks both `rev-parse --is-inside-work-tree` and `rev-parse --is-inside-git-dir`
/// so `.git/` metadata directories cannot bypass work-tree detection.
pub fn git_in_work_tree(existing: &Path, run: GitRun<'_>) -> GitTree {
    if has_git_metadata_component(existing) {
        return GitTree::Inside;
    }
    let folder = existing.display().to_string();
    match run(&["-C", &folder, "rev-parse", "--is-inside-work-tree"]) {
        Some((true, answer, _)) if answer.trim() == "true" => GitTree::Inside,
        Some((true, ..)) => match run(&["-C", &folder, "rev-parse", "--is-inside-git-dir"]) {
            Some((true, answer, _)) if answer.trim() == "true" => GitTree::Inside,
            Some((true, ..)) => GitTree::Outside,
            Some((false, _, error)) if error.contains("not a git repository") => GitTree::Outside,
            Some((false, _, error)) => GitTree::Unknown(error.trim().to_owned()),
            None => GitTree::Unknown(String::new()),
        },
        Some((false, _, error)) if error.contains("not a git repository") => GitTree::Outside,
        Some((false, _, error)) => GitTree::Unknown(error.trim().to_owned()),
        None => GitTree::Unknown(String::new()),
    }
}

/// Invokes the host `git` binary with stdin detached.
pub fn host_git(args: &[&str]) -> Option<(bool, String, String)> {
    let output = std::process::Command::new("git")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Walks upward from `path` until reaching the nearest existing directory.
#[must_use]
pub fn nearest_existing_dir(path: &Path) -> &Path {
    let mut existing = path;
    while !existing.is_dir() {
        match existing.parent() {
            Some(parent) => existing = parent,
            None => break,
        }
    }
    existing
}

/// Normalizes `path` against the process current working directory.
pub fn normalize_abs(path: &Path) -> std::io::Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    normalize_abs_in(path, &cwd)
}

/// Lexically resolves `.` and `..` relative to `cwd`, then canonicalizes the longest
/// existing prefix while preserving any non-existent trailing components.
pub fn normalize_abs_in(path: &Path, cwd: &Path) -> std::io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut stack = Vec::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                }
            }
            other => stack.push(other),
        }
    }
    let lexical: PathBuf = stack.iter().collect();
    let mut tail = Vec::new();
    let mut cursor = lexical.as_path();
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => break,
        }
    }
    let mut base = fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

/// Named synced cloud folder root excluded from output destinations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedFolder {
    /// Human-readable service name (e.g. `"Dropbox"`, `"OneDrive"`, `"Nextcloud"`).
    pub name: String,
    /// Root path of the synced folder.
    pub path: PathBuf,
}

/// Verifies that `root` exists (or is empty) and contains only empty directories (no files or symlinks).
pub fn require_empty_decoy_tree(root: &Path, home: Option<&Path>) -> Result<(), OutputGuardError> {
    if !root.exists() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(root).map_err(|err| OutputGuardError::Io {
        path: redact_home(root, home, OutputGuardOs::current()),
        kind: err.kind(),
    })?;
    if meta.file_type().is_symlink() {
        return Err(OutputGuardError::NonEmptyDecoyTree {
            path: redact_home(root, home, OutputGuardOs::current()),
            reason: "symlinks are not permitted in decoy trees",
        });
    }
    if !meta.file_type().is_dir() {
        return Err(OutputGuardError::NonEmptyDecoyTree {
            path: redact_home(root, home, OutputGuardOs::current()),
            reason: "expected directory, found file",
        });
    }
    let entries = fs::read_dir(root).map_err(|err| OutputGuardError::Io {
        path: redact_home(root, home, OutputGuardOs::current()),
        kind: err.kind(),
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| OutputGuardError::Io {
            path: redact_home(root, home, OutputGuardOs::current()),
            kind: err.kind(),
        })?;
        let child = entry.path();
        let child_meta = fs::symlink_metadata(&child).map_err(|err| OutputGuardError::Io {
            path: redact_home(&child, home, OutputGuardOs::current()),
            kind: err.kind(),
        })?;
        if child_meta.file_type().is_symlink() {
            return Err(OutputGuardError::NonEmptyDecoyTree {
                path: redact_home(&child, home, OutputGuardOs::current()),
                reason: "symlinks are not permitted in decoy trees",
            });
        }
        if child_meta.file_type().is_dir() {
            require_empty_decoy_tree(&child, home)?;
        } else {
            return Err(OutputGuardError::NonEmptyDecoyTree {
                path: redact_home(&child, home, OutputGuardOs::current()),
                reason: "unexpected file inside decoy tree",
            });
        }
    }
    Ok(())
}

/// Policy guard rejecting unsafe build/package output destinations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputGuard {
    os: OutputGuardOs,
    home: Option<PathBuf>,
    game_folder: Option<PathBuf>,
    data_root: Option<PathBuf>,
    synced: Vec<SyncedFolder>,
    ci: bool,
    runner_temp: Option<PathBuf>,
}

impl OutputGuard {
    /// Constructs a new [`OutputGuard`] for `os` with optional `home`, `game_folder`,
    /// `data_root`, and `synced` folders.
    #[must_use]
    pub fn new(
        os: OutputGuardOs,
        home: Option<PathBuf>,
        game_folder: Option<PathBuf>,
        data_root: Option<PathBuf>,
        synced: Vec<SyncedFolder>,
    ) -> Self {
        Self {
            os,
            home,
            game_folder,
            data_root,
            synced,
            ci: false,
            runner_temp: None,
        }
    }

    /// Builds an [`OutputGuard`] by reading environment variables through `lookup`.
    ///
    /// Inspects `HOME` / `USERPROFILE`, `OneDrive`, `ONEDRIVE`, `CI`, `GITHUB_ACTIONS`,
    /// and `RUNNER_TEMP`. Automatically registers `<home>/Dropbox` and `<home>/Nextcloud`
    /// when a home directory is present.
    #[must_use]
    pub fn from_lookup<F>(
        os: OutputGuardOs,
        game_folder: Option<PathBuf>,
        data_root: Option<PathBuf>,
        mut extra_synced: Vec<SyncedFolder>,
        lookup: F,
    ) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let nonempty = |key: &str| lookup(key).filter(|v| !v.is_empty());
        let home = nonempty("HOME")
            .or_else(|| nonempty("USERPROFILE"))
            .map(PathBuf::from);
        let mut synced = Vec::new();
        if let Some(ref h) = home {
            synced.push(SyncedFolder {
                name: "Dropbox".to_owned(),
                path: h.join("Dropbox"),
            });
            synced.push(SyncedFolder {
                name: "Nextcloud".to_owned(),
                path: h.join("Nextcloud"),
            });
        }
        for key in ["OneDrive", "ONEDRIVE"] {
            if let Some(val) = nonempty(key) {
                let candidate = PathBuf::from(val);
                if !synced.iter().any(|s| {
                    s.name == "OneDrive" && paths_equal(&s.path, &candidate, os.case_insensitive())
                }) {
                    synced.push(SyncedFolder {
                        name: "OneDrive".to_owned(),
                        path: candidate,
                    });
                }
            }
        }
        synced.append(&mut extra_synced);

        let ci = nonempty("CI").is_some() || nonempty("GITHUB_ACTIONS").is_some();
        let runner_temp = nonempty("RUNNER_TEMP").map(PathBuf::from);

        Self {
            os,
            home,
            game_folder,
            data_root,
            synced,
            ci,
            runner_temp,
        }
    }

    /// Overrides the Dropbox synced-folder location (removing any previous `"Dropbox"` entry).
    pub fn set_dropbox(&mut self, path: PathBuf) {
        self.synced.retain(|s| s.name != "Dropbox");
        self.synced.push(SyncedFolder {
            name: "Dropbox".to_owned(),
            path,
        });
    }

    /// Validates `out_path` relative to the current process working directory.
    pub fn check_out_location(
        &self,
        out_path: &Path,
        run: GitRun<'_>,
    ) -> Result<PathBuf, OutputGuardError> {
        let cwd = std::env::current_dir().map_err(|err| OutputGuardError::Io {
            path: self.redact(out_path),
            kind: err.kind(),
        })?;
        self.check_in(out_path, &cwd, run)
    }

    /// Validates `out_path` resolved against `cwd`, enforcing git, game folder, data root,
    /// synced cloud folder, and CI `RUNNER_TEMP` restrictions.
    pub fn check_in(
        &self,
        out_path: &Path,
        cwd: &Path,
        run: GitRun<'_>,
    ) -> Result<PathBuf, OutputGuardError> {
        let norm_home = self
            .home
            .as_ref()
            .map(|h| normalize_abs_in(h, cwd).unwrap_or_else(|_| h.clone()));
        let normalized = normalize_abs_in(out_path, cwd).map_err(|err| OutputGuardError::Io {
            path: redact_home(out_path, norm_home.as_deref(), self.os),
            kind: err.kind(),
        })?;
        let redacted = redact_home(&normalized, norm_home.as_deref(), self.os);
        let fold_case = self.os.case_insensitive();

        if self.ci {
            let Some(ref rt) = self.runner_temp else {
                return Err(OutputGuardError::CiRunnerTempMissing);
            };
            let norm_rt = normalize_abs_in(rt, cwd).unwrap_or_else(|_| rt.clone());
            if !is_same_or_under(&normalized, &norm_rt, fold_case) {
                return Err(OutputGuardError::CiOutsideRunnerTemp { path: redacted });
            }
        }

        if let Some(ref game) = self.game_folder {
            let norm_game = normalize_abs_in(game, cwd).unwrap_or_else(|_| game.clone());
            if is_same_or_under(&normalized, &norm_game, fold_case) {
                return Err(OutputGuardError::InsideGameFolder { path: redacted });
            }
        }

        if let Some(ref data) = self.data_root {
            let norm_data = normalize_abs_in(data, cwd).unwrap_or_else(|_| data.clone());
            if is_same_or_under(&normalized, &norm_data, fold_case) {
                return Err(OutputGuardError::InsideDataRoot { path: redacted });
            }
        }

        for folder in &self.synced {
            let norm_sync =
                normalize_abs_in(&folder.path, cwd).unwrap_or_else(|_| folder.path.clone());
            if is_same_or_under(&normalized, &norm_sync, fold_case) {
                return Err(OutputGuardError::InsideSyncedFolder {
                    service: folder.name.clone(),
                    path: redacted,
                });
            }
        }

        if has_git_metadata_component(&normalized) {
            return Err(OutputGuardError::InsideGitRepository { path: redacted });
        }

        let probe_dir = nearest_existing_dir(&normalized);
        match git_in_work_tree(probe_dir, run) {
            GitTree::Outside => Ok(normalized),
            GitTree::Inside => Err(OutputGuardError::InsideGitRepository { path: redacted }),
            GitTree::Unknown(detail) => Err(OutputGuardError::GitCheckUnknown {
                path: redacted,
                detail,
            }),
        }
    }

    fn redact(&self, path: &Path) -> String {
        redact_home(path, self.home.as_deref(), self.os)
    }
}

/// Returns `true` if any component of `path` is named `.git`.
fn has_git_metadata_component(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(seg) if seg == ".git"))
}

/// Strips Windows verbatim prefixes (`\\?\` and `\\?\UNC\`) for uniform comparison.
fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.to_owned()
    }
}

/// Splits a path into normalized string components, stripping Windows verbatim prefixes
/// and applying ASCII case folding when `fold_case` is `true`.
fn normalized_segments(path: &Path, fold_case: bool) -> Vec<String> {
    let raw = strip_verbatim_prefix(&path.to_string_lossy());
    let unified = raw.replace('\\', "/");
    let mut segs = Vec::new();
    for part in unified.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            segs.pop();
            continue;
        }
        if fold_case {
            segs.push(part.to_ascii_lowercase());
        } else {
            segs.push(part.to_owned());
        }
    }
    segs
}

/// Returns `true` if `candidate` equals or is nested inside `root`.
fn is_same_or_under(candidate: &Path, root: &Path, fold_case: bool) -> bool {
    let c = normalized_segments(candidate, fold_case);
    let r = normalized_segments(root, fold_case);
    !r.is_empty() && c.len() >= r.len() && c[..r.len()] == r[..]
}

/// Returns `true` if two paths normalize to the exact same segments.
fn paths_equal(a: &Path, b: &Path, fold_case: bool) -> bool {
    normalized_segments(a, fold_case) == normalized_segments(b, fold_case)
}

/// Returns `true` if `seg` is a bare Windows drive root such as `"c:"`.
fn is_windows_drive_root(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Redacts a leading `home` prefix as `~` for `M10` host-path hygiene.
fn redact_home(path: &Path, home: Option<&Path>, os: OutputGuardOs) -> String {
    let raw_str = strip_verbatim_prefix(&path.to_string_lossy());
    if let Some(h) = home {
        let fold = os.case_insensitive();
        let p_segs = normalized_segments(path, fold);
        let h_segs = normalized_segments(h, fold);
        let is_drive_only = h_segs.len() == 1 && is_windows_drive_root(&h_segs[0]);
        if !h_segs.is_empty()
            && !is_drive_only
            && p_segs.len() >= h_segs.len()
            && p_segs[..h_segs.len()] == h_segs[..]
        {
            let p_segs_orig = normalized_segments(path, false);
            if p_segs_orig.len() >= h_segs.len() {
                let tail = &p_segs_orig[h_segs.len()..];
                if tail.is_empty() {
                    return "~".to_owned();
                }
                return format!("~/{}", tail.join("/"));
            }
        }
    }
    crate::redact_host_paths(&raw_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "oot-output-guard-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git_outside(_args: &[&str]) -> Option<(bool, String, String)> {
        Some((
            false,
            String::new(),
            "fatal: not a git repository".to_owned(),
        ))
    }

    fn git_inside(_args: &[&str]) -> Option<(bool, String, String)> {
        Some((true, "true\n".to_owned(), String::new()))
    }

    fn git_only_git_dir(args: &[&str]) -> Option<(bool, String, String)> {
        if args.contains(&"--is-inside-work-tree") {
            Some((true, "false\n".to_owned(), String::new()))
        } else if args.contains(&"--is-inside-git-dir") {
            Some((true, "true\n".to_owned(), String::new()))
        } else {
            Some((
                false,
                String::new(),
                "fatal: not a git repository".to_owned(),
            ))
        }
    }

    fn git_missing(_args: &[&str]) -> Option<(bool, String, String)> {
        None
    }

    fn guard_with_env(
        os: OutputGuardOs,
        vars: &[(&str, &str)],
        game: Option<PathBuf>,
        data: Option<PathBuf>,
        extra: Vec<SyncedFolder>,
    ) -> OutputGuard {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        OutputGuard::from_lookup(os, game, data, extra, |k| map.get(k).cloned())
    }

    #[test]
    fn allows_plain_outside_path() {
        let guard = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/tester")],
            None,
            None,
            vec![],
        );
        let mut run = git_outside;
        let out = guard
            .check_in(Path::new("/var/builds/oot"), Path::new("/"), &mut run)
            .unwrap();
        assert_eq!(
            out,
            normalize_abs_in(Path::new("/var/builds/oot"), Path::new("/")).unwrap()
        );
    }

    #[test]
    fn rejects_git_work_tree() {
        let guard = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/tester")],
            None,
            None,
            vec![],
        );
        let mut run = git_inside;
        let err = guard
            .check_in(Path::new("/home/tester/src/out"), Path::new("/"), &mut run)
            .unwrap_err();
        assert!(matches!(err, OutputGuardError::InsideGitRepository { .. }));
        assert!(err.to_string().contains("~/src/out"));
    }

    #[test]
    fn rejects_dot_git_component_and_git_dir_flag() {
        let guard = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/tester")],
            None,
            None,
            vec![],
        );
        let mut run_outside = git_outside;
        let err = guard
            .check_in(
                Path::new("/opt/repo/.git/out"),
                Path::new("/"),
                &mut run_outside,
            )
            .unwrap_err();
        assert!(matches!(err, OutputGuardError::InsideGitRepository { .. }));

        let mut run_git_dir = git_only_git_dir;
        assert_eq!(
            git_in_work_tree(Path::new("/opt/bare"), &mut run_git_dir),
            GitTree::Inside
        );
    }

    #[test]
    fn fails_closed_when_git_unknown_or_missing() {
        let guard = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/tester")],
            None,
            None,
            vec![],
        );
        let mut run = git_missing;
        let err = guard
            .check_in(Path::new("/var/builds/oot"), Path::new("/"), &mut run)
            .unwrap_err();
        assert!(matches!(err, OutputGuardError::GitCheckUnknown { .. }));
    }

    #[test]
    fn rejects_game_folder_and_data_root() {
        let guard = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/tester")],
            Some(PathBuf::from("/home/tester/games/oot")),
            Some(PathBuf::from("/home/tester/.local/share/oot")),
            vec![],
        );
        let mut run = git_outside;
        let g_err = guard
            .check_in(
                Path::new("/home/tester/games/oot/build"),
                Path::new("/"),
                &mut run,
            )
            .unwrap_err();
        assert!(matches!(g_err, OutputGuardError::InsideGameFolder { .. }));
        assert!(g_err.to_string().contains("~/games/oot/build"));

        let d_err = guard
            .check_in(
                Path::new("/home/tester/.local/share/oot/out"),
                Path::new("/"),
                &mut run,
            )
            .unwrap_err();
        assert!(matches!(d_err, OutputGuardError::InsideDataRoot { .. }));
    }

    #[test]
    fn rejects_default_dropbox_and_custom_set_dropbox() {
        let mut guard = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/tester")],
            None,
            None,
            vec![],
        );
        let mut run = git_outside;
        let err = guard
            .check_in(
                Path::new("/home/tester/Dropbox/oot-out"),
                Path::new("/"),
                &mut run,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            OutputGuardError::InsideSyncedFolder { ref service, .. } if service == "Dropbox"
        ));

        guard.set_dropbox(PathBuf::from("/mnt/cloud/dbx"));
        assert!(guard
            .check_in(
                Path::new("/home/tester/Dropbox/oot-out"),
                Path::new("/"),
                &mut run
            )
            .is_ok());
        let err2 = guard
            .check_in(Path::new("/mnt/cloud/dbx/pkg"), Path::new("/"), &mut run)
            .unwrap_err();
        assert!(matches!(
            err2,
            OutputGuardError::InsideSyncedFolder { ref service, .. } if service == "Dropbox"
        ));
    }

    #[test]
    fn rejects_nextcloud_onedrive_and_custom_synced_folder() {
        let guard = guard_with_env(
            OutputGuardOs::Linux,
            &[
                ("HOME", "/home/tester"),
                ("OneDrive", "/home/tester/OneDriveWork"),
                ("ONEDRIVE", "/home/tester/OneDrivePersonal"),
            ],
            None,
            None,
            vec![SyncedFolder {
                name: "Syncthing".to_owned(),
                path: PathBuf::from("/mnt/sync"),
            }],
        );
        let mut run = git_outside;
        for (p, expected) in [
            ("/home/tester/Nextcloud/out", "Nextcloud"),
            ("/home/tester/OneDriveWork/out", "OneDrive"),
            ("/home/tester/OneDrivePersonal/out", "OneDrive"),
            ("/mnt/sync/out", "Syncthing"),
        ] {
            let err = guard
                .check_in(Path::new(p), Path::new("/"), &mut run)
                .unwrap_err();
            assert!(
                matches!(&err, OutputGuardError::InsideSyncedFolder { service, .. } if service == expected),
                "unexpected error for {p}: {err:?}"
            );
        }
    }

    #[test]
    fn ci_requires_runner_temp_and_containment() {
        let missing = guard_with_env(
            OutputGuardOs::Linux,
            &[("HOME", "/home/runner"), ("CI", "true")],
            None,
            None,
            vec![],
        );
        let mut run = git_outside;
        assert_eq!(
            missing
                .check_in(Path::new("/var/builds/out"), Path::new("/"), &mut run)
                .unwrap_err(),
            OutputGuardError::CiRunnerTempMissing
        );

        let present = guard_with_env(
            OutputGuardOs::Linux,
            &[
                ("HOME", "/home/runner"),
                ("GITHUB_ACTIONS", "true"),
                ("RUNNER_TEMP", "/var/ci-temp"),
            ],
            None,
            None,
            vec![],
        );
        assert!(present
            .check_in(Path::new("/var/builds/out"), Path::new("/"), &mut run)
            .is_err());
        assert!(present
            .check_in(Path::new("/var/ci-temp/out"), Path::new("/"), &mut run)
            .is_ok());
    }

    #[test]
    fn require_empty_decoy_tree_accepts_empty_dirs_and_rejects_files() {
        let dir = TempDir::new("decoy");
        let empty = dir.0.join("nested/empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(require_empty_decoy_tree(&dir.0, None).is_ok());

        let file = empty.join("stray.bin");
        fs::write(&file, b"x").unwrap();
        let err = require_empty_decoy_tree(&dir.0, None).unwrap_err();
        assert!(matches!(err, OutputGuardError::NonEmptyDecoyTree { .. }));
    }

    #[test]
    fn normalize_abs_in_resolves_dotdot_and_clamps_root() {
        let dir = TempDir::new("dotdot");
        let canon = fs::canonicalize(&dir.0).unwrap();
        let nested = dir.0.join("a").join("b");
        let norm_temp = normalize_abs_in(Path::new("../../out/./x"), &nested).unwrap();
        assert_eq!(norm_temp, canon.join("out").join("x"));

        let clamped = normalize_abs_in(
            Path::new("../../../../../oot_nonexistent_clamp_root/out/./x"),
            Path::new("/a/b"),
        )
        .unwrap();
        let direct = normalize_abs_in(
            Path::new("/oot_nonexistent_clamp_root/out/x"),
            Path::new("/"),
        )
        .unwrap();
        assert_eq!(clamped, direct);
    }

    #[test]
    fn windows_and_macos_case_fold_and_strip_verbatim_prefixes() {
        assert!(is_same_or_under(
            Path::new(r"\\?\C:\Users\Dev\DROPBOX\out"),
            Path::new(r"c:\users\dev\dropbox"),
            true
        ));
        assert!(is_same_or_under(
            Path::new(r"\\?\UNC\server\share\Dropbox\pkg"),
            Path::new(r"\\SERVER\SHARE\dropbox"),
            true
        ));
        assert!(!is_same_or_under(
            Path::new("/Users/dev/Dropbox/out"),
            Path::new("/users/dev/dropbox"),
            false
        ));
        assert!(is_same_or_under(
            Path::new("/Users/dev/Dropbox/out"),
            Path::new("/users/dev/dropbox"),
            true
        ));
        assert_eq!(
            redact_home(
                Path::new(r"\\?\C:\Users\Dev\out\pkg"),
                Some(Path::new(r"C:\Users\Dev")),
                OutputGuardOs::Windows
            ),
            "~/out/pkg"
        );
    }

    #[test]
    fn redact_home_skips_root_and_drive_root_and_resolves_dotdot() {
        assert_eq!(
            redact_home(
                Path::new("/var/builds/out"),
                Some(Path::new("/")),
                OutputGuardOs::Linux
            ),
            "/var/builds/out"
        );
        assert_eq!(
            redact_home(
                Path::new(r"C:\Builds\out"),
                Some(Path::new(r"C:\")),
                OutputGuardOs::Windows
            ),
            r"C:\Builds\out"
        );
        assert_eq!(
            redact_home(
                Path::new("/Users/Dev/other/../MyApp/out"),
                Some(Path::new("/users/dev")),
                OutputGuardOs::Macos
            ),
            "~/MyApp/out"
        );
    }

    #[test]
    fn host_git_detects_real_git_repo_when_git_installed() {
        let Some((true, _, _)) = host_git(&["--version"]) else {
            return;
        };
        let repo = TempDir::new("real-git");
        let init = host_git(&["-C", &repo.0.display().to_string(), "init", "-q"]);
        assert!(matches!(init, Some((true, _, _))));

        let guard = OutputGuard::new(OutputGuardOs::Linux, None, None, None, vec![]);
        let mut run = host_git;
        let err = guard
            .check_in(&repo.0.join("out"), Path::new("/"), &mut run)
            .unwrap_err();
        assert!(matches!(err, OutputGuardError::InsideGitRepository { .. }));
    }
}
