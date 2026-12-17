// SPDX-License-Identifier: GPL-3.0-only
#![cfg(any(unix, windows))]
//! Cross-OS integration tests for Windows `x86_64` toolchain preflight (`windows_toolchain`).
//!
//! Uses fake tool scripts (`.sh` on Unix, `.cmd` on Windows) plus an optional real Python 3
//! probe test, canonicalized temporary directories (avoiding macOS `/var -> /private/var`
//! ancestor symlinks), and zero real compiler binaries or game data.

use oot_build_probe::windows_toolchain::{
    probe_windows_toolchain, WindowsCppDependency, WindowsTool, WindowsToolFailure,
    WindowsToolchainProblem, WindowsToolchainSpec, DEFAULT_WINDOWS_MIN_LLVM_MAJOR,
    DEFAULT_WINDOWS_REQUIRED_FREE_BYTES,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn strip_verbatim(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!(
            "oot-win-tc-{}-{}-{id}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&raw).unwrap();
        let canon = fs::canonicalize(&raw).unwrap();
        Self(strip_verbatim(&canon))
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

/// Finds a working host Python 3 interpreter, executing a real version check so Windows
/// `WindowsApps\python.exe` Microsoft Store `AppExecLink` stubs (`exit 9009`) are skipped.
fn host_python() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let names = ["python.exe", "python3.exe", "python", "python3"];
    #[cfg(not(windows))]
    let names = ["python3", "python"];

    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if !candidate.is_file() {
                continue;
            }
            let ok = Command::new(&candidate)
                .args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)",
                ])
                .output()
                .is_ok_and(|out| out.status.success());
            if ok {
                if let Ok(canon) = fs::canonicalize(&candidate) {
                    return Some(strip_verbatim(&canon));
                }
            }
        }
    }
    None
}

