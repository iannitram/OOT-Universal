//! Integration test verifying the repository tree contains zero game data or keys (`R28`).

#![forbid(unsafe_code)]

use oot_platform_support::no_game_data::scan_tree_for_game_data;
use std::path::Path;

#[test]
fn repository_tree_contains_no_game_data_or_keys() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let findings = scan_tree_for_game_data(&repo_root);
    assert!(
        findings.is_empty(),
        "forbidden game data or keys found in repository tree: {findings:?}"
    );
}
