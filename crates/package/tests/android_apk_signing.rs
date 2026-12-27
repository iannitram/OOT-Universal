// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for deterministic Android `.apk` ZIP packaging, `R28`/`M10`
//! contraband rejection, `aapt2`/`zipalign`/`apksigner` tool runner hooks, and
//! `M19`/`R14` backup-gated `adb install -r` upgrades.
//!
//! These tests use deterministic in-memory ZIP fixtures and a fake [`ApkToolRunner`]
//! rather than live Android SDK build-tools or a physical Android device (`M18`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use oot_package::android::{
    align_and_sign_android_apk, build_unsigned_android_apk_bytes, scrub_apk_tool_diagnostics,
    upgrade_android_apk_with_verified_backup, verify_android_apk_bytes, verify_android_apk_file,
    write_unsigned_android_apk_file, AndroidApkError, AndroidApkInput, AndroidApkSignRequest,
    AndroidApkUpgradeRequest, ApkToolKind, ApkToolOutput, ApkToolRequest, ApkToolRunner,
    ANDROID_APK_DEX_MEMBER, ANDROID_APK_FORMAT_ID, ANDROID_APK_MANIFEST_MEMBER,
    ANDROID_APK_NOTICE_MEMBER, ANDROID_LAUNCHER_LIB_MEMBER, ANDROID_MANIFEST_XML_MEMBER,
    APK_KEYSTORE_PASS_ENV, APK_KEY_PASS_ENV, APK_NATIVE_LIB_ALIGNMENT,
};
use oot_package::EMBEDDED_NOTICE;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap();
        #[cfg(not(unix))]
        let base = std::env::temp_dir();

        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("oot-apk-test-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

fn sample_apk_input() -> AndroidApkInput {
    AndroidApkInput::new(
        "1.2.3",
        b"dex\n039\0fake-classes-dex-payload".to_vec(),
        b"\x7fELF-fake-arm64-launcher-so-payload".to_vec(),
    )
    .with_version_code(12)
}

/// Minimal stored ZIP builder for constructing adversarial APK test fixtures.
fn build_raw_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        let lfh_offset = out.len() as u32;
        let c = crc32(data);
        let name_b = name.as_bytes();
        let name_len = name_b.len() as u16;
        let size = data.len() as u32;

        // Keep lib/*.so 4 KiB aligned so contraband/tamper tests hit the intended error.
        let extra = if name.starts_with("lib/") && name.ends_with(".so") {
            let base = out.len() + 30 + name_b.len();
            let rem = base % APK_NATIVE_LIB_ALIGNMENT;
            if rem == 0 {
                Vec::new()
            } else {
                let mut pad = APK_NATIVE_LIB_ALIGNMENT - rem;
                if pad < 4 {
                    pad += APK_NATIVE_LIB_ALIGNMENT;
                }
                let mut buf = Vec::with_capacity(pad);
                buf.extend_from_slice(&0xd935u16.to_le_bytes());
                buf.extend_from_slice(&((pad - 4) as u16).to_le_bytes());
                buf.resize(pad, 0);
                buf
            }
        } else {
            Vec::new()
        };

        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&c.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(&extra);
        out.extend_from_slice(data);

        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0x0021u16.to_le_bytes());
        cd.extend_from_slice(&c.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&lfh_offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&cd);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn deterministic_unsigned_apk_roundtrip_and_alignment() {
    let input = sample_apk_input()
        .with_install_lib(b"\x7fELF-optional-install-lib".to_vec())
        .with_meta_inf_entry("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n".to_vec());

    let bytes_a = build_unsigned_android_apk_bytes(&input).unwrap();
    let bytes_b = build_unsigned_android_apk_bytes(&input).unwrap();
    assert_eq!(bytes_a, bytes_b, "APK bytes must be deterministic");

    let verified = verify_android_apk_bytes(&bytes_a).unwrap();
    assert_eq!(verified.package_id, ANDROID_APK_FORMAT_ID);
    assert_eq!(verified.app_version, "1.2.3");
    assert_eq!(verified.version_code, 12);
    assert!(verified.has_meta_inf_signature);
    assert!(verified.member(ANDROID_MANIFEST_XML_MEMBER).is_some());
    assert!(verified.member(ANDROID_APK_DEX_MEMBER).is_some());
    assert!(verified.member(ANDROID_LAUNCHER_LIB_MEMBER).is_some());
    assert_eq!(
        verified
            .member(ANDROID_APK_NOTICE_MEMBER)
            .unwrap()
            .bytes
            .as_slice(),
        EMBEDDED_NOTICE.as_bytes()
    );

    // Binary AXML manifest header is also accepted.
    let mut axml = vec![0x03, 0x00, 0x08, 0x00, 16, 0, 0, 0];
    axml.extend_from_slice(&[0u8; 8]);
    let axml_input = sample_apk_input().with_android_manifest_xml(axml);
    let axml_apk = build_unsigned_android_apk_bytes(&axml_input).unwrap();
    let verified_axml = verify_android_apk_bytes(&axml_apk).unwrap();
    assert_eq!(verified_axml.app_version, "1.2.3");
}

