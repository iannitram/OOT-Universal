// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Verifies that the Windows build file-level licence census (`licenses/NOTICE-windows.md`),
//! the shared packaging notice bundle (`licenses/NOTICE.txt`), and `oot_package::EMBEDDED_NOTICE`
//! cover every audited Windows component, embed verbatim licence texts (including the LLVM
//! Exception and Boost Software License 1.0), stay within `MAX_NOTICE_BYTES`, and round-trip
//! cleanly through `stage_windows_release_dir` and `verify_windows_release`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::windows::{
    stage_windows_release_dir, verify_windows_release, WindowsPackageInput,
};
use oot_package::{EMBEDDED_NOTICE, MAX_NOTICE_BYTES, NOTICE_MEMBER};

const NOTICE_TXT: &str = include_str!("../../../licenses/NOTICE.txt");
const NOTICE_WINDOWS_MD: &str = include_str!("../../../licenses/NOTICE-windows.md");
const ROOT_LICENSE: &str = include_str!("../../../LICENSE");
const PREPARE_CPM_SH: &str = include_str!("../../../tools/probes/steamos/prepare_cpm.sh");

static NEXT_DIR_ID: AtomicUsize = AtomicUsize::new(0);

struct TempNoticeStageDir(PathBuf);

impl TempNoticeStageDir {
    fn new(tag: &str) -> Self {
        let seq = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-win-notices-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}

impl Drop for TempNoticeStageDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_notice_census_and_embedded_bundle_cover_all_required_components() {
    assert_eq!(
        EMBEDDED_NOTICE, NOTICE_TXT,
        "oot_package::EMBEDDED_NOTICE must match licenses/NOTICE.txt byte-for-byte"
    );
    assert!(
        EMBEDDED_NOTICE.len() < MAX_NOTICE_BYTES,
        "EMBEDDED_NOTICE ({}) must stay strictly below MAX_NOTICE_BYTES ({MAX_NOTICE_BYTES})",
        EMBEDDED_NOTICE.len()
    );

    let required_terms = [
        "16cba0845075868d211c63674156fa37401d852e",
        "v0.7.9.2",
        "GPL-3.0-or-later",
        "GPL-2.0-or-later",
        "LGPL-2.1-or-later",
        "provisional",
        "R30",
        "R28",
        "RELINK_NGX_SDK",
        "vk_ngx_msvc_rt.cpp",
        "RELINK_VK_PREBUILT_OFF",
        "WGPU_NATIVE",
        "relink-game.exe",
        "relink_vk.dll",
        "oot-universal.exe",
        "oot-launcher-ui.exe",
        "oot-steam.exe",
        "oot-install.exe",
        "host_srcs",
        "41",
        "display.c",
        "mf_av1.c",
        "rx_nowgpu.c",
        "mingw_msvc_shims.c",
        "msvc_oldnames.c",
        "win_manifest.py",
        "rx_nvn.h",
        "nvn_api.h",
        "Copyright (c) 2020 h1k421",
        "a64-kit",
        "oot_wide.py",
        "Ivan0xFF",
        "NX2navi",
        "opus",
        "137",
        "BSD-3-Clause",
        "vk_jobs",
        "212",
        "143",
        "eden",
        "20",
        "sirit",
        "AGPL-3.0",
        "GPL-3.0",
        "suyu",
        "decoders.cpp",
        "astc.cpp",
        "22",
        "astcenc",
        "Apache-2.0",
        "25",
        "ffx_api",
        "MIT",
        "stb_dxt.h",
        "Unlicense",
        "Rubik",
        "SIL Open Font License",
        "relink.png",
        "SDL2.dll",
        "sdl2-compat",
        "2.32.74",
        "SDL3.dll",
        "3.4.20",
        "zlib",
        "FFmpeg",
        "llvm-mingw-20261104-ucrt-x86_64",
        "552191b5754c49a5a20723276a6fc56541ea1922c4c50b7b669022333fc1b40f",
        "UCRT",
        "slint",
        "1.18.1",
        "gilrs",
        "0.11.2",
        "winit",
        "0.30.13",
        "windows",
        "windows-sys",
        "clipboard-win",
        "error-code",
        "BSL-1.0",
        "windows_fossilize",
        "6522f22aff59a933339404b77c321ff93d752c86",
    ];

    for term in required_terms {
        assert!(
            NOTICE_WINDOWS_MD.contains(term),
            "licenses/NOTICE-windows.md missing required Windows census term: {term}"
        );
        assert!(
            EMBEDDED_NOTICE.contains(term),
            "licenses/NOTICE.txt (EMBEDDED_NOTICE) missing required Windows term: {term}"
        );
    }

