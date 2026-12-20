// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-OS integration tests for Android ARM64 staged APK packaging, strict
//! allowlist/R28 contraband/SHA-256 verification, M19 save-backup-gated sandbox
//! install/update/rollback/uninstall, `android_runtime` ELF64/Adreno/SPIR-V/pad
//! planning, and `oot-install` `*-android` CLI subcommands.

use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::android::{
    install_android, resolve_android_layout, rollback_android, stage_android_apk_bundle,
    status_android, uninstall_android, verify_android_apk_bundle, AndroidInstallError,
    AndroidInstallOptions, AndroidPackageError, AndroidPackageInputs, AndroidPackageManifest,
    AndroidUninstallOptions, ANDROID_INSTALL_LIB_MEMBER, ANDROID_LAUNCHER_LIB_MEMBER,
    ANDROID_MANIFEST_JSON_MEMBER, ANDROID_MANIFEST_XML_MEMBER, ANDROID_NOTICE_MEMBER,
    ANDROID_PACKAGE_FORMAT, ANDROID_R28_RENDERER_NOTE,
};
use oot_package::{EMBEDDED_NOTICE, PACKAGE_FORMAT_VERSION};
use oot_platform_support::adreno_layer_scratch::{
    ColorAttachmentSlot, LayerScratchPolicy, VulkanDeviceObservation, ADRENO_830_DEVICE_ID,
    QUALCOMM_VENDOR_ID,
};
use oot_platform_support::android_cpu::CpuClock;
use oot_platform_support::android_pad::{
    AndroidPadCandidate, FaceButtonPreset, PadLayoutOverride, PadTier, USB_VENDOR_NINTENDO,
};
use oot_platform_support::android_runtime::{
    plan_android_vulkan_runtime, resolve_android_game_library, validate_android_elf_aarch64,
    AndroidElfError, AndroidVulkanRuntimeInput, ELF64_EHDR_SIZE, ELFCLASS64, ELFDATA2LSB,
    ELF_MAGIC, EM_AARCH64, ET_DYN, EV_CURRENT,
};
use oot_platform_support::spirv_shuffle_xor::{
    BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID, DECORATION_BUILTIN, OP_DECORATE, OP_ENTRY_POINT,
    OP_FUNCTION, OP_FUNCTION_END, OP_GROUP_NON_UNIFORM_SHUFFLE, OP_TYPE_INT, OP_VARIABLE,
    SPIRV_MAGIC_NUMBER, SPIRV_VERSION_1_4, STORAGE_CLASS_INPUT,
};

/// Monotonic sequence counter for per-test scratch directories.
static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Isolated per-test scratch workspace with a simulated Android `<files_dir>`.
struct AndroidScratch {
    /// Top-level temporary directory removed on drop.
    root: PathBuf,
    /// Simulated Android app-private `<files_dir>`.
    files_dir: PathBuf,
}

