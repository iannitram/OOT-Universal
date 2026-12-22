use super::*;
use std::collections::BTreeMap;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("oot-saves-test-{}", next_id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn sub(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn binary_bytes() -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..=255u8).collect();
    bytes.extend_from_slice(&[0x00, 0xFF, 0x00, 0x00, 0xFF, 0xFF]);
    bytes
}

/// Authored fake save tree: nested dirs, empty file, empty dir, binary bytes, Unicode name.
fn build_fake_save(root: &Path) {
    fs::create_dir_all(root.join("slot1/deep/er")).unwrap();
    fs::create_dir_all(root.join("empty-dir")).unwrap();
    fs::write(root.join("header.txt"), b"fake header\n").unwrap();
    fs::write(root.join("empty.bin"), b"").unwrap();
    fs::write(root.join("slot1/save.bin"), binary_bytes()).unwrap();
    fs::write(root.join("slot1/deep/er/data.dat"), [0xFFu8; 70_000]).unwrap();
    fs::write(root.join("slot with space.sav"), b"spaced").unwrap();
    fs::write(
        root.join("\u{30bb}\u{30fc}\u{30d6}-caf\u{e9}.sav"),
        b"unicode",
    )
    .unwrap();
}

type TreeSnapshot = BTreeMap<String, Option<Vec<u8>>>;

/// Relative path -> `None` for a directory or the file bytes.
fn snapshot_tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let rel = join_rel(prefix, entry.file_name().to_str().unwrap());
            if entry.file_type().unwrap().is_dir() {
                out.insert(rel.clone(), None);
                walk(&entry.path(), &rel, out);
            } else {
                out.insert(rel, Some(fs::read(entry.path()).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, "", &mut out);
    out
}

fn limits() -> BackupLimits {
    BackupLimits::default()
}

fn assert_no_staging(root: &Path) {
    for entry in fs::read_dir(root).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(!name.starts_with("staging-"), "left over {name}");
        assert!(!name.ends_with(".tmp"), "left over {name}");
    }
}

fn setup() -> (TempDir, PathBuf, PathBuf) {
    let temp = TempDir::new();
    let save = temp.sub("save");
    let root = temp.sub("backups");
    build_fake_save(&save);
    (temp, save, root)
}

