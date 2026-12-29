// SPDX-License-Identifier: GPL-3.0-only
//! Pure-Rust macOS `.app` bundle Mach-O linkage closure, `Info.plist`, and
//! MoltenVK ICD preflight verifier.
//!
//! Composes [`oot_platform_support::macos_mach`],
//! [`oot_platform_support::macos_app_bundle`], and
//! [`oot_platform_support::no_game_data`] so release pipelines and local
//! packagers fail closed on non-`arm64` slices, fat binaries, unrewritten
//! Homebrew/external dylib links, missing bundled frameworks, unfilled
//! `Info.plist` placeholders, or prohibited game data (`R28`) without leaking
//! host absolute paths (`M10`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;

use oot_platform_support::macos_app_bundle::{
    fill_info_plist, framework_file, is_system_link, moltenvk_icd, AppLayout, InfoPlist,
    INFO_PLIST_TEMPLATE, MOLTENVK_API_VERSION, VULKAN,
};
use oot_platform_support::macos_mach::{mach_links, MachError};
use oot_platform_support::no_game_data::{
    scan_bytes_for_game_data, scan_filename_for_game_data, ContrabandKind,
};

/// Bundle-relative summary produced when a macOS `.app` Mach-O closure passes verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosBundleLinkageReport {
    /// Bundle-relative paths of every verified thin 64-bit `arm64` Mach-O binary.
    pub verified_binaries: Vec<String>,
    /// Sorted unique macOS system dylib/framework links referenced by the closure.
    pub system_links: Vec<String>,
    /// Sorted unique bundled framework filenames referenced via `@executable_path/../Frameworks/`.
    pub bundled_frameworks: Vec<String>,
}

/// Rendered `Info.plist` and `MoltenVK_icd.json` payloads ready to write into a `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedMacosMetadata {
    /// Rendered XML `Contents/Info.plist`.
    pub info_plist: String,
    /// Rendered `Contents/Resources/MoltenVK_icd.json`.
    pub moltenvk_icd: String,
}

/// Error returned when a macOS `.app` bundle preflight check fails.
///
/// All paths and file labels are bundle-relative (using `/`) so host absolute
/// paths are never leaked into diagnostics (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosBundlePreflightError {
    /// A Mach-O file could not be parsed or failed the thin `arm64`-only check.
    InvalidMachO(MachError),
    /// A binary links to a path that is neither a macOS system prefix nor
    /// `@executable_path/../Frameworks/<file>`.
    UnexpectedDylibLink {
        /// Bundle-relative path of the referencing binary.
        file: String,
        /// Rejected load-command install name.
        link: String,
    },
    /// A binary references `@executable_path/../Frameworks/<file>`, or a required
    /// Vulkan library is absent from the bundle's `Contents/Frameworks/` map.
    MissingBundledFramework {
        /// Bundle-relative path of the referencing binary or bundle requirement.
        file: String,
        /// Missing framework filename.
        framework: String,
    },
    /// A required bundle entry (such as an executable) is missing.
    MissingBundleEntry {
        /// Bundle-relative path of the missing entry.
        relative_path: String,
    },
    /// Reading a staged `.app` directory or file failed.
    IoError {
        /// Bundle-relative path where the I/O error occurred.
        relative_path: String,
        /// Non-path-leaking error description.
        detail: String,
    },
    /// `Info.plist` rendering failed (empty required field or unfilled `@PLACEHOLDER@`).
    InfoPlistInvalid(String),
    /// Prohibited game data, ROM, firmware, or key file was detected (`R28`).
    ForbiddenGameData {
        /// Bundle-relative path of the offending file.
        relative_path: String,
        /// Matched contraband rule.
        kind: ContrabandKind,
    },
}

