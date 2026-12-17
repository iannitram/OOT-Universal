//! Supported architecture and platform target matrix (`TargetProfile`).
//!
//! ## Remaining / Implementation Guide (`U02`, `M12`, `M13`, `M17`)
//! - **Implemented today:** Validated `(Architecture, TargetPlatform)` pairs,
//!   `TargetFamily::{Desktop, Mobile}` classification, and authoritative
//!   `GraphicsBackend` (`Vulkan` vs `Metal`) + `UpscalerCapability` (`FsrVulkan` vs
//!   `MetalFxSpatial`/`MetalFxTemporal`) mappings (`U13`, `M12`, `M13`).
//! - **Missing:**
//!   1. **iOS device vs. simulator distinction (`U11`, `M17`):** Add an explicit target
//!      environment discriminator (`aarch64-apple-ios` vs `aarch64-apple-ios-sim`) if build
//!      or packaging callers need a single shared contract for Rust target triples.
//! - **Invariants to preserve:** Keep `oot-contracts` dependency-free and reject unsupported
//!   `(Architecture, TargetPlatform)` combinations fail-closed.

use std::fmt;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Architecture {
    X86_64,
    Aarch64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TargetPlatform {
    Linux,
    Windows,
    MacOS,
    IOS,
    Android,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TargetFamily {
    Desktop,
    Mobile,
}

/// Native graphics API targeted by a supported platform (`M12`, `M13`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum GraphicsBackend {
    /// Vulkan renderer backend (Linux, Windows, Android).
    Vulkan,
    /// Apple Metal renderer backend (macOS, iOS/iPadOS).
    Metal,
}

/// Platform-native upscaler capability supported by a target (`U13`, `M13`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UpscalerCapability {
    /// AMD FidelityFX Super Resolution (FSR) on Vulkan targets (Linux, Windows, Android).
    FsrVulkan,
    /// Apple MetalFX spatial upscaling (macOS, iOS/iPadOS).
    MetalFxSpatial,
    /// Apple MetalFX temporal upscaling (macOS, iOS/iPadOS).
    MetalFxTemporal,
}

/// An architecture/platform pair accepted by the project for development or probes.
///
/// This classification carries no Rust target triple, ABI, simulator/device
/// distinction, or runtime capability guarantee. Linux ARM64 is a portability
/// probe target. Choose an explicit compiler target for linking or packaging.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TargetProfile {
    architecture: Architecture,
    platform: TargetPlatform,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TargetProfileError {
    pub architecture: Architecture,
    pub platform: TargetPlatform,
}

impl fmt::Display for TargetProfileError {
    // Formats the unsupported `(architecture, platform)` pair diagnostic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unsupported target pair: {:?} on {:?}",
            self.architecture, self.platform
        )
    }
}

impl std::error::Error for TargetProfileError {}

impl TargetProfile {
    /// Constructs a [`TargetProfile`] if `(architecture, platform)` is in the
    /// project's supported target matrix; returns [`TargetProfileError`] otherwise.
    pub fn new(
        architecture: Architecture,
        platform: TargetPlatform,
    ) -> Result<Self, TargetProfileError> {
        let supported = match platform {
            TargetPlatform::Linux => {
                matches!(architecture, Architecture::X86_64 | Architecture::Aarch64)
            }
            TargetPlatform::Windows => architecture == Architecture::X86_64,
            TargetPlatform::MacOS | TargetPlatform::IOS | TargetPlatform::Android => {
                architecture == Architecture::Aarch64
            }
        };
        if !supported {
            return Err(TargetProfileError {
                architecture,
                platform,
            });
        }
        Ok(Self {
            architecture,
            platform,
        })
    }

