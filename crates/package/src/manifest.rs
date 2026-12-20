// SPDX-License-Identifier: GPL-3.0-only
//! Canonical `package.manifest` encoder and strict parser.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use oot_platform_support::linux_install::validate_version;

use crate::archive::{member_rule, validate_member_name};
use crate::{
    is_square_png, sha256_hex, PackageError, VerifiedMember, EMBEDDED_NOTICE, LAUNCHER_MEMBER,
    MANIFEST_MEMBER, MAX_MANIFEST_BYTES, NOTICE_MEMBER, PACKAGE_ARTIFACT_ID,
    PACKAGE_FORMAT_VERSION, R28_RENDERER_NOTE,
};

/// Parsed fields of a `package.manifest` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManifest {
    pub format_version: u32,
    pub package_id: String,
    pub app_version: String,
    pub r28_note: String,
    pub entries: BTreeMap<String, ManifestEntry>,
}

/// One pinned file record inside `package.manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub path: String,
    pub mode: u32,
    pub size: u64,
    pub sha256: String,
}

impl PackageManifest {
    /// Serializes the manifest in canonical deterministic order.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        let _ = writeln!(&mut out, "format_version={}", self.format_version);
        let _ = writeln!(&mut out, "package_id={}", self.package_id);
        let _ = writeln!(&mut out, "app_version={}", self.app_version);
        let _ = writeln!(&mut out, "r28_note={}", self.r28_note);
        let _ = writeln!(&mut out, "file_count={}", self.entries.len());
        for (idx, entry) in self.entries.values().enumerate() {
            let _ = writeln!(&mut out, "file.{idx}.path={}", entry.path);
            let _ = writeln!(&mut out, "file.{idx}.mode={:04o}", entry.mode);
            let _ = writeln!(&mut out, "file.{idx}.size={}", entry.size);
            let _ = writeln!(&mut out, "file.{idx}.sha256={}", entry.sha256);
        }
        out.into_bytes()
    }

    /// Parses and strictly validates `bytes` against format v1 rules.
    pub fn parse(bytes: &[u8]) -> Result<Self, PackageError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(PackageError::OversizedEntry {
                name: MANIFEST_MEMBER.to_owned(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| PackageError::InvalidManifest("manifest must be valid UTF-8"))?;
        if text.contains('\r') || !text.ends_with('\n') {
            return Err(PackageError::InvalidManifest(
                "manifest must use LF line endings and end with a newline",
            ));
        }
        let mut lines = text.strip_suffix('\n').unwrap_or(text).split('\n');

        let format_version = parse_kv(lines.next(), "format_version")?;
        if format_version != PACKAGE_FORMAT_VERSION.to_string() {
            return Err(PackageError::InvalidManifest("unsupported format_version"));
        }

        let package_id = parse_kv(lines.next(), "package_id")?;
        if package_id != PACKAGE_ARTIFACT_ID {
            return Err(PackageError::InvalidManifest("unexpected package_id"));
        }

        let app_version = parse_kv(lines.next(), "app_version")?;
        validate_version(app_version)?;

        let r28_note = parse_kv(lines.next(), "r28_note")?;
        if r28_note != R28_RENDERER_NOTE {
            return Err(PackageError::InvalidManifest("unexpected r28_note"));
        }

        let count_str = parse_kv(lines.next(), "file_count")?;
        let file_count = parse_canonical_decimal(count_str)
            .ok_or(PackageError::InvalidManifest("invalid file_count"))?;
        if !(2..=11).contains(&file_count) {
            return Err(PackageError::InvalidManifest(
                "file_count out of allowed range",
            ));
        }

        let mut entries = BTreeMap::new();
        let mut prev_path: Option<String> = None;
        for idx in 0..file_count {
            let path = parse_kv(lines.next(), &format!("file.{idx}.path"))?;
            if path == MANIFEST_MEMBER {
                return Err(PackageError::InvalidManifest(
                    "manifest must not list itself",
                ));
            }
            let rule = validate_member_name(path)?;
            // Enforce canonical strict lexicographical ordering to reject duplicates/reordering.
            if let Some(prev) = &prev_path {
                if path <= prev.as_str() {
                    return Err(PackageError::InvalidManifest(
                        "manifest entries must be strictly sorted and unique",
                    ));
                }
            }
            prev_path = Some(path.to_owned());

            let mode_str = parse_kv(lines.next(), &format!("file.{idx}.mode"))?;
            // Require exact 4-digit octal modes matching the member's allowlist rule.
            if mode_str.len() != 4 || !mode_str.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
                return Err(PackageError::InvalidManifest("invalid file mode format"));
            }
            let mode = u32::from_str_radix(mode_str, 8)
                .map_err(|_| PackageError::InvalidManifest("invalid file mode"))?;
            if mode != rule.mode {
                return Err(PackageError::UnexpectedMode {
                    name: path.to_owned(),
                    expected: rule.mode,
                    actual: mode,
                });
            }

            let size_str = parse_kv(lines.next(), &format!("file.{idx}.size"))?;
            let size = parse_canonical_decimal(size_str)
                .ok_or(PackageError::InvalidManifest("invalid file size"))?;
            if size > rule.max_bytes as u64 {
                return Err(PackageError::OversizedEntry {
                    name: path.to_owned(),
                    limit: rule.max_bytes,
                });
            }

            let sha256 = parse_kv(lines.next(), &format!("file.{idx}.sha256"))?;
            if sha256.len() != 64
                || !sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(PackageError::InvalidManifest("invalid sha256 hex digest"));
            }

            entries.insert(
                path.to_owned(),
                ManifestEntry {
                    path: path.to_owned(),
                    mode,
                    size,
                    sha256: sha256.to_owned(),
                },
            );
        }

        if lines.next().is_some() {
            return Err(PackageError::InvalidManifest("unexpected trailing lines"));
        }
        if !entries.contains_key(LAUNCHER_MEMBER) {
            return Err(PackageError::MissingRequiredMember(LAUNCHER_MEMBER));
        }
        if !entries.contains_key(NOTICE_MEMBER) {
            return Err(PackageError::MissingRequiredMember(NOTICE_MEMBER));
        }

        Ok(Self {
            format_version: PACKAGE_FORMAT_VERSION,
            package_id: package_id.to_owned(),
            app_version: app_version.to_owned(),
            r28_note: r28_note.to_owned(),
            entries,
        })
    }
}

