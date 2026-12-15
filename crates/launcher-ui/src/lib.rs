//! Slint desktop UI and `gilrs` gamepad adapter for `oot-launcher` (E8 + E9 + E10).
//!
//! `oot-launcher` remains toolkit-free; this crate projects
//! [`oot_launcher::Snapshot`] into Slint components and forwards [`oot_launcher::Nav`]
//! events from keyboard, pointer, and `gilrs` controller inputs on desktop
//! targets. Android and iOS targets compile cleanly with desktop UI/controller
//! dependencies gated out.

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod input;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod ui_bridge;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use ui_bridge::{
    apply_completed_session_batch, apply_production_setup_error, build_app_from_config,
    code_from_nav, code_from_steam_action, index_from_page, nav_from_code, page_from_index,
    steam_action_from_code, sync_picker_to_window, sync_snapshot_to_window, LauncherUiController,
    MainWindow,
};

/// Whether the desktop Slint + `gilrs` UI is enabled for the active target.
pub const DESKTOP_UI_SUPPORTED: bool = !cfg!(any(target_os = "android", target_os = "ios"));
