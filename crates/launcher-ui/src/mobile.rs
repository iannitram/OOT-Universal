// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust mobile UI shell entrypoint layer for Android (`NativeActivity`).
//!
//! This module carries zero external crate dependencies so `oot-launcher-ui` compiles
//! cleanly across Linux, Windows, macOS, and Android targets while bridging mobile
//! lifecycle, touch, and gamepad events onto `oot-launcher`'s page and session model.
//!
//! ## Physical Device Gate (`M18`)
//! Unit tests verify touch hit-testing, safe-area inset filtering, gamepad navigation,
//! background pause/resume, and low-memory handling deterministically on host CI.
//! Physical Android (`M18`, `android-activity` + SAF picker) surface integration
//! remains gated on physical hardware.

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

/// Stateful pure-Rust controller bridging mobile lifecycle, touch, and gamepad events
/// to `oot-launcher`'s screen and session state.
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
}

/// Number of focusable primary items on the Continue screen (Launch, Settings, Saves).
const CONTINUE_FOCUS_SLOTS: usize = 3;

/// Redacts host path syntax from a mobile relay notice string (`M10`).
fn redact_mobile_notice(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_path = trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'));
    if !has_path {
        return trimmed.to_owned();
    }
    let mut safe_prefixes = Vec::new();
    for segment in trimmed.split(": ") {
        if segment
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'))
            || segment.len() > 96
        {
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
                MobileScreen::Settings | MobileScreen::Setup | MobileScreen::About => {
                    MobileShellAction::None
                }
            },
        }
    }

    /// Maps safe-area-validated touch taps into primary Continue, Save Sync, or Settings actions.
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
