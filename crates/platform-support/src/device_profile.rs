// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-platform device profiles and detection.
//!
//! Active 1.0 release scope (each with a controller):
//! - **Windows PC** (RTX 3090 Ti desktop);
//! - **SteamOS** (ROG Flow Z13 / handheld);
//! - **Android** (Samsung Galaxy Tab S12 `SM-X840` Mali and Google Pixel Fold Mali).
//!
//! **macOS** (`"mac"` profile) is **Post-1.0** — retained in code for future
//! support and not a 1.0 release gate. Adreno/Turnip helpers remain optional
//! library code, not a 1.0 requirement.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`, MIT), commits
//! `b4f4adfa06786d1d8b642afdcb12b8213b8432bf`,
//! `5c07e57466289c41d5272c94999bbaccc9c9635a`, and
//! `6667a5b64fefb5b578577559e9590c0a019f0042`
//! (`crates/universal-core/src/profile.rs`,
//! `crates/linux/src/lib.rs::is_steamos`).
//!
//! Lineage: `iannitram/Uncharted-Universal` (`52e8ea74fdbd`),
//! `iannitram/ACNH-Universal` (`b7cc8f74405e32454a227ebd36d80239091b688a`),
//! `iannitram/totk-native`, and `iannitram/potn-dev`
//! `reference/game-targets.md` (`potn-dev#384`).
//!
//! Pure `std`, zero `unsafe`, 1.0 focus: Windows PC, SteamOS, and Android Mali
//! (`mac` retained as Post-1.0).

use crate::device_targets::{self, DeviceClass, Signals, Target, TargetOs};

/// Standard supported frame-rate caps for all builtin device profiles.
pub const RATES: &[u32] = &[30, 60];

/// Hardware profile describing default presentation and target settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceProfile {
    /// Canonical lowercase identifier (for example `"amd-handheld"`).
    pub id: &'static str,
    /// Human-readable display name.
    pub name: &'static str,
    /// Short hardware family description.
    pub hardware: &'static str,
    /// Target operating system family.
    pub os: TargetOs,
    /// Device form-factor / thermal class.
    pub class: DeviceClass,
    /// Default vertical render resolution in pixels.
    pub render_height: u32,
    /// Optional default window dimensions `(width, height)` in pixels.
    pub window_size: Option<(u32, u32)>,
    /// Whether fullscreen presentation is enabled by default.
    pub fullscreen: bool,
    /// Whether FIFO presentation pacing is enabled by default.
    pub present_fifo: bool,
    /// Supported frame-rate caps.
    pub frame_rates: &'static [u32],
    /// Optional nominal power envelope label (for example `"20 W"`).
    pub power: &'static str,
}

impl DeviceProfile {
    /// Returns the default [`Target`] (`fps` and `render_height`) for this profile.
    pub const fn target(&self) -> Target {
        Target {
            fps: self.default_frame_rate(),
            render_height: self.render_height,
        }
    }

    /// Returns the default frame-rate cap for this profile from its [`DeviceClass`].
    pub const fn default_frame_rate(&self) -> u32 {
        device_targets::target(self.class).fps
    }
}

