// SPDX-License-Identifier: MIT
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
// Adapted from iannitram/universal-libs v0.5.0 @ 4ee2657d7fec9f88ab388bb25038e9a4c47a4044
// (crates/switch/src/{sarc.rs,error.rs}).
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust Nintendo Switch `SARC` / `SFAT` / `SFNT` archive reader, hash verifier,
//! and endianness rewriter.

use std::fmt;

/// Byte order of a `SARC` archive header and table fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SarcEndian {
    /// Little-endian (`BOM == 0xFEFF`).
    Little,
    /// Big-endian (`BOM == 0xFFFE`).
    Big,
}

/// Errors returned while parsing or rewriting a `SARC` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchSarcError {
    /// Input does not start with `b"SARC"`.
    NotSarc,
    /// Byte-order mark is neither `0xFEFF` nor `0xFFFE`.
    UnsupportedBom(u16),
    /// Header or sub-table is truncated or inconsistent.
    Malformed(&'static str),
    /// Member filename hash does not match the `SFAT` entry hash.
    HashMismatch {
        /// Member name decoded from `SFNT`.
        name: String,
        /// Expected hash from `SFAT`.
        expected: u32,
        /// Computed hash using `SFAT` hash key.
        actual: u32,
    },
}

impl fmt::Display for SwitchSarcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSarc => f.write_str("input is not a SARC archive"),
            Self::UnsupportedBom(bom) => write!(f, "unsupported SARC BOM: 0x{bom:04x}"),
            Self::Malformed(msg) => write!(f, "malformed SARC archive: {msg}"),
            Self::HashMismatch {
                name,
                expected,
                actual,
            } => write!(
                f,
                "SARC filename hash mismatch for `{name}`: expected 0x{expected:08x}, got 0x{actual:08x}"
            ),
        }
    }
}

impl std::error::Error for SwitchSarcError {}

/// Single decoded member inside a [`SarcArchive`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SarcMember<'a> {
    /// Optional UTF-8 member name from `SFNT`.
    pub name: Option<String>,
    /// Name hash stored in the `SFAT` node.
    pub name_hash: u32,
    /// Raw member payload slice borrowed from the archive buffer.
    pub data: &'a [u8],
}

/// Parsed view over a `SARC` archive buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SarcArchive<'a> {
    /// Archive byte order.
    pub endian: SarcEndian,
    /// `SFAT` filename hash multiplier (typically `0x65`).
    pub hash_key: u32,
    /// Decoded member list.
    pub members: Vec<SarcMember<'a>>,
}

impl<'a> SarcArchive<'a> {
    /// Finds a member by exact name and verifies its `SFAT` hash.
    pub fn find_member(&self, target: &str) -> Result<Option<&SarcMember<'a>>, SwitchSarcError> {
        let Some(member) = self
            .members
            .iter()
            .find(|m| m.name.as_deref() == Some(target))
        else {
            return Ok(None);
        };
        let actual = sarc_filename_hash(target, self.hash_key);
        if actual != member.name_hash {
            return Err(SwitchSarcError::HashMismatch {
                name: target.to_owned(),
                expected: member.name_hash,
                actual,
            });
        }
        Ok(Some(member))
    }
}

/// Computes the standard Nintendo `SARC` polynomial filename hash.
pub fn sarc_filename_hash(name: &str, hash_key: u32) -> u32 {
    let mut hash = 0u32;
    for b in name.bytes() {
        hash = hash.wrapping_mul(hash_key).wrapping_add(u32::from(b));
    }
    hash
}

fn read_u16(bytes: &[u8], off: usize, endian: SarcEndian) -> Result<u16, SwitchSarcError> {
    let slice = bytes
        .get(off..off + 2)
        .ok_or(SwitchSarcError::Malformed("u16 out of bounds"))?;
    let arr = [slice[0], slice[1]];
    Ok(match endian {
        SarcEndian::Little => u16::from_le_bytes(arr),
        SarcEndian::Big => u16::from_be_bytes(arr),
    })
}

