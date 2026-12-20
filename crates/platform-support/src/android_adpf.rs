//! Android ADPF (Android Dynamic Performance Framework), CPU cluster affinity,
//! GameManager mode mapping, and display frame-rate helpers.
//!
//! Adapted from `iannitram/universal-libs` (commit
//! `b9766eba18fad132cf24f34225b66f62abd141dc`, MIT,
//! `Copyright (c) 2026 universal-libs contributors`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Minimum Android API level for `APerformanceHintManager` ADPF sessions.
pub const ADPF_MIN_API: i32 = 33;

/// Minimum Android API level for `APerformanceHint_setThreads`.
pub const SET_THREADS_MIN_API: i32 = 34;

/// Minimum Android API level for ADPF graphics pipeline mode hints.
pub const GRAPHICS_PIPELINE_MIN_API: i32 = 36;

/// Android ADPF capability tier selected from `ro.build.version.sdk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdpfPath {
    /// API < 33: ADPF unavailable; rely on standard scheduling.
    Unsupported,
    /// API 33: basic ADPF session and target-work-duration hints.
    BasicSession,
    /// API 34–35: ADPF session plus dynamic `setThreads` updates.
    SetThreads,
    /// API >= 36: ADPF session, `setThreads`, and graphics pipeline hints.
    GraphicsPipeline,
}

impl AdpfPath {
    /// Selects the highest ADPF capability tier supported at `sdk_int`.
    pub fn select(sdk_int: i32) -> Self {
        if sdk_int >= GRAPHICS_PIPELINE_MIN_API {
            Self::GraphicsPipeline
        } else if sdk_int >= SET_THREADS_MIN_API {
            Self::SetThreads
        } else if sdk_int >= ADPF_MIN_API {
            Self::BasicSession
        } else {
            Self::Unsupported
        }
    }

    /// Returns whether ADPF sessions can be opened on this API level.
    pub fn supports_session(self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    /// Returns whether `setThreads` is available on this API level.
    pub fn supports_set_threads(self) -> bool {
        matches!(self, Self::SetThreads | Self::GraphicsPipeline)
    }

    /// Returns whether graphics pipeline hints are available on this API level.
    pub fn supports_graphics_pipeline(self) -> bool {
        matches!(self, Self::GraphicsPipeline)
    }
}

/// Logical CPU cluster performance tier for big.LITTLE / prime-core SoCs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CpuClusterRole {
    /// Efficiency cores (lowest max frequency tier).
    Little,
    /// Performance / mid cores (intermediate max frequency tier).
    Middle,
    /// Prime / big cores (highest max frequency tier).
    Big,
}

/// Maps each CPU index's `cpuinfo_max_freq` (kHz) into a [`CpuClusterRole`].
///
/// Unknown entries (`None` or `0`) remain `None` unless filled with
/// [`fill_unknown_as_little`]. When all known CPUs share a single frequency,
/// they are classified as [`CpuClusterRole::Big`]. When two distinct tiers
/// exist, the lower is [`CpuClusterRole::Little`] and the higher is
/// [`CpuClusterRole::Big`]. With three or more distinct tiers, the lowest is
/// `Little`, the highest is `Big`, and all intermediates are `Middle`.
pub fn clusters_from_max_freqs(max_freqs_khz: &[Option<u64>]) -> Vec<Option<CpuClusterRole>> {
    let mut distinct: Vec<u64> = max_freqs_khz
        .iter()
        .filter_map(|f| f.filter(|&v| v > 0))
        .collect();
    distinct.sort_unstable();
    distinct.dedup();

    let (Some(&min_freq), Some(&max_freq)) = (distinct.first(), distinct.last()) else {
        return vec![None; max_freqs_khz.len()];
    };

    max_freqs_khz
        .iter()
        .map(|entry| {
            let freq = (*entry).filter(|&v| v > 0)?;
            if min_freq == max_freq || freq == max_freq {
                Some(CpuClusterRole::Big)
            } else if freq == min_freq {
                Some(CpuClusterRole::Little)
            } else {
                Some(CpuClusterRole::Middle)
            }
        })
        .collect()
}

/// Replaces any `None` cluster entry with [`CpuClusterRole::Little`].
pub fn fill_unknown_as_little(roles: &[Option<CpuClusterRole>]) -> Vec<CpuClusterRole> {
    roles
        .iter()
        .map(|r| r.unwrap_or(CpuClusterRole::Little))
        .collect()
}

/// Returns the sorted CPU indices assigned to `role`.
pub fn cpus_for_role(roles: &[CpuClusterRole], role: CpuClusterRole) -> Vec<usize> {
    roles
        .iter()
        .enumerate()
        .filter_map(|(idx, &r)| (r == role).then_some(idx))
        .collect()
}