/// Parses one `key=value` manifest line, rejecting missing lines or mismatched keys.
fn parse_kv<'a>(line: Option<&'a str>, expected_key: &str) -> Result<&'a str, PackageError> {
    let line = line.ok_or(PackageError::InvalidManifest("missing expected field"))?;
    let (key, value) = line
        .split_once('=')
        .ok_or(PackageError::InvalidManifest("malformed key=value line"))?;
    if key != expected_key {
        return Err(PackageError::InvalidManifest("unexpected manifest key"));
    }
    Ok(value)
}

/// Parses an unsigned decimal integer in canonical form (no leading zeros or signs).
fn parse_canonical_decimal(s: &str) -> Option<u64> {
    if s == "0" {
        return Some(0);
    }
    let first = s.as_bytes().first()?;
    if !matches!(first, b'1'..=b'9') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Cross-checks parsed manifest entries against extracted archive members (exact path set, mode,
/// byte length, SHA-256 digest, embedded NOTICE match, and square PNG IHDR dimensions).
pub(crate) fn verify_manifest_matches_members(
    manifest: &PackageManifest,
    members: &BTreeMap<String, (u32, Vec<u8>)>,
) -> Result<BTreeMap<String, VerifiedMember>, PackageError> {
    // Reject any archive member (other than the manifest itself) not pinned by the manifest.
    for path in members.keys() {
        if path != MANIFEST_MEMBER && !manifest.entries.contains_key(path) {
            return Err(PackageError::UnexpectedMember(path.clone()));
        }
    }

    let mut verified = BTreeMap::new();
    for (path, entry) in &manifest.entries {
        let (mode, bytes) = members.get(path).ok_or(PackageError::InvalidManifest(
            "manifest names absent member",
        ))?;
        if *mode != entry.mode {
            return Err(PackageError::UnexpectedMode {
                name: path.clone(),
                expected: entry.mode,
                actual: *mode,
            });
        }
        if bytes.len() as u64 != entry.size {
            return Err(PackageError::SizeMismatch {
                name: path.clone(),
                expected: entry.size,
                actual: bytes.len(),
            });
        }
        let actual_sha = sha256_hex(bytes);
        if actual_sha != entry.sha256 {
            return Err(PackageError::DigestMismatch { name: path.clone() });
        }
        if path == NOTICE_MEMBER && bytes.as_slice() != EMBEDDED_NOTICE.as_bytes() {
            return Err(PackageError::NoticeMismatch);
        }
        if let Some(rule) = member_rule(path) {
            if let Some(size) = rule.icon_size {
                if !is_square_png(bytes, size) {
                    return Err(PackageError::InvalidIcon(size));
                }
            }
        }
        verified.insert(
            path.clone(),
            VerifiedMember {
                path: path.clone(),
                mode: *mode,
                sha256: actual_sha,
                bytes: bytes.clone(),
            },
        );
    }
    if let Some((_, bin_bytes)) = members.get(crate::SAVE_RELAY_BIN_MEMBER) {
        let (_, sidecar_bytes) = members.get(crate::SAVE_RELAY_SHA256_MEMBER).ok_or(
            PackageError::MissingRequiredMember(crate::SAVE_RELAY_SHA256_MEMBER),
        )?;
        let expected_sidecar = format!("{}\n", sha256_hex(bin_bytes));
        if sidecar_bytes.as_slice() != expected_sidecar.as_bytes() {
            return Err(PackageError::DigestMismatch {
                name: crate::SAVE_RELAY_SHA256_MEMBER.to_owned(),
            });
        }
    } else if members.contains_key(crate::SAVE_RELAY_SHA256_MEMBER) {
        return Err(PackageError::MissingRequiredMember(
            crate::SAVE_RELAY_BIN_MEMBER,
        ));
    }
    Ok(verified)
}
