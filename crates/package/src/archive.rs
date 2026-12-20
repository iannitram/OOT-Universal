// SPDX-License-Identifier: GPL-3.0-only
//! Deterministic USTAR builder and strict non-executing verifier.

use std::collections::BTreeMap;
use std::path::Path;

use oot_platform_support::linux_install::{validate_version, ICON_SIZES};
use oot_platform_support::no_game_data::{scan_bytes_for_game_data, ContrabandKind};

use crate::fs_util::{is_safe_relative_ascii_path, read_regular_bounded, write_atomic_regular};
use crate::manifest::{verify_manifest_matches_members, ManifestEntry, PackageManifest};
use crate::{
    icon_member_path, is_square_png, sha256_hex, PackageError, PackageInput, VerifiedPackage,
    EMBEDDED_NOTICE, INSTALL_BIN_MEMBER, LAUNCHER_MEMBER, LAUNCHER_UI_BIN_MEMBER, MANIFEST_MEMBER,
    MAX_ARCHIVE_BYTES, MAX_HELPER_BIN_BYTES, MAX_ICON_BYTES, MAX_LAUNCHER_BYTES,
    MAX_MANIFEST_BYTES, MAX_NOTICE_BYTES, NOTICE_MEMBER, PACKAGE_ARTIFACT_ID,
    PACKAGE_FORMAT_VERSION, R28_RENDERER_NOTE, SAVE_RELAY_BIN_MEMBER, SAVE_RELAY_SHA256_MEMBER,
    STEAM_BIN_MEMBER,
};

const BLOCK: usize = 512;

/// Expected file mode, byte limit, and optional PNG size for an allowed archive member.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MemberRule {
    pub mode: u32,
    pub max_bytes: usize,
    pub icon_size: Option<u32>,
}

/// Looks up the strict allowlist rule (mode, size cap, PNG check) for `path`, if permitted.
pub(crate) fn member_rule(path: &str) -> Option<MemberRule> {
    match path {
        MANIFEST_MEMBER => Some(MemberRule {
            mode: 0o644,
            max_bytes: MAX_MANIFEST_BYTES,
            icon_size: None,
        }),
        NOTICE_MEMBER => Some(MemberRule {
            mode: 0o644,
            max_bytes: MAX_NOTICE_BYTES,
            icon_size: None,
        }),
        LAUNCHER_MEMBER | LAUNCHER_UI_BIN_MEMBER => Some(MemberRule {
            mode: 0o755,
            max_bytes: MAX_LAUNCHER_BYTES,
            icon_size: None,
        }),
        STEAM_BIN_MEMBER | INSTALL_BIN_MEMBER | SAVE_RELAY_BIN_MEMBER => Some(MemberRule {
            mode: 0o755,
            max_bytes: MAX_HELPER_BIN_BYTES,
            icon_size: None,
        }),
        SAVE_RELAY_SHA256_MEMBER => Some(MemberRule {
            mode: 0o644,
            max_bytes: 65,
            icon_size: None,
        }),
        _ => {
            for size in ICON_SIZES {
                if path == icon_member_path(size) {
                    return Some(MemberRule {
                        mode: 0o644,
                        max_bytes: MAX_ICON_BYTES,
                        icon_size: Some(size),
                    });
                }
            }
            None
        }
    }
}

/// Validates that `name` is a safe relative ASCII path, is not a forbidden prebuilt
/// `relink_vk.so` (provisional R28), and matches the package member allowlist.
pub(crate) fn validate_member_name(name: &str) -> Result<MemberRule, PackageError> {
    if !is_safe_relative_ascii_path(name) {
        return Err(PackageError::PathTraversal(name.to_owned()));
    }
    let file_name = name.rsplit('/').next().unwrap_or(name);
    // R28 guard: reject any prebuilt Vulkan relinker regardless of directory or ASCII case.
    if file_name.eq_ignore_ascii_case("relink_vk.so") {
        return Err(PackageError::ForbiddenPrebuiltRenderer(name.to_owned()));
    }
    member_rule(name).ok_or_else(|| PackageError::UnexpectedMember(name.to_owned()))
}

