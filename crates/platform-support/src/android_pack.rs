// SPDX-License-Identifier: MIT
// Adapted from BananaNative's PackPolicy.java at
// ba6094da4407247cba31e546ea7d51a747a11a0a.
// The opt-in lifecycle policy also follows PackPolicy.java at
// 100f810d712b6d45ca1aa7a13cc2fcb4fbef950a.
// See licenses/banananative-MIT.txt for the upstream copyright and permission notice.

const MIN_BATTERY_PERCENT: i32 = 20;
const SEVERE_THERMAL_STATUS: i32 = 3;
const CRITICAL_THERMAL_STATUS: i32 = 4;
const SHUTDOWN_THERMAL_STATUS: i32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackDecision {
    WaitForCharge,
    Run { workers: usize },
}

/// Lifecycle-aware result for callers that can observe whether a game is active.
///
/// This is a separate, opt-in contract: [`AndroidPackReadings::decide`] keeps
/// its existing behavior for current callers. Android still owns pausing,
/// persistence, and resuming the build job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackLifecycleDecision {
    WaitForGameExit,
    WaitForCharge,
    WaitForCooldown,
    Run { workers: usize },
}

/// Decides whether and how to start the next local build step.
///
/// Readings outside Android's documented ranges and absent readings are
/// treated as unknown. An unknown battery level cannot trigger a charge wait,
/// and an unknown thermal status leaves the requested worker count in effect.
///
/// The caller supplies fresh readings at step boundaries. Android retains
/// control of service and process shutdown even when this policy returns Run.
pub fn decide_pack_step(
    battery_percent: Option<i32>,
    charging: bool,
    thermal_status: Option<i32>,
    requested_workers: usize,
) -> PackDecision {
    if !charging && battery_percent.is_some_and(|level| (0..MIN_BATTERY_PERCENT).contains(&level)) {
        return PackDecision::WaitForCharge;
    }
    let hot = thermal_status
        .is_some_and(|level| (SEVERE_THERMAL_STATUS..=SHUTDOWN_THERMAL_STATUS).contains(&level));
    PackDecision::Run {
        workers: if hot { 1 } else { requested_workers.max(1) },
    }
}

/// Raw values read at the Android platform boundary.
///
/// `battery_level` and `battery_scale` correspond to
/// `BatteryManager.EXTRA_LEVEL` and `EXTRA_SCALE` from
/// `Intent.ACTION_BATTERY_CHANGED`. `battery_status` corresponds to
/// `EXTRA_STATUS`: Android defines 2 as charging, 5 as full, 3 as
/// discharging, and 4 as not charging. Status 1 (`BATTERY_STATUS_UNKNOWN`),
/// absent status, and unrecognized values leave the charge state unknown.
/// A low-battery pause requires a known discharging or not-charging status.
///
/// `thermal_status` is obtained from `PowerManager.getCurrentThermalStatus`,
/// available from API 29. Below API 29, pass `None` to keep the requested
/// worker count (with a minimum of one) when battery policy allows a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidPackReadings {
    pub battery_level: Option<i32>,
    pub battery_scale: Option<i32>,
    pub battery_status: Option<i32>,
    pub thermal_status: Option<i32>,
}

impl AndroidPackReadings {
    /// Applies Android framework readings to the existing build-step policy.
    ///
    /// Battery percentages are rounded down before applying the policy.
    /// Widening before multiplication keeps all `i32` inputs safe. Invalid
    /// and absent values stay unknown.
    pub fn decide(self, requested_workers: usize) -> PackDecision {
        // Widen to i64 before multiplying by 100 so arbitrary framework values cannot overflow.
        let battery_percent = match (self.battery_level, self.battery_scale) {
            (Some(level), Some(scale)) if scale > 0 && level >= 0 && level <= scale => {
                Some((i64::from(level) * 100 / i64::from(scale)) as i32)
            }
            _ => None,
        };

        // Android BatteryManager: 2=CHARGING, 5=FULL, 3=DISCHARGING, 4=NOT_CHARGING.
        let charging = match self.battery_status {
            Some(2 | 5) => Some(true),
            Some(3 | 4) => Some(false),
            _ => None,
        };
        let thermal_status = self
            .thermal_status
            .filter(|status| (0..=SHUTDOWN_THERMAL_STATUS).contains(status));

        // The legacy policy accepts a bool. Unknown charging state is
        // conservatively represented by no battery percentage, avoiding a
        // false wait while retaining the policy's established behavior.
        decide_pack_step(
            if charging.is_some() {
                battery_percent
            } else {
                None
            },
            charging.unwrap_or(false),
            thermal_status,
            requested_workers,
        )
    }

