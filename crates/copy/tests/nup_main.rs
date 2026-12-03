use oot_copy::nup::{
    inspect_nup_exefs_modules, inspect_nup_main_identity, verify_nup_main_record, NupMetadataError,
    EXEFS_MODULE_MAX_COUNT, MAIN_VERIFY_MAX_LOGICAL_BYTES, MAIN_VERIFY_MAX_STORED_BYTES,
};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const PATCH_PROGRAM: u64 = PROGRAM + 0x800;
const UPDATE: u32 = 131_072;
const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn fixture(names: &[&[u8]], main_bytes: &[u8], codec: u8) -> Vec<u8> {
    fixture_with_titles(&[(PROGRAM, UPDATE)], names, main_bytes, codec)
}

fn fixture_with_titles(
    titles: &[(u64, u32)],
    names: &[&[u8]],
    main_bytes: &[u8],
    codec: u8,
) -> Vec<u8> {
    let dirs_count = 3usize;
    let children_count = 1 + names.len();
    let dirs_start = TOC_HEADER + TITLE * titles.len();
    let files_start = dirs_start + dirs_count * DIR;
    let children_start = files_start + names.len() * FILE;
    let names_start = children_start + children_count * 4;
    let dir_names: [&[u8]; 3] = [b"root", b"exefs", b"romfs"];
    let mut all_names = Vec::new();
    let mut dir_offsets = Vec::new();
    for name in dir_names {
        dir_offsets.push(all_names.len());
        all_names.extend_from_slice(name);
    }
    let mut file_offsets = Vec::new();
    for name in names {
        file_offsets.push(all_names.len());
        all_names.extend_from_slice(name);
    }
    let toc_end = names_start + all_names.len();
    let toc_size = toc_end;
    let blob_start = (HEADER + toc_end).next_multiple_of(16);
    let mut bytes = vec![0; blob_start];
    bytes[HEADER + names_start..HEADER + toc_end].copy_from_slice(&all_names);
    bytes.extend_from_slice(main_bytes);
    bytes[..4].copy_from_slice(b"NUP\x01");
    put_u64(&mut bytes, 0x08, HEADER as u64);
    put_u64(&mut bytes, 0x10, toc_size as u64);
    put_u64(&mut bytes, 0x38, blob_start as u64);
    let physical_size = bytes.len() as u64;
    put_u64(&mut bytes, 0x40, physical_size);

    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put_u32(&mut bytes, toc + 4, titles.len() as u32);
    put_u64(&mut bytes, toc + 8, dirs_count as u64);
    put_u64(&mut bytes, toc + 16, names.len() as u64);
    put_u64(&mut bytes, toc + 24, names_start as u64);
    put_u64(&mut bytes, toc + 32, all_names.len() as u64);

    for (index, &(title_id, version)) in titles.iter().enumerate() {
        let title = toc + TOC_HEADER + index * TITLE;
        put_u64(&mut bytes, title, title_id);
        put_u32(&mut bytes, title + 8, 0);
        put_u32(&mut bytes, title + 12, 1);
        put_u32(&mut bytes, title + 16, 2);
        put_u32(&mut bytes, title + 20, version);
    }

    for (index, (name, name_len)) in dir_offsets.iter().zip([4usize, 5, 5]).enumerate() {
        let at = toc + dirs_start + index * DIR;
        put_u32(&mut bytes, at, *name as u32);
        put_u32(&mut bytes, at + 4, name_len as u32);
    }
    put_u32(&mut bytes, toc + dirs_start + 8, 0);
    put_u32(&mut bytes, toc + dirs_start + 12, 1);
    put_u32(&mut bytes, toc + dirs_start + DIR + 8, 1);
    put_u32(&mut bytes, toc + dirs_start + DIR + 12, names.len() as u32);
    put_u32(
        &mut bytes,
        toc + dirs_start + 2 * DIR + 8,
        (1 + names.len()) as u32,
    );
    put_u32(&mut bytes, toc + children_start, 1);
    for (index, file_name_offset) in file_offsets.into_iter().enumerate() {
        let at = toc + files_start + index * FILE;
        put_u32(&mut bytes, at, file_name_offset as u32);
        put_u32(&mut bytes, at + 4, names[index].len() as u32);
        put_u64(&mut bytes, at + 8, main_bytes.len() as u64);
        put_u64(&mut bytes, at + 16, blob_start as u64);
        put_u64(&mut bytes, at + 24, main_bytes.len() as u64);
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(main_bytes));
        bytes[at + 64] = codec;
    }
    for index in 0..names.len() {
        put_u32(
            &mut bytes,
            toc + children_start + 4 + index * 4,
            (dirs_count + index) as u32,
        );
    }
    seal(&mut bytes);
    bytes
}

