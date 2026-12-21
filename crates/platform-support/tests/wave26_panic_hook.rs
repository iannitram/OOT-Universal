// SPDX-License-Identifier: MIT
//! Dedicated integration test binary for `run_logs::install_panic_hook` so global
//! panic-hook state never interferes with parallel test binaries.

use oot_platform_support::run_logs::{install_panic_hook, PANIC_PREFIX};
use std::sync::{Mutex, OnceLock};

fn captured() -> &'static Mutex<Vec<String>> {
    static LINES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    LINES.get_or_init(|| Mutex::new(Vec::new()))
}

fn sink(line: &str) {
    captured()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(line.to_string());
}

#[test]
fn panic_hook_captures_payload_thread_and_redacted_location() {
    install_panic_hook(sink);

    let handle = std::thread::Builder::new()
        .name("w26-panic-worker".to_string())
        .spawn(|| {
            let _ = std::panic::catch_unwind(|| {
                panic!("synthetic-wave26-boom");
            });
        })
        .expect("spawn worker thread");
    handle.join().expect("worker thread joined cleanly");

    let lines = captured().lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        !lines.is_empty(),
        "expected panic hook to emit report lines"
    );
    let header = &lines[0];
    assert!(
        header.starts_with(PANIC_PREFIX),
        "expected PANIC prefix, got: {header}"
    );
    assert!(
        header.contains("w26-panic-worker"),
        "expected thread name in header: {header}"
    );
    assert!(
        header.contains("synthetic-wave26-boom"),
        "expected payload message in header: {header}"
    );
    assert!(
        header.contains("crates/platform-support/tests/wave26_panic_hook.rs")
            || header.contains("wave26_panic_hook.rs"),
        "expected redacted source location in header: {header}"
    );
}
