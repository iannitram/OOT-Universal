#[path = "native_failures/concurrent.rs"]
mod concurrent;

#[cfg(windows)]
#[path = "native_failures/windows_tree.rs"]
mod windows_tree;

use oot_build_probe::{
    build_synthetic, build_synthetic_keyed, build_synthetic_snapshot,
    build_synthetic_snapshot_keyed, compute_cache_key, lookup_verified_generation, staged_fixture,
    verify_generation, verify_keyed_generation, BuildConfig, BuildError, CacheKeyInputs,
    CompilerIdentity, TargetTriple, VerifyError, COMPILER_OPTIONS, SNAPSHOT_FIXTURE_ID,
    SYNTHETIC_FIXTURE_ID,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("oot-native-build-{nonce}-{id}"));
        fs::create_dir(&path).expect("create temporary test directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
const PROBE_NAME: &str = "probe.exe";
#[cfg(not(windows))]
const PROBE_NAME: &str = "probe";

fn native_compiler() -> PathBuf {
    let compiler = std::env::var_os("OOT_BUILD_TEST_COMPILER")
        .expect("set OOT_BUILD_TEST_COMPILER to an absolute native compiler path");
    let compiler = PathBuf::from(compiler);
    assert!(compiler.is_absolute(), "compiler path must be absolute");
    assert!(compiler.is_file(), "compiler path must exist");
    compiler
}

fn owned_snapshot() -> oot_copy::synthetic::OwnedSyntheticAcceptance {
    use oot_copy::synthetic::{read_synthetic_fixture, NamedAssetReader};
    let identity = oot_contracts::CopyIdentity::new("0400486024DEC000", "v131072", "e0f3ccfa")
        .expect("supported identity syntax");
    let mut manifest: &[u8] = b"oot-synthetic-fixture-v1\n";
    let mut payload: &[u8] = &[0x4f, 0x4f, 0x54, 0, 1, 0x7f, 0x80, 0xff];
    let mut assets = [
        NamedAssetReader::new("fixture/manifest.bin", &mut manifest),
        NamedAssetReader::new("fixture/payload.bin", &mut payload),
    ];
    read_synthetic_fixture(&identity, &mut assets).expect("authored snapshot fixture")
}

fn assert_probe_output(path: &Path) {
    let output = Command::new(path).output().expect("run probe");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        if cfg!(windows) {
            "synthetic-build-ok\r\n"
        } else {
            "synthetic-build-ok\n"
        }
    );
}