    // Cross-check the three pinned RX_CPM commit SHAs against prepare_cpm.sh.
    for (repo, sha) in [
        (
            "KhronosGroup/Vulkan-Headers",
            "74d8a6cb930c68ef617b202c3ff3c59d919e086b",
        ),
        (
            "KhronosGroup/SPIRV-Headers",
            "04f10f650d514df88b76d25e83db360142c7b174",
        ),
        (
            "GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator",
            "1d8f600fd424278486eade7ed3e877c99f0846b1",
        ),
    ] {
        assert!(
            PREPARE_CPM_SH.contains(repo) && PREPARE_CPM_SH.contains(sha),
            "prepare_cpm.sh missing pin {repo} @ {sha}"
        );
        assert!(
            NOTICE_WINDOWS_MD.contains(sha) && EMBEDDED_NOTICE.contains(sha),
            "Windows notice files missing RX_CPM SHA {sha} for {repo}"
        );
    }

    // Verify exclusion notes documented in the Windows census.
    for exclusion in [
        "host/posix/",
        "rx_nvn.cpp",
        "rx_present_fx.cpp",
        "rx_core.cpp",
        "renderdoc_app.h",
        "stb_truetype.h",
        "198",
        "save-relay",
        "fe0615c703a27c59b9ec7abd56fe958af761978a",
    ] {
        assert!(
            NOTICE_WINDOWS_MD.contains(exclusion),
            "licenses/NOTICE-windows.md must document Windows exclusion/count: {exclusion}"
        );
    }

