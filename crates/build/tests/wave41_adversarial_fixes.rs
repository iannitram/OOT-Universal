// SPDX-License-Identifier: GPL-3.0-only
//! Wave 41 adversarial regression tests for `oot-build-probe`.

use std::io;

use oot_build_probe::pinned_tools::PinnedToolError;

#[test]
fn pinned_tool_io_error_redacts_generic_unix_and_windows_user_paths() {
    let cases = [
        ("/home/alice/secret/tool.tar.gz", "/home/alice"),
        ("/Users/bob/Downloads/tool.zip", "/Users/bob"),
        (r"C:\Users\carol\AppData\tool.zip", "carol"),
        ("C:/Users/dave/Downloads/tool.zip", "dave"),
    ];
    for (path, needle) in cases {
        let err = PinnedToolError::from(io::Error::other(format!("failed opening {path}")));
        let msg = err.to_string();
        assert!(
            !msg.contains(needle),
            "expected {needle:?} to be redacted from {msg:?}"
        );
    }
}
