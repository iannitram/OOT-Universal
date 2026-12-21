// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `oot_package::macos_bundle_preflight`.

use std::collections::BTreeMap;
use std::fs;

use oot_package::macos_bundle_preflight::{
    render_verified_macos_plist_and_icd, verify_macos_bundle_mach_closure,
    verify_staged_macos_app_bundle, MacosBundlePreflightError,
};
use oot_platform_support::macos_app_bundle::{AppLayout, InfoPlist, INFO_PLIST_TEMPLATE};
use oot_platform_support::macos_mach::{Problem as MachProblem, CPU_ARM64, CPU_X86_64};

fn macho64(cpu: u32, dylibs: &[&str]) -> Vec<u8> {
    let mut body = Vec::new();
    for library in dylibs {
        let mut name = library.as_bytes().to_vec();
        name.push(0);
        while (24 + name.len()) % 8 != 0 {
            name.push(0);
        }
        let size = 24 + name.len() as u32;
        for word in [0xcu32, size, 24, 2, 0x1_0000, 0x1_0000] {
            body.extend(word.to_le_bytes());
        }
        body.extend(name);
    }
    let mut bytes = vec![0xcf, 0xfa, 0xed, 0xfe];
    for word in [cpu, 0, 6, dylibs.len() as u32, body.len() as u32, 0, 0] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend(body);
    bytes
}

fn valid_frameworks() -> BTreeMap<String, Vec<u8>> {
    let mut fw = BTreeMap::new();
    fw.insert(
        "libvulkan.1.dylib".to_owned(),
        macho64(CPU_ARM64, &["/usr/lib/libSystem.B.dylib"]),
    );
    fw.insert(
        "libMoltenVK.dylib".to_owned(),
        macho64(
            CPU_ARM64,
            &[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/Metal.framework/Metal",
            ],
        ),
    );
    fw
}

fn valid_executables() -> BTreeMap<String, Vec<u8>> {
    let mut exes = BTreeMap::new();
    exes.insert(
        "oot-universal".to_owned(),
        macho64(
            CPU_ARM64,
            &[
                "/usr/lib/libSystem.B.dylib",
                "@executable_path/../Frameworks/libvulkan.1.dylib",
                "@executable_path/../Frameworks/libMoltenVK.dylib",
            ],
        ),
    );
    exes
}

#[test]
fn clean_arm64_bundle_closure_and_metadata_pass() {
    let report = verify_macos_bundle_mach_closure(&valid_executables(), &valid_frameworks())
        .expect("valid arm64 closure");
    assert_eq!(
        report.verified_binaries,
        vec![
            "Contents/MacOS/oot-universal",
            "Contents/Frameworks/libMoltenVK.dylib",
            "Contents/Frameworks/libvulkan.1.dylib",
        ]
    );
    assert_eq!(
        report.bundled_frameworks,
        vec!["libMoltenVK.dylib", "libvulkan.1.dylib"]
    );
    assert!(report
        .system_links
        .contains(&"/usr/lib/libSystem.B.dylib".to_owned()));

    let rendered = render_verified_macos_plist_and_icd(
        None,
        &InfoPlist {
            name: "OOT Universal",
            bundle_id: "io.github.iannitram.oot-universal",
            executable: "oot-universal",
            icon: "oot",
            category: "public.app-category.games",
            version: "0.24.0",
            local_network_usage: None,
        },
        None,
    )
    .expect("metadata renders");
    assert!(rendered
        .info_plist
        .contains("<key>LSRequiresNativeExecution</key><true/>"));
    assert!(rendered
        .moltenvk_icd
        .contains("\"library_path\": \"../Frameworks/libMoltenVK.dylib\""));
}

