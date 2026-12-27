// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust mobile UI shell entrypoint layer for Android (`NativeActivity`), including
//! the ACNH-style thin installer flow for pulling game payloads and syncing saves from
//! Google Drive, Nextcloud, Dropbox, local prepared folders, or SAF NUP copies.
//!
//! This module carries zero external crate dependencies so `oot-launcher-ui` compiles
//! cleanly across Linux, Windows, macOS, and Android targets while bridging mobile
//! lifecycle, touch, and gamepad events onto `oot-launcher`'s page and session model.
//!
//! ## Physical Device Gate (`M18`)
//! Unit tests verify touch hit-testing, safe-area inset filtering, gamepad navigation,
//! thin-installer cloud provider selection and resume, background pause/resume, and
//! low-memory handling deterministically on host CI. Physical Android (`M18`,
//! `android-activity` + SAF picker) surface integration remains gated on physical hardware.

/// Target mobile UI host shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobilePlatform {
    /// Android `NativeActivity` / `android-activity` shell (`M18`).
    AndroidNativeActivity,
}

impl MobilePlatform {
    /// Returns a human-readable label for diagnostics and status banners.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::AndroidNativeActivity => "Android NativeActivity",
        }
    }
}

/// Supported cloud providers for Android thin-installer game delivery and save sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobileCloudProvider {
    /// Google Drive cloud relay.
    GoogleDrive,
    /// Self-hosted Nextcloud WebDAV cloud relay.
    Nextcloud,
    /// Dropbox cloud relay.
    Dropbox,
}

impl MobileCloudProvider {
    /// All supported cloud providers in UI display order.
    pub const fn label(self) -> &'static str {
        match self {
            Self::GoogleDrive => "Google Drive",
            Self::Nextcloud => "Nextcloud",
            Self::Dropbox => "Dropbox",
        }
    }

    /// All supported cloud providers in UI display order.
    pub const ALL: [Self; 3] = [Self::GoogleDrive, Self::Nextcloud, Self::Dropbox];

    /// Returns the stable lowercase configuration slug matching `save-relay`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::GoogleDrive => "gdrive",
            Self::Nextcloud => "nextcloud",
            Self::Dropbox => "dropbox",
        }
    }

    /// Advances to the next cloud provider in display order.
    pub const fn next(self) -> Self {
        match self {
            Self::GoogleDrive => Self::Nextcloud,
            Self::Nextcloud => Self::Dropbox,
            Self::Dropbox => Self::GoogleDrive,
        }
    }
}

/// Delivery source chosen in the Android thin installer to populate app-private game storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobileInstallSource {
    /// Pull pre-built game payload and cloud saves from a `save-relay` cloud provider.
    CloudRelay(MobileCloudProvider),
    /// Import an already-prepared game payload folder from local storage.
    LocalPreparedFolder,
    /// Select and verify an owner NUP copy through Android Storage Access Framework (SAF).
    SafNupCopy,
}

impl MobileInstallSource {
    /// All selectable thin-installer sources in focus/touch band order.
    pub const ALL: [Self; 5] = [
        Self::CloudRelay(MobileCloudProvider::GoogleDrive),
        Self::CloudRelay(MobileCloudProvider::Nextcloud),
        Self::CloudRelay(MobileCloudProvider::Dropbox),
        Self::LocalPreparedFolder,
        Self::SafNupCopy,
    ];

    /// Returns a human-readable source label for Android tablet/foldable UI lists.
    pub const fn label(self) -> &'static str {
        match self {
            Self::CloudRelay(provider) => provider.label(),
            Self::LocalPreparedFolder => "Local Prepared Folder",
            Self::SafNupCopy => "Select Game Copy (SAF)",
        }
    }

    /// Returns the cloud provider when this source uses [`Self::CloudRelay`].
    pub const fn cloud_provider(self) -> Option<MobileCloudProvider> {
        match self {
            Self::CloudRelay(provider) => Some(provider),
            Self::LocalPreparedFolder | Self::SafNupCopy => None,
        }
    }

    /// Resolves a focus/touch index (`0..5`) into its [`MobileInstallSource`].
    pub const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::CloudRelay(MobileCloudProvider::GoogleDrive),
            1 => Self::CloudRelay(MobileCloudProvider::Nextcloud),
            2 => Self::CloudRelay(MobileCloudProvider::Dropbox),
            3 => Self::LocalPreparedFolder,
            _ => Self::SafNupCopy,
        }
    }

    /// Returns the focus/touch index (`0..5`) of this source on [`MobileScreen::ThinInstall`].
    pub const fn index(self) -> usize {
        match self {
            Self::CloudRelay(MobileCloudProvider::GoogleDrive) => 0,
            Self::CloudRelay(MobileCloudProvider::Nextcloud) => 1,
            Self::CloudRelay(MobileCloudProvider::Dropbox) => 2,
            Self::LocalPreparedFolder => 3,
            Self::SafNupCopy => 4,
        }
    }
}