fn nso(size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    if size >= 4 {
        bytes[..4].copy_from_slice(b"NSO0");
    }
    if size >= 0x44 {
        bytes[0x40..0x44].copy_from_slice(&BUILD);
    }
    bytes
}

fn seal(bytes: &mut [u8]) {
    let toc_size = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap()) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

fn set_first_title_id(bytes: &mut [u8], title_id: u64) {
    put_u64(bytes, HEADER + TOC_HEADER, title_id);
    seal(bytes);
}

fn main_file_offset(bytes: &[u8]) -> usize {
    u64::from_le_bytes(bytes[0x38..0x40].try_into().unwrap()) as usize
}

fn main_record_offset() -> usize {
    HEADER + TOC_HEADER + TITLE + 3 * DIR
}

fn set_file_payload(
    bytes: &mut Vec<u8>,
    file_index: usize,
    stored: &[u8],
    logical: &[u8],
    codec: u8,
) {
    let payload_offset = bytes.len().next_multiple_of(16);
    bytes.resize(payload_offset, 0);
    bytes.extend_from_slice(stored);
    let row = main_record_offset() + file_index * FILE;
    put_u64(bytes, row + 8, logical.len() as u64);
    put_u64(bytes, row + 16, payload_offset as u64);
    put_u64(bytes, row + 24, stored.len() as u64);
    bytes[row + 32..row + 64].copy_from_slice(&Sha256::digest(logical));
    bytes[row + 64] = codec;
    let physical_size = bytes.len() as u64;
    put_u64(bytes, 0x40, physical_size);
    seal(bytes);
}

#[test]
fn verifies_exact_raw_main_identity_from_one_toc_snapshot_and_96_header_bytes() {
    let package = fixture(&[b"main"], &nso(0x100), 0);
    let toc_start = HEADER as u64;
    let toc_end = toc_start + u64::from_le_bytes(package[0x10..0x18].try_into().unwrap());
    let payload = main_file_offset(&package) as u64;
    let mut reader = AuditedReader::new(package, payload);
    let identity = inspect_nup_main_identity(&mut reader).unwrap();
    assert_eq!(identity.update.program_id, PROGRAM);
    assert_eq!(identity.update.version, UPDATE);
    assert_eq!(identity.build_id, BUILD);
    assert_eq!(reader.toc_reads, vec![(toc_start, toc_end)]);
    assert_eq!(reader.payload_reads, vec![(payload, payload + 96)]);
}

#[test]
fn selects_exact_patch_title_and_returns_canonical_application_id() {
    let main = nso(0x100);
    let mut package = fixture(&[b"main"], &main, 0);
    set_first_title_id(&mut package, PATCH_PROGRAM);

    let toc_start = HEADER as u64;
    let toc_end = toc_start + u64::from_le_bytes(package[0x10..0x18].try_into().unwrap());
    let payload = main_file_offset(&package) as u64;
    let mut reader = AuditedReader::new(package, payload);
    let identity = inspect_nup_main_identity(&mut reader).unwrap();
    assert_eq!(identity.update.program_id, PROGRAM);
    assert_eq!(identity.update.version, UPDATE);
    assert_eq!(identity.update.title_index, 0);
    assert_eq!(identity.build_id, BUILD);
    assert_eq!(reader.toc_reads, vec![(toc_start, toc_end)]);
    assert_eq!(reader.payload_reads, vec![(payload, payload + 96)]);

    let mut census_package = fixture(&[b"main"], &main, 0);
    set_first_title_id(&mut census_package, PATCH_PROGRAM);
    let census = inspect_nup_exefs_modules(&mut Cursor::new(census_package)).unwrap();
    assert_eq!(census.identity.update.program_id, PROGRAM);
    assert_eq!(census.identity.update.version, UPDATE);
    assert_eq!(census.identity.build_id, BUILD);
}

