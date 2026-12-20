// SPDX-License-Identifier: MIT
//! Opt-in Android thermal governor decision model and sysfs cap planner.
//!
//! Pure-Rust logic with zero direct sysfs writes or shell execution; callers
//! collect discovery/sample text and decide whether to apply planned caps.
//!
//! Adapted from `iannitram/universal-libs` commit
//! `34c044be346e1a7e271c9aec1c7d81fff3b43943` (MIT)
//! (lineage `iannitram/ACNH-Universal`
//! `crates/runtime/src/platform/thermal.rs` & `runtime/src/platform_wrapper.cpp`
//! @ `b7cc8f74405e32454a227ebd36d80239091b688a`; upstream
//! `Nycolazs/ACNHRecomp` `runtime/src/thermal.cpp`, commit `b5ad19ee`;
//! idea credit `cesar527/ACNHRecomp`).
//!
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;

/// Policy parameters controlling a [`ThermalGovernor`] operating mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThermalModeSpec {
    /// When `true`, pins GPU/CPU to top performance and disables throttling.
    pub pins_top: bool,
    /// Target GPU utilization fraction in `[0.0, 1.0]`.
    pub gpu_target: f64,
    /// Target CPU p90 frame-time fraction relative to the frame period.
    pub cpu_target: f64,
    /// Maximum acceptable fraction of late frames before raising clocks.
    pub late_max: f64,
    /// Minimum allowed GPU clock floor in MHz.
    pub gpu_floor_mhz: i64,
    /// Minimum allowed CPU cap floor in MHz.
    pub cpu_floor_mhz: i64,
    /// ADPF thermal headroom threshold considered hot when no temp sensor exists.
    pub headroom_hot: f32,
    /// CPU thermal zone threshold in degrees Celsius considered hot.
    pub temp_hot: i32,
    /// Maximum number of GPU clock steps dropped under sustained heat.
    pub max_drop: i32,
    /// ADPF target work duration multiplier for this mode.
    pub adpf: f64,
    /// Battery temperature threshold in degrees Celsius considered hot (`0` disables).
    pub battery_hot: i32,
    /// Battery temperature threshold in degrees Celsius to keep system GPU cap (`0` disables).
    pub battery_ssrm: i32,
}

/// Built-in mode specifications indexed by [`ThermalMode::index`].
pub const MODES: [ThermalModeSpec; 3] = [
    ThermalModeSpec {
        pins_top: true,
        gpu_target: 1.0,
        cpu_target: 1.0,
        late_max: 1.0,
        gpu_floor_mhz: 0,
        cpu_floor_mhz: 0,
        headroom_hot: 99.0,
        temp_hot: 999,
        max_drop: 0,
        adpf: 0.0,
        battery_hot: 0,
        battery_ssrm: 0,
    },
    ThermalModeSpec {
        pins_top: false,
        gpu_target: 0.85,
        cpu_target: 0.80,
        late_max: 0.03,
        gpu_floor_mhz: 441,
        cpu_floor_mhz: 1200,
        headroom_hot: 0.90,
        temp_hot: 81,
        max_drop: 1,
        adpf: 0.85,
        battery_hot: 42,
        battery_ssrm: 41,
    },
    ThermalModeSpec {
        pins_top: false,
        gpu_target: 0.96,
        cpu_target: 0.88,
        late_max: 0.08,
        gpu_floor_mhz: 305,
        cpu_floor_mhz: 1000,
        headroom_hot: 0.75,
        temp_hot: 68,
        max_drop: 2,
        adpf: 0.95,
        battery_hot: 39,
        battery_ssrm: 0,
    },
];

/// Descending CPU frequency cap ladder in MHz.
pub const K_CPU_CAPS: [i64; 10] = [2400, 2100, 1800, 1600, 1500, 1400, 1300, 1200, 1100, 1000];

/// Initial CPU cap level index on startup or resume.
pub const K_CPU_START_LEVEL: usize = 3;

/// Number of histogram bins used for CPU frame-work p90 estimation.
pub const K_BINS: usize = 80;

/// Maximum frame interval in nanoseconds included in [`FrameWindow`] statistics.
pub const FRAME_CUTOFF_NS: u64 = 250_000_000;

/// Sysfs fallback path used when per-policy `scaling_max_freq` writes do not stick.
pub const LIMIT_PATH: &str = "/sys/power/cpufreq_max_limit";

/// Reduced render scale applied when sustained GPU starvation occurs.
pub const LOW_RENDER_SCALE: f32 = 5.0 / 6.0;

/// Minimum hold time in nanoseconds between dynamic render-scale transitions.
pub const RENDER_SCALE_HOLD_NS: u64 = 60_000_000_000;

/// Read-only shell discovery script whose stdout is parsed by [`ThermalGovernor::discover_parse`].
pub const DISCOVER_SCRIPT: &str = "K=/sys/class/kgsl/kgsl-3d0; G=/sys/kernel/gpu/gpu_max_clock; \
[ -f $G ] && echo \"sgpu $(cat $G)\"; echo \"kgpu $(cat $K/max_gpuclk)\"; \
echo \"freqs $(cat $K/gpu_available_frequencies)\"; echo \"limit $(cat /sys/power/cpufreq_max_limit)\"; \
for p in /sys/devices/system/cpu/cpufreq/policy*; do echo \"policy ${p##*policy} $(cat $p/cpuinfo_max_freq) \
$(cat $p/scaling_max_freq) $(cat $p/scaling_available_frequencies)\"; done; \
for z in /sys/class/thermal/thermal_zone*; do echo \"zone ${z##*thermal_zone} $(cat $z/type)\"; done; \
echo \"id $(id -u)\"";