/// Normalized Android `GameManager` mode hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameModeHint {
    /// Mode `0`: unsupported or unspecified.
    Unsupported,
    /// Mode `1`: standard balanced profile.
    Standard,
    /// Mode `2`: performance profile (favor higher clocks / throughput).
    Performance,
    /// Mode `3`: battery saver profile (favor lower power / frame rate).
    Battery,
    /// Mode `4`: user-custom profile.
    Custom,
}

impl GameModeHint {
    /// Maps an Android `GameManager.GAME_MODE_*` integer (`0..=4`).
    pub fn from_android_mode(mode: i32) -> Self {
        match mode {
            1 => Self::Standard,
            2 => Self::Performance,
            3 => Self::Battery,
            4 => Self::Custom,
            _ => Self::Unsupported,
        }
    }
}

/// Computes the frame budget in nanoseconds for a target display refresh rate.
///
/// Returns `None` when `hz` is non-finite or `<= 0.0`.
pub fn frame_budget_ns(hz: f32) -> Option<u64> {
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    let ns = (1_000_000_000.0f64 / f64::from(hz)).round();
    if ns >= 1.0 && ns <= u64::MAX as f64 {
        Some(ns as u64)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpf_path_selects_by_api_level() {
        assert_eq!(AdpfPath::select(31), AdpfPath::Unsupported);
        assert_eq!(AdpfPath::select(32), AdpfPath::Unsupported);
        assert_eq!(AdpfPath::select(33), AdpfPath::BasicSession);
        assert_eq!(AdpfPath::select(34), AdpfPath::SetThreads);
        assert_eq!(AdpfPath::select(35), AdpfPath::SetThreads);
        assert_eq!(AdpfPath::select(36), AdpfPath::GraphicsPipeline);
        assert_eq!(AdpfPath::select(37), AdpfPath::GraphicsPipeline);
        assert!(!AdpfPath::Unsupported.supports_session());
        assert!(AdpfPath::BasicSession.supports_session());
        assert!(!AdpfPath::BasicSession.supports_set_threads());
        assert!(AdpfPath::SetThreads.supports_set_threads());
        assert!(!AdpfPath::SetThreads.supports_graphics_pipeline());
        assert!(AdpfPath::GraphicsPipeline.supports_graphics_pipeline());
    }

    #[test]
    fn classifies_tri_cluster_and_dual_cluster_socs() {
        // 4 little, 3 mid, 1 prime, plus an unknown core
        let freqs = [
            Some(1_800_000),
            Some(1_800_000),
            Some(2_800_000),
            Some(2_800_000),
            Some(3_200_000),
            None,
        ];
        let raw = clusters_from_max_freqs(&freqs);
        assert_eq!(
            raw,
            vec![
                Some(CpuClusterRole::Little),
                Some(CpuClusterRole::Little),
                Some(CpuClusterRole::Middle),
                Some(CpuClusterRole::Middle),
                Some(CpuClusterRole::Big),
                None,
            ]
        );
        let filled = fill_unknown_as_little(&raw);
        assert_eq!(
            cpus_for_role(&filled, CpuClusterRole::Little),
            vec![0, 1, 5]
        );
        assert_eq!(cpus_for_role(&filled, CpuClusterRole::Middle), vec![2, 3]);
        assert_eq!(cpus_for_role(&filled, CpuClusterRole::Big), vec![4]);
    }

    #[test]
    fn uniform_and_all_unknown_clusters() {
        let uniform = clusters_from_max_freqs(&[Some(2_400_000), Some(2_400_000)]);
        assert_eq!(
            uniform,
            vec![Some(CpuClusterRole::Big), Some(CpuClusterRole::Big)]
        );
        let unknown = clusters_from_max_freqs(&[None, Some(0)]);
        assert_eq!(unknown, vec![None, None]);
    }

    #[test]
    fn game_mode_mapping_and_frame_budget() {
        assert_eq!(
            GameModeHint::from_android_mode(0),
            GameModeHint::Unsupported
        );
        assert_eq!(GameModeHint::from_android_mode(1), GameModeHint::Standard);
        assert_eq!(
            GameModeHint::from_android_mode(2),
            GameModeHint::Performance
        );
        assert_eq!(GameModeHint::from_android_mode(3), GameModeHint::Battery);
        assert_eq!(GameModeHint::from_android_mode(4), GameModeHint::Custom);
        assert_eq!(
            GameModeHint::from_android_mode(99),
            GameModeHint::Unsupported
        );

        assert_eq!(frame_budget_ns(60.0), Some(16_666_667));
        assert_eq!(frame_budget_ns(120.0), Some(8_333_333));
        assert_eq!(frame_budget_ns(0.0), None);
        assert_eq!(frame_budget_ns(f32::NAN), None);
    }
}