/// State machine for the ACNH-style Android thin installer flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinInstallerState {
    /// No verified game payload is installed in app-private storage yet.
    Uninstalled,
    /// User is choosing a cloud provider or local/SAF install source.
    SelectingSource,
    /// Authenticating with the chosen cloud relay provider.
    Authenticating(MobileCloudProvider),
    /// Pulling or importing the game payload into app-private storage (`0..=1000` per mille).
    DownloadingGame {
        /// Active cloud provider when pulling over cloud relay (`None` for local/SAF sources).
        provider: Option<MobileCloudProvider>,
        /// Download/import progress in per-mille units (`0..=1000`).
        progress_per_mille: u16,
        /// Whether this transfer resumed from a previously interrupted partial download.
        resumed: bool,
    },
    /// Pulling initial cloud saves after the game payload finished installing.
    SyncingSaves(MobileCloudProvider),
    /// Game payload and initial saves are verified in app-private storage and ready to play.
    ReadyToPlay,
}

impl ThinInstallerState {
    /// Returns `true` when the thin installer has finished and the game is ready to launch.
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::ReadyToPlay)
    }

    /// Returns download progress in per-mille units (`0..=1000`).
    pub const fn progress_per_mille(self) -> u16 {
        match self {
            Self::DownloadingGame {
                progress_per_mille, ..
            } => progress_per_mille,
            Self::SyncingSaves(_) | Self::ReadyToPlay => 1000,
            Self::Uninstalled | Self::SelectingSource | Self::Authenticating(_) => 0,
        }
    }
}

/// Top-level launcher screen mirrored by the mobile shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileScreen {
    /// Primary Continue / Launch screen.
    Continue,
    /// Launcher and graphics settings screen.
    Settings,
    /// Save sync and backup management screen.
    Saves,
    /// Initial copy/build setup screen.
    Setup,
    /// Version and licensing notices screen.
    About,
    /// ACNH-style thin installer screen for cloud/local/SAF game delivery on Android.
    ThinInstall,
}

impl MobileScreen {
    /// Advances to the next top-level launcher screen.
    pub const fn next(self) -> Self {
        match self {
            Self::Continue => Self::Settings,
            Self::Settings => Self::Saves,
            Self::Saves => Self::Setup,
            Self::Setup => Self::About,
            Self::About => Self::Continue,
            Self::ThinInstall => Self::Continue,
        }
    }

    /// Moves to the previous top-level launcher screen.
    pub const fn prev(self) -> Self {
        match self {
            Self::Continue => Self::About,
            Self::Settings => Self::Continue,
            Self::Saves => Self::Settings,
            Self::Setup => Self::Saves,
            Self::About => Self::Setup,
            Self::ThinInstall => Self::About,
        }
    }
}

/// Controller family paired with an Android phone, foldable, or tablet (`M18`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MobilePadKind {
    /// Unrecognized or generic Bluetooth/USB gamepad (`A/B/X/Y` positional prompts).
    #[default]
    Generic,
    /// Xbox Wireless Controller (`A/B/X/Y`).
    Xbox,
    /// PlayStation DualSense (PS5) or DualShock 4 (`Cross/Circle/Square/Triangle` positional prompts).
    PlayStation,
    /// Nintendo Switch Pro Controller or Joy-Con (`B/A/Y/X`).
    Switch,
    /// Steam Deck / Valve controller (`A/B/X/Y`).
    SteamDeck,
}

impl MobilePadKind {
    /// Canonical lowercase C-ABI token (`"switch"`, `"xbox"`, `"playstation"`, `"deck"`, `"generic"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::SteamDeck => "deck",
            Self::Generic => "generic",
        }
    }

    /// Classifies an Android `InputDevice` from `(vendor_id, product_id, name)`.
    pub fn detect(vendor: Option<u16>, product: Option<u16>, name: &str) -> Self {
        let n = name.to_ascii_lowercase();
        match (vendor, product) {
            (Some(0x28de), Some(0x1205)) => return Self::SteamDeck,
            (Some(0x057e), _) => return Self::Switch,
            (Some(0x045e), _) => return Self::Xbox,
            (Some(0x054c), _) => return Self::PlayStation,
            (
                Some(0x2dc8),
                Some(0x6001 | 0x6002 | 0x6006 | 0x6007 | 0x6101 | 0x6102 | 0x9006 | 0x9012),
            ) => return Self::Switch,
            (Some(0x2dc8), Some(0x2000)) => return Self::Xbox,
            _ => {}
        }
        if n.contains("nintendo") || n.contains("pro controller") || n.contains("joy-con") {
            Self::Switch
        } else if n.contains("xbox") {
            Self::Xbox
        } else if n.contains("dualsense")
            || n.contains("dualshock")
            || n.contains("playstation")
            || n.contains("ps5")
        {
            Self::PlayStation
        } else {
            Self::Generic
        }
    }

    /// Positional button prompt bar adapted to the active Android controller (`Xbox A == PS5 Cross (X)`).
    pub const fn prompt_hint(self) -> &'static str {
        match self {
            Self::PlayStation => {
                "L1/R1: Pages • Options: Settings • Cross (X): Confirm • Circle (O): Back"
            }
            Self::Switch => "L/R: Pages • +: Settings • B (South): Confirm • A (East): Back",
            Self::SteamDeck => "L1/R1: Pages • Menu: Settings • A: Confirm • B: Back",
            Self::Xbox | Self::Generic => "LB/RB: Pages • Start: Settings • A: Confirm • B: Back",
        }
    }
}

