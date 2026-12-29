// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Package-level runtime linkage and `R28` contraband preflight verifier built on
//! [`oot_platform_support::player_assemble`].
//!
//! Inspects staged Linux (`ELF64` `DT_NEEDED` / `DT_RUNPATH` / `DT_RPATH`) or Windows
//! (`PE32` / `PE32+` import directory) player directories, classifying bundled dependencies vs
//! system allowlists, flagging missing non-system runtime libraries, and rejecting prohibited
//! `R28` game data without leaking raw host absolute paths (`M10`).

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use oot_platform_support::player_assemble::{
    check_assembly_entry, contraband_reason, elf_dynamic_dependencies, is_crt_redist_folder,
    is_linux_system_soname, is_system_dll, pe_imported_dlls, resolve_runpath_entries,
    AssembleError, AssembleOs,
};

/// Result summary returned when a staged player directory passes linkage & `R28` preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkagePreflightReport {
    /// Target OS verified (`Linux` or `Windows`).
    pub os: AssembleOs,
    /// Relative path of the verified executable inside the staging root.
    pub executable: String,
    /// Sorted unique system libraries/DLLs referenced by the executable.
    pub system_dependencies: Vec<String>,
    /// Sorted unique non-system dependencies satisfied by bundled files in the staging root.
    pub bundled_dependencies: Vec<String>,
    /// Sorted unique Visual C++ CRT redistributable directories detected (Windows only).
    pub crt_redist_folders: Vec<String>,
}

/// Errors produced by [`verify_staged_player_linkage`] and [`verify_player_binary_linkage`].
///
/// [`fmt::Display`] reports only relative paths, filenames, and error kinds (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkagePreflightError {
    /// Target OS is not handled by ELF/PE player linkage preflight (`Mac` or `Android`).
    UnsupportedOs(AssembleOs),
    /// A contraband game-data or key artifact was detected (`R28`).
    Contraband(AssembleError),
    /// The executable header could not be parsed safely as ELF64 or PE.
    InvalidBinary {
        /// Relative path label of the executable.
        executable: String,
        /// Expected binary format (`"ELF64"` or `"PE"`).
        format: &'static str,
    },
    /// One or more required non-system runtime dependencies are missing from the staged root.
    MissingDependencies {
        /// Relative path label of the executable.
        executable: String,
        /// Sorted list of missing library/DLL names.
        missing: Vec<String>,
    },
    /// Reading the staging directory or executable failed.
    Io {
        /// Relative path label where the I/O failure occurred.
        entry: String,
        /// OS-independent error kind label.
        kind: String,
    },
}

impl fmt::Display for LinkagePreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedOs(os) => write!(
                f,
                "linkage preflight is not supported for target `{}`",
                os.as_str()
            ),
            Self::Contraband(err) => write!(f, "{err}"),
            Self::InvalidBinary { executable, format } => {
                write!(f, "invalid or truncated {format} binary at `{executable}`")
            }
            Self::MissingDependencies {
                executable,
                missing,
            } => write!(
                f,
                "executable `{executable}` is missing non-system runtime dependencies: {}",
                missing.join(", ")
            ),
            Self::Io { entry, kind } => {
                write!(f, "failed to read staged entry `{entry}` ({kind})")
            }
        }
    }
}

impl std::error::Error for LinkagePreflightError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Contraband(err) => Some(err),
            _ => None,
        }
    }
}

impl From<AssembleError> for LinkagePreflightError {
    fn from(err: AssembleError) -> Self {
        Self::Contraband(err)
    }
}

/// Verifies a staged player directory containing `executable_rel` (relative to `stage_root`).
///
/// Recursively scans `stage_root` for `R28` contraband files/directories, parses the executable's
/// dynamic dependencies (`ELF64` for Linux, `PE` for Windows), and confirms every non-system
/// dependency is present inside `stage_root`.
pub fn verify_staged_player_linkage(
    os: AssembleOs,
    stage_root: &Path,
    executable_rel: &str,
) -> Result<LinkagePreflightReport, LinkagePreflightError> {
    if matches!(os, AssembleOs::Mac | AssembleOs::Android) {
        return Err(LinkagePreflightError::UnsupportedOs(os));
    }
    let rel = normalize_rel(executable_rel)?;
    let exe_path = stage_root.join(&rel);
    let exe_bytes = fs::read(&exe_path).map_err(|e| LinkagePreflightError::Io {
        entry: rel.clone(),
        kind: e.kind().to_string(),
    })?;
    check_assembly_entry(&rel, &exe_bytes)?;

    let mut staged_files = BTreeSet::new();
    let mut crt_redist_folders = BTreeSet::new();
    scan_stage_tree(
        stage_root,
        stage_root,
        &mut staged_files,
        &mut crt_redist_folders,
    )?;

    let origin_dir = exe_path.parent().unwrap_or(stage_root);
    let mut report = verify_player_binary_linkage_inner(
        os,
        &rel,
        &exe_bytes,
        stage_root,
        origin_dir,
        &staged_files,
    )?;
    report.crt_redist_folders = crt_redist_folders.into_iter().collect();
    Ok(report)
}