/// Named thermal policy modes supported by [`ThermalGovernor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThermalMode {
    /// Pins GPU and CPU to maximum available clocks without throttling.
    Performance,
    /// Balanced clock scaling and thermal headroom protection.
    Balanced,
    /// Conservative power/temperature envelope with lower caps.
    Cool,
}

impl ThermalMode {
    /// Parses a mode string (`"performance"`, `"cool"`, defaulting to `Balanced`).
    pub fn parse(s: &str) -> Self {
        match s {
            "performance" => Self::Performance,
            "cool" => Self::Cool,
            _ => Self::Balanced,
        }
    }

    /// Maps an Android `GameManager` mode integer (`2` = performance, `3` = battery/cool).
    pub fn from_game_mode(game_mode: i32) -> Option<Self> {
        match game_mode {
            2 => Some(Self::Performance),
            3 => Some(Self::Cool),
            _ => None,
        }
    }

    /// Returns the index into [`MODES`] corresponding to this mode.
    pub fn index(self) -> usize {
        match self {
            Self::Performance => 0,
            Self::Balanced => 1,
            Self::Cool => 2,
        }
    }

    /// Returns the static [`ThermalModeSpec`] for this mode.
    pub fn spec(self) -> &'static ThermalModeSpec {
        &MODES[self.index()]
    }
}

/// Maps frame work duration `work_ns` relative to `period_ns` into `[0, K_BINS - 1]`.
pub fn frame_bin(work_ns: i64, period_ns: i64) -> usize {
    if period_ns <= 0 || work_ns <= 0 {
        return 0;
    }
    let scaled = i128::from(work_ns) * 40 / i128::from(period_ns);
    scaled.clamp(0, (K_BINS - 1) as i128) as usize
}

/// Accumulates frame-timing counts and CPU work-time histogram bins for one decision window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameWindow {
    /// Total accepted frames recorded in this window.
    pub frames: u32,
    /// Frames whose interval exceeded `1.25 * period_ns`.
    pub late: u32,
    /// Target frame period in nanoseconds.
    pub period_ns: i64,
    /// Work-time histogram bins indexed by [`frame_bin`].
    pub bins: [u32; K_BINS],
}

impl Default for FrameWindow {
    fn default() -> Self {
        Self {
            frames: 0,
            late: 0,
            period_ns: 0,
            bins: [0; K_BINS],
        }
    }
}

impl FrameWindow {
    /// Creates an empty window configured for `period_ns`.
    pub fn new(period_ns: i64) -> Self {
        Self {
            period_ns,
            ..Self::default()
        }
    }

    /// Records a single frame's `interval_ns` and CPU `work_ns`.
    ///
    /// Returns `false` if `period_ns <= 0` or `interval_ns > FRAME_CUTOFF_NS`.
    pub fn record(&mut self, interval_ns: u64, work_ns: i64) -> bool {
        let p = self.period_ns;
        if p <= 0 || interval_ns > FRAME_CUTOFF_NS {
            return false;
        }
        self.frames = self.frames.saturating_add(1);
        let threshold = i128::from(p).saturating_add(i128::from(p) / 4);
        if i128::from(interval_ns) > threshold {
            self.late = self.late.saturating_add(1);
        }
        let bin = frame_bin(work_ns, p);
        self.bins[bin] = self.bins[bin].saturating_add(1);
        true
    }

    /// Returns the accumulated window and resets `self` to empty with the same `period_ns`.
    pub fn drain(&mut self) -> Self {
        std::mem::replace(self, Self::new(self.period_ns))
    }
}

/// Diagnostic events emitted by [`ThermalGovernor::discover_parse`] and
/// [`ThermalGovernor::sample_parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThermalEvent {
    /// The discovery shell did not run as root (`uid != 0`), so clock control stays off.
    NotRoot {
        /// Effective user ID reported by `id -u`.
        uid: i64,
    },
    /// The system overridden GPU max clock differs from the governor's written cap.
    SystemGpuCap {
        /// Observed GPU cap in MHz.
        mhz: i64,
        /// Whether the observed cap is lower than the usual max clock.
        thermal_limit: bool,
    },
    /// A per-policy `scaling_max_freq` write was repeatedly overridden by the system.
    PolicyNotKept {
        /// Linux cpufreq policy ID.
        id: i32,
        /// Frequency read back from sysfs in kHz.
        read: i64,
        /// Frequency written by the governor in kHz.
        written: i64,
    },
}

impl fmt::Display for ThermalEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRoot { uid } => write!(
                f,
                "thermal: the root shell is not root (uid {uid}): clock control off"
            ),
            Self::SystemGpuCap { mhz, thermal_limit } => write!(
                f,
                "thermal: the system's GPU cap {mhz} MHz{}",
                if *thermal_limit {
                    " (its thermal limit)"
                } else {
                    ""
                }
            ),
            Self::PolicyNotKept { id, read, written } => write!(
                f,
                "thermal: policy{id}'s scaling_max_freq is not kept ({read} over {written}): cpufreq_max_limit used"
            ),
        }
    }
}

/// A tagged sysfs path requested by [`ThermalGovernor::reads`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    /// Short line prefix tag expected by [`ThermalGovernor::sample_parse`].
    pub tag: String,
    /// Sysfs file path to read.
    pub path: String,
}

