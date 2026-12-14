#![cfg(target_os = "linux")]
//! Toolchain preflight tests. Every tool is a fake shell script in a temporary tree, so no real
//! compiler, Python or game data is involved.

use oot_build_probe::toolchain::{
    probe_toolchain, CppDependency, FfmpegSource, Tool, ToolFailure, ToolchainProblem,
    ToolchainSpec,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-toolchain-{}-{}",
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

fn write_tool(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

const CLANG_LINE: &str = "clang version 22.1.8 (https://github.com/llvm/llvm-project abcdef)";

fn clang_body(version_line: &str) -> String {
    format!(
        "case \"$1\" in\n--version) echo '{version_line}'; echo 'Target: x86_64-unknown-linux-gnu'; echo 'InstalledDir: /somewhere/private/bin';;\n-dumpmachine) echo x86_64-unknown-linux-gnu;;\n*) exit 3;;\nesac"
    )
}

fn python_body(missing: &[&str], major: u32) -> String {
    let mut lines = format!("echo 'python {major} 14'\nshift 3\nfor m in \"$@\"; do\n");
    for name in missing {
        lines.push_str(&format!(
            "[ \"$m\" = {name} ] && {{ echo \"missing $m\"; continue; }}\n"
        ));
    }
    lines.push_str(
        "[ \"$m\" = unicorn ] && { echo \"missing $m\"; continue; }\necho \"ok $m\"\ndone",
    );
    lines
}

fn pkg_body(absent: &[&str]) -> String {
    let mut text = String::from("[ \"$1\" = --modversion ] || exit 2\ncase \"$2\" in\n");
    for name in absent {
        text.push_str(&format!("{name}) exit 1;;\n"));
    }
    text.push_str("sdl2) echo 2.32.74;;\n*) echo 60.26.103;;\nesac");
    text
}

fn df_body(avail_kib: u64) -> String {
    format!(
        "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999999 1 {avail_kib} 1% /fake'"
    )
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    spec: ToolchainSpec,
}

impl Fixture {
    fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }
}

/// A complete, passing fake toolchain.
fn fixture() -> Fixture {
    let tmp = TempDir::new();
    let root = tmp.0.clone();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    write_tool(&bin, "clang", &clang_body(CLANG_LINE));
    write_tool(&bin, "clang++", &clang_body(CLANG_LINE));
    write_tool(
        &bin,
        "ld.lld",
        "echo 'LLD 22.1.8 (compatible with GNU linkers)'",
    );
    write_tool(&bin, "python3", &python_body(&[], 3));
    write_tool(&bin, "pkg-config", &pkg_body(&[]));
    write_tool(&bin, "df", &df_body(80 * 1024 * 1024));
    let cpm = root.join("cpm");
    write_file(&cpm.join("vulkan-headers/abc/include/vulkan/vulkan.h"), "");
    write_file(
        &cpm.join("spirv-headers/abc/include/spirv/unified1/spirv.h"),
        "",
    );
    write_file(&cpm.join("vma/abc/include/vk_mem_alloc.h"), "");
    let cpuinfo = root.join("cpuinfo");
    write_file(
        &cpuinfo,
        "processor : 0\nflags : fpu sse4_2 avx avx2 bmi2\n",
    );
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let mut spec = ToolchainSpec::new(vec![bin], cpm, work);
    spec.cpuinfo_path = cpuinfo;
    spec.tool_timeout = Duration::from_secs(10);
    Fixture {
        _tmp: tmp,
        root,
        spec,
    }
}

fn problems(fixture: &Fixture) -> Vec<ToolchainProblem> {
    probe_toolchain(&fixture.spec)
        .expect_err("expected the preflight to fail")
        .problems()
        .to_vec()
}

#[test]
fn complete_toolchain_passes_with_identity_and_target() {
    let fx = fixture();
    let report = probe_toolchain(&fx.spec).expect("complete fake toolchain passes");
    assert_eq!(report.compiler.as_str(), CLANG_LINE);
    assert_eq!(report.target.as_str(), "x86_64-unknown-linux-gnu");
    assert_eq!(report.llvm_major, 22);
    assert_eq!(report.python_version, (3, 14));
    assert!(!report.unicorn_present);
    assert_eq!(report.sdl2_version, "2.32.74");
    assert_eq!(report.ffmpeg, FfmpegSource::PkgConfig);
    assert_eq!(report.free_bytes, 80 * 1024 * 1024 * 1024);
}

#[test]
fn compiler_identity_drops_host_path_lines() {
    let fx = fixture();
    let report = probe_toolchain(&fx.spec).unwrap();
    assert!(!report.compiler.as_str().contains("somewhere"));
    assert!(!report.compiler.as_str().contains(fx.root.to_str().unwrap()));
}

#[test]
fn unicorn_present_is_reported_not_required() {
    let fx = fixture();
    write_tool(
        &fx.bin(),
        "python3",
        "echo 'python 3 14'\nshift 3\nfor m in \"$@\"; do echo \"ok $m\"; done",
    );
    assert!(probe_toolchain(&fx.spec).unwrap().unicorn_present);
}

#[test]
fn missing_clang_is_one_typed_problem() {
    let fx = fixture();
    fs::remove_file(fx.bin().join("clang")).unwrap();
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::ToolMissing(Tool::Clang)]
    );
}