/// Builtin device profiles across modeled operating systems.
///
/// Active 1.0 targets cover Windows PC (RTX 3090 Ti desktop), SteamOS (ROG Flow Z13 /
/// handheld), and Android Mali (Samsung Galaxy Tab S12 `SM-X840` & Google Pixel Fold),
/// each with a controller. The `"mac"` profile is retained as Post-1.0.
const BUILTIN_PROFILES: [DeviceProfile; 8] = [
    DeviceProfile {
        id: "amd-handheld",
        name: "AMD handheld",
        hardware: "SteamOS / Linux x86_64 handheld APU",
        os: TargetOs::Linux,
        class: DeviceClass::Computer,
        render_height: 720,
        window_size: Some((1280, 800)),
        fullscreen: true,
        present_fifo: true,
        frame_rates: RATES,
        power: "20 W",
    },
    DeviceProfile {
        id: "strix-halo-tablet",
        name: "Large-APU x86 tablet",
        hardware: "SteamOS / Linux x86_64 large-APU tablet",
        os: TargetOs::Linux,
        class: DeviceClass::Computer,
        render_height: 1080,
        window_size: Some((2560, 1600)),
        fullscreen: true,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
    DeviceProfile {
        id: "desktop",
        name: "Windows desktop",
        hardware: "Windows 11 x86_64 desktop GPU",
        os: TargetOs::Windows,
        class: DeviceClass::Computer,
        render_height: 1080,
        window_size: None,
        fullscreen: false,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
    DeviceProfile {
        id: "mac",
        name: "macOS Apple Silicon (Post-1.0)",
        hardware: "macOS arm64 Apple Silicon (Post-1.0)",
        os: TargetOs::Mac,
        class: DeviceClass::Computer,
        render_height: 1080,
        window_size: None,
        fullscreen: false,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
    DeviceProfile {
        id: "android",
        name: "Android",
        hardware: "Android arm64-v8a device",
        os: TargetOs::Android,
        class: DeviceClass::Phone,
        render_height: 720,
        window_size: None,
        fullscreen: true,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
    DeviceProfile {
        id: "android-phone",
        name: "Android phone",
        hardware: "Android arm64-v8a phone",
        os: TargetOs::Android,
        class: DeviceClass::Phone,
        render_height: 720,
        window_size: None,
        fullscreen: true,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
    DeviceProfile {
        id: "android-tablet",
        name: "Android tablet",
        hardware: "Android arm64-v8a tablet",
        os: TargetOs::Android,
        class: DeviceClass::Tablet,
        render_height: 1080,
        window_size: None,
        fullscreen: true,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
    DeviceProfile {
        id: "android-foldable",
        name: "Android foldable",
        hardware: "Android arm64-v8a foldable",
        os: TargetOs::Android,
        class: DeviceClass::Foldable,
        render_height: 720,
        window_size: None,
        fullscreen: true,
        present_fifo: true,
        frame_rates: RATES,
        power: "",
    },
];

/// Returns `true` when `os_release` contents identify SteamOS (`ID=steamos`).
pub fn is_steamos(os_release: &str) -> bool {
    os_release.lines().any(|raw| {
        let line = raw.trim();
        let Some(value) = line.strip_prefix("ID=") else {
            return false;
        };
        let cleaned = value.trim_matches(|c| c == '"' || c == '\'');
        cleaned.eq_ignore_ascii_case("steamos")
    })
}

/// Returns `true` when `cpu_model` matches a known handheld x86 APU model string.
pub fn is_handheld_cpu(cpu_model: &str) -> bool {
    let lower = cpu_model.to_ascii_lowercase();
    lower.contains("amd custom apu")
        || lower.contains("z1 extreme")
        || lower.contains("z2 extreme")
        || lower.contains("ryzen z1")
        || lower.contains("ryzen z2")
        || lower.contains("7840u")
        || lower.contains("8840u")
        || lower.contains("hx 370")
}

/// Returns `true` when `cpu_model` matches a large-APU tablet processor.
fn is_large_apu_cpu(cpu_model: &str) -> bool {
    let lower = cpu_model.to_ascii_lowercase();
    lower.contains("ai max") || lower.contains("strix halo") || lower.contains("395")
}

/// Returns the complete slice of builtin [`DeviceProfile`] entries
/// (including `"mac"`, retained as Post-1.0).
pub fn builtin() -> &'static [DeviceProfile] {
    &BUILTIN_PROFILES
}

/// Looks up a builtin [`DeviceProfile`] by its exact canonical `id`.
pub fn by_id(id: &str) -> Option<&'static DeviceProfile> {
    BUILTIN_PROFILES.iter().find(|p| p.id == id)
}

/// Selects the best builtin profile from operating system and CPU model string.
pub fn detect(os: TargetOs, cpu_model: &str) -> &'static DeviceProfile {
    detect_with_os_release(os, cpu_model, "")
}

/// Selects the best builtin profile from operating system, CPU model, and
/// `/etc/os-release` text.
pub fn detect_with_os_release(
    os: TargetOs,
    cpu_model: &str,
    os_release: &str,
) -> &'static DeviceProfile {
    let id = match os {
        TargetOs::Linux => {
            if is_large_apu_cpu(cpu_model) {
                "strix-halo-tablet"
            } else {
                let _ = is_handheld_cpu(cpu_model) || is_steamos(os_release);
                "amd-handheld"
            }
        }
        TargetOs::Windows => "desktop",
        TargetOs::Mac => "mac",
        TargetOs::Android => "android",
    };
    by_id(id).unwrap_or(&BUILTIN_PROFILES[0])
}

/// Selects the best builtin profile using OS, CPU model, `/etc/os-release`, and
/// runtime form-factor [`Signals`].
pub fn for_device(
    os: TargetOs,
    cpu_model: &str,
    os_release: &str,
    signals: Signals,
) -> &'static DeviceProfile {
    if os == TargetOs::Android {
        let id = match device_targets::classify(os, signals) {
            DeviceClass::Tablet => "android-tablet",
            DeviceClass::Foldable => "android-foldable",
            DeviceClass::Phone | DeviceClass::Computer => "android-phone",
        };
        if let Some(profile) = by_id(id) {
            return profile;
        }
    }
    detect_with_os_release(os, cpu_model, os_release)
}
