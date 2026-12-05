// SPDX-License-Identifier: GPL-3.0-only
//! Output timeline: decides, for every display refresh, which picture to show.
//!
//! Output instant tau maps to source instant s = tau - latency. The two kept
//! pictures bracketing s give the interpolation phase. The latency is the
//! smallest delay that still has picture B (and its motion field) ready when
//! the first generated frame between A and B is due, rounded up so that it
//! phase-locks the output grid to the content cadence: a 30 -> 60 conversion
//! shows every real picture plus one generated midpoint (phase 0.5), instead
//! of only off-grid generated pictures.
//!
//! Plays the role of upstream Veyra's PresentationScheduler / CfrTimeline.

use crate::stats::RollingStats;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlannerFrame {
    pub id: u64,
    /// Content time, host seconds.
    pub time: f64,
    /// Motion field from this frame to the next kept frame exists.
    pub motion_ready: bool,
}

impl PlannerFrame {
    pub fn new(id: u64, time: f64, motion_ready: bool) -> Self {
        Self { id, time, motion_ready }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PresentationDecision {
    Real { id: u64 },
    Generated { a: u64, b: u64, phase: f64 },
    /// Output grid slower than display: keep current picture.
    RepeatLast,
    /// No frames yet.
    Nothing,
}

/// How aggressively the output trades delay for guaranteed-ready frames.
/// The planner waits for the p-th percentile of recent transport + processing
/// time; a lower percentile means less delay but more late (duplicated) frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum LatencyMode {
    #[serde(rename = "Lowest latency")]
    Lowest,
    #[default]
    #[serde(rename = "Balanced")]
    Balanced,
    #[serde(rename = "Smoothest")]
    Smoothest,
}

impl LatencyMode {
    pub const ALL: [LatencyMode; 3] = [LatencyMode::Lowest, LatencyMode::Balanced, LatencyMode::Smoothest];

    pub fn label(self) -> &'static str {
        match self {
            LatencyMode::Lowest => "Lowest latency",
            LatencyMode::Balanced => "Balanced",
            LatencyMode::Smoothest => "Smoothest",
        }
    }

    pub fn percentile(self) -> f64 {
        match self {
            LatencyMode::Lowest => 0.75,
            LatencyMode::Balanced => 0.90,
            LatencyMode::Smoothest => 0.98,
        }
    }