fn write_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[cfg(unix)]
fn write_exec_script(dir: &Path, base_name: &str, unix_body: &str, _win_body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(base_name);
    fs::write(&path, format!("#!/bin/sh\n{unix_body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(windows)]
fn write_exec_script(dir: &Path, base_name: &str, _unix_body: &str, win_body: &str) -> PathBuf {
    let path = dir.join(format!("{base_name}.cmd"));
    fs::write(&path, win_body).unwrap();
    path
}

fn remove_tool(dir: &Path, base_name: &str) {
    for candidate in [
        base_name.to_owned(),
        format!("{base_name}.exe"),
        format!("{base_name}.cmd"),
        format!("{base_name}.bat"),
    ] {
        let _ = fs::remove_file(dir.join(candidate));
    }
}

const CLANG_LINE: &str = "clang version 22.1.8 (https://github.com/llvm/llvm-project abcdef)";

fn write_fake_clang(dir: &Path, name: &str, version_line: &str, target: &str) -> PathBuf {
    let unix = format!(
        "case \"$1\" in\n--version) echo '{version_line}'; echo 'Target: {target}'; echo 'InstalledDir: /private/host/llvm/bin';;\n-dumpmachine) echo '{target}';;\n*) exit 3;;\nesac"
    );
    // Avoid parenthesized `if (...)` blocks because `version_line` contains `)`
    // (e.g. `clang version 22.1.8 (https://...)`), which prematurely closes `cmd.exe` blocks.
    let win = format!(
        "@echo off\r\nif \"%~1\"==\"--version\" goto :ver\r\nif \"%~1\"==\"-dumpmachine\" goto :dump\r\nexit /b 3\r\n:ver\r\necho {version_line}\r\necho Target: {target}\r\necho InstalledDir: C:\\private\\host\\llvm\\bin\r\nexit /b 0\r\n:dump\r\necho {target}\r\nexit /b 0\r\n"
    );
    write_exec_script(dir, name, &unix, &win)
}

fn write_fake_lld(dir: &Path, version_line: &str) -> PathBuf {
    let unix = format!("echo '{version_line}'");
    let win = format!("@echo off\r\necho {version_line}\r\nexit /b 0\r\n");
    write_exec_script(dir, "ld.lld", &unix, &win)
}

fn write_fake_python(dir: &Path, missing: &[&str], major: u32, with_unicorn: bool) -> PathBuf {
    let mut unix = format!("echo 'python {major} 12'\nshift 3\nfor m in \"$@\"; do\n");
    let mut win = format!(
        "@echo off\r\necho python {major} 12\r\nshift\r\nshift\r\nshift\r\n:loop\r\nif \"%~1\"==\"\" exit /b 0\r\n"
    );
    for name in missing {
        unix.push_str(&format!(
            "[ \"$m\" = {name} ] && {{ echo \"missing $m\"; continue; }}\n"
        ));
        win.push_str(&format!(
            "if \"%~1\"==\"{name}\" (\r\n  echo missing %~1\r\n  shift\r\n  goto loop\r\n)\r\n"
        ));
    }
    if !with_unicorn {
        unix.push_str("[ \"$m\" = unicorn ] && { echo \"missing $m\"; continue; }\n");
        win.push_str(
            "if \"%~1\"==\"unicorn\" (\r\n  echo missing %~1\r\n  shift\r\n  goto loop\r\n)\r\n",
        );
    }
    unix.push_str("echo \"ok $m\"\ndone");
    win.push_str("echo ok %~1\r\nshift\r\ngoto loop\r\n");
    write_exec_script(dir, "python", &unix, &win)
}

fn write_fake_exit(dir: &Path, base_name: &str, code: i32) -> PathBuf {
    let unix = format!("exit {code}");
    let win = format!("@echo off\r\nexit /b {code}\r\n");
    write_exec_script(dir, base_name, &unix, &win)
}

fn write_fake_hang(dir: &Path, base_name: &str) -> PathBuf {
    let unix = "exec /bin/sleep 30";
    // Mandatory Windows batch loop without external `ping` or `timeout.exe`.
    let win = "@echo off\r\n:hang\r\ngoto hang\r\n";
    write_exec_script(dir, base_name, unix, win)
}

fn try_symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("symlink_file failed: {err}"),
        }
    }
}

fn try_symlink_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("symlink_dir failed: {err}"),
        }
    }
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    spec: WindowsToolchainSpec,
}

impl Fixture {
    fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }
}

fn fixture() -> Fixture {
    let tmp = TempDir::new();
    let root = tmp.path().to_path_buf();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();

    write_fake_clang(&bin, "clang", CLANG_LINE, "x86_64-w64-mingw32");
    write_fake_clang(&bin, "clang++", CLANG_LINE, "x86_64-w64-mingw32");
    write_fake_lld(&bin, "LLD 22.1.8 (compatible with GNU linkers)");
    write_fake_python(&bin, &[], 3, false);
    #[cfg(unix)]
    write_exec_script(
        &bin,
        "df",
        "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999999 1 83886080 1% /fake'",
        "",
    );

    let cpm = root.join("cpm");
    write_file(
        &cpm.join("vulkanheaders/v1.4.345/include/vulkan/vulkan.h"),
        "",
    );
    write_file(
        &cpm.join("spirv-headers/vulkan-sdk-1.4.341.0/include/spirv/unified1/spirv.h"),
        "",
    );
    write_file(
        &cpm.join("vulkanmemoryallocator/v3.3.0/include/vk_mem_alloc.h"),
        "",
    );

    let ffmpeg = root.join("ffmpeg");
    write_file(&ffmpeg.join("include/libavcodec/avcodec.h"), "");
    for lib in ["avcodec", "avutil", "swresample", "swscale"] {
        write_file(&ffmpeg.join("lib").join(format!("lib{lib}.a")), "arch");
    }

    let cpuinfo = root.join("cpuinfo");
    write_file(
        &cpuinfo,
        "processor : 0\nflags : fpu sse4_2 avx avx2 bmi2\n",
    );
    let work = root.join("work");
    fs::create_dir(&work).unwrap();

    let mut spec = WindowsToolchainSpec::new(vec![bin], cpm, ffmpeg, work);
    assert_eq!(
        spec.required_free_bytes,
        DEFAULT_WINDOWS_REQUIRED_FREE_BYTES
    );
    assert_eq!(spec.min_llvm_major, DEFAULT_WINDOWS_MIN_LLVM_MAJOR);
    // Keep passing fixture resilient to CI runner disk sizes while still exercising free-space check.
    spec.required_free_bytes = 1024 * 1024;
    spec.cpuinfo_path = Some(cpuinfo);
    spec.tool_timeout = Duration::from_secs(10);

    Fixture {
        _tmp: tmp,
        root,
        spec,
    }
}

