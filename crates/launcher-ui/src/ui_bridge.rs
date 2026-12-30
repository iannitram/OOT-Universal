//! Bridge projecting [`oot_launcher::Snapshot`] into Slint's [`MainWindow`]
//! and forwarding [`Nav`] events back to [`oot_launcher::App`].

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::{AttemptId, SetupEvent, SetupFailure, SetupStage, SetupState};
use oot_contracts::{
    AboutFocus, AboutSummary, Architecture, FramePacingMode, GraphicsBackend, LaunchMode,
    LauncherPage, LicenseInfo, SaveSyncStatus, SavesFocus, SavesViewModel, Settings, SettingsFocus,
    SetupFocus, SteamAction, SteamShortcutState, TargetPlatform, TargetProfile, ToolchainConsent,
    UpscalerCapability, UpscalerMode, UpscalerQuality, UpscalingConfig, MAX_UPSCALER_SHARPNESS,
};
use oot_launcher::file_picker::{FilePicker, PickerEntryKind};
use oot_launcher::headless::{redact_host_paths, HeadlessConfig, HeadlessError};
use oot_launcher::services::SetupServiceError;
use oot_launcher::{App, AppEffect, AppEvent, Nav, Snapshot};
use slint::{ModelRc, SharedString, VecModel};

slint::include_modules!();

/// Row stride (`28px` row + `4px` spacing) used by the `FilePicker` `Flickable` in `main.slint`.
const PICKER_ROW_STRIDE_PX: f32 = 32.0;

/// Approximate visible viewport height of the `FilePicker` `Flickable` inside the modal dialog.
const PICKER_VIEWPORT_HEIGHT_PX: f32 = 340.0;

/// Builds an [`App`] honoring `HeadlessConfig::launch_mode()` (`--game-mode` / `SteamDeck=1`).
pub fn build_app_from_config(
    config: &HeadlessConfig,
    initial_settings: Settings,
    saves: SavesViewModel,
    about: AboutSummary,
) -> App {
    App::with_launch_mode(
        initial_settings,
        saves,
        about,
        config.verified,
        config.launch_mode(),
    )
}

/// Projects an optional [`FilePicker`] onto [`MainWindow`] modal overlay properties,
/// scrolling the `Flickable` viewport to keep the selected row visible.
pub fn sync_picker_to_window(window: &MainWindow, picker: Option<&FilePicker>) {
    let Some(picker) = picker else {
        window.set_picker_open(false);
        window.set_picker_entries(ModelRc::default());
        window.set_picker_selected_index(0);
        window.set_picker_truncated(false);
        window.set_picker_viewport_y(0.0);
        return;
    };
    let items: Vec<SharedString> = picker
        .entries()
        .iter()
        .map(|entry| match entry.kind {
            PickerEntryKind::Directory => SharedString::from(format!("[{}/]", entry.name)),
            PickerEntryKind::File => SharedString::from(entry.name.as_str()),
        })
        .collect();
    let total_count = items.len();
    let selected = picker.selected_index();
    window.set_picker_entries(ModelRc::new(VecModel::from(items)));
    window.set_picker_selected_index(selected as i32);
    window.set_picker_truncated(picker.truncated());

    let total_height = (total_count as f32) * PICKER_ROW_STRIDE_PX;
    let min_scroll_y = -(total_height - PICKER_VIEWPORT_HEIGHT_PX).max(0.0);
    let selected_top = (selected as f32) * PICKER_ROW_STRIDE_PX;
    let desired_y = -(selected_top - (PICKER_VIEWPORT_HEIGHT_PX * 0.4)).max(0.0);
    window.set_picker_viewport_y(desired_y.clamp(min_scroll_y, 0.0));
    window.set_picker_open(true);
}

/// Applies a [`HeadlessError`] encountered while initializing or running production setup
/// onto `controller` so the Setup UI surfaces toolchain consent prompts and sanitized
/// failures instead of remaining wedged in `InProgress`.
pub fn apply_production_setup_error(
    controller: &LauncherUiController,
    attempt: AttemptId,
    err: &HeadlessError,
) {
    match err {
        HeadlessError::Setup(SetupServiceError::ToolchainConsentRequired) => {
            controller.with_app(|app| {
                app.set_toolchain_consent(ToolchainConsent::Pending);
                app.mark_setup_unstarted();
                app.set_setup_progress(
                    0,
                    "Toolchain provisioning requires consent before setup can continue.",
                );
            });
        }
        other => {
            let msg = redact_host_paths(&other.to_string());
            if matches!(
                controller.snapshot().setup,
                SetupState::InProgress {
                    attempt: cur,
                    stage: SetupStage::CopyVerification,
                } if cur == attempt
            ) {
                controller.apply_event(AppEvent::Setup(SetupEvent::StageCompleted {
                    attempt,
                    stage: SetupStage::CopyVerification,
                }));
            }
            controller.apply_event(AppEvent::Setup(SetupEvent::Failed {
                attempt,
                failure: SetupFailure::BuildFailed,
            }));
            controller.with_app(|app| {
                app.set_setup_progress(0, msg);
            });
        }
    }
}

/// Converts a Slint `trigger-steam(int)` callback code into [`SteamAction`].
pub const fn steam_action_from_code(code: i32) -> Option<SteamAction> {
    match code {
        0 => Some(SteamAction::AddToSteam),
        1 => Some(SteamAction::RemoveFromSteam),
        2 => Some(SteamAction::RefreshStatus),
        _ => None,
    }
}