#[test]
fn rejects_wrong_related_ids_and_ambiguous_application_patch_matches() {
    let main = nso(0x100);
    for title_id in [
        PROGRAM + 1,
        PATCH_PROGRAM - 1,
        PATCH_PROGRAM + 1,
        PROGRAM + 0x1000,
        PROGRAM + 0x1800,
    ] {
        let mut package = fixture(&[b"main"], &main, 0);
        set_first_title_id(&mut package, title_id);
        assert!(matches!(
            inspect_nup_main_identity(&mut Cursor::new(package)),
            Err(NupMetadataError::MissingUpdate)
        ));
    }

    let wrong_version = fixture_with_titles(&[(PATCH_PROGRAM, UPDATE - 1)], &[b"main"], &main, 0);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(wrong_version)),
        Err(NupMetadataError::MissingUpdate)
    ));

    let duplicate_titles = [
        [(PROGRAM, UPDATE), (PROGRAM, UPDATE)],
        [(PATCH_PROGRAM, UPDATE), (PATCH_PROGRAM, UPDATE)],
        [(PROGRAM, UPDATE), (PATCH_PROGRAM, UPDATE)],
        [(PATCH_PROGRAM, UPDATE), (PROGRAM, UPDATE)],
    ];
    for titles in duplicate_titles {
        let package = fixture_with_titles(&titles, &[b"main"], &main, 0);
        assert!(matches!(
            inspect_nup_main_identity(&mut Cursor::new(package)),
            Err(NupMetadataError::DuplicateUpdate)
        ));
    }

    let mut wrong_build_main = main;
    wrong_build_main[0x40] ^= 1;
    let mut wrong_build_package = fixture(&[b"main"], &wrong_build_main, 0);
    set_first_title_id(&mut wrong_build_package, PATCH_PROGRAM);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(wrong_build_package)),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));
}

#[test]
fn censuses_direct_raw_modules_and_reads_only_bounded_prefixes() {
    let package = fixture(&[b"main", b"subsdk1", b"main.npdm"], &nso(0x100), 0);
    let payload = main_file_offset(&package) as u64;
    let mut reader = AuditedReader::new(package, payload);
    let census = inspect_nup_exefs_modules(&mut reader).unwrap();
    assert_eq!(census.module_count, 2);
    assert_eq!(census.compressed_module_count, 0);
    assert!(census.npdm_present);
    assert_eq!(census.identity.build_id, BUILD);
    assert_eq!(
        reader.payload_reads,
        vec![(payload, payload + 96), (payload, payload + 4)]
    );
}

#[test]
fn rejects_case_collisions_and_staging_names_in_module_set() {
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(fixture(
            &[b"main", b"Foo", b"foo"],
            &nso(0x100),
            0
        ))),
        Err(NupMetadataError::ExeFsDuplicateName)
    ));
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(fixture(
            &[b"main", b"other.part"],
            &nso(0x100),
            0
        ))),
        Err(NupMetadataError::ExeFsInvalidName)
    ));
}

#[test]
fn module_census_requires_one_direct_main_and_treats_npdm_as_optional_metadata() {
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(fixture(&[b"other"], &nso(0x100), 0))),
        Err(NupMetadataError::MissingMain)
    ));
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(fixture(
            &[b"main", b"MAIN"],
            &nso(0x100),
            0
        ))),
        Err(NupMetadataError::ExeFsInvalidName)
    ));
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(fixture(
            &[b"main", b"main"],
            &nso(0x100),
            0
        ))),
        Err(NupMetadataError::ExeFsDuplicateName)
    ));
    let census = inspect_nup_exefs_modules(&mut Cursor::new(fixture(
        &[b"main", b"subsdk1"],
        &nso(0x100),
        0,
    )))
    .unwrap();
    assert!(!census.npdm_present);
}

#[test]
fn rejects_wrong_non_main_magic_and_main_build_id() {
    let main = nso(0x100);
    let wrong = b"FAILpayload".to_vec();
    let mut package = fixture(&[b"main", b"other"], &main, 0);
    set_file_payload(&mut package, 1, &wrong, &wrong, 0);
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(package)),
        Err(NupMetadataError::InvalidExeFsModuleMagic(found)) if found == *b"FAIL"
    ));

    let mut wrong_build = nso(0x100);
    wrong_build[0x40] ^= 1;
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(fixture(&[b"main"], &wrong_build, 0))),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));
}

#[test]
fn checks_a_compressed_non_main_module_prefix() {
    let main = nso(0x100);
    let other = b"NSO0 authored module prefix".to_vec();
    let compressed = compress_to_vec(other.as_slice(), CompressionLevel::Fastest);
    let mut package = fixture(&[b"main", b"subsdk1"], &main, 0);
    set_file_payload(&mut package, 1, &compressed, &other, 1);
    let payload = main_file_offset(&package) as u64;
    let main_end = payload + main.len() as u64;
    let second_row = main_record_offset() + FILE;
    let other_start = u64::from_le_bytes(
        package[second_row + 16..second_row + 24]
            .try_into()
            .unwrap(),
    );
    let other_end = other_start + compressed.len() as u64;
    let mut reader = AuditedReader::new(package, payload);

    let census = inspect_nup_exefs_modules(&mut reader).unwrap();

    assert_eq!(census.module_count, 2);
    assert_eq!(census.compressed_module_count, 1);
    assert!(reader
        .payload_reads
        .iter()
        .all(|&(start, end)| (start >= payload && end <= main_end)
            || (start >= other_start && end <= other_end)));
}

