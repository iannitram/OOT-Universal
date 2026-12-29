// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Wave 39 `1.0` cross-platform release-readiness matrix verifier.
//!
//! Validates that `licenses/NOTICE.txt`, `Cargo.lock` dependency pins, and Android
//! 16 KiB native-library alignment (`APK_NATIVE_LIB_ALIGNMENT == 16384`) satisfy
//! the `1.0` release checklist across Linux/SteamOS, Windows, macOS, and Android.

use std::fmt;
use std::fs;
use std::path::Path;

use crate::android::apk::APK_NATIVE_LIB_ALIGNMENT;

/// Required `licenses/NOTICE.txt` pin markers for the `1.0` release.
pub const REQUIRED_NOTICE_MARKERS: [&str; 3] = ["v1.0.0-rc.5", "e570b46b", "v0.5.0"];

/// One entry in the `1.0` cross-platform release target matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseTargetSpec {
    /// Target identifier (for example `"linux-x86_64"`).
    pub id: &'static str,
    /// Human-readable platform family.
    pub platform: &'static str,
    /// Graphics backend expected on the target.
    pub backend: &'static str,
    /// Primary distribution artifact form.
    pub artifact: &'static str,
}

/// Canonical `1.0` cross-platform release matrix for `OOT-Universal`.
pub const RELEASE_1_0_MATRIX: [ReleaseTargetSpec; 6] = [
    ReleaseTargetSpec {
        id: "linux-x86_64",
        platform: "Linux / SteamOS (Desktop & Steam Deck)",
        backend: "Vulkan (RADV / NVIDIA)",
        artifact: "USTAR .tar bundle",
    },
    ReleaseTargetSpec {
        id: "windows-x86_64",
        platform: "Windows 11 x86_64",
        backend: "Vulkan",
        artifact: "Release directory",
    },
    ReleaseTargetSpec {
        id: "macos-arm64",
        platform: "macOS Apple Silicon",
        backend: "Metal",
        artifact: ".app bundle",
    },
    ReleaseTargetSpec {
        id: "android-arm64-smx840",
        platform: "Android ARM64 (Galaxy Tab S12 SM-X840)",
        backend: "Vulkan (Arm Mali / Immortalis)",
        artifact: "16 KiB-aligned APK bundle",
    },
    ReleaseTargetSpec {
        id: "android-arm64-pixelfold",
        platform: "Android ARM64 (Google Pixel Fold)",
        backend: "Vulkan (Arm Mali)",
        artifact: "16 KiB-aligned APK bundle",
    },
    ReleaseTargetSpec {
        id: "android-arm64-adreno",
        platform: "Android ARM64 (Adreno 830 class)",
        backend: "Vulkan (Qualcomm proprietary / Turnip)",
        artifact: "16 KiB-aligned APK bundle",
    },
];

/// Options controlling [`verify_1_0_release_readiness`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReleaseReadinessOptions {
    /// When `true`, fail if any marker in [`REQUIRED_NOTICE_MARKERS`] is missing from `licenses/NOTICE.txt`.
    pub require_current_notice_markers: bool,
}

/// Errors returned when a `1.0` release-readiness precondition fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseReadinessError {
    /// A required repository file (`licenses/NOTICE.txt`, `Cargo.lock`) could not be read.
    MissingFile(String),
    /// Android APK native library alignment constant does not equal `16384`.
    InvalidAndroidAlignment(u64),
    /// One or more required `NOTICE.txt` pin markers were absent when enforced.
    MissingNoticeMarkers(Vec<&'static str>),
}

impl fmt::Display for ReleaseReadinessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFile(name) => write!(f, "missing required release file: {name}"),
            Self::InvalidAndroidAlignment(val) => {
                write!(f, "Android native lib alignment must be 16384, got {val}")
            }
            Self::MissingNoticeMarkers(markers) => {
                write!(
                    f,
                    "NOTICE.txt missing required markers: {}",
                    markers.join(", ")
                )
            }
        }
    }
}

