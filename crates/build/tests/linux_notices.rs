//! Verifies that the Linux build licence census and packaging NOTICE bundle
//! exist and record every audited component, the NGX-off invariant, and the
//! provisional R30 sign-off state.

use std::fs;
use std::path::PathBuf;

fn licenses_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../licenses")
}

#[test]
fn linux_notice_bundle_and_census_cover_all_required_components() {
    let dir = licenses_dir();
    let notice_txt = fs::read_to_string(dir.join("NOTICE.txt"))
        .expect("licenses/NOTICE.txt must exist for Linux packaging");
    let census_md = fs::read_to_string(dir.join("NOTICE-linux.md"))
        .expect("licenses/NOTICE-linux.md must exist for the Linux licence census");

    let required_terms = [
        "16cba0845075868d211c63674156fa37401d852e",
        "GPL-3.0-or-later",
        "host_srcs",
        "vk_jobs",
        "a64-kit",
        "opus",
        "BSD-3-Clause",
        "stb_truetype.h",
        "stb_dxt.h",
        "sirit",
        "astcenc",
        "Apache-2.0",
        "ffx_api",
        "SDL2",
        "zlib",
        "FFmpeg",
        "Vulkan-Headers",
        "SPIRV-Headers",
        "VulkanMemoryAllocator",
        "RELINK_NGX_SDK",
        "provisional",
        "R30",
    ];
    for term in required_terms {
        assert!(
            notice_txt.contains(term),
            "licenses/NOTICE.txt missing required term: {term}"
        );
        assert!(
            census_md.contains(term),
            "licenses/NOTICE-linux.md missing required term: {term}"
        );
    }

    for resolved in ["wgpu-native", "third_party/zstd", "a64-kit/hos/"] {
        assert!(
            census_md.contains(resolved),
            "licenses/NOTICE-linux.md must document resolved discrepancy: {resolved}"
        );
    }
}