/// Converts [`SteamAction`] into its Slint callback integer code (`0..=2`).
pub const fn code_from_steam_action(action: SteamAction) -> i32 {
    match action {
        SteamAction::AddToSteam => 0,
        SteamAction::RemoveFromSteam => 1,
        SteamAction::RefreshStatus => 2,
    }
}

/// Converts a Slint `nav(int)` callback code into [`Nav`].
///
/// Unknown codes return `None` and are safely ignored.
pub const fn nav_from_code(code: i32) -> Option<Nav> {
    match code {
        0 => Some(Nav::Up),
        1 => Some(Nav::Down),
        2 => Some(Nav::Left),
        3 => Some(Nav::Right),
        4 => Some(Nav::Confirm),
        5 => Some(Nav::Back),
        6 => Some(Nav::Menu),
        7 => Some(Nav::PageNext),
        8 => Some(Nav::PagePrev),
        _ => None,
    }
}

/// Converts [`Nav`] into its Slint callback integer code (`0..=8`).
pub const fn code_from_nav(nav: Nav) -> i32 {
    match nav {
        Nav::Up => 0,
        Nav::Down => 1,
        Nav::Left => 2,
        Nav::Right => 3,
        Nav::Confirm => 4,
        Nav::Back => 5,
        Nav::Menu => 6,
        Nav::PageNext => 7,
        Nav::PagePrev => 8,
    }
}

/// Maps a tab index (`0..=4`) to [`LauncherPage`].
pub const fn page_from_index(index: i32) -> Option<LauncherPage> {
    match index {
        0 => Some(LauncherPage::Continue),
        1 => Some(LauncherPage::Setup),
        2 => Some(LauncherPage::Settings),
        3 => Some(LauncherPage::Saves),
        4 => Some(LauncherPage::About),
        _ => None,
    }
}

/// Maps [`LauncherPage`] to its tab index (`0..=4`).
pub const fn index_from_page(page: LauncherPage) -> i32 {
    match page {
        LauncherPage::Continue => 0,
        LauncherPage::Setup => 1,
        LauncherPage::Settings => 2,
        LauncherPage::Saves => 3,
        LauncherPage::About => 4,
    }
}

/// Maps Continue-page focus (`0` = primary Continue, `1` = secondary actions) to its Slint tab index.
const fn index_from_continue_focus(focus: Focus) -> i32 {
    match focus {
        Focus::Continue => 0,
        Focus::Settings | Focus::Apply | Focus::Back => 1,
    }
}

/// Maps Setup-page focus to its Slint focus index (`0..=3`).
const fn index_from_setup_focus(focus: SetupFocus) -> i32 {
    match focus {
        SetupFocus::SelectCopy => 0,
        SetupFocus::ToolchainConsent => 1,
        SetupFocus::PrimaryAction => 2,
        SetupFocus::Back => 3,
    }
}

/// Maps Settings-page focus to its Slint focus index (`0..=5`).
const fn index_from_settings_focus(focus: SettingsFocus) -> i32 {
    match focus {
        SettingsFocus::ResolutionScale => 0,
        SettingsFocus::UpscalingFilter => 1,
        SettingsFocus::FrameCap => 2,
        SettingsFocus::Extras => 3,
        SettingsFocus::Apply => 4,
        SettingsFocus::Back => 5,
    }
}

/// Maps Saves-page focus to its Slint focus index (`0..=4`).
const fn index_from_saves_focus(focus: SavesFocus) -> i32 {
    match focus {
        SavesFocus::Slot(_) => 0,
        SavesFocus::Backup => 1,
        SavesFocus::Restore => 2,
        SavesFocus::Retry => 3,
        SavesFocus::Back => 4,
    }
}

/// Maps About-page focus to its Slint focus index (`0..=1`).
const fn index_from_about_focus(focus: AboutFocus) -> i32 {
    match focus {
        AboutFocus::LicenseDetails => 0,
        AboutFocus::Back => 1,
    }
}

/// Returns the Slint focus index for the active `page_index`, or `-1` if out of range.
const fn current_focus_index(snapshot: &Snapshot, page_index: i32) -> i32 {
    match page_index {
        0 => index_from_continue_focus(snapshot.continue_focus),
        1 => index_from_setup_focus(snapshot.setup_view.focus),
        2 => index_from_settings_focus(snapshot.settings_view.focus),
        3 => index_from_saves_focus(snapshot.saves.focus),
        4 => index_from_about_focus(snapshot.about.focus),
        _ => -1,
    }
}

/// Formats [`SaveSyncStatus`] into the label string expected by Slint bindings.
fn format_sync_status(status: SaveSyncStatus) -> &'static str {
    match status {
        SaveSyncStatus::Synced => "Synced",
        SaveSyncStatus::Syncing => "Syncing",
        SaveSyncStatus::PendingPush => "PendingPush",
        SaveSyncStatus::OfflineDeferred => "OfflineDeferred",
        SaveSyncStatus::HeldElsewhere => "HeldElsewhere",
        SaveSyncStatus::Conflict => "Conflict",
        SaveSyncStatus::Failed(_) => "Failed",
    }
}

/// Formats [`SessionState`] into a display status string for the Continue page.
fn format_session_state(state: SessionState) -> String {
    match state {
        SessionState::Idle => "Idle".to_owned(),
        SessionState::Pulling { .. } => "Pulling".to_owned(),
        SessionState::Launching { .. } => "Launching".to_owned(),
        SessionState::Running { .. } => "Running".to_owned(),
        SessionState::Pushing { .. } => "Pushing".to_owned(),
        SessionState::Failed { error } => format!("Failed ({error:?})"),
    }
}