fn assert_prior_generation(root: &Path, previous: &Path) {
    let entries: Vec<_> = fs::read_dir(root)
        .expect("read output root")
        .map(|entry| entry.expect("read output root entry").file_name())
        .collect();
    assert_eq!(
        entries,
        [previous.file_name().expect("generation name")],
        "only the prior generation should remain"
    );
    let record =
        verify_generation(previous).expect("prior generation manifest should still verify");
    let output = Command::new(previous.join(PROBE_NAME))
        .current_dir(previous)
        .output()
        .expect("run prior generation probe");
    assert!(output.status.success());
    let expected = if record.fixture_id == SNAPSHOT_FIXTURE_ID {
        if cfg!(windows) {
            "synthetic-snapshot-ok\r\n"
        } else {
            "synthetic-snapshot-ok\n"
        }
    } else if cfg!(windows) {
        "synthetic-build-ok\r\n"
    } else {
        "synthetic-build-ok\n"
    };
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

fn copy_generation(source: &Path, destination: &Path) {
    fs::create_dir(destination).expect("create copied generation");
    fs::copy(source.join(PROBE_NAME), destination.join(PROBE_NAME)).expect("copy executable");
    fs::copy(
        source.join("artifact.manifest"),
        destination.join("artifact.manifest"),
    )
    .expect("copy artifact manifest");
}

fn compile_probe_wrapper(compiler: &Path, temp: &Path) -> PathBuf {
    // The stand-in runs inside the staging directory and copies our precompiled
    // fixture from two levels up. If a staged payload exists, corrupt its first byte.
    let wrapper_source = temp.join("wrapper.c");
    fs::write(
        &wrapper_source,
        r#"
#define _CRT_SECURE_NO_WARNINGS
#include <errno.h>
#include <stdio.h>
#ifndef _WIN32
#include <sys/stat.h>
#endif
int main(int argc, char **argv) {
    if (argc < 2) return 1;
    FILE *asset = fopen("fixture/payload.bin", "r+b");
    if (asset) {
        if (fputc(0, asset) == EOF || fclose(asset)) return 6;
    } else if (errno != ENOENT) {
        return 7;
    }
    FILE *in = fopen("../../probe-fixture", "rb");
    FILE *out = fopen(argv[argc - 1], "wb");
    if (!in || !out) return 2;
    int c;
    while ((c = fgetc(in)) != EOF) if (fputc(c, out) == EOF) return 3;
    if (ferror(in) || fclose(in) || fclose(out)) return 4;
#ifndef _WIN32
    if (chmod(argv[argc - 1], 0700)) return 5;
#endif
    return 0;
}

"#,
    )
    .expect("write wrapper source");
    let wrapper = temp.join(if cfg!(windows) {
        "wrapper.exe"
    } else {
        "wrapper"
    });
    compile_native_fixture(compiler, &wrapper_source, &wrapper);
    wrapper
}

fn compile_native_fixture(compiler: &Path, source: &Path, output: &Path) {
    let result = Command::new(compiler)
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O2"])
        .arg(source)
        .arg("-o")
        .arg(output)
        .output()
        .expect("run native compiler");
    assert!(
        result.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_success_compiler_failure_and_post_compile_cancellation() {
    let compiler = native_compiler();

    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    fs::create_dir(&output_root).expect("create output root");
    let config = BuildConfig {
        compiler: compiler.clone(),
        output_root: output_root.clone(),
    };

    // A real compile, execution, and publication establishes the good generation.
    let previous = build_synthetic(&config, || false).expect("native build should succeed");
    let previous_executable = previous.join(PROBE_NAME);
    assert_probe_output(&previous_executable);
    let record = verify_generation(&previous).expect("published manifest should verify");
    assert_eq!(record.format_version, 1);
    assert_eq!(record.fixture_id, SYNTHETIC_FIXTURE_ID);
    assert_eq!(
        record.executable_size,
        fs::metadata(&previous_executable).unwrap().len()
    );
    let manifest_text = fs::read_to_string(previous.join("artifact.manifest")).unwrap();
    assert!(!manifest_text.contains(&output_root.to_string_lossy().to_string()));

    // Compile a tiny native compiler stand-in. It receives the build's normal
    // compiler arguments, writes diagnostic text, and exits unsuccessfully.
    let failing_source = temp.0.join("failing_compiler.c");
    let failing_compiler = temp.0.join(if cfg!(windows) {
        "failing_compiler.exe"
    } else {
        "failing_compiler"
    });
    fs::write(
        &failing_source,
        "#include <stdio.h>\nint main(void) { fputs(\"synthetic compiler failure\\n\", stderr); return 23; }\n",
    )
    .expect("write compiler stand-in source");
    let standin_build = Command::new(&compiler)
        .arg("-std=c11")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-O2")
        .arg(&failing_source)
        .arg("-o")
        .arg(&failing_compiler)
        .output()
        .expect("compile compiler stand-in");
    assert!(
        standin_build.status.success(),
        "stand-in compilation failed: {}",
        String::from_utf8_lossy(&standin_build.stderr)
    );
    let failed = build_synthetic(
        &BuildConfig {
            compiler: failing_compiler,
            output_root: output_root.clone(),
        },
        || false,
    );
    match failed {
        Err(BuildError::CompilerFailed { status, stderr }) => {
            assert_eq!(status, Some(23));
            assert!(stderr.contains("synthetic compiler failure"));
        }
        other => panic!("expected compiler failure, got {other:?}"),
    }
    assert_prior_generation(&output_root, &previous);

    // Cancellation is triggered only by the check after the real compiler has
    // returned. The staged executable is run in that check, proving compilation
    // completed; cancellation then cleans staging and keeps the prior generation.
    let cancelled = build_synthetic(&config, || {
        assert_probe_output(&previous_executable);
        let staging_executable = fs::read_dir(&output_root)
            .expect("read output root during cancellation check")
            .map(|entry| entry.expect("read output root entry").path())
            .find_map(|path| {
                let is_staging = path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("staging-"));
                if is_staging
                    && !fs::read_dir(&path).unwrap().any(|entry| {
                        entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .starts_with("compiler-stderr-")
                    })
                {
                    let executable = path.join(PROBE_NAME);
                    executable.exists().then_some(executable)
                } else {
                    None
                }
            });
        if let Some(staging_executable) = staging_executable {
            assert_probe_output(&staging_executable);
            true
        } else {
            false
        }
    });
    assert!(matches!(cancelled, Err(BuildError::Cancelled)));
    assert_prior_generation(&output_root, &previous);

    // Cancellation after the manifest is written but before the staging rename
    // must leave the verified prior generation intact.
    let cancelled_before_publish = build_synthetic(&config, || {
        fs::read_dir(&output_root).unwrap().any(|entry| {
            let path = entry.unwrap().path();
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("staging-"))
                && path.join("artifact.manifest").exists()
        })
    });
    assert!(matches!(
        cancelled_before_publish,
        Err(BuildError::Cancelled)
    ));
    assert_prior_generation(&output_root, &previous);
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_snapshot_build_checks_bytes_eof_and_preserves_prior_generation_on_failure() {
    let compiler = native_compiler();
    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    let config = BuildConfig {
        compiler: compiler.clone(),
        output_root: output_root.clone(),
    };
    let prior = build_synthetic(&config, || false).expect("create prior generation");
    let snapshot = owned_snapshot();
    let generation = build_synthetic_snapshot(&config, &snapshot, || false)
        .expect("snapshot build should verify and publish");
    assert_eq!(
        verify_generation(&generation).unwrap().fixture_id,
        SNAPSHOT_FIXTURE_ID
    );
    assert_eq!(
        fs::read(generation.join("fixture/manifest.bin")).unwrap(),
        snapshot.manifest()
    );
    assert_eq!(
        fs::read(generation.join("fixture/payload.bin")).unwrap(),
        snapshot.payload()
    );
    let output = Command::new(generation.join(PROBE_NAME))
        .current_dir(&generation)
        .output()
        .expect("run published snapshot probe");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        if cfg!(windows) {
            "synthetic-snapshot-ok\r\n"
        } else {
            "synthetic-snapshot-ok\n"
        }
    );

    let cancelled = build_synthetic_snapshot(&config, &snapshot, || {
        fs::read_dir(&output_root)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry.file_name().to_string_lossy().starts_with("staging-")
                    && entry.path().join("artifact.manifest").exists()
            })
    });
    assert!(matches!(cancelled, Err(BuildError::Cancelled)));
    assert_probe_output(&prior.join(PROBE_NAME));
    verify_generation(&prior).unwrap();
    verify_generation(&generation).unwrap();
    assert_eq!(fs::read_dir(&output_root).unwrap().count(), 2);

    // The compiled fixture rejects an extra byte after an otherwise valid payload.
    let fixture_dir = temp.0.join("fixture");
    fs::create_dir(&fixture_dir).unwrap();
    fs::write(fixture_dir.join("manifest.bin"), snapshot.manifest()).unwrap();
    let mut bad_payload = snapshot.payload().to_vec();
    bad_payload.push(0);
    fs::write(fixture_dir.join("payload.bin"), bad_payload).unwrap();
    let source = temp.0.join("snapshot.c");
    fs::write(&source, include_str!("../fixtures/snapshot.c")).unwrap();
    let executable = temp.0.join("probe-fixture");
    compile_native_fixture(&compiler, &source, &executable);
    let rejected = Command::new(&executable)
        .current_dir(&temp.0)
        .output()
        .expect("run corrupted snapshot fixture");
    assert_eq!(rejected.status.code(), Some(23));
    assert_eq!(
        String::from_utf8_lossy(&rejected.stderr),
        if cfg!(windows) {
            "synthetic snapshot mismatch\r\n"
        } else {
            "synthetic snapshot mismatch\n"
        }
    );

    // The compiler stand-in damages one byte after staging and installs the
    // same compiled verifier. The build must fail its fixture readback.
    let wrapper = compile_probe_wrapper(&compiler, &temp.0);
    let corrupt_config = BuildConfig {
        compiler: wrapper,
        output_root: output_root.clone(),
    };
    match build_synthetic_snapshot(&corrupt_config, &snapshot, || false) {
        Err(BuildError::ProbeFailed { status, stderr }) => {
            assert_eq!(status, Some(23));
            assert_eq!(
                stderr,
                if cfg!(windows) {
                    "synthetic snapshot mismatch\r\n"
                } else {
                    "synthetic snapshot mismatch\n"
                }
            );
        }
        other => panic!("expected corrupted staged snapshot to fail, got {other:?}"),
    }
    assert_probe_output(&prior.join(PROBE_NAME));
    verify_generation(&prior).unwrap();
    verify_generation(&generation).unwrap();
    assert_eq!(fs::read_dir(&output_root).unwrap().count(), 2);

    // A compiler failure in the new API leaves both already published generations intact.
    let failing = BuildConfig {
        compiler: temp.0.join("missing-compiler"),
        output_root: output_root.clone(),
    };
    assert!(matches!(
        build_synthetic_snapshot(&failing, &snapshot, || false),
        Err(BuildError::CompilerLaunch(error)) if error.kind() == std::io::ErrorKind::NotFound
    ));
    assert_probe_output(&prior.join(PROBE_NAME));
    verify_generation(&prior).unwrap();
    verify_generation(&generation).unwrap();
    assert_eq!(
        fs::read_dir(&output_root).unwrap().count(),
        2,
        "failed snapshot attempt must leave prior generations and no staging directory"
    );
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_manifest_verifier_rejects_corrupt_and_truncated_records_and_artifacts() {
    let compiler = native_compiler();
    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    let generation = build_synthetic(
        &BuildConfig {
            compiler,
            output_root,
        },
        || false,
    )
    .expect("native build should publish");

    let cases = temp.0.join("cases");
    fs::create_dir(&cases).unwrap();

    let malformed = cases.join("malformed-metadata");
    copy_generation(&generation, &malformed);
    fs::write(malformed.join("artifact.manifest"), "format_version=2\n")
        .expect("write altered metadata");
    assert!(matches!(
        verify_generation(&malformed),
        Err(VerifyError::MalformedMetadata(_))
    ));

    let truncated_metadata = cases.join("truncated-metadata");
    copy_generation(&generation, &truncated_metadata);
    let manifest = fs::read(truncated_metadata.join("artifact.manifest")).unwrap();
    fs::write(
        truncated_metadata.join("artifact.manifest"),
        &manifest[..manifest.len() / 2],
    )
    .expect("truncate metadata");
    assert!(matches!(
        verify_generation(&truncated_metadata),
        Err(VerifyError::MalformedMetadata(_))
    ));

    let corrupt_metadata = cases.join("corrupt-metadata");
    copy_generation(&generation, &corrupt_metadata);
    let mut manifest = fs::read(corrupt_metadata.join("artifact.manifest")).unwrap();
    let digest_start = manifest
        .windows(7)
        .position(|window| window == b"sha256=")
        .unwrap()
        + 7;
    manifest[digest_start] = if manifest[digest_start] == b'0' {
        b'1'
    } else {
        b'0'
    };
    fs::write(corrupt_metadata.join("artifact.manifest"), manifest).expect("corrupt digest");
    assert!(matches!(
        verify_generation(&corrupt_metadata),
        Err(VerifyError::DigestMismatch)
    ));

    let truncated_artifact = cases.join("truncated-artifact");
    copy_generation(&generation, &truncated_artifact);
    let executable = truncated_artifact.join(PROBE_NAME);
    let bytes = fs::read(&executable).unwrap();
    fs::write(&executable, &bytes[..bytes.len() - 1]).expect("truncate executable");
    assert!(matches!(
        verify_generation(&truncated_artifact),
        Err(VerifyError::SizeMismatch { .. })
    ));

    let corrupt_artifact = cases.join("corrupt-artifact");
    copy_generation(&generation, &corrupt_artifact);
    let executable = corrupt_artifact.join(PROBE_NAME);
    let mut bytes = fs::read(&executable).unwrap();
    bytes[0] ^= 0x01;
    fs::write(&executable, bytes).expect("corrupt executable");
    assert!(matches!(
        verify_generation(&corrupt_artifact),
        Err(VerifyError::DigestMismatch)
    ));

    verify_generation(&generation).expect("original published generation remains valid");
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_probe_failures_preserve_previous_generation() {
    let compiler = native_compiler();
    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    let config = BuildConfig {
        compiler: compiler.clone(),
        output_root: output_root.clone(),
    };
    let previous = build_synthetic(&config, || false).expect("establish previous generation");

    let wrapper = compile_probe_wrapper(&compiler, &temp.0);
    let fixture_source = temp.0.join("bad_fixture.c");
    let fixture = temp.0.join("probe-fixture");
    let bad_config = BuildConfig {
        compiler: wrapper,
        output_root: output_root.clone(),
    };

    fs::write(
        &fixture_source,
        "#include <stdio.h>\nint main(void) { fputs(\"probe failure\", stderr); return 23; }\n",
    )
    .unwrap();
    compile_native_fixture(&compiler, &fixture_source, &fixture);
    match build_synthetic(&bad_config, || false) {
        Err(BuildError::ProbeFailed { status, stderr }) => {
            assert_eq!(status, Some(23));
            assert_eq!(stderr, "probe failure");
        }
        other => panic!("expected probe failure, got {other:?}"),
    }
    assert_prior_generation(&output_root, &previous);

    fs::write(
        &fixture_source,
        "#include <stdio.h>\nint main(void) { fputs(\"wrong bytes\", stdout); return 0; }\n",
    )
    .unwrap();
    compile_native_fixture(&compiler, &fixture_source, &fixture);
    match build_synthetic(&bad_config, || false) {
        Err(BuildError::UnexpectedOutput(output)) => assert_eq!(output, "wrong bytes"),
        other => panic!("expected unexpected output, got {other:?}"),
    }
    assert_prior_generation(&output_root, &previous);
    // The marker is written by the child itself, which then waits long enough
    // to prove that cancellation is observed before normal exit.
    fs::write(
        &fixture_source,
        r#"
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#ifdef _WIN32
#include <windows.h>
#else
#include <unistd.h>
#endif
int main(void) {
    FILE *marker = fopen("running-marker", "wb");
    if (!marker || fclose(marker)) return 1;
#ifdef _WIN32
    Sleep(30000);
#else
    sleep(30);
#endif
    return 2;
}
"#,
    )
    .expect("write running fixture");
    compile_native_fixture(&compiler, &fixture_source, &fixture);
    let started = std::time::Instant::now();
    let mut observed_start = false;
    let cancelled = build_synthetic(&bad_config, || {
        observed_start = fs::read_dir(&output_root).unwrap().any(|entry| {
            let path = entry.unwrap().path();
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("staging-"))
                && path.join("running-marker").exists()
        });
        observed_start || started.elapsed() >= std::time::Duration::from_secs(20)
    });
    assert!(observed_start, "probe did not start");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert!(matches!(cancelled, Err(BuildError::Cancelled)));
    assert_prior_generation(&output_root, &previous);
}

