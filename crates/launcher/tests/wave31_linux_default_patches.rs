#![forbid(unsafe_code)]
//! Wave 31 integration tests: Linux zero-flag default patch series materialization.

#[cfg(target_os = "linux")]
mod linux_only {
    use oot_build_probe::relink_source::{
        default_linux_relink_patch_manifest, write_default_linux_relink_patches,
    };
    use oot_launcher::headless::{build_cli_production_setup_config, HeadlessConfig};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp dir");
        let path = base.join(format!(
            "oot-w31-lnch-{label}-{}-{stamp}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn linux_production_setup_materializes_default_patches_when_manifest_omitted() {
        let root = temp_dir("default");
        let work_dir = root.join("work");
        let cfg = HeadlessConfig {
            extracted_dir: Some(root.join("extracted")),
            git_dir: Some(root.join("relink.git")),
            source_staging_root: Some(root.join("staging")),
            output_root: Some(root.join("out")),
            rx_cpm: Some(root.join("rx_cpm")),
            toolchain_work_dir: Some(work_dir.clone()),
            tool_search_dirs: vec![PathBuf::from("/usr/bin")],
            ..Default::default()
        };

        let prod =
            build_cli_production_setup_config(&cfg).expect("build linux prod setup with defaults");
        let expected_dir = work_dir.join("patches");
        assert_eq!(prod.patch_dir, expected_dir);
        assert_eq!(
            prod.patch_manifest.series_digest(),
            default_linux_relink_patch_manifest().series_digest()
        );
        assert!(expected_dir.join("patches-linux.manifest").is_file());
        assert!(expected_dir
            .join("0000-relink-linux-portability.patch")
            .is_file());
        assert!(expected_dir
            .join("0001-adaptive-controller-prompts.patch")
            .is_file());
        assert!(expected_dir
            .join("0002-radv-igpu-visual-and-taau-fixes.patch")
            .is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn linux_production_setup_preserves_explicit_patch_manifest() {
        let root = temp_dir("explicit");
        let work_dir = root.join("work");
        let custom_dir = root.join("custom-patches");
        let expected = write_default_linux_relink_patches(&custom_dir).expect("seed patches");

        let cfg = HeadlessConfig {
            extracted_dir: Some(root.join("extracted")),
            git_dir: Some(root.join("relink.git")),
            patch_dir: Some(custom_dir.clone()),
            patch_manifest: Some(custom_dir.join("patches-linux.manifest")),
            source_staging_root: Some(root.join("staging")),
            output_root: Some(root.join("out")),
            rx_cpm: Some(root.join("rx_cpm")),
            toolchain_work_dir: Some(work_dir.clone()),
            tool_search_dirs: vec![PathBuf::from("/usr/bin")],
            ..Default::default()
        };

        let prod = build_cli_production_setup_config(&cfg).expect("build explicit setup");
        assert_eq!(prod.patch_dir, custom_dir);
        assert_eq!(
            prod.patch_manifest.series_digest(),
            expected.series_digest()
        );
        assert!(!work_dir.join("patches").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn linux_default_build_jobs_scales_safely_within_two_to_four() {
        use oot_launcher::headless::default_linux_build_jobs;
        assert_eq!(default_linux_build_jobs(1), 2);
        assert_eq!(default_linux_build_jobs(4), 2);
        assert_eq!(default_linux_build_jobs(8), 2);
        assert_eq!(default_linux_build_jobs(12), 3);
        assert_eq!(default_linux_build_jobs(16), 4);
        assert_eq!(default_linux_build_jobs(32), 4);
    }
}
