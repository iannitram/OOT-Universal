//! Slint desktop UI and `gilrs` gamepad adapter for `oot-launcher` (E8 + E9 + E10).
//!
//! `oot-launcher` remains toolkit-free; this crate projects
//! [`oot_launcher::Snapshot`] into Slint components and forwards [`oot_launcher::Nav`]
//! events from keyboard, pointer, and `gilrs` controller inputs on desktop
//! targets. Android targets compile cleanly with desktop UI/controller
//! dependencies gated out.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Desktop Slint UI + `gilrs` gamepad polling (`input`,
//!   `ui_bridge`) gated under `#[cfg(not(any(target_os = "android", target_os = "ios")))]`,
//!   plus the pure-Rust cross-platform mobile shell entrypoint controller (`mobile`) compiled
//!   unconditionally on desktop and Android. `DESKTOP_UI_SUPPORTED` is `false` on mobile.
//! - **Missing (`M18` / `G6` / `U09`)**:
//!   1. **Android mobile UI shell (`M18` / `#198`)**: Wire a `#[cfg(target_os = "android")]`
//!      Slint `android-activity` / `NativeActivity` shell reusing `ui_bridge` (splitting
//!      the desktop-only `gilrs` dependency out of `ui_bridge` if needed) and bridging
//!      controller input from `android_pad` (`BananaNative`) + SAF document picker for
//!      ROM/copy selection.
//! - **Invariants to preserve**:
//!   - Keep `oot-launcher` strictly toolkit-free; project `oot_launcher::Snapshot` -> UI
//!     and UI/gamepad -> `oot_launcher::Nav`.
//!   - Redact all host/container paths (`M10`) before surfacing errors in Slint properties.
//!   - Keep `#[cfg(...)]` gating clean so Linux/Windows/macOS desktop builds and Android
//!     cross-builds compile with zero clippy warnings.

pub mod diagnostics;
pub mod display_defaults;
pub mod mobile;

pub use mobile::{
    MobileCloudProvider, MobileGamepadButton, MobileInstallSource, MobilePlatform,
    MobileRelaySyncStatus, MobileScreen, MobileShellAction, MobileShellConfig,
    MobileShellController, MobileShellEvent, ThinInstallerState,
};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod input;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod ui_bridge;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use ui_bridge::{
    adjust_upscaler_sharpness, apply_completed_session_batch, apply_production_setup_error,
    build_app_from_config, code_from_nav, code_from_steam_action, format_frame_pacing,
    format_graphics_backend, format_upscaler_mode, format_upscaler_quality,
    format_upscaling_summary, index_from_page, nav_from_code, next_frame_pacing,
    next_upscaler_mode, next_upscaler_quality, page_from_index, steam_action_from_code,
    supported_upscaler_labels, sync_picker_to_window, sync_snapshot_to_window,
    LauncherUiController, MainWindow, UiIntent, UiRelayProvider,
};

/// Whether the desktop Slint + `gilrs` UI is enabled for the active target.
pub const DESKTOP_UI_SUPPORTED: bool = !cfg!(any(target_os = "android", target_os = "ios"));
