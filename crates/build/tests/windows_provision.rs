// SPDX-License-Identifier: GPL-3.0-only
#![cfg(any(unix, windows))]
//! Unit and integration tests for SHA-256-pinned Windows toolchain & PGO profile provisioning.

use oot_build_probe::{
    provision_windows_relink_toolchain, WindowsProvisionError, WindowsProvisionOptions,
    WindowsRelinkPart, WindowsToolchainLayout, WINDOWS_PROVISION_STAMP_NAME,
    WINDOWS_PROVISION_VERSION, WINDOWS_RELINK_PARTS,
};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn strip_verbatim(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!(
            "oot-win-prov-{tag}-{}-{}-{id}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&raw).unwrap();
        let canon = fs::canonicalize(&raw).unwrap();
        Self(strip_verbatim(&canon))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Pure-Rust stored (method 0) ZIP builder for deterministic offline tests.
/// Each tuple is `(entry_name, bytes, version_made_by, external_attr)`.
fn build_stored_zip(entries: &[(&str, &[u8], u16, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for &(name, data, version_made_by, external_attr) in entries {
        let local_offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;

        // Local file header (30 bytes + name + data).
        out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0_u16.to_le_bytes()); // flags
        out.extend_from_slice(&0_u16.to_le_bytes()); // method = store
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header (46 bytes + name).
        central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        central.extend_from_slice(&version_made_by.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes()); // extra
        central.extend_from_slice(&0_u16.to_le_bytes()); // comment
        central.extend_from_slice(&0_u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0_u16.to_le_bytes()); // internal attr
        central.extend_from_slice(&external_attr.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory record (22 bytes).
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}

fn regular_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let items: Vec<(&str, &[u8], u16, u32)> = entries
        .iter()
        .map(|&(name, data)| (name, data, 0x0314, (0o100644_u32) << 16))
        .collect();
    build_stored_zip(&items)
}

fn write_part_zip(
    local_dir: &Path,
    name: &'static str,
    filename: &'static str,
    strip_prefix: &'static str,
    target_subdir: &'static str,
    entries: &[(&str, &[u8])],
) -> WindowsRelinkPart {
    let bytes = regular_zip(entries);
    fs::write(local_dir.join(filename), &bytes).unwrap();
    WindowsRelinkPart {
        name: Cow::Borrowed(name),
        filename: Cow::Borrowed(filename),
        url: Cow::Borrowed("https://example.invalid/unused.zip"),
        size: bytes.len() as u64,
        sha256: Cow::Owned(sha256_hex(&bytes)),
        strip_prefix: Cow::Borrowed(strip_prefix),
        target_subdir: Cow::Borrowed(target_subdir),
    }
}

#[test]
fn pinned_parts_match_v0_7_9_2_manifest_constants() {
    assert_eq!(WINDOWS_PROVISION_VERSION, "v0.7.9.2");
    assert_eq!(WINDOWS_PROVISION_STAMP_NAME, ".provisioned.v1");
    assert_eq!(WINDOWS_RELINK_PARTS.len(), 5);

    assert_eq!(
        WINDOWS_RELINK_PARTS[0].filename,
        "llvm-mingw-20261104-ucrt-x86_64.zip"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[0].size, 191_037_046);
    assert_eq!(
        WINDOWS_RELINK_PARTS[0].sha256,
        "552191b5754c49a5a20723276a6fc56541ea1922c4c50b7b669022333fc1b40f"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[0].target_subdir, "llvm-mingw");

    assert_eq!(
        WINDOWS_RELINK_PARTS[1].filename,
        "ReLink-python-bd3464ba2b48.zip"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[1].size, 41_598_358);
    assert_eq!(
        WINDOWS_RELINK_PARTS[1].sha256,
        "bd3464ba2b4820b6c80aac326e36bb2056f9010b6e583656f7bdd5476d7e0652"
    );

    assert_eq!(
        WINDOWS_RELINK_PARTS[2].filename,
        "ReLink-cpm-9465e0b00eb8.zip"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[2].size, 16_980_093);
    assert_eq!(
        WINDOWS_RELINK_PARTS[2].sha256,
        "9465e0b00eb8874acb4003aeefc377dd5e60f53ce7ad0b73d7bc7e7987d8b199"
    );

    assert_eq!(
        WINDOWS_RELINK_PARTS[3].filename,
        "ReLink-third_party-c06a60721ab1.zip"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[3].size, 5_694_113);
    assert_eq!(
        WINDOWS_RELINK_PARTS[3].sha256,
        "c06a60721ab122b11cfc5a2bdf7ce7d7b833b3c8297fd40d9cf4b3801e355483"
    );

    assert_eq!(
        WINDOWS_RELINK_PARTS[4].filename,
        "ReLink-app-76a8278bd4ff.zip"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[4].size, 8_540_936);
    assert_eq!(
        WINDOWS_RELINK_PARTS[4].sha256,
        "76a8278bd4ff95e26f0c20b5f021b83bdb24b35d9c7b3f9bad05f8aa50557e0a"
    );
    assert_eq!(WINDOWS_RELINK_PARTS[4].strip_prefix, "ReLink/tools/work/");
    assert_eq!(WINDOWS_RELINK_PARTS[4].target_subdir, "work_profile");
}

#[test]
fn provision_extracts_work_profile_only_reuses_stamp_and_cached_archives() {
    let tmp = TempDir::new("happy");
    let local_dir = tmp.path().join("local-zips");
    let root = tmp.path().join("toolchain");
    fs::create_dir_all(&local_dir).unwrap();

    let parts = vec![
        write_part_zip(
            &local_dir,
            "llvm-mingw",
            "llvm-mingw-test.zip",
            "llvm-mingw-20261104-ucrt-x86_64/",
            "llvm-mingw",
            &[("llvm-mingw-20261104-ucrt-x86_64/bin/clang.exe", b"clang")],
        ),
        write_part_zip(
            &local_dir,
            "python",
            "python-test.zip",
            "ReLink/tools/python/",
            "python",
            &[("ReLink/tools/python/python.exe", b"py")],
        ),
        write_part_zip(
            &local_dir,
            "cpm",
            "cpm-test.zip",
            "ReLink/tools/cpm/",
            "cpm",
            &[(
                "ReLink/tools/cpm/vulkanheaders/v1.4.345/include/vulkan/vulkan.h",
                b"vk",
            )],
        ),
        write_part_zip(
            &local_dir,
            "third_party",
            "third_party-test.zip",
            "ReLink/tools/third_party/",
            "third_party",
            &[("ReLink/tools/third_party/ffx/amd_fidelityfx_vk.dll", b"ffx")],
        ),
        write_part_zip(
            &local_dir,
            "work_profile",
            "app-test.zip",
            "ReLink/tools/work/",
            "work_profile",
            &[
                ("ReLink/ReLink.exe", b"forbidden-launcher-exe"),
                ("ReLink/SDL2.dll", b"forbidden-launcher-dll"),
                ("ReLink/tools/work/pgo.profdata", b"pgo-profile-bytes"),
                ("ReLink/tools/work/sub/hint.dat", b"pgo-sub-bytes"),
            ],
        ),
    ];

    let opts = WindowsProvisionOptions::default()
        .with_parts(parts.clone())
        .with_local_archive_dir(local_dir.clone());
    let mut messages = Vec::new();
    let report = provision_windows_relink_toolchain(
        &root,
        &opts,
        &mut |m| messages.push(m.to_owned()),
        &mut || false,
    )
    .expect("provisioning should succeed");

    assert!(!report.already_provisioned);
    assert_eq!(report.downloaded_parts.len(), 5);
    assert!(report.reused_cached_archives.is_empty());
    assert_eq!(report.extracted_parts.len(), 5);
    assert!(!messages.is_empty());

    let layout = WindowsToolchainLayout::from_root(&root);
    assert_eq!(report.layout, layout);
    assert_eq!(
        fs::read(layout.llvm_mingw_bin.join("clang.exe")).unwrap(),
        b"clang"
    );
    assert_eq!(fs::read(&layout.python_exe).unwrap(), b"py");
    assert_eq!(
        fs::read(layout.work_profile_dir.join("pgo.profdata")).unwrap(),
        b"pgo-profile-bytes"
    );
    assert_eq!(
        fs::read(layout.work_profile_dir.join("sub/hint.dat")).unwrap(),
        b"pgo-sub-bytes"
    );
    // ReLink.exe and launcher SDL2.dll must never appear under work_profile or toolchain root.
    assert!(!layout.work_profile_dir.join("ReLink.exe").exists());
    assert!(!layout.work_profile_dir.join("SDL2.dll").exists());
    assert!(!root.join("ReLink.exe").exists());
    assert!(!root.join("SDL2.dll").exists());
    assert!(layout.stamp_path.is_file());

    // Second run hits `.provisioned.v1` stamp immediately without re-downloading or re-extracting,
    // even if local_archive_dir is removed.
    fs::remove_dir_all(&local_dir).unwrap();
    let cached_report =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap();
    assert!(cached_report.already_provisioned);
    assert!(cached_report.downloaded_parts.is_empty());
    assert!(cached_report.extracted_parts.is_empty());

    // Force re-extraction reuses verified cached archives under `<root>/downloads/`.
    let force_opts = opts.with_force_reextract(true);
    let reextract_report =
        provision_windows_relink_toolchain(&root, &force_opts, &mut |_| {}, &mut || false).unwrap();
    assert!(!reextract_report.already_provisioned);
    assert!(reextract_report.downloaded_parts.is_empty());
    assert_eq!(reextract_report.reused_cached_archives.len(), 5);
    assert_eq!(reextract_report.extracted_parts.len(), 5);
}

#[test]
fn provision_rejects_wrong_size_wrong_sha256_unsafe_zip_and_keeps_errors_path_free() {
    let tmp = TempDir::new("reject");
    let local_dir = tmp.path().join("local-zips");
    let root = tmp.path().join("toolchain");
    fs::create_dir_all(&local_dir).unwrap();

    // 1. Wrong byte size.
    let mut bad_size = write_part_zip(
        &local_dir,
        "work_profile",
        "bad-size.zip",
        "ReLink/tools/work/",
        "work_profile",
        &[("ReLink/tools/work/pgo.profdata", b"data")],
    );
    let actual_size = bad_size.size;
    bad_size.size += 1;
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![bad_size])
        .with_local_archive_dir(local_dir.clone());
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    assert_eq!(
        err,
        WindowsProvisionError::SizeMismatch {
            part: "work_profile".to_owned(),
            expected: actual_size + 1,
            actual: actual_size,
        }
    );
    assert!(
        !err.to_string().contains(tmp.path().to_str().unwrap()),
        "error Display must not leak host path: {err}"
    );
    assert!(!root.join(WINDOWS_PROVISION_STAMP_NAME).exists());

    // 2. Wrong SHA-256.
    let mut bad_sha = write_part_zip(
        &local_dir,
        "work_profile",
        "bad-sha.zip",
        "ReLink/tools/work/",
        "work_profile",
        &[("ReLink/tools/work/pgo.profdata", b"data")],
    );
    bad_sha.sha256 = Cow::Owned("0".repeat(64));
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![bad_sha])
        .with_local_archive_dir(local_dir.clone());
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    assert_eq!(
        err,
        WindowsProvisionError::DigestMismatch {
            part: "work_profile".to_owned(),
        }
    );
    assert!(!err.to_string().contains(tmp.path().to_str().unwrap()));

    // 3. Traversal entry (`..`) in archive.
    let trav_bytes = regular_zip(&[
        ("ReLink/tools/work/ok.dat", b"ok"),
        ("ReLink/tools/work/../../escape.txt", b"boom"),
    ]);
    fs::write(local_dir.join("trav.zip"), &trav_bytes).unwrap();
    let trav_part = WindowsRelinkPart {
        name: Cow::Borrowed("work_profile"),
        filename: Cow::Borrowed("trav.zip"),
        url: Cow::Borrowed("https://example.invalid/trav.zip"),
        size: trav_bytes.len() as u64,
        sha256: Cow::Owned(sha256_hex(&trav_bytes)),
        strip_prefix: Cow::Borrowed("ReLink/tools/work/"),
        target_subdir: Cow::Borrowed("work_profile"),
    };
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![trav_part])
        .with_local_archive_dir(local_dir.clone());
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    assert!(matches!(
        err,
        WindowsProvisionError::UnsafeArchiveEntry { .. }
    ));
    assert!(!err.to_string().contains(tmp.path().to_str().unwrap()));

    // 4. Unix symlink entry under strip_prefix.
    let sym_bytes = build_stored_zip(&[(
        "ReLink/tools/work/link.dat",
        b"/etc/passwd",
        0x0314,
        (0o120777_u32) << 16,
    )]);
    fs::write(local_dir.join("sym.zip"), &sym_bytes).unwrap();
    let sym_part = WindowsRelinkPart {
        name: Cow::Borrowed("work_profile"),
        filename: Cow::Borrowed("sym.zip"),
        url: Cow::Borrowed("https://example.invalid/sym.zip"),
        size: sym_bytes.len() as u64,
        sha256: Cow::Owned(sha256_hex(&sym_bytes)),
        strip_prefix: Cow::Borrowed("ReLink/tools/work/"),
        target_subdir: Cow::Borrowed("work_profile"),
    };
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![sym_part])
        .with_local_archive_dir(local_dir);
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    assert!(matches!(
        err,
        WindowsProvisionError::UnsafeArchiveEntry { .. }
    ));
    assert!(!err.to_string().contains(tmp.path().to_str().unwrap()));

    // 5. Cancellation before start.
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || true).unwrap_err();
    assert_eq!(err, WindowsProvisionError::Cancelled);
}

