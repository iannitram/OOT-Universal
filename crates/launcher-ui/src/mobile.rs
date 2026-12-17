// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust mobile UI shell entrypoint layer for Android (`NativeActivity`) and
//! iOS / iPadOS (`UIKit`).
//!
//! This module carries zero external crate dependencies so `oot-launcher-ui` compiles
//! cleanly across Linux, Windows, macOS, Android, and iOS targets while bridging mobile
//! lifecycle, touch, and gamepad events onto `oot-launcher`'s page and session model.
//!
//! ## Physical Device Gates (`M17`, `M18`)
//! Unit tests verify touch hit-testing, safe-area inset filtering, gamepad navigation,
//! background pause/resume, and low-memory handling deterministically on host CI.
//! Physical Android (`M18`, `android-activity` + SAF picker) and iOS (`M17`, `UIKit` +
//! `GCController` + 7-day `.mobileprovision` banner) surface integration remain gated
//! on physical hardware.

/// Target mobile UI host shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobilePlatform {
    /// Android `NativeActivity` / `android-activity` shell (`M18`).
    AndroidNativeActivity,
    /// iOS / iPadOS `UIKit` shell (`M17`).
    IosUiKit,
}

impl MobilePlatform {
    /// Returns a human-readable label for diagnostics and status banners.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::AndroidNativeActivity => "Android NativeActivity",
            Self::IosUiKit => "iOS UIKit",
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

/// Controller button inputs emitted by Android `InputEvent` or iOS `GCController`.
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
    /// Active mobile host shell (`AndroidNativeActivity` or `IosUiKit`).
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
            MobilePlatform::IosUiKit => Self {
                platform,
                viewport_width: 1179,
                viewport_height: 2556,
                safe_area_top: 59,
                safe_area_bottom: 34,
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
    /// Gamepad button press forwarded from Android `InputEvent` or iOS `GCController`.
    GamepadInput(MobileGamepadButton),
    /// Host activity/app moved to the background (`onPause` / `applicationWillResignActive`).
    LifecyclePause,
    /// Host activity/app returned to the foreground (`onResume` / `applicationDidBecomeActive`).
    LifecycleResume,
    /// Host OS signaled memory pressure (`onLowMemory` / `didReceiveMemoryWarning`).
    LowMemory,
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
    /// Pause the running game session cleanly.
    PauseSession,
    /// Resume a previously paused game session.
    ResumeSession,
    /// Event was handled internally with no external adapter action required.
    None,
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
}

/// Number of focusable primary items on the Continue screen (Launch, Settings, Saves).
const CONTINUE_FOCUS_SLOTS: usize = 3;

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
                    MobileShellAction::PauseSession
                } else {
                    MobileShellAction::None
                }
            }
            MobileShellEvent::LifecycleResume => {
                self.foreground = true;
                if self.session_active && self.session_paused {
                    self.session_paused = false;
                    MobileShellAction::ResumeSession
                } else if self.config.auto_sync_on_resume || self.pending_save_sync {
                    self.pending_save_sync = false;
                    MobileShellAction::TriggerSaveSync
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
