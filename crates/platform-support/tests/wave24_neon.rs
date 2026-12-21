// SPDX-License-Identifier: GPL-3.0-only
//! Cross-platform integration tests for Wave 24 Neon modules:
//! `linux_bench`, `input_script`, `macos_mach`, and `macos_app_bundle`.

use std::path::Path;
use std::time::Duration;

use oot_platform_support::input_script::{self, Action, Problem, Step};
use oot_platform_support::linux_bench::{
    self, bench_ready, bench_ready_for, is_wayland_session, load1, performance_hold_command,
    platform_profile, screen_awake, BENCH_MAX_LOAD1, BENCH_PROFILE,
};
use oot_platform_support::macos_app_bundle::{
    self, enclosing_app, fill_info_plist, framework_file, homebrew_lib, is_system_link,
    moltenvk_icd, player_env_plan, signing_identity, vulkan_paths, AppLayout, InfoPlist, AD_HOC,
    FRAMEWORKS, INFO_PLIST_TEMPLATE, MOLTENVK_API_VERSION, MOLTENVK_ARGUMENT_BUFFERS_OFF,
    MOLTENVK_DEFAULTS, MOLTENVK_ICD, SDL_VULKAN_LIBRARY, VK_DRIVER_FILES, VULKAN,
};
use oot_platform_support::macos_mach::{
    self, mach_links, mach_links_for, Problem as MachProblem, ARM64_ONLY, CPU_ARM64, CPU_X86_64,
};

