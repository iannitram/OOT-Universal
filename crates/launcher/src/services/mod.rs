//! Launcher application services (settings persistence, setup orchestration, and Steam integration).

pub mod settings;
pub mod setup;
pub mod steam;

pub use settings::{SettingsService, SettingsServiceError, SettingsStore};
pub use setup::{
    SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate, SyntheticScenario,
    SyntheticSetupService,
};
pub use steam::{
    SteamActionOutcome, SteamAddOutcome, SteamConfig, SteamRemoveOutcome, SteamService,
    SteamServiceError, SteamStatusOutcome, SteamUpsertAction, SteamUserAddOutcome,
    SteamUserRemoveOutcome, SteamUserStatus,
};