#[test]
fn apk_verifier_rejects_r28_contraband_roms_and_signing_keys() {
    let base_bytes = build_unsigned_android_apk_bytes(&sample_apk_input()).unwrap();
    let verified = verify_android_apk_bytes(&base_bytes).unwrap();
    let manifest_xml = verified
        .member(ANDROID_MANIFEST_XML_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let dex = verified
        .member(ANDROID_APK_DEX_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let launcher = verified
        .member(ANDROID_LAUNCHER_LIB_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let notice = verified
        .member(ANDROID_APK_NOTICE_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let pkg_manifest = verified.manifest_bytes.clone();

    let contraband_paths = [
        "lib/arm64-v8a/librelink_game.so",
        "lib/arm64-v8a/librelink_vk.so",
        "assets/relink-game",
        "assets/oot.nup",
        "assets/oot.z64",
        "META-INF/release.keystore",
        "META-INF/signing.jks",
        "META-INF/private.pem",
    ];

    for bad_path in contraband_paths {
        let mut entries: Vec<(&str, &[u8])> = vec![
            (ANDROID_MANIFEST_XML_MEMBER, &manifest_xml),
            (ANDROID_APK_DEX_MEMBER, &dex),
            (ANDROID_LAUNCHER_LIB_MEMBER, &launcher),
            (ANDROID_APK_NOTICE_MEMBER, &notice),
            (ANDROID_APK_MANIFEST_MEMBER, &pkg_manifest),
            (bad_path, b"contraband-payload"),
        ];
        entries.sort_by_key(|(k, _)| *k);
        let zip = build_raw_stored_zip(&entries);
        let err = verify_android_apk_bytes(&zip).unwrap_err();
        assert!(
            matches!(err, AndroidApkError::ForbiddenContraband { .. }),
            "expected ForbiddenContraband for {bad_path}, got {err:?}"
        );
    }
}

#[test]
fn apk_verifier_rejects_notice_tamper_and_missing_members() {
    let base_bytes = build_unsigned_android_apk_bytes(&sample_apk_input()).unwrap();
    let verified = verify_android_apk_bytes(&base_bytes).unwrap();
    let manifest_xml = verified
        .member(ANDROID_MANIFEST_XML_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let dex = verified
        .member(ANDROID_APK_DEX_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let launcher = verified
        .member(ANDROID_LAUNCHER_LIB_MEMBER)
        .unwrap()
        .bytes
        .clone();
    let pkg_manifest = verified.manifest_bytes.clone();

    // Missing NOTICE.txt -> MissingRequiredMember
    let missing_notice = build_raw_stored_zip(&[
        (ANDROID_MANIFEST_XML_MEMBER, &manifest_xml),
        (ANDROID_APK_MANIFEST_MEMBER, &pkg_manifest),
        (ANDROID_APK_DEX_MEMBER, &dex),
        (ANDROID_LAUNCHER_LIB_MEMBER, &launcher),
    ]);
    assert!(matches!(
        verify_android_apk_bytes(&missing_notice),
        Err(AndroidApkError::MissingRequiredMember(
            ANDROID_APK_NOTICE_MEMBER
        ))
    ));

    // Tampered classes.dex -> DigestMismatch or SizeMismatch
    let tampered_dex = build_raw_stored_zip(&[
        (ANDROID_MANIFEST_XML_MEMBER, &manifest_xml),
        (ANDROID_APK_NOTICE_MEMBER, EMBEDDED_NOTICE.as_bytes()),
        (ANDROID_APK_MANIFEST_MEMBER, &pkg_manifest),
        (
            ANDROID_APK_DEX_MEMBER,
            b"dex\n039\0TAMPERED-dex-payload!!!!",
        ),
        (ANDROID_LAUNCHER_LIB_MEMBER, &launcher),
    ]);
    let err = verify_android_apk_bytes(&tampered_dex).unwrap_err();
    assert!(matches!(
        err,
        AndroidApkError::DigestMismatch { .. } | AndroidApkError::SizeMismatch { .. }
    ));
}

struct FakeApkToolRunner {
    calls: Mutex<Vec<ApkToolRequest>>,
    fail_tool: Option<(ApkToolKind, i32, String)>,
    write_signed_meta_inf: bool,
}

impl FakeApkToolRunner {
    fn succeeding() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_tool: None,
            write_signed_meta_inf: true,
        }
    }

    fn failing(tool: ApkToolKind, code: i32, stderr: impl Into<String>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_tool: Some((tool, code, stderr.into())),
            write_signed_meta_inf: false,
        }
    }
}

impl ApkToolRunner for FakeApkToolRunner {
    fn run(&self, request: &ApkToolRequest) -> Result<ApkToolOutput, AndroidApkError> {
        self.calls.lock().unwrap().push(request.clone());
        if let Some((fail_kind, code, msg)) = &self.fail_tool {
            if *fail_kind == request.tool {
                return Ok(ApkToolOutput {
                    exit_code: *code,
                    stdout: String::new(),
                    stderr: msg.clone(),
                });
            }
        }

        match request.tool {
            ApkToolKind::Zipalign => {
                let src = Path::new(&request.args[request.args.len() - 2]);
                let dst = Path::new(&request.args[request.args.len() - 1]);
                fs::copy(src, dst)?;
            }
            ApkToolKind::Apksigner if request.args.first().map(String::as_str) == Some("sign") => {
                let out_idx = request
                    .args
                    .iter()
                    .position(|a| a == "--out")
                    .expect("--out arg");
                let dst = Path::new(&request.args[out_idx + 1]);
                let src = Path::new(request.args.last().unwrap());
                if self.write_signed_meta_inf {
                    let signed_input = sample_apk_input()
                        .with_meta_inf_entry(
                            "META-INF/MANIFEST.MF",
                            b"Manifest-Version: 1.0\nCreated-By: fake-apksigner\n".to_vec(),
                        )
                        .with_meta_inf_entry(
                            "META-INF/CERT.SF",
                            b"Signature-Version: 1.0\n".to_vec(),
                        );
                    let bytes = build_unsigned_android_apk_bytes(&signed_input)?;
                    fs::write(dst, bytes)?;
                } else {
                    fs::copy(src, dst)?;
                }
            }
            ApkToolKind::Aapt2 | ApkToolKind::Apksigner | ApkToolKind::Adb => {}
        }

        Ok(ApkToolOutput {
            exit_code: 0,
            stdout: "Success".to_owned(),
            stderr: String::new(),
        })
    }
}

#[test]
fn align_and_sign_uses_env_passwords_and_scrubs_secrets_on_failure() {
    let dir = TempDir::new("sign");
    let unsigned_apk = dir.path().join("oot-unsigned.apk");
    let aligned_apk = dir.path().join("oot-aligned.apk");
    let signed_apk = dir.path().join("oot-signed.apk");
    let keystore = dir.path().join("release.keystore");
    fs::write(&keystore, b"fake-keystore-bytes").unwrap();

    write_unsigned_android_apk_file(&sample_apk_input(), &unsigned_apk).unwrap();

    let secret_ks_pass = "SuperSecretKeystorePass!99";
    let secret_key_pass = "AnotherSecretKeyPass!42";

    let req = AndroidApkSignRequest {
        unsigned_apk: unsigned_apk.clone(),
        aligned_apk: aligned_apk.clone(),
        signed_apk: signed_apk.clone(),
        keystore_path: keystore.clone(),
        key_alias: "oot-release".to_owned(),
        keystore_password: secret_ks_pass.to_owned(),
        key_password: Some(secret_key_pass.to_owned()),
        aapt2_bin: Some(PathBuf::from("aapt2")),
        zipalign_bin: PathBuf::from("zipalign"),
        apksigner_bin: PathBuf::from("apksigner"),
        min_sdk: 29,
    };

    let runner = FakeApkToolRunner::succeeding();
    let report = align_and_sign_android_apk(&runner, &req).unwrap();
    assert!(report.aapt2_checked);
    assert!(report.zipalign_invoked);
    assert!(report.apksigner_verified);
    assert!(report.verified_apk.has_meta_inf_signature);

    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].tool, ApkToolKind::Aapt2);
    assert_eq!(calls[1].tool, ApkToolKind::Zipalign);
    assert_eq!(&calls[1].args[..5], ["-P", "16", "-f", "-v", "4"]);
    assert_eq!(calls[2].tool, ApkToolKind::Apksigner);
    assert_eq!(calls[3].tool, ApkToolKind::Apksigner);

    // M10: passwords must NEVER appear in CLI arguments, only in env_overrides.
    for call in calls.iter() {
        for arg in &call.args {
            assert!(!arg.contains(secret_ks_pass));
            assert!(!arg.contains(secret_key_pass));
        }
    }
    assert_eq!(
        calls[2]
            .env_overrides
            .get(APK_KEYSTORE_PASS_ENV)
            .map(String::as_str),
        Some(secret_ks_pass)
    );
    assert_eq!(
        calls[2]
            .env_overrides
            .get(APK_KEY_PASS_ENV)
            .map(String::as_str),
        Some(secret_key_pass)
    );

    // Failure path scrubs both passwords and host paths.
    let failing = FakeApkToolRunner::failing(
        ApkToolKind::Apksigner,
        2,
        format!(
            "Failed to load keystore {} with pass:{} and key {} at /home/alice/secret",
            keystore.display(),
            secret_ks_pass,
            secret_key_pass
        ),
    );
    let err = align_and_sign_android_apk(&failing, &req).unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains(secret_ks_pass), "leaked ks password: {msg}");
    assert!(!msg.contains(secret_key_pass), "leaked key password: {msg}");
    assert!(
        !msg.contains(&keystore.to_string_lossy().to_string()),
        "leaked keystore path: {msg}"
    );
    assert!(!msg.contains("/home/alice"), "leaked host path: {msg}");
    assert!(msg.contains("<redacted-secret>"));
}

