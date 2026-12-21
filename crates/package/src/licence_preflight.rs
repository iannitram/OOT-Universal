// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic third-party Rust crate licence collector built on
//! [`oot_platform_support::spdx_licences`] and `serde_json`.
//!
//! Writes LF-normalized (`\n`) `rust-crates.txt` and per-crate `rust/<name>-<version>/`
//! notice directories, copying upstream notice files normalized to LF or filling built-in
//! SPDX templates with email-redacted authors (`M10`).

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use oot_platform_support::spdx_licences::{
    builtin_licence_template, fill_mit_template, is_notice_filename, needed_template_ids,
    parse_cargo_tree_packages, parse_spdx_expression, strip_author_emails,
    valid_rust_target_triple,
};

/// Request parameters for collecting Rust crate notices into an output directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenceCollectRequest<'a> {
    /// Rust target triple passed to `cargo tree --target` (validated before execution).
    pub target: &'a str,
    /// Crate name prefixes belonging to this repository (excluded from third-party notices).
    pub own_prefixes: &'a [&'a str],
    /// Accepted `LicenseRef-*` prefixes that require no built-in template fallback.
    pub accepted_refs: &'a [&'a str],
}

/// Summary report returned after writing third-party Rust crate notices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenceCollectReport {
    /// Sorted list of `(crate_name, version)` pairs written into `rust-crates.txt`.
    pub crates: Vec<(String, String)>,
    /// Number of individual notice files written inside `rust/<name>-<version>/`.
    pub notice_files_written: usize,
}

/// Errors returned by [`collect_crate_licences`] and [`collect_crate_licences_with`].
///
/// [`fmt::Display`] never exposes raw host absolute paths (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicencePreflightError {
    /// The requested Rust target triple failed validation.
    InvalidTargetTriple(String),
    /// A crate name or version contained unsafe path characters (`..`, `/`, `\`).
    UnsafeCrateCoord {
        /// Crate name.
        name: String,
        /// Crate version.
        version: String,
    },
    /// `cargo metadata` JSON could not be parsed.
    InvalidMetadataJson(String),
    /// A required crate reported in `cargo tree` was missing from `cargo metadata`.
    MissingPackageMetadata {
        /// Crate name.
        name: String,
        /// Crate version.
        version: String,
    },
    /// A crate lacked both an upstream notice file and a supported SPDX template fallback.
    MissingLicenceNotice {
        /// Crate name.
        name: String,
        /// Crate version.
        version: String,
        /// Raw SPDX expression from `Cargo.toml`, if present.
        licence: String,
    },
    /// An injected or live cargo command failed.
    CommandFailed {
        /// High-level subcommand (`"metadata"` or `"tree"`).
        subcommand: &'static str,
        /// Non-path-leaking error reason.
        reason: String,
    },
    /// Filesystem read/write failure with redacted entry label.
    Io {
        /// Relative entry label.
        entry: String,
        /// OS-independent error kind string.
        kind: String,
    },
}

impl fmt::Display for LicencePreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTargetTriple(t) => write!(f, "invalid Rust target triple `{t}`"),
            Self::UnsafeCrateCoord { name, version } => {
                write!(f, "unsafe crate coordinate `{name}-{version}` rejected")
            }
            Self::InvalidMetadataJson(detail) => {
                write!(f, "invalid cargo metadata JSON: {detail}")
            }
            Self::MissingPackageMetadata { name, version } => {
                write!(f, "missing cargo metadata entry for `{name}-{version}`")
            }
            Self::MissingLicenceNotice {
                name,
                version,
                licence,
            } => write!(
                f,
                "missing licence notice or supported template for `{name}-{version}` (license `{licence}`)"
            ),
            Self::CommandFailed { subcommand, reason } => {
                write!(f, "cargo {subcommand} failed: {reason}")
            }
            Self::Io { entry, kind } => write!(f, "licence I/O error at `{entry}` ({kind})"),
        }
    }
}

impl std::error::Error for LicencePreflightError {}