#[test]
fn tools_are_found_only_in_the_search_dirs() {
    let mut fx = fixture();
    fx.spec.search_dirs.clear();
    let found = problems(&fx);
    assert!(found.contains(&ToolchainProblem::ToolMissing(Tool::Clang)));
    assert!(found.contains(&ToolchainProblem::ToolMissing(Tool::Lld)));
    assert!(found.contains(&ToolchainProblem::ToolMissing(Tool::Python3)));
}

#[test]
fn old_clang_is_rejected_with_versions() {
    let fx = fixture();
    let old = "clang version 21.1.0 (https://github.com/llvm/llvm-project abcdef)";
    write_tool(&fx.bin(), "clang", &clang_body(old));
    write_tool(&fx.bin(), "clang++", &clang_body(old));
    write_tool(&fx.bin(), "ld.lld", "echo 'LLD 21.1.0'");
    let found = problems(&fx);
    for tool in [Tool::Clang, Tool::ClangPlusPlus, Tool::Lld] {
        assert!(found.contains(&ToolchainProblem::LlvmTooOld {
            tool,
            found: 21,
            required: 22
        }));
    }
}

#[test]
fn lld_from_another_llvm_is_a_mismatch() {
    let fx = fixture();
    write_tool(&fx.bin(), "ld.lld", "echo 'LLD 23.0.0'");
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::LlvmVersionMismatch {
            tool: Tool::Lld,
            found: 23,
            clang: 22
        }]
    );
}

#[test]
fn unparsable_version_output_is_bad_output() {
    let fx = fixture();
    write_tool(&fx.bin(), "ld.lld", "echo 'no number here'");
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::ToolFailed(
            Tool::Lld,
            ToolFailure::BadOutput
        )]
    );
}

#[test]
fn path_like_compiler_identity_is_rejected() {
    let fx = fixture();
    write_tool(
        &fx.bin(),
        "clang",
        "case \"$1\" in\n--version) echo 'clang version 22.1.8 (/home/private/llvm)';;\n-dumpmachine) echo x86_64-unknown-linux-gnu;;\nesac",
    );
    let found = problems(&fx);
    assert!(matches!(
        found.as_slice(),
        [ToolchainProblem::CompilerIdentityRejected(_)]
    ));
    let text = format!("{}", probe_toolchain(&fx.spec).unwrap_err());
    assert!(!text.contains("/home/private"));
}

#[test]
fn failing_tool_reports_its_exit_code() {
    let fx = fixture();
    write_tool(&fx.bin(), "clang++", "exit 7");
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::ToolFailed(
            Tool::ClangPlusPlus,
            ToolFailure::Exit(Some(7))
        )]
    );
}

#[test]
fn hung_tool_times_out() {
    let mut fx = fixture();
    fx.spec.tool_timeout = Duration::from_millis(300);
    write_tool(&fx.bin(), "ld.lld", "exec /bin/sleep 30");
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::ToolFailed(
            Tool::Lld,
            ToolFailure::Timeout
        )]
    );
}

#[test]
fn missing_python_modules_are_listed() {
    let fx = fixture();
    write_tool(
        &fx.bin(),
        "python3",
        &python_body(&["capstone", "numpy"], 3),
    );
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::PythonModulesMissing(vec![
            "capstone".to_owned(),
            "numpy".to_owned()
        ])]
    );
}

#[test]
fn python_two_is_rejected() {
    let fx = fixture();
    write_tool(&fx.bin(), "python3", &python_body(&[], 2));
    assert_eq!(problems(&fx), vec![ToolchainProblem::PythonNotVersion3(2)]);
}

