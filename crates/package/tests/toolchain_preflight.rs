// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `oot_package::toolchain_preflight`.

use std::ffi::OsStr;

use oot_package::toolchain_preflight::{default_build_pieces, run_toolchain_preflight};
use oot_platform_support::toolchain_check::{
    BuildHostOs, ToolEnv, ToolchainCheckError, COMMAND_LINE_TOOLS,
};

#[test]
fn linux_preflight_reports_missing_tools_with_apt_hints() {
    let env = ToolEnv::from_vars(
        BuildHostOs::Linux,
        Some("/nonexistent-oot-pkg"),
        None,
        None,
        None,
        None,
        "ID=ubuntu\nID_LIKE=debian\n",
    );
    let pieces = default_build_pieces(&env);
    assert!(pieces.iter().any(|p| p.name == "sdl3"));
    let missing = run_toolchain_preflight(&env, &|_: &OsStr, _: &[&OsStr]| None).unwrap();
    assert!(!missing.is_empty());
    assert!(missing
        .iter()
        .any(|m| m.name == "sdl3" && m.hint.contains("libsdl3-dev")));
}

#[test]
fn macos_preflight_uses_xcode_and_homebrew_formulas() {
    let env = ToolEnv::from_vars(
        BuildHostOs::Mac,
        Some("/nonexistent-oot-pkg"),
        None,
        None,
        None,
        Some("/nonexistent-brew".into()),
        "",
    );
    let missing = run_toolchain_preflight(&env, &|prog: &OsStr, _: &[&OsStr]| {
        (prog == OsStr::new("xcode-select")).then(|| format!("{COMMAND_LINE_TOOLS}\n"))
    })
    .unwrap();
    assert!(missing.iter().any(|m| m.name == "vulkan-loader"));
    assert!(missing.iter().any(|m| m.name == "molten-vk"));
}

#[test]
fn mobile_build_hosts_are_rejected() {
    let android = ToolEnv::from_vars(BuildHostOs::Android, None, None, None, None, None, "");
    assert_eq!(
        run_toolchain_preflight(&android, &|_: &OsStr, _: &[&OsStr]| None),
        Err(ToolchainCheckError::UnsupportedBuildHost(
            BuildHostOs::Android
        ))
    );
}
