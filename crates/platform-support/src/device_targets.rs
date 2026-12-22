// SPDX-License-Identifier: MIT
//! Cross-platform device class classification and default frame/resolution targets.
//!
//! Active 1.0 release platforms and devices (each with a controller):
//! - **Windows PC** (RTX 3090 Ti desktop);
//! - **SteamOS** (ROG Flow Z13 / handheld);
//! - **Android** (Samsung Galaxy Tab S12 `SM-X840` Mali and Google Pixel Fold Mali).
//!
//! **macOS** (`TargetOs::Mac`) is **Post-1.0** — retained in code for future
//! support and not a 1.0 release gate. Optional Adreno/Turnip helpers elsewhere
//! in this crate remain library code, not a 1.0 requirement.
//!
//! Adapted from `iannitram/universal-libs` commit
//! `4bdfc1aac0d6ca476216d51ee42db6c4516c44b6` (MIT)
//! (lineage `iannitram/ACNH-Universal` `runtime/src/device_class.h`,
//! `tests/device_class_test.cpp`, `crates/core/src/platform.rs`,
//! `crates/runtime/src/config.rs` @ `b7cc8f74405e32454a227ebd36d80239091b688a`;
//! target table from `iannitram/potn-dev` `reference/game-targets.md`,
//! `2026-12-03`, `potn-dev#384`).
//!
//! Copyright (c) 2026 iannitram
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Minimum `smallestScreenWidthDp` for an Android device without a hinge sensor
/// to be classified as [`AndroidDeviceClass::Tablet`].
pub const TABLET_MIN_DP: i32 = 600;

/// Android `PackageManager` system feature name indicating a foldable hinge sensor.
pub const HINGE_FEATURE: &str = "android.hardware.sensor.hinge_angle";

/// Operating system families modeled by OOT-Universal.
///
/// Active 1.0 targets are `Windows`, `Linux` (SteamOS), and `Android`;
/// `Mac` is Post-1.0 (retained for future support, not a 1.0 release gate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOs {
    /// Desktop/handheld Linux (`SteamOS` / ROG Flow Z13 / standard Linux `x86_64`).
    Linux,
    /// Desktop Windows 11 (`x86_64`, RTX 3090 Ti desktop target).
    Windows,
    /// Post-1.0: Apple Silicon macOS (`arm64`, retained for future support).
    Mac,
    /// Android (`arm64-v8a` phone, foldable, or tablet; Mali Tab S12 `SM-X840` & Pixel Fold).
    Android,
}

impl TargetOs {
    /// All four modeled operating systems (1.0 gates: `Linux`, `Windows`, `Android`; `Mac` Post-1.0).
    pub const ALL: [TargetOs; 4] = [
        TargetOs::Linux,
        TargetOs::Windows,
        TargetOs::Mac,
        TargetOs::Android,
    ];

    /// Returns `true` for desktop/handheld computer platforms (`Linux`, `Windows`, `Mac`).
    pub const fn is_computer(self) -> bool {
        matches!(self, TargetOs::Linux | TargetOs::Windows | TargetOs::Mac)
    }

    /// Returns the lowercase canonical identifier string for this OS.
    pub const fn key(self) -> &'static str {
        match self {
            TargetOs::Linux => "linux",
            TargetOs::Windows => "windows",
            TargetOs::Mac => "mac",
            TargetOs::Android => "android",
        }
    }
}

/// Android hardware form-factor classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AndroidDeviceClass {
    /// Standard handheld phone (`smallest_dp < TABLET_MIN_DP` and no hinge).
    Phone,
    /// Foldable device reporting [`HINGE_FEATURE`].
    Foldable,
    /// Tablet (`smallest_dp >= TABLET_MIN_DP` and no hinge).
    Tablet,
}

/// Classifies an Android device from `smallestScreenWidthDp` and whether it
/// exposes [`HINGE_FEATURE`].
///
/// Hinge presence takes precedence over screen width so unfolded foldables
/// remain classified as [`AndroidDeviceClass::Foldable`].
pub const fn classify_android(smallest_dp: i32, hinge: bool) -> AndroidDeviceClass {
    if hinge {
        AndroidDeviceClass::Foldable
    } else if smallest_dp >= TABLET_MIN_DP {
        AndroidDeviceClass::Tablet
    } else {
        AndroidDeviceClass::Phone
    }
}

/// Cross-platform performance/form-factor class used to choose default targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeviceClass {
    /// Desktop or handheld PC (`Linux`, `Windows`, `Mac`).
    Computer,
    /// Large-screen Android tablet.
    Tablet,
    /// Android foldable device.
    Foldable,
    /// Android phone.
    Phone,
}

impl DeviceClass {
    /// All four device classes ordered from largest to smallest thermal envelope.
    pub const ALL: [DeviceClass; 4] = [
        DeviceClass::Computer,
        DeviceClass::Tablet,
        DeviceClass::Foldable,
        DeviceClass::Phone,
    ];

    /// Returns the lowercase canonical name for this device class.
    pub const fn name(self) -> &'static str {
        match self {
            DeviceClass::Computer => "computer",
            DeviceClass::Tablet => "tablet",
            DeviceClass::Foldable => "foldable",
            DeviceClass::Phone => "phone",
        }
    }

    /// Parses a lowercase device class name returned by [`DeviceClass::name`].
    pub fn from_name(name: &str) -> Option<DeviceClass> {
        DeviceClass::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// Platform-specific hardware signals supplied to [`classify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Signals {
    /// No additional form-factor signals required (e.g., computer OSes).
    None,
    /// Android screen-width and hinge-sensor signals.
    Android {
        /// `Configuration.smallestScreenWidthDp`.
        smallest_dp: i32,
        /// Whether [`HINGE_FEATURE`] is present.
        hinge: bool,
    },
}