/// Controller button inputs emitted by Android `InputEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileGamepadButton {
    /// Directional pad up.
    DpadUp,
    /// Directional pad down.
    DpadDown,
    /// Directional pad left.
    DpadLeft,
    /// Directional pad right.
    DpadRight,
    /// Primary confirm button (A / Cross).
    South,
    /// Secondary back/cancel button (B / Circle).
    East,
    /// Menu / Start button.
    Start,
    /// Left shoulder / previous page.
    LeftShoulder,
    /// Right shoulder / next page.
    RightShoulder,
}

impl MobileGamepadButton {
    /// Projects a mobile gamepad press directly into [`oot_launcher::Nav`] on targets
    /// where `oot-launcher` is linked into `oot-launcher-ui`.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub const fn to_launcher_nav(self) -> oot_launcher::Nav {
        match self {
            Self::DpadUp => oot_launcher::Nav::Up,
            Self::DpadDown => oot_launcher::Nav::Down,
            Self::DpadLeft => oot_launcher::Nav::Left,
            Self::DpadRight => oot_launcher::Nav::Right,
            Self::South => oot_launcher::Nav::Confirm,
            Self::East => oot_launcher::Nav::Back,
            Self::Start => oot_launcher::Nav::Menu,
            Self::LeftShoulder => oot_launcher::Nav::PagePrev,
            Self::RightShoulder => oot_launcher::Nav::PageNext,
        }
    }
}

/// Configuration for [`MobileShellController`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileShellConfig {
    /// Active mobile host shell (`AndroidNativeActivity`).
    pub platform: MobilePlatform,
    /// Logical viewport width in points/dp.
    pub viewport_width: u32,
    /// Logical viewport height in points/dp.
    pub viewport_height: u32,
    /// Top display cutout / status-bar safe-area inset in points/dp.
    pub safe_area_top: u32,
    /// Bottom gesture-bar / home-indicator safe-area inset in points/dp.
    pub safe_area_bottom: u32,
    /// Whether resuming the launcher to the foreground triggers a save-sync check.
    pub auto_sync_on_resume: bool,
    /// Whether backgrounding while a game session is active emits [`MobileShellAction::PauseSession`].
    pub pause_session_on_background: bool,
}

impl MobileShellConfig {
    /// Returns conservative default mobile shell geometry and lifecycle flags for `platform`.
    pub const fn default_for(platform: MobilePlatform) -> Self {
        match platform {
            MobilePlatform::AndroidNativeActivity => Self {
                platform,
                viewport_width: 1080,
                viewport_height: 2400,
                safe_area_top: 48,
                safe_area_bottom: 48,
                auto_sync_on_resume: true,
                pause_session_on_background: true,
            },
        }
    }
}

/// Input and OS lifecycle events delivered by the mobile host shell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MobileShellEvent {
    /// Single-finger tap at logical viewport coordinates `(x, y)`.
    TouchTap {
        /// Horizontal coordinate in logical points/dp.
        x: f32,
        /// Vertical coordinate in logical points/dp.
        y: f32,
    },
    /// Gamepad button press forwarded from Android `InputEvent`.
    GamepadInput(MobileGamepadButton),
    /// Host activity/app moved to the background (`onPause`).
    LifecyclePause,
    /// Host activity/app returned to the foreground (`onResume`).
    LifecycleResume,
    /// Host OS signaled memory pressure (`onLowMemory`).
    LowMemory,
    /// Host activity is being destroyed (`onDestroy`), triggering bounded final save push.
    LifecycleDestroy,
    /// System back gesture or hardware back button pressed.
    BackPressed,
}

/// High-level action emitted by [`MobileShellController::handle_event`] for the host adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileShellAction {
    /// Start or continue the active game session.
    LaunchGame,
    /// Open the launcher settings screen.
    OpenSettings,
    /// Trigger a save-sync check or upload/download cycle.
    TriggerSaveSync,
    /// Pause the running game session cleanly and request a local checkpoint.
    PauseSession,
    /// Resume a previously paused game session.
    ResumeSession,
    /// Run a bounded final `save-relay` push before teardown (never blocks offline).
    BoundedFinalPush,
    /// Begin cloud authentication for a thin-installer provider (`Google Drive`, `Nextcloud`, `Dropbox`).
    StartCloudAuth(MobileCloudProvider),
    /// Pull or import the game payload into app-private storage (resuming when `resume` is `true`).
    PullGamePayload {
        /// Selected thin-installer delivery source.
        source: MobileInstallSource,
        /// `true` when resuming from a previously interrupted partial transfer.
        resume: bool,
    },
    /// Sync initial cloud saves after the thin-installer payload finished downloading.
    SyncCloudSaves(MobileCloudProvider),
    /// Transition the Android shell to [`MobileScreen::Continue`] once ready to play.
    EnterContinueScreen,
    /// Event was handled internally with no external adapter action required.
    None,
}