/// Ensures a binary payload is non-empty and within its per-member `limit`.
fn check_payload_bounds(
    name: &'static str,
    bytes: &[u8],
    limit: usize,
) -> Result<(), PackageError> {
    if bytes.is_empty() {
        return Err(PackageError::EmptyPayload(name));
    }
    if bytes.len() > limit {
        return Err(PackageError::OversizedEntry {
            name: name.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Builds a deterministic, sorted USTAR archive containing `package.manifest` followed by
/// validated payload members and a two-block zero trailer.
pub(crate) fn build_package_bytes(input: &PackageInput) -> Result<Vec<u8>, PackageError> {
    validate_version(&input.version)?;
    check_payload_bounds(LAUNCHER_MEMBER, &input.launcher, MAX_LAUNCHER_BYTES)?;

    // `BTreeMap` fixes payload ordering by member path so archive bytes are deterministic.
    let mut payload: BTreeMap<String, (u32, Vec<u8>)> = BTreeMap::new();
    payload.insert(LAUNCHER_MEMBER.to_owned(), (0o755, input.launcher.clone()));
    payload.insert(
        NOTICE_MEMBER.to_owned(),
        (0o644, EMBEDDED_NOTICE.as_bytes().to_vec()),
    );

    if let Some(launcher_ui_bin) = &input.launcher_ui_bin {
        check_payload_bounds(LAUNCHER_UI_BIN_MEMBER, launcher_ui_bin, MAX_LAUNCHER_BYTES)?;
        payload.insert(
            LAUNCHER_UI_BIN_MEMBER.to_owned(),
            (0o755, launcher_ui_bin.clone()),
        );
    }
    if let Some(steam_bin) = &input.steam_bin {
        check_payload_bounds(STEAM_BIN_MEMBER, steam_bin, MAX_HELPER_BIN_BYTES)?;
        payload.insert(STEAM_BIN_MEMBER.to_owned(), (0o755, steam_bin.clone()));
    }
    if let Some(install_bin) = &input.install_bin {
        check_payload_bounds(INSTALL_BIN_MEMBER, install_bin, MAX_HELPER_BIN_BYTES)?;
        payload.insert(INSTALL_BIN_MEMBER.to_owned(), (0o755, install_bin.clone()));
    }
    if let Some(save_relay_bin) = &input.save_relay_bin {
        check_payload_bounds(SAVE_RELAY_BIN_MEMBER, save_relay_bin, MAX_HELPER_BIN_BYTES)?;
        let sidecar = format!("{}\n", sha256_hex(save_relay_bin)).into_bytes();
        payload.insert(
            SAVE_RELAY_BIN_MEMBER.to_owned(),
            (0o755, save_relay_bin.clone()),
        );
        payload.insert(SAVE_RELAY_SHA256_MEMBER.to_owned(), (0o644, sidecar));
    }

    let mut seen_icons = Vec::new();
    for (size, bytes) in &input.icons {
        if !ICON_SIZES.contains(size) || !is_square_png(bytes, *size) {
            return Err(PackageError::InvalidIcon(*size));
        }
        if seen_icons.contains(size) {
            return Err(PackageError::DuplicateIcon(*size));
        }
        let path = icon_member_path(*size);
        if bytes.len() > MAX_ICON_BYTES {
            return Err(PackageError::OversizedEntry {
                name: path,
                limit: MAX_ICON_BYTES,
            });
        }
        seen_icons.push(*size);
        payload.insert(path, (0o644, bytes.clone()));
    }

    let mut entries = BTreeMap::new();
    for (path, (mode, bytes)) in &payload {
        entries.insert(
            path.clone(),
            ManifestEntry {
                path: path.clone(),
                mode: *mode,
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            },
        );
    }

    let manifest = PackageManifest {
        format_version: PACKAGE_FORMAT_VERSION,
        package_id: PACKAGE_ARTIFACT_ID.to_owned(),
        app_version: input.version.clone(),
        r28_note: R28_RENDERER_NOTE.to_owned(),
        entries,
    };
    let manifest_bytes = manifest.encode();
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(PackageError::OversizedEntry {
            name: MANIFEST_MEMBER.to_owned(),
            limit: MAX_MANIFEST_BYTES,
        });
    }

    // Account for the 2-block (1024-byte) USTAR EOF trailer plus each member's header and padded body.
    let mut total_size = 2 * BLOCK;
    total_size = total_size
        .checked_add(BLOCK + padded_len(manifest_bytes.len()))
        .ok_or(PackageError::ArchiveTooLarge {
            limit: MAX_ARCHIVE_BYTES,
        })?;
    for (_, bytes) in payload.values() {
        total_size = total_size
            .checked_add(BLOCK + padded_len(bytes.len()))
            .ok_or(PackageError::ArchiveTooLarge {
                limit: MAX_ARCHIVE_BYTES,
            })?;
    }
    if total_size > MAX_ARCHIVE_BYTES {
        return Err(PackageError::ArchiveTooLarge {
            limit: MAX_ARCHIVE_BYTES,
        });
    }

    // Emit `package.manifest` first, then sorted payloads, then the two zero-filled EOF blocks.
    let mut out = Vec::with_capacity(total_size);
    append_ustar_member(&mut out, MANIFEST_MEMBER, 0o644, &manifest_bytes)?;
    for (path, (mode, bytes)) in &payload {
        append_ustar_member(&mut out, path, *mode, bytes)?;
    }
    out.resize(out.len() + 2 * BLOCK, 0);
    Ok(out)
}

/// Builds, self-verifies, and atomically writes a package archive to `output`.
pub(crate) fn write_package_file(
    input: &PackageInput,
    output: &Path,
) -> Result<VerifiedPackage, PackageError> {
    let bytes = build_package_bytes(input)?;
    // Re-run the strict verifier on the generated bytes before writing to disk.
    let verified = verify_package_bytes(&bytes)?;
    write_atomic_regular(output, &bytes, 0o644)?;
    Ok(verified)
}

/// Strictly parses and verifies an in-memory USTAR package archive without executing any member.
pub(crate) fn verify_package_bytes(data: &[u8]) -> Result<VerifiedPackage, PackageError> {
    if data.len() > MAX_ARCHIVE_BYTES {
        return Err(PackageError::ArchiveTooLarge {
            limit: MAX_ARCHIVE_BYTES,
        });
    }
    // Minimum valid archive: manifest header + manifest block + 2 EOF zero blocks = 4 * 512 bytes.
    if data.len() < 4 * BLOCK || !data.len().is_multiple_of(BLOCK) {
        return Err(PackageError::InvalidTar(
            "archive has an invalid or truncated tar length",
        ));
    }

    let mut raw_members: BTreeMap<String, (u32, Vec<u8>)> = BTreeMap::new();
    let mut offset = 0usize;
    let mut prev_payload_name: Option<String> = None;

    while offset + 2 * BLOCK <= data.len() {
        // An all-zero 512-byte header marks the start of the two-block USTAR trailer.
        if data[offset..offset + BLOCK].iter().all(|&b| b == 0) {
            break;
        }
        let (name, mode, payload, next_offset) = parse_ustar_member(data, offset)?;
        if raw_members.contains_key(&name) {
            return Err(PackageError::DuplicateMember(name));
        }
        // Require `package.manifest` at index 0 and strict ascending order for all other members.
        if raw_members.is_empty() {
            if name != MANIFEST_MEMBER {
                return Err(PackageError::InvalidTar(
                    "first archive member must be package.manifest",
                ));
            }
        } else if name == MANIFEST_MEMBER {
            return Err(PackageError::InvalidTar(
                "package.manifest must appear first",
            ));
        } else {
            if let Some(prev) = &prev_payload_name {
                if name.as_str() <= prev.as_str() {
                    return Err(PackageError::InvalidTar(
                        "payload members must be in canonical sorted order",
                    ));
                }
            }
            prev_payload_name = Some(name.clone());
        }
        if let Some(kind) = scan_bytes_for_game_data(&payload) {
            let rule = match kind {
                ContrabandKind::ForbiddenFilename(r)
                | ContrabandKind::ForbiddenExtension(r)
                | ContrabandKind::ForbiddenMagic(r) => r,
            };
            return Err(PackageError::ForbiddenGameData { name, rule });
        }
        raw_members.insert(name, (mode, payload));
        offset = next_offset;
    }

    if offset + 2 * BLOCK != data.len() || !data[offset..].iter().all(|&b| b == 0) {
        return Err(PackageError::InvalidTar(
            "archive must end with exactly two zero blocks",
        ));
    }

    let (_, manifest_bytes) = raw_members
        .get(MANIFEST_MEMBER)
        .ok_or(PackageError::MissingRequiredMember(MANIFEST_MEMBER))?
        .clone();
    if !raw_members.contains_key(LAUNCHER_MEMBER) {
        return Err(PackageError::MissingRequiredMember(LAUNCHER_MEMBER));
    }
    if !raw_members.contains_key(NOTICE_MEMBER) {
        return Err(PackageError::MissingRequiredMember(NOTICE_MEMBER));
    }

    let manifest = PackageManifest::parse(&manifest_bytes)?;
    let verified_members = verify_manifest_matches_members(&manifest, &raw_members)?;

    Ok(VerifiedPackage {
        format_version: manifest.format_version,
        package_id: manifest.package_id,
        app_version: manifest.app_version,
        r28_note: manifest.r28_note,
        manifest_sha256: sha256_hex(&manifest_bytes),
        manifest_bytes,
        members: verified_members,
    })
}

/// Reads an on-disk package archive up to `MAX_ARCHIVE_BYTES` without following symlinks and
/// verifies its contents.
pub(crate) fn verify_package_file(path: &Path) -> Result<VerifiedPackage, PackageError> {
    let raw = read_regular_bounded(path, MAX_ARCHIVE_BYTES).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            PackageError::ArchiveTooLarge {
                limit: MAX_ARCHIVE_BYTES,
            }
        } else {
            PackageError::Io(e)
        }
    })?;
    verify_package_bytes(&raw)
}