/// A planned sysfs clock-cap write or restore operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapWrite {
    /// Target sysfs file path.
    pub path: String,
    /// Numeric value to write to `path`.
    pub value: i64,
}

/// Set of sysfs writes and restore entries returned by [`ThermalGovernor::plan_caps`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// Cap writes to apply for the current decision step.
    pub writes: Vec<CapWrite>,
    /// Restore writes to undo active governor caps on shutdown/exit.
    pub restore: Vec<CapWrite>,
    /// Whether `restore` changed since the previous call.
    pub restore_changed: bool,
}

/// State tracked for one non-LITTLE Linux `cpufreq` policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuPolicy {
    /// Policy index (`policy<id>`).
    pub id: i32,
    /// Path to `scaling_max_freq`.
    pub path: String,
    /// Baseline frequency to restore on exit (kHz).
    pub restore: i64,
    /// Last frequency written by the governor (kHz, `0` if untouched).
    pub written: i64,
    /// Latest frequency read back from sysfs (kHz).
    pub read: i64,
    /// Sorted list of available frequencies (kHz).
    pub freqs: Vec<i64>,
    /// Hardware max frequency (`cpuinfo_max_freq`, kHz).
    pub hw_max: i64,
    /// Consecutive samples where the system overrode `written`.
    pub not_kept: i32,
}

/// Opt-in thermal and clock governor state machine.
#[derive(Clone, Debug)]
pub struct ThermalGovernor {
    gpu_path: String,
    gpu_in_mhz: bool,
    steps: Vec<i64>,
    gpu_usual: i64,
    gpu_sys_seen: bool,
    gpu_restore: i64,
    gpu_written: i64,
    gpu_read: i64,
    ssrm_low: i64,
    gpu_idx: usize,
    pol: Vec<CpuPolicy>,
    use_limit: bool,
    limit_restore: i64,
    limit_written: i64,
    limit_read: i64,
    cpu_level: usize,
    zones: Vec<String>,
    temp: i32,
    busy_sum: f64,
    clk_sum: f64,
    busy_n: i32,
    drop: i32,
    hot_n: i32,
    cool_n: i32,
    gpu_hold: i32,
    cpu_hold: i32,
    gpu_votes: i32,
    cpu_votes: i32,
    turn_gpu: bool,
    restore_sent: Vec<CapWrite>,
    busy: f64,
    clk: f64,
    cpu_p90: f64,
    late: f64,
    battery: i32,
    frames: u32,
    late_n: u32,
    decided_ns: u64,
    dyn_starved: u32,
    dyn_roomy: u32,
    dyn_changed_ns: u64,
    headroom: f32,
    render_scale: f32,
}

impl Default for ThermalGovernor {
    fn default() -> Self {
        Self::new()
    }
}

fn words(line: &str) -> Vec<&str> {
    line.split([' ', '\t', '%'])
        .filter(|s| !s.is_empty())
        .collect()
}

fn num(w: &[&str], k: usize) -> i64 {
    w.get(k).and_then(|s| s.parse().ok()).unwrap_or(0)
}

impl ThermalGovernor {
    /// Creates an idle governor with no discovered policies or thermal zones.
    pub fn new() -> Self {
        Self {
            gpu_path: String::new(),
            gpu_in_mhz: false,
            steps: Vec::new(),
            gpu_usual: 0,
            gpu_sys_seen: false,
            gpu_restore: 0,
            gpu_written: 0,
            gpu_read: 0,
            ssrm_low: 0,
            gpu_idx: 0,
            pol: Vec::new(),
            use_limit: false,
            limit_restore: 0,
            limit_written: 0,
            limit_read: 0,
            cpu_level: K_CPU_START_LEVEL,
            zones: Vec::new(),
            temp: -1,
            busy_sum: 0.0,
            clk_sum: 0.0,
            busy_n: 0,
            drop: 0,
            hot_n: 0,
            cool_n: 0,
            gpu_hold: 0,
            cpu_hold: 0,
            gpu_votes: 0,
            cpu_votes: 0,
            turn_gpu: true,
            restore_sent: Vec::new(),
            busy: -1.0,
            clk: 0.0,
            cpu_p90: 0.0,
            late: 0.0,
            battery: -1,
            frames: 0,
            late_n: 0,
            decided_ns: 0,
            dyn_starved: 0,
            dyn_roomy: 0,
            dyn_changed_ns: 0,
            headroom: -1.0,
            render_scale: 1.0,
        }
    }

    /// Returns the discovered ascending GPU frequency ladder in MHz.
    pub fn steps(&self) -> &[i64] {
        &self.steps
    }

    /// Returns the discovered GPU max-clock sysfs path, or empty if unavailable.
    pub fn gpu_path(&self) -> &str {
        &self.gpu_path
    }

    /// Returns the tracked non-LITTLE CPU frequency policies.
    pub fn policies(&self) -> &[CpuPolicy] {
        &self.pol
    }

    /// Returns the discovered thermal zone temperature sysfs paths.
    pub fn zones(&self) -> &[String] {
        &self.zones
    }

    /// Returns the current index into [`Self::steps`].
    pub fn gpu_idx(&self) -> usize {
        self.gpu_idx
    }

    /// Returns the current index into [`K_CPU_CAPS`].
    pub fn cpu_level(&self) -> usize {
        self.cpu_level
    }

    /// Returns the number of GPU steps currently dropped for thermal relief.
    pub fn drop_steps(&self) -> i32 {
        self.drop
    }