/// User-facing `save-relay` readiness and sync status mirrored by [`MobileShellController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileRelaySyncStatus {
    /// Save sync is turned off or `libsave_relay.so` is not configured.
    Disabled,
    /// Sync could not reach the remote host; local saves remain playable offline.
    OfflineFallback,
    /// Local and remote saves are ready/in sync.
    Ready,
    /// A pull/remark sync is currently in progress.
    Syncing,
    /// A background checkpoint (`onPause`) is pending or queued.
    CheckpointPending,
    /// A bounded final push (`onDestroy`) is pending or deferred for next launch.
    FinalPushPending,
}

/// Stateful pure-Rust controller bridging mobile lifecycle, touch, gamepad, and thin-installer
/// events to `oot-launcher`'s screen and session state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileShellController {
    config: MobileShellConfig,
    active_screen: MobileScreen,
    focused_index: usize,
    foreground: bool,
    session_active: bool,
    session_paused: bool,
    low_memory_warnings: u32,
    pending_save_sync: bool,
    relay_sync_status: MobileRelaySyncStatus,
    relay_last_notice: Option<String>,
    thin_installer: ThinInstallerState,
    selected_install_source: Option<MobileInstallSource>,
    last_download_progress_per_mille: u16,
    connected_pad_kind: MobilePadKind,
}

/// Number of focusable primary items on the Continue screen (Launch, Settings, Saves).
const CONTINUE_FOCUS_SLOTS: usize = 3;

/// Number of selectable install sources on [`MobileScreen::ThinInstall`].
const THIN_INSTALL_SOURCE_SLOTS: usize = MobileInstallSource::ALL.len();

/// Returns `true` when `text` contains path separators, home/control markers, or a Windows drive prefix.
fn has_mobile_path_syntax(text: &str) -> bool {
    if text
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'))
    {
        return true;
    }
    text.split_whitespace().any(|word| {
        let trimmed = word.trim_matches(|c: char| {
            matches!(c, '\'' | '"' | '`' | '(' | ')' | '[' | ']' | ',' | ';')
        });
        let b = trimmed.as_bytes();
        b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && ((b.len() == 2 && b[0].is_ascii_uppercase()) || (b.len() >= 3 && b[2] != b':'))
    })
}

/// Redacts host path syntax from a mobile relay notice string (`M10`).
fn redact_mobile_notice(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !has_mobile_path_syntax(trimmed) {
        return trimmed.to_owned();
    }
    let mut safe_prefixes = Vec::new();
    for segment in trimmed.split(": ") {
        if has_mobile_path_syntax(segment) || segment.len() > 96 {
            break;
        }
        safe_prefixes.push(segment);
    }
    if safe_prefixes.is_empty() {
        "<redacted path>".to_owned()
    } else {
        format!("{}: <redacted path>", safe_prefixes.join(": "))
    }
}

impl MobileShellController {
    /// Creates a new mobile shell controller starting on [`MobileScreen::Continue`] in the foreground.
    pub fn new(config: MobileShellConfig) -> Self {
        Self {
            config,
            active_screen: MobileScreen::Continue,
            focused_index: 0,
            foreground: true,
            session_active: false,
            session_paused: false,
            low_memory_warnings: 0,
            pending_save_sync: false,
            relay_sync_status: MobileRelaySyncStatus::Disabled,
            relay_last_notice: None,
            thin_installer: ThinInstallerState::ReadyToPlay,
            selected_install_source: None,
            last_download_progress_per_mille: 1000,
            connected_pad_kind: MobilePadKind::Generic,
        }
    }

    /// Creates a new Android thin-installer controller starting on [`MobileScreen::ThinInstall`]
    /// in [`ThinInstallerState::Uninstalled`] so tablet/foldable users can select Google Drive,
    /// Nextcloud, Dropbox, a local prepared folder, or an SAF NUP copy before launching.
    pub fn new_thin_installer(config: MobileShellConfig) -> Self {
        Self {
            config,
            active_screen: MobileScreen::ThinInstall,
            focused_index: 0,
            foreground: true,
            session_active: false,
            session_paused: false,
            low_memory_warnings: 0,
            pending_save_sync: false,
            relay_sync_status: MobileRelaySyncStatus::Disabled,
            relay_last_notice: None,
            thin_installer: ThinInstallerState::Uninstalled,
            selected_install_source: Some(MobileInstallSource::CloudRelay(
                MobileCloudProvider::GoogleDrive,
            )),
            last_download_progress_per_mille: 0,
            connected_pad_kind: MobilePadKind::Generic,
        }
    }

    /// Returns the active [`MobileShellConfig`].
    pub const fn config(&self) -> &MobileShellConfig {
        &self.config
    }

    /// Returns the currently visible [`MobileScreen`].
    pub const fn active_screen(&self) -> MobileScreen {
        self.active_screen
    }