#[test]
fn sha256_matches_published_vectors() {
    let digest = |data: &[u8]| {
        let mut hasher = Sha256::new();
        hasher.update(data);
        encode_hex(&hasher.finish())
    };
    assert_eq!(
        digest(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        digest(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    let mut hasher = Sha256::new();
    for _ in 0..1000 {
        hasher.update(&[b'a'; 1000]);
    }
    assert_eq!(
        encode_hex(&hasher.finish()),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn restore_recovers_exact_bytes_after_original_is_gone() {
    let (temp, save, root) = setup();
    let original = snapshot_tree(&save);
    let receipt = back_up(&save, &root, &limits()).unwrap();
    assert_no_staging(&root);

    fs::write(save.join("header.txt"), b"mutated").unwrap();
    fs::remove_dir_all(save.join("slot1")).unwrap();
    fs::remove_dir_all(&save).unwrap();

    let dest = temp.sub("restored");
    let restored = restore(&root, &dest, &limits()).unwrap();
    assert_eq!(restored, receipt);
    assert_eq!(snapshot_tree(&dest), original);
    assert!(dest.join("empty-dir").is_dir());
    assert_eq!(fs::read(dest.join("empty.bin")).unwrap(), b"");
    assert_eq!(read_receipt(&root, &limits()).unwrap(), receipt);
}

#[test]
fn second_backup_replaces_first() {
    let (temp, save, root) = setup();
    let first = back_up(&save, &root, &limits()).unwrap();

    fs::write(save.join("header.txt"), b"second state").unwrap();
    fs::remove_file(save.join("empty.bin")).unwrap();
    fs::write(save.join("new.bin"), [1u8, 2, 3]).unwrap();
    let second_state = snapshot_tree(&save);
    let second = back_up(&save, &root, &limits()).unwrap();
    assert_ne!(first.generation, second.generation);
    assert!(!root.join(&first.generation).exists());
    assert!(root.join(&second.generation).is_dir());
    assert_no_staging(&root);

    let dest = temp.sub("restored");
    restore(&root, &dest, &limits()).unwrap();
    assert_eq!(snapshot_tree(&dest), second_state);
}

#[test]
fn restore_refuses_non_empty_destination() {
    let (temp, save, root) = setup();
    back_up(&save, &root, &limits()).unwrap();
    let dest = temp.sub("restored");
    fs::write(dest.join("keep.txt"), b"mine").unwrap();
    assert!(matches!(
        restore(&root, &dest, &limits()),
        Err(BackupError::DestinationNotEmpty(_))
    ));
    assert_eq!(fs::read(dest.join("keep.txt")).unwrap(), b"mine");
    assert_eq!(snapshot_tree(&dest).len(), 1);
}

#[test]
fn restore_without_backup_reports_no_backup() {
    let temp = TempDir::new();
    let root = temp.sub("backups");
    let dest = temp.sub("restored");
    assert!(matches!(
        restore(&root, &dest, &limits()),
        Err(BackupError::NoBackup)
    ));
}

#[test]
fn restore_detects_tampered_generation() {
    for tamper in ["flip", "truncate", "delete", "extra", "extra-dir"] {
        let (temp, save, root) = setup();
        let receipt = back_up(&save, &root, &limits()).unwrap();
        let generation = root.join(&receipt.generation);
        let target = generation.join("slot1/save.bin");
        match tamper {
            "flip" => {
                let mut bytes = fs::read(&target).unwrap();
                bytes[10] ^= 1;
                fs::write(&target, bytes).unwrap();
            }
            "truncate" => fs::write(&target, b"short").unwrap(),
            "delete" => fs::remove_file(&target).unwrap(),
            "extra" => fs::write(generation.join("extra.bin"), b"x").unwrap(),
            _ => fs::create_dir(generation.join("extra-dir")).unwrap(),
        }
        let dest = temp.sub("restored");
        let result = restore(&root, &dest, &limits());
        assert!(
            matches!(result, Err(BackupError::Verification { .. })),
            "{tamper}: {result:?}"
        );
        assert!(snapshot_tree(&dest).is_empty(), "{tamper}");
    }
}

#[test]
fn restore_rejects_missing_generation_and_nested_destination() {
    let (temp, save, root) = setup();
    let receipt = back_up(&save, &root, &limits()).unwrap();
    let nested = root.join("inside");
    fs::create_dir(&nested).unwrap();
    assert!(matches!(
        restore(&root, &nested, &limits()),
        Err(BackupError::Overlap { .. })
    ));
    fs::remove_dir(&nested).unwrap();
    fs::remove_dir_all(root.join(&receipt.generation)).unwrap();
    let dest = temp.sub("restored");
    assert!(matches!(
        restore(&root, &dest, &limits()),
        Err(BackupError::Verification { .. })
    ));
    assert!(matches!(
        restore(Path::new("backups"), &dest, &limits()),
        Err(BackupError::NotAbsolute(_))
    ));
}

#[test]
fn rejects_relative_and_missing_paths() {
    let (temp, save, root) = setup();
    assert!(matches!(
        back_up(Path::new("save"), &root, &limits()),
        Err(BackupError::NotAbsolute(_))
    ));
    assert!(matches!(
        back_up(&save, Path::new("backups"), &limits()),
        Err(BackupError::NotAbsolute(_))
    ));
    assert!(matches!(
        back_up(&temp.0.join("nope"), &root, &limits()),
        Err(BackupError::NotADirectory(_))
    ));
    assert!(matches!(
        back_up(&save, &temp.0.join("nope"), &limits()),
        Err(BackupError::NotADirectory(_))
    ));
    assert!(matches!(
        back_up(&save.join("header.txt"), &root, &limits()),
        Err(BackupError::NotADirectory(_))
    ));
    let file_root = temp.0.join("file-root");
    fs::write(&file_root, b"x").unwrap();
    assert!(matches!(
        back_up(&save, &file_root, &limits()),
        Err(BackupError::NotADirectory(_))
    ));
    let dotted = save.join("..").join("backups");
    assert!(matches!(
        back_up(&save, &dotted, &limits()),
        Err(BackupError::NotAbsolute(_))
    ));
}

#[test]
fn rejects_nested_roots() {
    let (temp, save, _root) = setup();
    let inside = save.join("backups");
    fs::create_dir(&inside).unwrap();
    assert!(matches!(
        back_up(&save, &inside, &limits()),
        Err(BackupError::Overlap { .. })
    ));
    assert!(matches!(
        back_up(&save, &save, &limits()),
        Err(BackupError::Overlap { .. })
    ));
    let outer = temp.sub("outer");
    let inner_save = outer.join("save");
    fs::create_dir(&inner_save).unwrap();
    assert!(matches!(
        back_up(&inner_save, &outer, &limits()),
        Err(BackupError::Overlap { .. })
    ));
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_on_unix() {
    let (temp, save, root) = setup();
    let outside = temp.sub("outside");
    fs::write(outside.join("secret.txt"), b"x").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), save.join("link-file")).unwrap();
    match back_up(&save, &root, &limits()) {
        Err(BackupError::Unsupported { path, .. }) => assert_eq!(path, "link-file"),
        other => panic!("{other:?}"),
    }
    fs::remove_file(save.join("link-file")).unwrap();
    std::os::unix::fs::symlink(&outside, save.join("slot1/link-dir")).unwrap();
    match back_up(&save, &root, &limits()) {
        Err(BackupError::Unsupported { path, .. }) => assert_eq!(path, "slot1/link-dir"),
        other => panic!("{other:?}"),
    }
    fs::remove_file(save.join("slot1/link-dir")).unwrap();
    let link_root = temp.0.join("save-link");
    std::os::unix::fs::symlink(&save, &link_root).unwrap();
    assert!(matches!(
        back_up(&link_root, &root, &limits()),
        Err(BackupError::Unsupported { .. })
    ));
    assert_no_staging(&root);
}

#[cfg(windows)]
#[test]
fn rejects_symlinks_on_windows_when_creatable() {
    let (temp, save, root) = setup();
    let outside = temp.sub("outside");
    fs::write(outside.join("secret.txt"), b"x").unwrap();
    if std::os::windows::fs::symlink_file(outside.join("secret.txt"), save.join("link-file"))
        .is_err()
    {
        eprintln!("skipping: symlink creation needs a privilege this account lacks");
        return;
    }
    match back_up(&save, &root, &limits()) {
        Err(BackupError::Unsupported { path, .. }) => assert_eq!(path, "link-file"),
        other => panic!("{other:?}"),
    }
    assert_no_staging(&root);
}

#[cfg(windows)]
#[test]
fn rejects_junctions_on_windows() {
    let (temp, save, root) = setup();
    let outside = temp.sub("outside");
    fs::write(outside.join("secret.txt"), b"x").unwrap();
    let junction = save.join("slot1").join("junction");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(status.status.success(), "mklink /J failed: {status:?}");
    match back_up(&save, &root, &limits()) {
        Err(BackupError::Unsupported { path, .. }) => assert_eq!(path, "slot1/junction"),
        other => panic!("{other:?}"),
    }
    assert_no_staging(&root);

    // A junction used as the save directory itself is also refused.
    fs::remove_dir(&junction).unwrap();
    let root_junction = temp.0.join("save-junction");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&root_junction)
        .arg(&save)
        .output()
        .unwrap();
    assert!(status.status.success());
    assert!(matches!(
        back_up(&root_junction, &root, &limits()),
        Err(BackupError::Unsupported { .. })
    ));
    fs::remove_dir(&root_junction).unwrap();
}

#[test]
fn validate_name_classes() {
    let max = DEFAULT_MAX_NAME_BYTES;
    let bad = [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a:b",
        "a\0b",
        "a\tb",
        "a\nb",
        "a\u{7f}b",
        "CON",
        "con",
        "Prn.txt",
        "aux.tar.gz",
        "NUL",
        "nul.",
        "COM1",
        "com9.sav",
        "LPT1",
        "lpt9.txt",
        "CON .txt",
        "trailing.",
        "trailing ",
        "a?b",
        "a*b",
    ];
    for name in bad {
        assert!(
            validate_name(name, max).is_err(),
            "{name:?} should be rejected"
        );
    }
    let good = [
        "save.bin",
        "COM0",
        "COM10",
        "CONSOLE",
        "LPT",
        "a b",
        ".hidden",
        "\u{30bb}\u{30fc}\u{30d6}",
        "caf\u{e9}.sav",
    ];
    for name in good {
        assert!(
            validate_name(name, max).is_ok(),
            "{name:?} should be accepted"
        );
    }
    assert!(validate_name(&"a".repeat(255), 255).is_ok());
    assert!(validate_name(&"a".repeat(256), 255).is_err());
}

#[test]
fn rejects_bad_names_found_on_disk() {
    let candidates = [
        "CON",
        "nul.txt",
        "back\\slash",
        "a:b",
        "tab\tname",
        "trail.",
        "space ",
        "a?b",
    ];
    let mut created = 0;
    for name in candidates {
        let (_temp, save, root) = setup();
        if fs::write(save.join(name), b"x").is_err() {
            continue;
        }
        let exact = fs::read_dir(&save)
            .unwrap()
            .any(|e| e.unwrap().file_name().to_str() == Some(name));
        if !exact {
            continue;
        }
        created += 1;
        match back_up(&save, &root, &limits()) {
            Err(BackupError::InvalidName { path, .. }) => assert_eq!(path, name),
            other => panic!("{name:?}: {other:?}"),
        }
        assert_no_staging(&root);
        assert!(!root.join(RECEIPT_FILE).exists());
    }
    eprintln!("{created} bad names could be created on this filesystem");
}

#[cfg(unix)]
#[test]
fn rejects_non_utf8_name_on_unix() {
    use std::os::unix::ffi::OsStrExt;
    let (_temp, save, root) = setup();
    let name = std::ffi::OsStr::from_bytes(b"bad-\xff-name");
    // APFS refuses names that are not valid UTF-8; Linux filesystems accept them.
    if let Err(error) = fs::write(save.join(name), b"x") {
        eprintln!("skipped: this filesystem refuses non-UTF-8 names ({error})");
        return;
    }
    assert!(matches!(
        back_up(&save, &root, &limits()),
        Err(BackupError::InvalidName { .. })
    ));
}

#[test]
fn rejects_case_insensitive_duplicates_when_creatable() {
    let (_temp, save, root) = setup();
    fs::write(save.join("Slot.sav"), b"a").unwrap();
    if fs::write(save.join("slot.SAV"), b"b").is_err() {
        return;
    }
    let count = fs::read_dir(&save)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("slot.sav")
        })
        .count();
    if count < 2 {
        eprintln!("skipping: filesystem folds case");
        return;
    }
    assert!(matches!(
        back_up(&save, &root, &limits()),
        Err(BackupError::DuplicateName { .. })
    ));
    assert_no_staging(&root);
}

#[test]
fn rejects_over_limit_inputs() {
    let (_temp, save, root) = setup();
    let default = limits();
    let entries = fs::read_dir(&save).unwrap().count();
    assert!(entries > 0);
    let all = scan(&save, &default).unwrap();

    let cases: Vec<(&str, BackupLimits)> = vec![
        (
            "entry count",
            BackupLimits {
                max_entries: all.len() - 1,
                ..default
            },
        ),
        (
            "file size",
            BackupLimits {
                max_file_bytes: 1000,
                ..default
            },
        ),
        (
            "total size",
            BackupLimits {
                max_total_bytes: 70_100,
                ..default
            },
        ),
        (
            "path depth",
            BackupLimits {
                max_depth: 3,
                ..default
            },
        ),
    ];
    for (what, bounded) in cases {
        match back_up(&save, &root, &bounded) {
            Err(BackupError::LimitExceeded { what: found, .. }) => assert_eq!(found, what),
            other => panic!("{what}: {other:?}"),
        }
        assert_no_staging(&root);
        assert!(!root.join(RECEIPT_FILE).exists());
    }
    let short_names = BackupLimits {
        max_name_bytes: 10,
        ..default
    };
    assert!(matches!(
        back_up(&save, &root, &short_names),
        Err(BackupError::InvalidName {
            reason: "name is too long",
            ..
        })
    ));
    // The exact boundary values pass.
    let exact = BackupLimits {
        max_entries: all.len(),
        max_file_bytes: 70_000,
        max_total_bytes: all.iter().map(|e| e.len).sum(),
        max_depth: 4,
        max_name_bytes: 255,
    };
    back_up(&save, &root, &exact).unwrap();
}

#[test]
fn file_growing_past_limit_during_copy_is_caught() {
    struct Grow(PathBuf);
    impl BackupIo for Grow {
        fn after_file_copied(&mut self, rel: &str, _staged: &Path) -> io::Result<()> {
            if rel == "empty.bin" {
                fs::write(&self.0, vec![7u8; 5000])?;
            }
            Ok(())
        }
    }
    let (_temp, save, root) = setup();
    fs::write(save.join("slot1/save.bin"), b"ok").unwrap();
    fs::write(save.join("slot1/deep/er/data.dat"), b"ok").unwrap();
    fs::write(save.join("header.txt"), vec![1u8; 10]).unwrap();
    let tight = BackupLimits {
        max_file_bytes: 1000,
        ..limits()
    };
    let mut hook = Grow(save.join("header.txt"));
    match back_up_with(&save, &root, &tight, &mut hook) {
        Err(BackupError::LimitExceeded {
            what: "file size",
            path,
        }) => assert_eq!(path, "header.txt"),
        other => panic!("{other:?}"),
    }
    assert_no_staging(&root);
    assert!(!root.join(RECEIPT_FILE).exists());
}

fn tree_with_prior() -> (TempDir, PathBuf, PathBuf, Receipt, TreeSnapshot) {
    let (temp, save, root) = setup();
    let first = back_up(&save, &root, &limits()).unwrap();
    let before = snapshot_tree(&root);
    fs::write(save.join("header.txt"), b"changed after the first backup").unwrap();
    (temp, save, root, first, before)
}

fn assert_prior_intact(root: &Path, first: &Receipt, before: &BTreeMap<String, Option<Vec<u8>>>) {
    assert_no_staging(root);
    assert_eq!(&snapshot_tree(root), before);
    assert_eq!(&read_receipt(root, &limits()).unwrap(), first);
}

#[test]
fn copy_failure_preserves_prior_backup() {
    struct FailAt(usize);
    impl BackupIo for FailAt {
        fn after_file_copied(&mut self, _rel: &str, _staged: &Path) -> io::Result<()> {
            if self.0 == 0 {
                return Err(io::Error::other("injected copy failure"));
            }
            self.0 -= 1;
            Ok(())
        }
    }
    let (temp, save, root, first, before) = tree_with_prior();
    for fail_at in [0, 2] {
        let result = back_up_with(&save, &root, &limits(), &mut FailAt(fail_at));
        assert!(matches!(result, Err(BackupError::Io(_))), "{result:?}");
        assert_prior_intact(&root, &first, &before);
    }
    // The prior backup still restores to the first state.
    let dest = temp.sub("restored");
    restore(&root, &dest, &limits()).unwrap();
    assert_eq!(fs::read(dest.join("header.txt")).unwrap(), b"fake header\n");
}

#[test]
fn first_backup_failure_leaves_no_receipt() {
    struct FailAll;
    impl BackupIo for FailAll {
        fn after_file_copied(&mut self, _rel: &str, _staged: &Path) -> io::Result<()> {
            Err(io::Error::other("injected"))
        }
    }
    let (_temp, save, root) = setup();
    assert!(back_up_with(&save, &root, &limits(), &mut FailAll).is_err());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn verification_failure_preserves_prior_backup() {
    #[derive(Clone, Copy)]
    enum Damage {
        FlipByte,
        Truncate,
        Delete,
        ExtraFile,
    }
    struct Corrupt(Damage);
    impl BackupIo for Corrupt {
        fn before_verify(&mut self, staging: &Path) -> io::Result<()> {
            let target = staging.join("slot1/save.bin");
            match self.0 {
                Damage::FlipByte => {
                    let mut bytes = fs::read(&target)?;
                    bytes[3] ^= 0x55;
                    fs::write(&target, bytes)
                }
                Damage::Truncate => fs::write(&target, b"short"),
                Damage::Delete => fs::remove_file(&target),
                Damage::ExtraFile => fs::write(staging.join("extra"), b"x"),
            }
        }
    }
    let (_temp, save, root, first, before) = tree_with_prior();
    for damage in [
        Damage::FlipByte,
        Damage::Truncate,
        Damage::Delete,
        Damage::ExtraFile,
    ] {
        let result = back_up_with(&save, &root, &limits(), &mut Corrupt(damage));
        assert!(
            matches!(result, Err(BackupError::Verification { .. })),
            "{result:?}"
        );
        assert_prior_intact(&root, &first, &before);
    }
}

#[test]
fn source_changed_during_copy_fails_verification() {
    struct Mutate(PathBuf, bool);
    impl BackupIo for Mutate {
        fn before_verify(&mut self, _staging: &Path) -> io::Result<()> {
            if self.1 {
                fs::remove_file(&self.0)
            } else {
                let mut bytes = fs::read(&self.0)?;
                bytes[0] ^= 0xFF;
                fs::write(&self.0, bytes)
            }
        }
    }
    let (_temp, save, root, first, before) = tree_with_prior();
    for remove in [false, true] {
        let mut hook = Mutate(save.join("slot1/save.bin"), remove);
        let result = back_up_with(&save, &root, &limits(), &mut hook);
        assert!(
            matches!(&result, Err(BackupError::SourceChanged { path }) if path == "slot1/save.bin"),
            "{result:?}"
        );
        assert_prior_intact(&root, &first, &before);
        build_fake_save_file(&save);
    }
}

fn build_fake_save_file(save: &Path) {
    fs::write(save.join("slot1/save.bin"), binary_bytes()).unwrap();
}

#[test]
fn receipt_round_trips_and_has_the_documented_format() {
    let (_temp, save, root) = setup();
    let receipt = back_up(&save, &root, &limits()).unwrap();
    let text = String::from_utf8(fs::read(root.join(RECEIPT_FILE)).unwrap()).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("oot-saves-receipt v1"));
    assert_eq!(
        lines.next(),
        Some(format!("generation {}", receipt.generation).as_str())
    );
    assert_eq!(
        lines.next(),
        Some(format!("entries {}", receipt.entries.len()).as_str())
    );
    assert!(text.contains("\ndir slot1/deep\n"));
    assert!(text.contains(
        "\nfile 0 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 empty.bin\n"
    ));
    assert!(text.contains(" slot with space.sav\n"));
    assert_eq!(
        Receipt::parse(&receipt.encode(), &limits()).unwrap(),
        receipt
    );
}

#[test]
fn receipt_parser_is_strict() {
    let (_temp, save, root) = setup();
    let receipt = back_up(&save, &root, &limits()).unwrap();
    let good = String::from_utf8(receipt.encode()).unwrap();
    let digest = "0".repeat(64);
    let mutations: Vec<(&str, String)> = vec![
        ("version", good.replacen("v1", "v2", 1)),
        ("crlf", good.replace('\n', "\r\n")),
        ("no newline", good.trim_end().to_owned()),
        ("trailing line", format!("{good}extra\n")),
        ("count high", good.replacen("entries ", "entries 9", 1)),
        (
            "count low",
            good.replacen(
                &format!("entries {}", receipt.entries.len()),
                "entries 1",
                1,
            ),
        ),
        (
            "generation traversal",
            good.replacen(&receipt.generation, "generation-../x", 1),
        ),
        (
            "generation upper",
            good.replacen(&receipt.generation, "generation-ABC", 1),
        ),
        ("uppercase hex", good.replacen("e3b0c442", "E3B0C442", 1)),
        (
            "short hex",
            good.replacen("e3b0c44298fc1c14", "e3b0c442", 1),
        ),
        (
            "traversal path",
            good.replacen("dir slot1/deep\n", "dir slot1/../deep\n", 1),
        ),
        (
            "unknown kind",
            good.replacen("dir slot1/deep", "link slot1/deep", 1),
        ),
        (
            "missing parent",
            good.replacen(
                "dir slot1/deep\n",
                &format!("dir slot1/deep\nfile 1 {digest} nodir/x\n"),
                1,
            ),
        ),
        ("plus length", good.replacen("file 0 ", "file +0 ", 1)),
    ];
    for (label, text) in mutations {
        assert!(
            Receipt::parse(text.as_bytes(), &limits()).is_err(),
            "{label} should be rejected"
        );
    }
    // Order and duplicates.
    let swapped = {
        let mut lines: Vec<&str> = good.lines().collect();
        let last = lines.len() - 1;
        lines.swap(last, last - 1);
        format!("{}\n", lines.join("\n"))
    };
    assert!(Receipt::parse(swapped.as_bytes(), &limits()).is_err());
    assert!(Receipt::parse(&vec![b'x'; (MAX_RECEIPT_BYTES + 1) as usize], &limits()).is_err());
    let tight = BackupLimits {
        max_entries: 2,
        ..limits()
    };
    assert!(Receipt::parse(good.as_bytes(), &tight).is_err());
}

#[test]
fn backup_directories_are_private_on_unix() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        struct Probe(std::sync::mpsc::Sender<u32>);
        impl BackupIo for Probe {
            fn before_verify(&mut self, staging: &Path) -> io::Result<()> {
                let mode = fs::metadata(staging)?.permissions().mode() & 0o777;
                self.0.send(mode).unwrap();
                Ok(())
            }
        }
        let (_temp, save, root) = setup();
        let (tx, rx) = std::sync::mpsc::channel();
        back_up_with(&save, &root, &limits(), &mut Probe(tx)).unwrap();
        assert_eq!(rx.recv().unwrap(), 0o700);
    }
}