/// Formats [`ToolchainConsent`] into the label string expected by Slint setup bindings.
const fn format_consent(consent: ToolchainConsent) -> &'static str {
    match consent {
        ToolchainConsent::NotRequired => "NotRequired",
        ToolchainConsent::Pending => "Pending",
        ToolchainConsent::Granted => "Granted",
        ToolchainConsent::Declined => "Declined",
    }
}

/// Formats [`SteamShortcutState`] into the label string expected by Slint About-page bindings.
const fn format_steam_state(state: SteamShortcutState) -> &'static str {
    match state {
        SteamShortcutState::Unknown => "Unknown",
        SteamShortcutState::Unsupported => "Unsupported",
        SteamShortcutState::Absent => "Absent",
        SteamShortcutState::Registered => "Registered",
        SteamShortcutState::Outdated => "Outdated",
        SteamShortcutState::RestartRequired => "RestartRequired",
    }
}

/// Formats [`GraphicsBackend`] into a user-facing platform graphics label.
pub const fn format_graphics_backend(backend: GraphicsBackend) -> &'static str {
    match backend {
        GraphicsBackend::Vulkan => "Vulkan",
        GraphicsBackend::Metal => "Metal",
    }
}

/// Formats [`UpscalerMode`] into a user-facing upscaler label (`U13`).
pub const fn format_upscaler_mode(mode: UpscalerMode) -> &'static str {
    match mode {
        UpscalerMode::Auto => "Auto",
        UpscalerMode::FsrVulkan => "FSR (Vulkan)",
        UpscalerMode::MetalFxSpatial => "MetalFX Spatial",
        UpscalerMode::MetalFxTemporal => "MetalFX Temporal",
    }
}

/// Formats [`UpscalerQuality`] into a user-facing preset label (`U13`).
pub const fn format_upscaler_quality(quality: UpscalerQuality) -> &'static str {
    match quality {
        UpscalerQuality::UltraQuality => "Ultra Quality",
        UpscalerQuality::Quality => "Quality",
        UpscalerQuality::Balanced => "Balanced",
        UpscalerQuality::Performance => "Performance",
    }
}

/// Formats [`FramePacingMode`] into a user-facing frame-pacing label (`U13`).
pub const fn format_frame_pacing(mode: FramePacingMode) -> &'static str {
    match mode {
        FramePacingMode::Auto => "Auto",
        FramePacingMode::LowLatency => "Low Latency",
        FramePacingMode::Smooth => "Smooth",
    }
}

/// Selected built-in cloud save-relay provider displayed on `SavesPage`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UiRelayProvider {
    /// Local saves only (no cloud relay connected).
    #[default]
    LocalOnly,
    /// Google Drive cloud save relay.
    GoogleDrive,
    /// Self-hosted Nextcloud WebDAV save relay.
    Nextcloud,
    /// Dropbox cloud save relay.
    Dropbox,
}

impl UiRelayProvider {
    /// Returns the human-readable provider label rendered in Slint UI badges.
    pub const fn label(self) -> &'static str {
        match self {
            Self::LocalOnly => "Local Only",
            Self::GoogleDrive => "Google Drive",
            Self::Nextcloud => "Nextcloud",
            Self::Dropbox => "Dropbox",
        }
    }

    /// Parses a provider display label (`"Google Drive"`, `"Nextcloud"`, `"Dropbox"`).
    pub fn from_label(label: &str) -> Self {
        match label {
            "Google Drive" => Self::GoogleDrive,
            "Nextcloud" => Self::Nextcloud,
            "Dropbox" => Self::Dropbox,
            _ => Self::LocalOnly,
        }
    }

    /// Advances to the next cloud save relay provider in UI cycle order.
    pub const fn next(self) -> Self {
        match self {
            Self::LocalOnly => Self::GoogleDrive,
            Self::GoogleDrive => Self::Nextcloud,
            Self::Nextcloud => Self::Dropbox,
            Self::Dropbox => Self::LocalOnly,
        }
    }
}

/// Interactive U13 upscaling, frame-pacing, and built-in save-relay intents dispatched from Slint callbacks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiIntent {
    /// Cycles the platform-native upscaler mode among modes supported on the active target.
    CycleUpscalerMode,
    /// Cycles the U13 upscaler quality preset (`UltraQuality -> Quality -> Balanced -> Performance`).
    CycleUpscalerQuality,
    /// Cycles the U13 presentation frame-pacing mode (`Auto -> LowLatency -> Smooth`).
    CycleFramePacing,
    /// Adjusts U13 upscaler sharpening strength by a signed delta, clamped to `0..=100`.
    AdjustUpscalerSharpness(i32),
    /// Cycles controller button prompt display mode (`Auto -> Nintendo -> Xbox -> PlayStation`).
    CycleButtonPrompts,
    /// Cycles stereoscopic 3D SBS presentation mode (`Off -> Auto -> FullSbs -> HalfSbs`).
    CycleStereoMode,
    /// Toggles automatic 2D/3D SBS game video asset swapping (`true <-> false`).
    ToggleSbsVideoSwap,
    /// Cycles the Built-In Save Relay provider on `SavesPage`.
    CycleRelayProvider,
    /// Initiates connection or OAuth sign-in for the selected Built-In Save Relay provider.
    ConnectRelayProvider,
    /// Signs out of the active Built-In Save Relay account and reverts to Local Only.
    DisconnectRelay,
}