#[test]
fn m19_upgrade_runs_verified_backup_and_r14_pruning_before_adb_install() {
    let dir = TempDir::new("upgrade");
    let signed_apk = dir.path().join("oot-signed.apk");
    let files_dir = dir.path().join("files");
    let saves_dir = files_dir.join("oot-universal").join("saves");
    fs::create_dir_all(&saves_dir).unwrap();
    fs::write(saves_dir.join("slot0.sav"), b"link-save-data-v1").unwrap();

    let signed_input = sample_apk_input()
        .with_meta_inf_entry("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n".to_vec());
    write_unsigned_android_apk_file(&signed_input, &signed_apk).unwrap();

    let req = AndroidApkUpgradeRequest {
        signed_apk: signed_apk.clone(),
        files_dir: files_dir.clone(),
        adb_bin: PathBuf::from("adb"),
        device_serial: Some("emulator-5554".to_owned()),
        retention_policy: oot_saves::RetentionPolicy {
            keep_newest: 2,
            ..oot_saves::RetentionPolicy::default()
        },
    };

    // Run 3 upgrades to verify R14 pruning keeps at most 2 verified backups.
    let runner = FakeApkToolRunner::succeeding();
    let mut last_report = None;
    for _ in 0..3 {
        let rep = upgrade_android_apk_with_verified_backup(&runner, &req).unwrap();
        assert!(rep.save_backup_root.is_dir());
        let receipt =
            oot_saves::read_receipt(&rep.save_backup_root, &oot_saves::BackupLimits::default())
                .unwrap();
        assert!(receipt.entries.iter().any(|e| e.path == "slot0.sav"));
        last_report = Some(rep);
    }
    let last = last_report.unwrap();
    assert!(last.retention_report.kept.len() <= 2);

    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].tool, ApkToolKind::Adb);
    assert_eq!(
        calls[0].args,
        vec![
            "-s".to_owned(),
            "emulator-5554".to_owned(),
            "install".to_owned(),
            "-r".to_owned(),
            signed_apk.to_string_lossy().into_owned(),
        ]
    );

    // If adb install -r fails, the M19 verified save backup was already created and retained.
    let failing_adb = FakeApkToolRunner::failing(
        ApkToolKind::Adb,
        1,
        format!(
            "INSTALL_FAILED_UPDATE_INCOMPATIBLE for {}",
            signed_apk.display()
        ),
    );
    let err = upgrade_android_apk_with_verified_backup(&failing_adb, &req).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(
        err,
        AndroidApkError::ToolFailed {
            tool: ApkToolKind::Adb,
            ..
        }
    ));
    assert!(!msg.contains(&signed_apk.to_string_lossy().to_string()));
    assert_eq!(
        verify_android_apk_file(&signed_apk).unwrap().app_version,
        "1.2.3"
    );
}