#[test]
fn rejects_subdirectories_malformed_records_and_module_count_overflow() {
    let mut subdirectory = fixture(&[b"main"], &nso(0x100), 0);
    let children = main_record_offset() + FILE;
    put_u32(&mut subdirectory, children + 4, 2); // ExeFS points at RomFS.
    seal(&mut subdirectory);
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(subdirectory)),
        Err(NupMetadataError::ExeFsInvalidName)
    ));

    let mut malformed = fixture(&[b"main"], &nso(0x100), 0);
    malformed[main_record_offset() + 65] = 1;
    seal(&mut malformed);
    assert!(matches!(
        inspect_nup_exefs_modules(&mut Cursor::new(malformed)),
        Err(NupMetadataError::ExeFsUnsafeRecord)
    ));

    let names = (0..=EXEFS_MODULE_MAX_COUNT)
        .map(|index| format!("module{index}").into_bytes())
        .collect::<Vec<_>>();
    let name_refs = names.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let package = fixture(&name_refs, &nso(0x100), 0);
    let payload = main_file_offset(&package) as u64;
    let mut reader = AuditedReader::new(package, payload);
    assert!(matches!(
        inspect_nup_exefs_modules(&mut reader),
        Err(NupMetadataError::ExeFsModuleLimit)
    ));
    assert!(reader.payload_reads.is_empty());
}

#[test]
fn rejects_wrong_nso_magic_and_build_prefix() {
    let mut wrong_magic = nso(0x100);
    wrong_magic[..4].copy_from_slice(b"NOPE");
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(fixture(&[b"main"], &wrong_magic, 0))),
        Err(NupMetadataError::InvalidNsoMagic(found)) if found == *b"NOPE"
    ));

    let mut wrong_build = nso(0x100);
    wrong_build[0x40] ^= 1;
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(fixture(&[b"main"], &wrong_build, 0))),
        Err(NupMetadataError::UnsupportedBuildId(found)) if found == [0xe1, 0xf3, 0xcc, 0xfa]
    ));
}

#[test]
fn rejects_missing_and_duplicate_direct_main_records() {
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(fixture(&[b"other"], &nso(0x100), 0))),
        Err(NupMetadataError::MissingMain)
    ));
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(fixture(
            &[b"main", b"main"],
            &nso(0x100),
            0
        ))),
        Err(NupMetadataError::DuplicateMain)
    ));
}

#[test]
fn rejects_invalid_and_cyclic_selected_tree_metadata() {
    let mut bad_range = fixture(&[b"main"], &nso(0x100), 0);
    let exefs = HEADER + TOC_HEADER + TITLE + DIR;
    put_u32(&mut bad_range, exefs + 8, u32::MAX);
    seal(&mut bad_range);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(bad_range)),
        Err(NupMetadataError::Invalid(
            "directory child range is outside the TOC table"
        ))
    ));

    let mut cycle = fixture(&[b"main"], &nso(0x100), 0);
    let children_start = main_record_offset() + FILE;
    put_u32(&mut cycle, children_start + 4, 0);
    seal(&mut cycle);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(cycle)),
        Err(NupMetadataError::Invalid(
            "directory cycle in selected title"
        ))
    ));

    let mut unreachable_exefs = fixture(&[b"main"], &nso(0x100), 0);
    put_u32(&mut unreachable_exefs, HEADER + TOC_HEADER + TITLE + 8, 1);
    seal(&mut unreachable_exefs);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(unreachable_exefs)),
        Err(NupMetadataError::Invalid(
            "selected ExeFS is not reachable from the title root"
        ))
    ));

    let mut overlapping = fixture(&[b"main"], &nso(0x100), 0);
    let root = HEADER + TOC_HEADER + TITLE;
    let exefs = root + DIR;
    put_u32(&mut overlapping, root + 12, 2);
    put_u32(&mut overlapping, exefs + 8, 1);
    seal(&mut overlapping);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(overlapping)),
        Err(NupMetadataError::Invalid("directory child ranges overlap"))
    ));
}