#[test]
fn colliding_generation_directory_is_not_deleted_on_failure() {
    struct Collide;
    impl BackupIo for Collide {
        fn before_publish(&mut self, generation_path: &Path) -> io::Result<()> {
            fs::create_dir(generation_path)?;
            fs::write(generation_path.join("foreign"), b"not ours")
        }
    }
    let (_temp, save, root, first, _before) = tree_with_prior();
    let result = back_up_with(&save, &root, &limits(), &mut Collide);
    assert!(matches!(result, Err(BackupError::Io(_))), "{result:?}");
    let foreign: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("foreign").exists())
        .collect();
    assert_eq!(foreign.len(), 1, "the foreign directory must survive");
    assert_eq!(fs::read(foreign[0].join("foreign")).unwrap(), b"not ours");
    assert_eq!(read_receipt(&root, &limits()).unwrap(), first);
    assert!(root.join(&first.generation).is_dir());
    assert_no_staging(&root);
}

#[test]
fn failure_between_generation_rename_and_receipt_keeps_prior_and_removes_new_generation() {
    struct FailReceipt;
    impl BackupIo for FailReceipt {
        fn before_receipt(&mut self, generation_path: &Path) -> io::Result<()> {
            assert!(generation_path.is_dir());
            Err(io::Error::other("injected"))
        }
    }
    let (_temp, save, root, first, before) = tree_with_prior();
    assert!(back_up_with(&save, &root, &limits(), &mut FailReceipt).is_err());
    assert_prior_intact(&root, &first, &before);
}

