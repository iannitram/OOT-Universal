//! Slint desktop UI and `gilrs` gamepad adapter for `oot-launcher` (E8 + E9 + E10).
//!
//! `oot-launcher` remains toolkit-free; this crate projects
//! [`oot_launcher::Snapshot`] into Slint components and forwards [`oot_launcher::Nav`]
//! events from keyboard, pointer, and `gilrs` controller inputs on desktop
//! targets. Android and iOS targets compile cleanly with desktop UI/controller
//! dependencies gated out.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Desktop Slint UI + `gilrs` gamepad polling (`input`,
//!   `ui_bridge`) gated under `#[cfg(not(any(target_os = "android", target_os = "ios")))]`,
//!   plus the pure-Rust cross-platform mobile shell entrypoint controller (`mobile`) compiled
//!   unconditionally on desktop, Android, and iOS. `DESKTOP_UI_SUPPORTED` is `false` on mobile.
//! - **Missing (`M17` / `M18` / `G6` / `U09`)**:
//!   1. **Android mobile UI shell (`M18` / `#198`)**: Wire a `#[cfg(target_os = "android")]`
//!      Slint `android-activity` / `NativeActivity` shell reusing `ui_bridge` (splitting
//!      the desktop-only `gilrs` dependency out of `ui_bridge` if needed) and bridging
//!      controller input from `android_pad` (`BananaNative`) + SAF document picker for
//!      ROM/copy selection.
//!   2. **iOS / iPadOS mobile UI shell (`M17`)**: Wire a `#[cfg(target_os = "ios")]`
//!      Slint/UIKit shell with `GCController` (MFi/Xbox/PlayStation) navigation, native
//!      document picker, and the 7-day `.mobileprovision` signing expiry status banner +
//!      1-step re-sign action (`#325` helpers).
//! - **Invariants to preserve**:
//!   - Keep `oot-launcher` strictly toolkit-free; project `oot_launcher::Snapshot` -> UI
//!     and UI/gamepad -> `oot_launcher::Nav`.
//!   - Redact all host/container paths (`M10`) before surfacing errors in Slint properties.
//!   - Keep `#[cfg(...)]` gating clean so Linux/Windows/macOS desktop builds and Android/iOS
//!     cross-builds compile with zero clippy warnings.

pub mod mobile;

pub use mobile::{
    MobileGamepadButton, MobilePlatform, MobileScreen, MobileShellAction, MobileShellConfig,
    MobileShellController, MobileShellEvent,
};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod input;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod ui_bridge;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use ui_bridge::{
    apply_completed_session_batch, apply_production_setup_error, build_app_from_config,
    code_from_nav, code_from_steam_action, format_frame_pacing, format_graphics_backend,
    format_upscaler_mode, format_upscaler_quality, format_upscaling_summary, index_from_page,
    nav_from_code, page_from_index, steam_action_from_code, supported_upscaler_labels,
    sync_picker_to_window, sync_snapshot_to_window, LauncherUiController, MainWindow,
};

/// Whether the desktop Slint + `gilrs` UI is enabled for the active target.
pub const DESKTOP_UI_SUPPORTED: bool = !cfg!(any(target_os = "android", target_os = "ios"));