    /// Returns the latest max CPU zone temperature in degrees Celsius (`-1` if unknown).
    pub fn temp(&self) -> i32 {
        self.temp
    }

    /// Returns the latest battery temperature in tenths of a degree Celsius (`-1` if unknown).
    pub fn battery(&self) -> i32 {
        self.battery
    }

    /// Returns the observed system GPU cap in MHz (`0` if none active).
    pub fn system_gpu_cap(&self) -> i64 {
        self.ssrm_low
    }

    /// Returns `true` if the governor switched to [`LIMIT_PATH`] fallback writes.
    pub fn uses_limit(&self) -> bool {
        self.use_limit
    }

    /// Returns the current dynamic render scale (`1.0` or [`LOW_RENDER_SCALE`]).
    pub fn render_scale(&self) -> f32 {
        self.render_scale
    }

    /// Returns the latest `(gpu_busy, late_fraction, cpu_p90)` telemetry tuple.
    pub fn load(&self) -> (f64, f64, f64) {
        (self.busy, self.late, self.cpu_p90)
    }

    /// Returns the latest ADPF thermal headroom reading (`-1.0` if unavailable).
    pub fn headroom(&self) -> f32 {
        self.headroom
    }

    fn top(&self) -> usize {
        self.steps.len().saturating_sub(1)
    }

    fn floor_idx(&self, m: &ThermalModeSpec) -> usize {
        let mut k = 0;
        let t = self.top();
        while k < t && self.steps[k] < m.gpu_floor_mhz {
            k += 1;
        }
        k
    }

    fn max_level(&self, m: &ThermalModeSpec) -> usize {
        if self.pol.is_empty() {
            return 0;
        }
        let mut l = 0;
        while l < K_CPU_CAPS.len() && K_CPU_CAPS[l] >= m.cpu_floor_mhz {
            l += 1;
        }
        l
    }

    fn gpu_value(&self, mhz: i64) -> i64 {
        if self.gpu_in_mhz {
            mhz
        } else {
            mhz.saturating_mul(1_000_000)
        }
    }

    fn gpu_mhz(&self, value: i64) -> i64 {
        if self.gpu_in_mhz {
            value
        } else {
            value / 1_000_000
        }
    }

    fn policy_cap(p: &CpuPolicy, level: usize) -> i64 {
        if level == 0 {
            return p.restore;
        }
        let idx = level.saturating_sub(1).min(K_CPU_CAPS.len() - 1);
        let cap = K_CPU_CAPS[idx].saturating_mul(1000).min(p.restore);
        let best = p
            .freqs
            .iter()
            .copied()
            .filter(|&f| f <= cap)
            .max()
            .unwrap_or(0);
        if best != 0 {
            best
        } else if let Some(&first) = p.freqs.first() {
            first.min(p.restore)
        } else {
            cap
        }
    }

    fn cpu_cap_mhz(&self, level: usize) -> i64 {
        self.pol
            .iter()
            .map(|p| Self::policy_cap(p, level))
            .max()
            .unwrap_or(0)
            / 1000
    }

    fn cpu_step(&self, level: usize, dir: isize, lo: usize, hi: usize) -> usize {
        let mut l = (level as isize) + dir;
        let cur_mhz = self.cpu_cap_mhz(level);
        while l > lo as isize && l < hi as isize && self.cpu_cap_mhz(l as usize) == cur_mhz {
            l += dir;
        }
        l.clamp(lo as isize, hi as isize) as usize
    }

    /// Parses stdout from [`DISCOVER_SCRIPT`].
    ///
    /// Returns `Err(ThermalEvent::NotRoot { uid })` if the discovery shell was not root.
    pub fn discover_parse(&mut self, output: &str) -> Result<(), ThermalEvent> {
        let mut sgpu = 0i64;
        let mut kgpu = 0i64;
        let mut uid = -1i64;
        let mut zone_types: Vec<(i64, String)> = Vec::new();
        for line in output.lines() {
            let w = words(line);
            let Some(&first) = w.first() else { continue };
            match first {
                "sgpu" => sgpu = num(&w, 1),
                "kgpu" => kgpu = num(&w, 1),
                "limit" => self.limit_restore = num(&w, 1),
                "id" => uid = num(&w, 1),
                "freqs" => {
                    for s in &w[1..] {
                        let mhz = s.parse::<i64>().unwrap_or(0) / 1_000_000;
                        if mhz > 0 && !self.steps.contains(&mhz) {
                            self.steps.push(mhz);
                        }
                    }
                }
                "policy" if w.len() >= 4 => {
                    let id = num(&w, 1) as i32;
                    let hw_max = num(&w, 2);
                    let restore = num(&w, 3);
                    let mut freqs: Vec<i64> =
                        w[4..].iter().filter_map(|s| s.parse().ok()).collect();
                    freqs.sort_unstable();
                    if restore > 0 {
                        self.pol.push(CpuPolicy {
                            id,
                            path: format!(
                                "/sys/devices/system/cpu/cpufreq/policy{id}/scaling_max_freq"
                            ),
                            restore,
                            freqs,
                            hw_max,
                            ..Default::default()
                        });
                    }
                }
                "zone" if w.len() >= 3 => zone_types.push((num(&w, 1), w[2].to_string())),
                _ => {}
            }
        }
        if uid != 0 {
            return Err(ThermalEvent::NotRoot { uid });
        }
        self.steps.sort_unstable();
        if sgpu > 0 {
            self.gpu_path = "/sys/kernel/gpu/gpu_max_clock".to_string();
            self.gpu_in_mhz = true;
            self.gpu_usual = sgpu;
        } else if kgpu > 0 {
            self.gpu_path = "/sys/class/kgsl/kgsl-3d0/max_gpuclk".to_string();
            self.gpu_usual = kgpu / 1_000_000;
        }
        if self.steps.is_empty() {
            self.gpu_path.clear();
        }
        self.gpu_restore = self.gpu_usual;
        self.gpu_idx = self.top();

        let little_max = self.pol.iter().map(|p| p.hw_max).min().unwrap_or(0);
        self.pol.retain(|p| p.hw_max > little_max);

        for prefix in ["cpu-1", "cpu"] {
            if !self.zones.is_empty() {
                break;
            }
            for (n, ty) in &zone_types {
                if self.zones.len() < 8 && ty.starts_with(prefix) {
                    self.zones
                        .push(format!("/sys/class/thermal/thermal_zone{n}/temp"));
                }
            }
        }
        Ok(())
    }