/// Rounds `size` up to the next 512-byte USTAR block boundary.
fn padded_len(size: usize) -> usize {
    let rem = size % BLOCK;
    if rem == 0 {
        size
    } else {
        size + (BLOCK - rem)
    }
}

/// Encodes one deterministic regular-file USTAR header (zeroed uid/gid/mtime) and zero-padded
/// payload into `out`.
fn append_ustar_member(
    out: &mut Vec<u8>,
    name: &str,
    mode: u32,
    payload: &[u8],
) -> Result<(), PackageError> {
    let name_bytes = name.as_bytes();
    if name_bytes.len() >= 100 {
        return Err(PackageError::InvalidTar("member name exceeds 99 bytes"));
    }
    let mut header = [0u8; BLOCK];
    header[..name_bytes.len()].copy_from_slice(name_bytes);
    write_octal_field(&mut header[100..108], u64::from(mode))?;
    write_octal_field(&mut header[108..116], 0)?;
    write_octal_field(&mut header[116..124], 0)?;
    write_octal_field(&mut header[124..136], payload.len() as u64)?;
    write_octal_field(&mut header[136..148], 0)?;
    // Typeflag `'0'` = regular file; magic/version = `"ustar\0"` + `"00"`.
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    // USTAR header checksum sums all 512 bytes with the 8-byte checksum field treated as spaces.
    header[148..156].fill(b' ');
    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let checksum_str = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(checksum_str.as_bytes());

    out.extend_from_slice(&header);
    out.extend_from_slice(payload);
    let pad = padded_len(payload.len()) - payload.len();
    out.resize(out.len() + pad, 0);
    Ok(())
}

