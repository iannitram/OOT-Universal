use std::path::Path;

use oot_platform_support::android_saf_copy::{
    check_saf_free_space, plan_saf_copy, sanitize_display_name, verify_copied_bytes, SafCopyError,
    SafUriKey, MAX_SAF_DISPLAY_NAME_BYTES, SAF_DIGEST_HEX_LEN, SAF_FREE_SPACE_RESERVE_BYTES,
};

#[test]
fn formats_and_parses_16_char_lowercase_hex_uri_keys_without_external_crypto() {
    let mut sha256 = [0xAAu8; 32];
    sha256[..8].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]);
    let from_sha = SafUriKey::from_sha256(&sha256);
    assert_eq!(from_sha.as_str(), "0123456789abcdef");
    assert_eq!(from_sha.as_bytes().len(), SAF_DIGEST_HEX_LEN);
    assert_eq!(from_sha.to_string(), "0123456789abcdef");

    let from_u64 = SafUriKey::from_u64_be(0x0123_4567_89AB_CDEF);
    assert_eq!(from_u64, from_sha);

    let parsed = SafUriKey::parse_hex("0123456789abcdef").unwrap();
    assert_eq!(parsed, from_sha);

    for bad in [
        "",
        "0123456789abcde",
        "0123456789abcdef0",
        "0123456789ABCDEF",
        "0123456789abcdeg",
        "01234567-9abcdef",
    ] {
        assert_eq!(
            SafUriKey::parse_hex(bad),
            Err(SafCopyError::InvalidDigestHex),
            "expected InvalidDigestHex for {bad:?}"
        );
    }
}

#[test]
fn enforces_exact_two_gib_reserve_with_overflow_safe_u64_arithmetic() {
    assert_eq!(SAF_FREE_SPACE_RESERVE_BYTES, 2 * 1024 * 1024 * 1024);
    assert_eq!(
        check_saf_free_space(1024, SAF_FREE_SPACE_RESERVE_BYTES + 1024),
        Ok(0)
    );
    assert_eq!(
        check_saf_free_space(0, SAF_FREE_SPACE_RESERVE_BYTES + 4096),
        Ok(4096)
    );
    assert_eq!(
        check_saf_free_space(1024, SAF_FREE_SPACE_RESERVE_BYTES + 1023),
        Err(SafCopyError::InsufficientFreeSpace {
            expected_bytes: 1024,
            reserve_bytes: SAF_FREE_SPACE_RESERVE_BYTES,
            required_bytes: SAF_FREE_SPACE_RESERVE_BYTES + 1024,
            usable_free_bytes: SAF_FREE_SPACE_RESERVE_BYTES + 1023,
        })
    );
    assert_eq!(
        check_saf_free_space(u64::MAX, u64::MAX),
        Err(SafCopyError::SizeOverflow)
    );
    assert_eq!(
        check_saf_free_space(u64::MAX - SAF_FREE_SPACE_RESERVE_BYTES + 1, u64::MAX),
        Err(SafCopyError::SizeOverflow)
    );
    assert_eq!(
        check_saf_free_space(u64::MAX - SAF_FREE_SPACE_RESERVE_BYTES, u64::MAX),
        Ok(0)
    );
}

#[test]
fn validates_display_filenames_rejecting_unsafe_segments_separators_nuls_and_overlong_names() {
    assert_eq!(
        sanitize_display_name("  bundle-v1.bin  "),
        Ok("bundle-v1.bin")
    );
    let max_name = "a".repeat(MAX_SAF_DISPLAY_NAME_BYTES);
    assert_eq!(sanitize_display_name(&max_name), Ok(max_name.as_str()));

    assert_eq!(
        sanitize_display_name(""),
        Err(SafCopyError::EmptyDisplayName)
    );
    assert_eq!(
        sanitize_display_name("    "),
        Err(SafCopyError::EmptyDisplayName)
    );
    assert_eq!(
        sanitize_display_name("."),
        Err(SafCopyError::DotSegmentName)
    );
    assert_eq!(
        sanitize_display_name(" .. "),
        Err(SafCopyError::DotSegmentName)
    );
    assert_eq!(
        sanitize_display_name("../escape.bin"),
        Err(SafCopyError::PathSeparatorInName)
    );
    assert_eq!(
        sanitize_display_name(r"dir\escape.bin"),
        Err(SafCopyError::PathSeparatorInName)
    );
    assert_eq!(
        sanitize_display_name("bad\0name.bin"),
        Err(SafCopyError::NulByteInName)
    );
    assert_eq!(
        sanitize_display_name("\0leading.bin"),
        Err(SafCopyError::NulByteInName)
    );
    assert_eq!(
        sanitize_display_name("bad\nname.bin"),
        Err(SafCopyError::ControlCharacterInName)
    );
    assert_eq!(
        sanitize_display_name("bad\x7fname.bin"),
        Err(SafCopyError::ControlCharacterInName)
    );

    let too_long = "a".repeat(MAX_SAF_DISPLAY_NAME_BYTES + 1);
    assert_eq!(
        sanitize_display_name(&too_long),
        Err(SafCopyError::DisplayNameTooLong {
            len_bytes: MAX_SAF_DISPLAY_NAME_BYTES + 1,
            max_bytes: MAX_SAF_DISPLAY_NAME_BYTES,
        })
    );
}

#[test]
fn derives_deterministic_sibling_staging_part_and_picked_final_paths() {
    let key = SafUriKey::from_prefix_bytes([0xde, 0xad, 0xbe, 0xef, 0x00, 0x11, 0x22, 0x33]);
    let expected = 64 * 1024 * 1024;
    let usable = SAF_FREE_SPACE_RESERVE_BYTES + expected + 512;
    let plan = plan_saf_copy(key, "  synthetic-archive.pkg ", expected, usable).unwrap();

    assert_eq!(plan.sanitized_name, "synthetic-archive.pkg");
    assert_eq!(
        plan.final_rel_path,
        Path::new("picked")
            .join("deadbeef00112233")
            .join("synthetic-archive.pkg")
    );
    assert_eq!(
        plan.staging_rel_path,
        Path::new("picked")
            .join("deadbeef00112233")
            .join("synthetic-archive.pkg.part")
    );
    assert_eq!(plan.staging_rel_path.parent(), plan.final_rel_path.parent());
    assert_eq!(plan.headroom_after_reserve_bytes, 512);
}

#[test]
fn detects_silent_stream_truncation_and_oversize_writes() {
    let key = SafUriKey::from_u64_be(0x1122_3344_5566_7788);
    let plan = plan_saf_copy(
        key,
        "fixture.dat",
        10_000,
        SAF_FREE_SPACE_RESERVE_BYTES + 10_000,
    )
    .unwrap();

    assert_eq!(plan.verify_written_bytes(10_000), Ok(10_000));
    assert_eq!(
        plan.verify_written_bytes(9_750),
        Err(SafCopyError::ShortCopy {
            expected_bytes: 10_000,
            written_bytes: 9_750,
            short_by: 250,
        })
    );
    assert_eq!(
        plan.verify_written_bytes(10_004),
        Err(SafCopyError::OversizeCopy {
            expected_bytes: 10_000,
            written_bytes: 10_004,
            extra_bytes: 4,
        })
    );
    assert_eq!(verify_copied_bytes(None, 4_096), Ok(4_096));
    assert!(plan
        .verify_written_bytes(9_750)
        .unwrap_err()
        .to_string()
        .contains("250 bytes"));
}