impl AndroidScratch {
    /// Creates an isolated scratch directory for Android package/install tests.
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let temp_base = std::env::temp_dir();
        #[cfg(not(windows))]
        let temp_base =
            fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let root = temp_base.join(format!("oot-and-pkg-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let files_dir = root.join("app_files");
        fs::create_dir_all(&files_dir).unwrap();
        Self { root, files_dir }
    }
}

impl Drop for AndroidScratch {
    /// Cleans up the per-test temporary directory tree.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Constructs a valid minimal ELF64 little-endian `ET_DYN` `EM_AARCH64` shared library header.
fn make_valid_aarch64_so(tag: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; ELF64_EHDR_SIZE + tag.len()];
    buf[0..4].copy_from_slice(&ELF_MAGIC);
    buf[4] = ELFCLASS64;
    buf[5] = ELFDATA2LSB;
    buf[6] = EV_CURRENT;
    buf[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
    buf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
    buf[20..24].copy_from_slice(&u32::from(EV_CURRENT).to_le_bytes());
    buf[ELF64_EHDR_SIZE..].copy_from_slice(tag);
    buf
}

/// Builds representative [`AndroidPackageInputs`] for `version`.
fn sample_android_inputs(version: &str, with_install_lib: bool) -> AndroidPackageInputs {
    let launcher_bytes = make_valid_aarch64_so(format!("launcher-v{version}").as_bytes());
    let mut inputs = AndroidPackageInputs::new(version, launcher_bytes);
    if with_install_lib {
        inputs = inputs.with_install_lib(make_valid_aarch64_so(
            format!("install-v{version}").as_bytes(),
        ));
    }
    inputs
}

/// Attempts to create a file symbolic link, returning `Ok(false)` only on unprivileged Windows.
fn try_create_file_symlink(target: &Path, link_path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link_path) {
            Ok(()) => Ok(true),
            Err(err) if err.raw_os_error() == Some(1314) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

/// Attempts to create a directory symbolic link, returning `Ok(false)` only on unprivileged Windows.
fn try_create_dir_symlink(target: &Path, link_path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link_path) {
            Ok(()) => Ok(true),
            Err(err) if err.raw_os_error() == Some(1314) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

#[test]
/// Verifies deterministic Android ARM64 APK bundle staging, verification, optional companion lib,
/// and byte-identical `assets/manifest.json` reproducibility.
fn stage_and_verify_android_apk_bundle_is_deterministic() {
    let scratch = AndroidScratch::new("stage-det");
    let inputs = sample_android_inputs("1.4.0", true)
        .with_version_code(42)
        .with_application_id("io.github.iannitram.oot_universal");

    let bundle_a = scratch.root.join("bundle-a");
    let bundle_b = scratch.root.join("bundle-b");

    let verified_a = stage_android_apk_bundle(&inputs, &bundle_a).unwrap();
    let verified_b = stage_android_apk_bundle(&inputs, &bundle_b).unwrap();

    assert_eq!(verified_a.format_version, PACKAGE_FORMAT_VERSION);
    assert_eq!(verified_a.package_id, ANDROID_PACKAGE_FORMAT);
    assert_eq!(verified_a.app_version, "1.4.0");
    assert_eq!(verified_a.version_code, 42);
    assert_eq!(verified_a.r28_note, ANDROID_R28_RENDERER_NOTE);
    assert_eq!(verified_a.manifest_sha256, verified_b.manifest_sha256);
    assert_eq!(verified_a.manifest_bytes, verified_b.manifest_bytes);
    assert!(verified_a.member(ANDROID_MANIFEST_XML_MEMBER).is_some());
    assert!(verified_a.member(ANDROID_LAUNCHER_LIB_MEMBER).is_some());
    assert!(verified_a.member(ANDROID_INSTALL_LIB_MEMBER).is_some());
    assert_eq!(
        verified_a.member(ANDROID_NOTICE_MEMBER).unwrap().bytes,
        EMBEDDED_NOTICE.as_bytes()
    );

    let parsed = AndroidPackageManifest::parse(&verified_a.manifest_bytes).unwrap();
    assert_eq!(parsed.format_version, PACKAGE_FORMAT_VERSION);
    assert_eq!(parsed.entries.len(), 4);

    // Re-verifying on disk succeeds cleanly.
    let reverified = verify_android_apk_bundle(&bundle_a).unwrap();
    assert_eq!(reverified.manifest_sha256, verified_a.manifest_sha256);
}

#[test]
/// Verifies strict allowlist and R28 contraband rejection for prebuilt game/renderer binaries,
/// ROM/NUP dumps, unexpected files, and symlinks.
fn verify_android_apk_bundle_rejects_contraband_unexpected_and_symlinks() {
    let scratch = AndroidScratch::new("contraband");
    let inputs = sample_android_inputs("1.4.0", false);

    let contraband_cases = [
        "lib/arm64-v8a/librelink_game.so",
        "lib/arm64-v8a/librelink.so",
        "lib/arm64-v8a/librelink_vk.so",
        "assets/image.bin",
        "assets/game.rom",
        "assets/oot.n64",
        "assets/oot.z64",
        "assets/oot.v64",
        "assets/patch.nup",
    ];

    for (idx, rel) in contraband_cases.iter().enumerate() {
        let dir = scratch.root.join(format!("contra-{idx}"));
        stage_android_apk_bundle(&inputs, &dir).unwrap();
        let bad = dir.join(rel);
        fs::create_dir_all(bad.parent().unwrap()).unwrap();
        fs::write(&bad, b"contraband-payload").unwrap();
        let err = verify_android_apk_bundle(&dir).unwrap_err();
        assert!(
            matches!(err, AndroidPackageError::ForbiddenContraband { .. }),
            "expected ForbiddenContraband for {rel}, got {err:?}"
        );
    }

    // Parent-directory (`..`) traversal is rejected by stage, verify, and manifest parse.
    let traversal_path = scratch.root.join("sub").join("..").join("escape");
    let stage_trav_err = stage_android_apk_bundle(&inputs, &traversal_path).unwrap_err();
    assert!(matches!(
        stage_trav_err,
        AndroidPackageError::InvalidOutputDir(_)
    ));
    assert!(
        !stage_trav_err
            .to_string()
            .contains(&scratch.root.display().to_string()),
        "M10 violation: stage traversal error leaked raw host path: {stage_trav_err}"
    );
    let verify_trav_err = verify_android_apk_bundle(&traversal_path).unwrap_err();
    assert!(matches!(
        verify_trav_err,
        AndroidPackageError::InvalidOutputDir(_)
    ));
    assert!(
        !verify_trav_err
            .to_string()
            .contains(&scratch.root.display().to_string()),
        "M10 violation: verify traversal error leaked raw host path: {verify_trav_err}"
    );

    // Unexpected benign file outside allowlist is rejected.
    let extra_dir = scratch.root.join("extra-file");
    stage_android_apk_bundle(&inputs, &extra_dir).unwrap();
    fs::write(extra_dir.join("assets/readme.txt"), b"unexpected").unwrap();
    assert!(matches!(
        verify_android_apk_bundle(&extra_dir),
        Err(AndroidPackageError::UnexpectedMember(_))
    ));

    // Symlink inside bundle is rejected and error redacts host temp path (M10).
    let link_dir = scratch.root.join("symlink-bundle");
    stage_android_apk_bundle(&inputs, &link_dir).unwrap();
    let outside = scratch.root.join("outside.so");
    fs::write(&outside, b"outside").unwrap();
    let link_path = link_dir.join(ANDROID_INSTALL_LIB_MEMBER);
    if try_create_file_symlink(&outside, &link_path).unwrap() {
        let err = verify_android_apk_bundle(&link_dir).unwrap_err();
        assert!(matches!(
            err,
            AndroidPackageError::ForbiddenLinkOrReparse(_)
        ));
        let msg = err.to_string();
        assert!(
            !msg.contains(&scratch.root.display().to_string()),
            "M10 violation: error leaked raw host path: {msg}"
        );
    }
}

#[test]
/// Verifies SHA-256 tamper detection, size mismatch, NOTICE mismatch, and AndroidManifest.xml tamper.
fn verify_android_apk_bundle_detects_tampering() {
    let scratch = AndroidScratch::new("tamper");
    let inputs = sample_android_inputs("2.0.0", false);

    // 1. Same-length byte flip in liboot_launcher.so -> DigestMismatch.
    let dir_digest = scratch.root.join("tamper-digest");
    stage_android_apk_bundle(&inputs, &dir_digest).unwrap();
    let launcher_path = dir_digest.join(ANDROID_LAUNCHER_LIB_MEMBER);
    let mut bytes = fs::read(&launcher_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(&launcher_path, &bytes).unwrap();
    assert!(matches!(
        verify_android_apk_bundle(&dir_digest),
        Err(AndroidPackageError::DigestMismatch { .. })
    ));

    // 2. Appending bytes -> SizeMismatch.
    let dir_size = scratch.root.join("tamper-size");
    stage_android_apk_bundle(&inputs, &dir_size).unwrap();
    let launcher_path = dir_size.join(ANDROID_LAUNCHER_LIB_MEMBER);
    let mut bytes = fs::read(&launcher_path).unwrap();
    bytes.extend_from_slice(b"extra");
    fs::write(&launcher_path, &bytes).unwrap();
    assert!(matches!(
        verify_android_apk_bundle(&dir_size),
        Err(AndroidPackageError::SizeMismatch { .. })
    ));

    // 3. Tampered NOTICE.txt with re-signed manifest -> NoticeMismatch.
    let dir_notice = scratch.root.join("tamper-notice");
    stage_android_apk_bundle(&inputs, &dir_notice).unwrap();
    let notice_path = dir_notice.join(ANDROID_NOTICE_MEMBER);
    let fake_notice = b"FAKE NOTICE";
    fs::write(&notice_path, fake_notice).unwrap();
    let manifest_path = dir_notice.join(ANDROID_MANIFEST_JSON_MEMBER);
    let mut manifest = AndroidPackageManifest::parse(&fs::read(&manifest_path).unwrap()).unwrap();
    let entry = manifest.entries.get_mut(ANDROID_NOTICE_MEMBER).unwrap();
    entry.size = fake_notice.len() as u64;
    entry.sha256 = {
        use sha2::{Digest, Sha256};
        Sha256::digest(fake_notice)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    fs::write(&manifest_path, manifest.encode().unwrap()).unwrap();
    assert!(matches!(
        verify_android_apk_bundle(&dir_notice),
        Err(AndroidPackageError::NoticeMismatch)
    ));
}

#[test]
/// Verifies M19 save-backup-gated install, update, status, rollback, corrupt-previous refusal,
/// M10 path redaction, and save/settings-preserving uninstall (with and without `--purge-builds`).
fn android_install_update_rollback_and_uninstall_lifecycle() {
    let scratch = AndroidScratch::new("lifecycle");
    let layout = resolve_android_layout(&scratch.files_dir).unwrap();

    // Seed user saves, settings, and an on-device synthetic build artifact.
    fs::create_dir_all(&layout.saves_dir).unwrap();
    let save_file = layout.saves_dir.join("slot1.sav");
    fs::write(&save_file, b"ZELDA-OOT-SAVE-DATA").unwrap();
    fs::write(&layout.settings_file, br#"{"vsync":true}"#).unwrap();
    fs::create_dir_all(&layout.builds_dir).unwrap();
    let gen_lib = layout.builds_dir.join("librelink_game.so");
    fs::write(&gen_lib, make_valid_aarch64_so(b"gen1")).unwrap();

    // Stage v1.0.0 and v1.1.0 bundles.
    let bundle_v1 = scratch.root.join("apk-v1");
    let bundle_v2 = scratch.root.join("apk-v2");
    stage_android_apk_bundle(&sample_android_inputs("1.0.0", false), &bundle_v1).unwrap();
    stage_android_apk_bundle(&sample_android_inputs("1.1.0", true), &bundle_v2).unwrap();

    // Initial install v1.0.0.
    let opts = AndroidInstallOptions::new(&scratch.files_dir);
    let out1 = install_android(&opts, &bundle_v1).unwrap();
    assert_eq!(out1.installed_version, "1.0.0");
    assert_eq!(out1.previous_version, None);
    assert!(out1.save_backup_root.is_none());

    let st1 = status_android(&scratch.files_dir).unwrap();
    assert_eq!(st1.active_version.as_deref(), Some("1.0.0"));
    assert_eq!(st1.previous_version, None);
    assert!(st1.active_verified);

    // Update to v1.1.0 -> triggers M19 verified save backup.
    let out2 = install_android(&opts, &bundle_v2).unwrap();
    assert_eq!(out2.installed_version, "1.1.0");
    assert_eq!(out2.previous_version.as_deref(), Some("1.0.0"));
    let backup_update = out2
        .save_backup_root
        .expect("M19 save backup must run on update");
    assert!(backup_update.exists());

    // Rollback to v1.0.0 -> triggers M19 verified save backup.
    let rb = rollback_android(&scratch.files_dir).unwrap();
    assert_eq!(rb.active_version, "1.0.0");
    assert_eq!(rb.rolled_back_from, "1.1.0");
    let backup_rb = rb
        .save_backup_root
        .expect("M19 save backup must run on rollback");
    assert!(backup_rb.exists());

    // Second rollback with no previous version -> NoPreviousVersion.
    assert!(matches!(
        rollback_android(&scratch.files_dir),
        Err(AndroidInstallError::NoPreviousVersion)
    ));

    // Re-upgrade to v1.1.0, then corrupt retained v1.0.0 -> rollback must refuse.
    install_android(&opts, &bundle_v2).unwrap();
    fs::write(
        layout
            .version_dir("1.0.0")
            .join(ANDROID_LAUNCHER_LIB_MEMBER),
        b"corrupted",
    )
    .unwrap();
    assert!(matches!(
        rollback_android(&scratch.files_dir),
        Err(AndroidInstallError::CorruptPreviousVersion { .. })
    ));

    // Uninstall without purge_builds preserves builds, saves, save-backups, and settings.
    let u_keep = uninstall_android(&AndroidUninstallOptions::new(&scratch.files_dir)).unwrap();
    assert!(u_keep.removed_current_dir);
    assert!(u_keep.removed_state_file);
    assert_eq!(u_keep.removed_versions, vec!["1.0.0", "1.1.0"]);
    assert!(u_keep.removed_builds.is_empty());
    assert!(gen_lib.exists());
    assert!(save_file.exists());
    assert!(layout.settings_file.exists());

    // Uninstall with --purge-builds removes synthetic-build while preserving saves and settings.
    let u_purge = uninstall_android(
        &AndroidUninstallOptions::new(&scratch.files_dir).with_purge_builds(true),
    )
    .unwrap();
    assert!(!u_purge.removed_builds.is_empty());
    assert!(!gen_lib.exists());
    assert!(save_file.exists());
    assert!(layout.save_backups_dir.exists());
    assert!(layout.settings_file.exists());

    // M10 check: symlinked files_dir fails with redacted path.
    let linked_files = scratch.root.join("linked_files");
    if try_create_dir_symlink(&scratch.files_dir, &linked_files).unwrap() {
        let err = resolve_android_layout(&linked_files).unwrap_err();
        assert!(matches!(err, AndroidInstallError::SymlinkedPath(_)));
        let msg = err.to_string();
        assert!(
            !msg.contains(&scratch.root.display().to_string()),
            "M10 violation: install error leaked raw host path: {msg}"
        );
    }
}

#[test]
/// Verifies `android_runtime` ELF64 aarch64 validation, Adreno 830 / Qualcomm SPIR-V / 5-tier
/// controller / thread-name planning, and `resolve_android_game_library` priority order.
fn android_runtime_planning_elf_validation_and_library_resolution() {
    let scratch = AndroidScratch::new("runtime");

    // 1. ELF64 aarch64 validation.
    let valid_so = make_valid_aarch64_so(b"relink-game");
    let hdr = validate_android_elf_aarch64(&valid_so).unwrap();
    assert_eq!(hdr.object_type, ET_DYN);
    assert_eq!(hdr.machine, EM_AARCH64);

    let mut wrong_arch = valid_so.clone();
    wrong_arch[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM (32-bit)
    assert_eq!(
        validate_android_elf_aarch64(&wrong_arch),
        Err(AndroidElfError::UnsupportedMachine(40))
    );

    // 2. Runtime plan on Adreno 830 proprietary driver.
    let clocks = [
        CpuClock {
            cpu_index: 0,
            max_khz: Some(2_200_000),
        },
        CpuClock {
            cpu_index: 1,
            max_khz: Some(3_300_000),
        },
        CpuClock {
            cpu_index: 2,
            max_khz: Some(3_300_000),
        },
    ];
    let pads = [AndroidPadCandidate {
        device_id: 5,
        descriptor: "bt-pro-controller",
        is_external: true,
        is_virtual: false,
        has_full_controls: true,
        vendor_id: USB_VENDOR_NINTENDO,
        product_id: 0x2009,
        has_active_input: false,
    }];
    let plan = plan_android_vulkan_runtime(&AndroidVulkanRuntimeInput {
        device: VulkanDeviceObservation {
            vendor_id: QUALCOMM_VENDOR_ID,
            device_id: ADRENO_830_DEVICE_ID,
            device_name: Some("Adreno (TM) 830"),
            driver_name: Some("Qualcomm V@0762.12"),
        },
        layer_scratch_policy: LayerScratchPolicy::AutoHardwareMatch,
        available_cores: 3,
        cpu_clocks: &clocks,
        requested_workers: 4,
        pad_candidates: &pads,
        chosen_pad_descriptor: None,
        pad_layout_override: PadLayoutOverride::Auto,
        render_thread_name: "oot-android-vk-render",
    })
    .unwrap();

    assert!(plan.is_adreno_830_proprietary);
    assert!(plan.enable_adreno_layer_scratch);
    assert!(plan.enable_spirv_shuffle_xor);
    assert_eq!(plan.recommended_workers, 2);
    assert_eq!(plan.render_thread_name.as_str(), "oot-android-vk-");
    let p1 = plan.player_one.unwrap();
    assert_eq!(p1.tier, PadTier::ExternalController);
    assert_eq!(p1.layout.effective_preset, FaceButtonPreset::Nintendo);

    // Layer-scratch triggers on 2 distinct layers of the same cubemap mip.
    let slots = [
        ColorAttachmentSlot::bound(7, 0, 0, true),
        ColorAttachmentSlot::bound(7, 0, 1, true),
    ];
    assert_eq!(plan.layer_scratch_slots(&slots, 1, 1), 2);

    // SPIR-V shuffle-XOR workaround rewrites OpGroupNonUniformShuffle.
    let spv = vec![
        SPIRV_MAGIC_NUMBER,
        SPIRV_VERSION_1_4,
        0,
        20,
        0,
        (5u32 << 16) | u32::from(OP_ENTRY_POINT),
        5,
        10,
        u32::from_le_bytes(*b"main"),
        0,
        (4u32 << 16) | u32::from(OP_DECORATE),
        3,
        DECORATION_BUILTIN,
        BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID,
        (4u32 << 16) | u32::from(OP_TYPE_INT),
        1,
        32,
        0,
        (4u32 << 16) | u32::from(OP_VARIABLE),
        2,
        3,
        STORAGE_CLASS_INPUT,
        (5u32 << 16) | u32::from(OP_FUNCTION),
        4,
        10,
        0,
        5,
        (6u32 << 16) | u32::from(OP_GROUP_NON_UNIFORM_SHUFFLE),
        1,
        12,
        6,
        7,
        8,
        (1u32 << 16) | u32::from(OP_FUNCTION_END),
    ];
    let rw = plan.apply_spirv_workarounds(&spv);
    assert_eq!(rw.rewritten_sites, 1);
    assert!(matches!(rw.words, Cow::Owned(_)));

    // 3. resolve_android_game_library priority order.
    let gen_dir = scratch.root.join("gen");
    fs::create_dir_all(gen_dir.join("lib/arm64-v8a")).unwrap();
    fs::write(gen_dir.join("librelink.so"), &valid_so).unwrap();
    assert_eq!(
        resolve_android_game_library(&gen_dir).unwrap(),
        gen_dir.join("librelink.so")
    );
    fs::write(gen_dir.join("lib/arm64-v8a/librelink_game.so"), &valid_so).unwrap();
    assert_eq!(
        resolve_android_game_library(&gen_dir).unwrap(),
        gen_dir.join("lib/arm64-v8a/librelink_game.so")
    );
    fs::write(gen_dir.join("librelink_game.so"), &valid_so).unwrap();
    assert_eq!(
        resolve_android_game_library(&gen_dir).unwrap(),
        gen_dir.join("librelink_game.so")
    );
}

#[test]
/// Verifies end-to-end `oot-install` `*-android` CLI round-trip:
/// `package-android` -> `verify-android` -> `install-android` -> `status-android` ->
/// update -> `rollback-android` -> `uninstall-android --purge-builds`.
fn oot_install_android_cli_round_trip() {
    let scratch = AndroidScratch::new("cli");
    let bin = env!("CARGO_BIN_EXE_oot-install");

    let launcher_v1 = scratch.root.join("liboot_launcher_v1.so");
    let launcher_v2 = scratch.root.join("liboot_launcher_v2.so");
    let install_lib = scratch.root.join("liboot_install_v2.so");
    fs::write(&launcher_v1, make_valid_aarch64_so(b"cli-v1")).unwrap();
    fs::write(&launcher_v2, make_valid_aarch64_so(b"cli-v2")).unwrap();
    fs::write(&install_lib, make_valid_aarch64_so(b"cli-inst-v2")).unwrap();

    let bundle_v1 = scratch.root.join("cli-bundle-v1");
    let bundle_v2 = scratch.root.join("cli-bundle-v2");

    // 1. package-android v1.0.0
    let out = Command::new(bin)
        .args(["package-android", "--version", "1.0.0", "--launcher-lib"])
        .arg(&launcher_v1)
        .arg("--output")
        .arg(&bundle_v1)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "package-android v1 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&format!("package_id: {ANDROID_PACKAGE_FORMAT}")));

    // 2. verify-android v1.0.0
    let out = Command::new(bin)
        .args(["verify-android", "--bundle-dir"])
        .arg(&bundle_v1)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("verified: ok"));

    // 3. package-android v1.2.0 with optional --install-lib & --version-code
    let out = Command::new(bin)
        .args([
            "package-android",
            "--version",
            "1.2.0",
            "--version-code",
            "12",
            "--launcher-lib",
        ])
        .arg(&launcher_v2)
        .arg("--install-lib")
        .arg(&install_lib)
        .arg("--output")
        .arg(&bundle_v2)
        .output()
        .unwrap();
    assert!(out.status.success());

    // Seed save file + synthetic build file to verify M19 backup and --purge-builds.
    let layout = resolve_android_layout(&scratch.files_dir).unwrap();
    fs::create_dir_all(&layout.saves_dir).unwrap();
    fs::write(layout.saves_dir.join("hero.sav"), b"save-bytes").unwrap();
    fs::create_dir_all(&layout.builds_dir).unwrap();
    fs::write(layout.builds_dir.join("librelink_game.so"), b"build-bytes").unwrap();

    // 4. install-android v1.0.0 then v1.2.0
    let out = Command::new(bin)
        .args(["install-android", "--bundle-dir"])
        .arg(&bundle_v1)
        .arg("--files-dir")
        .arg(&scratch.files_dir)
        .output()
        .unwrap();
    assert!(out.status.success());

    let out = Command::new(bin)
        .args(["install-android", "--bundle-dir"])
        .arg(&bundle_v2)
        .arg("--files-dir")
        .arg(&scratch.files_dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("installed_version: 1.2.0"));
    assert!(stdout.contains("previous_version: 1.0.0"));
    assert!(stdout.contains("save_backup_root:"));

    // 5. status-android
    let out = Command::new(bin)
        .args(["status-android", "--files-dir"])
        .arg(&scratch.files_dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("active_version: 1.2.0"));
    assert!(stdout.contains("active_verified: true"));

    // 6. rollback-android
    let out = Command::new(bin)
        .args(["rollback-android", "--files-dir"])
        .arg(&scratch.files_dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("active_version: 1.0.0"));
    assert!(stdout.contains("rolled_back_from: 1.2.0"));

    // 7. uninstall-android --purge-builds
    let out = Command::new(bin)
        .args(["uninstall-android", "--files-dir"])
        .arg(&scratch.files_dir)
        .arg("--purge-builds")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("removed_versions: 2"));
    assert!(stdout.contains("removed_builds: 1"));
    assert!(layout.saves_dir.join("hero.sav").exists());
    assert!(!layout.builds_dir.join("librelink_game.so").exists());
}

#[test]
fn android_bundle_stages_optional_save_relay_lib() {
    let scratch = AndroidScratch::new("save-relay-android");
    let out = scratch.root.join("bundle");
    let relay_bytes = b"\x7fELF-fake-libsave-relay-arm64".to_vec();
    let input = AndroidPackageInputs::new("1.2.3", b"\x7fELF-launcher".to_vec())
        .with_save_relay_lib(relay_bytes.clone());
    let verified = stage_android_apk_bundle(&input, &out).expect("stage android bundle");
    let lib_member = verified
        .member(oot_package::android::ANDROID_SAVE_RELAY_LIB_MEMBER)
        .expect("lib/arm64-v8a/libsave_relay.so member");
    assert_eq!(lib_member.bytes, relay_bytes);
}
