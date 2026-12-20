// SPDX-License-Identifier: GPL-3.0-only
//! Tests for deterministic Linux application package building and strict
//! non-executing USTAR verification (F8).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::{
    build_package_bytes, verify_package_bytes, verify_package_file, write_package_file,
    PackageError, PackageInput, EMBEDDED_NOTICE, LAUNCHER_MEMBER, MANIFEST_MEMBER,
    MAX_NOTICE_BYTES, NOTICE_MEMBER, PACKAGE_ARTIFACT_ID, PACKAGE_FORMAT_VERSION,
    R28_RENDERER_NOTE, STEAM_BIN_MEMBER,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "oot-package-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_input(version: &str) -> PackageInput {
    let mut input = PackageInput::new(version, b"#!/bin/sh\necho oot-universal\n".to_vec());
    input.steam_bin = Some(b"fake-oot-steam-binary".to_vec());
    input
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let formatted = format!("{value:0width$o}");
    assert_eq!(formatted.len(), width);
    field[..width].copy_from_slice(formatted.as_bytes());
    field[width] = 0;
}

fn finish_ustar_header(header: &mut [u8; 512]) {
    header[148..156].fill(b' ');
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let checksum = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(checksum.as_bytes());
}

fn make_raw_ustar_member(name: &[u8], mode: u32, typeflag: u8, payload: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 512];
    assert!(name.len() <= 100);
    header[..name.len()].copy_from_slice(name);
    write_octal(&mut header[100..108], u64::from(mode));
    write_octal(&mut header[108..116], 0);
    write_octal(&mut header[116..124], 0);
    write_octal(&mut header[124..136], payload.len() as u64);
    write_octal(&mut header[136..148], 0);
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    finish_ustar_header(&mut header);

    let mut out = header.to_vec();
    out.extend_from_slice(payload);
    let rem = payload.len() % 512;
    if rem != 0 {
        out.resize(out.len() + (512 - rem), 0);
    }
    out
}

fn finish_raw_tar(mut members_bytes: Vec<u8>) -> Vec<u8> {
    members_bytes.extend_from_slice(&[0u8; 1024]);
    members_bytes
}

#[test]
fn build_is_byte_for_byte_deterministic_and_verifies() {
    let input = sample_input("0.1.0");
    let first = build_package_bytes(&input).unwrap();
    let second = build_package_bytes(&input).unwrap();
    assert_eq!(first, second);

    let verified = verify_package_bytes(&first).unwrap();
    assert_eq!(verified.format_version, PACKAGE_FORMAT_VERSION);
    assert_eq!(verified.package_id, PACKAGE_ARTIFACT_ID);
    assert_eq!(verified.app_version, "0.1.0");
    assert_eq!(verified.r28_note, R28_RENDERER_NOTE);
    assert_eq!(
        verified.member(LAUNCHER_MEMBER).unwrap().bytes,
        input.launcher
    );
    assert_eq!(
        verified.member(STEAM_BIN_MEMBER).unwrap().bytes,
        input.steam_bin.unwrap()
    );
    assert_eq!(
        verified.member(NOTICE_MEMBER).unwrap().bytes,
        EMBEDDED_NOTICE.as_bytes()
    );
    assert_eq!(verified.icons().len(), 3);
}

#[test]
fn write_and_verify_file_round_trip_without_executing() {
    let scratch = Scratch::new("roundtrip");
    let marker = scratch.0.join("executed.marker");
    // Even if the launcher payload is an executable shell script that would touch
    // `marker`, verifying the package must NEVER execute anything.
    let script = format!("#!/bin/sh\ntouch {}\n", marker.display());
    let input = PackageInput::new("1.0.0", script.into_bytes());
    let archive_path = scratch.0.join("app.tar");

    let built = write_package_file(&input, &archive_path).unwrap();
    let verified = verify_package_file(&archive_path).unwrap();
    assert_eq!(built, verified);
    assert!(
        !marker.exists(),
        "verifier must never execute archive contents"
    );
}

#[test]
fn rejects_invalid_versions_and_empty_or_invalid_inputs() {
    assert!(matches!(
        build_package_bytes(&PackageInput::new("../bad", b"bin".to_vec())),
        Err(PackageError::InvalidVersion(_))
    ));
    assert!(matches!(
        build_package_bytes(&PackageInput::new("current", b"bin".to_vec())),
        Err(PackageError::InvalidVersion(_))
    ));
    assert!(matches!(
        build_package_bytes(&PackageInput::new("1.0.0", Vec::new())),
        Err(PackageError::EmptyPayload(LAUNCHER_MEMBER))
    ));

    let mut bad_icon = PackageInput::new("1.0.0", b"bin".to_vec());
    bad_icon.icons = vec![(48, b"not a png at all, even if long enough".to_vec())];
    assert!(matches!(
        build_package_bytes(&bad_icon),
        Err(PackageError::InvalidIcon(48))
    ));
}

