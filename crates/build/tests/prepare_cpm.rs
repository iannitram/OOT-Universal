#![cfg(unix)]

//! `tools/probes/steamos/prepare_cpm.sh` against authored local repositories. No network and
//! no real header tree is used.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TEMP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let seq = NEXT_TEMP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "oot-prepare-cpm-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/probes/steamos/prepare_cpm.sh")
        .canonicalize()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@users.noreply.github.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@users.noreply.github.com")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// An authored repository `<base>/<repo>` with one file; returns its commit.
fn repo(base: &Path, repo: &str, file: &str) -> String {
    let dir = base.join(repo);
    fs::create_dir_all(dir.join(Path::new(file).parent().unwrap())).unwrap();
    git(&dir, &["init", "--quiet"]);
    fs::write(dir.join(file), format!("authored {repo}\n")).unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "authored"]);
    git(&dir, &["rev-parse", "HEAD"])
}

fn run(dest: &Path, extra: &[&str]) -> Output {
    Command::new("bash")
        .arg(script())
        .arg(dest)
        .args(extra)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap()
}

struct Authored {
    temp: TempDir,
    base: String,
    pins: PathBuf,
    shas: [String; 3],
}

fn authored() -> Authored {
    let temp = TempDir::new();
    let remotes = temp.0.join("remotes");
    let a = repo(
        &remotes,
        "KhronosGroup/Vulkan-Headers",
        "include/vulkan/vulkan.h",
    );
    let b = repo(
        &remotes,
        "KhronosGroup/SPIRV-Headers",
        "include/spirv/unified1/spirv.h",
    );
    let c = repo(
        &remotes,
        "GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator",
        "include/vk_mem_alloc.h",
    );
    let pins = temp.0.join("pins.txt");
    fs::write(
        &pins,
        format!(
            "vulkanheaders/v1 KhronosGroup/Vulkan-Headers {a}\n\
             spirv-headers/v2 KhronosGroup/SPIRV-Headers {b}\n\
             vulkanmemoryallocator/v3 GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator {c}\n"
        ),
    )
    .unwrap();
    Authored {
        base: format!("file://{}", remotes.display()),
        pins,
        shas: [a, b, c],
        temp,
    }
}

#[test]
fn lays_out_the_cpm_cache_from_verified_commits() {
    let fx = authored();
    let dest = fx.temp.0.join("cpm");
    let output = run(
        &dest,
        &["--base", &fx.base, "--pins", fx.pins.to_str().unwrap()],
    );
    assert!(output.status.success(), "{output:?}");
    for (rel, file) in [
        ("vulkanheaders/v1", "include/vulkan/vulkan.h"),
        ("spirv-headers/v2", "include/spirv/unified1/spirv.h"),
        ("vulkanmemoryallocator/v3", "include/vk_mem_alloc.h"),
    ] {
        assert!(dest.join(rel).join(file).is_file(), "{rel}");
        assert!(!dest.join(rel).join(".git").exists(), "no .git in {rel}");
    }
    let stdout = String::from_utf8(output.stdout).unwrap();
    for sha in &fx.shas {
        assert!(stdout.contains(sha));
    }
    let leftovers: Vec<_> = fs::read_dir(&fx.temp.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("partial"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn a_commit_that_does_not_match_the_pin_leaves_nothing() {
    let fx = authored();
    // Point the second pin at a different (but existing) commit of its repository.
    let other = fx.temp.0.join("remotes/KhronosGroup/SPIRV-Headers");
    fs::write(other.join("second"), "x").unwrap();
    git(&other, &["add", "."]);
    git(&other, &["commit", "--quiet", "-m", "second"]);
    let wrong = "0".repeat(40);
    let pins = fs::read_to_string(&fx.pins)
        .unwrap()
        .replace(&fx.shas[1], &wrong);
    let pins_path = fx.temp.0.join("wrong.txt");
    fs::write(&pins_path, pins).unwrap();
    let dest = fx.temp.0.join("cpm");
    let output = run(
        &dest,
        &["--base", &fx.base, "--pins", pins_path.to_str().unwrap()],
    );
    assert!(!output.status.success());
    assert!(!dest.exists(), "nothing is published");
    assert!(fs::read_dir(&fx.temp.0).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains("partial")));
}

#[test]
fn refuses_an_existing_or_relative_destination() {
    let fx = authored();
    let args = ["--base", &fx.base, "--pins", fx.pins.to_str().unwrap()];
    let existing = fx.temp.0.join("exists");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("keep"), b"x").unwrap();
    assert!(!run(&existing, &args).status.success());
    assert!(existing.join("keep").is_file());
    assert!(!run(Path::new("relative-cpm"), &args).status.success());
}

#[test]
fn rejects_bad_pin_tables() {
    let fx = authored();
    for line in [
        "../escape KhronosGroup/Vulkan-Headers 74d8a6cb930c68ef617b202c3ff3c59d919e086b",
        "ok KhronosGroup/Vulkan-Headers ZZZZ",
        "ok KhronosGroup/Vulkan-Headers 74d8a6cb",
        "ok KhronosGroup/Vulkan-Headers 74d8a6cb930c68ef617b202c3ff3c59d919e086b extra",
        "ok -bad/repo 74d8a6cb930c68ef617b202c3ff3c59d919e086b",
        "ok bad/repo/sub 74d8a6cb930c68ef617b202c3ff3c59d919e086b",
        ". KhronosGroup/Vulkan-Headers 74d8a6cb930c68ef617b202c3ff3c59d919e086b",
    ] {
        let pins = fx.temp.0.join("bad.txt");
        fs::write(&pins, format!("{line}\n")).unwrap();
        let dest = fx.temp.0.join("cpm-bad");
        let output = run(
            &dest,
            &["--base", &fx.base, "--pins", pins.to_str().unwrap()],
        );
        assert!(!output.status.success(), "{line}");
        assert!(!dest.exists());
    }
}

#[test]
fn rejects_archive_containing_symlink() {
    let fx = authored();
    let sym_repo = fx.temp.0.join("remotes/KhronosGroup/Symlink-Test");
    fs::create_dir_all(&sym_repo).unwrap();
    git(&sym_repo, &["init", "--quiet"]);
    std::os::unix::fs::symlink("/etc/passwd", sym_repo.join("leak")).unwrap();
    git(&sym_repo, &["add", "."]);
    git(&sym_repo, &["commit", "--quiet", "-m", "symlink"]);
    let sha = git(&sym_repo, &["rev-parse", "HEAD"]);

    let pins = fx.temp.0.join("sym-pins.txt");
    fs::write(&pins, format!("sym/v1 KhronosGroup/Symlink-Test {sha}\n")).unwrap();
    let dest = fx.temp.0.join("cpm-sym");
    let output = run(
        &dest,
        &["--base", &fx.base, "--pins", pins.to_str().unwrap()],
    );
    assert!(!output.status.success(), "symlink in archive must fail");
    assert!(!dest.exists());
}

#[test]
fn default_pins_are_the_ones_the_base_workflow_checks_out() {
    let text = fs::read_to_string(script()).unwrap();
    for pin in [
        "vulkanheaders/v1.4.345 KhronosGroup/Vulkan-Headers 74d8a6cb930c68ef617b202c3ff3c59d919e086b",
        "spirv-headers/vulkan-sdk-1.4.341.0 KhronosGroup/SPIRV-Headers 04f10f650d514df88b76d25e83db360142c7b174",
        "vulkanmemoryallocator/v3.3.0 GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator 1d8f600fd424278486eade7ed3e877c99f0846b1",
    ] {
        assert!(text.contains(pin), "{pin}");
    }
}