    /// Returns the list of tagged sysfs paths to read on each sample tick.
    pub fn reads(&self) -> Vec<Read> {
        let read = |tag: &str, path: &str| Read {
            tag: tag.to_string(),
            path: path.to_string(),
        };
        const K: &str = "/sys/class/kgsl/kgsl-3d0";
        let mut r = vec![
            read("b", &format!("{K}/gpubusy")),
            read("bp", &format!("{K}/gpu_busy_percentage")),
            read("c", &format!("{K}/gpuclk")),
        ];
        if !self.gpu_path.is_empty() {
            r.push(read("g", &self.gpu_path));
        }
        for p in &self.pol {
            r.push(read(&format!("p {}", p.id), &p.path));
        }
        if self.limit_restore > 0 {
            r.push(read("l", LIMIT_PATH));
        }
        for z in &self.zones {
            r.push(read("t", z));
        }
        r.push(read("bat", "/sys/class/power_supply/battery/temp"));
        r
    }

    /// Parses tagged sample lines collected for [`Self::reads`].
    pub fn sample_parse(&mut self, output: &str) -> Vec<ThermalEvent> {
        let mut events = Vec::new();
        let mut busy_got = false;
        let mut t = -1i64;
        for line in output.lines() {
            let w = words(line);
            let Some(&first) = w.first() else { continue };
            match first {
                "b" if num(&w, 2) > 0 => {
                    let ratio = (num(&w, 1) as f64) / (num(&w, 2) as f64);
                    if ratio.is_finite() {
                        self.busy_sum += ratio.clamp(0.0, 1.0);
                        self.busy_n = self.busy_n.saturating_add(1);
                        busy_got = true;
                    }
                }
                "bp" if w.len() > 1 && !busy_got => {
                    let ratio = (num(&w, 1) as f64) / 100.0;
                    if ratio.is_finite() {
                        self.busy_sum += ratio.clamp(0.0, 1.0);
                        self.busy_n = self.busy_n.saturating_add(1);
                    }
                }
                "c" => {
                    let mhz = (num(&w, 1) as f64) / 1e6;
                    if mhz.is_finite() && mhz >= 0.0 {
                        self.clk_sum += mhz;
                    }
                }
                "g" => self.gpu_read = self.gpu_mhz(num(&w, 1)),
                "l" => self.limit_read = num(&w, 1),
                "t" if w.len() > 1 => {
                    let v = num(&w, 1);
                    t = t.max(if v > 1000 { v / 1000 } else { v });
                }
                "bat" if w.len() > 1 => {
                    self.battery = num(&w, 1).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
                }
                "p" => {
                    let id = num(&w, 1).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                    let val = num(&w, 2);
                    for p in self.pol.iter_mut().filter(|p| p.id == id) {
                        p.read = val;
                    }
                }
                _ => {}
            }
        }
        self.temp = t.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if self.gpu_written != 0 && self.gpu_read > 0 && self.gpu_read != self.gpu_written {
            if !self.gpu_sys_seen && self.temp > 0 && self.temp < 65 {
                self.gpu_usual = self.gpu_read;
                self.gpu_restore = self.gpu_read;
            }
            self.gpu_sys_seen = true;
            if self.gpu_read >= self.gpu_usual {
                self.gpu_restore = self.gpu_read;
            }
            let low = if self.gpu_read < self.gpu_usual {
                self.gpu_read
            } else {
                0
            };
            if low != self.ssrm_low {
                events.push(ThermalEvent::SystemGpuCap {
                    mhz: self.gpu_read,
                    thermal_limit: low != 0,
                });
            }
            self.ssrm_low = low;
        }
        for p in &mut self.pol {
            if p.written != 0 && p.read > p.written && p.written == p.restore {
                p.restore = p.read;
            }
            p.not_kept = if p.written != 0 && p.written < p.restore && p.read > p.written {
                p.not_kept.saturating_add(1)
            } else {
                0
            };
            if p.not_kept >= 3 && !self.use_limit && self.limit_restore > 0 {
                self.use_limit = true;
                events.push(ThermalEvent::PolicyNotKept {
                    id: p.id,
                    read: p.read,
                    written: p.written,
                });
            }
        }
        if self.limit_written != 0
            && self.limit_read > 0
            && self.limit_read != self.limit_written
            && self.limit_read > self.limit_restore
        {
            self.limit_restore = self.limit_read;
        }
        events
    }

