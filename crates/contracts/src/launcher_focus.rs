//! Toolkit-independent controller focus state for the launcher's Continue and
//! Settings pages.

use crate::Settings;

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

    /// Returns the uncommitted settings while the Settings page is open.
    pub const fn draft_settings(&self) -> Option<Settings> {
        match self.page {
            Page::Continue { .. } => None,
            Page::Settings { draft, .. } => Some(draft),
        }
    }

    /// Replaces the draft only while the Settings page is open.
    ///
    /// Returns `true` when the draft was replaced and `false` when the page is
    /// closed, in which case the state is unchanged.
    pub fn set_draft_settings(&mut self, settings: Settings) -> bool {
        match &mut self.page {
            Page::Continue { .. } => false,
            Page::Settings { draft, .. } => {
                *draft = settings;
                true
            }
        }
    }

    /// Applies one controller action and returns any emitted effect.
    ///
    /// Opening Settings focuses Apply. Leaving Settings with Back or Apply
    /// restores focus to the Settings control on the Continue screen.
    pub fn handle(&mut self, action: Action) -> Option<Effect> {
        match self.page {
            Page::Continue { focus } => self.handle_continue(action, focus),
            Page::Settings { focus, draft } => self.handle_settings(action, focus, draft),
        }
    }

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

    fn enter_settings(&mut self) {
        self.page = Page::Settings {
            focus: SettingsControl::Apply,
            draft: self.settings,
        };
    }

    fn handle_settings(
        &mut self,
        action: Action,
        focus: SettingsControl,
        draft: Settings,
    ) -> Option<Effect> {
        match action {
            Action::Next | Action::Previous => {
                self.page = Page::Settings {
                    focus: match focus {
                        SettingsControl::Apply => SettingsControl::Back,
                        SettingsControl::Back => SettingsControl::Apply,
                    },
                    draft,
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

    fn return_to_continue(&mut self) {
        self.page = Page::Continue {
            focus: ContinueControl::Settings,
        };
    }
}