    pub fn margin(self) -> f64 {
        match self {
            LatencyMode::Lowest => 0.001,
            LatencyMode::Balanced => 0.003,
            LatencyMode::Smoothest => 0.006,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlannerConfig {
    pub latency_mode: LatencyMode,
    pub interpolate: bool,
    /// Output frame rate; 0 = every display refresh.
    pub target_output_rate: f64,
    /// Extra safety margin added to the measured minimum latency (seconds).
    pub safety_margin: f64,
    /// Pictures further apart than this are a discontinuity, never interpolated.
    pub max_pair_gap: f64,
}

impl Default for PlannerConfig {
    fn default() -> Self {
        Self {
            latency_mode: LatencyMode::Balanced,
            interpolate: true,
            target_output_rate: 0.0,
            safety_margin: 0.003,
            max_pair_gap: 0.120,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlannerStats {
    pub real: u64,
    pub generated: u64,
    /// Pair or motion not ready in time: fell back to a real picture.
    pub late: u64,
    pub discontinuities: u64,
    pub latency: f64,
}

#[derive(Clone, Debug)]
pub struct PresentationPlanner {
    pub config: PlannerConfig,
    stats: PlannerStats,
    /// arrival - content time
    transport: RollingStats,
    /// arrival -> motion ready
    processing: RollingStats,
    /// decision time -> tick (display-link lead)
    lead: RollingStats,
    last_period: f64,
    lower_since: Option<f64>,
    late_boost: f64,
    locked_latency: Option<f64>,
    smoothed_latency: Option<f64>,
    last_output_slot: i64,
    last_late_tick: f64,
}

impl Default for PresentationPlanner {
    fn default() -> Self {
        Self::new()
    }
}

impl PresentationPlanner {
    pub fn new() -> Self {
        Self {
            config: PlannerConfig::default(),
            stats: PlannerStats::default(),
            transport: RollingStats::new(150),
            processing: RollingStats::new(150),
            lead: RollingStats::new(120),
            last_period: 1.0 / 30.0,
            lower_since: None,
            late_boost: 0.0,
            locked_latency: None,
            smoothed_latency: None,
            last_output_slot: i64::MIN,
            last_late_tick: 0.0,
        }
    }

    pub fn stats(&self) -> PlannerStats {
        self.stats
    }

    pub fn reset(&mut self) {
        self.stats = PlannerStats::default();
        self.transport.reset();
        self.processing.reset();
        self.lead.reset();
        self.late_boost = 0.0;
        self.locked_latency = None;
        self.smoothed_latency = None;
        self.last_output_slot = i64::MIN;
        self.last_period = 1.0 / 30.0;
        self.lower_since = None;
    }

    pub fn record_transport(&mut self, delay: f64) {
        self.transport.add(delay.clamp(0.0, 0.25));
    }

    pub fn record_processing(&mut self, seconds: f64) {
        self.processing.add(seconds.clamp(0.0, 0.1));
    }

    /// Minimum latency for a content period `period`.
    ///
    /// Picture B (and the motion field A -> B) is first needed for the earliest
    /// output between A and B that is not A itself. On a phase-locked grid that
    /// is one output interval after A, so the wait is `period - first_generated`,
    /// not a whole source period. The decision is taken `lead` seconds before
    /// the refresh becomes visible, so B must be ready that much earlier.
    pub fn base_latency(&self, period: f64, first_generated: f64) -> f64 {
        let q = self.config.latency_mode.percentile();
        let margin = self.config.latency_mode.margin();
        let t = if self.transport.is_empty() { 0.004 } else { self.transport.percentile(q) };
        let p = if self.processing.is_empty() { 0.006 } else { self.processing.percentile(q) };
        let l = if self.lead.is_empty() { 0.0 } else { self.lead.percentile(0.9) };
        if !self.config.interpolate {
            return t + margin;
        }
        (period - first_generated).max(0.0) + l + t + p + margin + self.late_boost
    }

    /// * `tick`: host time at which this refresh will be visible.
    /// * `display_interval`: refresh interval (1/60 for 60 Hz).
    /// * `frames`: kept pictures, oldest first.
    /// * `now`: host time at which this decision is taken; `None` means one
    ///   refresh before `tick` (a display link firing at the previous vsync).
    pub fn plan(&mut self, tick: f64, display_interval: f64, frames: &[PlannerFrame], now: Option<f64>) -> PresentationDecision {
        self.lead.add((tick - now.unwrap_or(tick - display_interval)).clamp(0.0, 0.1));
        let Some(newest) = frames.last().copied() else { return PresentationDecision::Nothing };

        // Output grid: present new content only on slots of the target rate.
        let out_interval = if self.config.target_output_rate > 0.0 {
            let n = (1.0 / self.config.target_output_rate / display_interval).round().max(1.0);
            n * display_interval
        } else {
            display_interval
        };
        let slot = (tick / out_interval).floor() as i64;
        if out_interval > display_interval * 1.5 && slot == self.last_output_slot {
            return PresentationDecision::RepeatLast;
        }
        self.last_output_slot = slot;

        if !self.config.interpolate {
            // Pass-through: newest picture, lowest latency.
            self.stats.real += 1;
            self.stats.latency = (tick - newest.time).max(0.0);
            return PresentationDecision::Real { id: newest.id };
        }

        // Content period from the regular gaps only: a still scene refreshes
        // slowly (static-hold, ~130 ms apart); counting those would inflate
        // the latency for the whole time it takes to recover after movement.
        let mut gaps: Vec<f64> =
            frames.windows(2).map(|w| w[1].time - w[0].time).filter(|&g| g > 0.004 && g <= 0.075).collect();
        gaps.sort_by(f64::total_cmp);
        if gaps.len() >= 2 {
            self.last_period = gaps[gaps.len() / 2];
        }
        let period = self.last_period;
        let ratio = period / out_interval;
        let lockable = ratio >= 0.95 && (ratio - ratio.round()).abs() < 0.08;
        // Earliest output after A that needs B: one output interval on a locked
        // grid; otherwise just past A's snap window.
        let first_generated =
            if lockable && ratio > 1.5 { out_interval } else { out_interval.min(period) * 0.25 };
        let base = self.base_latency(period, first_generated);

        // Phase-lock: choose the total latency L >= base such that output slots
        // land exactly on content times. Keep the locked L while it stays within
        // a hysteresis band around base, so ordinary fluctuation of the measured
        // processing time never moves the output phase (which would show one
        // real picture twice). For 24 -> 60 every output picture is generated at
        // its true phase and L simply follows base (up at once, down slowly).
        let target = tick - newest.time;
        let latency;
        if lockable {
            let cand = base + positive_mod(target - base, out_interval); // cheapest valid slot
            match self.locked_latency {
                Some(prev)
                    if prev >= base - 0.002
                        && wrapped_diff(target, prev, out_interval).abs() < display_interval * 0.25 =>
                {
                    let drift = wrapped_diff(target, prev, out_interval) * 0.05; // follow clock drift
                    if prev - cand >= out_interval * 0.9 {
                        // A whole slot cheaper is available (latency recovered after
                        // a hitch). Take it once it has held for 1.5 s, so a base that
                        // wobbles around a slot boundary never flaps between slots.
                        let since = *self.lower_since.get_or_insert(tick);
                        if tick - since > 1.5 {
                            latency = cand;
                            self.lower_since = None;
                        } else {
                            latency = prev + drift;
                        }
                    } else {
                        self.lower_since = None;
                        latency = prev + drift;
                    }
                }
                _ => {
                    latency = cand;
                    self.lower_since = None;
                }
            }
            self.locked_latency = Some(latency);
        } else {
            self.locked_latency = None;
            latency = base.max(self.smoothed_latency.unwrap_or(base) - 0.0001);
        }
        self.smoothed_latency = Some(latency);
        self.stats.latency = latency;
        let s = tick - latency;

        // Locate A <= s < B.
        let Some(b_index) = frames.iter().position(|f| f.time > s) else {
            // B not arrived yet: show the newest real picture. On time when the
            // output instant is the newest picture itself (B is not needed yet).
            // Only a late frame if pictures are still flowing; a still scene has
            // no B to wait for.
            let on_newest = s - newest.time <= out_interval.min(period) * 0.25;
            if !on_newest && tick - newest.time < period * 2.5 {
                self.note_late(tick);
            }
            self.stats.real += 1;
            return PresentationDecision::Real { id: newest.id };
        };
        if b_index == 0 {
            self.stats.real += 1;
            return PresentationDecision::Real { id: frames[0].id };
        }
        let (a, b) = (frames[b_index - 1], frames[b_index]);
        let gap = b.time - a.time;
        let snap = out_interval.min(gap) * 0.25;
        if s - a.time <= snap {
            self.stats.real += 1;
            return PresentationDecision::Real { id: a.id };
        }
        if b.time - s <= snap {
            self.stats.real += 1;
            return PresentationDecision::Real { id: b.id };
        }
        if gap > self.config.max_pair_gap {
            self.stats.discontinuities += 1;
            self.stats.real += 1;
            return PresentationDecision::Real { id: a.id };
        }
        if !a.motion_ready {
            self.note_late(tick);
            self.stats.real += 1;
            return PresentationDecision::Real { id: if s - a.time < gap / 2.0 { a.id } else { b.id } };
        }
        self.stats.generated += 1;
        self.relax_late(tick);
        PresentationDecision::Generated { a: a.id, b: b.id, phase: ((s - a.time) / gap).clamp(0.0, 1.0) }
    }

    fn note_late(&mut self, tick: f64) {
        self.stats.late += 1;
        self.late_boost = (self.late_boost + 0.002).min(0.020);
        self.last_late_tick = tick;
    }

    fn relax_late(&mut self, tick: f64) {
        if tick - self.last_late_tick > 1.0 {
            self.late_boost = (self.late_boost - 0.0002).max(0.0);
        }
    }
}

#[inline]
fn positive_mod(x: f64, m: f64) -> f64 {
    let r = x % m;
    if r < 0.0 { r + m } else { r }
}

#[inline]
fn wrapped_diff(a: f64, b: f64, m: f64) -> f64 {
    let mut d = (a - b) % m;
    if d > m / 2.0 {
        d -= m;
    }
    if d < -m / 2.0 {
        d += m;
    }
    d
}