impl fmt::Display for MacosBundlePreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMachO(err) => write!(f, "{err}"),
            Self::UnexpectedDylibLink { file, link } => {
                write!(f, "{file} links to unexpected library `{link}`")
            }
            Self::MissingBundledFramework { file, framework } => {
                write!(f, "{file} requires missing bundled framework `{framework}`")
            }
            Self::MissingBundleEntry { relative_path } => {
                write!(f, "missing required bundle entry `{relative_path}`")
            }
            Self::IoError {
                relative_path,
                detail,
            } => write!(f, "failed to read bundle entry `{relative_path}`: {detail}"),
            Self::InfoPlistInvalid(msg) => write!(f, "{msg}"),
            Self::ForbiddenGameData {
                relative_path,
                kind,
            } => write!(
                f,
                "forbidden game data detected at `{relative_path}` ({kind:?})"
            ),
        }
    }
}

impl std::error::Error for MacosBundlePreflightError {}

/// Checks that `relative_path` and `bytes` contain no prohibited game data (`R28`).
fn check_game_data(relative_path: &str, bytes: &[u8]) -> Result<(), MacosBundlePreflightError> {
    let filename = relative_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(relative_path);
    if let Some(kind) = scan_filename_for_game_data(filename) {
        return Err(MacosBundlePreflightError::ForbiddenGameData {
            relative_path: relative_path.to_owned(),
            kind,
        });
    }
    if let Some(kind) = scan_bytes_for_game_data(bytes) {
        return Err(MacosBundlePreflightError::ForbiddenGameData {
            relative_path: relative_path.to_owned(),
            kind,
        });
    }
    Ok(())
}

/// Verifies the Mach-O `arm64` header and dylib linkage closure of in-memory
/// bundle executables and `Contents/Frameworks/` dylibs.
///
/// Every entry in `executables` and `frameworks` is checked for:
/// 1. Prohibited game data filenames and magic headers (`R28`).
/// 2. Thin 64-bit little-endian `arm64` Mach-O format (no `x86_64`, no fat binaries).
/// 3. Every linked dylib is either a macOS system prefix (`/usr/lib/`, `/System/`)
///    or `@executable_path/../Frameworks/<file>` where `<file>` exists in `frameworks`.
/// 4. Required Vulkan libraries (`libvulkan.1.dylib` and `libMoltenVK.dylib`) are
///    present in `frameworks`.
pub fn verify_macos_bundle_mach_closure(
    executables: &BTreeMap<String, Vec<u8>>,
    frameworks: &BTreeMap<String, Vec<u8>>,
) -> Result<MacosBundleLinkageReport, MacosBundlePreflightError> {
    if executables.is_empty() {
        return Err(MacosBundlePreflightError::MissingBundleEntry {
            relative_path: "Contents/MacOS".to_owned(),
        });
    }
    for (_, required_fw) in VULKAN {
        if !frameworks.contains_key(required_fw) {
            return Err(MacosBundlePreflightError::MissingBundledFramework {
                file: "Contents/Frameworks".to_owned(),
                framework: required_fw.to_owned(),
            });
        }
    }

    let mut verified_binaries = Vec::new();
    let mut system_links = BTreeSet::new();
    let mut bundled_frameworks = BTreeSet::new();

    for (exe_name, bytes) in executables {
        let rel = format!("Contents/MacOS/{exe_name}");
        verify_one_binary(
            &rel,
            bytes,
            frameworks,
            &mut system_links,
            &mut bundled_frameworks,
        )?;
        verified_binaries.push(rel);
    }
    for (fw_name, bytes) in frameworks {
        let rel = format!("Contents/Frameworks/{fw_name}");
        verify_one_binary(
            &rel,
            bytes,
            frameworks,
            &mut system_links,
            &mut bundled_frameworks,
        )?;
        verified_binaries.push(rel);
    }

    Ok(MacosBundleLinkageReport {
        verified_binaries,
        system_links: system_links.into_iter().collect(),
        bundled_frameworks: bundled_frameworks.into_iter().collect(),
    })
}