#[cfg(windows)]
#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_compiler_cancellation_reaps_child_and_preserves_prior_generation() {
    use std::os::raw::c_void;
    use std::time::Duration;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;

    let compiler = native_compiler();
    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    let config = BuildConfig {
        compiler: compiler.clone(),
        output_root: output_root.clone(),
    };
    let previous = build_synthetic(&config, || false).expect("establish prior generation");
    let source = temp.0.join("blocking_compiler.c");
    let standin = temp.0.join("blocking_compiler.exe");
    fs::write(
        &source,
        r#"
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <windows.h>
int main(void) {
    FILE *pid = fopen("compiler.pid", "w");
    if (!pid) return 31;
    fprintf(pid, "%lu", (unsigned long)GetCurrentProcessId());
    if (fclose(pid)) return 32;
    FILE *marker = fopen("compiler-running", "w");
    if (!marker || fclose(marker)) return 33;
    Sleep(30000);
    return 34;
}
"#,
    )
    .expect("write blocking compiler source");
    compile_native_fixture(&compiler, &source, &standin);

    let mut compiler_handle = None;
    let started = std::time::Instant::now();
    let cancelled = build_synthetic(
        &BuildConfig {
            compiler: standin,
            output_root: output_root.clone(),
        },
        || {
            fs::read_dir(&output_root).unwrap().any(|entry| {
                let path = entry.unwrap().path();
                let running = path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("staging-"))
                    && path.join("compiler-running").exists();
                if running {
                    let pid = fs::read_to_string(path.join("compiler.pid"))
                        .unwrap()
                        .parse::<u32>()
                        .unwrap();
                    if compiler_handle.is_none() {
                        compiler_handle = Some(unsafe { OpenProcess(SYNCHRONIZE, 0, pid) });
                    }
                }
                running
            })
        },
    );
    assert!(
        compiler_handle.is_some_and(|handle| !handle.is_null()),
        "compiler did not reach its handshake"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(matches!(cancelled, Err(BuildError::Cancelled)));

    let handle = compiler_handle.unwrap();
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    assert_eq!(wait, WAIT_OBJECT_0, "compiler process should be reaped");
    assert_prior_generation(&output_root, &previous);
}

