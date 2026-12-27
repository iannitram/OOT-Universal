//! Toolkit-free launcher core.
//!
//! One input enum ([`Nav`]) drives an [`App`] that composes the page models
//! from `oot-contracts`. The app emits typed [`AppEffect`] values for adapters
//! to execute, accepts [`AppEvent`] completions, and exposes a plain-data
//! [`Snapshot`] for any front end to draw. It owns no UI toolkit, device,
//! filesystem, network or runtime state.

mod app;
pub mod file_picker;
pub mod headless;
mod input;
pub mod services;
mod view;

pub use app::{App, AppEffect, AppEvent};
pub use input::Nav;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub use oot_platform_support::pad_layout::{
    pad_kind, FacePosition, Layout as PadLayout, PadKind, PositionalButton, Prompts as PadPrompts,
};
pub use view::{
    read_latest_save_mtime_unix_secs, AboutSnapshot, ContinueSnapshot, SavesSnapshot,
    SettingsSnapshot, SetupSnapshot, Snapshot, SteamSnapshot, UpscalingSnapshot,
};