#[test]
fn scrub_helper_redacts_windows_and_unix_paths_and_pass_flags() {
    let raw = r"error at C:\Users\Owner\keystore.jks and /Users/owner/app.apk --ks-pass mypass pass:other";
    let scrubbed = scrub_apk_tool_diagnostics(raw, &[], &[]);
    assert!(!scrubbed.contains("Owner"));
    assert!(!scrubbed.contains("/Users/owner"));
    assert!(!scrubbed.contains("mypass"));
    assert!(!scrubbed.contains("other"));
}

#[test]
fn apk_bundles_save_relay_lib_with_16kib_page_alignment() {
    assert_eq!(APK_NATIVE_LIB_ALIGNMENT, 16384);
    let relay_bytes = b"\x7fELF-fake-libsave-relay-apk".to_vec();
    let input = AndroidApkInput::new(
        "1.2.3",
        b"dex\n035\0fake-dex".to_vec(),
        b"\x7fELF-launcher".to_vec(),
    )
    .with_save_relay_lib(relay_bytes.clone());
    let apk_bytes = build_unsigned_android_apk_bytes(&input).expect("build unsigned APK");
    let verified = verify_android_apk_bytes(&apk_bytes).expect("verify unsigned APK");
    let relay_member = verified
        .member(oot_package::android::ANDROID_SAVE_RELAY_LIB_MEMBER)
        .expect("lib/arm64-v8a/libsave_relay.so in APK");
    assert_eq!(relay_member.bytes, relay_bytes);
    let relay_offset = apk_bytes
        .windows(relay_bytes.len())
        .position(|w| w == relay_bytes.as_slice())
        .expect("libsave_relay.so payload present in APK");
    assert_eq!(
        relay_offset % 16384,
        0,
        "libsave_relay.so offset {relay_offset} must be 16 KiB aligned"
    );
}