    /// Runs one control-loop decision step using the completed `window` and ADPF `headroom`.
    ///
    /// Returns `Some(new_scale)` when the governor requests a dynamic render-scale change.
    /// Non-finite `headroom` values are treated as unavailable (`-1.0`), and backward
    /// `now_ns` timestamps are handled safely without panics or spurious late-frame spikes.
    pub fn decide(
        &mut self,
        m: &ThermalModeSpec,
        window: &FrameWindow,
        now_ns: u64,
        headroom: f32,
        dyn_res_on: bool,
    ) -> Option<f32> {
        let safe_headroom = if headroom.is_finite() { headroom } else { -1.0 };

        self.frames = window.frames;
        self.late_n = window.late;

        let p = window.period_ns;
        if self.decided_ns != 0 && p > 0 && now_ns >= self.decided_ns {
            let expected = (now_ns.saturating_sub(self.decided_ns) as f64) / (p as f64);
            let frames = self.frames as f64;
            if self.frames >= 20
                && expected.is_finite()
                && frames >= expected * 0.6
                && expected - frames > self.late_n as f64
            {
                let missing = (expected - frames).clamp(0.0, f64::from(u32::MAX));
                self.late_n = missing as u32;
            }
        }
        self.decided_ns = now_ns;

        let mut seen = 0u32;
        let mut p90 = 0usize;
        for (k, &cnt) in window.bins.iter().enumerate() {
            p90 = k;
            seen = seen.saturating_add(cnt);
            if k == K_BINS - 1 || u64::from(seen) * 10 >= u64::from(self.frames) * 9 {
                break;
            }
        }
        let have_frames = self.frames != 0;
        self.cpu_p90 = if have_frames {
            ((p90 + 1) as f64) / 40.0
        } else {
            0.0
        };
        self.late = if have_frames {
            (self.late_n as f64) / (self.frames as f64)
        } else {
            0.0
        };
        let have_busy = self.busy_n != 0;
        self.busy = if have_busy {
            self.busy_sum / (self.busy_n as f64)
        } else {
            -1.0
        };
        self.clk = if have_busy {
            self.clk_sum / (self.busy_n as f64)
        } else {
            0.0
        };
        self.busy_sum = 0.0;
        self.clk_sum = 0.0;
        self.busy_n = 0;
        self.headroom = safe_headroom;

        if m.pins_top {
            self.gpu_idx = self.top();
            self.cpu_level = 0;
            self.drop = 0;
            return None;
        }

        let have_temp = self.temp > 0;
        let mut hot = if have_temp {
            self.temp >= m.temp_hot
        } else {
            safe_headroom >= 0.0 && safe_headroom >= m.headroom_hot
        };
        let mut cooled = if have_temp {
            self.temp < m.temp_hot - 4
        } else {
            safe_headroom >= 0.0 && safe_headroom < m.headroom_hot - 0.1
        };
        if self.battery > 0 && m.battery_hot > 0 {
            hot = hot || self.battery >= m.battery_hot * 10;
            cooled = cooled && self.battery < m.battery_hot * 10 - 10;
        }
        self.hot_n = if hot { self.hot_n.saturating_add(1) } else { 0 };
        self.cool_n = if cooled {
            self.cool_n.saturating_add(1)
        } else {
            0
        };
        if self.hot_n >= 5 && self.drop < m.max_drop {
            self.drop = self.drop.saturating_add(1);
            self.hot_n = 0;
        }
        if self.cool_n >= 10 && self.drop > 0 {
            self.drop -= 1;
            self.cool_n = 0;
        }
        self.gpu_hold = self.gpu_hold.saturating_sub(1).max(0);
        self.cpu_hold = self.cpu_hold.saturating_sub(1).max(0);
        if self.frames < 20 {
            return None;
        }

        let gpu = !self.gpu_path.is_empty() && !self.steps.is_empty();
        let lo = if gpu { self.floor_idx(m) } else { 0 };
        let hi = if gpu {
            lo.max(self.top().saturating_sub(self.drop.max(0) as usize))
        } else {
            0
        };
        let max_l = self.max_level(m);
        let min_l = if self.drop > 0 {
            (K_CPU_START_LEVEL + (self.drop as usize) - 1).min(max_l)
        } else {
            0
        };
        let work = if gpu && self.busy >= 0.0 && self.clk > 0.0 {
            self.busy * self.clk
        } else {
            -1.0
        };
        let share_at = |steps: &[i64], idx: usize| -> f64 {
            let freq = steps.get(idx).copied().unwrap_or(0);
            if freq <= 0 {
                0.0
            } else {
                work / (freq as f64)
            }
        };
        let cpu_fits_lower = |gov: &Self, next: usize| -> bool {
            let next_mhz = gov.cpu_cap_mhz(next);
            if next <= gov.cpu_level || next_mhz <= 0 {
                return false;
            }
            gov.cpu_p90 * (gov.cpu_cap_mhz(gov.cpu_level) as f64) / (next_mhz as f64) < m.cpu_target
        };

        if self.late > m.late_max && self.late_n >= 2 {
            let gpu_full = work >= 0.0 && share_at(&self.steps, self.gpu_idx.min(hi)) > 0.9;
            let cpu_full = self.cpu_p90 > m.cpu_target;
            let cpu_top = self.cpu_level <= min_l;
            let raise_gpu = gpu && (gpu_full || cpu_top || !cpu_full);
            let raise_cpu = !cpu_top && (cpu_full || (!gpu && self.cpu_p90 > m.cpu_target * 0.75));
            if raise_gpu {
                self.gpu_idx = self.gpu_idx.saturating_add(1);
                self.gpu_hold = 5;
            }
            if raise_cpu {
                self.cpu_level = self.cpu_step(self.cpu_level, -1, min_l, max_l);
                self.cpu_hold = 5;
            }
            self.gpu_votes = 0;
            let next = self.cpu_step(self.cpu_level, 1, min_l, max_l);
            let cpu_spare = cpu_fits_lower(self, next);
            self.cpu_votes = if !raise_cpu && gpu_full && cpu_spare && self.cpu_hold == 0 {
                self.cpu_votes.saturating_add(1)
            } else {
                0
            };
            if self.cpu_votes >= 3 {
                self.cpu_level = next;
                self.cpu_votes = 0;
            }
        } else {
            if work >= 0.0 {
                let mut need = lo;
                while need < self.top() && share_at(&self.steps, need) > m.gpu_target {
                    need += 1;
                }
                if need > self.gpu_idx {
                    self.gpu_idx = need;
                    self.gpu_hold = 5;
                    self.gpu_votes = 0;
                } else {
                    self.gpu_votes = if need < self.gpu_idx && self.gpu_hold == 0 {
                        self.gpu_votes.saturating_add(1)
                    } else {
                        0
                    };
                }
            }
            if self.cpu_level > 0 && self.cpu_p90 > m.cpu_target + 0.08 {
                self.cpu_level = self.cpu_step(self.cpu_level, -1, min_l, max_l);
                self.cpu_hold = 5;
                self.cpu_votes = 0;
            } else {
                let next = self.cpu_step(self.cpu_level, 1, min_l, max_l);
                let fits = cpu_fits_lower(self, next);
                self.cpu_votes = if fits && self.cpu_hold == 0 {
                    self.cpu_votes.saturating_add(1)
                } else {
                    0
                };
            }
            let gpu_ready = self.gpu_votes >= 3;
            let cpu_ready = self.cpu_votes >= 3;
            if gpu_ready && (self.turn_gpu || !cpu_ready) {
                self.gpu_idx = self.gpu_idx.saturating_sub(1);
                self.gpu_votes = 0;
                self.turn_gpu = false;
            } else if cpu_ready {
                self.cpu_level = self.cpu_step(self.cpu_level, 1, min_l, max_l);
                self.cpu_votes = 0;
                self.turn_gpu = true;
            }
        }
        self.gpu_idx = if gpu {
            self.gpu_idx.clamp(lo, self.top())
        } else {
            0
        };
        self.cpu_level = self.cpu_level.clamp(min_l, max_l);

        if !dyn_res_on || m.gpu_target >= 1.0 {
            return self.set_render_scale(1.0);
        }
        let low = self.render_scale < 1.0;
        let step_hi = self.steps.get(self.gpu_idx.min(hi)).copied().unwrap_or(0);
        let ceiling = self.gpu_idx >= hi || (self.ssrm_low != 0 && self.ssrm_low <= step_hi);
        let starved = self.late > 0.04 && self.late_n >= 3 && self.busy >= 0.75 && ceiling;
        self.dyn_starved = if starved {
            self.dyn_starved.saturating_add(1)
        } else {
            0
        };
        let roomy = self.ssrm_low == 0
            && self.late_n == 0
            && self.busy >= 0.0
            && !self.steps.is_empty()
            && share_at(&self.steps, hi) * 1.35 < m.gpu_target;
        self.dyn_roomy = if roomy {
            self.dyn_roomy.saturating_add(1)
        } else {
            0
        };
        if self.dyn_changed_ns != 0 {
            if now_ns < self.dyn_changed_ns {
                self.dyn_changed_ns = now_ns;
                return None;
            }
            if now_ns.saturating_sub(self.dyn_changed_ns) < RENDER_SCALE_HOLD_NS {
                return None;
            }
        }
        let want = if !low && self.dyn_starved >= 2 {
            LOW_RENDER_SCALE
        } else if low && self.dyn_roomy >= 10 {
            1.0
        } else {
            return None;
        };
        self.dyn_changed_ns = now_ns;
        self.dyn_starved = 0;
        self.dyn_roomy = 0;
        self.set_render_scale(want)
    }