/// Returns the next [`UpscalerMode`] supported on `target`, wrapping back to [`UpscalerMode::Auto`].
pub fn next_upscaler_mode(current: UpscalerMode, target: Option<TargetProfile>) -> UpscalerMode {
    let mut modes = vec![UpscalerMode::Auto];
    match target {
        Some(profile) => {
            for cap in profile.supported_upscalers() {
                modes.push(match cap {
                    UpscalerCapability::FsrVulkan => UpscalerMode::FsrVulkan,
                    UpscalerCapability::MetalFxSpatial => UpscalerMode::MetalFxSpatial,
                    UpscalerCapability::MetalFxTemporal => UpscalerMode::MetalFxTemporal,
                });
            }
        }
        None => {
            modes.extend_from_slice(&[
                UpscalerMode::FsrVulkan,
                UpscalerMode::MetalFxSpatial,
                UpscalerMode::MetalFxTemporal,
            ]);
        }
    }
    match modes.iter().position(|&mode| mode == current) {
        Some(idx) => modes[(idx + 1) % modes.len()],
        None => UpscalerMode::Auto,
    }
}

/// Returns the next [`UpscalerQuality`] preset in cycle order (`U13`).
pub const fn next_upscaler_quality(current: UpscalerQuality) -> UpscalerQuality {
    match current {
        UpscalerQuality::UltraQuality => UpscalerQuality::Quality,
        UpscalerQuality::Quality => UpscalerQuality::Balanced,
        UpscalerQuality::Balanced => UpscalerQuality::Performance,
        UpscalerQuality::Performance => UpscalerQuality::UltraQuality,
    }
}

/// Returns the next [`FramePacingMode`] in cycle order (`U13`).
pub const fn next_frame_pacing(current: FramePacingMode) -> FramePacingMode {
    match current {
        FramePacingMode::Auto => FramePacingMode::LowLatency,
        FramePacingMode::LowLatency => FramePacingMode::Smooth,
        FramePacingMode::Smooth => FramePacingMode::Auto,
    }
}

/// Adjusts upscaler sharpening strength by `delta`, clamping cleanly to `0..=100` (`U13`).
pub fn adjust_upscaler_sharpness(current: u8, delta: i32) -> u8 {
    i32::from(current)
        .saturating_add(delta)
        .clamp(0, i32::from(MAX_UPSCALER_SHARPNESS)) as u8
}

/// Applies one U13 [`UiIntent`] to the open Settings draft on `app`, returning `true` if updated.
fn apply_ui_intent_on_app(app: &mut App, intent: UiIntent) -> bool {
    let snapshot = app.snapshot();
    let Some(current) = snapshot.draft_settings else {
        return false;
    };
    if intent == UiIntent::CycleButtonPrompts {
        return app.set_draft_settings(
            current.with_button_prompts(current.button_prompts().cycle_next()),
        );
    }
    if intent == UiIntent::CycleStereoMode {
        return app
            .set_draft_settings(current.with_stereo_mode(current.stereo_mode().cycle_next()));
    }
    if intent == UiIntent::ToggleSbsVideoSwap {
        return app.set_draft_settings(current.with_sbs_video_swap(!current.sbs_video_swap()));
    }
    let target = target_profile_from_snapshot(&snapshot);
    let cfg = current.upscaling_config();
    let (mode, quality, sharpness, frame_pacing) = match intent {
        UiIntent::CycleUpscalerMode => (
            next_upscaler_mode(cfg.mode(), target),
            cfg.quality(),
            cfg.sharpness(),
            cfg.frame_pacing(),
        ),
        UiIntent::CycleUpscalerQuality => (
            cfg.mode(),
            next_upscaler_quality(cfg.quality()),
            cfg.sharpness(),
            cfg.frame_pacing(),
        ),
        UiIntent::CycleFramePacing => (
            cfg.mode(),
            cfg.quality(),
            cfg.sharpness(),
            next_frame_pacing(cfg.frame_pacing()),
        ),
        UiIntent::AdjustUpscalerSharpness(delta) => (
            cfg.mode(),
            cfg.quality(),
            adjust_upscaler_sharpness(cfg.sharpness(), delta),
            cfg.frame_pacing(),
        ),
        UiIntent::CycleButtonPrompts
        | UiIntent::CycleStereoMode
        | UiIntent::ToggleSbsVideoSwap
        | UiIntent::CycleRelayProvider
        | UiIntent::ConnectRelayProvider
        | UiIntent::DisconnectRelay => return false,
    };
    let Ok(updated_cfg) = UpscalingConfig::new(mode, quality, sharpness, frame_pacing) else {
        return false;
    };
    app.set_draft_settings(current.with_upscaling_config(updated_cfg))
}

/// Returns the platform-native upscaler labels supported by `target` (`U13`).
pub fn supported_upscaler_labels(target: TargetProfile) -> Vec<&'static str> {
    target
        .supported_upscalers()
        .iter()
        .map(|cap| match cap {
            UpscalerCapability::FsrVulkan => "FSR (Vulkan)",
            UpscalerCapability::MetalFxSpatial => "MetalFX Spatial",
            UpscalerCapability::MetalFxTemporal => "MetalFX Temporal",
        })
        .collect()
}