/// Collects Rust crate notices by invoking `cargo metadata` and `cargo tree` in `manifest_dir`.
pub fn collect_crate_licences(
    manifest_dir: &Path,
    out_dir: &Path,
    request: &LicenceCollectRequest<'_>,
) -> Result<LicenceCollectReport, LicencePreflightError> {
    if !valid_rust_target_triple(request.target) {
        return Err(LicencePreflightError::InvalidTargetTriple(
            request.target.to_owned(),
        ));
    }
    let metadata_out = Command::new("cargo")
        .current_dir(manifest_dir)
        .args(["metadata", "--offline", "--format-version", "1"])
        .output()
        .map_err(|e| LicencePreflightError::CommandFailed {
            subcommand: "metadata",
            reason: e.kind().to_string(),
        })?;
    if !metadata_out.status.success() {
        return Err(LicencePreflightError::CommandFailed {
            subcommand: "metadata",
            reason: format!("exit status {}", metadata_out.status),
        });
    }
    let tree_out = Command::new("cargo")
        .current_dir(manifest_dir)
        .args([
            "tree",
            "--offline",
            "--prefix",
            "none",
            "--edges",
            "normal",
            "--target",
            request.target,
        ])
        .output()
        .map_err(|e| LicencePreflightError::CommandFailed {
            subcommand: "tree",
            reason: e.kind().to_string(),
        })?;
    if !tree_out.status.success() {
        return Err(LicencePreflightError::CommandFailed {
            subcommand: "tree",
            reason: format!("exit status {}", tree_out.status),
        });
    }
    let metadata_json = String::from_utf8_lossy(&metadata_out.stdout);
    let tree_text = String::from_utf8_lossy(&tree_out.stdout);
    collect_crate_licences_with(out_dir, request, &metadata_json, &tree_text)
}