#[test]
fn rejects_ambiguous_selected_directory_references() {
    let mut repeated = fixture(&[b"main"], &nso(0x100), 0);
    let root = HEADER + TOC_HEADER + TITLE;
    let exefs = root + DIR;
    let second_child = main_record_offset() + FILE + 4;
    put_u32(&mut repeated, root + 12, 2);
    put_u32(&mut repeated, exefs + 12, 0);
    put_u32(&mut repeated, second_child, 1);
    seal(&mut repeated);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(repeated)),
        Err(NupMetadataError::Invalid(
            "directory has more than one reference in the selected title"
        ))
    ));

    let mut shared_roles = fixture(&[b"main"], &nso(0x100), 0);
    put_u32(&mut shared_roles, HEADER + TOC_HEADER + 16, 1);
    seal(&mut shared_roles);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(shared_roles)),
        Err(NupMetadataError::Invalid(
            "selected ExeFS and RomFS refer to the same directory"
        ))
    ));
}

#[test]
fn validates_raw_extent_and_rejects_short_headers_and_unknown_codec() {
    let mut short = fixture(&[b"main"], &nso(95), 0);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(short.clone())),
        Err(NupMetadataError::Invalid(
            "main extent has invalid logical size, stored size or physical bounds"
        ))
    ));

    let file = main_record_offset();
    put_u64(&mut short, file + 16, u64::MAX - 15);
    seal(&mut short);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(short)),
        Err(NupMetadataError::Invalid(
            "main extent has invalid logical size, stored size or physical bounds"
        ))
    ));

    let mut size_mismatch = fixture(&[b"main"], &nso(0x100), 0);
    put_u64(&mut size_mismatch, file + 24, 0xff);
    seal(&mut size_mismatch);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(size_mismatch)),
        Err(NupMetadataError::Invalid(
            "main extent has invalid logical size, stored size or physical bounds"
        ))
    ));

    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(fixture(&[b"main"], &nso(0x100), 2))),
        Err(NupMetadataError::UnsupportedCodec { codec: 2 })
    ));

    for metadata_byte in [65, 66] {
        let mut invalid = fixture(&[b"main"], &nso(0x100), 0);
        invalid[main_record_offset() + metadata_byte] = 1;
        seal(&mut invalid);
        assert!(matches!(
            inspect_nup_main_identity(&mut Cursor::new(invalid)),
            Err(NupMetadataError::Invalid(
                "main record has unsupported flags or reserved bytes"
            ))
        ));
    }
}

#[test]
fn rejects_toc_digest_mismatch_before_reading_payload() {
    let mut bytes = fixture(&[b"main"], &nso(0x100), 0);
    bytes[HEADER + TOC_HEADER + TITLE + 1] ^= 1;
    let payload = main_file_offset(&bytes) as u64;
    let mut reader = AuditedReader::new(bytes, payload);
    assert!(matches!(
        inspect_nup_main_identity(&mut reader),
        Err(NupMetadataError::DigestMismatch)
    ));
    assert!(reader.payload_reads.is_empty());
}

fn compressed_fixture(frame: &[u8], logical_size: u64) -> Vec<u8> {
    let mut bytes = fixture(&[b"main"], frame, 1);
    put_u64(&mut bytes, main_record_offset() + 8, logical_size);
    seal(&mut bytes);
    bytes
}

fn full_compressed_fixture(logical: &[u8]) -> Vec<u8> {
    let frame = compress_to_vec(logical, CompressionLevel::Fastest);
    let mut bytes = compressed_fixture(&frame, logical.len() as u64);
    bytes[main_record_offset() + 32..main_record_offset() + 64]
        .copy_from_slice(&Sha256::digest(logical));
    seal(&mut bytes);
    bytes
}

#[test]
fn censuses_a_compressed_main_prefix_without_reading_past_its_extent() {
    let main = nso(256);
    let package = full_compressed_fixture(&main);
    let payload = main_file_offset(&package) as u64;
    let mut reader = AuditedReader::new(package, payload);
    let census = inspect_nup_exefs_modules(&mut reader).unwrap();
    assert_eq!(census.module_count, 1);
    assert_eq!(census.compressed_module_count, 1);
    assert_eq!(census.identity.build_id, BUILD);
    assert!(reader
        .payload_reads
        .iter()
        .all(|&(start, end)| start >= payload && end <= payload + 256));
}