/// Projects a concise, platform-aware U13 upscaling summary from [`Snapshot`] for `target`.
pub fn format_upscaling_summary(snapshot: &Snapshot, target: Option<TargetProfile>) -> String {
    let summary = snapshot.upscaling_snapshot(target);
    let backend_prefix = match summary.graphics_backend {
        Some(backend) => format!("{} / ", format_graphics_backend(backend)),
        None => String::new(),
    };
    if summary.mode == UpscalerMode::Auto {
        format!(
            "{}{} (Pacing: {})",
            backend_prefix, summary.mode_label, summary.frame_pacing_label
        )
    } else if !summary.compatible_with_target {
        format!(
            "{}{} [Unsupported on target]",
            backend_prefix, summary.mode_label
        )
    } else {
        format!(
            "{}{} - {} (Sharpness {}%, Pacing: {})",
            backend_prefix,
            summary.mode_label,
            summary.quality_label,
            summary.sharpness,
            summary.frame_pacing_label
        )
    }
}

/// Derives the [`TargetProfile`] projected into `snapshot.about.platform`, falling back to
/// [`TargetProfile::current_host`] when the platform summary is empty or unrecognized.
fn target_profile_from_snapshot(snapshot: &Snapshot) -> Option<TargetProfile> {
    let platform_str = snapshot.about.platform.as_str();
    let platform = if platform_str.starts_with("Linux") {
        Some(TargetPlatform::Linux)
    } else if platform_str.starts_with("Windows") {
        Some(TargetPlatform::Windows)
    } else if platform_str.starts_with("MacOS") {
        Some(TargetPlatform::MacOS)
    } else if platform_str.starts_with("Android") {
        Some(TargetPlatform::Android)
    } else {
        None
    };
    let arch = if platform_str.contains("X86_64") {
        Some(Architecture::X86_64)
    } else if platform_str.contains("Aarch64") {
        Some(Architecture::Aarch64)
    } else {
        None
    };
    if let (Some(arch), Some(platform)) = (arch, platform) {
        if let Ok(profile) = TargetProfile::new(arch, platform) {
            return Some(profile);
        }
    }
    TargetProfile::current_host()
}

/// Projects one [`Snapshot`] onto all properties of [`MainWindow`].
pub fn sync_snapshot_to_window(window: &MainWindow, snapshot: &Snapshot) {
    window.set_fullscreen(snapshot.launch_mode == LaunchMode::GameMode);
    window.set_active_page(index_from_page(snapshot.page));
    window.set_generation_verified(snapshot.generation_verified);

    // Continue card
    let card = &snapshot.continue_card;
    window.set_continue_focus(index_from_continue_focus(snapshot.continue_focus));
    window.set_continue_has_save(card.has_save);
    window.set_continue_save_name(card.save_name.as_deref().unwrap_or("").into());
    window.set_continue_progress_summary(card.progress_summary.as_deref().unwrap_or("").into());
    window.set_continue_last_device(card.last_device.as_deref().unwrap_or("").into());
    window.set_continue_updated_at(card.updated_at_utc.as_deref().unwrap_or("").into());
    let mtime_text = card
        .file_mtime_unix_secs
        .map_or_else(|| "None".to_owned(), |s| s.to_string());
    window.set_continue_file_mtime(mtime_text.into());
    window.set_continue_sync_status(format_sync_status(card.sync_status).into());
    window.set_continue_can_continue(card.can_continue);
    window.set_continue_primary_label(card.primary_label.into());
    window.set_session_status(format_session_state(snapshot.session).into());

    // Setup page
    let setup = &snapshot.setup_view;
    window.set_setup_stage_label(setup.stage_label.into());
    window.set_setup_progress_per_mille(i32::from(setup.progress_per_mille));
    window.set_setup_status_message(setup.status_message.as_str().into());
    window.set_setup_has_refusal(setup.refusal_message.is_some());
    window.set_setup_refusal_message(setup.refusal_message.unwrap_or("").into());
    window.set_setup_toolchain_consent(format_consent(setup.toolchain_consent).into());
    window.set_setup_show_consent(setup.toolchain_consent != ToolchainConsent::NotRequired);
    window.set_setup_is_ready(matches!(snapshot.setup, SetupState::Ready { .. }));
    window.set_setup_focus(index_from_setup_focus(setup.focus));

    // Settings page (provisional R10 + U13 upscaling & frame-pacing projection)
    let settings = &snapshot.settings_view;
    let target = target_profile_from_snapshot(snapshot);
    let upscaling = snapshot.upscaling_snapshot(target);
    let upscaling_summary = format_upscaling_summary(snapshot, target);
    let graphics_backend = upscaling
        .graphics_backend
        .map_or("Vulkan", format_graphics_backend);
    window.set_settings_focus(index_from_settings_focus(settings.focus));
    window.set_settings_resolution_scale(i32::from(settings.resolution_scale));
    window.set_settings_upscaling_filter(i32::from(settings.upscaling_filter));
    window.set_settings_hos_fps_cap(settings.hos_fps_cap as i32);
    window.set_settings_extras_enabled(settings.extras_enabled);
    window.set_settings_dirty(settings.dirty);
    window.set_settings_upscaling_summary(upscaling_summary.into());
    window.set_settings_upscaler_mode(format_upscaler_mode(upscaling.mode).into());
    window.set_settings_upscaler_quality(format_upscaler_quality(upscaling.quality).into());
    window.set_settings_upscaler_sharpness(i32::from(upscaling.sharpness));
    window.set_settings_frame_pacing(format_frame_pacing(upscaling.frame_pacing).into());
    window.set_settings_graphics_backend(graphics_backend.into());
    window.set_settings_button_prompts(settings.button_prompts_label.into());
    window.set_settings_stereo_mode(settings.stereo_mode_label.into());
    window.set_settings_sbs_video_swap(settings.sbs_video_swap);

    // Saves / conflict page
    let saves = &snapshot.saves;
    window.set_saves_sync_status(format_sync_status(saves.sync_status).into());
    window.set_saves_is_conflict(saves.sync_status == SaveSyncStatus::Conflict);
    window.set_saves_is_held(saves.sync_status == SaveSyncStatus::HeldElsewhere);
    window.set_saves_can_retry(saves.sync_status.is_retryable());
    window.set_saves_slot_count(saves.slot_count as i32);
    window.set_saves_backup_count(saves.backup_count as i32);
    window.set_saves_selected_slot(saves.selected_slot.map_or(-1, |i| i as i32));
    window.set_saves_selected_backup(saves.selected_backup.map_or(-1, |i| i as i32));
    window.set_saves_pending_restore(saves.pending_restore_confirm.is_some());
    window.set_saves_focus(index_from_saves_focus(saves.focus));

    // About page
    let about = &snapshot.about;
    let license = LicenseInfo::gpl_v3_default();
    window.set_about_app_version(about.app_version.as_str().into());
    window.set_about_copy_tuple(about.copy_tuple.as_str().into());
    window.set_about_platform(about.platform.as_str().into());
    window.set_about_license_spdx(license.spdx_id.into());
    window.set_about_license_summary(license.summary.into());
    window.set_about_license_expanded(about.license_expanded);
    window.set_about_focus(index_from_about_focus(about.focus));

    // Steam integration status
    window.set_steam_state(format_steam_state(snapshot.steam.state).into());
    window.set_steam_artwork_complete(snapshot.steam.artwork_complete);
    window.set_steam_restart_required(snapshot.steam.restart_required);
}