    /// Adds the peer's game and critical-thermal gates without changing the
    /// established [`Self::decide`] contract. The caller supplies a fresh
    /// `game_running` observation at a build-step boundary, whether the prior
    /// step was held for thermal status, and whether the user continued through
    /// a remaining severe hold. The caller is responsible for job persistence
    /// and retry after Android lifecycle interruption.
    ///
    /// A running game takes precedence. Otherwise critical-or-higher thermal
    /// status waits for cooldown and cannot be overridden. A prior thermal hold
    /// continues at severe unless `allow_severe_override` is true. An unheld
    /// severe reading keeps the existing one-worker behavior; low battery
    /// retains the existing rule. Missing or out-of-range framework values are
    /// treated as unknown exactly as by [`Self::decide`]; they do not preserve
    /// a thermal hold on their own.
    pub fn decide_with_lifecycle(
        self,
        game_running: bool,
        thermal_hold_active: bool,
        allow_severe_override: bool,
        requested_workers: usize,
    ) -> PackLifecycleDecision {
        if game_running {
            return PackLifecycleDecision::WaitForGameExit;
        }

        let thermal_status = self
            .thermal_status
            .filter(|status| (0..=SHUTDOWN_THERMAL_STATUS).contains(status));
        // Critical/shutdown thermal status never permits override; severe holds wait unless overridden.
        if thermal_status.is_some_and(|status| status >= CRITICAL_THERMAL_STATUS)
            || (thermal_hold_active
                && !allow_severe_override
                && thermal_status.is_some_and(|status| status >= SEVERE_THERMAL_STATUS))
        {
            return PackLifecycleDecision::WaitForCooldown;
        }

        match self.decide(requested_workers) {
            PackDecision::WaitForCharge => PackLifecycleDecision::WaitForCharge,
            PackDecision::Run { workers } => PackLifecycleDecision::Run { workers },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_on_low_battery_only_when_not_charging() {
        assert_eq!(
            decide_pack_step(Some(19), false, Some(3), 4),
            PackDecision::WaitForCharge
        );
        assert_eq!(
            decide_pack_step(Some(19), true, Some(3), 4),
            PackDecision::Run { workers: 1 }
        );
        assert_eq!(
            decide_pack_step(Some(20), false, Some(2), 4),
            PackDecision::Run { workers: 4 }
        );
    }

    #[test]
    fn reduces_worker_count_from_severe_through_shutdown() {
        for status in 3..=6 {
            assert_eq!(
                decide_pack_step(Some(90), false, Some(status), 8),
                PackDecision::Run { workers: 1 }
            );
        }
    }

    #[test]
    fn unknown_readings_do_not_trigger_a_false_pause_or_thermal_state() {
        for (battery, thermal) in [(None, None), (Some(-1), Some(-1)), (Some(101), Some(7))] {
            assert_eq!(
                decide_pack_step(battery, false, thermal, 4),
                PackDecision::Run { workers: 4 }
            );
        }
        assert_eq!(
            decide_pack_step(None, false, None, 0),
            PackDecision::Run { workers: 1 }
        );
    }

    fn readings(
        level: Option<i32>,
        scale: Option<i32>,
        status: Option<i32>,
        thermal: Option<i32>,
    ) -> AndroidPackReadings {
        AndroidPackReadings {
            battery_level: level,
            battery_scale: scale,
            battery_status: status,
            thermal_status: thermal,
        }
    }

    #[test]
    fn android_status_and_battery_threshold_are_adapted() {
        assert_eq!(
            readings(Some(19), Some(100), Some(3), Some(0)).decide(4),
            PackDecision::WaitForCharge
        );
        assert_eq!(
            readings(Some(19), Some(100), Some(2), Some(0)).decide(4),
            PackDecision::Run { workers: 4 }
        );
        assert_eq!(
            readings(Some(19), Some(100), Some(5), Some(0)).decide(4),
            PackDecision::Run { workers: 4 }
        );
        assert_eq!(
            readings(Some(20), Some(100), Some(4), Some(0)).decide(4),
            PackDecision::Run { workers: 4 }
        );
        assert_eq!(
            readings(Some(199), Some(1000), Some(4), Some(0)).decide(4),
            PackDecision::WaitForCharge
        );
        assert_eq!(
            readings(Some(200), Some(1000), Some(4), Some(0)).decide(4),
            PackDecision::Run { workers: 4 }
        );
    }

    #[test]
    fn invalid_or_unknown_framework_values_do_not_pause_builds() {
        for sample in [
            readings(None, Some(100), Some(3), Some(0)),
            readings(Some(10), None, Some(3), Some(0)),
            readings(Some(-1), Some(100), Some(3), Some(0)),
            readings(Some(101), Some(100), Some(3), Some(0)),
            readings(Some(0), Some(0), Some(3), Some(0)),
            readings(Some(0), Some(i32::MIN), Some(3), Some(0)),
            readings(Some(i32::MIN), Some(i32::MAX), Some(3), Some(0)),
            readings(Some(0), Some(100), None, Some(0)),
            readings(Some(0), Some(100), Some(1), Some(0)),
            readings(Some(0), Some(100), Some(99), Some(0)),
        ] {
            assert_eq!(sample.decide(4), PackDecision::Run { workers: 4 });
        }
        assert_eq!(
            readings(Some(90), Some(100), Some(3), None).decide(4),
            PackDecision::Run { workers: 4 }
        );
        assert_eq!(
            readings(Some(90), Some(100), Some(3), Some(7)).decide(4),
            PackDecision::Run { workers: 4 }
        );
    }

    #[test]
    fn arbitrary_i32_battery_inputs_use_overflow_safe_integer_math() {
        assert_eq!(
            readings(Some(i32::MAX), Some(i32::MAX), Some(4), Some(0)).decide(3),
            PackDecision::Run { workers: 3 }
        );
        assert_eq!(
            readings(Some(i32::MAX), Some(i32::MAX - 1), Some(4), Some(0)).decide(3),
            PackDecision::Run { workers: 3 }
        );
    }

    #[test]
    fn android_thermal_statuses_apply_existing_worker_policy() {
        for status in 3..=6 {
            assert_eq!(
                readings(Some(90), Some(100), Some(4), Some(status)).decide(8),
                PackDecision::Run { workers: 1 }
            );
        }
        assert_eq!(
            readings(Some(90), Some(100), Some(4), Some(2)).decide(8),
            PackDecision::Run { workers: 8 }
        );
        // Missing thermal status is the expected representation below API 29.
        assert_eq!(
            readings(Some(90), Some(100), Some(4), None).decide(8),
            PackDecision::Run { workers: 8 }
        );
        assert_eq!(
            readings(Some(19), Some(100), Some(3), None).decide(8),
            PackDecision::WaitForCharge
        );
        assert_eq!(
            readings(Some(19), Some(100), Some(1), Some(3)).decide(8),
            PackDecision::Run { workers: 1 }
        );
    }

    #[test]
    fn lifecycle_policy_is_opt_in_and_orders_game_thermal_and_battery_gates() {
        let active_low_battery_hot = readings(Some(10), Some(100), Some(4), Some(6));
        assert_eq!(
            active_low_battery_hot.decide_with_lifecycle(true, false, false, 8),
            PackLifecycleDecision::WaitForGameExit
        );
        assert_eq!(
            active_low_battery_hot.decide_with_lifecycle(false, false, false, 8),
            PackLifecycleDecision::WaitForCooldown
        );
        assert_eq!(
            readings(Some(19), Some(100), Some(4), Some(3))
                .decide_with_lifecycle(false, false, false, 8),
            PackLifecycleDecision::WaitForCharge
        );
        assert_eq!(
            readings(Some(90), Some(100), Some(4), Some(3))
                .decide_with_lifecycle(false, false, false, 8),
            PackLifecycleDecision::Run { workers: 1 }
        );
        assert_eq!(
            readings(Some(90), Some(100), Some(4), None)
                .decide_with_lifecycle(false, false, false, 8),
            PackLifecycleDecision::Run { workers: 8 }
        );
        let severe = readings(Some(90), Some(100), Some(4), Some(3));
        assert_eq!(
            severe.decide_with_lifecycle(false, true, false, 8),
            PackLifecycleDecision::WaitForCooldown
        );
        assert_eq!(
            severe.decide_with_lifecycle(false, true, true, 8),
            PackLifecycleDecision::Run { workers: 1 }
        );
        for status in [5, 6] {
            assert_eq!(
                readings(Some(90), Some(100), Some(4), Some(status))
                    .decide_with_lifecycle(false, true, true, 8),
                PackLifecycleDecision::WaitForCooldown
            );
        }
        assert_eq!(
            readings(Some(90), Some(100), Some(4), Some(99))
                .decide_with_lifecycle(false, true, false, 8),
            PackLifecycleDecision::Run { workers: 8 }
        );
    }

    #[test]
    fn lifecycle_addition_does_not_change_the_existing_decision_contract() {
        let critical_low_battery = readings(Some(19), Some(100), Some(4), Some(4));
        assert_eq!(critical_low_battery.decide(8), PackDecision::WaitForCharge);
        assert_eq!(
            critical_low_battery.decide_with_lifecycle(false, false, true, 8),
            PackLifecycleDecision::WaitForCooldown
        );
    }
}
