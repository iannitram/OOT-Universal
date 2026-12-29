// SPDX-License-Identifier: MIT
//! Wave 38 tests for pure-Rust Switch NSO0, SARC, and NPDM/dump foundations.

use oot_platform_support::switch_dump::{
    parse_npdm_program_id, validate_switch_dump_layout, SwitchDumpError,
};
use oot_platform_support::switch_nso::{
    nso_to_flat_image, parse_nso_header, sha256_hex, SwitchNsoError, NSO_HEADER_SIZE, NSO_MAGIC,
};
use oot_platform_support::switch_sarc::{
    parse_sarc, rewrite_sarc_endian, sarc_filename_hash, SarcEndian, SwitchSarcError,
};

fn build_synthetic_nso() -> Vec<u8> {
    let text = b"TEXT";
    let rodata = b"RO";
    let data = b"DT";
    let mut buf = vec![0u8; NSO_HEADER_SIZE];
    buf[0..4].copy_from_slice(&NSO_MAGIC);
    // text segment
    buf[0x10..0x14].copy_from_slice(&(NSO_HEADER_SIZE as u32).to_le_bytes());
    buf[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
    buf[0x18..0x1C].copy_from_slice(&(text.len() as u32).to_le_bytes());
    // rodata segment
    let ro_off = NSO_HEADER_SIZE + text.len();
    buf[0x20..0x24].copy_from_slice(&(ro_off as u32).to_le_bytes());
    buf[0x24..0x28].copy_from_slice(&0x10u32.to_le_bytes());
    buf[0x28..0x2C].copy_from_slice(&(rodata.len() as u32).to_le_bytes());
    // data segment
    let da_off = ro_off + rodata.len();
    buf[0x30..0x34].copy_from_slice(&(da_off as u32).to_le_bytes());
    buf[0x34..0x38].copy_from_slice(&0x20u32.to_le_bytes());
    buf[0x38..0x3C].copy_from_slice(&(data.len() as u32).to_le_bytes());
    // bss
    buf[0x3C..0x40].copy_from_slice(&4u32.to_le_bytes());
    // build id prefix e0f3ccfa
    buf[0x40..0x44].copy_from_slice(&[0xe0, 0xf3, 0xcc, 0xfa]);
    buf.extend_from_slice(text);
    buf.extend_from_slice(rodata);
    buf.extend_from_slice(data);
    buf
}

#[test]
fn switch_nso_parses_build_id_and_builds_verified_flat_image() {
    let nso = build_synthetic_nso();
    let hdr = parse_nso_header(&nso).unwrap();
    assert_eq!(hdr.build_id.prefix_hex8(), "e0f3ccfa");
    assert!(hdr.build_id.matches_hex_prefix("E0F3CCFA"));

    let flat =
        nso_to_flat_image::<fn(&[u8], usize) -> Result<Vec<u8>, SwitchNsoError>>(&nso, None, None)
            .unwrap();
    assert_eq!(&flat.image[0..4], b"TEXT");
    assert_eq!(&flat.image[0x10..0x12], b"RO");
    assert_eq!(&flat.image[0x20..0x22], b"DT");
    assert_eq!(flat.sha256_hex, sha256_hex(&flat.image));

    let bad = nso_to_flat_image::<fn(&[u8], usize) -> Result<Vec<u8>, SwitchNsoError>>(
        &nso,
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        None,
    );
    assert!(matches!(bad, Err(SwitchNsoError::DigestMismatch { .. })));
}

fn build_synthetic_sarc_le() -> Vec<u8> {
    let hash_key = 0x65u32;
    let name = "hello.txt";
    let hash = sarc_filename_hash(name, hash_key);
    let mut name_bytes = name.as_bytes().to_vec();
    name_bytes.push(0);
    while !name_bytes.len().is_multiple_of(4) {
        name_bytes.push(0);
    }
    let payload = b"synth-sarc";

    let sfat_off = 0x14usize;
    let sfat_hdr = 0x0Cusize;
    let nodes_len = 16usize;
    let sfnt_off = sfat_off + sfat_hdr + nodes_len;
    let sfnt_hdr = 0x08usize;
    let data_off = sfnt_off + sfnt_hdr + name_bytes.len();
    let total_len = data_off + payload.len();

    let mut out = vec![0u8; total_len];
    out[0..4].copy_from_slice(b"SARC");
    out[4..6].copy_from_slice(&(0x14u16).to_le_bytes());
    out[6..8].copy_from_slice(&(0xFEFFu16).to_le_bytes());
    out[8..12].copy_from_slice(&(total_len as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(data_off as u32).to_le_bytes());
    out[16..18].copy_from_slice(&(0x0100u16).to_le_bytes());

    out[sfat_off..sfat_off + 4].copy_from_slice(b"SFAT");
    out[sfat_off + 4..sfat_off + 6].copy_from_slice(&(sfat_hdr as u16).to_le_bytes());
    out[sfat_off + 6..sfat_off + 8].copy_from_slice(&(1u16).to_le_bytes());
    out[sfat_off + 8..sfat_off + 12].copy_from_slice(&hash_key.to_le_bytes());

    let node_off = sfat_off + sfat_hdr;
    out[node_off..node_off + 4].copy_from_slice(&hash.to_le_bytes());
    out[node_off + 4..node_off + 8].copy_from_slice(&(0x0100_0000u32).to_le_bytes());
    out[node_off + 8..node_off + 12].copy_from_slice(&0u32.to_le_bytes());
    out[node_off + 12..node_off + 16].copy_from_slice(&(payload.len() as u32).to_le_bytes());

    out[sfnt_off..sfnt_off + 4].copy_from_slice(b"SFNT");
    out[sfnt_off + 4..sfnt_off + 6].copy_from_slice(&(sfnt_hdr as u16).to_le_bytes());
    out[sfnt_off + sfnt_hdr..sfnt_off + sfnt_hdr + name_bytes.len()].copy_from_slice(&name_bytes);
    out[data_off..data_off + payload.len()].copy_from_slice(payload);
    out
}

#[test]
fn switch_sarc_reads_verifies_hash_and_rewrites_endianness() {
    let le = build_synthetic_sarc_le();
    let payload = b"synth-sarc";
    let archive = parse_sarc(&le).unwrap();
    assert_eq!(archive.endian, SarcEndian::Little);
    assert_eq!(
        archive.find_member("hello.txt").unwrap().unwrap().data,
        payload
    );

    let be = rewrite_sarc_endian(&le, SarcEndian::Big).unwrap();
    let be_archive = parse_sarc(&be).unwrap();
    assert_eq!(be_archive.endian, SarcEndian::Big);
    assert_eq!(
        be_archive.find_member("hello.txt").unwrap().unwrap().data,
        payload
    );

    assert!(matches!(
        parse_sarc(b"NOPE").unwrap_err(),
        SwitchSarcError::Malformed(_)
    ));
    let mut bad_magic = [0u8; 0x14];
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert_eq!(
        parse_sarc(&bad_magic).unwrap_err(),
        SwitchSarcError::NotSarc
    );
}

#[test]
fn switch_dump_validates_npdm_program_id_and_layout() {
    let mut npdm = vec![0u8; 0xA0];
    npdm[0..4].copy_from_slice(b"META");
    npdm[0x70..0x74].copy_from_slice(&0x80u32.to_le_bytes());
    npdm[0x80..0x84].copy_from_slice(b"ACI0");
    let pid: u64 = 0x0400_4860_24DE_C000;
    npdm[0x90..0x98].copy_from_slice(&pid.to_le_bytes());
    assert_eq!(parse_npdm_program_id(&npdm).unwrap(), pid);

    let dir = std::env::temp_dir().join(format!("oot-w38-dump-{}", std::process::id()));
    let exefs = dir.join("exefs");
    let romfs = dir.join("romfs");
    std::fs::create_dir_all(&exefs).unwrap();
    std::fs::create_dir_all(&romfs).unwrap();
    std::fs::write(exefs.join("main"), b"nso").unwrap();
    std::fs::write(exefs.join("main.npdm"), &npdm).unwrap();

    let info = validate_switch_dump_layout(&dir, Some(pid)).unwrap();
    assert_eq!(info.program_id, pid);
    assert!(info.has_exefs_main && info.has_romfs);
    assert!(matches!(
        validate_switch_dump_layout(&dir, Some(pid + 1)),
        Err(SwitchDumpError::ProgramIdMismatch { .. })
    ));

    let _ = std::fs::remove_dir_all(&dir);
}