/// Moves focus on `page_index` via [`Nav::Down`] until `target_focus` is reached and confirms it.
///
/// Returns `None` if `app` is on a different page or `target_focus` cannot be reached within the page step budget.
fn activate_target_on_app(app: &mut App, page_index: i32, target_focus: i32) -> Option<AppEffect> {
    let snap = app.snapshot();
    if index_from_page(snap.page) != page_index {
        return None;
    }
    if page_index == 1 && target_focus == 3 && snap.generation_verified {
        return app.press(Nav::Back);
    }
    let max_steps = match page_index {
        0 => 2,
        1 => 4,
        2 => 6,
        3 => snap.saves.slot_count.saturating_add(5).min(64),
        4 => 2,
        _ => return None,
    };
    for _ in 0..max_steps {
        if current_focus_index(&app.snapshot(), page_index) == target_focus {
            return app.press(Nav::Confirm);
        }
        let _ = app.press(Nav::Down);
    }
    if current_focus_index(&app.snapshot(), page_index) == target_focus {
        app.press(Nav::Confirm)
    } else {
        None
    }
}

type EffectHandler = Box<dyn FnMut(AppEffect)>;
type NavInterceptor = Box<dyn FnMut(Nav) -> bool>;
type RelayHandler = Box<dyn FnMut(UiIntent, UiRelayProvider)>;

struct UiRelayState {
    provider: UiRelayProvider,
    connected_provider: Option<UiRelayProvider>,
    status: String,
}

impl Default for UiRelayState {
    fn default() -> Self {
        Self {
            provider: UiRelayProvider::LocalOnly,
            connected_provider: None,
            status: "Not connected (local saves only)".to_owned(),
        }
    }
}

fn sync_relay_state_to_window(window: &MainWindow, state: &UiRelayState) {
    window.set_saves_relay_provider(state.provider.label().into());
    window.set_saves_relay_status(state.status.as_str().into());
    window.set_saves_relay_connected(state.connected_provider == Some(state.provider));
}

struct ControllerCore {
    app: RefCell<App>,
    pending_effects: RefCell<VecDeque<AppEffect>>,
    draining: Cell<bool>,
    on_effect: RefCell<Option<EffectHandler>>,
    nav_interceptor: RefCell<Option<NavInterceptor>>,
    relay_state: RefCell<UiRelayState>,
    on_relay_intent: RefCell<Option<RelayHandler>>,
}

struct DrainGuard<'a> {
    core: &'a ControllerCore,
    handler: Option<EffectHandler>,
}

impl Drop for DrainGuard<'_> {
    /// Restores the effect handler and clears the re-entrancy `draining` flag even on early return or panic.
    fn drop(&mut self) {
        *self.core.on_effect.borrow_mut() = self.handler.take();
        self.core.draining.set(false);
    }
}

impl ControllerCore {
    /// Runs the installed modal `Nav` interceptor (if any), returning `true` when consumed.
    fn intercept_nav(&self, nav: Nav) -> bool {
        let mut interceptor = self.nav_interceptor.borrow_mut().take();
        let intercepted = interceptor.as_mut().is_some_and(|cb| cb(nav));
        let mut slot = self.nav_interceptor.borrow_mut();
        if slot.is_none() {
            *slot = interceptor;
        }
        intercepted
    }

    /// Enqueues an optional effect and flushes the queue FIFO while guarding against re-entrant handler calls.
    fn enqueue_and_flush(&self, effect: Option<AppEffect>) {
        if let Some(effect) = effect {
            self.pending_effects.borrow_mut().push_back(effect);
        }
        if self.draining.get() {
            return;
        }
        self.draining.set(true);
        // Take the handler out of the RefCell so callbacks can re-entrantly enqueue effects without borrow panics.
        let handler = self.on_effect.borrow_mut().take();
        let mut guard = DrainGuard {
            core: self,
            handler,
        };
        if let Some(cb) = guard.handler.as_mut() {
            loop {
                let next = self.pending_effects.borrow_mut().pop_front();
                let Some(effect) = next else {
                    break;
                };
                cb(effect);
            }
        }
    }