#[cfg(windows)]
#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_missing_and_invalid_compiler_outputs_are_actionable() {
    use std::error::Error;
    use std::io;

    const ERROR_BAD_EXE_FORMAT: i32 = 193;
    const ERROR_EXE_MACHINE_TYPE_MISMATCH: i32 = 216;

    fn io_source(error: &BuildError) -> &io::Error {
        error
            .source()
            .and_then(|source| source.downcast_ref::<io::Error>())
            .expect("diagnostic should preserve the I/O error as its source")
    }

    fn assert_executable_format_error(source: &io::Error) {
        assert!(
            matches!(
                source.raw_os_error(),
                Some(ERROR_BAD_EXE_FORMAT | ERROR_EXE_MACHINE_TYPE_MISMATCH)
            ),
            "expected a Windows executable format error, got {source:?}"
        );
    }

    let native = native_compiler();
    let temp = TempDir::new();
    let snapshot = owned_snapshot();

    for use_snapshot in [false, true] {
        let label = if use_snapshot { "snapshot" } else { "original" };
        let launch_root = temp.0.join(format!("{label}-missing-compiler"));
        fs::create_dir(&launch_root).expect("create output root for launch failure");
        let launch_config = BuildConfig {
            compiler: native.clone(),
            output_root: launch_root.clone(),
        };
        let previous = if use_snapshot {
            build_synthetic_snapshot(&launch_config, &snapshot, || false).unwrap()
        } else {
            build_synthetic(&launch_config, || false).unwrap()
        };
        let invalid_compiler = temp.0.join(format!("invalid-{label}-compiler.exe"));
        fs::write(&invalid_compiler, b"invalid compiler executable").unwrap();
        for compiler in [
            temp.0.join(format!("missing-{label}-compiler.exe")),
            invalid_compiler.clone(),
        ] {
            let broken_config = BuildConfig {
                compiler,
                output_root: launch_root.clone(),
            };
            let result = if use_snapshot {
                build_synthetic_snapshot(&broken_config, &snapshot, || false)
            } else {
                build_synthetic(&broken_config, || false)
            };
            let error = result.expect_err("build should reject an unavailable compiler");
            assert!(matches!(&error, BuildError::CompilerLaunch(_)), "{error:?}");
            let source = io_source(&error);
            if broken_config.compiler == invalid_compiler {
                assert_executable_format_error(source);
            } else {
                assert_eq!(source.kind(), io::ErrorKind::NotFound);
            }
            assert_prior_generation(&launch_root, &previous);
        }

        for (case, standin_source) in [
            ("missing", "int main(void) { return 0; }\n"),
            (
                "directory",
                "#include <direct.h>\nint main(void) { return _mkdir(\"probe.exe\") != 0; }\n",
            ),
            (
                "invalid-image",
                "#define _CRT_SECURE_NO_WARNINGS\n#include <stdio.h>\nint main(void) { FILE *f = fopen(\"probe.exe\", \"wb\"); if (!f) return 91; fputs(\"not an executable\", f); return fclose(f) != 0; }\n",
            ),
        ] {
            let stem = format!("{label}-{case}");
            let source = temp.0.join(format!("{stem}.c"));
            let standin = temp.0.join(format!("{stem}.exe"));
            fs::write(&source, standin_source).expect("write compiler stand-in source");
            let compilation = Command::new(&native)
                .arg("-std=c11")
                .arg("-Wall")
                .arg("-Wextra")
                .arg("-Werror")
                .arg("-O2")
                .arg(&source)
                .arg("-o")
                .arg(&standin)
                .output()
                .expect("compile compiler stand-in");
            assert!(
                compilation.status.success(),
                "stand-in compilation failed: {}",
                String::from_utf8_lossy(&compilation.stderr)
            );

            let output_root = temp.0.join(&stem);
            fs::create_dir(&output_root).expect("create output root");
            let config = BuildConfig {
                compiler: native.clone(),
                output_root: output_root.clone(),
            };
            let previous = if use_snapshot {
                build_synthetic_snapshot(&config, &snapshot, || false).unwrap()
            } else {
                build_synthetic(&config, || false).unwrap()
            };
            let broken_config = BuildConfig {
                compiler: standin,
                output_root: output_root.clone(),
            };
            let result = if use_snapshot {
                build_synthetic_snapshot(&broken_config, &snapshot, || false)
            } else {
                build_synthetic(&broken_config, || false)
            };

            let error = result.expect_err("build should reject an invalid compiler output");
            let source = io_source(&error);
            match (case, &error) {
                ("missing", BuildError::CompilerOutput(_)) => {
                    assert_eq!(source.kind(), io::ErrorKind::NotFound);
                }
                ("directory", BuildError::InvalidCompilerOutput(_)) => {
                    assert_eq!(source.kind(), io::ErrorKind::InvalidData);
                }
                ("invalid-image", BuildError::ProbeLaunch(_)) => {
                    assert_executable_format_error(source);
                }
                _ => panic!("unexpected error for {case}: {error:?}"),
            }
            assert_prior_generation(&output_root, &previous);
        }
    }
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_cache_key_uses_compiler_identity_without_host_paths() {
    let compiler = native_compiler();
    let run = |arg: &str| {
        let output = Command::new(&compiler)
            .arg(arg)
            .output()
            .expect("run compiler query");
        assert!(output.status.success(), "compiler {arg} failed");
        String::from_utf8(output.stdout).expect("compiler query output is UTF-8")
    };
    let identity = CompilerIdentity::from_version_output(&run("--version"))
        .expect("compiler version line is a valid identity");
    let target = TargetTriple::from_dumpmachine_output(&run("-dumpmachine"))
        .expect("compiler target is a valid triple");

    let path = compiler.to_string_lossy().to_ascii_lowercase();
    let parent = compiler
        .parent()
        .expect("compiler has a parent directory")
        .to_string_lossy()
        .to_ascii_lowercase();
    for recorded in [identity.as_str(), target.as_str()] {
        let recorded = recorded.to_ascii_lowercase();
        assert!(!recorded.contains(&path), "recorded field holds the path");
        assert!(!recorded.contains(&parent), "recorded field holds the path");
        assert!(!recorded.contains('\\'), "recorded field holds a backslash");
    }

    let staged = staged_fixture(None);
    let key = || {
        compute_cache_key(&CacheKeyInputs {
            fixture_id: staged.fixture_id,
            files: &staged.files,
            target: &target,
            compiler: &identity,
            options: COMPILER_OPTIONS,
            abi_version: 1,
        })
        .expect("cache key")
    };
    assert_eq!(key(), key());
    assert_eq!(key().to_string().len(), 64);
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER; explicitly invoked native keyed-generation smoke"]
fn native_keyed_generation_publishes_and_verifies_receipt() {
    let compiler = native_compiler();
    let query = |arg: &str| {
        let output = Command::new(&compiler)
            .arg(arg)
            .output()
            .expect("query compiler");
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let identity = CompilerIdentity::from_version_output(&query("--version")).unwrap();
    let target = TargetTriple::from_dumpmachine_output(&query("-dumpmachine")).unwrap();
    let temp = TempDir::new();
    let config = BuildConfig {
        compiler,
        output_root: temp.0.join("out"),
    };
    let snapshot = owned_snapshot();
    let plain = build_synthetic_keyed(&config, &target, &identity, 1, || false).unwrap();
    let staged_snapshot =
        build_synthetic_snapshot_keyed(&config, &snapshot, &target, &identity, 1, || false)
            .unwrap();
    let key_for = |snapshot, abi_version| {
        let staged = staged_fixture(snapshot);
        compute_cache_key(&CacheKeyInputs {
            fixture_id: staged.fixture_id,
            files: &staged.files,
            target: &target,
            compiler: &identity,
            options: COMPILER_OPTIONS,
            abi_version,
        })
        .unwrap()
    };
    let plain_key = key_for(None, 1);
    let snapshot_key = key_for(Some(&snapshot), 1);
    assert_eq!(
        lookup_verified_generation(&config.output_root, plain_key).unwrap(),
        Some(plain.clone())
    );
    assert_eq!(
        lookup_verified_generation(&config.output_root, snapshot_key).unwrap(),
        Some(staged_snapshot.clone())
    );
    assert_eq!(
        verify_keyed_generation(&plain, plain_key)
            .unwrap()
            .fixture_id,
        SYNTHETIC_FIXTURE_ID
    );
    assert_eq!(
        verify_keyed_generation(&staged_snapshot, snapshot_key)
            .unwrap()
            .fixture_id,
        SNAPSHOT_FIXTURE_ID
    );
    for wrong_key in [snapshot_key, key_for(None, 2)] {
        assert!(matches!(
            verify_keyed_generation(&plain, wrong_key),
            Err(VerifyError::KeyMismatch)
        ));
    }
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER; explicitly invoked native reuse and recovery smoke"]
fn native_keyed_reuse_corrupt_recovery_and_stale_staging_cleanup() {
    let compiler = native_compiler();
    let query = |arg: &str| {
        let output = Command::new(&compiler)
            .arg(arg)
            .output()
            .expect("query compiler");
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let identity = CompilerIdentity::from_version_output(&query("--version")).unwrap();
    let target = TargetTriple::from_dumpmachine_output(&query("-dumpmachine")).unwrap();
    let temp = TempDir::new();
    let out_root = temp.0.join("out");
    let config = BuildConfig {
        compiler: compiler.clone(),
        output_root: out_root.clone(),
    };
    let no_compiler = BuildConfig {
        compiler: temp.0.join("must-not-invoke-compiler"),
        output_root: out_root.clone(),
    };

    // Plain keyed build, reuse, corrupt recovery, and stale staging cleanup.
    let plain1 = build_synthetic_keyed(&config, &target, &identity, 1, || false).unwrap();
    let plain_hit = build_synthetic_keyed(&no_compiler, &target, &identity, 1, || false).unwrap();
    assert_eq!(plain_hit, plain1);

    let stale = out_root.join("staging-stale");
    fs::create_dir(&stale).unwrap();
    fs::write(plain1.join(PROBE_NAME), b"tampered").unwrap();
    let plain2 = build_synthetic_keyed(&config, &target, &identity, 1, || false).unwrap();
    assert_ne!(plain2, plain1);
    assert!(!stale.exists());
    assert_probe_output(&plain2.join(PROBE_NAME));
    assert_eq!(
        build_synthetic_keyed(&no_compiler, &target, &identity, 1, || false).unwrap(),
        plain2
    );

    // Snapshot keyed build, reuse, and corrupt recovery.
    let snapshot = owned_snapshot();
    let snap1 = build_synthetic_snapshot_keyed(&config, &snapshot, &target, &identity, 1, || false)
        .unwrap();
    assert_eq!(
        build_synthetic_snapshot_keyed(&no_compiler, &snapshot, &target, &identity, 1, || false)
            .unwrap(),
        snap1
    );
    fs::write(snap1.join(PROBE_NAME), b"tampered").unwrap();
    let snap2 = build_synthetic_snapshot_keyed(&config, &snapshot, &target, &identity, 1, || false)
        .unwrap();
    assert_ne!(snap2, snap1);
    let snap_out = Command::new(snap2.join(PROBE_NAME))
        .current_dir(&snap2)
        .output()
        .unwrap();
    assert!(snap_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&snap_out.stdout),
        if cfg!(windows) {
            "synthetic-snapshot-ok\r\n"
        } else {
            "synthetic-snapshot-ok\n"
        }
    );
}
