// SPDX-License-Identifier: GPL-3.0-only
//! Wave 22 Helium integration tests covering `toolchain_check` (`#437`) and
//! `metal_framegen_cadence` (`#438`).

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::metal_framegen_cadence::{
    DisengageReason, FramegenCadence, FramegenConfig, TickAction, DM_PRESENT_LINK_120HZ,
    FG_TICK_NS, FG_TICK_S, FG_WARM_FIRST_S, FG_WIN,
};
use oot_platform_support::toolchain_check::{
    check, distro, ios_preflight, vswhere_path, BuildHostOs, Distro, Piece, ToolEnv,
    COMMAND_LINE_TOOLS, IOS_DEVICE_TARGET, STEAMOS_CONTAINER, WINGET_GIT, XCODE_APP_INSTALL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let base = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("oot-w22-it-{label}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn linux_debian_and_steamos_toolchain_hints() {
    let debian = ToolEnv::from_vars(
        BuildHostOs::Linux,
        Some("/nonexistent-oot-w22"),
        None,
        None,
        None,
        None,
        "ID=debian\n",
    );
    assert_eq!(distro(&debian.os_release), Distro::Debian);
    let missing = check(
        &debian,
        &[Piece::tool("clang++"), Piece::sdl3()],
        &|_: &OsStr, _: &[&OsStr]| None,
    )
    .unwrap();
    assert_eq!(missing.len(), 2);
    assert!(missing[0].hint.contains("sudo apt install clang"));
    assert!(missing[1].hint.contains("libsdl3-dev"));

    let steamos = ToolEnv::from_vars(
        BuildHostOs::Linux,
        Some("/nonexistent-oot-w22"),
        None,
        None,
        None,
        None,
        "ID=steamos\nID_LIKE=arch\n",
    );
    assert_eq!(distro(&steamos.os_release), Distro::SteamOs);
    let missing = check(
        &steamos,
        &[Piece::tool("cmake")],
        &|_: &OsStr, _: &[&OsStr]| None,
    )
    .unwrap();
    assert_eq!(missing.len(), 1);
    assert!(missing[0].hint.contains(STEAMOS_CONTAINER));
}

#[test]
fn windows_vswhere_and_winget_hints() {
    let dir = scratch_dir("win");
    let vswhere = vswhere_path(&dir);
    fs::create_dir_all(vswhere.parent().unwrap()).unwrap();
    fs::write(&vswhere, b"").unwrap();

    let win = ToolEnv::from_vars(
        BuildHostOs::Windows,
        Some("/nonexistent-oot-w22"),
        None,
        None,
        Some(dir.clone()),
        None,
        "",
    )
    .with_host_arch("x86_64");
    let missing = check(
        &win,
        &[Piece::tool("git"), Piece::msvc()],
        &|prog: &OsStr, _: &[&OsStr]| {
            if prog == vswhere.as_os_str() {
                Some("C:\\VS\\2022\\BuildTools\n".to_owned())
            } else {
                None
            }
        },
    )
    .unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].name, "git");
    assert!(missing[0].hint.contains(WINGET_GIT));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn macos_homebrew_xcode_and_ios_preflight() {
    let dir = scratch_dir("mac");
    let molten = dir
        .join("opt")
        .join("molten-vk")
        .join("lib")
        .join("libMoltenVK.dylib");
    fs::create_dir_all(molten.parent().unwrap()).unwrap();
    fs::write(&molten, b"").unwrap();

    let mac = ToolEnv::from_vars(
        BuildHostOs::Mac,
        Some("/nonexistent-oot-w22"),
        None,
        None,
        None,
        Some(dir.clone()),
        "",
    );
    let missing = check(
        &mac,
        &[
            Piece::formula("molten-vk", "libMoltenVK.dylib"),
            Piece::formula("vulkan-loader", "libvulkan.1.dylib"),
            Piece::xcode(),
        ],
        &|prog: &OsStr, _: &[&OsStr]| {
            (prog == OsStr::new("xcode-select")).then(|| format!("{COMMAND_LINE_TOOLS}\n"))
        },
    )
    .unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].name, "vulkan-loader");
    assert_eq!(missing[0].hint, "brew install vulkan-loader");

    let ios_missing = ios_preflight(&mac, &|prog: &OsStr, _: &[&OsStr]| {
        if prog == OsStr::new("xcode-select") {
            Some(format!("{COMMAND_LINE_TOOLS}\n"))
        } else {
            Some(String::new())
        }
    })
    .unwrap();
    assert_eq!(ios_missing.len(), 2);
    assert_eq!(ios_missing[0].hint, XCODE_APP_INSTALL);
    assert!(ios_missing[1].hint.contains(IOS_DEVICE_TARGET));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn framegen_cadence_end_to_end_lifecycle() {
    let cfg = FramegenConfig::from_env_values(Some("1"), Some("2"), Some("4"));
    assert_eq!(cfg.present_link_mode, DM_PRESENT_LINK_120HZ);
    let mut ctrl = FramegenCadence::new(cfg);

    let mut t = 1.0;
    for _ in 0..FG_WIN {
        ctrl.note_arrival(4, t);
        t += 4.0 * FG_TICK_S;
    }
    assert_eq!(ctrl.estimated_k(), 4);

    let engage_t = t + FG_WARM_FIRST_S + 0.2;
    assert_eq!(
        ctrl.on_take_tick(4, engage_t, 0, true),
        TickAction::ShowRealDirect
    );
    assert!(ctrl.is_engaged());

    let take_ts = 5_000_000_000_i64;
    assert_eq!(
        ctrl.on_take_tick(4, engage_t + 0.04, take_ts, true),
        TickAction::ShowBlend {
            step: 1,
            cadence_k: 4,
            ticks_remaining_after: 3,
        }
    );
    assert_eq!(
        ctrl.on_held_tick(take_ts + FG_TICK_NS),
        Some(TickAction::ShowBlend {
            step: 2,
            cadence_k: 4,
            ticks_remaining_after: 2,
        })
    );
    assert_eq!(
        ctrl.on_held_tick(take_ts + 2 * FG_TICK_NS),
        Some(TickAction::ShowBlend {
            step: 3,
            cadence_k: 4,
            ticks_remaining_after: 1,
        })
    );
    let final_ts = take_ts + 3 * FG_TICK_NS;
    assert_eq!(
        ctrl.on_held_tick(final_ts),
        Some(TickAction::ShowHeldReal {
            pres_adj_ns: -3 * FG_TICK_NS,
        })
    );
    assert_eq!(
        FramegenCadence::adjust_presented_time_ns(final_ts, 4),
        take_ts
    );

    ctrl.set_present_link_mode(1);
    assert!(!ctrl.is_engaged());
    assert_eq!(ctrl.last_reason(), Some(DisengageReason::LinkModeChanged));
}