    /// Applies one built-in save-relay [`UiIntent`], syncs `SavesPage` relay properties onto
    /// `window`, and notifies any installed relay handler.
    fn apply_relay_intent(&self, window: Option<&MainWindow>, intent: UiIntent) -> bool {
        let selected_provider = {
            let mut state = self.relay_state.borrow_mut();
            match intent {
                UiIntent::CycleRelayProvider => {
                    state.provider = state.provider.next();
                    state.status = if state.connected_provider == Some(state.provider) {
                        format!("Connected ({})", state.provider.label())
                    } else if state.provider == UiRelayProvider::LocalOnly {
                        "Not connected (local saves only)".to_owned()
                    } else {
                        format!(
                            "Selected {} — press Connect / Sign In",
                            state.provider.label()
                        )
                    };
                }
                UiIntent::ConnectRelayProvider => {
                    if state.provider == UiRelayProvider::LocalOnly {
                        state.status =
                            "Choose Google Drive, Nextcloud, or Dropbox first.".to_owned();
                    } else {
                        state.status = format!("Connecting to {}...", state.provider.label());
                    }
                }
                UiIntent::DisconnectRelay => {
                    state.connected_provider = None;
                    state.provider = UiRelayProvider::LocalOnly;
                    state.status = "Signed out (local saves only)".to_owned();
                }
                _ => return false,
            }
            if let Some(win) = window {
                sync_relay_state_to_window(win, &state);
            }
            state.provider
        };
        let mut handler = self.on_relay_intent.borrow_mut().take();
        if let Some(cb) = handler.as_mut() {
            cb(intent, selected_provider);
        }
        let mut slot = self.on_relay_intent.borrow_mut();
        if slot.is_none() {
            *slot = handler;
        }
        true
    }
}

/// Owns a bound [`MainWindow`] and [`App`], synchronizing every [`Nav`] and
/// [`AppEvent`] state transition back into Slint properties.
pub struct LauncherUiController {
    window: MainWindow,
    core: Rc<ControllerCore>,
}

