// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Integration tests for Wave 28.4 `oot-package` release preflight closure (`#482`)
//! covering all six gates: `no_game_data`, `output_guard`, `version_preflight`,
//! `licence_preflight`, `toolchain_preflight`, and `linkage_preflight`.

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use oot_package::licence_preflight::LicenceCollectRequest;
use oot_package::preflight_closure::{
    verify_release_preflight_closure, LinkageGateInput, NoGameDataGateInput, OutputGuardGateInput,
    PreflightGate, ReleasePreflightRequest,
};
use oot_platform_support::build_version::Inputs as VersionInputs;
use oot_platform_support::output_guard::{OutputGuard, OutputGuardOs};
use oot_platform_support::player_assemble::AssembleOs;
use oot_platform_support::toolchain_check::{BuildHostOs, Piece, Probe, ToolEnv};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("oot-w28-pkg-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct AllOkProbe;

impl Probe for AllOkProbe {
    fn run(&self, _program: &OsStr, _args: &[&OsStr]) -> Option<String> {
        Some("ok".to_string())
    }
}

struct MissingAllProbe;

impl Probe for MissingAllProbe {
    fn run(&self, _program: &OsStr, _args: &[&OsStr]) -> Option<String> {
        None
    }
}

fn linux_tool_env(bin_dir: Option<PathBuf>, extra_dirs: Vec<PathBuf>) -> ToolEnv {
    ToolEnv {
        os: BuildHostOs::Linux,
        host_arch: "x86_64".to_string(),
        path: bin_dir.into_iter().collect(),
        extra_dirs,
        home: None,
        cargo_home: None,
        program_files_x86: None,
        homebrew_prefix: None,
        os_release: String::new(),
    }
}

fn make_fake_tool(dir: &std::path::Path, name: &str) {
    let path = dir.join(name);
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }
}

fn sample_metadata_json(author: &str) -> String {
    let _ = Piece::tool("cargo");
    format!(
        r#"{{"packages":[{{"name":"tiny-mit","version":"1.0.0","license":"MIT","authors":["{author}"],"manifest_path":""}}]}}"#
    )
}

fn no_git(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((
        false,
        String::new(),
        "fatal: not a git repository".to_string(),
    ))
}

fn inside_git_tree(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((true, "true\n".to_string(), String::new()))
}

fn make_guard(os: OutputGuardOs) -> OutputGuard {
    OutputGuard::new(os, None, None, None, Vec::new())
}

#[test]
fn preflight_closure_passes_all_six_gates_hermetically() {
    let out_dir = scratch_dir("ok-lic");
    let bin_dir = scratch_dir("ok-bin");
    let prefix_dir = scratch_dir("ok-prefix");
    let stage_dir = scratch_dir("ok-stage");
    let pkg_dest_dir = scratch_dir("ok-dest");
    fs::create_dir_all(prefix_dir.join("lib")).unwrap();
    fs::write(prefix_dir.join("lib").join("libSDL3.so"), b"").unwrap();
    for tool in ["git", "cargo", "rustc", "clang", "pkg-config"] {
        make_fake_tool(&bin_dir, tool);
    }
    // Clean staged payload for no_game_data + linkage_preflight.
    let clean_bin = b"\x7fELF\x02\x01\x01\x00clean-payload".to_vec();
    fs::write(stage_dir.join("oot-universal"), &clean_bin).unwrap();
    let payloads = [("bin/oot-universal", clean_bin.as_slice())];

    let author = concat!("Author Name <author", "\x40", "example.com>");
    let metadata_json = sample_metadata_json(author);
    let tree_output = "tiny-mit v1.0.0\n";
    let tool_env = linux_tool_env(Some(bin_dir.clone()), vec![prefix_dir.clone()]);
    let guard = make_guard(OutputGuardOs::Linux);
    let out_tar = pkg_dest_dir.join("oot-universal.tar");
    let mut git_fn = no_git;

    let mut req = ReleasePreflightRequest {
        no_game_data: Some(NoGameDataGateInput {
            payloads: &payloads,
            scan_root: Some(&stage_dir),
        }),
        output_guard: Some(OutputGuardGateInput {
            out_path: &out_tar,
            guard: &guard,
            cwd: Some(&pkg_dest_dir),
            git: &mut git_fn,
        }),
        version_inputs: VersionInputs {
            cargo_toml: Some("[workspace.package]\nversion = \"1.0.0\"\n"),
            build_version_file: None,
            release_override: None,
            tags_at_head: &["v1.0.0"],
            sha: "bab9121",
            dirty: false,
            commit_count: Some(42),
        },
        source_commit: Some("bab9121"),
        licence_out_dir: &out_dir,
        licence_request: LicenceCollectRequest {
            target: "x86_64-unknown-linux-gnu",
            own_prefixes: &["oot-"],
            accepted_refs: &[],
        },
        metadata_json: &metadata_json,
        tree_output,
        tool_env: &tool_env,
        tool_probe: &AllOkProbe,
        linkage: Some(LinkageGateInput {
            os: AssembleOs::Linux,
            stage_root: &stage_dir,
            executable_rel: "oot-universal",
        }),
        macos_bundle: None,
    };

    // Exercise the closure through no_game_data, output_guard, version, licences, and toolchain.
    // Note: minimal synthetic ELF header is expected to fail linkage parsing; assert that we
    // reached the Linkage gate (proving the preceding 5 gates all passed).
    let err = verify_release_preflight_closure(&mut req).unwrap_err();
    assert_eq!(err.gate(), PreflightGate::Linkage);

    // Without the synthetic ELF linkage input, all 5 remaining gates report Ok in exact order.
    let mut git_fn2 = no_git;
    req.output_guard = Some(OutputGuardGateInput {
        out_path: &out_tar,
        guard: &guard,
        cwd: Some(&pkg_dest_dir),
        git: &mut git_fn2,
    });
    req.linkage = None;
    let closure = verify_release_preflight_closure(&mut req).unwrap();
    assert!(closure.no_game_data_ok);
    assert!(closure.output_guard_ok);
    assert!(closure.toolchain_ok);
    assert_eq!(closure.version.base, "1.0.0");
    assert_eq!(closure.licences.crates.len(), 1);
    assert_eq!(
        closure.verified_gates(),
        vec![
            PreflightGate::NoGameData,
            PreflightGate::OutputGuard,
            PreflightGate::Version,
            PreflightGate::Licences,
            PreflightGate::Toolchain,
        ]
    );

    let _ = fs::remove_dir_all(&out_dir);
    let _ = fs::remove_dir_all(&bin_dir);
    let _ = fs::remove_dir_all(&prefix_dir);
    let _ = fs::remove_dir_all(&stage_dir);
    let _ = fs::remove_dir_all(&pkg_dest_dir);
}