#[test]
fn rejects_intel_fat_homebrew_and_missing_moltenvk() {
    // Intel x86_64 executable rejected.
    let mut intel_exe = BTreeMap::new();
    intel_exe.insert(
        "oot-universal".to_owned(),
        macho64(CPU_X86_64, &["/usr/lib/libSystem.B.dylib"]),
    );
    let err = verify_macos_bundle_mach_closure(&intel_exe, &valid_frameworks()).unwrap_err();
    assert!(matches!(
        err,
        MacosBundlePreflightError::InvalidMachO(ref m) if m.problem == MachProblem::Cpu(CPU_X86_64)
    ));

    // Universal fat binary rejected.
    let mut fat = vec![0xca, 0xfe, 0xba, 0xbe];
    fat.extend([0u8; 28]);
    let mut fat_exe = BTreeMap::new();
    fat_exe.insert("oot-universal".to_owned(), fat);
    let err = verify_macos_bundle_mach_closure(&fat_exe, &valid_frameworks()).unwrap_err();
    assert!(matches!(
        err,
        MacosBundlePreflightError::InvalidMachO(ref m) if m.problem == MachProblem::Fat
    ));

    // Unrewritten Homebrew link rejected.
    let mut brew_exe = BTreeMap::new();
    brew_exe.insert(
        "oot-universal".to_owned(),
        macho64(
            CPU_ARM64,
            &["/opt/homebrew/opt/molten-vk/lib/libMoltenVK.dylib"],
        ),
    );
    let err = verify_macos_bundle_mach_closure(&brew_exe, &valid_frameworks()).unwrap_err();
    assert!(matches!(
        err,
        MacosBundlePreflightError::UnexpectedDylibLink { ref file, ref link }
            if file == "Contents/MacOS/oot-universal" && link.contains("/opt/homebrew/")
    ));

    // Missing Contents/Frameworks/libMoltenVK.dylib rejected.
    let mut incomplete_fw = valid_frameworks();
    incomplete_fw.remove("libMoltenVK.dylib");
    let err = verify_macos_bundle_mach_closure(&valid_executables(), &incomplete_fw).unwrap_err();
    assert_eq!(
        err,
        MacosBundlePreflightError::MissingBundledFramework {
            file: "Contents/Frameworks".to_owned(),
            framework: "libMoltenVK.dylib".to_owned(),
        }
    );

    // Unfilled @PLACEHOLDER@ in template rejected.
    let bad_tpl = format!("{INFO_PLIST_TEMPLATE}<!-- @MISSING_TOKEN@ -->");
    let err = render_verified_macos_plist_and_icd(
        Some(&bad_tpl),
        &InfoPlist {
            name: "OOT",
            bundle_id: "io.github.iannitram.oot",
            executable: "oot",
            icon: "oot",
            category: "public.app-category.games",
            version: "0.24.0",
            local_network_usage: None,
        },
        None,
    )
    .unwrap_err();
    assert_eq!(
        err,
        MacosBundlePreflightError::InfoPlistInvalid(
            "Info.plist: @MISSING_TOKEN@ is not filled".to_owned()
        )
    );
}

#[test]
fn staged_app_bundle_preflight_is_m10_clean() {
    let base = fs::canonicalize(std::env::temp_dir()).expect("temp dir");
    let app = base.join(format!("oot-w24-neon-{}.app", std::process::id()));
    let _ = fs::remove_dir_all(&app);
    let layout = AppLayout::of(&app);
    fs::create_dir_all(&layout.macos).unwrap();
    fs::create_dir_all(&layout.frameworks).unwrap();
    for (name, bytes) in valid_executables() {
        fs::write(layout.macos.join(name), bytes).unwrap();
    }
    for (name, bytes) in valid_frameworks() {
        fs::write(layout.frameworks.join(name), bytes).unwrap();
    }

    let report = verify_staged_macos_app_bundle(&app).expect("staged app passes");
    assert_eq!(report.verified_binaries.len(), 3);

    // Remove a required framework and ensure error message never leaks host dir prefix.
    fs::remove_file(layout.frameworks.join("libMoltenVK.dylib")).unwrap();
    let err = verify_staged_macos_app_bundle(&app)
        .unwrap_err()
        .to_string();
    let base_str = base.to_string_lossy();
    assert!(!err.contains(base_str.as_ref()), "leaked host path: {err}");
    assert!(err.contains("libMoltenVK.dylib"), "{err}");

    let _ = fs::remove_dir_all(&app);
}