impl LauncherUiController {
    /// Binds `window` callbacks (`nav`, `select-page`, `activate-target`, `trigger-steam`, and
    /// U13 upscaling/frame-pacing callbacks) to `app` and syncs the initial [`Snapshot`].
    pub fn bind<F>(window: MainWindow, app: App, on_effect: F) -> Self
    where
        F: FnMut(AppEffect) + 'static,
    {
        let core = Rc::new(ControllerCore {
            app: RefCell::new(app),
            pending_effects: RefCell::new(VecDeque::new()),
            draining: Cell::new(false),
            on_effect: RefCell::new(Some(Box::new(on_effect))),
            nav_interceptor: RefCell::new(None),
            relay_state: RefCell::new(UiRelayState::default()),
            on_relay_intent: RefCell::new(None),
        });

        sync_snapshot_to_window(&window, &core.app.borrow().snapshot());
        sync_relay_state_to_window(&window, &core.relay_state.borrow());

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_nav(move |code| {
                let Some(nav) = nav_from_code(code) else {
                    return;
                };
                if core.intercept_nav(nav) {
                    return;
                }
                let (effect, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let effect = app.press(nav);
                    (effect, app.snapshot())
                };
                if let Some(win) = weak.upgrade() {
                    sync_snapshot_to_window(&win, &snapshot);
                }
                core.enqueue_and_flush(effect);
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_select_page(move |index| {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let Some(page) = page_from_index(index) else {
                    return;
                };
                let snapshot = {
                    let mut app = core.app.borrow_mut();
                    app.select_page(page).then(|| app.snapshot())
                };
                if let Some(snapshot) = snapshot {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_activate_target(move |page_index, target_focus| {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (effect, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let effect = activate_target_on_app(&mut app, page_index, target_focus);
                    (effect, app.snapshot())
                };
                if let Some(win) = weak.upgrade() {
                    sync_snapshot_to_window(&win, &snapshot);
                }
                core.enqueue_and_flush(effect);
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_trigger_steam(move |code| {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let Some(action) = steam_action_from_code(code) else {
                    return;
                };
                let effect = core.app.borrow().trigger_steam(action);
                core.enqueue_and_flush(Some(effect));
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_cycle_button_prompts(move || {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated = apply_ui_intent_on_app(&mut app, UiIntent::CycleButtonPrompts);
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_cycle_stereo_mode(move || {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated = apply_ui_intent_on_app(&mut app, UiIntent::CycleStereoMode);
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_toggle_sbs_video_swap(move || {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated = apply_ui_intent_on_app(&mut app, UiIntent::ToggleSbsVideoSwap);
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_cycle_upscaler_mode(move || {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated = apply_ui_intent_on_app(&mut app, UiIntent::CycleUpscalerMode);
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_cycle_upscaler_quality(move || {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated = apply_ui_intent_on_app(&mut app, UiIntent::CycleUpscalerQuality);
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_cycle_frame_pacing(move || {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated = apply_ui_intent_on_app(&mut app, UiIntent::CycleFramePacing);
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_adjust_upscaler_sharpness(move |delta| {
                if weak.upgrade().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let (updated, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let updated =
                        apply_ui_intent_on_app(&mut app, UiIntent::AdjustUpscalerSharpness(delta));
                    (updated, app.snapshot())
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_cycle_relay_provider(move || {
                let win = weak.upgrade();
                if win.as_ref().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let _ = core.apply_relay_intent(win.as_ref(), UiIntent::CycleRelayProvider);
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_connect_relay_provider(move || {
                let win = weak.upgrade();
                if win.as_ref().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let _ = core.apply_relay_intent(win.as_ref(), UiIntent::ConnectRelayProvider);
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_disconnect_relay(move || {
                let win = weak.upgrade();
                if win.as_ref().is_some_and(|w| w.get_picker_open()) {
                    return;
                }
                let _ = core.apply_relay_intent(win.as_ref(), UiIntent::DisconnectRelay);
            });
        }

        Self { window, core }
    }

    /// Installs an optional `Nav` interceptor (e.g. for an open `FilePicker` overlay).
    pub fn set_nav_interceptor<F>(&self, interceptor: F)
    where
        F: FnMut(Nav) -> bool + 'static,
    {
        *self.core.nav_interceptor.borrow_mut() = Some(Box::new(interceptor));
    }

    /// Installs a host callback notified when Built-In Save Relay buttons are activated on `SavesPage`.
    pub fn set_relay_handler<F>(&self, handler: F)
    where
        F: FnMut(UiIntent, UiRelayProvider) + 'static,
    {
        *self.core.on_relay_intent.borrow_mut() = Some(Box::new(handler));
    }

    /// Updates the Built-In Save Relay provider, connection flag, and redacted status text on `SavesPage`.
    pub fn set_relay_state(
        &self,
        provider: UiRelayProvider,
        connected: bool,
        status: impl Into<String>,
    ) {
        let mut state = self.core.relay_state.borrow_mut();
        state.provider = provider;
        state.connected_provider = connected.then_some(provider);
        state.status = redact_host_paths(&status.into());
        sync_relay_state_to_window(&self.window, &state);
    }

    /// Returns a reference to the bound Slint [`MainWindow`].
    pub fn window(&self) -> &MainWindow {
        &self.window
    }

    /// Dispatches one [`Nav`] event into [`App`], re-syncs [`MainWindow`], and forwards any effect.
    pub fn dispatch_nav(&self, nav: Nav) -> Option<AppEffect> {
        if self.core.intercept_nav(nav) {
            return None;
        }
        let (effect, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let effect = app.press(nav);
            (effect, app.snapshot())
        };
        sync_snapshot_to_window(&self.window, &snapshot);
        self.core.enqueue_and_flush(effect);
        effect
    }

    /// Dispatches one U13 or Built-In Save Relay [`UiIntent`] and re-syncs [`MainWindow`].
    ///
    /// Returns `true` when the intent updated UI or Settings draft state.
    pub fn dispatch_intent(&self, intent: UiIntent) -> bool {
        if self.window.get_picker_open() {
            return false;
        }
        if matches!(
            intent,
            UiIntent::CycleRelayProvider
                | UiIntent::ConnectRelayProvider
                | UiIntent::DisconnectRelay
        ) {
            return self.core.apply_relay_intent(Some(&self.window), intent);
        }
        let (updated, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let updated = apply_ui_intent_on_app(&mut app, intent);
            (updated, app.snapshot())
        };
        if updated {
            sync_snapshot_to_window(&self.window, &snapshot);
        }
        updated
    }

    /// Applies one [`AppEvent`] completion, re-syncs [`MainWindow`], and forwards any follow-up effect.
    pub fn apply_event(&self, event: AppEvent) -> Option<AppEffect> {
        let (effect, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let effect = app.apply(event);
            (effect, app.snapshot())
        };
        sync_snapshot_to_window(&self.window, &snapshot);
        self.core.enqueue_and_flush(effect);
        effect
    }

    /// Runs a closure with mutable access to [`App`] and re-syncs [`MainWindow`].
    pub fn with_app<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        let (out, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let out = f(&mut app);
            (out, app.snapshot())
        };
        sync_snapshot_to_window(&self.window, &snapshot);
        out
    }

    /// Returns a fresh [`Snapshot`] of the underlying [`App`].
    pub fn snapshot(&self) -> Snapshot {
        self.core.app.borrow().snapshot()
    }

    /// Forces a projection of the current [`Snapshot`] onto [`MainWindow`].
    pub fn sync(&self) {
        let snapshot = self.core.app.borrow().snapshot();
        sync_snapshot_to_window(&self.window, &snapshot);
    }
}

/// Applies a completed background session batch directly to [`App`] and projects the final
/// [`Snapshot`] onto [`MainWindow`] without re-dispatching intermediate [`AppEffect`]s
/// (preventing duplicate post-exit `SessionEffect::Push` workers).
pub fn apply_completed_session_batch(
    controller: &LauncherUiController,
    events: impl IntoIterator<Item = oot_contracts::continue_session::Event>,
    sync_status: oot_contracts::SaveSyncStatus,
    mtime: Option<u64>,
    slots: Vec<oot_contracts::SaveSlotSummary>,
    backups: Vec<oot_contracts::SaveBackupSummary>,
) {
    controller.with_app(|app| {
        for ev in events {
            let _ = app.apply(AppEvent::Session(ev));
        }
        let _ = app.apply(AppEvent::SyncStatus(sync_status));
        let _ = app.apply(AppEvent::SaveMtime(mtime));
        app.set_saves_slots_and_backups(slots, backups);
    });
}