#[test]
fn provision_rejects_macos_symlink_and_win32_reparse_point_entries() {
    let tmp = TempDir::new("symlink-reparse");
    let local_dir = tmp.path().join("local-zips");
    let root = tmp.path().join("toolchain");
    fs::create_dir_all(&local_dir).unwrap();

    // macOS/Darwin (version_made_by = 0x1314) symlink entry under strip_prefix.
    let darwin_sym_bytes = build_stored_zip(&[(
        "ReLink/tools/work/darwin_link.dat",
        b"/etc/passwd",
        0x1314,
        (0o120777_u32) << 16,
    )]);
    fs::write(local_dir.join("darwin-sym.zip"), &darwin_sym_bytes).unwrap();
    let darwin_part = WindowsRelinkPart {
        name: Cow::Borrowed("work_profile"),
        filename: Cow::Borrowed("darwin-sym.zip"),
        url: Cow::Borrowed("https://example.invalid/darwin-sym.zip"),
        size: darwin_sym_bytes.len() as u64,
        sha256: Cow::Owned(sha256_hex(&darwin_sym_bytes)),
        strip_prefix: Cow::Borrowed("ReLink/tools/work/"),
        target_subdir: Cow::Borrowed("work_profile"),
    };
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![darwin_part])
        .with_local_archive_dir(local_dir.clone());
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    assert!(matches!(
        err,
        WindowsProvisionError::UnsafeArchiveEntry { .. }
    ));
    assert!(!err.to_string().contains(tmp.path().to_str().unwrap()));

    // Win32/NTFS (version_made_by = 0x0a14) reparse point (0x0400) under strip_prefix.
    let reparse_bytes =
        build_stored_zip(&[("ReLink/tools/work/reparse.dat", b"target", 0x0a14, 0x0400)]);
    fs::write(local_dir.join("reparse.zip"), &reparse_bytes).unwrap();
    let reparse_part = WindowsRelinkPart {
        name: Cow::Borrowed("work_profile"),
        filename: Cow::Borrowed("reparse.zip"),
        url: Cow::Borrowed("https://example.invalid/reparse.zip"),
        size: reparse_bytes.len() as u64,
        sha256: Cow::Owned(sha256_hex(&reparse_bytes)),
        strip_prefix: Cow::Borrowed("ReLink/tools/work/"),
        target_subdir: Cow::Borrowed("work_profile"),
    };
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![reparse_part])
        .with_local_archive_dir(local_dir);
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    assert!(matches!(
        err,
        WindowsProvisionError::UnsafeArchiveEntry { .. }
    ));
    assert!(!err.to_string().contains(tmp.path().to_str().unwrap()));
}

