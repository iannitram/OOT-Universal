//! Launcher application services (settings persistence and setup orchestration).

pub mod settings;
pub mod setup;

pub use settings::{SettingsService, SettingsServiceError, SettingsStore};
pub use setup::{
    SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate, SyntheticScenario,
    SyntheticSetupService,
};
