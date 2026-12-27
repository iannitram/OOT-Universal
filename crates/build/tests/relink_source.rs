//! Pinned-source staging. Every repository, file and patch here is authored in this file;
//! the one test against the real pin only runs when the pin is in the local git objects.

use oot_build_probe::relink_source::{
    stage_relink_source, FileHash, PatchEntry, PatchManifest, SourceError, SourceProvenance,
};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "oot-relink-source-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            seq
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

const ONE: &str = "one\ntwo\nthree\n";
const TWO: &str = "alpha\nbeta\n";
const PATCH_1: &str = "diff --git a/src/one.txt b/src/one.txt\n--- a/src/one.txt\n+++ b/src/one.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n";
const PATCH_2: &str = "diff --git a/src/one.txt b/src/one.txt\n--- a/src/one.txt\n+++ b/src/one.txt\n@@ -1,3 +1,3 @@\n one\n TWO\n-three\n+THREE\ndiff --git a/lib/two.txt b/lib/two.txt\n--- a/lib/two.txt\n+++ b/lib/two.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+BETA\n";
const AFTER_1: &str = "one\nTWO\nthree\n";
const AFTER_2_ONE: &str = "one\nTWO\nTHREE\n";
const AFTER_2_TWO: &str = "alpha\nBETA\n";

struct Fixture {
    root: TempDir,
    git_dir: PathBuf,
    patches: PathBuf,
    pin: String,
    staging: PathBuf,
}

fn fixture() -> Fixture {
    let root = TempDir::new();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("lib")).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("src/one.txt"), ONE).unwrap();
    fs::write(repo.join("lib/two.txt"), TWO).unwrap();
    fs::write(repo.join("top.txt"), "top\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "authored fixture"]);
    let pin = git(&repo, &["rev-parse", "HEAD"]);
    let patches = root.join("patches");
    fs::create_dir(&patches).unwrap();
    fs::write(patches.join("p1.patch"), PATCH_1).unwrap();
    fs::write(patches.join("p2.patch"), PATCH_2).unwrap();
    let staging = root.join("staging");
    Fixture {
        git_dir: repo.join(".git"),
        root,
        patches,
        pin,
        staging,
    }
}

fn fh(path: &str, content: &str) -> FileHash {
    FileHash {
        path: path.to_string(),
        sha256: sha(content.as_bytes()),
    }
}

fn series(pin: &str) -> PatchManifest {
    PatchManifest {
        pin: pin.to_string(),
        patches: vec![
            PatchEntry {
                name: "p1.patch".into(),
                sha256: sha(PATCH_1.as_bytes()),
                before: vec![fh("src/one.txt", ONE)],
                after: vec![fh("src/one.txt", AFTER_1)],
            },
            PatchEntry {
                name: "p2.patch".into(),
                sha256: sha(PATCH_2.as_bytes()),
                before: vec![fh("lib/two.txt", TWO), fh("src/one.txt", AFTER_1)],
                after: vec![
                    fh("lib/two.txt", AFTER_2_TWO),
                    fh("src/one.txt", AFTER_2_ONE),
                ],
            },
        ],
    }
}

fn run(f: &Fixture, m: &PatchManifest) -> Result<SourceProvenance, SourceError> {
    stage_relink_source(&f.git_dir, m, &f.patches, &f.staging)
}

#[test]
fn stages_the_pin_and_applies_the_series_in_order() {
    let f = fixture();
    let m = series(&f.pin);
    let p = run(&f, &m).unwrap();
    assert_eq!(p.pin, f.pin);
    assert_eq!(p.series_digest, m.series_digest());
    assert_eq!(p.file_count, 3);
    assert_eq!(p.patch_count, 2);
    assert_eq!(
        fs::read_to_string(f.staging.join("src/one.txt")).unwrap(),
        AFTER_2_ONE
    );
    assert_eq!(
        fs::read_to_string(f.staging.join("lib/two.txt")).unwrap(),
        AFTER_2_TWO
    );
    assert_eq!(
        fs::read_to_string(f.staging.join("top.txt")).unwrap(),
        "top\n"
    );
    assert_eq!(
        p.patched_files,
        vec![
            fh("lib/two.txt", AFTER_2_TWO),
            fh("src/one.txt", AFTER_2_ONE)
        ]
    );
}

