// SPDX-License-Identifier: GPL-3.0-only
//! Repeated-picture removal and content-rate detection for live sources.
//!
//! Port of the idea behind upstream Veyra's engine/ContentDedup.h and
//! engine/ContentCadence.h: a game locked to 30 fps behind a 60 Hz capture
//! repeats every picture. Interpolating across a still pair (or across a
//! doubled step) produces judder, so repeats are dropped and the surviving
//! pictures get content timestamps from a clamped phase-locked cadence.
//! The picture comparison itself runs on the GPU; this file holds the
//! decision logic only.

use crate::stats::RollingStats;

/// GPU-measured difference between a new picture and the last kept picture,
/// computed on a downsampled luma plane (averaging suppresses capture noise).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PictureDifference {
    /// Mean absolute luma difference, 0...1.
    pub mean_abs_diff: f64,
    /// Fraction of compared samples whose difference exceeds the noise band.
    pub changed_fraction: f64,
}

impl PictureDifference {
    pub fn new(mean_abs_diff: f64, changed_fraction: f64) -> Self {
        Self { mean_abs_diff, changed_fraction }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RepeatThresholds {
    /// Above this mean difference the picture is new.
    pub mean_abs_diff: f64,
    /// Above this fraction of changed samples the picture is new (small HUD changes count).
    pub changed_fraction: f64,
    /// A picture changing in less than this fraction of the frame, by much less
    /// than real new pictures, is a HUD-only redraw.
    pub local_change_fraction: f64,
}

impl Default for RepeatThresholds {
    fn default() -> Self {
        Self { mean_abs_diff: 0.6 / 255.0, changed_fraction: 0.0015, local_change_fraction: 0.06 }
    }
}

/// Snap a measured rate to a common video/game rate when close.
pub fn snap_frame_rate(r: f64) -> f64 {
    const COMMON: [f64; 17] =
        [23.976, 24.0, 25.0, 29.97, 30.0, 40.0, 45.0, 48.0, 50.0, 59.94, 60.0, 72.0, 90.0, 100.0, 119.88, 120.0, 144.0];
    if r <= 0.0 {
        return 0.0;
    }
    let best = COMMON.iter().copied().min_by(|a, b| (a - r).abs().total_cmp(&(b - r).abs())).unwrap();
    if (best - r).abs() / best < 0.03 { best } else { r }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CadenceReason {
    New,
    Cadence,
    Repeat,
    StaticHold,
}

impl CadenceReason {
    pub fn as_str(self) -> &'static str {
        match self {
            CadenceReason::New => "new",
            CadenceReason::Cadence => "cadence",
            CadenceReason::Repeat => "repeat",
            CadenceReason::StaticHold => "static-hold",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CadenceDecision {
    pub keep: bool,
    /// Content timestamp (host seconds) for kept pictures.
    pub content_time: f64,
    pub reason: CadenceReason,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CadenceStats {
    pub observed: u64,
    pub kept: u64,
    pub repeats: u64,
    pub held_static: u64,
    /// Repeats recognised despite a small local change (HUD/minimap redrawn at 60 Hz).
    pub partial_repeats: u64,
}

#[derive(Clone, Debug)]
pub struct ContentCadence {
    pub thresholds: RepeatThresholds,
    pub dedup_enabled: bool,
    stats: CadenceStats,
    last_sample_time: Option<f64>,
    last_content_time: Option<f64>,
    kept_intervals: RollingStats,
    sample_intervals: RollingStats,
    repeat_run: u32,
    /// Mean difference of recent genuinely new pictures (the scale of real motion).
    new_diffs: RollingStats,
}

impl Default for ContentCadence {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentCadence {
    pub fn new() -> Self {
        Self {
            thresholds: RepeatThresholds::default(),
            dedup_enabled: true,
            stats: CadenceStats::default(),
            last_sample_time: None,
            last_content_time: None,
            kept_intervals: RollingStats::new(48),
            sample_intervals: RollingStats::new(48),
            repeat_run: 0,
            new_diffs: RollingStats::new(16),
        }
    }

    pub fn stats(&self) -> CadenceStats {
        self.stats
    }

    pub fn reset(&mut self) {
        self.last_sample_time = None;
        self.last_content_time = None;
        self.kept_intervals.reset();
        self.sample_intervals.reset();
        self.repeat_run = 0;
        self.new_diffs.reset();
        self.stats = CadenceStats::default();
    }

    /// Median interval between kept pictures (content period), seconds.
    pub fn content_period(&self) -> Option<f64> {
        (self.kept_intervals.sample_count() >= 4).then(|| self.kept_intervals.percentile(0.5))
    }

    /// Median interval between transport samples, seconds.
    pub fn transport_period(&self) -> Option<f64> {
        (self.sample_intervals.sample_count() >= 4).then(|| self.sample_intervals.percentile(0.5))
    }

    pub fn content_rate(&self) -> f64 {
        self.content_period().map_or(0.0, |p| snap_frame_rate(1.0 / p))
    }

    pub fn transport_rate(&self) -> f64 {
        self.transport_period().map_or(0.0, |p| snap_frame_rate(1.0 / p))
    }

    /// * `sample_time`: host time of this transport sample.
    /// * `difference`: comparison against the last kept picture, `None` when
    ///   unavailable (first frame, format change); such samples are always kept.
    pub fn observe(&mut self, sample_time: f64, difference: Option<PictureDifference>) -> CadenceDecision {
        let d = self.observe_inner(sample_time, difference);
        self.last_sample_time = Some(sample_time);
        d
    }

    fn observe_inner(&mut self, sample_time: f64, difference: Option<PictureDifference>) -> CadenceDecision {
        self.stats.observed += 1;
        if let Some(last) = self.last_sample_time {
            let d = sample_time - last;
            if d > 0.0 && d < 0.25 {
                self.sample_intervals.add(d);
            }
            if d <= 0.0 || d > 0.5 {
                // clock jump or long gap: restart cadence
                self.last_content_time = None;
                self.kept_intervals.reset();
            }
        }

        let mut partial = false;
        let is_repeat = match difference {
            Some(diff) if self.dedup_enabled && self.last_content_time.is_some() => {
                let t = self.thresholds;
                if diff.mean_abs_diff <= t.mean_abs_diff && diff.changed_fraction <= t.changed_fraction {
                    true
                } else {
                    // HUD-aware: games such as GTA VI run the world at 30 fps but
                    // redraw the HUD/minimap every 60 Hz refresh. Such a picture
                    // changes only in a small area, by far less than real new
                    // pictures do; it is a repeat of the world picture. Only when
                    // the transport is faster than the content could be: on a
                    // 30 fps stream every picture is real.
                    let fast_transport = self.transport_period().unwrap_or(1.0 / 30.0) < 0.025;
                    if fast_transport && self.new_diffs.sample_count() >= 6 {
                        let typical = self.new_diffs.percentile(0.5);
                        if typical > 1.0 / 255.0
                            && diff.changed_fraction < t.local_change_fraction
                            && diff.mean_abs_diff < typical * 0.25
                        {
                            partial = true;
                        }
                    }
                    partial
                }
            }
            _ => false,
        };

        if is_repeat {
            self.repeat_run += 1;
            // A static picture (menu, pause) is still refreshed at the content
            // cadence so downstream timing never starves; such refreshes are
            // flagged so they are never interpolated against.
            if let (Some(period), Some(lc)) = (self.content_period(), self.last_content_time) {
                if sample_time - lc >= period * 4.0 {
                    self.stats.held_static += 1;
                    self.last_content_time = Some(sample_time);
                    return CadenceDecision { keep: true, content_time: sample_time, reason: CadenceReason::StaticHold };
                }
            }
            self.stats.repeats += 1;
            if partial {
                self.stats.partial_repeats += 1;
            }
            return CadenceDecision {
                keep: false,
                content_time: self.last_content_time.unwrap_or(sample_time),
                reason: CadenceReason::Repeat,
            };
        }

        let mut content_time = sample_time;
        let mut reason = CadenceReason::New;
        if let (Some(lc), Some(period)) = (self.last_content_time, self.content_period()) {
            // The picture changed after the previous transport sample and no later
            // than this one: clamp the cadence prediction into that window.
            let predicted = lc + period;
            let lower = self.last_sample_time.unwrap_or(lc) + 1e-4;
            if predicted >= lower && predicted <= sample_time && (predicted - sample_time).abs() < period * 0.5 {
                content_time = predicted;
                reason = CadenceReason::Cadence;
            }
        }
        if let Some(lc) = self.last_content_time {
            let d = content_time - lc;
            if d > 0.0 && d < 0.25 {
                self.kept_intervals.add(d);
            }
        }
        self.last_content_time = Some(content_time);
        self.repeat_run = 0;
        self.stats.kept += 1;
        if let Some(diff) = difference {
            if diff.mean_abs_diff > self.thresholds.mean_abs_diff {
                self.new_diffs.add(diff.mean_abs_diff);
            }
        }
        CadenceDecision { keep: true, content_time, reason }
    }
}

/// Decides whether frame generation should run for a content/output rate pair.
/// A 60 fps Remote Play stream on a 60 Hz display is passed through untouched;
/// a 30 fps game inside a 60 Hz capture is interpolated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum FrameGenerationMode {
    #[default]
    #[serde(rename = "Auto")]
    Auto,
    #[serde(rename = "Always")]
    On,
    #[serde(rename = "Off (pass-through)")]
    Off,
}

impl FrameGenerationMode {
    pub const ALL: [FrameGenerationMode; 3] = [FrameGenerationMode::Auto, FrameGenerationMode::On, FrameGenerationMode::Off];

    pub fn label(self) -> &'static str {
        match self {
            FrameGenerationMode::Auto => "Auto",
            FrameGenerationMode::On => "Always",
            FrameGenerationMode::Off => "Off (pass-through)",
        }
    }
}

pub fn should_interpolate(content_rate: f64, output_rate: f64, mode: FrameGenerationMode) -> bool {
    match mode {
        FrameGenerationMode::Off => false,
        FrameGenerationMode::On => content_rate > 0.0 && output_rate > content_rate * 1.05,
        FrameGenerationMode::Auto => content_rate > 0.0 && output_rate / content_rate >= 1.45,
    }
}