fn problems(fx: &Fixture) -> Vec<WindowsToolchainProblem> {
    probe_windows_toolchain(&fx.spec)
        .expect_err("expected Windows toolchain preflight to fail")
        .problems()
        .to_vec()
}

#[test]
fn complete_windows_toolchain_passes_with_compiler_identity_and_target() {
    let fx = fixture();
    let report = probe_windows_toolchain(&fx.spec).expect("complete fake toolchain should pass");
    assert_eq!(report.compiler.as_str(), CLANG_LINE);
    assert!(!report.compiler.as_str().contains("private"));
    assert_eq!(report.target.as_str(), "x86_64-w64-mingw32");
    assert_eq!(report.llvm_major, 22);
    assert_eq!(report.python_version, (3, 12));
    assert!(!report.has_unicorn);
    assert_eq!(report.ffmpeg_prefix, fx.spec.ffmpeg_prefix);
    assert!(report.free_bytes >= 1024 * 1024);
}

#[test]
fn accepts_all_windows_x64_targets_and_rejects_non_windows_or_non_x64_targets() {
    for valid_target in [
        "x86_64-w64-mingw32",
        "x86_64-w64-windows-gnu",
        "x86_64-pc-windows-msvc",
        "x86_64-pc-windows-gnu",
    ] {
        let fx = fixture();
        write_fake_clang(&fx.bin(), "clang", CLANG_LINE, valid_target);
        let report = probe_windows_toolchain(&fx.spec).unwrap();
        assert_eq!(report.target.as_str(), valid_target);
    }

    for rejected_target in [
        "x86_64-unknown-linux-gnu",
        "aarch64-pc-windows-msvc",
        "i686-w64-mingw32",
    ] {
        let fx = fixture();
        write_fake_clang(&fx.bin(), "clang", CLANG_LINE, rejected_target);
        let err = probe_windows_toolchain(&fx.spec).unwrap_err();
        assert!(err.needs_llvm_mingw());
        assert!(matches!(
            err.problems(),
            [WindowsToolchainProblem::UnsupportedWindowsTarget(t)] if t.as_str() == rejected_target
        ));
    }
}

#[test]
fn llvm_mingw_dirs_layout_resolves_llvm_and_python_separately() {
    let fx = fixture();
    let mingw_root = fx.root.join("llvm-mingw");
    let mingw_bin = mingw_root.join("bin");
    let py_dir = fx.root.join("python3");
    fs::create_dir_all(&mingw_bin).unwrap();
    fs::create_dir_all(&py_dir).unwrap();

    write_fake_clang(&mingw_bin, "clang", CLANG_LINE, "x86_64-w64-mingw32");
    write_fake_clang(&mingw_bin, "clang++", CLANG_LINE, "x86_64-w64-mingw32");
    write_fake_lld(&mingw_bin, "LLD 22.1.8");
    write_fake_python(&py_dir, &[], 3, true);
    #[cfg(unix)]
    write_exec_script(
        &py_dir,
        "df",
        "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999999 1 83886080 1% /fake'",
        "",
    );

    let mut spec = fx.spec.clone();
    spec.search_dirs = WindowsToolchainSpec::llvm_mingw_dirs(&mingw_root, &py_dir);
    assert_eq!(spec.search_dirs, vec![mingw_bin, py_dir]);
    let report = probe_windows_toolchain(&spec).unwrap();
    assert!(report.has_unicorn);
}

