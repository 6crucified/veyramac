// SPDX-License-Identifier: GPL-3.0-only
//! Yes/No decision for the performance test: can this Mac interpolate a
//! 1080p30 source to 60 fps and upscale every output picture to 4K in real time?

/// What the test checks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerformanceTarget {
    pub source_width: u32,
    pub source_height: u32,
    pub source_fps: f64,
    pub output_fps: f64,
    pub output_width: u32,
    pub output_height: u32,
    /// Share of each deadline a stage may use at p95. 0.75 is the live
    /// engine's own limit (above it, it drops AI upscaling to avoid stutter).
    pub max_budget_share: f64,
    /// Missed deadlines (late source pictures + late output refreshes) allowed.
    pub max_missed_fraction: f64,
    /// Refreshes each AI upscale may take (pipeline depth), 1 = synchronous.
    pub upscale_depth: u32,
}

impl Default for PerformanceTarget {
    fn default() -> Self {
        Self {
            source_width: 1920,
            source_height: 1080,
            source_fps: 30.0,
            output_fps: 60.0,
            output_width: 3840,
            output_height: 2160,
            max_budget_share: 0.75,
            max_missed_fraction: 0.01,
            upscale_depth: 1,
        }
    }
}

impl PerformanceTarget {
    /// One source period in ms.
    pub fn pair_budget_ms(&self) -> f64 {
        1000.0 / self.source_fps
    }
    pub fn output_interval_ms(&self) -> f64 {
        1000.0 / self.output_fps
    }
    /// Deadline of one 4K upscale: `upscale_depth` refreshes.
    pub fn upscale_budget_ms(&self) -> f64 {
        self.output_interval_ms() * self.upscale_depth.max(1) as f64
    }
    pub fn limit_ms(&self) -> f64 {
        self.pair_budget_ms() * self.max_budget_share
    }
    /// Output pictures per source picture (2 at 30 → 60).
    pub fn outputs_per_pair(&self) -> u32 {
        ((self.output_fps / self.source_fps).round() as u32).max(1)
    }
}

/// Measurement of one configuration, paced like live streaming.
///
/// `pair_ms_p50/p95` are the load of the tighter stage expressed in ms of one
/// source period: max(generation / source period, presentation / output
/// interval) x source period.
#[derive(Clone, Debug, PartialEq)]
pub struct QualityMeasurement {
    pub quality: String,
    pub pair_ms_p50: f64,
    pub pair_ms_p95: f64,
    pub pairs: usize,
    /// Generation (ingest + motion + generated picture), ms from its arrival, p95.
    pub generation_ms_p95: f64,
    /// One output picture: upscale + present, ms from its refresh start, p95.
    pub present_ms_p95: f64,
    /// Late source pictures and missed output refreshes, 0...1.
    pub missed_fraction: f64,
}

impl QualityMeasurement {
    pub fn fits(&self, target: &PerformanceTarget, slowdown: f64) -> bool {
        self.pair_ms_p95 * slowdown <= target.limit_ms() && self.missed_fraction <= target.max_missed_fraction
    }
}

/// Long paced run of one configuration; `window_cost_ms` holds the p95 load
/// of each one-second window.
#[derive(Clone, Debug, PartialEq)]
pub struct SustainedMeasurement {
    pub quality: String,
    pub window_cost_ms: Vec<f64>,
    pub pairs: usize,
    pub seconds: f64,
    pub missed_fraction: f64,
}

