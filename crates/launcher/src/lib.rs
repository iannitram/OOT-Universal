//! Toolkit-free launcher core.
//!
//! One input enum ([`Nav`]) drives an [`App`] that composes the page models
//! from `oot-contracts`. The app emits typed [`AppEffect`] values for adapters
//! to execute, accepts [`AppEvent`] completions, and exposes a plain-data
//! [`Snapshot`] for any front end to draw. It owns no UI toolkit, device,
//! filesystem, network or runtime state.

mod app;
mod input;
mod view;

pub use app::{App, AppEffect, AppEvent};
pub use input::Nav;
pub use view::{AboutSnapshot, SavesSnapshot, Snapshot};