/// Verifies in-memory executable bytes against a set of staged relative filenames.
///
/// Useful for hermetic unit/integration tests that do not need to write full staged trees.
pub fn verify_player_binary_linkage(
    os: AssembleOs,
    executable_rel: &str,
    exe_bytes: &[u8],
    staged_files: &BTreeSet<String>,
) -> Result<LinkagePreflightReport, LinkagePreflightError> {
    if matches!(os, AssembleOs::Mac | AssembleOs::Android) {
        return Err(LinkagePreflightError::UnsupportedOs(os));
    }
    let rel = normalize_rel(executable_rel)?;
    check_assembly_entry(&rel, exe_bytes)?;
    for entry in staged_files {
        if let Some(reason) = contraband_reason(entry) {
            return Err(LinkagePreflightError::Contraband(
                AssembleError::Contraband {
                    entry: entry.clone(),
                    reason,
                },
            ));
        }
    }
    let dummy_root = Path::new("");
    let origin_dir = Path::new(&rel).parent().unwrap_or(dummy_root);
    verify_player_binary_linkage_inner(os, &rel, exe_bytes, dummy_root, origin_dir, staged_files)
}

fn verify_player_binary_linkage_inner(
    os: AssembleOs,
    rel: &str,
    exe_bytes: &[u8],
    stage_root: &Path,
    origin_dir: &Path,
    staged_files: &BTreeSet<String>,
) -> Result<LinkagePreflightReport, LinkagePreflightError> {
    let mut system_deps = BTreeSet::new();
    let mut bundled_deps = BTreeSet::new();
    let mut missing = BTreeSet::new();

    match os {
        AssembleOs::Linux => {
            let Some((needed, runpaths)) = elf_dynamic_dependencies(exe_bytes) else {
                return Err(LinkagePreflightError::InvalidBinary {
                    executable: rel.to_owned(),
                    format: "ELF64",
                });
            };
            let search_dirs = resolve_runpath_entries(&runpaths, origin_dir);
            for dep in needed {
                if is_linux_system_soname(&dep) {
                    system_deps.insert(dep);
                    continue;
                }
                let found_in_runpath = search_dirs.iter().any(|dir| {
                    let candidate = dir.join(&dep);
                    if let Ok(stripped) = candidate.strip_prefix(stage_root) {
                        let key = path_to_slash(stripped);
                        staged_files.contains(&key)
                    } else {
                        false
                    }
                });
                let found_by_name = staged_files
                    .iter()
                    .any(|f| f.rsplit('/').next().unwrap_or(f.as_str()) == dep);
                if found_in_runpath || found_by_name {
                    bundled_deps.insert(dep);
                } else {
                    missing.insert(dep);
                }
            }
        }
        AssembleOs::Windows => {
            let Some(imports) = pe_imported_dlls(exe_bytes) else {
                return Err(LinkagePreflightError::InvalidBinary {
                    executable: rel.to_owned(),
                    format: "PE",
                });
            };
            let lower_staged_names: BTreeSet<String> = staged_files
                .iter()
                .map(|f| {
                    f.rsplit('/')
                        .next()
                        .unwrap_or(f.as_str())
                        .to_ascii_lowercase()
                })
                .collect();
            for dll in imports {
                if is_system_dll(&dll) {
                    system_deps.insert(dll);
                } else if lower_staged_names.contains(&dll.to_ascii_lowercase()) {
                    bundled_deps.insert(dll);
                } else {
                    missing.insert(dll);
                }
            }
        }
        AssembleOs::Mac | AssembleOs::Android => {
            return Err(LinkagePreflightError::UnsupportedOs(os));
        }
    }

    if !missing.is_empty() {
        return Err(LinkagePreflightError::MissingDependencies {
            executable: rel.to_owned(),
            missing: missing.into_iter().collect(),
        });
    }

    Ok(LinkagePreflightReport {
        os,
        executable: rel.to_owned(),
        system_dependencies: system_deps.into_iter().collect(),
        bundled_dependencies: bundled_deps.into_iter().collect(),
        crt_redist_folders: Vec::new(),
    })
}

fn scan_stage_tree(
    root: &Path,
    dir: &Path,
    files: &mut BTreeSet<String>,
    crt_folders: &mut BTreeSet<String>,
) -> Result<(), LinkagePreflightError> {
    let entries = fs::read_dir(dir).map_err(|e| LinkagePreflightError::Io {
        entry: rel_label(root, dir),
        kind: e.kind().to_string(),
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| LinkagePreflightError::Io {
            entry: rel_label(root, dir),
            kind: e.kind().to_string(),
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| LinkagePreflightError::Io {
            entry: rel_label(root, &path),
            kind: e.kind().to_string(),
        })?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = rel_label(root, &path);
        if meta.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_crt_redist_folder(name) {
                    crt_folders.insert(rel.clone());
                }
            }
            if let Some(reason) = contraband_reason(&rel) {
                return Err(LinkagePreflightError::Contraband(
                    AssembleError::Contraband { entry: rel, reason },
                ));
            }
            scan_stage_tree(root, &path, files, crt_folders)?;
        } else if meta.is_file() {
            if let Some(reason) = contraband_reason(&rel) {
                return Err(LinkagePreflightError::Contraband(
                    AssembleError::Contraband { entry: rel, reason },
                ));
            }
            files.insert(rel);
        }
    }
    Ok(())
}

fn normalize_rel(rel: &str) -> Result<String, LinkagePreflightError> {
    let p = Path::new(rel);
    if rel.is_empty()
        || rel.contains('\\')
        || rel.contains('\0')
        || p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(LinkagePreflightError::Io {
            entry: "<executable>".to_owned(),
            kind: "invalid relative path".to_owned(),
        });
    }
    Ok(path_to_slash(p))
}

fn rel_label(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(path_to_slash)
        .unwrap_or_else(|_| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".".to_owned())
        })
}

fn path_to_slash(path: &Path) -> String {
    let buf: PathBuf = path.components().collect();
    buf.to_string_lossy().replace('\\', "/")
}