fn read_u32(bytes: &[u8], off: usize, endian: SarcEndian) -> Result<u32, SwitchSarcError> {
    let slice = bytes
        .get(off..off + 4)
        .ok_or(SwitchSarcError::Malformed("u32 out of bounds"))?;
    let arr = [slice[0], slice[1], slice[2], slice[3]];
    Ok(match endian {
        SarcEndian::Little => u32::from_le_bytes(arr),
        SarcEndian::Big => u32::from_be_bytes(arr),
    })
}

fn write_u16(bytes: &mut [u8], off: usize, val: u16, endian: SarcEndian) {
    let arr = match endian {
        SarcEndian::Little => val.to_le_bytes(),
        SarcEndian::Big => val.to_be_bytes(),
    };
    bytes[off..off + 2].copy_from_slice(&arr);
}

fn write_u32(bytes: &mut [u8], off: usize, val: u32, endian: SarcEndian) {
    let arr = match endian {
        SarcEndian::Little => val.to_le_bytes(),
        SarcEndian::Big => val.to_be_bytes(),
    };
    bytes[off..off + 4].copy_from_slice(&arr);
}

/// Parses a `SARC` / `SFAT` / `SFNT` archive buffer.
pub fn parse_sarc(bytes: &[u8]) -> Result<SarcArchive<'_>, SwitchSarcError> {
    if bytes.len() < 0x14 {
        return Err(SwitchSarcError::Malformed(
            "header is shorter than 0x14 bytes",
        ));
    }
    if &bytes[0..4] != b"SARC" {
        return Err(SwitchSarcError::NotSarc);
    }
    let bom_be = u16::from_be_bytes([bytes[6], bytes[7]]);
    let endian = match bom_be {
        0xFEFF => SarcEndian::Big,
        0xFFFE => SarcEndian::Little,
        other => return Err(SwitchSarcError::UnsupportedBom(other)),
    };
    let header_len = read_u16(bytes, 0x04, endian)? as usize;
    let file_size = read_u32(bytes, 0x08, endian)? as usize;
    let data_offset = read_u32(bytes, 0x0C, endian)? as usize;
    if file_size > bytes.len() || data_offset > bytes.len() || header_len < 0x14 {
        return Err(SwitchSarcError::Malformed("header bounds exceed buffer"));
    }

    let sfat_off = header_len;
    if bytes.get(sfat_off..sfat_off + 4) != Some(b"SFAT") {
        return Err(SwitchSarcError::Malformed("missing SFAT magic"));
    }
    let sfat_hdr_len = read_u16(bytes, sfat_off + 4, endian)? as usize;
    if sfat_hdr_len < 12 {
        return Err(SwitchSarcError::Malformed("SFAT header length < 12"));
    }
    let node_count = read_u16(bytes, sfat_off + 6, endian)? as usize;
    let hash_key = read_u32(bytes, sfat_off + 8, endian)?;
    let nodes_off = sfat_off
        .checked_add(sfat_hdr_len)
        .ok_or(SwitchSarcError::Malformed("SFAT offset overflow"))?;
    let sfnt_off = nodes_off
        .checked_add(
            node_count
                .checked_mul(16)
                .ok_or(SwitchSarcError::Malformed("SFAT node table overflow"))?,
        )
        .ok_or(SwitchSarcError::Malformed("SFNT offset overflow"))?;
    if bytes.get(sfnt_off..sfnt_off + 4) != Some(b"SFNT") {
        return Err(SwitchSarcError::Malformed("missing SFNT magic"));
    }
    let sfnt_hdr_len = read_u16(bytes, sfnt_off + 4, endian)? as usize;
    if sfnt_hdr_len < 8 {
        return Err(SwitchSarcError::Malformed("SFNT header length < 8"));
    }
    let names_base = sfnt_off
        .checked_add(sfnt_hdr_len)
        .ok_or(SwitchSarcError::Malformed("SFNT base overflow"))?;
    if names_base > bytes.len() || data_offset < names_base {
        return Err(SwitchSarcError::Malformed(
            "SFNT table overlaps header or payload",
        ));
    }

    let mut members = Vec::with_capacity(node_count);
    for idx in 0..node_count {
        let entry = nodes_off + idx * 16;
        let name_hash = read_u32(bytes, entry, endian)?;
        let attrs = read_u32(bytes, entry + 4, endian)?;
        let start_rel = read_u32(bytes, entry + 8, endian)? as usize;
        let end_rel = read_u32(bytes, entry + 12, endian)? as usize;
        if start_rel > end_rel {
            return Err(SwitchSarcError::Malformed("member range inverted"));
        }
        let d_start = data_offset
            .checked_add(start_rel)
            .ok_or(SwitchSarcError::Malformed("member start overflow"))?;
        let d_end = data_offset
            .checked_add(end_rel)
            .ok_or(SwitchSarcError::Malformed("member end overflow"))?;
        let data = bytes
            .get(d_start..d_end)
            .ok_or(SwitchSarcError::Malformed("member payload out of bounds"))?;
        let name = if (attrs & 0x0100_0000) != 0 {
            let name_rel = ((attrs & 0x00FF_FFFF) as usize)
                .checked_mul(4)
                .ok_or(SwitchSarcError::Malformed("SFNT name offset overflow"))?;
            let name_off = names_base
                .checked_add(name_rel)
                .ok_or(SwitchSarcError::Malformed("SFNT name offset overflow"))?;
            let tail = bytes
                .get(name_off..)
                .ok_or(SwitchSarcError::Malformed("SFNT name out of bounds"))?;
            let nul = tail
                .iter()
                .position(|&b| b == 0)
                .ok_or(SwitchSarcError::Malformed(
                    "SFNT name missing NUL terminator",
                ))?;
            let s = std::str::from_utf8(&tail[..nul])
                .map_err(|_| SwitchSarcError::Malformed("SFNT name is not valid UTF-8"))?;
            Some(s.to_owned())
        } else {
            None
        };
        members.push(SarcMember {
            name,
            name_hash,
            data,
        });
    }

    Ok(SarcArchive {
        endian,
        hash_key,
        members,
    })
}