#[test]
fn tools_are_resolved_only_from_search_dirs_and_reject_symlinks() {
    let mut fx = fixture();
    fx.spec.search_dirs.clear();
    let found = problems(&fx);
    assert!(found.contains(&WindowsToolchainProblem::ToolMissing(WindowsTool::Clang)));
    assert!(found.contains(&WindowsToolchainProblem::ToolMissing(
        WindowsTool::ClangPlusPlus
    )));
    assert!(found.contains(&WindowsToolchainProblem::ToolMissing(WindowsTool::Lld)));
    assert!(found.contains(&WindowsToolchainProblem::ToolMissing(WindowsTool::Python)));

    // Symlinked search directory is skipped.
    let fx2 = fixture();
    let link_bin = fx2.root.join("linked-bin");
    if try_symlink_dir(&fx2.bin(), &link_bin) {
        let mut spec = fx2.spec.clone();
        spec.search_dirs = vec![link_bin];
        let err = probe_windows_toolchain(&spec).unwrap_err();
        assert!(err
            .problems()
            .contains(&WindowsToolchainProblem::ToolMissing(WindowsTool::Clang)));
    }

    // Symlinked tool binary inside a real search directory is skipped.
    let fx3 = fixture();
    let outside = fx3.root.join("outside");
    fs::create_dir(&outside).unwrap();
    let real_lld = write_fake_lld(&outside, "LLD 22.1.8");
    remove_tool(&fx3.bin(), "ld.lld");
    #[cfg(windows)]
    let link_target = fx3.bin().join("ld.lld.cmd");
    #[cfg(not(windows))]
    let link_target = fx3.bin().join("ld.lld");
    if try_symlink_file(&real_lld, &link_target) {
        let err = probe_windows_toolchain(&fx3.spec).unwrap_err();
        assert_eq!(
            err.problems(),
            &[WindowsToolchainProblem::ToolMissing(WindowsTool::Lld)]
        );
    }
}

#[test]
fn cleared_environment_scrubs_parent_vars_while_preserving_cmd_execution() {
    let fx = fixture();
    std::env::set_var("OOT_WINDOWS_TC_LEAK", "leaked");
    write_exec_script(
        &fx.bin(),
        "ld.lld",
        "[ -z \"$OOT_WINDOWS_TC_LEAK\" ] || exit 9\necho 'LLD 22.1.8'",
        "@echo off\r\nif defined OOT_WINDOWS_TC_LEAK exit /b 9\r\necho LLD 22.1.8\r\nexit /b 0\r\n",
    );
    let result = probe_windows_toolchain(&fx.spec);
    std::env::remove_var("OOT_WINDOWS_TC_LEAK");
    assert!(result.is_ok(), "unexpected failure: {result:?}");
}