/// Hermetic licence collector accepting pre-captured `cargo metadata` JSON and `cargo tree` text.
///
/// Writes deterministic LF-normalized `rust-crates.txt` and `rust/<name>-<version>/` notices
/// into `out_dir`.
pub fn collect_crate_licences_with(
    out_dir: &Path,
    request: &LicenceCollectRequest<'_>,
    metadata_json: &str,
    tree_output: &str,
) -> Result<LicenceCollectReport, LicencePreflightError> {
    if !valid_rust_target_triple(request.target) {
        return Err(LicencePreflightError::InvalidTargetTriple(
            request.target.to_owned(),
        ));
    }

    let meta: Value = serde_json::from_str(metadata_json)
        .map_err(|e| LicencePreflightError::InvalidMetadataJson(e.to_string()))?;
    let packages = meta
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| LicencePreflightError::InvalidMetadataJson("missing `packages`".into()))?;

    let tree_pkgs: BTreeSet<(String, String)> = parse_cargo_tree_packages(tree_output);
    let rust_dir = out_dir.join("rust");
    fs::create_dir_all(&rust_dir).map_err(|e| LicencePreflightError::Io {
        entry: "rust".to_owned(),
        kind: e.kind().to_string(),
    })?;

    let mut summary_lines = Vec::new();
    let mut collected = Vec::new();
    let mut notice_files_written = 0usize;

    for (name, version) in tree_pkgs {
        if request.own_prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        if !is_safe_coord(&name) || !is_safe_coord(&version) {
            return Err(LicencePreflightError::UnsafeCrateCoord { name, version });
        }

        let pkg = packages
            .iter()
            .find(|p| {
                p.get("name").and_then(Value::as_str) == Some(name.as_str())
                    && p.get("version").and_then(Value::as_str) == Some(version.as_str())
            })
            .ok_or_else(|| LicencePreflightError::MissingPackageMetadata {
                name: name.clone(),
                version: version.clone(),
            })?;

        let licence = pkg
            .get("license")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let authors: Vec<String> = pkg
            .get("authors")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(strip_author_emails)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let author_refs: Vec<&str> = authors.iter().map(String::as_str).collect();

        let crate_dir_rel = format!("rust/{name}-{version}");
        let crate_out_dir = rust_dir.join(format!("{name}-{version}"));
        fs::create_dir_all(&crate_out_dir).map_err(|e| LicencePreflightError::Io {
            entry: crate_dir_rel.clone(),
            kind: e.kind().to_string(),
        })?;

        let mut wrote_any = false;
        if let Some(manifest_path) = pkg.get("manifest_path").and_then(Value::as_str) {
            if let Some(src_dir) = Path::new(manifest_path).parent() {
                if let Ok(entries) = fs::read_dir(src_dir) {
                    let mut notice_paths: Vec<(String, PathBuf)> = Vec::new();
                    for entry in entries.flatten() {
                        let file_name = entry.file_name().to_string_lossy().into_owned();
                        if is_notice_filename(&file_name) {
                            notice_paths.push((file_name, entry.path()));
                        }
                    }
                    notice_paths.sort_by(|a, b| a.0.cmp(&b.0));
                    for (file_name, path) in notice_paths {
                        let Ok(meta_file) = fs::symlink_metadata(&path) else {
                            continue;
                        };
                        if !meta_file.is_file() || meta_file.file_type().is_symlink() {
                            continue;
                        }
                        let raw =
                            fs::read_to_string(&path).map_err(|e| LicencePreflightError::Io {
                                entry: format!("{crate_dir_rel}/{file_name}"),
                                kind: e.kind().to_string(),
                            })?;
                        let normalized = normalize_lf(&raw);
                        fs::write(crate_out_dir.join(&file_name), normalized).map_err(|e| {
                            LicencePreflightError::Io {
                                entry: format!("{crate_dir_rel}/{file_name}"),
                                kind: e.kind().to_string(),
                            }
                        })?;
                        notice_files_written += 1;
                        wrote_any = true;
                    }
                }
            }
        }

        if !wrote_any {
            let expr = parse_spdx_expression(&licence).ok_or_else(|| {
                LicencePreflightError::MissingLicenceNotice {
                    name: name.clone(),
                    version: version.clone(),
                    licence: licence.clone(),
                }
            })?;
            let needed = needed_template_ids(&expr, request.accepted_refs).ok_or_else(|| {
                LicencePreflightError::MissingLicenceNotice {
                    name: name.clone(),
                    version: version.clone(),
                    licence: licence.clone(),
                }
            })?;
            for id in needed {
                let text = if id == "MIT" {
                    fill_mit_template(&author_refs, &name)
                } else {
                    let tpl = builtin_licence_template(id).ok_or_else(|| {
                        LicencePreflightError::MissingLicenceNotice {
                            name: name.clone(),
                            version: version.clone(),
                            licence: licence.clone(),
                        }
                    })?;
                    format!("{tpl}\n")
                };
                let filename = format!("LICENSE-{id}.txt");
                fs::write(crate_out_dir.join(&filename), normalize_lf(&text)).map_err(|e| {
                    LicencePreflightError::Io {
                        entry: format!("{crate_dir_rel}/{filename}"),
                        kind: e.kind().to_string(),
                    }
                })?;
                notice_files_written += 1;
                wrote_any = true;
            }
            if !wrote_any && !needed_is_ref_only(&licence, request.accepted_refs) {
                return Err(LicencePreflightError::MissingLicenceNotice {
                    name,
                    version,
                    licence,
                });
            }
        }

        summary_lines.push(format!("{name} {version} ({licence})"));
        collected.push((name, version));
    }

    let summary_text = if summary_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", summary_lines.join("\n"))
    };
    fs::write(out_dir.join("rust-crates.txt"), summary_text).map_err(|e| {
        LicencePreflightError::Io {
            entry: "rust-crates.txt".to_owned(),
            kind: e.kind().to_string(),
        }
    })?;

    Ok(LicenceCollectReport {
        crates: collected,
        notice_files_written,
    })
}

fn needed_is_ref_only(licence: &str, accepted_refs: &[&str]) -> bool {
    parse_spdx_expression(licence)
        .and_then(|expr| needed_template_ids(&expr, accepted_refs))
        .is_some_and(|s| s.is_empty())
}

fn normalize_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn is_safe_coord(value: &str) -> bool {
    !value.is_empty()
        && !value.contains("..")
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}
