//! Verifies that the Linux build licence census and packaging NOTICE bundle
//! exist, embed required verbatim licence texts, record every audited
//! component, match the pinned CPM/renderer constants, and note the NGX-off
//! invariant and provisional R30 sign-off state.

const NOTICE_TXT: &str = include_str!("../../../licenses/NOTICE.txt");
const NOTICE_LINUX_MD: &str = include_str!("../../../licenses/NOTICE-linux.md");
const PREPARE_CPM_SH: &str = include_str!("../../../tools/probes/steamos/prepare_cpm.sh");

#[test]
fn linux_notice_bundle_and_census_cover_all_required_components() {
    let required_terms = [
        "16cba0845075868d211c63674156fa37401d852e",
        "GPL-3.0-or-later",
        "GPL-2.0-or-later",
        "LGPL-2.1-or-later",
        "host_srcs",
        "vk_jobs",
        "a64-kit",
        "opus",
        "BSD-3-Clause",
        "Gregory Maxwell",
        "stb_truetype.h",
        "stb_dxt.h",
        "Unlicense",
        "sirit",
        "AGPL-3.0",
        "GPL-3.0",
        "astcenc",
        "Apache-2.0",
        "ffx_api",
        "MIT",
        "SDL2",
        "SDL3",
        "zlib",
        "FFmpeg",
        "Vulkan-Headers",
        "SPIRV-Headers",
        "VulkanMemoryAllocator",
        "Rubik",
        "SIL Open Font License",
        "relink.png",
        "eden",
        "suyu",
        "BSL-1.0",
        "CC0-1.0",
        "nvn_api.h",
        "rx_nvn.h",
        "Copyright (c) 2020 h1k421",
        "oot_wide.py",
        "Ivan0xFF",
        "RELINK_NGX_SDK",
        "provisional",
        "R30",
    ];
    for term in required_terms {
        assert!(
            NOTICE_TXT.contains(term),
            "licenses/NOTICE.txt missing required term: {term}"
        );
        assert!(
            NOTICE_LINUX_MD.contains(term),
            "licenses/NOTICE-linux.md missing required term: {term}"
        );
    }

    // Full verbatim licence texts must be embedded in NOTICE.txt for packaging.
    for full_text_marker in [
        "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION",
        "9. Accepting Warranty or Additional Liability.",
        "SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007",
        "PERMISSION & CONDITIONS",
        "OTHER DEALINGS IN THE FONT SOFTWARE.",
    ] {
        assert!(
            NOTICE_TXT.contains(full_text_marker),
            "licenses/NOTICE.txt missing embedded licence section: {full_text_marker}"
        );
    }

    // Discrepancies resolved and companion tools recorded in the census.
    for resolved in [
        "wgpu-native",
        "third_party/zstd",
        "a64-kit/hos/",
        "198",
        "save-relay",
        "fe0615c703a27c59b9ec7abd56fe958af761978a",
    ] {
        assert!(
            NOTICE_LINUX_MD.contains(resolved),
            "licenses/NOTICE-linux.md must document resolved item: {resolved}"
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
        "gpu_caps.rs",
        "81cd7fda540e3465b7228b7c5c29c3ee91744a35",
        "cpu_level.rs",
        "screen_fit.rs",
        "b7cc8f74405e32454a227ebd36d80239091b688a",
        "BelmanteGu",
        "android_screen.rs",
        "android_fold.rs",
        "metal_texview_cache.rs",
        "bd3a19fdd8e214c75d4abe62822a2f0127d2f4df",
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
        "oot_package::toolchain_preflight",
        "f4e47bcb65a96cc15617c1153af1fcac54255f53",
        "metal_framegen_cadence.rs",
        "80d92a13282b07a49d2592119c0135dcdfdc4334",
        "PrashantJi02",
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
            NOTICE_TXT.contains(marker),
            "licenses/NOTICE.txt missing Wave 17.3/18/19/20/21/22/23 attribution: {marker}"
        );
    }
    for w22_marker in [
        "android_placement.rs",
        "e2724c0dbbc0d0e09f7b687751c401389c3fddeb",
        "5d403cb8482ff1f558d18790abf856a815b4292d",
        "android_perf_hint.rs",
        "1a74d0237568b46afbb250d78b856e2802a4acc1",
        "android_game_mode.rs",
        "0315d5f5a9451b46867888ef4bdf0faef153e678",
        "android_proof.rs",
        "toolchain_check.rs",
        "oot_package::toolchain_preflight",
        "f4e47bcb65a96cc15617c1153af1fcac54255f53",
        "metal_framegen_cadence.rs",
        "80d92a13282b07a49d2592119c0135dcdfdc4334",
        "342c94ed",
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
            NOTICE_LINUX_MD.contains(w22_marker),
            "licenses/NOTICE-linux.md missing Wave 22/23 attribution: {w22_marker}"
        );
    }
    assert!(!NOTICE_TXT.contains("apple_provisioning.rs"));
    assert!(!NOTICE_TXT.contains("apple_signing.rs"));

    // Cross-check the three pinned CPM commit SHAs from prepare_cpm.sh.
    let cpm_pins = [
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
    ];
    for (repo, sha) in cpm_pins {
        assert!(
            PREPARE_CPM_SH.contains(repo) && PREPARE_CPM_SH.contains(sha),
            "prepare_cpm.sh missing expected pin {repo} @ {sha}"
        );
        assert!(
            NOTICE_TXT.contains(sha) && NOTICE_LINUX_MD.contains(sha),
            "notice files missing pinned CPM SHA {sha} for {repo}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_notice_bundle_matches_renderer_constants() {
    assert!(NOTICE_TXT.contains(oot_build_probe::RELINK_VERSION));
    assert!(NOTICE_LINUX_MD.contains(oot_build_probe::RELINK_VERSION));
    for soname in oot_build_probe::DEFAULT_ALLOWED_NEEDED {
        assert!(
            NOTICE_TXT.contains(soname) && NOTICE_LINUX_MD.contains(soname),
            "notice files missing DEFAULT_ALLOWED_NEEDED soname: {soname}"
        );
    }
}

#[test]
fn notice_txt_embeds_full_gpl_v3_and_oot_launcher_ui_runtime_closure() {
    let notice_lf = NOTICE_TXT.replace("\r\n", "\n");
    let root_license_lf = include_str!("../../../LICENSE").replace("\r\n", "\n");
    assert!(
        notice_lf.contains(root_license_lf.trim()),
        "licenses/NOTICE.txt Section 1 must embed full verbatim GNU GPL v3 from root LICENSE"
    );
    assert!(
        notice_lf.contains(
            "to deal in the\nData Files or Software without restriction, including without limitation\nthe rights to use, copy, modify, merge, publish, distribute, and/or sell"
        ),
        "licenses/NOTICE.txt must embed canonical Unicode-3.0 grant without sublicense"
    );
    assert!(
        !notice_lf.contains("is not compiled into\nthe `oot-launcher` binary currently packaged"),
        "licenses/NOTICE.txt must not claim oot-launcher-ui is unpackaged"
    );
    assert!(
        NOTICE_TXT.len() < 262_144,
        "licenses/NOTICE.txt ({}) must stay below MAX_NOTICE_BYTES (262144)",
        NOTICE_TXT.len()
    );
    for required in [
        "bin/oot-launcher-ui",
        "slint",
        "1.18.1",
        "gilrs",
        "0.11.2",
        "winit",
        "Licence: Apache-2.0 (full text in Section 7)",
        "wayland-client",
        "x11rb",
        "i-slint-renderer-software",
        "euclid",
        "fastrand",
        "tree_magic_mini",
        "proc-macro2",
        "quote",
        "syn",
        "tiny-skia",
        "icu_collections",
        "Unicode-3.0",
        "UNICODE LICENSE V3",
        "zerocopy",
        "arrayref",
        "BSD-2-Clause",
        "inotify",
        "libloading",
        "Licence: ISC",
        "Verbatim ISC Licence",
        "miniz_oxide",
        "foldhash",
        "slotmap",
        "Zlib",
        "Sacrappy/HeyListen",
        "06860a060e4d738fbd4d42b36d11e164472768cd",
        "linux_udmabuf.rs",
        "android_saf_copy.rs",
        "android_pad.rs",
        "android_thread_name.rs",
        "android_cpu.rs",
        "8b0084c16646e80d8bf6c3b25759522a5b98f879",
        "9362bc00a47e",
        "05475a52e333",
        "bf88eb129dc87d83700d59c93a8dd2c598ce8b91",
        "crates/platform-support/licenses/banananative-MIT.txt",
        "droidplay-core",
        "crates/platform-support/licenses/droidplay-core-MIT.txt",
        "8115593e8a7f9ebfa0659008a1accadb9c79a8e9",
        "f9c4792d9a86ba67381562739c069f40d037943f",
        "windows_fossilize.rs",
        "6522f22aff59a933339404b77c321ff93d752c86",
        "apple_metal.rs",
        "02a1faf68adad8dc86a0c5ed73464816c28f32b9",
        "6304ee3c50f92b400dc1fc8dd4e2c35950b70c69",
        "crates/platform-support/licenses/nx2apple-MIT.txt",
        "crates/platform-support/licenses/nxnative-MIT.txt",
        "Jorge Aparicio",
        "Rich Felker",
        "Orson Peters",
        "Simonas Kazlauskas",
        "The Fuchsia Authors",
        "RAD Game Tools and Valve Software",
        "Rich Geldreich",
        "Frommi",
        "BSD-3-Clause OR Apache-2.0",
        "CC0-1.0 OR Apache-2.0",
        "(MIT OR Apache-2.0) AND Unicode-3.0",
        "Apache-2.0 AND MIT",
        "Unlicense OR MIT",
        "0BSD OR MIT OR Apache-2.0",
        "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
        "MIT OR Apache-2.0 OR Zlib",
        "Zlib OR Apache-2.0 OR MIT",
    ] {
        assert!(
            NOTICE_TXT.contains(required),
            "licenses/NOTICE.txt missing oot-launcher-ui / peer closure entry: {required}"
        );
    }
    for excluded in ["`grid`", "`web-time`", "`zlib-rs`"] {
        assert!(
            !NOTICE_TXT.contains(excluded),
            "licenses/NOTICE.txt must not list wasm32/host-only crate: {excluded}"
        );
    }
    for required in [
        "linux_bench.rs",
        "ecf952f4e09f8b400c8d7f50244683b64847f005",
        "input_script.rs",
        "d751b0db5852f7a4e5aa3c204b32a0676e1d0ae0",
        "5695238342ae949d198a9d0b67d0baebbaf38d6b",
        "macos_mach.rs",
        "macos_app_bundle.rs",
        "ca0ab9e35d11ad0a43b530a4b87e98b520fbc98a",
        "ea31294e1baf939acffaf97957c923eb217bebd8",
        "434b9378e31f618f7d549ea7cfba3f5f945841ba",
        "build_version.rs",
        "322aaaaaa3e55e726f6033470867fb987748197a",
        "stage_stamp.rs",
        "ffi_header.rs",
        "c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b",
        "cd94661cd5e274bf7afdfa5dbc17c45119c9acc7",
        "5b47dd61e27f255d181e83ae1bf67313c82a7e4a",
    ] {
        assert!(
            NOTICE_TXT.contains(required),
            "licenses/NOTICE.txt missing Wave 24 entry: {required}"
        );
    }
    for required in [
        "cli_scanner.rs",
        "11d8efa97a1449607c47964aca74d8081c3d6178",
        "3b0157b645b7f4046533e916170eb774022886df",
        "game_root.rs",
        "58d6295c645ed35c263ff12659e37634fe58eccb",
        "player_assemble.rs",
        "34a0e686e569463c667a416c99fe41ea2ad5ab49",
        "7b3a12fae6c93d86edfa3a6766858124e61a6d35",
        "6667a5b64fefb5b578577559e9590c0a019f0042",
        "spdx_licences.rs",
        "9865fbaf36fc6b11f19053085d080036cc8d6a69",
    ] {
        assert!(
            NOTICE_TXT.contains(required),
            "licenses/NOTICE.txt missing Wave 25 entry: {required}"
        );
    }
    for required in [
        "fsutil.rs",
        "0d88f99d5eaac9b09c9f043de0c289f7000a85d4",
        "atomic_io.rs",
        "aa61feb0949596a9c03f49a81f70c931f1bbc410",
        "f3327e14ca55e6ff65ab82e629917b38a6590e3a",
        "ArtCraft Team",
        "dir_link.rs",
        "90cb2aa6ba2caecd6820ddecb2fc1f9c5b008034",
        "run_logs.rs",
        "2b18fc6c8d4924a57c61aa35b9f066bfb93675cf",
        "67d1856a2fcc89562e0f04e8e62eddbf3eeab2cb",
        "civil_from_days",
        "staged_backup.rs",
        "73bd18389b1fe31d080c07c7a636b5fc2bc9dd2f",
        "buildtools_pins.rs",
        "pinned_tools.rs",
        "cc2b9fe01c00ee4cc5161f312b50e64a27718adc",
    ] {
        assert!(
            NOTICE_TXT.contains(required),
            "licenses/NOTICE.txt missing Wave 26 entry: {required}"
        );
    }
    for required in [
        "app_dirs.rs",
        "58d6295c645ed35c263ff12659e37634fe58eccb",
        "c3d3763ba060b4d6d61c2c48bd0133d5218490c3",
        "settings_store.rs",
        "e918628f1b1ef6f14f06e9b9027c853141fe83fa",
        "8493996abe474607d857ff86174721037d12252d",
        "380cfc96977234823869db94bfd485f58b08117f",
        "b401725558ac4a5838c09a358ccab9a16c5b270b",
        "device_profile.rs",
        "b4f4adfa06786d1d8b642afdcb12b8213b8432bf",
        "5c07e57466289c41d5272c94999bbaccc9c9635a",
        "bug_report_zip.rs",
        "b91bf2fb1821a863c8521c8e66913c4fa3df1d77",
        "f64fef1ab4709cafb368fc658c26cab0404d7ec8",
        "vdf_compat.rs",
        "bc0287ef8c9f5ac38e7cd844535ff87a765fc2fc",
        "1ad006f557906f487e50123c3a70ebd37a303926",
        "333e784f9264737c218d94039145a8b768e63454",
    ] {
        assert!(
            NOTICE_TXT.contains(required),
            "licenses/NOTICE.txt missing Wave 27 entry: {required}"
        );
        assert!(
            NOTICE_LINUX_MD.contains(required),
            "licenses/NOTICE-linux.md missing Wave 27 entry: {required}"
        );
    }
    assert!(
        NOTICE_TXT
            .as_bytes()
            .windows(include_bytes!("../../../LICENSE").len())
            .any(|w| w == include_bytes!("../../../LICENSE"))
            || NOTICE_TXT.contains(include_str!("../../../LICENSE").trim()),
        "licenses/NOTICE.txt embedded GNU GPL-3.0 must remain 100% byte-identical to root LICENSE"
    );
    for required in [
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
            NOTICE_LINUX_MD.contains(required),
            "licenses/NOTICE-linux.md missing Wave 28 entry: {required}"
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
            NOTICE_LINUX_MD.contains(needle),
            "missing Wave 36-40 provenance marker {needle:?}"
        );
    }
}