/// Resolves a [`DeviceClass`] from `os` and optional platform `signals`.
pub fn classify(os: TargetOs, signals: Signals) -> DeviceClass {
    if os.is_computer() {
        return DeviceClass::Computer;
    }
    match (os, signals) {
        (TargetOs::Android, Signals::Android { smallest_dp, hinge }) => {
            match classify_android(smallest_dp, hinge) {
                AndroidDeviceClass::Phone => DeviceClass::Phone,
                AndroidDeviceClass::Foldable => DeviceClass::Foldable,
                AndroidDeviceClass::Tablet => DeviceClass::Tablet,
            }
        }
        _ => DeviceClass::Phone,
    }
}

/// Default frame-rate and vertical render-resolution target for a [`DeviceClass`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Target {
    /// Target frames per second.
    pub fps: u32,
    /// Target vertical render height in pixels.
    pub render_height: u32,
}

/// Default 60 FPS / 1080p target for computers and tablets.
pub const TARGET_60_1080: Target = Target {
    fps: 60,
    render_height: 1080,
};

/// Default 30 FPS / 720p target for phones and foldables.
pub const TARGET_30_720: Target = Target {
    fps: 30,
    render_height: 720,
};

/// Returns the default [`Target`] for `class`.
pub const fn target(class: DeviceClass) -> Target {
    match class {
        DeviceClass::Computer | DeviceClass::Tablet => TARGET_60_1080,
        DeviceClass::Foldable | DeviceClass::Phone => TARGET_30_720,
    }
}

/// Overridable table of [`Target`] defaults keyed by [`DeviceClass`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Targets {
    computer: Target,
    tablet: Target,
    foldable: Target,
    phone: Target,
}

impl Default for Targets {
    fn default() -> Self {
        Targets {
            computer: target(DeviceClass::Computer),
            tablet: target(DeviceClass::Tablet),
            foldable: target(DeviceClass::Foldable),
            phone: target(DeviceClass::Phone),
        }
    }
}

impl Targets {
    /// Returns a copy of `self` with `class` overridden to `target`.
    pub fn with(mut self, class: DeviceClass, target: Target) -> Self {
        *self.slot(class) = target;
        self
    }

    /// Returns the configured [`Target`] for `class`.
    pub fn target(&self, class: DeviceClass) -> Target {
        match class {
            DeviceClass::Computer => self.computer,
            DeviceClass::Tablet => self.tablet,
            DeviceClass::Foldable => self.foldable,
            DeviceClass::Phone => self.phone,
        }
    }

    fn slot(&mut self, class: DeviceClass) -> &mut Target {
        match class {
            DeviceClass::Computer => &mut self.computer,
            DeviceClass::Tablet => &mut self.tablet,
            DeviceClass::Foldable => &mut self.foldable,
            DeviceClass::Phone => &mut self.phone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_os_covers_four_active_platforms() {
        assert_eq!(TargetOs::ALL.len(), 4);
        assert!(TargetOs::Linux.is_computer());
        assert!(TargetOs::Windows.is_computer());
        assert!(TargetOs::Mac.is_computer());
        assert!(!TargetOs::Android.is_computer());
        assert_eq!(
            TargetOs::ALL.map(TargetOs::key),
            ["linux", "windows", "mac", "android"]
        );
    }

    #[test]
    fn android_classification_and_hinge_precedence() {
        assert_eq!(classify_android(360, false), AndroidDeviceClass::Phone);
        assert_eq!(classify_android(599, false), AndroidDeviceClass::Phone);
        assert_eq!(classify_android(600, false), AndroidDeviceClass::Tablet);
        assert_eq!(classify_android(840, false), AndroidDeviceClass::Tablet);
        assert_eq!(classify_android(840, true), AndroidDeviceClass::Foldable);
        assert_eq!(classify_android(360, true), AndroidDeviceClass::Foldable);

        assert_eq!(
            classify(TargetOs::Linux, Signals::None),
            DeviceClass::Computer
        );
        assert_eq!(
            classify(
                TargetOs::Android,
                Signals::Android {
                    smallest_dp: 840,
                    hinge: true
                }
            ),
            DeviceClass::Foldable
        );
        assert_eq!(
            classify(TargetOs::Android, Signals::None),
            DeviceClass::Phone
        );
    }

    #[test]
    fn device_class_names_and_target_overrides_round_trip() {
        for class in DeviceClass::ALL {
            assert_eq!(DeviceClass::from_name(class.name()), Some(class));
        }
        assert_eq!(DeviceClass::from_name("unknown"), None);

        let defaults = Targets::default();
        assert_eq!(defaults.target(DeviceClass::Computer), TARGET_60_1080);
        assert_eq!(defaults.target(DeviceClass::Tablet), TARGET_60_1080);
        assert_eq!(defaults.target(DeviceClass::Foldable), TARGET_30_720);
        assert_eq!(defaults.target(DeviceClass::Phone), TARGET_30_720);

        let custom = Target {
            fps: 60,
            render_height: 720,
        };
        let overridden = defaults.with(DeviceClass::Foldable, custom);
        assert_eq!(overridden.target(DeviceClass::Foldable), custom);
        assert_eq!(overridden.target(DeviceClass::Phone), TARGET_30_720);
    }
}