/// Rewrites `SARC` / `SFAT` / `SFNT` header and node-table endianness into `target`.
pub fn rewrite_sarc_endian(bytes: &[u8], target: SarcEndian) -> Result<Vec<u8>, SwitchSarcError> {
    let parsed = parse_sarc(bytes)?;
    if parsed.endian == target {
        return Ok(bytes.to_vec());
    }
    let src = parsed.endian;
    let mut out = bytes.to_vec();

    let header_len = read_u16(bytes, 0x04, src)?;
    let file_size = read_u32(bytes, 0x08, src)?;
    let data_offset = read_u32(bytes, 0x0C, src)?;
    let version = read_u16(bytes, 0x10, src)?;

    write_u16(&mut out, 0x04, header_len, target);
    let bom_bytes = match target {
        SarcEndian::Big => 0xFEFFu16.to_be_bytes(),
        SarcEndian::Little => 0xFEFFu16.to_le_bytes(),
    };
    out[0x06..0x08].copy_from_slice(&bom_bytes);
    write_u32(&mut out, 0x08, file_size, target);
    write_u32(&mut out, 0x0C, data_offset, target);
    write_u16(&mut out, 0x10, version, target);

    let sfat_off = header_len as usize;
    let sfat_hdr_len = read_u16(bytes, sfat_off + 4, src)?;
    let node_count = read_u16(bytes, sfat_off + 6, src)?;
    let hash_key = read_u32(bytes, sfat_off + 8, src)?;
    write_u16(&mut out, sfat_off + 4, sfat_hdr_len, target);
    write_u16(&mut out, sfat_off + 6, node_count, target);
    write_u32(&mut out, sfat_off + 8, hash_key, target);

    let nodes_off = sfat_off + sfat_hdr_len as usize;
    for idx in 0..node_count as usize {
        let entry = nodes_off + idx * 16;
        for field in [0, 4, 8, 12] {
            let val = read_u32(bytes, entry + field, src)?;
            write_u32(&mut out, entry + field, val, target);
        }
    }

    let sfnt_off = nodes_off + (node_count as usize) * 16;
    let sfnt_hdr_len = read_u16(bytes, sfnt_off + 4, src)?;
    let sfnt_reserved = read_u16(bytes, sfnt_off + 6, src)?;
    write_u16(&mut out, sfnt_off + 4, sfnt_hdr_len, target);
    write_u16(&mut out, sfnt_off + 6, sfnt_reserved, target);

    Ok(out)
}