#[test]
fn streams_and_verifies_the_complete_raw_main_record() {
    let main = nso(256 * 1024);
    let mut package = fixture(&[b"main"], &main, 0);
    let payload = main_file_offset(&package) as u64;
    let extent_end = payload + main.len() as u64;
    package.extend_from_slice(b"neighbor authored extent");
    let physical_size = package.len() as u64;
    put_u64(&mut package, 0x40, physical_size);
    seal(&mut package);
    let mut reader = AuditedReader::new(package, payload);
    reader.payload_read_limit = extent_end;
    let result = verify_nup_main_record(&mut reader).unwrap();
    assert_eq!(result.identity.build_id, BUILD);
    assert_eq!(result.logical_size, main.len() as u64);
    assert_eq!(result.sha256, Sha256::digest(&main)[..]);
    assert_eq!(reader.toc_reads.len(), 1);
    assert!(reader.payload_reads.len() > 1, "raw data was not streamed");
    assert_eq!(reader.toc_reads.len(), 1);
    assert!(reader
        .payload_reads
        .iter()
        .all(|&(start, end)| start >= payload && end <= extent_end));
}

#[test]
fn streams_and_verifies_compressed_main_and_its_optional_frame_checksum() {
    let main = nso(384 * 1024);
    let mut package = full_compressed_fixture(&main);
    let payload = main_file_offset(&package) as u64;
    let extent_end = package.len() as u64;
    package.extend_from_slice(b"neighbor authored extent");
    let physical_size = package.len() as u64;
    put_u64(&mut package, 0x40, physical_size);
    seal(&mut package);
    let mut reader = AuditedReader::new(package, payload);
    reader.payload_read_limit = extent_end;
    let result = verify_nup_main_record(&mut reader).unwrap();
    assert_eq!(result.identity.build_id, BUILD);
    assert_eq!(result.logical_size, main.len() as u64);
    assert_eq!(result.sha256, Sha256::digest(&main)[..]);
    assert!(reader.toc_reads.len() == 1);
    assert!(reader
        .payload_reads
        .iter()
        .all(|&(start, end)| start >= payload && end <= extent_end));

    let mut frame = compress_to_vec(main.as_slice(), CompressionLevel::Fastest);
    assert_ne!(frame[4] & 0x04, 0, "fixture must carry a checksum");
    frame[4] &= !0x04;
    frame.truncate(frame.len() - 4);
    let package = full_compressed_fixture_from_frame(&main, &frame);
    let result = verify_nup_main_record(&mut Cursor::new(package)).unwrap();
    assert_eq!(result.sha256, Sha256::digest(&main)[..]);
}

#[test]
fn rejects_record_digest_wrong_identity_and_decoded_size_mismatch() {
    let main = nso(256);
    let mut wrong_digest = fixture(&[b"main"], &main, 0);
    wrong_digest[main_record_offset() + 32] ^= 1;
    seal(&mut wrong_digest);
    assert!(matches!(
        verify_nup_main_record(&mut Cursor::new(wrong_digest)),
        Err(NupMetadataError::MainDigestMismatch)
    ));

    let mut wrong_identity = nso(256);
    wrong_identity[0x40] ^= 0xff;
    assert!(matches!(
        verify_nup_main_record(&mut Cursor::new(fixture(&[b"main"], &wrong_identity, 0))),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));

    let mut wrong_size = full_compressed_fixture(&main);
    put_u64(
        &mut wrong_size,
        main_record_offset() + 8,
        (main.len() + 1) as u64,
    );
    seal(&mut wrong_size);
    assert!(matches!(
        verify_nup_main_record(&mut Cursor::new(wrong_size)),
        Err(NupMetadataError::MainLogicalSizeMismatch)
    ));
}