#[test]
fn missing_sdl2_and_ffmpeg_are_typed() {
    let fx = fixture();
    write_tool(
        &fx.bin(),
        "pkg-config",
        &pkg_body(&["sdl2", "libavcodec", "libswscale"]),
    );
    let found = problems(&fx);
    assert!(found.contains(&ToolchainProblem::Sdl2Missing));
    assert!(found.contains(&ToolchainProblem::FfmpegMissing(vec![
        "libavcodec".to_owned(),
        "libswscale".to_owned()
    ])));
}

#[test]
fn missing_pkg_config_is_reported_once() {
    let fx = fixture();
    fs::remove_file(fx.bin().join("pkg-config")).unwrap();
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::ToolMissing(Tool::PkgConfig)]
    );
}

#[test]
fn ffmpeg_prefix_replaces_pkg_config_for_ffmpeg() {
    let mut fx = fixture();
    write_tool(
        &fx.bin(),
        "pkg-config",
        &pkg_body(&["libavcodec", "libavutil", "libswresample", "libswscale"]),
    );
    let prefix = fx.root.join("ffmpeg");
    fs::create_dir_all(prefix.join("include")).unwrap();
    fs::create_dir_all(prefix.join("lib")).unwrap();
    fx.spec.ffmpeg_prefix = Some(prefix);
    assert_eq!(
        probe_toolchain(&fx.spec).unwrap().ffmpeg,
        FfmpegSource::Prefix
    );
}

#[test]
fn ffmpeg_prefix_without_lib_is_invalid() {
    let mut fx = fixture();
    let prefix = fx.root.join("ffmpeg");
    fs::create_dir_all(prefix.join("include")).unwrap();
    fx.spec.ffmpeg_prefix = Some(prefix);
    assert_eq!(problems(&fx), vec![ToolchainProblem::FfmpegPrefixInvalid]);
}

#[test]
fn missing_cpm_headers_are_listed_per_dependency() {
    let fx = fixture();
    fs::remove_dir_all(fx.spec.rx_cpm.join("spirv-headers")).unwrap();
    fs::remove_dir_all(fx.spec.rx_cpm.join("vma")).unwrap();
    assert_eq!(
        problems(&fx),
        vec![
            ToolchainProblem::CppDependencyMissing(CppDependency::SpirvHeaders),
            ToolchainProblem::CppDependencyMissing(CppDependency::VulkanMemoryAllocator),
        ]
    );
}

#[test]
fn absent_cpm_directory_misses_all_three() {
    let mut fx = fixture();
    fx.spec.rx_cpm = fx.root.join("no-such-cpm");
    assert_eq!(problems(&fx).len(), 3);
}

#[test]
fn cpm_marker_must_be_a_regular_file_not_a_symlink() {
    let fx = fixture();
    let header = fx.spec.rx_cpm.join("vma/abc/include/vk_mem_alloc.h");
    fs::remove_file(&header).unwrap();
    std::os::unix::fs::symlink(fx.root.join("cpuinfo"), &header).unwrap();
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::CppDependencyMissing(
            CppDependency::VulkanMemoryAllocator
        )]
    );
}

#[test]
fn cpu_without_avx2_is_rejected() {
    let fx = fixture();
    write_file(&fx.spec.cpuinfo_path, "flags : fpu sse4_2 avx\n");
    assert_eq!(problems(&fx), vec![ToolchainProblem::Avx2Missing]);
}

#[test]
fn avx2_must_be_a_whole_flag() {
    let fx = fixture();
    write_file(&fx.spec.cpuinfo_path, "flags : fpu avx2_fake\n");
    assert_eq!(problems(&fx), vec![ToolchainProblem::Avx2Missing]);
}

#[test]
fn unreadable_cpuinfo_is_typed() {
    let mut fx = fixture();
    fx.spec.cpuinfo_path = fx.root.join("missing-cpuinfo");
    assert_eq!(problems(&fx), vec![ToolchainProblem::CpuInfoUnreadable]);
}

#[test]
fn small_disk_reports_free_and_required() {
    let fx = fixture();
    write_tool(&fx.bin(), "df", &df_body(10 * 1024 * 1024));
    assert_eq!(
        problems(&fx),
        vec![ToolchainProblem::DiskTooSmall {
            free: 10 * 1024 * 1024 * 1024,
            required: 60 * 1024 * 1024 * 1024
        }]
    );
}

#[test]
fn unparsable_df_is_disk_unknown() {
    let fx = fixture();
    write_tool(&fx.bin(), "df", "echo header; echo 'fake x y z'");
    assert_eq!(problems(&fx), vec![ToolchainProblem::DiskUnknown]);
}

