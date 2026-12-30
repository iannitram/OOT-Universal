//! Toolkit-independent controller focus state for the launcher's Continue and
//! Settings pages.
//!
//! Settings field mappings (resolution scale `0..=4`, upscaling filter `0..=2`,
//! `HOS_FPS_CAP`, and extras off by default) are provisional (R10).

use std::num::NonZeroU32;

use crate::settings::SETTINGS_SCHEMA_VERSION;
use crate::{FrameCap, Resolution, Settings, Upscaler};

/// Provisional (R10): minimum render-resolution scale index (`relink_options.ini`).
pub const MIN_RESOLUTION_SCALE: u8 = 0;
/// Provisional (R10): maximum render-resolution scale index (`relink_options.ini`).
pub const MAX_RESOLUTION_SCALE: u8 = 4;
/// Provisional (R10): default native render-resolution scale index (`100%`).
pub const DEFAULT_RESOLUTION_SCALE: u8 = 1;

/// Provisional (R10): minimum upscaling filter index (`upscaling=0`, off).
pub const MIN_UPSCALING_FILTER: u8 = 0;
/// Provisional (R10): maximum upscaling filter index (`upscaling=2`).
pub const MAX_UPSCALING_FILTER: u8 = 2;
/// Provisional (R10): default upscaling filter index (`0`, off).
pub const DEFAULT_UPSCALING_FILTER: u8 = 0;

/// Provisional (R10): maps a [`FrameCap`] to `HOS_FPS_CAP` (`0` = 60 FPS, `30` = 30 FPS).
pub const fn hos_fps_cap(cap: FrameCap) -> u32 {
    match cap {
        FrameCap::Fps60 => 0,
        FrameCap::Fps30 => 30,
    }
}

/// Provisional (R10): infers the `0..=4` resolution scale from [`Settings`].
pub const fn resolution_scale_from_settings(settings: Settings) -> u8 {
    match settings.resolution() {
        Resolution::Native => DEFAULT_RESOLUTION_SCALE,
        Resolution::Explicit { width, .. } => {
            let w = width.get();
            if w <= 640 {
                0
            } else if w <= 1280 {
                1
            } else if w <= 1920 {
                2
            } else if w <= 2560 {
                3
            } else {
                4
            }
        }
    }
}

/// Provisional (R10): maps a `0..=4` resolution scale to [`Resolution`].
pub const fn resolution_from_scale(scale: u8) -> Resolution {
    let clamped = clamp_u8(scale, MIN_RESOLUTION_SCALE, MAX_RESOLUTION_SCALE);
    match clamped {
        0 => Resolution::Explicit {
            width: NonZeroU32::new(640).unwrap(),
            height: NonZeroU32::new(360).unwrap(),
        },
        1 => Resolution::Native,
        2 => Resolution::Explicit {
            width: NonZeroU32::new(1920).unwrap(),
            height: NonZeroU32::new(1080).unwrap(),
        },
        3 => Resolution::Explicit {
            width: NonZeroU32::new(2560).unwrap(),
            height: NonZeroU32::new(1440).unwrap(),
        },
        _ => Resolution::Explicit {
            width: NonZeroU32::new(3840).unwrap(),
            height: NonZeroU32::new(2160).unwrap(),
        },
    }
}

/// Provisional (R10): infers the `0..=2` upscaling filter from [`Settings`].
pub const fn upscaling_filter_from_settings(settings: Settings) -> u8 {
    match settings.upscaler() {
        Upscaler::Off => 0,
        Upscaler::PlatformDefault => 1,
        Upscaler::High => 2,
    }
}

/// Provisional (R10): maps a `0..=2` upscaling filter to [`Upscaler`].
pub const fn upscaler_from_filter(filter: u8) -> Upscaler {
    let clamped = clamp_u8(filter, MIN_UPSCALING_FILTER, MAX_UPSCALING_FILTER);
    match clamped {
        0 => Upscaler::Off,
        1 => Upscaler::PlatformDefault,
        _ => Upscaler::High,
    }
}

/// Clamps `value` to the closed interval `[min, max]`.
const fn clamp_u8(value: u8, min: u8, max: u8) -> u8 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Adds a signed `delta` to `current` and clamps the result to `[min, max]`.
const fn step_clamped(current: u8, delta: i8, min: u8, max: u8) -> u8 {
    // Widen to `i16` so negative deltas and `u8::MAX` additions cannot wrap.
    let next = (current as i16) + (delta as i16);
    if next < min as i16 {
        min
    } else if next > max as i16 {
        max
    } else {
        next as u8
    }
}

/// Editable settings fields on the Settings page (provisional R10).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsField {
    ResolutionScale,
    UpscalingFilter,
    FrameCap,
    Extras,
}

/// The currently focused Continue or Settings control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Focus {
    Continue,
    Settings,
    Apply,
    Back,
}

/// Controller actions understood by the focus state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Next,
    Previous,
    Confirm,
    Back,
}

