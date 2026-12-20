// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Wave 21.3 (`#432`): `output_guard` and `metal_shared_page_guard`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use oot_platform_support::metal_shared_page_guard::{
    HostPageState, PoolRange, SharedPageDirtyTracker, GUEST_POOL_ALIGN, HOST_PAGE_BYTES,
};
use oot_platform_support::output_guard::{
    normalize_abs_in, OutputGuard, OutputGuardError, OutputGuardOs,
};

fn outside_git(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((
        false,
        String::new(),
        "fatal: not a git repository".to_owned(),
    ))
}

#[test]
fn output_guard_integration_blocks_cloud_and_ci_and_allows_safe_temp() {
    let map: HashMap<String, String> = [
        ("HOME", "/home/builder"),
        ("GITHUB_ACTIONS", "1"),
        ("RUNNER_TEMP", "/var/runner-tmp"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();

    let guard = OutputGuard::from_lookup(
        OutputGuardOs::Linux,
        Some(PathBuf::from("/var/runner-tmp/game")),
        Some(PathBuf::from("/var/runner-tmp/data")),
        vec![],
        |k| map.get(k).cloned(),
    );
    let mut run = outside_git;

    // Safe path inside RUNNER_TEMP passes.
    assert_eq!(
        guard
            .check_in(
                Path::new("/var/runner-tmp/pkg-out"),
                Path::new("/"),
                &mut run
            )
            .unwrap(),
        normalize_abs_in(Path::new("/var/runner-tmp/pkg-out"), Path::new("/")).unwrap()
    );

    // Outside RUNNER_TEMP is rejected in CI.
    assert!(matches!(
        guard.check_in(Path::new("/var/other"), Path::new("/"), &mut run),
        Err(OutputGuardError::CiOutsideRunnerTemp { .. })
    ));

    // Inside game folder is rejected even when under RUNNER_TEMP.
    assert!(matches!(
        guard.check_in(
            Path::new("/var/runner-tmp/game/out"),
            Path::new("/"),
            &mut run
        ),
        Err(OutputGuardError::InsideGameFolder { .. })
    ));
}

#[test]
fn shared_page_dirty_tracker_catches_goron_city_adjacent_pool_race() {
    let mut tracker = SharedPageDirtyTracker::new(4);
    let pool_a_len = HOST_PAGE_BYTES - GUEST_POOL_ALIGN;
    let pool_b_base = pool_a_len;
    let pool_b_len = HOST_PAGE_BYTES + GUEST_POOL_ALIGN;

    assert!(tracker.add_pool(PoolRange {
        pool_id: 10,
        base: 0,
        len: pool_a_len
    }));
    assert!(tracker.add_pool(PoolRange {
        pool_id: 20,
        base: pool_b_base,
        len: pool_b_len
    }));
    let stamp = tracker.now();
    assert!(tracker.protect_pool(10));
    assert!(tracker.protect_pool(20));

    let runs = tracker.open_two_phase(0, 2 * HOST_PAGE_BYTES, |run, mem| {
        if run.page_index == 0 {
            mem[(pool_b_base + 32) as usize] = 0x5A;
        }
    });
    assert_eq!(runs.len(), 1);
    assert_eq!(tracker.page_state(0), Some(HostPageState::OpenWritable));

    let dirty = tracker.close_and_detect_dirty();
    assert_eq!(dirty, vec![10, 20]);
    assert!(tracker.is_dirty_since(10, stamp));
    assert!(tracker.is_dirty_since(20, stamp));
    assert_eq!(tracker.page_state(0), Some(HostPageState::Protected));
}