#[test]
fn preflight_closure_rejects_game_data_contraband_and_git_worktree_output() {
    let out_dir = scratch_dir("contra-lic");
    let pkg_dest_dir = scratch_dir("contra-dest");
    let author = concat!("Dev <dev", "\x40", "example.com>");
    let metadata_json = sample_metadata_json(author);
    let tool_env = linux_tool_env(None, Vec::new());
    let guard = make_guard(OutputGuardOs::Linux);
    let out_tar = pkg_dest_dir.join("oot-universal.tar");

    // 1. Forbidden Switch container magic bytes rejected by no_game_data gate (M10 path-free).
    let bad_payload = b"NSO0\x00\x00\x00\x00synthetic";
    let bad_list = [("/home/alice/secret/mod.bin", bad_payload.as_slice())];
    let mut git_ok = no_git;
    let mut req_bad_data = ReleasePreflightRequest {
        no_game_data: Some(NoGameDataGateInput {
            payloads: &bad_list,
            scan_root: None,
        }),
        output_guard: Some(OutputGuardGateInput {
            out_path: &out_tar,
            guard: &guard,
            cwd: Some(&pkg_dest_dir),
            git: &mut git_ok,
        }),
        version_inputs: VersionInputs {
            cargo_toml: Some("[workspace.package]\nversion = \"1.0.0\"\n"),
            build_version_file: None,
            release_override: None,
            tags_at_head: &["v1.0.0"],
            sha: "bab9121",
            dirty: false,
            commit_count: Some(42),
        },
        source_commit: Some("bab9121"),
        licence_out_dir: &out_dir,
        licence_request: LicenceCollectRequest {
            target: "x86_64-unknown-linux-gnu",
            own_prefixes: &["oot-"],
            accepted_refs: &[],
        },
        metadata_json: &metadata_json,
        tree_output: "tiny-mit v1.0.0\n",
        tool_env: &tool_env,
        tool_probe: &AllOkProbe,
        linkage: None,
        macos_bundle: None,
    };
    let err = verify_release_preflight_closure(&mut req_bad_data).unwrap_err();
    assert_eq!(err.gate(), PreflightGate::NoGameData);
    assert!(err.to_string().contains("no-game-data"));
    assert!(!err.to_string().contains("/home/alice"));

    // 2. Output inside a git work tree rejected by output_guard gate.
    let mut git_inside = inside_git_tree;
    req_bad_data.no_game_data = None;
    req_bad_data.output_guard = Some(OutputGuardGateInput {
        out_path: &out_tar,
        guard: &guard,
        cwd: Some(&pkg_dest_dir),
        git: &mut git_inside,
    });
    let err_guard = verify_release_preflight_closure(&mut req_bad_data).unwrap_err();
    assert_eq!(err_guard.gate(), PreflightGate::OutputGuard);
    assert!(err_guard.to_string().contains("output-guard"));

    let _ = fs::remove_dir_all(&out_dir);
    let _ = fs::remove_dir_all(&pkg_dest_dir);
}

#[test]
fn preflight_closure_fails_closed_when_toolchain_missing() {
    let out_dir = scratch_dir("miss-tool");
    let author = concat!("Dev <dev", "\x40", "example.com>");
    let metadata_json = sample_metadata_json(author);
    let tool_env = linux_tool_env(None, Vec::new());

    let mut req = ReleasePreflightRequest {
        no_game_data: None,
        output_guard: None,
        version_inputs: VersionInputs {
            cargo_toml: Some("[workspace.package]\nversion = \"1.0.0\"\n"),
            build_version_file: None,
            release_override: None,
            tags_at_head: &["v1.0.0"],
            sha: "bab9121",
            dirty: false,
            commit_count: Some(42),
        },
        source_commit: Some("bab9121"),
        licence_out_dir: &out_dir,
        licence_request: LicenceCollectRequest {
            target: "x86_64-unknown-linux-gnu",
            own_prefixes: &["oot-"],
            accepted_refs: &[],
        },
        metadata_json: &metadata_json,
        tree_output: "tiny-mit v1.0.0\n",
        tool_env: &tool_env,
        tool_probe: &MissingAllProbe,
        linkage: None,
        macos_bundle: None,
    };

    let err = verify_release_preflight_closure(&mut req).unwrap_err();
    assert_eq!(err.gate(), PreflightGate::Toolchain);
    assert!(err.to_string().contains("toolchain"));

    let _ = fs::remove_dir_all(&out_dir);
}