#[test]
fn rejects_truncated_trailing_and_bad_checksum_frames() {
    let main = nso(4096);
    let full = full_compressed_fixture(&main);
    let frame_start = main_file_offset(&full);
    let frame_size = u64::from_le_bytes(
        full[main_record_offset() + 24..main_record_offset() + 32]
            .try_into()
            .unwrap(),
    ) as usize;
    let mut truncated_frame = full[frame_start..frame_start + frame_size].to_vec();
    truncated_frame.truncate(truncated_frame.len() - 1);
    let truncated = full_compressed_fixture_from_frame(&main, &truncated_frame);
    assert!(matches!(
        verify_nup_main_record(&mut Cursor::new(truncated)),
        Err(NupMetadataError::CompressedMain(_))
    ));

    let mut trailing = full.clone();
    trailing.extend_from_slice(b"tail");
    let new_stored = frame_size as u64 + 4;
    put_u64(&mut trailing, main_record_offset() + 24, new_stored);
    let trailing_size = trailing.len() as u64;
    put_u64(&mut trailing, 0x40, trailing_size);
    seal(&mut trailing);
    assert!(matches!(
        verify_nup_main_record(&mut Cursor::new(trailing)),
        Err(NupMetadataError::MainTrailingData)
    ));

    let mut bad_checksum_frame = full[frame_start..frame_start + frame_size].to_vec();
    assert_ne!(
        bad_checksum_frame[4] & 0x04,
        0,
        "fixture must carry a checksum"
    );
    *bad_checksum_frame.last_mut().unwrap() ^= 0x80;
    let bad_checksum = full_compressed_fixture_from_frame(&main, &bad_checksum_frame);
    assert!(matches!(
        verify_nup_main_record(&mut Cursor::new(bad_checksum)),
        Err(NupMetadataError::ZstdChecksumMismatch)
    ));
}

fn full_compressed_fixture_from_frame(logical: &[u8], frame: &[u8]) -> Vec<u8> {
    let mut bytes = compressed_fixture(frame, logical.len() as u64);
    bytes[main_record_offset() + 32..main_record_offset() + 64]
        .copy_from_slice(&Sha256::digest(logical));
    seal(&mut bytes);
    bytes
}

#[test]
fn rejects_selected_record_resource_limits_before_reading_payload() {
    for (field_offset, value, expected) in [
        (8, MAIN_VERIFY_MAX_LOGICAL_BYTES + 1, "1 GiB decoded output"),
        (24, MAIN_VERIFY_MAX_STORED_BYTES + 1, "1 GiB stored input"),
    ] {
        let mut bytes = fixture(&[b"main"], &nso(256), 0);
        put_u64(&mut bytes, main_record_offset() + field_offset, value);
        seal(&mut bytes);
        let payload = main_file_offset(&bytes) as u64;
        let mut reader = AuditedReader::new(bytes, payload);
        assert!(matches!(
            verify_nup_main_record(&mut reader),
            Err(NupMetadataError::MainVerificationLimit(limit)) if limit == expected
        ));
        assert!(reader.payload_reads.is_empty());
    }
}

#[test]
fn bounds_compressed_window_and_block_work_during_full_verification() {
    let oversized_window = [0x28, 0xb5, 0x2f, 0xfd, 0, 0x88];
    let mut bytes = compressed_fixture(&oversized_window, 256);
    let payload = main_file_offset(&bytes) as u64;
    let mut reader = AuditedReader::new(bytes, payload);
    assert!(matches!(
        verify_nup_main_record(&mut reader),
        Err(NupMetadataError::MainVerificationLimit(
            "64 MiB decoder window"
        ))
    ));

    let mut too_many_blocks = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0];
    too_many_blocks.extend_from_slice(&[0; 65_537 * 3]);
    bytes = compressed_fixture(&too_many_blocks, 256);
    let payload = main_file_offset(&bytes) as u64;
    let mut reader = AuditedReader::new(bytes, payload);
    assert!(matches!(
        verify_nup_main_record(&mut reader),
        Err(NupMetadataError::MainVerificationLimit(
            "65,536 Zstandard blocks"
        ))
    ));
}

#[test]
fn rejects_full_verification_extent_before_reading_payload() {
    let main = nso(256);
    let mut bytes = full_compressed_fixture(&main);
    let invalid_stored_size = bytes.len() as u64;
    put_u64(&mut bytes, main_record_offset() + 24, invalid_stored_size);
    seal(&mut bytes);
    let payload = main_file_offset(&bytes) as u64;
    let mut reader = AuditedReader::new(bytes, payload);
    assert!(matches!(
        verify_nup_main_record(&mut reader),
        Err(NupMetadataError::Invalid(
            "main extent has invalid logical size, stored size or physical bounds"
        ))
    ));
    assert!(reader.payload_reads.is_empty());
}

#[test]
fn verifies_compressed_main_without_reading_neighboring_payload() {
    let main = nso(256);
    let frame = compress_to_vec(main.as_slice(), CompressionLevel::Fastest);
    let mut bytes = compressed_fixture(&frame, main.len() as u64);
    let payload_start = main_file_offset(&bytes) as u64;
    let extent_end = bytes.len() as u64;
    bytes.extend_from_slice(b"another authored payload");
    let file_size = bytes.len() as u64;
    put_u64(&mut bytes, 0x40, file_size);
    let mut reader = AuditedReader::new(bytes, payload_start);
    reader.payload_read_limit = extent_end;
    let identity = inspect_nup_main_identity(&mut reader).unwrap();
    assert_eq!(identity.build_id, BUILD);
    assert_eq!(identity.update.program_id, PROGRAM);
    assert_eq!(identity.update.version, UPDATE);
    assert!(!reader.payload_reads.is_empty());
}