    fn set_render_scale(&mut self, scale: f32) -> Option<f32> {
        if self.render_scale == scale {
            return None;
        }
        self.render_scale = scale;
        Some(scale)
    }

    /// Computes sysfs cap writes and corresponding restore entries for mode `m`.
    pub fn plan_caps(&mut self, m: &ThermalModeSpec) -> Caps {
        let mut writes = Vec::new();
        if !self.gpu_path.is_empty() && !self.steps.is_empty() {
            let idx = self.gpu_idx.min(
                self.floor_idx(m)
                    .max(self.top().saturating_sub(self.drop.max(0) as usize)),
            );
            let mut want = self.steps[idx];
            let keep_ssrm =
                m.battery_ssrm <= 0 || self.battery <= 0 || self.battery >= m.battery_ssrm * 10;
            if !m.pins_top && self.ssrm_low != 0 && keep_ssrm {
                want = want.min(self.ssrm_low);
            }
            if self.gpu_read != want {
                writes.push(CapWrite {
                    path: self.gpu_path.clone(),
                    value: self.gpu_value(want),
                });
            }
            self.gpu_written = want;
        }
        let mut limit_want = 0i64;
        let level = self.cpu_level;
        for p in &mut self.pol {
            let want = Self::policy_cap(p, level);
            limit_want = limit_want.max(want);
            if p.written == 0 && want >= p.read {
                continue;
            }
            if p.written != 0 && want == p.restore && p.read == p.restore {
                p.written = 0;
                continue;
            }
            if p.read != want && !(p.read < want && p.read != p.written) {
                writes.push(CapWrite {
                    path: p.path.clone(),
                    value: want,
                });
            }
            p.written = want;
        }
        if self.use_limit {
            let want = limit_want.min(self.limit_restore);
            if self.limit_read != want
                && !(self.limit_read < want && self.limit_read != self.limit_written)
            {
                writes.push(CapWrite {
                    path: LIMIT_PATH.to_string(),
                    value: want,
                });
            }
            self.limit_written = want;
        }

        let mut restore = Vec::new();
        if self.gpu_written != 0 {
            restore.push(CapWrite {
                path: self.gpu_path.clone(),
                value: self.gpu_value(self.gpu_restore),
            });
        }
        for p in self.pol.iter().filter(|p| p.written != 0) {
            restore.push(CapWrite {
                path: p.path.clone(),
                value: p.restore,
            });
        }
        if self.limit_written != 0 {
            restore.push(CapWrite {
                path: LIMIT_PATH.to_string(),
                value: self.limit_restore,
            });
        }
        let restore_changed = !restore.is_empty() && restore != self.restore_sent;
        if restore_changed {
            self.restore_sent = restore.clone();
        }
        Caps {
            writes,
            restore,
            restore_changed,
        }
    }

