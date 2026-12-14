//! The single controller input the launcher understands.

use oot_contracts::launcher_focus::Action as FocusAction;
use oot_contracts::{AboutAction, PageNavAction, SavesAction, SettingsAction, SetupAction};

/// One controller or keyboard press, already reduced to intent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    Confirm,
    Back,
    /// Opens Settings, or closes it again when already open.
    Menu,
    /// Next top-level page (right shoulder).
    PageNext,
    /// Previous top-level page (left shoulder).
    PagePrev,
}

impl Nav {
    /// Up and Left move focus backwards; Down and Right move it forwards.
    const fn step(self) -> Option<bool> {
        match self {
            Self::Up | Self::Left => Some(false),
            Self::Down | Self::Right => Some(true),
            _ => None,
        }
    }

    /// Mapping onto the Continue and Settings focus model.
    pub const fn focus_action(self) -> Option<FocusAction> {
        match self {
            Self::Confirm => Some(FocusAction::Confirm),
            Self::Back => Some(FocusAction::Back),
            _ => match self.step() {
                Some(true) => Some(FocusAction::Next),
                Some(false) => Some(FocusAction::Previous),
                None => None,
            },
        }
    }

    /// Mapping onto the Saves page model.
    pub const fn saves_action(self) -> Option<SavesAction> {
        match self {
            Self::Confirm => Some(SavesAction::Confirm),
            Self::Back => Some(SavesAction::Back),
            _ => match self.step() {
                Some(true) => Some(SavesAction::Next),
                Some(false) => Some(SavesAction::Previous),
                None => None,
            },
        }
    }

    /// Mapping onto the About page model.
    pub const fn about_action(self) -> Option<AboutAction> {
        match self {
            Self::Confirm => Some(AboutAction::Confirm),
            Self::Back => Some(AboutAction::Back),
            _ => match self.step() {
                Some(true) => Some(AboutAction::Next),
                Some(false) => Some(AboutAction::Previous),
                None => None,
            },
        }
    }

    /// Mapping onto the Setup page model.
    pub const fn setup_action(self) -> Option<SetupAction> {
        match self {
            Self::Confirm => Some(SetupAction::Confirm),
            Self::Back => Some(SetupAction::Back),
            _ => match self.step() {
                Some(true) => Some(SetupAction::Next),
                Some(false) => Some(SetupAction::Previous),
                None => None,
            },
        }
    }

    /// Mapping onto the per-field Settings page model.
    pub const fn settings_action(self) -> Option<SettingsAction> {
        match self {
            Self::Up => Some(SettingsAction::PreviousField),
            Self::Down => Some(SettingsAction::NextField),
            Self::Left => Some(SettingsAction::Decrement),
            Self::Right => Some(SettingsAction::Increment),
            Self::Confirm => Some(SettingsAction::Confirm),
            Self::Back => Some(SettingsAction::Back),
            Self::Menu | Self::PageNext | Self::PagePrev => None,
        }
    }

    /// Mapping onto top-level page switching. Only the shoulders switch pages
    /// directly; Back leaves a page through that page's own model.
    pub const fn page_action(self) -> Option<PageNavAction> {
        match self {
            Self::PageNext => Some(PageNavAction::NextPage),
            Self::PagePrev => Some(PageNavAction::PreviousPage),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_share_one_step_mapping() {
        for (nav, next) in [
            (Nav::Up, false),
            (Nav::Left, false),
            (Nav::Down, true),
            (Nav::Right, true),
        ] {
            assert_eq!(
                nav.focus_action(),
                Some(if next {
                    FocusAction::Next
                } else {
                    FocusAction::Previous
                })
            );
            assert_eq!(
                nav.saves_action(),
                Some(if next {
                    SavesAction::Next
                } else {
                    SavesAction::Previous
                })
            );
            assert_eq!(
                nav.about_action(),
                Some(if next {
                    AboutAction::Next
                } else {
                    AboutAction::Previous
                })
            );
            assert_eq!(nav.page_action(), None);
        }
    }

    #[test]
    fn shoulders_and_menu_never_reach_page_models() {
        for nav in [Nav::PageNext, Nav::PagePrev, Nav::Menu] {
            assert_eq!(nav.focus_action(), None);
            assert_eq!(nav.saves_action(), None);
            assert_eq!(nav.about_action(), None);
        }
        assert_eq!(Nav::PageNext.page_action(), Some(PageNavAction::NextPage));
        assert_eq!(
            Nav::PagePrev.page_action(),
            Some(PageNavAction::PreviousPage)
        );
    }
}