    for marker in [
        "save-relay",
        "fe0615c703a27c59b9ec7abd56fe958af761978a",
        "universal-libs",
        "b9766eba18fad132cf24f34225b66f62abd141dc",
        "linux_pressure.rs",
        "bda37021b27156a4d1815ca3be342aacd6788919",
        "2e9affb42c731a9af1195d33cd8ab6c92377382b",
        "vk_readback_early.rs",
        "vk_rt_fetch.rs",
        "3c8fcf6b923e8b7ee598cdd9102a62543b50f390",
        "8283a504fe51615bffe6a881122428d58ae2cc71",
        "deck_haptics.rs",
        "7fb87115b2963d8733b975080c78a45c937ae0f1",
        "valve-steamcontroller-Zlib.txt",
        "Copyright (c) 2020 Valve Corporation",
        "linux_apu_memory.rs",
        "aef56ca7ff1061f6dad7001f099a246d331dba7e",
        "release_tag.rs",
        "3ad0178f8febfa24ba17f3e79eb346f512c871da",
        "54c76d55c8182a9eaca0db82a12c438842236038",
        "audio_knee.rs",
        "5fb84a88a5ff39772358020f42421e7851a8360c",
        "discard_late",
        "b8b5b5f3282b1684e81481ea444b1daf2cee7b0b",
        "dd45d89768dbed6df98a32f0d48ec2b0a09a54fc",
        "gpu_caps.rs",
        "81cd7fda540e3465b7228b7c5c29c3ee91744a35",
        "cpu_level.rs",
        "screen_fit.rs",
        "b7cc8f74405e32454a227ebd36d80239091b688a",
        "android_screen.rs",
        "android_fold.rs",
        "metal_texview_cache.rs",
        "bd3a19fdd8e214c75d4abe62822a2f0127d2f4df",
        "android_driver_file.rs",
        "android_adpf.rs",
        "no_game_data.rs",
        "pad_layout.rs",
        "f73b0bbb65450b7c45ec4fe28cbc085d934960df",
        "frame_pacing.rs",
        "vk_image_budget.rs",
        "5dd44f1ac221c082858aab8dd2ffbd2646420a88",
        "metal_rt_lossy.rs",
        "af07b1df5bdb8aeff76c8bcfd816be4295d5e06f",
        "metal_pin.rs",
        "90f2e6e22654aee88d3df09bcbcab86af4633dfd",
        "display_runtime.rs",
        "92a97e4bfe1665f303c503754be9b3a87b7456c2",
        "aspect.rs",
        "a5518d3b77cf23ca569bd71ac42accfa51d7b283",
        "envflag.rs",
        "f899d94a4cd506c0b541d3baaf6a188a48c08031",
        "output_guard.rs",
        "f8f06654bacefcfd5aee5bca21ff52b84f93381e",
        "35cd7b49b076da492128a704fe69d324754a0a3e",
        "metal_shared_page_guard.rs",
        "453d67571750567fd87feebe4c1692af5f756bfb",
        "Eliran Zach (thehobbit85)",
        "android_placement.rs",
        "e2724c0dbbc0d0e09f7b687751c401389c3fddeb",
        "5d403cb8482ff1f558d18790abf856a815b4292d",
        "android_perf_hint.rs",
        "1a74d0237568b46afbb250d78b856e2802a4acc1",
        "android_game_mode.rs",
        "0315d5f5a9451b46867888ef4bdf0faef153e678",
        "android_proof.rs",
        "toolchain_check.rs",
        "f4e47bcb65a96cc15617c1153af1fcac54255f53",
        "metal_framegen_cadence.rs",
        "80d92a13282b07a49d2592119c0135dcdfdc4334",
        "342c94ed",
        "android_gpu.rs",
        "e878a30806f77968fd2a72ff43f97d4f664cc291",
        "device_targets.rs",
        "4bdfc1aac0d6ca476216d51ee42db6c4516c44b6",
        "potn-dev#384",
        "android_thermal.rs",
        "34c044be346e1a7e271c9aec1c7d81fff3b43943",
        "cesar527/ACNHRecomp",
        "vblank_pacing.rs",
        "windows_timing.rs",
        "3b52cf8ee1042862d30210016441cfd4258321d7",
        "37d70d33315fb87366830254307a64bbe146e2a2",
        "compile_budget.rs",
        "oot_build_probe::job_budget",
        "ac5ebddf2aeca7b3f6c97aab997cc1179ec525ee",
    ] {
        assert!(
            EMBEDDED_NOTICE.contains(marker),
            "licenses/NOTICE.txt missing Wave 17.3/18/19/20/21/22/23 attribution: {marker}"
        );
    }
    for marker in [
        "android_placement.rs",
        "android_perf_hint.rs",
        "android_game_mode.rs",
        "android_proof.rs",
        "toolchain_check.rs",
        "metal_framegen_cadence.rs",
        "80d92a13282b07a49d2592119c0135dcdfdc4334",
        "android_gpu.rs",
        "e878a30806f77968fd2a72ff43f97d4f664cc291",
        "device_targets.rs",
        "4bdfc1aac0d6ca476216d51ee42db6c4516c44b6",
        "android_thermal.rs",
        "34c044be346e1a7e271c9aec1c7d81fff3b43943",
        "vblank_pacing.rs",
        "windows_timing.rs",
        "3b52cf8ee1042862d30210016441cfd4258321d7",
        "37d70d33315fb87366830254307a64bbe146e2a2",
        "compile_budget.rs",
        "oot_build_probe::job_budget",
        "ac5ebddf2aeca7b3f6c97aab997cc1179ec525ee",
    ] {
        assert!(
            NOTICE_WINDOWS_MD.contains(marker),
            "licenses/NOTICE-windows.md missing Wave 22/23 attribution: {marker}"
        );
    }
    assert!(!EMBEDDED_NOTICE.contains("apple_provisioning.rs"));
    assert!(!EMBEDDED_NOTICE.contains("apple_signing.rs"));
}

#[test]
fn embedded_notice_contains_verbatim_gpl3_apache2_llvm_exception_and_bsl1_texts() {
    let notice_lf = EMBEDDED_NOTICE.replace("\r\n", "\n");
    let root_lf = ROOT_LICENSE.replace("\r\n", "\n");
    assert!(
        notice_lf.contains(root_lf.trim()),
        "EMBEDDED_NOTICE must contain verbatim GNU GPL v3 from root LICENSE"
    );

    for verbatim_marker in [
        "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION",
        "--- LLVM Exceptions to the Apache 2.0 License ----",
        "may redistribute such embedded portions in such Object form without complying\nwith the conditions of Sections 4(a), 4(b) and 4(d) of the License.",
        "retroactively and\nprospectively choose to deem waived or otherwise exclude such Section(s) of\nthe License, but only in their entirety and only with respect to the Combined\nSoftware.",
        "Boost Software License - Version 1.0 - August 17th, 2003",
        "unless such copies or derivative\nworks are solely in the form of machine-executable object code generated by\na source language processor.",
        "SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007",
        "Copyright (C) 1997-2026 Sam Lantinga <slouken@libsdl.org>",
    ] {
        assert!(
            notice_lf.contains(verbatim_marker),
            "EMBEDDED_NOTICE missing verbatim licence text marker: {verbatim_marker}"
        );
    }
}

#[test]
fn staged_windows_release_bundles_updated_embedded_notice_bundle() {
    let scratch = TempNoticeStageDir::new("stage");
    let release_dir = scratch.0.join("release");
    let input = WindowsPackageInput::new("0.1.0", b"MZ-authored-launcher".to_vec())
        .with_launcher_ui_exe(b"MZ-authored-launcher-ui".to_vec())
        .with_steam_exe(b"MZ-authored-steam".to_vec())
        .with_install_exe(b"MZ-authored-install".to_vec());

    stage_windows_release_dir(&input, &release_dir).expect("stage Windows release");
    let verified = verify_windows_release(&release_dir).expect("verify Windows release");

    let packaged_notice =
        fs::read_to_string(release_dir.join(NOTICE_MEMBER)).expect("read packaged NOTICE.txt");
    assert_eq!(packaged_notice, EMBEDDED_NOTICE);
    assert_eq!(
        verified.member(NOTICE_MEMBER).expect("NOTICE member").bytes,
        EMBEDDED_NOTICE.as_bytes()
    );
    assert!(packaged_notice.contains("14. Windows Build & Packaged Binary Closure"));
    assert!(packaged_notice.contains("Boost Software License - Version 1.0 - August 17th, 2003"));
    assert!(packaged_notice.contains("--- LLVM Exceptions to the Apache 2.0 License ----"));
    for marker in [
        "linux_bench.rs",
        "input_script.rs",
        "macos_mach.rs",
        "macos_app_bundle.rs",
        "build_version.rs",
        "stage_stamp.rs",
        "ffi_header.rs",
    ] {
        assert!(
            packaged_notice.contains(marker),
            "packaged NOTICE.txt missing Wave 24 entry: {marker}"
        );
    }
    for marker in [
        "cli_scanner.rs",
        "game_root.rs",
        "player_assemble.rs",
        "spdx_licences.rs",
    ] {
        assert!(
            packaged_notice.contains(marker),
            "packaged NOTICE.txt missing Wave 25 entry: {marker}"
        );
    }
    for marker in [
        "fsutil.rs",
        "atomic_io.rs",
        "dir_link.rs",
        "run_logs.rs",
        "staged_backup.rs",
        "buildtools_pins.rs",
        "pinned_tools.rs",
        "ArtCraft Team",
        "civil_from_days",
    ] {
        assert!(
            packaged_notice.contains(marker),
            "packaged NOTICE.txt missing Wave 26 entry: {marker}"
        );
    }
    for marker in [
        "app_dirs.rs",
        "settings_store.rs",
        "device_profile.rs",
        "bug_report_zip.rs",
        "vdf_compat.rs",
        "58d6295c645ed35c263ff12659e37634fe58eccb",
        "e918628f1b1ef6f14f06e9b9027c853141fe83fa",
        "b4f4adfa06786d1d8b642afdcb12b8213b8432bf",
        "b91bf2fb1821a863c8521c8e66913c4fa3df1d77",
        "bc0287ef8c9f5ac38e7cd844535ff87a765fc2fc",
    ] {
        assert!(
            packaged_notice.contains(marker),
            "packaged NOTICE.txt missing Wave 27 entry: {marker}"
        );
        assert!(
            NOTICE_WINDOWS_MD.contains(marker),
            "licenses/NOTICE-windows.md missing Wave 27 entry: {marker}"
        );
    }
    assert!(
        packaged_notice.contains(ROOT_LICENSE.trim()),
        "packaged NOTICE.txt embedded GNU GPL-3.0 must remain 100% byte-identical to root LICENSE"
    );
    for marker in [
        "Wave 28",
        "Zero new external crate dependencies",
        "app_dirs_settings.rs",
        "device_defaults.rs",
        "session_diagnostics.rs",
        "staged_backup_hook.rs",
        "preflight_closure.rs",
        "display_defaults.rs",
    ] {
        assert!(
            NOTICE_WINDOWS_MD.contains(marker),
            "licenses/NOTICE-windows.md missing Wave 28 entry: {marker}"
        );
    }
}

#[test]
fn wave36_40_provenance_markers_present() {
    for needle in [
        "v1.0.0-rc.5",
        "e570b46b8facd1b0caed4c88680732a6dee8c99a",
        "4ee2657d7fec9f88ab388bb25038e9a4c47a4044",
        "relay_pull.rs",
        "switch_nso.rs",
        "switch_sarc.rs",
        "switch_dump.rs",
        "BelmanteGu",
        "ACNHRecomp contributors",
        "potn-dev",
    ] {
        assert!(
            NOTICE_WINDOWS_MD.contains(needle),
            "missing Wave 36-40 provenance marker {needle:?}"
        );
    }
}