#[test]
fn orphan_generation_from_a_dead_process_is_not_current_and_is_left_alone() {
    let (temp, save, root, first, _before) = tree_with_prior();
    // A process that died after renaming a generation but before the receipt.
    let orphan = root.join("generation-dead-0-0");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.join("stale"), b"stale").unwrap();
    assert_eq!(read_receipt(&root, &limits()).unwrap(), first);
    let dest = temp.sub("restored-orphan");
    restore(&root, &dest, &limits()).unwrap();
    assert!(!dest.join("stale").exists());
    fs::remove_dir_all(&dest).unwrap();
    fs::create_dir(&dest).unwrap();

    let second = back_up(&save, &root, &limits()).unwrap();
    assert_ne!(second.generation, "generation-dead-0-0");
    assert!(
        orphan.join("stale").exists(),
        "orphan is not ours to delete"
    );
    assert!(!root.join(&first.generation).exists());
    restore(&root, &dest, &limits()).unwrap();
    assert_eq!(
        fs::read(dest.join("header.txt")).unwrap(),
        b"changed after the first backup"
    );
}

#[test]
fn huge_limits_do_not_overflow_or_preallocate() {
    let (temp, save, root) = setup();
    let huge = BackupLimits {
        max_entries: usize::MAX,
        max_file_bytes: u64::MAX,
        max_total_bytes: u64::MAX,
        ..limits()
    };
    let receipt = back_up(&save, &root, &huge).unwrap();
    let dest = temp.sub("restored");
    assert_eq!(restore(&root, &dest, &huge).unwrap(), receipt);
    let hostile = b"oot-saves-receipt v1\ngeneration generation-a\nentries 999999999\n";
    assert!(matches!(
        Receipt::parse(hostile, &huge),
        Err(BackupError::Receipt("fewer entries than declared"))
    ));
}