    /// Returns the [`TargetProfile`] matching the compile-time host target, if supported.
    pub const fn current_host() -> Option<Self> {
        #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
        {
            Some(Self {
                architecture: Architecture::X86_64,
                platform: TargetPlatform::Linux,
            })
        }
        #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
        {
            Some(Self {
                architecture: Architecture::Aarch64,
                platform: TargetPlatform::Linux,
            })
        }
        #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
        {
            Some(Self {
                architecture: Architecture::X86_64,
                platform: TargetPlatform::Windows,
            })
        }
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        {
            Some(Self {
                architecture: Architecture::Aarch64,
                platform: TargetPlatform::MacOS,
            })
        }
        #[cfg(all(target_arch = "aarch64", target_os = "ios"))]
        {
            Some(Self {
                architecture: Architecture::Aarch64,
                platform: TargetPlatform::IOS,
            })
        }
        #[cfg(all(target_arch = "aarch64", target_os = "android"))]
        {
            Some(Self {
                architecture: Architecture::Aarch64,
                platform: TargetPlatform::Android,
            })
        }
        #[cfg(not(any(
            all(target_arch = "x86_64", target_os = "linux"),
            all(target_arch = "aarch64", target_os = "linux"),
            all(target_arch = "x86_64", target_os = "windows"),
            all(target_arch = "aarch64", target_os = "macos"),
            all(target_arch = "aarch64", target_os = "ios"),
            all(target_arch = "aarch64", target_os = "android"),
        )))]
        {
            None
        }
    }

    /// Returns the CPU architecture of this target profile.
    pub const fn architecture(self) -> Architecture {
        self.architecture
    }

    /// Returns the operating system platform of this target profile.
    pub const fn platform(self) -> TargetPlatform {
        self.platform
    }

    /// Classifies the platform into `Desktop` or `Mobile`.
    pub const fn family(self) -> TargetFamily {
        match self.platform {
            TargetPlatform::Linux | TargetPlatform::Windows | TargetPlatform::MacOS => {
                TargetFamily::Desktop
            }
            TargetPlatform::IOS | TargetPlatform::Android => TargetFamily::Mobile,
        }
    }

    /// Returns the native graphics API targeted by this platform.
    pub const fn graphics_backend(&self) -> GraphicsBackend {
        match self.platform {
            TargetPlatform::Linux | TargetPlatform::Windows | TargetPlatform::Android => {
                GraphicsBackend::Vulkan
            }
            TargetPlatform::MacOS | TargetPlatform::IOS => GraphicsBackend::Metal,
        }
    }

    /// Returns the platform-native upscalers supported by this target.
    pub const fn supported_upscalers(&self) -> &'static [UpscalerCapability] {
        match self.platform {
            TargetPlatform::Linux | TargetPlatform::Windows | TargetPlatform::Android => {
                &[UpscalerCapability::FsrVulkan]
            }
            TargetPlatform::MacOS | TargetPlatform::IOS => &[
                UpscalerCapability::MetalFxSpatial,
                UpscalerCapability::MetalFxTemporal,
            ],
        }
    }

    /// Returns `true` when `capability` is supported on this target platform.
    pub fn supports_upscaler(&self, capability: UpscalerCapability) -> bool {
        self.supported_upscalers().contains(&capability)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_architecture_and_platform_and_classifies_family() {
        let linux = TargetProfile::new(Architecture::Aarch64, TargetPlatform::Linux).unwrap();
        assert_eq!(linux.architecture(), Architecture::Aarch64);
        assert_eq!(linux.platform(), TargetPlatform::Linux);
        assert_eq!(linux.family(), TargetFamily::Desktop);

        let ios = TargetProfile::new(Architecture::Aarch64, TargetPlatform::IOS).unwrap();
        assert_eq!(ios.family(), TargetFamily::Mobile);
    }

    #[test]
    fn rejects_pairs_outside_current_target_matrix() {
        assert_eq!(
            TargetProfile::new(Architecture::X86_64, TargetPlatform::IOS),
            Err(TargetProfileError {
                architecture: Architecture::X86_64,
                platform: TargetPlatform::IOS
            })
        );
    }

    #[test]
    fn maps_vulkan_and_metal_backends_and_supported_upscalers() {
        for (arch, platform) in [
            (Architecture::X86_64, TargetPlatform::Linux),
            (Architecture::Aarch64, TargetPlatform::Linux),
            (Architecture::X86_64, TargetPlatform::Windows),
            (Architecture::Aarch64, TargetPlatform::Android),
        ] {
            let target = TargetProfile::new(arch, platform).unwrap();
            assert_eq!(target.graphics_backend(), GraphicsBackend::Vulkan);
            assert_eq!(
                target.supported_upscalers(),
                &[UpscalerCapability::FsrVulkan]
            );
            assert!(target.supports_upscaler(UpscalerCapability::FsrVulkan));
            assert!(!target.supports_upscaler(UpscalerCapability::MetalFxSpatial));
            assert!(!target.supports_upscaler(UpscalerCapability::MetalFxTemporal));
        }

        for platform in [TargetPlatform::MacOS, TargetPlatform::IOS] {
            let target = TargetProfile::new(Architecture::Aarch64, platform).unwrap();
            assert_eq!(target.graphics_backend(), GraphicsBackend::Metal);
            assert_eq!(
                target.supported_upscalers(),
                &[
                    UpscalerCapability::MetalFxSpatial,
                    UpscalerCapability::MetalFxTemporal,
                ]
            );
            assert!(!target.supports_upscaler(UpscalerCapability::FsrVulkan));
            assert!(target.supports_upscaler(UpscalerCapability::MetalFxSpatial));
            assert!(target.supports_upscaler(UpscalerCapability::MetalFxTemporal));
        }
    }
}