#[test]
fn rejects_symlinks_hardlinks_directories_and_pax_headers() {
    let valid = build_package_bytes(&PackageInput::new("1.0.0", b"launcher".to_vec())).unwrap();
    for (typeflag, label) in [
        (b'2', "symlink"),
        (b'1', "hardlink"),
        (b'5', "directory"),
        (b'3', "char dev"),
        (b'6', "fifo"),
        (b'x', "pax header"),
        (b'L', "gnu longname"),
    ] {
        let mut rogue = make_raw_ustar_member(b"bin/oot-universal", 0o755, typeflag, b"");
        if typeflag == b'2' || typeflag == b'1' {
            rogue[157..165].copy_from_slice(b"/etc/foo");
            let mut h: [u8; 512] = rogue[..512].try_into().unwrap();
            finish_ustar_header(&mut h);
            rogue[..512].copy_from_slice(&h);
        }
        let mut combined = rogue;
        combined.extend_from_slice(&valid);
        let err = verify_package_bytes(&combined).unwrap_err();
        assert!(
            matches!(err, PackageError::ForbiddenLinkOrSpecial(_)),
            "{label}: got {err:?}"
        );
    }
}

#[test]
fn rejects_path_traversal_and_unlisted_entries_including_relink_vk_so() {
    for bad_name in [
        "../bin/oot-universal",
        "bin/../../etc/passwd",
        "/bin/oot-universal",
        "./bin/oot-universal",
        "bin//oot-universal",
        "bin\\oot-universal",
    ] {
        let raw = finish_raw_tar(make_raw_ustar_member(
            bad_name.as_bytes(),
            0o755,
            b'0',
            b"payload",
        ));
        let err = verify_package_bytes(&raw).unwrap_err();
        assert!(
            matches!(err, PackageError::PathTraversal(_)),
            "{bad_name}: got {err:?}"
        );
    }

    // Provisional R28: prebuilt relink_vk.so must be rejected explicitly.
    for renderer_path in ["relink_vk.so", "bin/relink_vk.so", "lib/relink_vk.so"] {
        let raw = finish_raw_tar(make_raw_ustar_member(
            renderer_path.as_bytes(),
            0o755,
            b'0',
            b"ELF",
        ));
        let err = verify_package_bytes(&raw).unwrap_err();
        assert!(
            matches!(err, PackageError::ForbiddenPrebuiltRenderer(_)),
            "{renderer_path}: got {err:?}"
        );
    }

    // Any other unlisted entry is rejected.
    let extra = finish_raw_tar(make_raw_ustar_member(b"extra/file.txt", 0o644, b'0', b"hi"));
    assert!(matches!(
        verify_package_bytes(&extra),
        Err(PackageError::UnexpectedMember(_))
    ));
}

#[test]
fn rejects_tampered_payload_digest_size_mode_and_notice() {
    let mut bytes =
        build_package_bytes(&PackageInput::new("1.0.0", b"launcher-bytes".to_vec())).unwrap();
    // Locate the launcher bytes inside the archive and flip one byte.
    let needle = b"launcher-bytes";
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("launcher payload in archive");
    bytes[pos] ^= 0xff;
    assert!(matches!(
        verify_package_bytes(&bytes),
        Err(PackageError::DigestMismatch { .. })
    ));

    // Craft an archive with wrong mode for bin/oot-universal (0o644 instead of 0o755).
    let wrong_mode = finish_raw_tar(make_raw_ustar_member(
        LAUNCHER_MEMBER.as_bytes(),
        0o644,
        b'0',
        b"abc",
    ));
    assert!(matches!(
        verify_package_bytes(&wrong_mode),
        Err(PackageError::UnexpectedMode { .. })
    ));

    // Craft an archive whose licenses/NOTICE.txt has a valid manifest hash/size
    // but modified text -> must fail NoticeMismatch!
    let launcher = b"launcher".to_vec();
    let fake_notice = b"tampered notice".to_vec();
    let manifest_text = format!(
        "format_version=1\n\
         package_id={PACKAGE_ARTIFACT_ID}\n\
         app_version=1.0.0\n\
         r28_note={R28_RENDERER_NOTE}\n\
         file_count=2\n\
         file.0.path={LAUNCHER_MEMBER}\n\
         file.0.mode=0755\n\
         file.0.size={}\n\
         file.0.sha256={}\n\
         file.1.path={NOTICE_MEMBER}\n\
         file.1.mode=0644\n\
         file.1.size={}\n\
         file.1.sha256={}\n",
        launcher.len(),
        sha256_hex_for_test(&launcher),
        fake_notice.len(),
        sha256_hex_for_test(&fake_notice),
    );
    let mut combined = Vec::new();
    combined.extend_from_slice(&make_raw_ustar_member(
        MANIFEST_MEMBER.as_bytes(),
        0o644,
        b'0',
        manifest_text.as_bytes(),
    ));
    combined.extend_from_slice(&make_raw_ustar_member(
        LAUNCHER_MEMBER.as_bytes(),
        0o755,
        b'0',
        &launcher,
    ));
    combined.extend_from_slice(&make_raw_ustar_member(
        NOTICE_MEMBER.as_bytes(),
        0o644,
        b'0',
        &fake_notice,
    ));
    let tar = finish_raw_tar(combined);
    assert!(matches!(
        verify_package_bytes(&tar),
        Err(PackageError::NoticeMismatch)
    ));
}

