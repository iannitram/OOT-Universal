// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Wave 19.4 preflight verifiers wired into `oot-package`:
//! - `R28` `no_game_data::scan_bytes_for_game_data` rejection across Linux, Windows,
//!   macOS, and Android packagers.
//! - Android ELF64 AArch64 16 KiB `PT_LOAD` alignment verification.
//! - macOS Mach-O 64-bit `CPU_TYPE_ARM64` `LC_BUILD_VERSION` (`PLATFORM_MACOS`) verification.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::android::{
    build_unsigned_android_apk_bytes, stage_android_apk_bundle, verify_android_apk_bytes,
    AndroidApkError, AndroidApkInput, AndroidPackageError, AndroidPackageInputs,
};
use oot_package::macos::{stage_macos_app_bundle, MacosPackageError, MacosPackageInputs};
use oot_package::windows::{stage_windows_release_dir, WindowsPackageError, WindowsPackageInput};
use oot_package::{build_package_bytes, verify_package_bytes, PackageError, PackageInput};
use oot_platform_support::macos_build_platform::{
    CPU_TYPE_ARM64, CPU_TYPE_X86_64, LC_BUILD_VERSION, PLATFORM_MACOS,
};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "oot-pkg-preflight-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Builds a synthetic NSO-like magic prefix dynamically so source files never carry literal
/// Switch container magic sequences (`R28`).
fn synthetic_nso_payload() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(128);
    bytes.extend_from_slice(b"NSO");
    bytes.push(b'0');
    bytes.resize(128, 0);
    bytes
}

/// Builds a minimal synthetic ELF64 AArch64 shared object with the given `PT_LOAD` alignment.
fn synthetic_elf64_so(pt_load_align: u64) -> Vec<u8> {
    const EHDR_LEN: usize = 64;
    const PHDR_LEN: usize = 56;
    const PT_LOAD: u32 = 1;
    const EM_AARCH64: u16 = 183;

    let mut bytes = vec![0u8; EHDR_LEN];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2; // ELFCLASS64
    bytes[5] = 1; // ELFDATA2LSB
    bytes[6] = 1; // EV_CURRENT
    bytes[0x10..0x12].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    bytes[0x12..0x14].copy_from_slice(&EM_AARCH64.to_le_bytes());
    bytes[0x20..0x28].copy_from_slice(&(EHDR_LEN as u64).to_le_bytes());
    bytes[0x34..0x36].copy_from_slice(&(EHDR_LEN as u16).to_le_bytes());
    bytes[0x36..0x38].copy_from_slice(&(PHDR_LEN as u16).to_le_bytes());
    bytes[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());

    let mut ph = [0u8; PHDR_LEN];
    ph[..4].copy_from_slice(&PT_LOAD.to_le_bytes());
    ph[48..56].copy_from_slice(&pt_load_align.to_le_bytes());
    bytes.extend_from_slice(&ph);
    bytes
}

