// SPDX-License-Identifier: GPL-3.0-only
//! Host toolchain preflight helpers wired into `oot-package` using
//! `oot_platform_support::toolchain_check`.

#![forbid(unsafe_code)]

use oot_platform_support::toolchain_check::{
    check, Missing, Piece, Probe, ProcessProbe, ToolEnv, ToolchainCheckError, MACOS_VULKAN_FORMULAS,
};

/// Default build-host prerequisites for packaging and on-device compilation checks.
pub fn default_build_pieces(env: &ToolEnv) -> Vec<Piece> {
    let mut pieces = vec![
        Piece::tool("git"),
        Piece::tool("cargo"),
        Piece::tool("rustc"),
    ];
    match env.os {
        oot_platform_support::toolchain_check::BuildHostOs::Linux => {
            pieces.push(Piece::tool("clang"));
            pieces.push(Piece::sdl3());
        }
        oot_platform_support::toolchain_check::BuildHostOs::Windows => {
            pieces.push(Piece::msvc());
        }
        oot_platform_support::toolchain_check::BuildHostOs::Mac => {
            pieces.push(Piece::xcode());
            for (formula, lib) in MACOS_VULKAN_FORMULAS {
                pieces.push(Piece::formula(formula, lib));
            }
        }
        oot_platform_support::toolchain_check::BuildHostOs::Android
        | oot_platform_support::toolchain_check::BuildHostOs::Ios => {}
    }
    pieces
}

/// Runs the default toolchain preflight check against `env` using `probe`.
pub fn run_toolchain_preflight(
    env: &ToolEnv,
    probe: &dyn Probe,
) -> Result<Vec<Missing>, ToolchainCheckError> {
    let pieces = default_build_pieces(env);
    check(env, &pieces, probe)
}

/// Runs the default toolchain preflight check against the live host process environment.
pub fn run_host_toolchain_preflight() -> Result<Vec<Missing>, ToolchainCheckError> {
    let env = ToolEnv::from_process();
    run_toolchain_preflight(&env, &ProcessProbe)
}