/// Output the probe emits after a controller action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    /// Requests the Continue flow.
    Continue,
    /// Carries the complete settings value committed by Apply.
    ApplySettings(Settings),
}

/// Controller focus and draft settings for the launcher's two pages.
///
/// This type owns no UI toolkit, device, persistence, or runtime behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LauncherFocus {
    settings: Settings,
    resolution_scale: u8,
    upscaling_filter: u8,
    page: Page,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Page {
    Continue {
        focus: ContinueControl,
    },
    Settings {
        focus: SettingsControl,
        draft: Settings,
        draft_scale: u8,
        draft_filter: u8,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingsControl {
    Apply,
    Back,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContinueControl {
    Continue,
    Settings,
}

impl LauncherFocus {
    /// Creates the state on Continue, retaining the supplied committed settings.
    pub const fn new(settings: Settings) -> Self {
        Self {
            settings,
            resolution_scale: resolution_scale_from_settings(settings),
            upscaling_filter: upscaling_filter_from_settings(settings),
            page: Page::Continue {
                focus: ContinueControl::Continue,
            },
        }
    }

    /// Returns the current public focus.
    pub const fn focus(&self) -> Focus {
        match self.page {
            Page::Continue {
                focus: ContinueControl::Continue,
            } => Focus::Continue,
            Page::Continue {
                focus: ContinueControl::Settings,
            } => Focus::Settings,
            Page::Settings {
                focus: SettingsControl::Apply,
                ..
            } => Focus::Apply,
            Page::Settings {
                focus: SettingsControl::Back,
                ..
            } => Focus::Back,
        }
    }

    /// Returns the currently committed settings.
    pub const fn settings(&self) -> Settings {
        self.settings
    }

    /// Returns the committed resolution scale (`0..=4`, provisional R10).
    pub const fn resolution_scale(&self) -> u8 {
        self.resolution_scale
    }

    /// Returns the committed upscaling filter (`0..=2`, provisional R10).
    pub const fn upscaling_filter(&self) -> u8 {
        self.upscaling_filter
    }

    /// Returns the uncommitted settings while the Settings page is open.
    pub const fn draft_settings(&self) -> Option<Settings> {
        match self.page {
            Page::Continue { .. } => None,
            Page::Settings { draft, .. } => Some(draft),
        }
    }

    /// Returns the draft resolution scale (`0..=4`, provisional R10) while open.
    pub const fn draft_resolution_scale(&self) -> Option<u8> {
        match self.page {
            Page::Continue { .. } => None,
            Page::Settings { draft_scale, .. } => Some(draft_scale),
        }
    }

    /// Returns the draft upscaling filter (`0..=2`, provisional R10) while open.
    pub const fn draft_upscaling_filter(&self) -> Option<u8> {
        match self.page {
            Page::Continue { .. } => None,
            Page::Settings { draft_filter, .. } => Some(draft_filter),
        }
    }

    /// Replaces the draft only while the Settings page is open.
    ///
    /// Returns `true` when the draft was replaced and `false` when the page is
    /// closed, in which case the state is unchanged.
    pub fn set_draft_settings(&mut self, settings: Settings) -> bool {
        match &mut self.page {
            Page::Continue { .. } => false,
            Page::Settings {
                draft,
                draft_scale,
                draft_filter,
                ..
            } => {
                *draft = settings;
                *draft_scale = resolution_scale_from_settings(settings);
                *draft_filter = upscaling_filter_from_settings(settings);
                true
            }
        }
    }

    /// Rebuilds `current` with updated base R10 fields while preserving extended schema-v2
    /// `upscaling_config`, `button_prompts`, `stereo_mode`, and `sbs_video_swap` settings.
    fn rebuild_draft_preserving_extended(
        current: Settings,
        resolution: Resolution,
        frame_cap: FrameCap,
        upscaler: Upscaler,
        extras_enabled: bool,
    ) -> Settings {
        Settings::new(
            SETTINGS_SCHEMA_VERSION,
            resolution,
            frame_cap,
            upscaler,
            extras_enabled,
        )
        .expect("current schema version is always valid")
        .with_upscaling_config(current.upscaling_config())
        .with_button_prompts(current.button_prompts())
        .with_stereo_mode(current.stereo_mode())
        .with_sbs_video_swap(current.sbs_video_swap())
    }

    /// Steps the draft resolution scale within `0..=4` (provisional R10).
    pub fn step_resolution_scale(&mut self, delta: i8) -> bool {
        let Page::Settings {
            draft, draft_scale, ..
        } = &mut self.page
        else {
            return false;
        };
        let next = step_clamped(
            *draft_scale,
            delta,
            MIN_RESOLUTION_SCALE,
            MAX_RESOLUTION_SCALE,
        );
        *draft_scale = next;
        *draft = Self::rebuild_draft_preserving_extended(
            *draft,
            resolution_from_scale(next),
            draft.frame_cap(),
            draft.upscaler(),
            draft.extras_enabled(),
        );
        true
    }

    /// Steps the draft upscaling filter within `0..=2` (provisional R10).
    pub fn step_upscaling_filter(&mut self, delta: i8) -> bool {
        let Page::Settings {
            draft,
            draft_filter,
            ..
        } = &mut self.page
        else {
            return false;
        };
        let next = step_clamped(
            *draft_filter,
            delta,
            MIN_UPSCALING_FILTER,
            MAX_UPSCALING_FILTER,
        );
        *draft_filter = next;
        *draft = Self::rebuild_draft_preserving_extended(
            *draft,
            draft.resolution(),
            draft.frame_cap(),
            upscaler_from_filter(next),
            draft.extras_enabled(),
        );
        true
    }

    /// Toggles the draft frame cap between 60 FPS (`HOS_FPS_CAP=0`) and
    /// 30 FPS (`HOS_FPS_CAP=30`, provisional R10).
    pub fn toggle_frame_cap(&mut self) -> bool {
        let Page::Settings { draft, .. } = &mut self.page else {
            return false;
        };
        let cap = match draft.frame_cap() {
            FrameCap::Fps60 => FrameCap::Fps30,
            FrameCap::Fps30 => FrameCap::Fps60,
        };
        *draft = Self::rebuild_draft_preserving_extended(
            *draft,
            draft.resolution(),
            cap,
            draft.upscaler(),
            draft.extras_enabled(),
        );
        true
    }

    /// Toggles optional base extras on the draft (off by default, provisional R10).
    pub fn toggle_extras(&mut self) -> bool {
        let Page::Settings { draft, .. } = &mut self.page else {
            return false;
        };
        *draft = Self::rebuild_draft_preserving_extended(
            *draft,
            draft.resolution(),
            draft.frame_cap(),
            draft.upscaler(),
            !draft.extras_enabled(),
        );
        true
    }

    /// Aligns the Settings control focus (`Apply` vs `Back`) while open.
    pub fn set_settings_control_focus(&mut self, apply: bool) -> bool {
        let Page::Settings { focus, .. } = &mut self.page else {
            return false;
        };
        *focus = if apply {
            SettingsControl::Apply
        } else {
            SettingsControl::Back
        };
        true
    }

    /// Applies one controller action and returns any emitted effect.
    ///
    /// Opening Settings focuses Apply. Leaving Settings with Back or Apply
    /// restores focus to the Settings control on the Continue screen.
    pub fn handle(&mut self, action: Action) -> Option<Effect> {
        match self.page {
            Page::Continue { focus } => self.handle_continue(action, focus),
            Page::Settings {
                focus,
                draft,
                draft_scale,
                draft_filter,
            } => self.handle_settings(action, focus, draft, draft_scale, draft_filter),
        }
    }

    /// Processes one action while on the Continue page, toggling focus or
    /// opening Settings / emitting `Effect::Continue`.
    fn handle_continue(&mut self, action: Action, focus: ContinueControl) -> Option<Effect> {
        match action {
            Action::Next | Action::Previous => {
                self.page = Page::Continue {
                    focus: match focus {
                        ContinueControl::Continue => ContinueControl::Settings,
                        ContinueControl::Settings => ContinueControl::Continue,
                    },
                };
                None
            }
            Action::Back => None,
            Action::Confirm => match focus {
                ContinueControl::Continue => Some(Effect::Continue),
                ContinueControl::Settings => {
                    self.enter_settings();
                    None
                }
            },
        }
    }

    /// Transitions to the Settings page with `Apply` focused and draft seeded
    /// from the committed settings.
    fn enter_settings(&mut self) {
        self.page = Page::Settings {
            focus: SettingsControl::Apply,
            draft: self.settings,
            draft_scale: self.resolution_scale,
            draft_filter: self.upscaling_filter,
        };
    }

    /// Processes one action while on the Settings page; `Apply` promotes the
    /// draft to committed state and emits `Effect::ApplySettings`.
    fn handle_settings(
        &mut self,
        action: Action,
        focus: SettingsControl,
        draft: Settings,
        draft_scale: u8,
        draft_filter: u8,
    ) -> Option<Effect> {
        match action {
            Action::Next | Action::Previous => {
                self.page = Page::Settings {
                    focus: match focus {
                        SettingsControl::Apply => SettingsControl::Back,
                        SettingsControl::Back => SettingsControl::Apply,
                    },
                    draft,
                    draft_scale,
                    draft_filter,
                };
                None
            }
            Action::Back => {
                self.return_to_continue();
                None
            }
            Action::Confirm => match focus {
                SettingsControl::Apply => {
                    self.settings = draft;
                    self.resolution_scale = draft_scale;
                    self.upscaling_filter = draft_filter;
                    self.return_to_continue();
                    Some(Effect::ApplySettings(draft))
                }
                SettingsControl::Back => {
                    self.return_to_continue();
                    None
                }
            },
        }
    }

    /// Leaves Settings and restores focus to the Settings button on Continue.
    fn return_to_continue(&mut self) {
        self.page = Page::Continue {
            focus: ContinueControl::Settings,
        };
    }
}