    /// Returns the focused control index on the current screen.
    pub const fn focused_index(&self) -> usize {
        self.focused_index
    }

    /// Returns `true` while the mobile app is in the foreground.
    pub const fn is_foreground(&self) -> bool {
        self.foreground
    }

    /// Returns `true` when a game session is currently running (active or paused).
    pub const fn is_session_active(&self) -> bool {
        self.session_active
    }

    /// Returns `true` when an active game session is currently paused.
    pub const fn is_session_paused(&self) -> bool {
        self.session_paused
    }

    /// Returns the count of [`MobileShellEvent::LowMemory`] warnings observed.
    pub const fn low_memory_warnings(&self) -> u32 {
        self.low_memory_warnings
    }

    /// Returns the current `save-relay` readiness/sync status.
    pub const fn relay_sync_status(&self) -> MobileRelaySyncStatus {
        self.relay_sync_status
    }

    /// Updates the `save-relay` readiness/sync status.
    pub fn set_relay_sync_status(&mut self, status: MobileRelaySyncStatus) {
        self.relay_sync_status = status;
    }

    /// Returns the most recent `M10`-redacted `save-relay` status notice, if any.
    pub fn relay_last_notice(&self) -> Option<&str> {
        self.relay_last_notice.as_deref()
    }

    /// Records a path-redacted `save-relay` status notice (`M10`).
    pub fn set_relay_notice(&mut self, notice: Option<&str>) {
        self.relay_last_notice = notice.map(redact_mobile_notice);
    }

    /// Updates the paired Android controller identity and adapts on-screen button prompts.
    pub fn set_connected_pad(
        &mut self,
        vendor: Option<u16>,
        product: Option<u16>,
        name: &str,
    ) -> MobilePadKind {
        let kind = MobilePadKind::detect(vendor, product, name);
        self.connected_pad_kind = kind;
        kind
    }

    /// Returns the paired Android controller family.
    pub const fn connected_pad_kind(&self) -> MobilePadKind {
        self.connected_pad_kind
    }