/// Formats `value` as a NUL-terminated fixed-width octal field in a USTAR header.
fn write_octal_field(field: &mut [u8], value: u64) -> Result<(), PackageError> {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    if text.len() != width {
        return Err(PackageError::InvalidTar(
            "value overflows USTAR octal field",
        ));
    }
    field[..width].copy_from_slice(text.as_bytes());
    field[width] = 0;
    Ok(())
}

/// Parses an ASCII octal USTAR header field, rejecting GNU base-256 extensions (`0x80` high bit).
fn parse_octal_field(field: &[u8], label: &'static str) -> Result<u64, PackageError> {
    if field.is_empty() || (field[0] & 0x80) != 0 {
        return Err(PackageError::InvalidTar(label));
    }
    let trimmed = trim_nul_space(field);
    if trimmed.is_empty() {
        return Ok(0);
    }
    if !trimmed.iter().all(|&b| (b'0'..=b'7').contains(&b)) {
        return Err(PackageError::InvalidTar(label));
    }
    let text = std::str::from_utf8(trimmed).map_err(|_| PackageError::InvalidTar(label))?;
    u64::from_str_radix(text, 8).map_err(|_| PackageError::InvalidTar(label))
}

/// Strips leading and trailing NUL (`0`) and ASCII space bytes from a USTAR header slice.
fn trim_nul_space(mut bytes: &[u8]) -> &[u8] {
    while let Some(&first) = bytes.first() {
        if first == 0 || first == b' ' {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = bytes.last() {
        if last == 0 || last == b' ' {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

/// Extracts the NUL-terminated ASCII member name while rejecting noncanonical trailing bytes and
/// nonzero USTAR prefixes.
fn parse_header_name(header: &[u8]) -> Result<String, PackageError> {
    let raw_name = &header[0..100];
    let raw_prefix = &header[345..500];
    if let Some(nul) = raw_prefix.iter().position(|&b| b == 0) {
        if raw_prefix[nul..].iter().any(|&b| b != 0) {
            return Err(PackageError::InvalidTar(
                "noncanonical bytes follow USTAR prefix",
            ));
        }
        if nul > 0 {
            return Err(PackageError::InvalidTar("USTAR prefixes are not allowed"));
        }
    } else if raw_prefix.iter().any(|&b| b != 0) {
        return Err(PackageError::InvalidTar("USTAR prefixes are not allowed"));
    }

    let name_bytes = if let Some(nul) = raw_name.iter().position(|&b| b == 0) {
        if raw_name[nul..].iter().any(|&b| b != 0) {
            return Err(PackageError::InvalidTar(
                "noncanonical bytes follow member name",
            ));
        }
        &raw_name[..nul]
    } else {
        raw_name
    };
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| PackageError::InvalidTar("member name must be ASCII"))?;
    if !name.is_ascii() {
        return Err(PackageError::InvalidTar("member name must be ASCII"));
    }
    Ok(name.to_owned())
}

/// Parses and validates one USTAR regular-file member at `offset`, returning
/// `(name, mode, payload, next_offset)`.
fn parse_ustar_member(
    data: &[u8],
    offset: usize,
) -> Result<(String, u32, Vec<u8>, usize), PackageError> {
    let header = data
        .get(offset..offset + BLOCK)
        .ok_or(PackageError::InvalidTar("truncated tar header"))?;

    // Reject directories, symlinks, hardlinks, PAX/GNU extensions, and non-USTAR headers.
    let kind = header[156];
    if kind != 0 && kind != b'0' {
        return Err(PackageError::ForbiddenLinkOrSpecial(
            "only regular files are allowed; links, directories, and extensions are forbidden",
        ));
    }
    if &header[257..263] != b"ustar\0" || &header[263..265] != b"00" {
        return Err(PackageError::InvalidTar(
            "only plain USTAR headers are allowed",
        ));
    }

    // Verify header checksum treating the 8 checksum bytes (148..156) as ASCII spaces (32).
    let stored_sum = parse_octal_field(&header[148..156], "invalid header checksum")?;
    let computed_sum: u64 = header[..148].iter().map(|&b| u64::from(b)).sum::<u64>()
        + (8 * 32)
        + header[156..].iter().map(|&b| u64::from(b)).sum::<u64>();
    if stored_sum != computed_sum {
        return Err(PackageError::InvalidTar("tar header checksum mismatch"));
    }

    // Require canonical deterministic metadata: zero uid/gid/mtime and zeroed unused header slices.
    let uid = parse_octal_field(&header[108..116], "invalid uid")?;
    let gid = parse_octal_field(&header[116..124], "invalid gid")?;
    let mtime = parse_octal_field(&header[136..148], "invalid mtime")?;
    if uid != 0 || gid != 0 || mtime != 0 {
        return Err(PackageError::InvalidTar("uid, gid, and mtime must be zero"));
    }
    if header[157..257].iter().any(|&b| b != 0) || header[265..329].iter().any(|&b| b != 0) {
        return Err(PackageError::InvalidTar(
            "owner names and link targets are forbidden",
        ));
    }
    if header[329..345].iter().any(|&b| b != 0) {
        return Err(PackageError::InvalidTar("device metadata is forbidden"));
    }
    if header[500..512].iter().any(|&b| b != 0) {
        return Err(PackageError::InvalidTar(
            "nonzero reserved header bytes are forbidden",
        ));
    }

    let name = parse_header_name(header)?;
    let rule = validate_member_name(&name)?;

    let mode_u64 = parse_octal_field(&header[100..108], "invalid member mode")?;
    let mode = u32::try_from(mode_u64)
        .map_err(|_| PackageError::InvalidTar("member mode out of range"))?;
    if mode != rule.mode {
        return Err(PackageError::UnexpectedMode {
            name,
            expected: rule.mode,
            actual: mode,
        });
    }

    let size_u64 = parse_octal_field(&header[124..136], "invalid member size")?;
    let size = usize::try_from(size_u64).map_err(|_| PackageError::OversizedEntry {
        name: name.clone(),
        limit: rule.max_bytes,
    })?;
    if size > rule.max_bytes {
        return Err(PackageError::OversizedEntry {
            name,
            limit: rule.max_bytes,
        });
    }
    if (name == LAUNCHER_MEMBER
        || name == STEAM_BIN_MEMBER
        || name == INSTALL_BIN_MEMBER
        || name == SAVE_RELAY_BIN_MEMBER)
        && size == 0
    {
        return Err(PackageError::EmptyPayload(match name.as_str() {
            LAUNCHER_MEMBER => LAUNCHER_MEMBER,
            STEAM_BIN_MEMBER => STEAM_BIN_MEMBER,
            INSTALL_BIN_MEMBER => INSTALL_BIN_MEMBER,
            _ => SAVE_RELAY_BIN_MEMBER,
        }));
    }

    let start = offset + BLOCK;
    let end = start
        .checked_add(size)
        .ok_or(PackageError::InvalidTar("member size overflow"))?;
    let padded_end = start
        .checked_add(padded_len(size))
        .ok_or(PackageError::InvalidTar("member padded size overflow"))?;
    if padded_end > data.len() {
        return Err(PackageError::InvalidTar("truncated tar member payload"));
    }
    if data[end..padded_end].iter().any(|&b| b != 0) {
        return Err(PackageError::InvalidTar("nonzero padding bytes in member"));
    }

    Ok((name, mode, data[start..end].to_vec(), padded_end))
}