fn build_macho64(cpu: u32, commands: &[(u32, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (command, library) in commands {
        let mut name = library.as_bytes().to_vec();
        name.push(0);
        while (24 + name.len()) % 8 != 0 {
            name.push(0);
        }
        let size = 24 + name.len() as u32;
        for word in [*command, size, 24, 2, 0x1_0000, 0x1_0000] {
            body.extend(word.to_le_bytes());
        }
        body.extend(name);
    }
    let mut bytes = vec![0xcf, 0xfa, 0xed, 0xfe];
    for word in [cpu, 0, 6, commands.len() as u32, body.len() as u32, 0, 0] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend(body);
    bytes
}

#[test]
fn linux_bench_handles_profiles_loads_and_nan_thresholds() {
    assert_eq!(platform_profile("performance\n"), Some(BENCH_PROFILE));
    assert_eq!(platform_profile("   \t\r\n"), None);

    assert_eq!(load1("0.75 0.60 0.50 1/200 1234\n"), Some(0.75));
    assert_eq!(load1("NaN 0 0"), None);
    assert_eq!(load1("inf 0 0"), None);
    assert_eq!(load1("-0.01 0 0"), None);

    assert_eq!(
        bench_ready(Some("performance"), Some(BENCH_MAX_LOAD1), BENCH_MAX_LOAD1),
        Ok(())
    );
    assert!(bench_ready(Some("performance"), Some(0.1), f32::NAN).is_err());
    assert!(bench_ready(Some("performance"), Some(0.1), f32::INFINITY).is_err());
    assert!(bench_ready(Some("performance"), Some(0.1), -1.0).is_err());
    assert!(bench_ready(Some("performance"), Some(f32::NEG_INFINITY), 2.0).is_err());

    let err = bench_ready_for("performance", Some("low-power"), Some(2.5), 1.5).unwrap_err();
    assert!(err.contains("low-power, not performance"), "{err}");
    assert!(err.contains("2.50, above 1.50"), "{err}");

    let cmd = performance_hold_command(777, "oot-bench");
    assert_eq!(cmd[0], "powerprofilesctl");
    assert!(cmd.iter().any(|s| s == "--pid=777"));

    assert!(is_wayland_session(&|k| {
        (k == "XDG_SESSION_TYPE").then(|| "Wayland\n".to_owned())
    }));
    assert!(!is_wayland_session(&|_| None));
    assert!(!is_wayland_session(&|k| {
        (k == "XDG_SESSION_TYPE").then(|| "x11".to_owned())
    }));

    // Verify canonicalized temp directory works cleanly across macOS/Linux/Windows.
    let base = std::fs::canonicalize(std::env::temp_dir()).expect("temp dir");
    let root = base.join(format!("oot-w24-neon-drm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("card0-eDP-1")).unwrap();
    std::fs::write(root.join("card0-eDP-1/status"), "connected\n").unwrap();
    std::fs::write(root.join("card0-eDP-1/dpms"), "On\n").unwrap();
    assert_eq!(screen_awake(&root), Some(true));
    std::fs::write(root.join("card0-eDP-1/dpms"), "Suspend\n").unwrap();
    assert_eq!(screen_awake(&root), Some(false));
    let _ = std::fs::remove_dir_all(&root);
    let _ = linux_bench::DRM_ROOT;
}

#[test]
fn input_script_handles_bom_crlf_comments_and_saturation() {
    let raw = "\u{feff}# intro\r\nHOLD W 1.5 # walk\r\npress A\r\nwait 1e19\r\n";
    let steps = input_script::parse(raw).expect("valid script");
    assert_eq!(steps.len(), 3);
    assert_eq!(
        steps[0],
        Step::Hold {
            key: "W".to_owned(),
            time: Duration::from_secs_f64(1.5),
        }
    );
    assert_eq!(
        steps[1],
        Step::Press {
            key: "A".to_owned()
        }
    );

    // Must saturate cleanly without panic on huge wait duration.
    let spans = input_script::timeline(&steps);
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].2, Action::Hold("W".to_owned()));
    assert_eq!(spans[1].2, Action::Press("A".to_owned()));
    assert_eq!(
        input_script::keys_down(&spans, Duration::from_millis(1500)),
        vec!["A"]
    );
    let total = input_script::length(&steps);
    assert!(total >= Duration::from_secs(1_000_000));

    // Summary strips parent directories so host paths are never leaked (M10).
    let line = input_script::summary(Some("nested/dir/demo.script"), &steps);
    assert!(line.contains("demo.script"), "{line}");
    assert!(!line.contains("nested/dir"), "{line}");
    assert_eq!(input_script::summary(None, &[]), "input script: off");

    assert_eq!(
        input_script::parse("hold A 0").unwrap_err().problem,
        Problem::ZeroHold
    );
    assert_eq!(
        input_script::parse("wait -2").unwrap_err().problem,
        Problem::NegativeDuration("-2".to_owned())
    );
    assert_eq!(
        input_script::parse("wait NaN").unwrap_err().problem,
        Problem::BadDuration("NaN".to_owned())
    );
    assert_eq!(
        input_script::parse("jump A").unwrap_err().problem,
        Problem::UnknownVerb("jump".to_owned())
    );
}

#[test]
fn macos_mach_rejects_hostile_and_non_arm64_headers() {
    assert_eq!(ARM64_ONLY, &[CPU_ARM64]);
    let ok = build_macho64(
        CPU_ARM64,
        &[
            (0xc, "/usr/lib/libSystem.B.dylib"),
            (
                0x8000_0018,
                "@executable_path/../Frameworks/libvulkan.1.dylib",
            ),
            (
                0x8000_0023,
                "@executable_path/../Frameworks/libMoltenVK.dylib",
            ),
        ],
    );
    assert_eq!(
        mach_links("oot-player", &ok).unwrap(),
        vec![
            "/usr/lib/libSystem.B.dylib",
            "@executable_path/../Frameworks/libvulkan.1.dylib",
            "@executable_path/../Frameworks/libMoltenVK.dylib",
        ]
    );

    // Intel x86_64 rejected under default arm64-only policy.
    let intel = build_macho64(CPU_X86_64, &[(0xc, "/usr/lib/libSystem.B.dylib")]);
    assert_eq!(
        mach_links("oot-player", &intel).unwrap_err().problem,
        MachProblem::Cpu(CPU_X86_64)
    );
    assert!(mach_links_for("oot-player", &intel, &[CPU_ARM64, CPU_X86_64]).is_ok());

    // Hostile cmdsize = 0 must return Damaged without looping.
    let mut zero_cmd = build_macho64(CPU_ARM64, &[(0xc, "/usr/lib/libSystem.B.dylib")]);
    zero_cmd[36..40].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        mach_links("bad-cmdsize", &zero_cmd).unwrap_err().problem,
        MachProblem::Damaged
    );

    // Hostile name_at >= cmdsize must return Damaged.
    let mut bad_name_at = build_macho64(CPU_ARM64, &[(0xc, "/usr/lib/libSystem.B.dylib")]);
    let cmdsize = u32::from_le_bytes(bad_name_at[36..40].try_into().unwrap());
    bad_name_at[40..44].copy_from_slice(&cmdsize.to_le_bytes());
    assert_eq!(
        mach_links("bad-name-at", &bad_name_at).unwrap_err().problem,
        MachProblem::Damaged
    );

    // Fat universal binary rejected.
    let mut fat = vec![0xca, 0xfe, 0xba, 0xbe];
    fat.extend([0u8; 28]);
    assert_eq!(
        macos_mach::mach_links("fat-bin", &fat).unwrap_err().problem,
        MachProblem::Fat
    );
}

#[test]
fn macos_app_bundle_layout_plist_and_env_plan() {
    let app = Path::new("OOT-Universal.app");
    let layout = AppLayout::of(app);
    assert_eq!(layout.frameworks, app.join("Contents").join("Frameworks"));
    assert_eq!(
        enclosing_app(&layout.macos.join("oot-universal")),
        Some(app)
    );
    assert_eq!(
        homebrew_lib(Path::new("/opt/homebrew"), VULKAN[1].0, VULKAN[1].1),
        Path::new("/opt/homebrew")
            .join("opt")
            .join("molten-vk")
            .join("lib")
            .join("libMoltenVK.dylib")
    );
    assert_eq!(
        framework_file(&format!("{FRAMEWORKS}libMoltenVK.dylib")),
        Some("libMoltenVK.dylib")
    );
    assert!(is_system_link(
        "/System/Library/Frameworks/Metal.framework/Metal"
    ));
    assert!(!is_system_link("/opt/homebrew/lib/libvulkan.1.dylib"));
    assert_eq!(signing_identity(None, "", "Developer ID"), AD_HOC);

    let icd = moltenvk_icd(MOLTENVK_API_VERSION);
    assert!(icd.contains("../Frameworks/libMoltenVK.dylib"));
    assert!(icd.contains(MOLTENVK_API_VERSION));

    let base = "OOT-Universal.app/Contents/Resources/";
    let (loader, icd_path) = vulkan_paths(base, |_| true);
    assert_eq!(
        loader,
        "OOT-Universal.app/Contents/Frameworks/libvulkan.1.dylib"
    );
    assert_eq!(icd_path, format!("{base}{MOLTENVK_ICD}"));

    let list = [MOLTENVK_DEFAULTS[0], MOLTENVK_ARGUMENT_BUFFERS_OFF];
    let plan = player_env_plan(Some(base), &list, &|_| true, &|_| None);
    assert!(plan.iter().any(|(k, _)| *k == SDL_VULKAN_LIBRARY));
    assert!(plan.iter().any(|(k, _)| *k == VK_DRIVER_FILES));

    let plist = fill_info_plist(
        INFO_PLIST_TEMPLATE,
        &InfoPlist {
            name: "OOT & Universal <Mac>",
            bundle_id: "io.github.iannitram.oot-universal",
            executable: "oot-universal",
            icon: "oot",
            category: "public.app-category.games",
            version: "0.24.0",
            local_network_usage: None,
        },
    )
    .expect("valid Info.plist");
    assert!(plist.contains("OOT &amp; Universal &lt;Mac&gt;"));
    assert!(!plist.contains("NSLocalNetworkUsageDescription"));
    assert!(!plist.contains("@NAME@"));
    let _ = macos_app_bundle::INFO_PLIST_TEMPLATE;
}
