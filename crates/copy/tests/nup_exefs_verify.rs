include!("nup_main.rs");

#[test]
fn verifies_all_selected_module_bodies_and_reports_npdm_as_unvalidated() {
    let main = nso(128);
    let mut package = fixture(&[b"main", b"subsdk0", b"main.npdm"], &main, 0);
    // main.npdm is excluded from NSO module accounting and is never interpreted.
    let result = oot_copy::nup::verify_nup_exefs(&mut Cursor::new(&mut package)).unwrap();
    assert_eq!(result.module_count, 2);
    assert_eq!(result.stored_bytes, 256);
    assert_eq!(result.logical_bytes, 256);
    assert!(result.npdm_present);
    assert!(!result.npdm_validated);
}

#[test]
fn rejects_a_corrupt_non_main_module_digest() {
    let main = nso(128);
    let mut package = fixture(&[b"main", b"subsdk0"], &main, 0);
    let toc = HEADER;
    let files = toc + TOC_HEADER + TITLE + 3 * DIR;
    package[files + FILE + 32] ^= 1;
    seal(&mut package);
    assert!(matches!(
        oot_copy::nup::verify_nup_exefs(&mut Cursor::new(package)),
        Err(NupMetadataError::MainDigestMismatch)
    ));
}

#[test]
fn verifies_compressed_selected_modules() {
    let main = nso(128);
    let frame = compress_to_vec(Cursor::new(&main), CompressionLevel::Fastest);
    let mut package = fixture(&[b"main", b"subsdk0"], &main, 0);
    let blob = main_file_offset(&package);
    package.truncate(blob);
    package.extend_from_slice(&frame);
    let package_size = package.len() as u64;
    put_u64(&mut package, 0x40, package_size);
    let files = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    for index in 0..2 {
        let at = files + index * FILE;
        put_u64(&mut package, at + 8, main.len() as u64);
        put_u64(&mut package, at + 24, frame.len() as u64);
        package[at + 32..at + 64].copy_from_slice(&Sha256::digest(&main));
        package[at + 64] = 1;
    }
    seal(&mut package);
    let result = oot_copy::nup::verify_nup_exefs(&mut Cursor::new(&mut package)).unwrap();
    assert_eq!(result.module_count, 2);
    assert_eq!(result.compressed_module_count, 2);
}
