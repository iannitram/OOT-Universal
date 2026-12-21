// SPDX-License-Identifier: MIT
//! Integration tests for `oot_build_probe::pinned_tools`.

use oot_build_probe::pinned_tools::{
    download_file_with, msvc_env_with_runner, run_logged, run_logged_append, sha256_file,
    tree_hash, PinnedToolError, Pins, TAIL_LINES,
};
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "oot-w26-pinned-tools-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[cfg(unix)]
fn echo_command(text: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(format!("echo {text}"));
    cmd
}

#[cfg(windows)]
fn echo_command(text: &str) -> Command {
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/D", "/V:OFF", "/C", &format!("echo {text}")]);
    cmd
}

#[cfg(unix)]
fn failing_tail_command() -> (Command, String) {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(
        "i=1; while [ $i -le 30 ]; do echo \"err-line-$i $HOME/secret\"; i=$((i+1)); done; exit 7",
    );
    (cmd, home)
}

#[cfg(windows)]
fn failing_tail_command() -> (Command, String) {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    let mut cmd = Command::new("cmd.exe");
    cmd.args([
        "/D",
        "/V:OFF",
        "/C",
        "(for /L %i in (1,1,30) do @echo err-line-%i %USERPROFILE%\\secret) & exit /b 7",
    ]);
    (cmd, profile)
}

#[test]
fn download_file_with_short_circuits_unpinned_and_cleans_mismatch() {
    let dir = fresh_temp_dir("download");
    let payload = b"hello-pinned-tool";
    let src_file = dir.join("source.bin");
    fs::write(&src_file, payload).expect("write source");
    let good_sha = sha256_file(&src_file).expect("hash source");

    let url = "https://example.test/tool-linux-x86_64.tar.gz";
    let pins = Pins::parse(&format!("{good_sha}  {url}\n")).expect("parse pins");

    // 1. Unpinned URL must fail BEFORE calling fetch closure.
    let called = Cell::new(false);
    let unpinned_dest = dir.join("unpinned.bin");
    let err = download_file_with(
        &pins,
        "https://example.test/other.bin",
        &unpinned_dest,
        |_, _| {
            called.set(true);
            Ok(())
        },
    )
    .expect_err("unpinned must fail");
    assert!(
        !called.get(),
        "fetch closure must not be called for unpinned URL"
    );
    assert!(matches!(err, PinnedToolError::UnpinnedUrl(_)));
    assert!(!unpinned_dest.exists());

    // 2. Digest mismatch must delete `.download` before returning Err.
    let bad_dest = dir.join("bad.bin");
    let bad_tmp = PathBuf::from(format!("{}.download", bad_dest.to_string_lossy()));
    let err = download_file_with(&pins, url, &bad_dest, |_, tmp| {
        fs::write(tmp, b"corrupted-bytes")
    })
    .expect_err("mismatch must fail");
    assert!(matches!(err, PinnedToolError::DigestMismatch { .. }));
    assert!(!bad_dest.exists());
    assert!(!bad_tmp.exists());

    // 3. Matching digest promotes cleanly to dest.
    let ok_dest = dir.join("ok.bin");
    let ok_tmp = PathBuf::from(format!("{}.download", ok_dest.to_string_lossy()));
    let returned = download_file_with(&pins, url, &ok_dest, |_, tmp| fs::write(tmp, payload))
        .expect("verified download");
    assert_eq!(returned, good_sha);
    assert_eq!(fs::read(&ok_dest).expect("read promoted"), payload);
    assert!(!ok_tmp.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_logged_captures_tail_and_redacts_home_path() {
    let dir = fresh_temp_dir("run-logged");
    let log_path = dir.join("cmd.log");

    // First command succeeds and writes output.
    let mut ok_cmd = echo_command("line-one");
    run_logged(&mut ok_cmd, &log_path).expect("ok command");
    assert_eq!(
        fs::read_to_string(&log_path)
            .expect("read log")
            .replace("\r\n", "\n"),
        "line-one\n"
    );

    // Append mode preserves prior line.
    let mut ok_cmd2 = echo_command("line-two");
    run_logged_append(&mut ok_cmd2, &log_path, true).expect("append command");
    assert_eq!(
        fs::read_to_string(&log_path)
            .expect("read appended log")
            .replace("\r\n", "\n"),
        "line-one\nline-two\n"
    );

    // Failing command emits > TAIL_LINES lines including home/profile path; error tail must be capped & redacted.
    let (mut fail_cmd, secret_home) = failing_tail_command();
    let err = run_logged(&mut fail_cmd, &log_path).expect_err("failing command must err");
    match err {
        PinnedToolError::CommandFailed { code, tail, .. } => {
            assert_eq!(code, Some(7));
            assert_eq!(tail.lines().count(), TAIL_LINES);
            assert!(tail.contains("err-line-30"));
            assert!(!tail.contains("err-line-1\n"));
            if !secret_home.is_empty() && secret_home != "/" {
                assert!(
                    !tail.contains(&secret_home),
                    "expected home/profile path to be redacted in tail: {tail}"
                );
            }
        }
        other => panic!("unexpected error variant: {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tree_hash_is_deterministic_and_respects_skip_filter() {
    let root_a = fresh_temp_dir("tree-a");
    let root_b = fresh_temp_dir("tree-b");

    fs::create_dir_all(root_a.join("sub")).expect("mkdir a");
    fs::write(root_a.join("a.txt"), b"alpha").expect("write a");
    fs::write(root_a.join("sub/b.txt"), b"beta").expect("write b");
    fs::write(root_a.join("ignore.tmp"), b"noise-1").expect("write skip a");

    fs::create_dir_all(root_b.join("sub")).expect("mkdir b");
    fs::write(root_b.join("sub/b.txt"), b"beta").expect("write b");
    fs::write(root_b.join("a.txt"), b"alpha").expect("write a");
    fs::write(root_b.join("ignore.tmp"), b"noise-2").expect("write skip b");

    let h_a = tree_hash(&root_a, |name| name == "ignore.tmp").expect("hash a");
    let h_b = tree_hash(&root_b, |name| name == "ignore.tmp").expect("hash b");
    assert_eq!(h_a, h_b);

    fs::write(root_b.join("sub/b.txt"), b"gamma").expect("mutate b");
    let h_b2 = tree_hash(&root_b, |name| name == "ignore.tmp").expect("hash b2");
    assert_ne!(h_a, h_b2);

    let _ = fs::remove_dir_all(&root_a);
    let _ = fs::remove_dir_all(&root_b);
}

#[test]
fn msvc_env_with_runner_resolves_vswhere_and_filters_platform() {
    let env = msvc_env_with_runner("x64", None, |program, args| {
        if program.to_string_lossy().contains("vswhere.exe") {
            assert!(args.iter().any(|a| a == "-requires"));
            Ok("C:\\Program Files\\Microsoft Visual Studio\\2022\\BuildTools\r\n".to_string())
        } else {
            assert!(args.iter().any(|a| a.contains("vcvars64.bat")));
            Ok(
                "=C:=C:\\work\r\nPLATFORM=x64\r\nPath=C:\\msvc\\bin\r\nINCLUDE=C:\\msvc\\inc\r\nLIB=C:\\msvc\\lib\r\n"
                    .to_string(),
            )
        }
    })
    .expect("msvc_env_with_runner");

    assert_eq!(env.path.as_deref(), Some(r"C:\msvc\bin"));
    assert_eq!(
        env.vars,
        vec![
            ("INCLUDE".to_string(), r"C:\msvc\inc".to_string()),
            ("LIB".to_string(), r"C:\msvc\lib".to_string()),
        ]
    );
}
