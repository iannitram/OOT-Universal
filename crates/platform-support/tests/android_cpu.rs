use oot_platform_support::android_cpu::{
    cpu_worker_limit, CpuClock, CpuTopologyError, MAX_CPU_READINGS,
};
use oot_platform_support::android_pack::{AndroidPackReadings, PackDecision};

fn clocks(values: &[u64]) -> Vec<CpuClock> {
    values
        .iter()
        .enumerate()
        .map(|(cpu_index, &khz)| CpuClock {
            cpu_index,
            max_khz: Some(khz),
        })
        .collect()
}

#[test]
fn selects_big_and_mid_cores_without_the_donor_shader_cap() {
    let big_little = clocks(&[
        3_200_000, 3_200_000, 2_400_000, 2_400_000, 2_000_000, 2_000_000,
    ]);
    assert_eq!(cpu_worker_limit(6, &big_little), Ok(4));
    let all_fast = clocks(&[
        4_500_000, 4_500_000, 3_500_000, 3_500_000, 3_500_000, 3_500_000, 3_500_000, 3_500_000,
    ]);
    assert_eq!(cpu_worker_limit(8, &all_fast), Ok(8));
    assert_eq!(cpu_worker_limit(6, &clocks(&[2_000_000; 6])), Ok(6));
}

#[test]
fn uses_an_exact_inclusive_three_quarter_threshold() {
    assert_eq!(cpu_worker_limit(3, &clocks(&[100, 75, 74])), Ok(2));
    assert_eq!(cpu_worker_limit(3, &clocks(&[5, 4, 3])), Ok(2));
    assert_eq!(cpu_worker_limit(3, &clocks(&[1, 0, 0])), Ok(1));
    let max = u64::MAX;
    let boundary = max - max / 4;
    assert_eq!(
        cpu_worker_limit(3, &clocks(&[max, boundary, boundary - 1])),
        Ok(2)
    );
}

#[test]
fn unknown_clocks_use_the_donor_reserve_two_fallback() {
    assert_eq!(cpu_worker_limit(8, &[]), Ok(6));
    assert_eq!(cpu_worker_limit(8, &clocks(&[0; 8])), Ok(6));
    assert_eq!(cpu_worker_limit(1, &[]), Ok(1));
    assert_eq!(cpu_worker_limit(2, &[]), Ok(1));
    assert_eq!(
        cpu_worker_limit(
            3,
            &[CpuClock {
                cpu_index: 1,
                max_khz: None
            }]
        ),
        Ok(1)
    );
}

#[test]
fn partial_readings_and_outliers_cannot_invent_fast_cores() {
    let partial = [
        CpuClock {
            cpu_index: 3,
            max_khz: Some(3_000_000),
        },
        CpuClock {
            cpu_index: 1,
            max_khz: None,
        },
    ];
    assert_eq!(cpu_worker_limit(8, &partial), Ok(1));
    assert_eq!(
        cpu_worker_limit(4, &clocks(&[u64::MAX, 3_000_000, 3_000_000, 3_000_000])),
        Ok(1)
    );
}

#[test]
fn rejects_ambiguous_or_out_of_budget_topologies() {
    for available in [0, MAX_CPU_READINGS + 1, usize::MAX] {
        assert_eq!(
            cpu_worker_limit(available, &[]),
            Err(CpuTopologyError::InvalidAvailableCount)
        );
    }
    assert_eq!(
        cpu_worker_limit(1, &clocks(&[1, 1])),
        Err(CpuTopologyError::TooManyReadings)
    );
    assert_eq!(
        cpu_worker_limit(
            2,
            &[CpuClock {
                cpu_index: 2,
                max_khz: Some(1)
            }]
        ),
        Err(CpuTopologyError::CpuIndexOutOfRange)
    );
    let duplicate = [CpuClock {
        cpu_index: 0,
        max_khz: Some(1),
    }; 2];
    assert_eq!(
        cpu_worker_limit(2, &duplicate),
        Err(CpuTopologyError::DuplicateCpuIndex)
    );
    assert_eq!(
        cpu_worker_limit(MAX_CPU_READINGS, &[]),
        Ok(MAX_CPU_READINGS - 2)
    );
}

fn readings(thermal_status: Option<i32>, battery: i32) -> AndroidPackReadings {
    AndroidPackReadings {
        battery_level: Some(battery),
        battery_scale: Some(100),
        battery_status: Some(3),
        thermal_status,
    }
}

#[test]
fn opt_in_budget_composes_with_legacy_battery_and_thermal_policy() {
    let topology = clocks(&[3_200_000, 3_200_000, 2_000_000, 2_000_000]);
    let cool = readings(Some(0), 80);
    assert_eq!(cool.decide(8), PackDecision::Run { workers: 8 });
    assert_eq!(
        cool.decide_with_cpu_topology(8, 4, &topology),
        Ok(PackDecision::Run { workers: 2 })
    );
    assert_eq!(
        cool.decide_with_cpu_topology(1, 4, &topology),
        Ok(PackDecision::Run { workers: 1 })
    );
    assert_eq!(
        cool.decide_with_cpu_topology(0, 4, &topology),
        Ok(PackDecision::Run { workers: 1 })
    );
    assert_eq!(
        cool.decide_with_cpu_topology(usize::MAX, 4, &topology),
        Ok(PackDecision::Run { workers: 2 })
    );
    assert_eq!(
        readings(Some(3), 80).decide_with_cpu_topology(8, 4, &topology),
        Ok(PackDecision::Run { workers: 1 })
    );
    assert_eq!(
        readings(Some(0), 19).decide_with_cpu_topology(8, 4, &topology),
        Ok(PackDecision::WaitForCharge)
    );
    assert_eq!(
        cool.decide_with_cpu_topology(8, 0, &[]),
        Err(CpuTopologyError::InvalidAvailableCount)
    );
}
