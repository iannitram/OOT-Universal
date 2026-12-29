// SPDX-License-Identifier: GPL-3.0-only
//! Wave 42 symlink-safety regression tests for `oot-steam::vdf_compat`.

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use oot_steam::vdf_compat::{write_shortcut_compat, CompatShortcut};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oot-steam-wave42-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn sample_shortcut() -> CompatShortcut {
        CompatShortcut {
            app_name: "OOT-Universal".to_owned(),
            exe: "\"/opt/oot/oot-universal\"".to_owned(),
            start_dir: "\"/opt/oot\"".to_owned(),
            icon: String::new(),
            launch_options: String::new(),
            tags: vec![],
        }
    }

    #[test]
    fn write_shortcut_compat_refuses_symlinked_shortcuts_vdf() {
        let root = scratch_dir("vdf-symlink");
        let cfg = root.join("12345/config");
        fs::create_dir_all(&cfg).expect("create config dir");
        let outside = root.join("outside.vdf");
        fs::write(&outside, b"\x08").expect("write outside target");
        symlink(&outside, cfg.join("shortcuts.vdf")).expect("symlink shortcuts.vdf");

        let err = write_shortcut_compat(&root, &sample_shortcut(), false)
            .expect_err("symlinked shortcuts.vdf must be refused");
        assert!(err.to_string().contains("shortcuts.vdf"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_shortcut_compat_creates_backup_and_commits_regular_file() {
        let root = scratch_dir("vdf-commit");
        let cfg = root.join("12345/config");
        fs::create_dir_all(&cfg).expect("create config dir");
        let vdf = cfg.join("shortcuts.vdf");
        let prior = oot_steam::vdf_compat::vdf_write(&[]).expect("empty root map");
        fs::write(&vdf, &prior).expect("write prior vdf");

        let count = write_shortcut_compat(&root, &sample_shortcut(), false)
            .expect("regular shortcuts.vdf write should succeed");
        assert_eq!(count, 1);
        assert_eq!(fs::read(cfg.join("shortcuts.vdf.bak")).unwrap(), prior);

        let _ = fs::remove_dir_all(&root);
    }
}