#[test]
fn rejects_corrupt_tar_headers_nonzero_padding_and_trailing_garbage() {
    let bytes = build_package_bytes(&PackageInput::new("1.0.0", b"launcher".to_vec())).unwrap();

    // Truncated archive.
    assert!(matches!(
        verify_package_bytes(&bytes[..bytes.len() - 512]),
        Err(PackageError::InvalidTar(_))
    ));

    // Trailing garbage after two EOF zero blocks.
    let mut with_trailer = bytes.clone();
    with_trailer.extend_from_slice(&[0u8; 512]);
    assert!(matches!(
        verify_package_bytes(&with_trailer),
        Err(PackageError::InvalidTar(_))
    ));

    // Nonzero padding byte in manifest block (manifest is between 512 and 1024 bytes, so 1535 is padding).
    let verified = verify_package_bytes(&bytes).unwrap();
    let manifest_end = 512 + verified.manifest_bytes.len();
    let pad_offset = 512 + verified.manifest_bytes.len().div_ceil(512) * 512 - 1;
    assert!(pad_offset >= manifest_end);
    let mut bad_pad = bytes.clone();
    bad_pad[pad_offset] = 0x01;
    assert!(matches!(
        verify_package_bytes(&bad_pad),
        Err(PackageError::InvalidTar(_))
    ));

    // Bad header checksum.
    let mut bad_sum = bytes;
    bad_sum[150] ^= 0x01;
    assert!(matches!(
        verify_package_bytes(&bad_sum),
        Err(PackageError::InvalidTar(_))
    ));
}

#[cfg(unix)]
#[test]
fn verify_package_file_refuses_symlink_to_valid_archive() {
    let scratch = Scratch::new("symlink-archive");
    let real_tar = scratch.0.join("real.tar");
    let link_tar = scratch.0.join("link.tar");
    write_package_file(&PackageInput::new("1.0.0", b"launcher".to_vec()), &real_tar).unwrap();
    std::os::unix::fs::symlink(&real_tar, &link_tar).unwrap();
    assert!(matches!(
        verify_package_file(&link_tar),
        Err(PackageError::Io(_))
    ));
}