#[test]
fn rejects_wrong_build_from_compressed_main() {
    let mut main = nso(256);
    main[0x40] ^= 0xff;
    let frame = compress_to_vec(main.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(compressed_fixture(
            &frame,
            main.len() as u64
        ))),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));
}

#[test]
fn rejects_invalid_truncated_and_short_compressed_prefixes() {
    let main = nso(256);
    let mut truncated = compress_to_vec(main.as_slice(), CompressionLevel::Fastest);
    truncated.truncate(truncated.len() / 2);
    for invalid in [truncated.as_slice(), b"not a Zstandard frame"] {
        assert!(matches!(
            inspect_nup_main_identity(&mut Cursor::new(compressed_fixture(
                invalid,
                main.len() as u64
            ))),
            Err(NupMetadataError::CompressedMain(_))
        ));
    }
    let short = compress_to_vec(nso(80).as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(compressed_fixture(
            &short,
            main.len() as u64
        ))),
        Err(NupMetadataError::ShortCompressedMainHeader)
    ));
}

#[test]
fn rejects_compressed_window_and_block_budget_exhaustion() {
    // Standard frame magic, no content size, 128 MiB window descriptor.
    let oversized_window = [0x28, 0xb5, 0x2f, 0xfd, 0, 0x88];
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(compressed_fixture(&oversized_window, 256))),
        Err(NupMetadataError::CompressedPrefixLimit(
            "64 MiB decoder window"
        ))
    ));

    // The frame advertises a 1 KiB window and never produces a prefix.
    let mut too_many_blocks = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0];
    too_many_blocks.extend_from_slice(&[0; 1025 * 3]);
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(compressed_fixture(&too_many_blocks, 256))),
        Err(NupMetadataError::CompressedPrefixLimit(
            "1,024 Zstandard blocks"
        ))
    ));
}

#[test]
fn rejects_compressed_extent_and_declared_size_mismatch() {
    let main = nso(256);
    let frame = compress_to_vec(main.as_slice(), CompressionLevel::Fastest);
    let mut bytes = compressed_fixture(&frame, main.len() as u64);
    let invalid_length = bytes.len() as u64;
    put_u64(&mut bytes, main_record_offset() + 24, invalid_length);
    seal(&mut bytes);
    let payload_start = main_file_offset(&bytes) as u64;
    let mut reader = AuditedReader::new(bytes, payload_start);
    assert!(matches!(
        inspect_nup_main_identity(&mut reader),
        Err(NupMetadataError::Invalid(
            "main extent has invalid logical size, stored size or physical bounds"
        ))
    ));
    assert!(reader.payload_reads.is_empty());

    // A single-segment frame declares 128 bytes in its header.
    let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 128];
    assert!(matches!(
        inspect_nup_main_identity(&mut Cursor::new(compressed_fixture(&frame, 256))),
        Err(NupMetadataError::Invalid(
            "compressed main frame size disagrees with the file record"
        ))
    ));
}

struct AuditedReader {
    cursor: Cursor<Vec<u8>>,
    payload_start: u64,
    payload_read_limit: u64,
    toc_reads: Vec<(u64, u64)>,
    payload_reads: Vec<(u64, u64)>,
}

impl AuditedReader {
    fn new(bytes: Vec<u8>, payload_start: u64) -> Self {
        Self {
            payload_read_limit: bytes.len() as u64,
            cursor: Cursor::new(bytes),
            payload_start,
            toc_reads: Vec::new(),
            payload_reads: Vec::new(),
        }
    }
}

impl Read for AuditedReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        if start >= self.payload_start {
            assert!(start + buffer.len() as u64 <= self.payload_read_limit);
        }
        let count = self.cursor.read(buffer)? as u64;
        let end = start + count;
        if start
            < HEADER as u64
                + u64::from_le_bytes(self.cursor.get_ref()[0x10..0x18].try_into().unwrap())
            && end > HEADER as u64
        {
            self.toc_reads.push((start.max(HEADER as u64), end));
        }
        if start >= self.payload_start {
            self.payload_reads.push((start, end));
        }
        Ok(count as usize)
    }
}

impl Seek for AuditedReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}