fn verify_one_binary(
    relative_path: &str,
    bytes: &[u8],
    frameworks: &BTreeMap<String, Vec<u8>>,
    system_links: &mut BTreeSet<String>,
    bundled_frameworks: &mut BTreeSet<String>,
) -> Result<(), MacosBundlePreflightError> {
    check_game_data(relative_path, bytes)?;
    let links =
        mach_links(relative_path, bytes).map_err(MacosBundlePreflightError::InvalidMachO)?;
    for link in links {
        if is_system_link(&link) {
            system_links.insert(link);
        } else if let Some(fw) = framework_file(&link) {
            if !frameworks.contains_key(fw) {
                return Err(MacosBundlePreflightError::MissingBundledFramework {
                    file: relative_path.to_owned(),
                    framework: fw.to_owned(),
                });
            }
            bundled_frameworks.insert(fw.to_owned());
        } else {
            return Err(MacosBundlePreflightError::UnexpectedDylibLink {
                file: relative_path.to_owned(),
                link,
            });
        }
    }
    Ok(())
}

/// Renders and validates `Contents/Info.plist` and `Contents/Resources/MoltenVK_icd.json`.
///
/// Pass `template: None` to use [`INFO_PLIST_TEMPLATE`], and `api_version: None`
/// to use [`MOLTENVK_API_VERSION`].
pub fn render_verified_macos_plist_and_icd(
    template: Option<&str>,
    values: &InfoPlist<'_>,
    api_version: Option<&str>,
) -> Result<RenderedMacosMetadata, MacosBundlePreflightError> {
    let tpl = template.unwrap_or(INFO_PLIST_TEMPLATE);
    let info_plist =
        fill_info_plist(tpl, values).map_err(MacosBundlePreflightError::InfoPlistInvalid)?;
    let api = api_version.unwrap_or(MOLTENVK_API_VERSION);
    let icd = moltenvk_icd(api);
    Ok(RenderedMacosMetadata {
        info_plist,
        moltenvk_icd: icd,
    })
}

/// Reads a staged `<Name>.app` directory using [`AppLayout::of`] and verifies
/// its Mach-O `arm64` linkage closure.
///
/// Errors contain only bundle-relative paths (`M10`).
pub fn verify_staged_macos_app_bundle(
    app_dir: &Path,
) -> Result<MacosBundleLinkageReport, MacosBundlePreflightError> {
    let layout = AppLayout::of(app_dir);
    let executables = read_dir_files(&layout.macos, "Contents/MacOS")?;
    let frameworks = read_dir_files(&layout.frameworks, "Contents/Frameworks")?;
    verify_macos_bundle_mach_closure(&executables, &frameworks)
}

fn read_dir_files(
    dir: &Path,
    rel_prefix: &str,
) -> Result<BTreeMap<String, Vec<u8>>, MacosBundlePreflightError> {
    let mut files = BTreeMap::new();
    let entries = fs::read_dir(dir).map_err(|err| MacosBundlePreflightError::IoError {
        relative_path: rel_prefix.to_owned(),
        detail: err.kind().to_string(),
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| MacosBundlePreflightError::IoError {
            relative_path: rel_prefix.to_owned(),
            detail: err.kind().to_string(),
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{rel_prefix}/{name}");
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|err| MacosBundlePreflightError::IoError {
                relative_path: rel.clone(),
                detail: err.kind().to_string(),
            })?;
        if crate::fs_util::is_link_like(&meta) {
            return Err(MacosBundlePreflightError::IoError {
                relative_path: rel,
                detail: "symlink or reparse point refused".to_owned(),
            });
        }
        if !meta.is_file() {
            continue;
        }
        let bytes =
            crate::fs_util::read_regular_bounded(&path, 256 * 1024 * 1024).map_err(|err| {
                MacosBundlePreflightError::IoError {
                    relative_path: rel,
                    detail: err.kind().to_string(),
                }
            })?;
        files.insert(name, bytes);
    }
    Ok(files)
}
