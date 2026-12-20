// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from MagicBeanDev/Longshot commit bda37021b27156a4d1815ca3be342aacd6788919
// (PR #4025, `gpu/vk/readback_early.h` and `gpu/vk/tests/late/late_defer.cpp`,
// author `charleszard`).

//! Pure-Rust Vulkan early-readback (`RX_VK_READBACK_EARLY`) and late-page
//! deferral (`RX_VK_LATE_DEFER`) policy rules.
//!
//! Captures the UMA/RADV non-mirror integrated GPU defaults without requiring
//! any Vulkan bindings or host OS dependencies so unit tests execute
//! deterministically on all platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Environment variable controlling early readback waits on non-mirror pools.
pub const ENV_READBACK_EARLY: &str = "RX_VK_READBACK_EARLY";

/// Environment variable controlling deferred waits for capture late pages.
pub const ENV_LATE_DEFER: &str = "RX_VK_LATE_DEFER";

/// Inputs controlling whether early GPU readback waits are enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Facts<'a> {
    /// Raw value of `RX_VK_READBACK_EARLY`, if present in the environment.
    pub env: Option<&'a str>,
    /// Whether replay runs on the asynchronous render thread (`RX_VK_ASYNC`).
    pub render_thread: bool,
    /// Whether buffer pools maintain a VRAM mirror (typically discrete GPUs).
    pub mirrors: bool,
}

/// Reason returned by [`choose`] explaining the readback-early decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Disabled by default because buffer pools use VRAM mirrors (discrete GPUs).
    OffMirrors,
    /// Enabled explicitly via `RX_VK_READBACK_EARLY`.
    OnSwitch,
    /// Disabled explicitly via `RX_VK_READBACK_EARLY` (including empty string).
    OffSwitch,
    /// Disabled because the async render thread is active (even if requested).
    OffRenderThread,
    /// Enabled by default on mirrorless integrated GPUs (e.g. Steam Deck, APUs).
    OnDefault,
}

/// Returns `true` if an environment switch value explicitly means "off"
/// (empty string or ASCII case-insensitive `"0"`, `"off"`, `"false"`, `"no"`).
#[must_use]
pub fn env_value_off(value: &str) -> bool {
    let v = value.trim();
    v.is_empty()
        || v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
}

/// Chooses whether early readback waits should be enabled and why.
///
/// Precedence mirrors Longshot `readback_early::choose`:
/// 1. Explicit off value in `RX_VK_READBACK_EARLY` -> [`Why::OffSwitch`].
/// 2. Active async render thread -> [`Why::OffRenderThread`] (even if asked for).
/// 3. Explicit non-off value in `RX_VK_READBACK_EARLY` -> [`Why::OnSwitch`].
/// 4. Unset -> [`Why::OffMirrors`] when pools have VRAM mirrors, else [`Why::OnDefault`].
#[must_use]
pub fn choose(f: Facts<'_>) -> Why {
    if f.env.is_some_and(env_value_off) {
        return Why::OffSwitch;
    }
    if f.render_thread {
        return Why::OffRenderThread;
    }
    if f.env.is_some() {
        return Why::OnSwitch;
    }
    if f.mirrors {
        Why::OffMirrors
    } else {
        Why::OnDefault
    }
}

/// Returns `true` when `why` enables early readback waits.
#[must_use]
pub fn on(why: Why) -> bool {
    matches!(why, Why::OnSwitch | Why::OnDefault)
}

/// Alias for [`on`] matching idiomatic Rust naming.
#[must_use]
pub fn is_enabled(why: Why) -> bool {
    on(why)
}

/// Returns whether a capture's late pages are deferred to the CPU reads that
/// need them (`RX_VK_LATE_DEFER`).
///
/// Never enabled when buffer pools use VRAM mirrors. On mirrorless pools, an
/// explicit environment value wins; when unset, deferral follows whether early
/// readbacks or the async render thread is active.
#[must_use]
pub fn defer(env: Option<&str>, mirrors: bool, early: bool, render_thread: bool) -> bool {
    if mirrors {
        return false;
    }
    if let Some(val) = env {
        return !env_value_off(val);
    }
    early || render_thread
}

/// Alias for [`defer`] matching idiomatic Rust naming.
#[must_use]
pub fn should_late_defer(
    env: Option<&str>,
    mirrors: bool,
    early: bool,
    render_thread: bool,
) -> bool {
    defer(env, mirrors, early, render_thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(env: Option<&str>, render_thread: bool, mirrors: bool) -> Why {
        choose(Facts {
            env,
            render_thread,
            mirrors,
        })
    }

    #[test]
    fn readback_early_truth_table() {
        // Unset: on where the pools have no mirror (Steam Deck / APUs).
        assert_eq!(pick(None, false, false), Why::OnDefault);
        // Unset: off where the pools have a mirror (discrete cards).
        assert_eq!(pick(None, false, true), Why::OffMirrors);
        // Unset: never with the async render thread.
        assert_eq!(pick(None, true, false), Why::OffRenderThread);
        assert_eq!(pick(None, true, true), Why::OffRenderThread);

        // Explicitly requested: enabled with mirrors too, unless render thread is active.
        assert_eq!(pick(Some("1"), false, true), Why::OnSwitch);
        assert_eq!(pick(Some("1"), false, false), Why::OnSwitch);
        assert_eq!(pick(Some("1"), true, false), Why::OffRenderThread);
        assert_eq!(pick(Some("1"), true, true), Why::OffRenderThread);

        // All explicit off words turn it off regardless of mirrors.
        for off in ["0", "off", "false", "no", "", "OFF", "False", "NO", "   "] {
            assert_eq!(pick(Some(off), false, false), Why::OffSwitch, "off={off:?}");
            assert_eq!(pick(Some(off), false, true), Why::OffSwitch, "off={off:?}");
            assert_eq!(pick(Some(off), true, false), Why::OffSwitch, "off={off:?}");
        }

        assert!(on(Why::OnSwitch) && is_enabled(Why::OnSwitch));
        assert!(on(Why::OnDefault) && is_enabled(Why::OnDefault));
        assert!(!on(Why::OffMirrors) && !is_enabled(Why::OffMirrors));
        assert!(!on(Why::OffSwitch) && !is_enabled(Why::OffSwitch));
        assert!(!on(Why::OffRenderThread) && !is_enabled(Why::OffRenderThread));
    }

    #[test]
    fn late_defer_truth_table() {
        // Unset on mirrorless pools: follows early reads or render thread.
        assert!(defer(None, false, true, false));
        assert!(!defer(None, false, false, false));
        assert!(defer(None, false, false, true));
        assert!(should_late_defer(None, false, true, true));

        // Explicit env overrides on mirrorless pools.
        assert!(defer(Some("1"), false, false, false));
        assert!(!defer(Some("0"), false, true, false));
        assert!(!defer(Some("0"), false, false, true));
        assert!(!defer(Some("off"), false, true, false));
        assert!(!defer(Some("false"), false, true, false));
        assert!(!defer(Some("no"), false, true, false));
        assert!(!defer(Some(""), false, true, false));

        // Never enabled when VRAM mirrors are active.
        assert!(!defer(None, true, true, false));
        assert!(!defer(None, true, false, true));
        assert!(!defer(Some("1"), true, true, false));
        assert!(!should_late_defer(Some("1"), true, false, true));
    }
}