#[cfg(unix)]
#[test]
fn provision_redacts_embedded_flag_uri_tilde_and_windows_paths_in_download_errors() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("redact-m10");
    let root = tmp.path().join("toolchain");
    let fake_curl = tmp.path().join("fake-curl.sh");
    let script = concat!(
        "#!/bin/sh\n",
        "echo \"curl failed: --output=/Users/alice/secret.zip file:///Users/alice/archive.zip C:\\Users\\alice\\secret.zip ~/secret/archive.zip\" >&2\n",
        "exit 22\n"
    );
    fs::write(&fake_curl, script).unwrap();
    let mut perms = fs::metadata(&fake_curl).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_curl, perms).unwrap();

    let part = WindowsRelinkPart {
        name: Cow::Borrowed("work_profile"),
        filename: Cow::Borrowed("missing.zip"),
        url: Cow::Borrowed("https://example.invalid/missing.zip"),
        size: 16,
        sha256: Cow::Owned("0".repeat(64)),
        strip_prefix: Cow::Borrowed("ReLink/tools/work/"),
        target_subdir: Cow::Borrowed("work_profile"),
    };
    let opts = WindowsProvisionOptions::default()
        .with_parts(vec![part])
        .with_curl_program(fake_curl);
    let err =
        provision_windows_relink_toolchain(&root, &opts, &mut |_| {}, &mut || false).unwrap_err();
    let rendered = err.to_string();
    for leak in [
        "/Users/alice",
        "secret.zip",
        "archive.zip",
        "file://",
        "C:\\Users",
        "~/secret",
    ] {
        assert!(
            !rendered.contains(leak),
            "M10 leak {leak:?} found in error Display: {rendered}"
        );
    }
    assert!(
        rendered.contains("--output=<path>"),
        "expected safe flag prefix to be preserved in: {rendered}"
    );
    assert!(
        rendered.contains("failed:"),
        "expected normal colon word to be preserved in: {rendered}"
    );
}