#[test]
fn patched_evidence_is_separate_from_the_pin() {
    let f = fixture();
    let p = run(&f, &series(&f.pin)).unwrap();
    // The pin names the unmodified tree; the patched hashes differ from the donor hashes.
    assert_ne!(p.patched_files[1].sha256, sha(ONE.as_bytes()));
}

#[test]
fn series_digest_depends_on_order_and_pin() {
    let f = fixture();
    let a = series(&f.pin);
    let mut b = series(&f.pin);
    b.patches.reverse();
    assert_eq!(a.series_digest(), series(&f.pin).series_digest());
    assert_ne!(a.series_digest(), b.series_digest());
    assert_ne!(a.series_digest(), series(&"0".repeat(40)).series_digest());
}

#[test]
fn a_swapped_series_order_is_refused() {
    let f = fixture();
    let mut m = series(&f.pin);
    m.patches.reverse();
    assert!(matches!(
        run(&f, &m),
        Err(SourceError::DonorMismatch { .. })
    ));
    assert!(!f.staging.exists());
}

#[test]
fn a_tampered_patch_file_is_refused_before_it_is_applied() {
    let f = fixture();
    fs::write(f.patches.join("p1.patch"), PATCH_1.replace("TWO", "2WO")).unwrap();
    let err = run(&f, &series(&f.pin)).unwrap_err();
    assert!(matches!(err, SourceError::PatchHashMismatch { ref name, .. } if name == "p1.patch"));
    assert!(!f.staging.exists());
}

#[test]
fn a_missing_patch_file_is_refused() {
    let f = fixture();
    fs::remove_file(f.patches.join("p2.patch")).unwrap();
    assert!(matches!(run(&f, &series(&f.pin)), Err(SourceError::Io(_))));
    assert!(!f.staging.exists());
}

#[test]
fn a_donor_hash_mismatch_is_refused() {
    let f = fixture();
    let mut m = series(&f.pin);
    m.patches[0].before[0] = fh("src/one.txt", "something else\n");
    let err = run(&f, &m).unwrap_err();
    assert!(matches!(err, SourceError::DonorMismatch { ref path, .. } if path == "src/one.txt"));
    assert!(!f.staging.exists());
}

#[test]
fn a_missing_donor_file_is_refused() {
    let f = fixture();
    let mut m = series(&f.pin);
    m.patches[0].before[0].path = "src/gone.txt".into();
    m.patches[0].after[0].path = "src/gone.txt".into();
    assert!(matches!(
        run(&f, &m),
        Err(SourceError::DonorMismatch { .. })
    ));
}

#[test]
fn a_patched_hash_mismatch_is_refused() {
    let f = fixture();
    let mut m = series(&f.pin);
    m.patches[1].after[1] = fh("src/one.txt", "wrong\n");
    let err = run(&f, &m).unwrap_err();
    assert!(matches!(err, SourceError::PatchedMismatch { ref path, .. } if path == "src/one.txt"));
    assert!(!f.staging.exists());
}

#[test]
fn a_patch_touching_an_undeclared_file_is_refused() {
    let f = fixture();
    let extra = format!(
        "{PATCH_1}diff --git a/top.txt b/top.txt\n--- a/top.txt\n+++ b/top.txt\n@@ -1 +1 @@\n-top\n+TOP\n"
    );
    fs::write(f.patches.join("p1.patch"), &extra).unwrap();
    let mut m = series(&f.pin);
    m.patches[0].sha256 = sha(extra.as_bytes());
    let err = run(&f, &m).unwrap_err();
    assert!(matches!(err, SourceError::PatchScope { ref name, .. } if name == "p1.patch"));
    assert!(!f.staging.exists());
}

#[test]
fn a_patch_that_does_not_apply_is_refused() {
    let f = fixture();
    let bad = PATCH_1.replace("-two", "-not there");
    fs::write(f.patches.join("p1.patch"), &bad).unwrap();
    let mut m = series(&f.pin);
    m.patches[0].sha256 = sha(bad.as_bytes());
    let err = run(&f, &m).unwrap_err();
    assert!(matches!(err, SourceError::PatchRejected { ref name, .. } if name == "p1.patch"));
    assert!(!f.staging.exists());
}

#[test]
fn a_pin_that_is_not_in_the_objects_is_refused() {
    let f = fixture();
    let m = series(&"1".repeat(40));
    assert!(matches!(run(&f, &m), Err(SourceError::PinNotFound { .. })));
    assert!(!f.staging.exists());
}