#[test]
fn oversized_directory_is_rejected_without_collecting_every_name() {
    let (_temp, save, root) = setup();
    for i in 0..40 {
        fs::write(save.join(format!("extra-{i}.bin")), b"x").unwrap();
    }
    let tight = BackupLimits {
        max_entries: 10,
        ..limits()
    };
    assert!(matches!(
        back_up(&save, &root, &tight),
        Err(BackupError::LimitExceeded {
            what: "entry count",
            ..
        })
    ));
    assert_no_staging(&root);
}

#[cfg(unix)]
#[test]
fn backup_root_that_is_a_symlink_is_refused() {
    let (temp, save, root) = setup();
    let link = temp.0.join("root-link");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    assert!(matches!(
        back_up(&save, &link, &limits()),
        Err(BackupError::Unsupported { .. })
    ));
    back_up(&save, &root, &limits()).unwrap();
    let dest = temp.sub("restored");
    assert!(matches!(
        restore(&link, &dest, &limits()),
        Err(BackupError::Unsupported { .. })
    ));
}

#[cfg(windows)]
#[test]
fn backup_root_that_is_a_junction_is_refused() {
    let (temp, save, root) = setup();
    let junction = temp.0.join("root-junction");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&root)
        .output()
        .unwrap();
    assert!(status.status.success(), "mklink /J failed: {status:?}");
    let result = back_up(&save, &junction, &limits());
    let restored = restore(&junction, &temp.sub("restored"), &limits());
    fs::remove_dir(&junction).unwrap();
    assert!(
        matches!(result, Err(BackupError::Unsupported { .. })),
        "{result:?}"
    );
    assert!(matches!(restored, Err(BackupError::Unsupported { .. })));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn open_regular_refuses_directories() {
    let (_temp, save, _root) = setup();
    assert!(matches!(
        open_regular(&save.join("slot1"), "slot1"),
        Err(BackupError::Unsupported { .. })
    ));
    assert!(open_regular(&save.join("header.txt"), "header.txt").is_ok());
}

#[cfg(unix)]
#[test]
fn open_regular_refuses_a_symlink_and_a_swapped_file() {
    let (temp, save, _root) = setup();
    let outside = temp.sub("outside");
    fs::write(outside.join("secret.txt"), b"x").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), save.join("l")).unwrap();
    assert!(matches!(
        open_regular(&save.join("l"), "l"),
        Err(BackupError::Unsupported { .. })
    ));
    // Identity of the checked path must match the opened handle.
    let before = fs::symlink_metadata(save.join("header.txt")).unwrap();
    let other = fs::File::open(outside.join("secret.txt"))
        .unwrap()
        .metadata()
        .unwrap();
    assert!(!same_file_identity(&before, &other));
}

#[test]
fn console_device_names_are_rejected() {
    assert!(validate_name("CONIN$", 255).is_err());
    assert!(validate_name("conout$.txt", 255).is_err());
}