/// Builds a minimal synthetic thin 64-bit little-endian Mach-O binary with one `LC_BUILD_VERSION`.
fn synthetic_macho64(cpu: u32, platform: u32, minos: u32, sdk: u32) -> Vec<u8> {
    const HEADER_LEN: usize = 32;
    let mut cmd = vec![0u8; 24];
    cmd[0..4].copy_from_slice(&LC_BUILD_VERSION.to_le_bytes());
    cmd[4..8].copy_from_slice(&24u32.to_le_bytes());
    cmd[8..12].copy_from_slice(&platform.to_le_bytes());
    cmd[12..16].copy_from_slice(&minos.to_le_bytes());
    cmd[16..20].copy_from_slice(&sdk.to_le_bytes());

    let mut out = vec![0u8; HEADER_LEN];
    out[0..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
    out[4..8].copy_from_slice(&cpu.to_le_bytes());
    out[12..16].copy_from_slice(&2u32.to_le_bytes()); // MH_EXECUTE
    out[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds
    out[20..24].copy_from_slice(&(cmd.len() as u32).to_le_bytes());
    out.extend_from_slice(&cmd);
    out
}

#[test]
fn linux_package_rejects_game_data_magic_bytes() {
    let input = PackageInput::new("1.0.0", synthetic_nso_payload());
    let archive = build_package_bytes(&input).expect("builder emits raw archive");
    let err = verify_package_bytes(&archive).expect_err("verifier must reject R28 magic");
    assert!(matches!(
        err,
        PackageError::ForbiddenGameData {
            ref name,
            rule: "NSO0@0x0"
        } if name == "bin/oot-universal"
    ));
}

#[test]
fn windows_package_rejects_game_data_magic_bytes() {
    let dir = TempDir::new("win-r28");
    let out = dir.0.join("release");
    let input = WindowsPackageInput::new("1.0.0", synthetic_nso_payload());
    let err = stage_windows_release_dir(&input, &out).expect_err("verifier must reject R28 magic");
    assert!(matches!(
        err,
        WindowsPackageError::ForbiddenGameData {
            ref name,
            rule: "NSO0@0x0"
        } if name == "oot-universal.exe"
    ));
}

#[test]
fn macos_bundle_rejects_game_data_magic_bytes() {
    let dir = TempDir::new("mac-r28");
    let out = dir.0.join("OOT-Universal.app");
    let input = MacosPackageInputs::new("1.0.0", synthetic_nso_payload());
    let err = stage_macos_app_bundle(&input, &out).expect_err("verifier must reject R28 magic");
    assert!(matches!(
        err,
        MacosPackageError::ForbiddenGameData {
            ref name,
            rule: "NSO0@0x0"
        } if name == "Contents/MacOS/oot-universal"
    ));
}

#[test]
fn android_apk_and_bundle_reject_game_data_magic_bytes() {
    let apk_input = AndroidApkInput::new("1.0.0", b"dex\n035\0".to_vec(), synthetic_nso_payload());
    let apk_bytes = build_unsigned_android_apk_bytes(&apk_input).expect("builder emits raw apk");
    let apk_err = verify_android_apk_bytes(&apk_bytes).expect_err("APK verifier must reject R28");
    assert!(matches!(
        apk_err,
        AndroidApkError::ForbiddenContraband {
            ref path,
            reason: "NSO0@0x0"
        } if path == "lib/arm64-v8a/liboot_launcher.so"
    ));

    let dir = TempDir::new("android-r28");
    let out = dir.0.join("bundle");
    let bundle_input = AndroidPackageInputs::new("1.0.0", synthetic_nso_payload());
    let bundle_err =
        stage_android_apk_bundle(&bundle_input, &out).expect_err("bundle verifier must reject R28");
    assert!(matches!(
        bundle_err,
        AndroidPackageError::ForbiddenContraband {
            ref path,
            reason: "NSO0@0x0"
        } if path == "lib/arm64-v8a/liboot_launcher.so"
    ));
}

#[test]
fn android_apk_and_bundle_enforce_elf64_16k_alignment() {
    let ok_so = synthetic_elf64_so(0x4000);
    let bad_so = synthetic_elf64_so(0x1000);

    let ok_apk = build_unsigned_android_apk_bytes(&AndroidApkInput::new(
        "1.0.0",
        b"dex\n035\0".to_vec(),
        ok_so.clone(),
    ))
    .unwrap();
    assert!(verify_android_apk_bytes(&ok_apk).is_ok());

    let bad_apk = build_unsigned_android_apk_bytes(&AndroidApkInput::new(
        "1.0.0",
        b"dex\n035\0".to_vec(),
        bad_so.clone(),
    ))
    .unwrap();
    let apk_err =
        verify_android_apk_bytes(&bad_apk).expect_err("4 KiB PT_LOAD segment must be rejected");
    assert!(matches!(
        apk_err,
        AndroidApkError::ForbiddenContraband { .. }
    ));

    let dir = TempDir::new("android-elf");
    assert!(stage_android_apk_bundle(
        &AndroidPackageInputs::new("1.0.0", ok_so),
        &dir.0.join("ok-bundle")
    )
    .is_ok());
    let bundle_err = stage_android_apk_bundle(
        &AndroidPackageInputs::new("1.0.0", bad_so),
        &dir.0.join("bad-bundle"),
    )
    .expect_err("4 KiB PT_LOAD segment must be rejected in staged bundle");
    assert!(matches!(
        bundle_err,
        AndroidPackageError::ForbiddenContraband { .. }
    ));
}

#[test]
fn macos_bundle_enforces_macho_arm64_platform_macos() {
    let dir = TempDir::new("mac-macho");
    let minos = (14 << 16) | (2 << 8);
    let sdk = 15 << 16;

    let ok_bin = synthetic_macho64(CPU_TYPE_ARM64, PLATFORM_MACOS, minos, sdk);
    assert!(stage_macos_app_bundle(
        &MacosPackageInputs::new("1.0.0", ok_bin),
        &dir.0.join("ok.app")
    )
    .is_ok());

    let ios_bin = synthetic_macho64(CPU_TYPE_ARM64, 2, 17 << 16, 17 << 16);
    let ios_err = stage_macos_app_bundle(
        &MacosPackageInputs::new("1.0.0", ios_bin),
        &dir.0.join("ios.app"),
    )
    .expect_err("PLATFORM_IOS Mach-O must be rejected");
    assert!(matches!(
        ios_err,
        MacosPackageError::InvalidMachOBinary { ref name, .. }
        if name == "Contents/MacOS/oot-universal"
    ));

    let x86_bin = synthetic_macho64(CPU_TYPE_X86_64, PLATFORM_MACOS, minos, sdk);
    let x86_err = stage_macos_app_bundle(
        &MacosPackageInputs::new("1.0.0", x86_bin),
        &dir.0.join("x86.app"),
    )
    .expect_err("x86_64 Mach-O must be rejected");
    assert!(matches!(
        x86_err,
        MacosPackageError::InvalidMachOBinary { ref name, .. }
        if name == "Contents/MacOS/oot-universal"
    ));
}