    /// Returns the adaptive positional button prompt string for the paired controller.
    pub const fn controller_prompt_hint(&self) -> &'static str {
        self.connected_pad_kind.prompt_hint()
    }

    /// Returns the current Android thin-installer state.
    pub const fn thin_installer_state(&self) -> ThinInstallerState {
        self.thin_installer
    }

    /// Returns the currently selected thin-installer delivery source, if any.
    pub const fn selected_install_source(&self) -> Option<MobileInstallSource> {
        self.selected_install_source
    }

    /// Opens source selection from [`ThinInstallerState::Uninstalled`].
    pub fn begin_source_selection(&mut self) {
        self.active_screen = MobileScreen::ThinInstall;
        if self.thin_installer == ThinInstallerState::Uninstalled {
            self.thin_installer = ThinInstallerState::SelectingSource;
        }
    }

    /// Selects a thin-installer delivery `source` and returns the next host adapter action.
    pub fn select_install_source(&mut self, source: MobileInstallSource) -> MobileShellAction {
        let same_source = self.selected_install_source == Some(source);
        if !same_source {
            self.last_download_progress_per_mille = 0;
        }
        self.active_screen = MobileScreen::ThinInstall;
        self.selected_install_source = Some(source);
        self.focused_index = source.index();
        match source {
            MobileInstallSource::CloudRelay(provider) => {
                self.thin_installer = ThinInstallerState::Authenticating(provider);
                MobileShellAction::StartCloudAuth(provider)
            }
            MobileInstallSource::LocalPreparedFolder | MobileInstallSource::SafNupCopy => {
                let resumed = same_source && self.last_download_progress_per_mille > 0;
                self.thin_installer = ThinInstallerState::DownloadingGame {
                    provider: None,
                    progress_per_mille: self.last_download_progress_per_mille,
                    resumed,
                };
                MobileShellAction::PullGamePayload {
                    source,
                    resume: resumed,
                }
            }
        }
    }

    /// Advances from [`ThinInstallerState::Authenticating`] into [`ThinInstallerState::DownloadingGame`]
    /// once cloud authentication succeeds, preserving any partial download progress for resume.
    pub fn complete_cloud_auth(&mut self, provider: MobileCloudProvider) -> MobileShellAction {
        let source = MobileInstallSource::CloudRelay(provider);
        let resumed = self.selected_install_source == Some(source)
            && self.last_download_progress_per_mille > 0;
        let progress = if resumed {
            self.last_download_progress_per_mille
        } else {
            0
        };
        self.selected_install_source = Some(source);
        self.focused_index = source.index();
        self.relay_sync_status = MobileRelaySyncStatus::Ready;
        self.thin_installer = ThinInstallerState::DownloadingGame {
            provider: Some(provider),
            progress_per_mille: progress,
            resumed,
        };
        MobileShellAction::PullGamePayload {
            source,
            resume: resumed,
        }
    }

    /// Updates active game-payload download progress (`0..=1000` per mille).
    pub fn report_download_progress(&mut self, progress_per_mille: u16) {
        let clamped = progress_per_mille.min(1000);
        if let ThinInstallerState::DownloadingGame {
            provider, resumed, ..
        } = self.thin_installer
        {
            self.last_download_progress_per_mille = clamped;
            self.thin_installer = ThinInstallerState::DownloadingGame {
                provider,
                progress_per_mille: clamped,
                resumed,
            };
        }
    }

    /// Records an interrupted game-payload download, preserving partial progress for later resume
    /// and redacting any host paths from `notice` (`M10`).
    pub fn interrupt_download(&mut self, notice: Option<&str>) {
        if let ThinInstallerState::DownloadingGame {
            progress_per_mille, ..
        } = self.thin_installer
        {
            self.last_download_progress_per_mille = progress_per_mille;
        }
        self.thin_installer = ThinInstallerState::SelectingSource;
        if let Some(msg) = notice {
            self.set_relay_notice(Some(msg));
        }
        if self.relay_sync_status != MobileRelaySyncStatus::Disabled {
            self.relay_sync_status = MobileRelaySyncStatus::OfflineFallback;
        }
    }

    /// Resumes a previously interrupted game-payload transfer for the selected install source.
    pub fn resume_download(&mut self) -> MobileShellAction {
        let Some(source) = self.selected_install_source else {
            return MobileShellAction::None;
        };
        let resumed = self.last_download_progress_per_mille > 0;
        self.active_screen = MobileScreen::ThinInstall;
        self.thin_installer = ThinInstallerState::DownloadingGame {
            provider: source.cloud_provider(),
            progress_per_mille: self.last_download_progress_per_mille,
            resumed,
        };
        MobileShellAction::PullGamePayload {
            source,
            resume: resumed,
        }
    }

    /// Marks the game-payload download/import complete: transitions cloud installs to
    /// [`ThinInstallerState::SyncingSaves`] and local/SAF installs directly to
    /// [`ThinInstallerState::ReadyToPlay`] on [`MobileScreen::Continue`].
    pub fn complete_game_download(&mut self) -> MobileShellAction {
        self.last_download_progress_per_mille = 1000;
        let provider = match self.thin_installer {
            ThinInstallerState::DownloadingGame { provider, .. } => provider,
            _ => self
                .selected_install_source
                .and_then(MobileInstallSource::cloud_provider),
        };
        if let Some(cloud) = provider {
            self.thin_installer = ThinInstallerState::SyncingSaves(cloud);
            self.relay_sync_status = MobileRelaySyncStatus::Syncing;
            MobileShellAction::SyncCloudSaves(cloud)
        } else {
            self.thin_installer = ThinInstallerState::ReadyToPlay;
            self.active_screen = MobileScreen::Continue;
            self.focused_index = 0;
            MobileShellAction::EnterContinueScreen
        }
    }

    /// Completes initial cloud save sync, transitioning to [`ThinInstallerState::ReadyToPlay`]
    /// and navigating to [`MobileScreen::Continue`].
    pub fn complete_initial_save_sync(&mut self) -> MobileShellAction {
        self.thin_installer = ThinInstallerState::ReadyToPlay;
        self.relay_sync_status = MobileRelaySyncStatus::Ready;
        self.active_screen = MobileScreen::Continue;
        self.focused_index = 0;
        MobileShellAction::EnterContinueScreen
    }

    /// Updates whether a game session is currently active (e.g. after session exit).
    pub fn set_session_active(&mut self, active: bool) {
        self.session_active = active;
        if !active {
            self.session_paused = false;
        }
    }

    /// Processes one [`MobileShellEvent`] and returns the resulting [`MobileShellAction`].
    pub fn handle_event(&mut self, event: MobileShellEvent) -> MobileShellAction {
        match event {
            MobileShellEvent::TouchTap { x, y } => self.handle_touch_tap(x, y),
            MobileShellEvent::GamepadInput(button) => self.handle_gamepad(button),
            MobileShellEvent::LifecyclePause => {
                self.foreground = false;
                if self.session_active
                    && !self.session_paused
                    && self.config.pause_session_on_background
                {
                    self.session_paused = true;
                    if self.relay_sync_status != MobileRelaySyncStatus::Disabled {
                        self.relay_sync_status = MobileRelaySyncStatus::CheckpointPending;
                    }
                    MobileShellAction::PauseSession
                } else {
                    MobileShellAction::None
                }
            }
            MobileShellEvent::LifecycleResume => {
                self.foreground = true;
                if self.session_active && self.session_paused {
                    self.session_paused = false;
                    if self.relay_sync_status == MobileRelaySyncStatus::CheckpointPending
                        || self.relay_sync_status == MobileRelaySyncStatus::OfflineFallback
                    {
                        self.relay_sync_status = MobileRelaySyncStatus::Syncing;
                    }
                    MobileShellAction::ResumeSession
                } else if self.active_screen == MobileScreen::ThinInstall
                    && !self.thin_installer.is_ready()
                {
                    MobileShellAction::None
                } else if self.config.auto_sync_on_resume || self.pending_save_sync {
                    self.pending_save_sync = false;
                    if self.relay_sync_status != MobileRelaySyncStatus::Disabled {
                        self.relay_sync_status = MobileRelaySyncStatus::Syncing;
                    }
                    MobileShellAction::TriggerSaveSync
                } else {
                    MobileShellAction::None
                }
            }
            MobileShellEvent::LifecycleDestroy => {
                self.foreground = false;
                if self.relay_sync_status != MobileRelaySyncStatus::Disabled {
                    self.relay_sync_status = MobileRelaySyncStatus::FinalPushPending;
                    MobileShellAction::BoundedFinalPush
                } else {
                    MobileShellAction::None
                }
            }
            MobileShellEvent::LowMemory => {
                self.low_memory_warnings = self.low_memory_warnings.saturating_add(1);
                if self.session_active && !self.session_paused {
                    self.session_paused = true;
                    MobileShellAction::PauseSession
                } else {
                    self.pending_save_sync = true;
                    MobileShellAction::None
                }
            }
            MobileShellEvent::BackPressed => self.handle_back(),
        }
    }

    /// Handles system back gestures and gamepad East/Cancel presses.
    fn handle_back(&mut self) -> MobileShellAction {
        if self.active_screen == MobileScreen::ThinInstall {
            match self.thin_installer {
                ThinInstallerState::Authenticating(_)
                | ThinInstallerState::DownloadingGame { .. } => {
                    self.interrupt_download(None);
                }
                ThinInstallerState::ReadyToPlay => {
                    self.active_screen = MobileScreen::Continue;
                    self.focused_index = 0;
                    return MobileShellAction::EnterContinueScreen;
                }
                ThinInstallerState::Uninstalled
                | ThinInstallerState::SelectingSource
                | ThinInstallerState::SyncingSaves(_) => {}
            }
            return MobileShellAction::None;
        }
        if self.active_screen != MobileScreen::Continue {
            self.active_screen = MobileScreen::Continue;
            self.focused_index = 0;
            return MobileShellAction::None;
        }
        if self.session_active && !self.session_paused {
            self.session_paused = true;
            return MobileShellAction::PauseSession;
        }
        MobileShellAction::None
    }

    /// Maps mobile gamepad navigation and confirmation presses to screen state and actions.
    fn handle_gamepad(&mut self, button: MobileGamepadButton) -> MobileShellAction {
        if self.active_screen == MobileScreen::ThinInstall {
            return self.handle_thin_install_gamepad(button);
        }
        match button {
            MobileGamepadButton::DpadUp | MobileGamepadButton::DpadLeft => {
                self.focused_index =
                    (self.focused_index + CONTINUE_FOCUS_SLOTS - 1) % CONTINUE_FOCUS_SLOTS;
                MobileShellAction::None
            }
            MobileGamepadButton::DpadDown | MobileGamepadButton::DpadRight => {
                self.focused_index = (self.focused_index + 1) % CONTINUE_FOCUS_SLOTS;
                MobileShellAction::None
            }
            MobileGamepadButton::LeftShoulder => {
                self.active_screen = self.active_screen.prev();
                self.focused_index = 0;
                MobileShellAction::None
            }
            MobileGamepadButton::RightShoulder => {
                self.active_screen = self.active_screen.next();
                self.focused_index = 0;
                MobileShellAction::None
            }
            MobileGamepadButton::Start => {
                if self.active_screen == MobileScreen::Settings {
                    self.active_screen = MobileScreen::Continue;
                    self.focused_index = 0;
                    MobileShellAction::None
                } else {
                    self.active_screen = MobileScreen::Settings;
                    self.focused_index = 0;
                    MobileShellAction::OpenSettings
                }
            }
            MobileGamepadButton::East => self.handle_back(),
            MobileGamepadButton::South => match self.active_screen {
                MobileScreen::Continue => match self.focused_index {
                    0 => {
                        self.session_active = true;
                        self.session_paused = false;
                        MobileShellAction::LaunchGame
                    }
                    1 => {
                        self.active_screen = MobileScreen::Settings;
                        self.focused_index = 0;
                        MobileShellAction::OpenSettings
                    }
                    _ => {
                        self.active_screen = MobileScreen::Saves;
                        self.focused_index = 0;
                        MobileShellAction::TriggerSaveSync
                    }
                },
                MobileScreen::Saves => MobileShellAction::TriggerSaveSync,
                MobileScreen::Settings
                | MobileScreen::Setup
                | MobileScreen::About
                | MobileScreen::ThinInstall => MobileShellAction::None,
            },
        }
    }

    /// Activates `source`, resuming an interrupted cloud download when the same source already has progress.
    fn activate_or_resume_install_source(
        &mut self,
        source: MobileInstallSource,
    ) -> MobileShellAction {
        let can_resume_cloud = source.cloud_provider().is_some()
            && self.selected_install_source == Some(source)
            && self.last_download_progress_per_mille > 0
            && self.relay_sync_status != MobileRelaySyncStatus::Disabled;
        if can_resume_cloud {
            self.focused_index = source.index();
            self.resume_download()
        } else {
            self.select_install_source(source)
        }
    }

    /// Handles controller navigation on [`MobileScreen::ThinInstall`].
    fn handle_thin_install_gamepad(&mut self, button: MobileGamepadButton) -> MobileShellAction {
        match button {
            MobileGamepadButton::DpadUp | MobileGamepadButton::DpadLeft => {
                if !matches!(
                    self.thin_installer,
                    ThinInstallerState::Uninstalled | ThinInstallerState::SelectingSource
                ) {
                    return MobileShellAction::None;
                }
                if self.thin_installer == ThinInstallerState::Uninstalled {
                    self.thin_installer = ThinInstallerState::SelectingSource;
                }
                self.focused_index = (self.focused_index + THIN_INSTALL_SOURCE_SLOTS - 1)
                    % THIN_INSTALL_SOURCE_SLOTS;
                self.selected_install_source =
                    Some(MobileInstallSource::from_index(self.focused_index));
                MobileShellAction::None
            }
            MobileGamepadButton::DpadDown | MobileGamepadButton::DpadRight => {
                if !matches!(
                    self.thin_installer,
                    ThinInstallerState::Uninstalled | ThinInstallerState::SelectingSource
                ) {
                    return MobileShellAction::None;
                }
                if self.thin_installer == ThinInstallerState::Uninstalled {
                    self.thin_installer = ThinInstallerState::SelectingSource;
                }
                self.focused_index = (self.focused_index + 1) % THIN_INSTALL_SOURCE_SLOTS;
                self.selected_install_source =
                    Some(MobileInstallSource::from_index(self.focused_index));
                MobileShellAction::None
            }
            MobileGamepadButton::South => match self.thin_installer {
                ThinInstallerState::Uninstalled => {
                    self.thin_installer = ThinInstallerState::SelectingSource;
                    self.selected_install_source =
                        Some(MobileInstallSource::from_index(self.focused_index));
                    MobileShellAction::None
                }
                ThinInstallerState::SelectingSource => {
                    let source = MobileInstallSource::from_index(self.focused_index);
                    self.activate_or_resume_install_source(source)
                }
                ThinInstallerState::ReadyToPlay => {
                    self.active_screen = MobileScreen::Continue;
                    self.focused_index = 0;
                    MobileShellAction::EnterContinueScreen
                }
                ThinInstallerState::Authenticating(_)
                | ThinInstallerState::DownloadingGame { .. }
                | ThinInstallerState::SyncingSaves(_) => MobileShellAction::None,
            },
            MobileGamepadButton::East => self.handle_back(),
            MobileGamepadButton::RightShoulder | MobileGamepadButton::LeftShoulder
                if self.thin_installer.is_ready() =>
            {
                self.active_screen = MobileScreen::Continue;
                self.focused_index = 0;
                MobileShellAction::EnterContinueScreen
            }
            MobileGamepadButton::Start
            | MobileGamepadButton::LeftShoulder
            | MobileGamepadButton::RightShoulder => MobileShellAction::None,
        }
    }

    /// Maps safe-area-validated touch taps into primary Continue, Save Sync, Settings, or ThinInstall actions.
    fn handle_touch_tap(&mut self, x: f32, y: f32) -> MobileShellAction {
        if !x.is_finite() || !y.is_finite() {
            return MobileShellAction::None;
        }
        let width = self.config.viewport_width as f32;
        let height = self.config.viewport_height as f32;
        let top = self.config.safe_area_top as f32;
        let bottom = self.config.safe_area_bottom as f32;
        if width <= 0.0 || height <= top + bottom {
            return MobileShellAction::None;
        }
        if x < 0.0 || x > width || y < top || y > height - bottom {
            return MobileShellAction::None;
        }

        let usable_height = height - top - bottom;
        let ny = (y - top) / usable_height;

        if self.active_screen == MobileScreen::ThinInstall {
            if self.thin_installer.is_ready() {
                self.active_screen = MobileScreen::Continue;
                self.focused_index = 0;
                return MobileShellAction::EnterContinueScreen;
            }
            if matches!(
                self.thin_installer,
                ThinInstallerState::Uninstalled | ThinInstallerState::SelectingSource
            ) {
                let slot = ((ny * THIN_INSTALL_SOURCE_SLOTS as f32) as usize)
                    .min(THIN_INSTALL_SOURCE_SLOTS - 1);
                let source = MobileInstallSource::from_index(slot);
                return self.activate_or_resume_install_source(source);
            }
            return MobileShellAction::None;
        }

        if ny < 0.45 {
            self.active_screen = MobileScreen::Continue;
            self.focused_index = 0;
            self.session_active = true;
            self.session_paused = false;
            MobileShellAction::LaunchGame
        } else if ny < 0.72 {
            self.active_screen = MobileScreen::Saves;
            self.focused_index = 0;
            MobileShellAction::TriggerSaveSync
        } else {
            self.active_screen = MobileScreen::Settings;
            self.focused_index = 0;
            MobileShellAction::OpenSettings
        }
    }
}
