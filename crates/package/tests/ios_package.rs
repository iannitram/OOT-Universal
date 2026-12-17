// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Integration tests for deterministic iOS `.ipa` ZIP packaging/verification,
//! `R28`/`M10` contraband rejection, `M19` save-backup-gated re-sign orchestration,
//! and `oot-install` `package-ios`/`verify-ios`/`plan-ios-signing` CLI commands.
//!
//! Physical iPhone/iPad `devicectl` install and 7-day renewal on real hardware
//! remain gated on `M17`.

use oot_package::macos::{
    build_ios_ipa_bytes, resign_ios_with_verified_backup, verify_ios_ipa_bytes,
    verify_ios_ipa_file, write_ios_ipa_file, IosIpaError, IosIpaInput, IOS_BINARY_MEMBER,
    IOS_INFO_PLIST_MEMBER, IOS_IPA_PACKAGE_FORMAT, IOS_NOTICE_MEMBER,
};
use oot_platform_support::apple_signing::{
    IosResignRequest, SigningCommandOutput, SigningCommandRequest, SigningCommandRunner,
    SigningRunnerError,
};
use oot_platform_support::macos_paths::MacosReleaseVerifyError;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = base.join(format!("oot-ios-pkg-{label}-{nanos}-{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct FakeRunner {
    responses: VecDeque<Result<SigningCommandOutput, SigningRunnerError>>,
    calls: usize,
}

impl SigningCommandRunner for FakeRunner {
    fn run(
        &mut self,
        _req: &SigningCommandRequest,
    ) -> Result<SigningCommandOutput, SigningRunnerError> {
        self.calls += 1;
        self.responses.pop_front().expect("fake runner exhausted")
    }
}

fn ok_out() -> Result<SigningCommandOutput, SigningRunnerError> {
    Ok(SigningCommandOutput {
        exit_code: 0,
        stdout: "ok".to_owned(),
        stderr: String::new(),
        timed_out: false,
    })
}

#[test]
fn ios_ipa_is_byte_for_byte_deterministic_and_verifies_cleanly() {
    let input = IosIpaInput::new("0.2.0", b"fake-arm64-macho-binary".to_vec())
        .with_mobileprovision(b"fake-mobileprovision-cms".to_vec())
        .with_icon_iphone(b"\x89PNG\r\n\x1a\niphone".to_vec())
        .with_icon_ipad(b"\x89PNG\r\n\x1a\nipad".to_vec());

    let ipa1 = build_ios_ipa_bytes(&input).unwrap();
    let ipa2 = build_ios_ipa_bytes(&input).unwrap();
    assert_eq!(
        ipa1, ipa2,
        "deterministic .ipa bytes must match bit-for-bit"
    );

    let verified = verify_ios_ipa_bytes(&ipa1).unwrap();
    assert_eq!(verified.package_id, IOS_IPA_PACKAGE_FORMAT);
    assert_eq!(verified.app_version, "0.2.0");
    assert!(verified.members.contains_key(IOS_INFO_PLIST_MEMBER));
    assert!(verified.members.contains_key(IOS_BINARY_MEMBER));
    assert!(verified.members.contains_key(IOS_NOTICE_MEMBER));
    assert_eq!(verified.members.len(), 6);

    let dir = TempDir::new("ipa-file");
    let out_path = dir.path().join("OOT-Universal.ipa");
    let written = write_ios_ipa_file(&input, &out_path).unwrap();
    let reloaded = verify_ios_ipa_file(&out_path).unwrap();
    assert_eq!(written.manifest_sha256, reloaded.manifest_sha256);
}

#[test]
fn verify_ios_ipa_rejects_corrupted_crc_and_tampered_bytes() {
    let input = IosIpaInput::new("0.2.0", b"macho-payload-12345".to_vec());
    let mut ipa = build_ios_ipa_bytes(&input).unwrap();
    let pos = ipa
        .windows(b"macho-payload-12345".len())
        .position(|w| w == b"macho-payload-12345")
        .expect("payload bytes present in stored zip");
    ipa[pos] ^= 0xFF;

    let err = verify_ios_ipa_bytes(&ipa).unwrap_err();
    assert!(matches!(err, IosIpaError::InvalidZip(_)));
}

#[test]
fn verify_ios_ipa_rejects_r28_contraband_injected_into_zip() {
    // Construct a minimal stored ZIP containing a forbidden R28 prebuilt dylib alongside required files.
    let mut entries: Vec<(String, Vec<u8>)> = vec![
        (
            "Payload/OOT-Universal.app/Info.plist".to_owned(),
            b"<plist><dict></dict></plist>".to_vec(),
        ),
        (
            "Payload/OOT-Universal.app/NOTICE.txt".to_owned(),
            b"notice".to_vec(),
        ),
        (
            "Payload/OOT-Universal.app/OOT-Universal".to_owned(),
            b"bin".to_vec(),
        ),
        (
            "Payload/OOT-Universal.app/package.manifest".to_owned(),
            b"manifest".to_vec(),
        ),
        (
            "Payload/OOT-Universal.app/librelink_game.dylib".to_owned(),
            b"forbidden-prebuilt".to_vec(),
        ),
    ];
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    let mut zip = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in &entries {
        let off = zip.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        let nlen = name.len() as u16;
        zip.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0x0021u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&nlen.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd.extend_from_slice(&0x0314u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0x0021u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&nlen.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&((0o100_644u32) << 16).to_le_bytes());
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = zip.len() as u32;
    let cd_len = cd.len() as u32;
    let count = entries.len() as u16;
    zip.extend_from_slice(&cd);
    zip.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&cd_len.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());

    let err = verify_ios_ipa_bytes(&zip).unwrap_err();
    assert!(
        matches!(
            err,
            IosIpaError::Allowlist(MacosReleaseVerifyError::ForbiddenContraband(_))
        ),
        "expected R28 contraband rejection, got {err:?}"
    );
}

#[test]
fn resign_ios_with_verified_backup_creates_m19_backup_before_signing() {
    let dir = TempDir::new("m19-resign");
    let container = dir.path().join("AppContainer");
    let saves = container
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal")
        .join("saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("save0.sav"), b"player-progress-bytes").unwrap();

    let app_bundle = dir.path().join("OOT-Universal.app");
    fs::create_dir_all(&app_bundle).unwrap();

    let req = IosResignRequest {
        app_bundle_dir: app_bundle,
        base_bundle_id: "io.github.iannitram.oot-universal".to_owned(),
        team_id: "TEAM123456".to_owned(),
        device_udid: "00008120-0011223344556677".to_owned(),
        staged_mobileprovision: None,
        signing_identity: "Apple Development".to_owned(),
        timeout_secs: 60,
    };

    let mut runner = FakeRunner {
        responses: vec![ok_out(), ok_out()].into(),
        calls: 0,
    };
    let outcome = resign_ios_with_verified_backup(&container, None, &req, &mut runner).unwrap();
    assert!(outcome.report.installed);
    assert_eq!(runner.calls, 2);
    let backup_root = outcome
        .save_backup_root
        .expect("M19 must create a verified save backup when saves exist");
    assert!(backup_root.is_dir());
}

#[test]
fn oot_install_cli_package_verify_and_plan_ios_subcommands_work() {
    let dir = TempDir::new("cli-ios");
    let bin_in = dir.path().join("OOT-Universal");
    fs::write(&bin_in, b"stub-ios-binary-payload").unwrap();
    let ipa_out = dir.path().join("out.ipa");

    let exe = env!("CARGO_BIN_EXE_oot-install");
    let pkg = Command::new(exe)
        .args([
            "package-ios",
            "--version",
            "0.2.0",
            "--launcher",
            bin_in.to_str().unwrap(),
            "--output",
            ipa_out.to_str().unwrap(),
        ])
        .output()
        .expect("run oot-install package-ios");
    assert!(
        pkg.status.success(),
        "package-ios failed: {}",
        String::from_utf8_lossy(&pkg.stderr)
    );
    assert!(ipa_out.is_file());

    let ver = Command::new(exe)
        .args(["verify-ios", "--ipa", ipa_out.to_str().unwrap()])
        .output()
        .expect("run oot-install verify-ios");
    assert!(
        ver.status.success(),
        "verify-ios failed: {}",
        String::from_utf8_lossy(&ver.stderr)
    );
    assert!(String::from_utf8_lossy(&ver.stdout).contains("verified: ok"));

    let plan = Command::new(exe)
        .args([
            "plan-ios-signing",
            "--bundle-id",
            "io.github.iannitram.oot-universal",
            "--team-id",
            "TEAM123456",
            "--now",
            "1700000000",
        ])
        .output()
        .expect("run oot-install plan-ios-signing");
    assert!(
        plan.status.success(),
        "plan-ios-signing failed: {}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_out = String::from_utf8_lossy(&plan.stdout);
    assert!(plan_out.contains("recommended_action: renew_profile_and_install"));
    assert!(plan_out.contains("step2_bundle_id: io.github.iannitram.oot-universal.TEAM123456"));
}