#[test]
fn llvm_version_floor_mismatch_exit_and_timeout_are_typed() {
    let fx = fixture();
    let old = "clang version 21.1.0 (https://github.com/llvm/llvm-project abcdef)";
    write_fake_clang(&fx.bin(), "clang", old, "x86_64-w64-mingw32");
    write_fake_clang(&fx.bin(), "clang++", old, "x86_64-w64-mingw32");
    write_fake_lld(&fx.bin(), "LLD 21.1.0");
    let err = probe_windows_toolchain(&fx.spec).unwrap_err();
    assert!(err.needs_llvm_mingw());
    for tool in [
        WindowsTool::Clang,
        WindowsTool::ClangPlusPlus,
        WindowsTool::Lld,
    ] {
        assert!(err
            .problems()
            .contains(&WindowsToolchainProblem::LlvmTooOld {
                tool,
                found: 21,
                required: 22,
            }));
    }

    let fx = fixture();
    write_fake_lld(&fx.bin(), "LLD 23.0.0");
    assert_eq!(
        problems(&fx),
        vec![WindowsToolchainProblem::LlvmVersionMismatch {
            tool: WindowsTool::Lld,
            found: 23,
            clang: 22,
        }]
    );

    let fx = fixture();
    remove_tool(&fx.bin(), "clang++");
    write_fake_exit(&fx.bin(), "clang++", 7);
    assert_eq!(
        problems(&fx),
        vec![WindowsToolchainProblem::ToolFailed(
            WindowsTool::ClangPlusPlus,
            WindowsToolFailure::Exit(Some(7))
        )]
    );

    let mut fx = fixture();
    fx.spec.tool_timeout = Duration::from_millis(250);
    remove_tool(&fx.bin(), "ld.lld");
    write_fake_hang(&fx.bin(), "ld.lld");
    let started = std::time::Instant::now();
    assert_eq!(
        problems(&fx),
        vec![WindowsToolchainProblem::ToolFailed(
            WindowsTool::Lld,
            WindowsToolFailure::Timeout
        )]
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn python_version_missing_modules_and_real_host_python_probe_work() {
    let fx = fixture();
    remove_tool(&fx.bin(), "python");
    write_fake_python(&fx.bin(), &[], 2, false);
    let err = probe_windows_toolchain(&fx.spec).unwrap_err();
    assert!(err.needs_python_packages());
    assert_eq!(
        err.problems(),
        &[WindowsToolchainProblem::PythonNotVersion3(2)]
    );

    let fx = fixture();
    remove_tool(&fx.bin(), "python");
    write_fake_python(&fx.bin(), &["capstone", "zstandard"], 3, false);
    let err = probe_windows_toolchain(&fx.spec).unwrap_err();
    assert!(err.needs_python_packages());
    assert_eq!(
        err.problems(),
        &[WindowsToolchainProblem::PythonModulesMissing(vec![
            "capstone".to_owned(),
            "zstandard".to_owned(),
        ])]
    );

    // If a real Python 3 interpreter is available on the host, invoke it through a non-symlink
    // wrapper (`.sh` on Unix, `.cmd` on Windows) so both `.cmd` batch argument escaping and
    // real Python 3 execution of `PYTHON_PROBE_SCRIPT` are exercised end-to-end.
    if let Some(real_py) = host_python() {
        let fx = fixture();
        remove_tool(&fx.bin(), "python");
        let unix_wrap = format!("exec '{}' \"$@\"", real_py.display());
        let win_wrap = format!(
            "@echo off\r\n\"{}\" %*\r\nexit /b %ERRORLEVEL%\r\n",
            real_py.display()
        );
        write_exec_script(&fx.bin(), "python", &unix_wrap, &win_wrap);
        match probe_windows_toolchain(&fx.spec) {
            Ok(report) => assert_eq!(report.python_version.0, 3),
            Err(failure) => {
                // Host Python 3 may lack third-party packages like capstone,
                // which must surface cleanly as `PythonModulesMissing` (never `ToolFailed`).
                assert!(
                    failure
                        .problems()
                        .iter()
                        .all(|p| matches!(p, WindowsToolchainProblem::PythonModulesMissing(_))),
                    "real Python 3 must execute probe script cleanly, got: {failure:?}"
                );
            }
        }
    }
}

#[test]
fn ffmpeg_accepts_mingw_a_or_msvc_lib_and_rejects_linux_so_or_missing_headers() {
    // `.lib` import/static archives (MSVC style) pass.
    let fx = fixture();
    fs::remove_dir_all(&fx.spec.ffmpeg_prefix).unwrap();
    write_file(
        &fx.spec.ffmpeg_prefix.join("include/libavcodec/avcodec.h"),
        "",
    );
    for lib in ["avcodec", "avutil", "swresample", "swscale"] {
        write_file(
            &fx.spec.ffmpeg_prefix.join("lib").join(format!("{lib}.lib")),
            "lib",
        );
    }
    assert!(probe_windows_toolchain(&fx.spec).is_ok());

    // Linux `.so` shared objects alone are rejected on Windows preflight.
    let fx = fixture();
    fs::remove_dir_all(fx.spec.ffmpeg_prefix.join("lib")).unwrap();
    fs::create_dir_all(fx.spec.ffmpeg_prefix.join("lib")).unwrap();
    for lib in ["avcodec", "avutil", "swresample", "swscale"] {
        write_file(
            &fx.spec
                .ffmpeg_prefix
                .join("lib")
                .join(format!("lib{lib}.so")),
            "elf",
        );
    }
    let err = probe_windows_toolchain(&fx.spec).unwrap_err();
    assert!(err.needs_ffmpeg());
    assert_eq!(
        err.problems(),
        &[WindowsToolchainProblem::FfmpegLibrariesMissing(vec![
            "avcodec".to_owned(),
            "avutil".to_owned(),
            "swresample".to_owned(),
            "swscale".to_owned(),
        ])]
    );

    // Missing `include/libavcodec` is rejected with `FfmpegPrefixInvalid`.
    let fx = fixture();
    fs::remove_dir_all(fx.spec.ffmpeg_prefix.join("include/libavcodec")).unwrap();
    let err = probe_windows_toolchain(&fx.spec).unwrap_err();
    assert!(err.needs_ffmpeg());
    assert_eq!(
        err.problems(),
        &[WindowsToolchainProblem::FfmpegPrefixInvalid]
    );
}

#[test]
fn cpm_avx2_disk_and_path_free_diagnostics_are_enforced() {
    let mut fx = fixture();
    fs::remove_dir_all(fx.spec.rx_cpm.join("spirv-headers")).unwrap();
    let vma_header = fx
        .spec
        .rx_cpm
        .join("vulkanmemoryallocator/v3.3.0/include/vk_mem_alloc.h");
    fs::remove_file(&vma_header).unwrap();
    let sym_created = try_symlink_file(fx.spec.cpuinfo_path.as_ref().unwrap(), &vma_header);
    write_file(
        fx.spec.cpuinfo_path.as_ref().unwrap(),
        "flags : fpu sse4_2 avx2_fake\n",
    );
    fx.spec.required_free_bytes = u64::MAX;
    write_fake_clang(
        &fx.bin(),
        "clang",
        "clang version 22.1.8 (/private/secret/llvm)",
        "x86_64-w64-mingw32",
    );

    let failure = probe_windows_toolchain(&fx.spec).unwrap_err();
    assert!(failure.needs_cpm_headers());
    assert!(failure
        .problems()
        .contains(&WindowsToolchainProblem::CppDependencyMissing(
            WindowsCppDependency::SpirvHeaders
        )));
    if sym_created {
        assert!(failure
            .problems()
            .contains(&WindowsToolchainProblem::CppDependencyMissing(
                WindowsCppDependency::VulkanMemoryAllocator
            )));
    }
    assert!(failure
        .problems()
        .contains(&WindowsToolchainProblem::Avx2Missing));
    assert!(failure
        .problems()
        .iter()
        .any(|p| matches!(p, WindowsToolchainProblem::CompilerIdentityRejected(_))));
    assert!(failure
        .problems()
        .iter()
        .any(|p| matches!(p, WindowsToolchainProblem::DiskTooSmall { .. })));

    let rendered = failure.to_string();
    assert!(!rendered.contains("/private/secret"));
    assert!(!rendered.contains(fx.root.to_str().unwrap()));
}
