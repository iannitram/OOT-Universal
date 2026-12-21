// SPDX-License-Identifier: GPL-3.0-only
//! External-crate integration tests for Wave 25 Helium `oot-platform-support` modules
//! (`player_assemble` and `spdx_licences`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oot_platform_support::player_assemble::{
    check_assembly_entry, is_bundled_lib, is_contraband_game_data, is_crt_redist_folder,
    is_linux_system_soname, is_system_dll, resolve_runpath_entries, AssembleError, AssembleOs,
};
use oot_platform_support::spdx_licences::{
    builtin_licence_template, fill_mit_template, is_notice_filename, needed_template_ids,
    parse_cargo_tree_packages, parse_spdx_expression, valid_rust_target_triple,
};

#[test]
fn player_assemble_classifiers_and_r28_guards() {
    assert_eq!(AssembleOs::Linux.as_str(), "linux");
    assert_eq!(AssembleOs::Windows.as_str(), "windows");
    assert_eq!(AssembleOs::Mac.as_str(), "macos");
    assert_eq!(AssembleOs::Android.as_str(), "android");

    assert!(is_bundled_lib("libSDL3.so.0"));
    assert!(is_linux_system_soname("libvulkan.so.1"));
    assert!(is_system_dll("API-MS-WIN-CRT-HEAP-L1-1-0.DLL"));
    assert!(is_crt_redist_folder("microsoft.vc142.crt"));

    let resolved = resolve_runpath_entries(
        &["${ORIGIN}/../lib".to_owned(), "$ORIGIN/lib".to_owned()],
        Path::new("app/bin"),
    );
    assert_eq!(
        resolved,
        vec![
            PathBuf::from("app/bin/../lib"),
            PathBuf::from("app/bin/lib")
        ]
    );

    assert!(is_contraband_game_data("assets/oot.z64"));
    let err = check_assembly_entry("game/dump.o2r", b"ok").unwrap_err();
    assert!(matches!(err, AssembleError::Contraband { .. }));
    assert!(!err.to_string().contains("/home"));
}

#[test]
fn spdx_licences_parsing_templates_and_tree() {
    let expr = parse_spdx_expression("(MIT OR BSL-1.0) AND Apache-2.0").unwrap();
    let needed = needed_template_ids(&expr, &[]).unwrap();
    let expected: BTreeSet<&'static str> = ["MIT", "Apache-2.0"].into_iter().collect();
    assert_eq!(needed, expected);

    assert!(builtin_licence_template("MIT").is_some());
    assert!(builtin_licence_template("Apache-2.0").is_some());
    assert!(builtin_licence_template("BSL-1.0").is_some());
    assert!(builtin_licence_template("GPL-3.0-only").is_none());

    let filled = fill_mit_template(&[concat!("Alice <alice", "@", "example.org>")], "widget");
    assert!(filled.contains("Alice"));
    assert!(!filled.contains(concat!("alice", "@", "example.org")));
    assert!(!filled.contains('\r'));

    assert!(is_notice_filename("LICENSE-MIT"));
    assert!(is_notice_filename("NOTICE.txt"));
    assert!(!is_notice_filename("README.md"));

    let pkgs = parse_cargo_tree_packages("foo v1.2.3\nbar v0.4.5 (*)\n");
    assert!(pkgs.contains(&("foo".to_owned(), "1.2.3".to_owned())));
    assert!(pkgs.contains(&("bar".to_owned(), "0.4.5".to_owned())));
    assert!(valid_rust_target_triple("x86_64-unknown-linux-gnu"));
    assert!(!valid_rust_target_triple(""));
}