fn sha256_hex_for_test(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let d = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in d {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[test]
fn embedded_notice_covers_shipped_rust_and_redtunic_dependencies() {
    assert!(
        EMBEDDED_NOTICE.len() <= MAX_NOTICE_BYTES,
        "EMBEDDED_NOTICE exceeds MAX_NOTICE_BYTES ({} > {})",
        EMBEDDED_NOTICE.len(),
        MAX_NOTICE_BYTES
    );
    for required in [
        "bin/oot-universal",
        "oot-launcher",
        "bin/oot-steam",
        "bin/oot-install",
        "ruzstd",
        "Copyright (c) 2019 Moritz Borcherding",
        "Permission is hereby granted, free of charge",
        "twox-hash",
        "sha2",
        "digest",
        "block-buffer",
        "crypto-common",
        "cpufeatures",
        "generic-array",
        "typenum",
        "cfg-if",
        "serde",
        "serde_core",
        "serde_json",
        "itoa",
        "zmij",
        "memchr",
        "libc",
        "RedTunic",
        "GPL-3.0-or-later",
        "BananaNative",
    ] {
        assert!(
            EMBEDDED_NOTICE.contains(required),
            "licenses/NOTICE.txt missing shipped binary dependency entry: {required}"
        );
    }
}

#[test]
fn packages_and_verifies_optional_launcher_ui_bin_up_to_nine_members() {
    use oot_package::LAUNCHER_UI_BIN_MEMBER;

    let mut input = PackageInput::new("1.2.3", b"#!/bin/sh\nexit 0\n".to_vec())
        .with_launcher_ui_bin(b"#!/bin/sh\necho ui\n".to_vec());
    input.steam_bin = Some(b"#!/bin/sh\necho steam\n".to_vec());
    input.install_bin = Some(b"#!/bin/sh\necho install\n".to_vec());

    let archive = build_package_bytes(&input).unwrap();
    let archive_repeat = build_package_bytes(&input).unwrap();
    assert_eq!(
        archive, archive_repeat,
        "archive with launcher_ui_bin must remain byte-deterministic"
    );
    let without_ui = PackageInput::new("1.2.3", b"#!/bin/sh\nexit 0\n".to_vec());
    assert!(
        verify_package_bytes(&build_package_bytes(&without_ui).unwrap())
            .unwrap()
            .member(LAUNCHER_UI_BIN_MEMBER)
            .is_none()
    );
    let verified = verify_package_bytes(&archive).unwrap();
    // 4 binaries + NOTICE.txt + 3 icons = 8? Wait: 4 binaries + 1 NOTICE + 3 icons = 8, or wait:
    // Let's check exact count: bin/oot-install, bin/oot-launcher-ui, bin/oot-steam, bin/oot-universal,
    // icons 48, 128, 256, licenses/NOTICE.txt => 8 members! (And if 4 icons or up to 9 allowed, 8 <= 9!)
    assert_eq!(verified.members.len(), 8);
    let ui_member = verified
        .member(LAUNCHER_UI_BIN_MEMBER)
        .expect("bin/oot-launcher-ui member present");
    assert_eq!(ui_member.mode, 0o755);
    assert_eq!(ui_member.bytes, b"#!/bin/sh\necho ui\n");

    // Empty launcher_ui_bin is rejected.
    let empty_ui =
        PackageInput::new("1.2.3", b"launcher".to_vec()).with_launcher_ui_bin(Vec::new());
    assert!(matches!(
        build_package_bytes(&empty_ui),
        Err(PackageError::EmptyPayload(LAUNCHER_UI_BIN_MEMBER))
    ));
}

#[cfg(unix)]
#[test]
fn oot_install_cli_packages_and_installs_launcher_ui_bin_with_0755_mode() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let scratch = Scratch::new("cli-launcher-ui");
    let launcher_file = scratch.0.join("oot-universal");
    let ui_file = scratch.0.join("oot-launcher-ui");
    let archive_file = scratch.0.join("pkg.tar");
    let xdg_data = scratch.0.join("xdg-data");
    let home_dir = scratch.0.join("home");
    std::fs::create_dir_all(&xdg_data).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(&launcher_file, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(&ui_file, b"#!/bin/sh\necho ui-ran\n").unwrap();

    let pkg_out = Command::new(env!("CARGO_BIN_EXE_oot-install"))
        .args([
            "package",
            "--version",
            "1.4.0",
            "--launcher",
            launcher_file.to_str().unwrap(),
            "--launcher-ui-bin",
            ui_file.to_str().unwrap(),
            "--output",
            archive_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(pkg_out.status.success(), "{pkg_out:?}");

    let inst_out = Command::new(env!("CARGO_BIN_EXE_oot-install"))
        .args([
            "install",
            "--archive",
            archive_file.to_str().unwrap(),
            "--xdg-data-home",
            xdg_data.to_str().unwrap(),
            "--home",
            home_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(inst_out.status.success(), "{inst_out:?}");

    let layout = oot_platform_support::linux_install::LinuxInstallLayout::resolve(
        Some(xdg_data.as_os_str()),
        Some(home_dir.as_os_str()),
    )
    .unwrap();
    let installed_ui = layout
        .current_link()
        .join(oot_package::LAUNCHER_UI_BIN_MEMBER);
    let meta = std::fs::symlink_metadata(&installed_ui).unwrap();
    assert!(meta.is_file() && !meta.file_type().is_symlink());
    assert_eq!(meta.permissions().mode() & 0o777, 0o755);
    assert_eq!(
        oot_platform_support::linux_install::LAUNCHER_NAME,
        "oot-universal"
    );
}

#[test]
fn linux_package_bundles_save_relay_and_verifies_sha256_sidecar() {
    let relay_bytes = b"\x7fELF-fake-save-relay-linux".to_vec();
    let input = PackageInput::new("1.2.3", b"launcher-bytes".to_vec())
        .with_save_relay_bin(relay_bytes.clone());
    let archive = build_package_bytes(&input).expect("build linux package with save-relay");
    let verified = verify_package_bytes(&archive).expect("verify linux package with save-relay");

    let bin_member = verified
        .member(oot_package::SAVE_RELAY_BIN_MEMBER)
        .expect("bin/save-relay member");
    assert_eq!(bin_member.mode, 0o755);
    assert_eq!(bin_member.bytes, relay_bytes);

    let sidecar_member = verified
        .member(oot_package::SAVE_RELAY_SHA256_MEMBER)
        .expect("bin/save-relay.sha256 member");
    assert_eq!(sidecar_member.mode, 0o644);
    assert_eq!(
        sidecar_member.bytes,
        format!("{}\n", bin_member.sha256).into_bytes()
    );
}