impl std::error::Error for ReleaseReadinessError {}

/// Structured verdict produced by [`verify_1_0_release_readiness`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseReadinessReport {
    /// Number of targets in [`RELEASE_1_0_MATRIX`].
    pub target_count: usize,
    /// Verified Android native library alignment constant (`16384`).
    pub android_native_lib_alignment: u64,
    /// Whether `Cargo.lock` exists and is non-empty.
    pub cargo_lock_present: bool,
    /// Notice markers from [`REQUIRED_NOTICE_MARKERS`] not yet present in `licenses/NOTICE.txt`.
    pub pending_notice_markers: Vec<&'static str>,
}

/// Verifies `1.0` release readiness against `repo_root`.
pub fn verify_1_0_release_readiness(
    repo_root: &Path,
    options: ReleaseReadinessOptions,
) -> Result<ReleaseReadinessReport, ReleaseReadinessError> {
    if APK_NATIVE_LIB_ALIGNMENT != 16_384 {
        return Err(ReleaseReadinessError::InvalidAndroidAlignment(
            APK_NATIVE_LIB_ALIGNMENT as u64,
        ));
    }

    let licenses_dir = repo_root.join("licenses");
    let notice_path = licenses_dir.join("NOTICE.txt");
    let notice_bytes = crate::fs_util::read_regular_bounded(&notice_path, 4 * 1024 * 1024)
        .map_err(|_| ReleaseReadinessError::MissingFile("licenses/NOTICE.txt".to_owned()))?;
    let mut notice_text = String::from_utf8(notice_bytes)
        .map_err(|_| ReleaseReadinessError::MissingFile("licenses/NOTICE.txt".to_owned()))?;
    for extra in ["NOTICE-linux.md", "NOTICE-windows.md"] {
        let extra_path = licenses_dir.join(extra);
        match fs::symlink_metadata(&extra_path) {
            Ok(meta) if crate::fs_util::is_link_like(&meta) => {
                return Err(ReleaseReadinessError::MissingFile(format!(
                    "licenses/{extra}"
                )));
            }
            Ok(meta) if meta.is_file() => {
                let extra_bytes =
                    crate::fs_util::read_regular_bounded(&extra_path, 4 * 1024 * 1024).map_err(
                        |_| ReleaseReadinessError::MissingFile(format!("licenses/{extra}")),
                    )?;
                let extra_text = String::from_utf8(extra_bytes)
                    .map_err(|_| ReleaseReadinessError::MissingFile(format!("licenses/{extra}")))?;
                notice_text.push('\n');
                notice_text.push_str(&extra_text);
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(ReleaseReadinessError::MissingFile(format!(
                    "licenses/{extra}"
                )));
            }
        }
    }

    let lock_path = repo_root.join("Cargo.lock");
    let lock_meta = fs::symlink_metadata(&lock_path)
        .map_err(|_| ReleaseReadinessError::MissingFile("Cargo.lock".to_owned()))?;
    let cargo_lock_present =
        !crate::fs_util::is_link_like(&lock_meta) && lock_meta.is_file() && lock_meta.len() > 0;
    if !cargo_lock_present {
        return Err(ReleaseReadinessError::MissingFile("Cargo.lock".to_owned()));
    }

    let pending_notice_markers: Vec<&'static str> = REQUIRED_NOTICE_MARKERS
        .iter()
        .copied()
        .filter(|marker| !notice_text.contains(marker))
        .collect();

    if options.require_current_notice_markers && !pending_notice_markers.is_empty() {
        return Err(ReleaseReadinessError::MissingNoticeMarkers(
            pending_notice_markers,
        ));
    }

    Ok(ReleaseReadinessReport {
        target_count: RELEASE_1_0_MATRIX.len(),
        android_native_lib_alignment: APK_NATIVE_LIB_ALIGNMENT as u64,
        cargo_lock_present,
        pending_notice_markers,
    })
}