#[test]
fn all_problems_are_collected_not_just_the_first() {
    let mut fx = fixture();
    fs::remove_file(fx.bin().join("clang")).unwrap();
    write_tool(&fx.bin(), "python3", &python_body(&["lz4"], 3));
    write_file(&fx.spec.cpuinfo_path, "flags : fpu\n");
    fx.spec.required_free_bytes = u64::MAX;
    let found = problems(&fx);
    assert!(found.contains(&ToolchainProblem::ToolMissing(Tool::Clang)));
    assert!(found.contains(&ToolchainProblem::PythonModulesMissing(vec![
        "lz4".to_owned()
    ])));
    assert!(found.contains(&ToolchainProblem::Avx2Missing));
    assert!(found
        .iter()
        .any(|p| matches!(p, ToolchainProblem::DiskTooSmall { .. })));
}

#[test]
fn flatpak_user_layout_is_probed_through_its_directories() {
    let fx = fixture();
    let data_home = fx.root.join("data");
    let dirs = ToolchainSpec::flatpak_user_dirs(&data_home, "x86_64", "26.08");
    assert_eq!(dirs.len(), 2);
    assert!(dirs[0].ends_with(
        "flatpak/runtime/org.freedesktop.Sdk.Extension.llvm22/x86_64/26.08/active/files/bin"
    ));
    assert!(dirs[1].ends_with("flatpak/runtime/org.freedesktop.Sdk/x86_64/26.08/active/files/bin"));
    // The LLVM tools live in the extension, the rest in the SDK.
    fs::create_dir_all(&dirs[0]).unwrap();
    fs::create_dir_all(&dirs[1]).unwrap();
    for name in ["clang", "clang++", "ld.lld"] {
        fs::rename(fx.bin().join(name), dirs[0].join(name)).unwrap();
    }
    for name in ["python3", "pkg-config", "df"] {
        fs::rename(fx.bin().join(name), dirs[1].join(name)).unwrap();
    }
    let mut spec = fx.spec.clone();
    spec.search_dirs = dirs;
    assert!(probe_toolchain(&spec).is_ok());
}

#[test]
fn tools_run_with_a_cleared_environment() {
    let fx = fixture();
    // The fake clang fails when an inherited variable leaks into it.
    std::env::set_var("OOT_TOOLCHAIN_TEST_LEAK", "1");
    write_tool(
        &fx.bin(),
        "ld.lld",
        "[ -z \"$OOT_TOOLCHAIN_TEST_LEAK\" ] || exit 9\necho 'LLD 22.1.8'",
    );
    let result = probe_toolchain(&fx.spec);
    std::env::remove_var("OOT_TOOLCHAIN_TEST_LEAK");
    assert!(result.is_ok());
}

#[test]
fn display_never_echoes_host_paths() {
    let mut fx = fixture();
    fx.spec.rx_cpm = fx.root.join("no-such-cpm");
    fs::remove_file(fx.bin().join("df")).unwrap();
    let text = format!("{}", probe_toolchain(&fx.spec).unwrap_err());
    assert!(!text.contains(fx.root.to_str().unwrap()));
}

#[test]
fn unjoinable_pkg_config_path_is_a_typed_problem() {
    let mut fx = fixture();
    // A directory name holding the list separator cannot be put into PKG_CONFIG_PATH.
    fx.spec.pkg_config_path = vec![fx.root.join("sdk:lib/pkgconfig")];
    assert_eq!(problems(&fx), vec![ToolchainProblem::SearchPathInvalid]);
}

#[test]
fn unjoinable_search_dir_is_a_typed_problem() {
    let mut fx = fixture();
    fx.spec.search_dirs.push(fx.root.join("odd:bin"));
    assert_eq!(problems(&fx), vec![ToolchainProblem::SearchPathInvalid]);
}

#[test]
fn pkg_config_sees_only_the_named_directories() {
    let mut fx = fixture();
    let pc = fx.root.join("pc");
    fs::create_dir(&pc).unwrap();
    fx.spec.pkg_config_path = vec![pc.clone()];
    // The fake pkg-config only answers when its built-in directories are replaced by the
    // named ones, as a real pkg-config does with PKG_CONFIG_LIBDIR.
    let guard = format!(
        "[ \"$PKG_CONFIG_LIBDIR\" = \"{p}\" ] && [ \"$PKG_CONFIG_PATH\" = \"{p}\" ] || exit 4\n{}",
        pkg_body(&[]),
        p = pc.display()
    );
    write_tool(&fx.bin(), "pkg-config", &guard);
    assert!(probe_toolchain(&fx.spec).is_ok());
}
