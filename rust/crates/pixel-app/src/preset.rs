// SPDX-License-Identifier: GPL-3.0-only
//! Quality / Balanced / Performance: the one picture setting most people need.
//! A preset sets the generator, its quality, the latency buffer and upscaling;
//! it is not stored on its own but read back from those settings ("Custom"
//! when they were changed under Advanced), so saved settings keep the same
//! keys as before.

use pixel_core::LatencyMode;
use pixel_engine::perf::{ai_upscaling_available, metalfx_available};
use pixel_engine::settings::{EngineSettings, FrameGenerator, UpscalingMode};
use pixel_gpu::QualityMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Quality,
    Balanced,
    Performance,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Quality, Preset::Balanced, Preset::Performance];

    pub fn title(self) -> &'static str {
        match self {
            Preset::Quality => "Quality",
            Preset::Balanced => "Balanced",
            Preset::Performance => "Performance",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Preset::Quality => "Cleanest generated frames and AI upscaling. A little more lag.",
            Preset::Balanced => "Good picture with moderate lag. Right for most games.",
            Preset::Performance => "Lowest lag and lightest GPU load. For fast shooters or older Macs.",
        }
    }

    /// (generator, quality, latency, upscaling) on this Mac.
    fn values(self) -> (FrameGenerator, QualityMode, LatencyMode, UpscalingMode) {
        let ai_up = if ai_upscaling_available() { UpscalingMode::Ai } else { UpscalingMode::Standard };
        match self {
            Preset::Quality => (
                if metalfx_available() { FrameGenerator::MetalFx } else { FrameGenerator::OpticalFlow },
                QualityMode::Quality,
                LatencyMode::Smoothest,
                ai_up,
            ),
            Preset::Balanced => (FrameGenerator::OpticalFlow, QualityMode::Balanced, LatencyMode::Balanced, ai_up),
            Preset::Performance => (FrameGenerator::OpticalFlow, QualityMode::Performance, LatencyMode::Lowest, UpscalingMode::Standard),
        }
    }

    pub fn apply(self, s: &mut EngineSettings) {
        let (g, q, l, u) = self.values();
        s.generator = g;
        s.quality = q;
        s.latency_mode = l;
        s.upscaling = u;
    }

    /// The preset these settings match, or None ("Custom").
    pub fn of(s: &EngineSettings) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.values() == (s.generator, s.quality, s.latency_mode, s.upscaling))
    }
}
