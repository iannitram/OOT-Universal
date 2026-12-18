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
        "a6ce1ee948a9e9f5a61065b1f1ed95fdb0eeee50",
    ] {
        assert!(
            NOTICE_LINUX_MD.contains(resolved),
            "licenses/NOTICE-linux.md must document resolved item: {resolved}"
        );
    }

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
}