    /// Clears tracked `written` markers after the caller executes restore writes.
    pub fn mark_restored(&mut self) {
        self.gpu_written = 0;
        for p in &mut self.pol {
            p.written = 0;
        }
        self.limit_written = 0;
    }

    /// Resets transient clock indices and hysteresis votes after app resume.
    pub fn reset_on_resume(&mut self) {
        self.gpu_idx = self.top();
        self.cpu_level = K_CPU_START_LEVEL;
        self.drop = 0;
        self.gpu_votes = 0;
        self.cpu_votes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DISCOVER: &str = "\
kgpu 680000000
freqs 305000000 441000000 580000000 680000000
limit 2400000
policy 0 1800000 1800000 1200000 1500000 1800000
policy 4 2800000 2800000 1200000 1600000 2100000 2800000
zone 0 battery
zone 1 cpu-1-0
id 0
";

    #[test]
    fn mode_parsing_and_game_mode_mapping() {
        assert_eq!(ThermalMode::parse("performance"), ThermalMode::Performance);
        assert_eq!(ThermalMode::parse("cool"), ThermalMode::Cool);
        assert_eq!(ThermalMode::parse("other"), ThermalMode::Balanced);
        assert_eq!(
            ThermalMode::from_game_mode(2),
            Some(ThermalMode::Performance)
        );
        assert_eq!(ThermalMode::from_game_mode(3), Some(ThermalMode::Cool));
        assert_eq!(ThermalMode::from_game_mode(1), None);
        assert_eq!(ThermalMode::Balanced.spec().gpu_floor_mhz, 441);
    }

    #[test]
    fn discover_requires_root_and_tracks_big_policies() {
        let mut non_root = ThermalGovernor::new();
        assert_eq!(
            non_root.discover_parse("id 2000\n"),
            Err(ThermalEvent::NotRoot { uid: 2000 })
        );

        let mut gov = ThermalGovernor::new();
        gov.discover_parse(SAMPLE_DISCOVER).expect("root discover");
        assert_eq!(gov.steps(), &[305, 441, 580, 680]);
        assert_eq!(gov.policies().len(), 1);
        assert_eq!(gov.policies()[0].id, 4);
        assert_eq!(gov.zones().len(), 1);
        assert!(!gov.reads().is_empty());
    }

    #[test]
    fn decide_handles_nan_headroom_and_clock_regression() {
        let mut gov = ThermalGovernor::new();
        gov.discover_parse(SAMPLE_DISCOVER).expect("root discover");
        let mut win = FrameWindow::new(16_666_666);
        for _ in 0..25 {
            assert!(win.record(16_666_666, 8_000_000));
        }
        let spec = ThermalMode::Balanced.spec();
        let _ = gov.decide(spec, &win, 10_000_000_000, f32::NAN, true);
        assert_eq!(gov.headroom(), -1.0);
        assert_eq!(gov.drop_steps(), 0);

        // Backward clock timestamp must not panic or inflate late count.
        let _ = gov.decide(spec, &win, 1_000_000_000, f32::INFINITY, true);
        assert_eq!(gov.headroom(), -1.0);
        assert!(gov.load().1 >= 0.0);

        let caps = gov.plan_caps(spec);
        assert!(!caps.writes.is_empty());
        gov.mark_restored();
        gov.reset_on_resume();
        assert_eq!(gov.cpu_level(), K_CPU_START_LEVEL);
    }

    #[test]
    fn frame_bin_and_window_cutoff_guard_extremes() {
        assert_eq!(frame_bin(100, 0), 0);
        assert_eq!(frame_bin(-50, 16_666_666), 0);
        assert_eq!(frame_bin(i64::MAX, 1), K_BINS - 1);

        let mut win = FrameWindow::new(16_666_666);
        assert!(!win.record(FRAME_CUTOFF_NS + 1, 1_000_000));
        assert!(win.record(25_000_000, 10_000_000));
        assert_eq!(win.frames, 1);
        assert_eq!(win.late, 1);
        let drained = win.drain();
        assert_eq!(drained.frames, 1);
        assert_eq!(win.frames, 0);
    }
}