#[test]
fn a_pin_that_names_a_blob_not_a_commit_is_refused() {
    let f = fixture();
    let blob = git(&f.root.join("repo"), &["rev-parse", "HEAD:top.txt"]);
    assert!(matches!(
        run(&f, &series(&blob)),
        Err(SourceError::PinNotFound { .. })
    ));
}

#[test]
fn an_existing_staging_directory_is_refused_and_left_alone() {
    let f = fixture();
    fs::create_dir(&f.staging).unwrap();
    fs::write(f.staging.join("keep.txt"), "keep").unwrap();
    assert!(matches!(
        run(&f, &series(&f.pin)),
        Err(SourceError::StagingExists(_))
    ));
    assert_eq!(
        fs::read_to_string(f.staging.join("keep.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn a_symlink_in_the_pinned_tree_is_refused() {
    let f = fixture();
    let repo = f.root.join("repo");
    fs::write(repo.join("link-target"), "src/one.txt").unwrap();
    let oid = git(&repo, &["hash-object", "-w", "link-target"]);
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{oid},link"),
        ],
    );
    git(&repo, &["commit", "-q", "-m", "add link"]);
    let pin = git(&repo, &["rev-parse", "HEAD"]);
    let mut m = series(&pin);
    m.patches.clear();
    let err = run(&f, &m).unwrap_err();
    assert!(matches!(err, SourceError::UnsupportedEntry(ref p) if p == "link"));
    assert!(!f.staging.exists());
}

#[test]
fn staging_inside_an_enclosing_repository_still_applies_the_series() {
    let f = fixture();
    let outer = f.root.join("outer");
    fs::create_dir_all(&outer).unwrap();
    git(&outer, &["init", "-q"]);
    let staging = outer.join("target").join("staging");
    fs::create_dir_all(staging.parent().unwrap()).unwrap();
    stage_relink_source(&f.git_dir, &series(&f.pin), &f.patches, &staging).unwrap();
    assert_eq!(
        fs::read_to_string(staging.join("src/one.txt")).unwrap(),
        AFTER_2_ONE
    );
    assert_eq!(
        fs::read_to_string(staging.join("lib/two.txt")).unwrap(),
        AFTER_2_TWO
    );
}

#[test]
fn an_oversize_blob_is_refused_instead_of_hanging() {
    let f = fixture();
    let repo = f.root.join("repo");
    let big = fs::File::create(repo.join("big.bin")).unwrap();
    big.set_len(257 * 1024 * 1024).unwrap();
    drop(big);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "big"]);
    let pin = git(&repo, &["rev-parse", "HEAD"]);
    let mut m = series(&pin);
    m.patches.clear();
    let (tx, rx) = std::sync::mpsc::channel();
    let git_dir = f.git_dir.clone();
    let patches = f.patches.clone();
    let staging = f.staging.clone();
    std::thread::spawn(move || {
        let _ = tx.send(stage_relink_source(&git_dir, &m, &patches, &staging));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("staging must fail closed, not hang");
    assert!(matches!(result, Err(SourceError::UnsupportedEntry(ref p)) if p == "big.bin"));
    assert!(!f.staging.exists());
}

#[cfg(unix)]
mod unix_modes {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_executable_bit_is_kept() {
        let f = fixture();
        let repo = f.root.join("repo");
        fs::write(repo.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(repo.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "script"]);
        let pin = git(&repo, &["rev-parse", "HEAD"]);
        let mut m = series(&pin);
        m.patches.clear();
        run(&f, &m).unwrap();
        let mode = fs::metadata(f.staging.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        let plain = fs::metadata(f.staging.join("top.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(plain & 0o111, 0);
    }
}

mod manifest {
    use super::*;

    const PIN: &str = "16cba0845075868d211c63674156fa37401d852e";
    fn h(c: char) -> String {
        c.to_string().repeat(64)
    }
    fn good() -> String {
        format!(
            "# comment\nformat oot-relink-patches.v1\npin {PIN}\n\npatch a.patch {}\nbefore x/y.c {}\nafter x/y.c {}\n",
            h('a'),
            h('b'),
            h('c')
        )
    }

    #[test]
    fn parses_a_valid_manifest() {
        let m = PatchManifest::parse(&good()).unwrap();
        assert_eq!(m.pin, PIN);
        assert_eq!(m.patches.len(), 1);
        assert_eq!(m.patches[0].name, "a.patch");
        assert_eq!(m.patches[0].before[0].path, "x/y.c");
    }

    #[test]
    fn rejects_malformed_manifests() {
        let cases = [
            good().replace("format oot-relink-patches.v1\n", ""),
            good().replace("v1", "v2"),
            good().replace(&format!("pin {PIN}\n"), ""),
            good().replace(PIN, "main"),
            good().replace(PIN, &PIN.to_uppercase()),
            good().replace(&h('a'), "abc"),
            good().replace("before x/y.c", "before ../y.c"),
            good().replace("before x/y.c", "before /y.c"),
            good().replace("before x/y.c", "before x\\y.c"),
            good().replace("a.patch", "../a.patch"),
            good().replace("before", "frobnicate"),
            good().replace(&format!("after x/y.c {}\n", h('c')), ""),
            good().replace("after x/y.c", "after x/z.c"),
            format!("{}before x/y.c {}\n", good(), h('d')),
            format!(
                "{}patch a.patch {}\nbefore q {}\nafter q {}\n",
                good(),
                h('a'),
                h('a'),
                h('b')
            ),
            format!("{PIN}\n"),
            format!("format oot-relink-patches.v1\npin {PIN}\n"),
            format!(
                "format oot-relink-patches.v1\npin {PIN}\nbefore x {}\n",
                h('a')
            ),
        ];
        for (i, text) in cases.iter().enumerate() {
            assert!(
                matches!(PatchManifest::parse(text), Err(SourceError::Manifest(_))),
                "case {i} was accepted:\n{text}"
            );
        }
    }
}

/// Runs only where the pinned commit is in the local object database.
mod real_pin {
    use super::*;

    fn pinned_objects() -> Option<PathBuf> {
        let output = Command::new("git")
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let git_dir = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
        let pin = "16cba0845075868d211c63674156fa37401d852e^{commit}";
        let has = Command::new("git")
            .arg("--git-dir")
            .arg(&git_dir)
            .args(["cat-file", "-e", pin])
            .status()
            .ok()?
            .success();
        has.then_some(git_dir)
    }

    #[cfg(unix)]
    #[test]
    fn the_real_pin_takes_the_checked_in_series() {
        let Some(git_dir) = pinned_objects() else {
            eprintln!("skipped: the pinned commit is not in the local git objects");
            return;
        };
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/probes/steamos");
        let manifest =
            PatchManifest::parse(&fs::read_to_string(dir.join("patches.manifest")).unwrap())
                .unwrap();
        let tmp = TempDir::new();
        let staging = tmp.join("staging");
        let p = stage_relink_source(&git_dir, &manifest, &dir, &staging).unwrap();
        assert_eq!(p.pin, "16cba0845075868d211c63674156fa37401d852e");
        assert_eq!(p.patch_count, 1);
        assert_eq!(p.patched_files.len(), 4);
        assert!(p.file_count > 1000);
        assert!(staging.join("gpu/vk/vk_main.cpp").is_file());
    }

    #[test]
    fn the_real_pin_takes_the_default_adaptive_prompt_patch_series() {
        use oot_build_probe::relink_source::{
            default_relink_patch_manifest, write_default_relink_patches,
        };
        let manifest = default_relink_patch_manifest();
        assert_eq!(manifest.pin, "16cba0845075868d211c63674156fa37401d852e");
        assert_eq!(manifest.patches.len(), 1);
        assert_eq!(manifest.patches[0].before.len(), 13);
        let tmp = TempDir::new();
        let patch_dir = tmp.join("patches");
        let written = write_default_relink_patches(&patch_dir).unwrap();
        assert_eq!(written.series_digest(), manifest.series_digest());

        let Some(git_dir) = pinned_objects() else {
            eprintln!("skipped: the pinned commit is not in the local git objects");
            return;
        };
        let staging = tmp.join("staging-prompts");
        let p = stage_relink_source(&git_dir, &written, &patch_dir, &staging).unwrap();
        assert_eq!(p.pin, "16cba0845075868d211c63674156fa37401d852e");
        assert_eq!(p.patch_count, 1);
        assert_eq!(p.patched_files.len(), 13);
        assert!(p.file_count > 1000);
        assert!(staging.join("host/prompts.c").is_file());
        assert!(staging.join("gpu/vk/prompt_tex.h").is_file());
    }
}
