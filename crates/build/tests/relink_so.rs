#![cfg(target_os = "linux")]

use oot_build_probe::{
    build_relink_so, verify_relink_so_generation, BuildConfig, BuildError, VerifyError,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-relink-so-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap()
}
fn compiler() -> PathBuf {
    let path = std::env::var_os("OOT_BUILD_TEST_COMPILER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/clang"));
    assert!(
        path.is_absolute() && path.is_file() && path.is_executable(),
        "set OOT_BUILD_TEST_COMPILER to absolute native clang"
    );
    path.canonicalize().unwrap()
}
trait IsExecutable {
    fn is_executable(&self) -> bool;
}
impl IsExecutable for Path {
    fn is_executable(&self) -> bool {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(self).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
}

#[test]
#[ignore = "compiler-gated: explicitly run on Linux x86-64 with pinned ProjectReLink Git objects and Clang"]
fn native_emitted_generation_verification_tamper_failure_cancellation_and_cleanup() {
    let temp = TempDir::new();
    let output = temp.0.join("out");
    let config = BuildConfig {
        compiler: compiler(),
        output_root: output.clone(),
    };
    let relative_output = BuildConfig {
        compiler: config.compiler.clone(),
        output_root: PathBuf::from("relative-output"),
    };
    assert!(matches!(
        build_relink_so(&relative_output, &repo(), || false),
        Err(BuildError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput
    ));
    let previous = build_relink_so(&config, &repo(), || false)
        .expect("build emitted ADD/STR/LDR shared library");
    let record = verify_relink_so_generation(&previous).expect("verify emitted generation");
    assert_eq!(record.artifact_id, "oot-build-probe.relink-so.v1");
    assert!(record.library_size > 0);
    assert_eq!(
        fs::read_dir(&previous).unwrap().count(),
        2,
        "generation contains only SO and manifest"
    );

    let fake_repo = temp.0.join("fake");
    let worker_dir = fake_repo.join("tools/probes/shared-library");
    fs::create_dir_all(&worker_dir).unwrap();
    let worker = worker_dir.join("run-linux.sh");
    fs::write(&worker, "#!/bin/sh\nexit 19\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        build_relink_so(&config, &fake_repo, || false),
        Err(BuildError::SharedLibraryWorkerFailed { .. })
    ));
    assert_prior(&output, &previous);

    let damaged = temp.0.join("damaged");
    fs::create_dir(&damaged).unwrap();
    fs::copy(
        previous.join("oot-bridge.so"),
        damaged.join("oot-bridge.so"),
    )
    .unwrap();
    fs::copy(
        previous.join("artifact.manifest"),
        damaged.join("artifact.manifest"),
    )
    .unwrap();
    fs::write(damaged.join("oot-bridge.so"), b"tampered").unwrap();
    assert!(verify_relink_so_generation(&damaged).is_err());
    fs::remove_file(damaged.join("oot-bridge.so")).unwrap();
    fs::copy(
        previous.join("oot-bridge.so"),
        damaged.join("oot-bridge.so"),
    )
    .unwrap();
    fs::write(damaged.join("extra"), b"rejected").unwrap();
    assert!(matches!(
        verify_relink_so_generation(&damaged),
        Err(VerifyError::UnexpectedSharedLibraryEntries)
    ));
    fs::remove_file(damaged.join("extra")).unwrap();
    fs::remove_file(damaged.join("oot-bridge.so")).unwrap();
    std::os::unix::fs::symlink(
        previous.join("oot-bridge.so"),
        damaged.join("oot-bridge.so"),
    )
    .unwrap();
    assert!(
        verify_relink_so_generation(&damaged).is_err(),
        "symlinked library rejected"
    );
    fs::remove_file(damaged.join("oot-bridge.so")).unwrap();
    fs::write(
        damaged.join("oot-bridge.so"),
        fs::read(previous.join("oot-bridge.so")).unwrap(),
    )
    .unwrap();
    fs::write(
        damaged.join("artifact.manifest"),
        b"format_version=1\nartifact_id=bad\nlibrary_size=1\nsha256=00\n",
    )
    .unwrap();
    assert!(matches!(
        verify_relink_so_generation(&damaged),
        Err(VerifyError::InvalidSharedLibraryManifest(_))
    ));

    let outside_pid = temp.0.join("descendant.pid");
    fs::write(&worker, format!("#!/bin/sh\nsleep 60 &\necho $! > '{}'\necho $! > \"$4/descendant.pid\"\nwhile :; do sleep 1; done\n", outside_pid.display())).unwrap();
    let started = std::time::Instant::now();
    let mut observed_pid = None;
    let result = build_relink_so(&config, &fake_repo, || {
        fs::read_dir(&output)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|e| {
                let pid_path = e.path().join("descendant.pid");
                if let Ok(pid) = fs::read_to_string(pid_path) {
                    observed_pid = pid.trim().parse::<u32>().ok();
                    true
                } else {
                    false
                }
            })
    });
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(matches!(result, Err(BuildError::Cancelled)));
    assert_prior(&output, &previous);
    let pid = observed_pid.expect("observed descendant pid");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok();
        if stat
            .as_deref()
            .is_none_or(|s| s.split_whitespace().nth(2) == Some("Z"))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok();
    assert!(
        stat.as_deref()
            .is_none_or(|s| s.split_whitespace().nth(2) == Some("Z")),
        "worker descendant must not keep running after cancellation"
    );
}

fn assert_prior(root: &Path, previous: &Path) {
    let mut entries = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    entries.sort();
    assert_eq!(
        entries,
        vec![previous.to_path_buf()],
        "failed/cancelled stage is removed and last good remains"
    );
    assert!(verify_relink_so_generation(previous).is_ok());
}