impl SustainedMeasurement {
    fn mean(s: &[f64]) -> f64 {
        if s.is_empty() { 0.0 } else { s.iter().sum::<f64>() / s.len() as f64 }
    }
    fn quarter(&self) -> usize {
        (self.window_cost_ms.len() / 4).max(1)
    }
    /// Mean cost in the first quarter of the run (before heat-up).
    pub fn early_cost_ms(&self) -> f64 {
        let q = self.quarter().min(self.window_cost_ms.len());
        Self::mean(&self.window_cost_ms[..q])
    }
    /// Mean cost in the last quarter of the run (after heat-up).
    pub fn late_cost_ms(&self) -> f64 {
        let n = self.window_cost_ms.len();
        let q = self.quarter().min(n);
        Self::mean(&self.window_cost_ms[n - q..])
    }
    /// How much slower the GPU got by the end (1 = no throttling).
    pub fn slowdown(&self) -> f64 {
        let e = self.early_cost_ms();
        if e > 0.0 { (self.late_cost_ms() / e).max(1.0) } else { 1.0 }
    }
    pub fn pairs_per_second(&self) -> f64 {
        if self.seconds > 0.0 { self.pairs as f64 / self.seconds } else { 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PerformanceVerdict {
    pub possible: bool,
    /// Highest quality mode that fits, if any.
    pub recommended_quality: Option<String>,
    /// Expected worst-case (p95, after heat-up) GPU time per source pair at the recommended mode.
    pub expected_pair_ms: f64,
    /// expected_pair_ms / one source period.
    pub budget_share: f64,
    pub slowdown: f64,
    pub reasons: Vec<String>,
}

impl PerformanceVerdict {
    /// `sweep` is ordered from highest to lowest quality.
    pub fn evaluate(
        target: &PerformanceTarget,
        sweep: &[QualityMeasurement],
        sustained: Option<&SustainedMeasurement>,
        thermal_critical: bool,
    ) -> PerformanceVerdict {
        let mut reasons = Vec::new();
        let slowdown = sustained.map_or(1.0, |s| s.slowdown());
        if slowdown > 1.15 {
            reasons.push(format!(
                "The GPU slowed down by {:.0} % under sustained load (heat).",
                (slowdown - 1.0) * 100.0
            ));
        }
        // Worst case for each mode = short-run p95 scaled by the sustained slowdown.
        let pick = sweep.iter().find(|m| m.fits(target, slowdown));
        let shown = pick.or_else(|| sweep.iter().min_by(|a, b| a.pair_ms_p95.total_cmp(&b.pair_ms_p95)));
        let expected = shown.map_or(f64::INFINITY, |m| m.pair_ms_p95) * slowdown;
        let mut possible = pick.is_some();
        if sweep.is_empty() {
            possible = false;
            reasons.push("No measurement completed.".into());
        } else if let Some(p) = pick {
            reasons.push(format!(
                "{}: generation takes {:.1} ms of each {:.1} ms source frame and 4K upscaling {:.1} ms of its {:.1} ms deadline (worst case, both running at once); {:.1} % of deadlines missed.",
                p.quality,
                p.generation_ms_p95 * slowdown,
                target.pair_budget_ms(),
                p.present_ms_p95 * slowdown,
                target.upscale_budget_ms(),
                p.missed_fraction * 100.0
            ));
        } else if let Some(s) = shown {
            reasons.push(format!(
                "Even the best option, {}, needs {:.1} ms of each {:.1} ms source frame for generation and {:.1} ms of its {:.1} ms deadline for 4K upscaling (limit {:.0} % of each), missing {:.1} % of deadlines.",
                s.quality,
                s.generation_ms_p95 * slowdown,
                target.pair_budget_ms(),
                s.present_ms_p95 * slowdown,
                target.upscale_budget_ms(),
                target.max_budget_share * 100.0,
                s.missed_fraction * 100.0
            ));
        }
        if let (Some(s), Some(p)) = (sustained, pick) {
            if p.quality == s.quality && s.missed_fraction > target.max_missed_fraction {
                possible = false;
                reasons.push(format!(
                    "Over the long run {:.1} % of deadlines were missed (visible stutter); at most {:.0} % is acceptable.",
                    s.missed_fraction * 100.0,
                    target.max_missed_fraction * 100.0
                ));
            }
        }
        if thermal_critical {
            possible = false;
            reasons.push("The Mac reached a critical thermal state during the test.".into());
        }
        PerformanceVerdict {
            possible,
            recommended_quality: if possible { pick.map(|p| p.quality.clone()) } else { None },
            expected_pair_ms: expected,
            budget_share: expected / target.pair_budget_ms(),
            slowdown,
            reasons,
        }
    }
}
