// SPDX-License-Identifier: GPL-3.0-only
//! Engine settings (persisted, same JSON as the Swift app) and metrics.

use pixel_core::{FrameGenerationMode, LatencyMode, ProviderState, SourceDiagnostics, SourceKind, VideoFormat};
use pixel_gpu::QualityMode;
use pixel_input::capture::CaptureRequest;
use pixel_input::feedback::FeedbackStats;
use pixel_input::remoteplay::RemotePlaySettings;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum UpscalingMode {
    #[default]
    #[serde(rename = "AI Super Resolution")]
    Ai,
    #[serde(rename = "Standard (bilinear)")]
    Standard,
}

impl UpscalingMode {
    pub const ALL: [UpscalingMode; 2] = [UpscalingMode::Ai, UpscalingMode::Standard];
    pub fn label(self) -> &'static str {
        match self {
            UpscalingMode::Ai => "AI Super Resolution",
            UpscalingMode::Standard => "Standard (bilinear)",
        }
    }
}

/// What makes the in-between pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize)]
pub enum FrameGenerator {
    #[default]
    #[serde(rename = "Pixel optical flow")]
    OpticalFlow,
    #[serde(rename = "Apple AI (Neural Engine)")]
    AppleAi,
    /// PixelFrameGen: MetalFX frame interpolation fed with Pixel's optical
    /// flow and a flat depth plane (macOS 26+, experimental). Midpoints only.
    #[serde(rename = "MetalFX (experimental)")]
    MetalFx,
}

// Settings saved before the rename to Pixel say "Veyra optical flow".
impl<'de> Deserialize<'de> for FrameGenerator {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(d)?.as_str() {
            "Pixel optical flow" | "Veyra optical flow" => FrameGenerator::OpticalFlow,
            "Apple AI (Neural Engine)" => FrameGenerator::AppleAi,
            "MetalFX (experimental)" => FrameGenerator::MetalFx,
            other => return Err(serde::de::Error::custom(format!("Unknown generator {other}"))),
        })
    }
}

impl FrameGenerator {
    pub const ALL: [FrameGenerator; 3] = [FrameGenerator::OpticalFlow, FrameGenerator::AppleAi, FrameGenerator::MetalFx];
    pub fn label(self) -> &'static str {
        match self {
            FrameGenerator::OpticalFlow => "Pixel optical flow",
            FrameGenerator::AppleAi => "Apple AI (Neural Engine)",
            FrameGenerator::MetalFx => "MetalFX (experimental)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EngineSettings {
    /// Bumped when defaults change meaningfully; older saved settings are replaced.
    pub version: u32,
    pub frame_generation: FrameGenerationMode,
    /// How much jitter buffering the output timeline keeps (input lag vs. late frames).
    pub latency_mode: LatencyMode,
    /// Plan and render each refresh just before its deadline.
    pub just_in_time_rendering: bool,
    /// Output frame rate; 0 = match the display refresh rate.
    #[serde(rename = "targetOutputFPS")]
    pub target_output_fps: f64,
    pub quality: QualityMode,
    pub remove_repeats: bool,
    pub vsync: bool,
    pub mark_generated_frames: bool,
    /// Drop to Performance automatically when the Mac gets hot.
    pub thermal_adaptation: bool,
    pub capture_request: CaptureRequest,
    pub remote_play: RemotePlaySettings,
    pub upscaling: UpscalingMode,
    pub generator: FrameGenerator,
    /// Left half shows the last real picture (source rate), right half the
    /// generated output. For judging frame generation side by side.
    pub split_compare: bool,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            version: 3,
            frame_generation: FrameGenerationMode::Auto,
            latency_mode: LatencyMode::Balanced,
            just_in_time_rendering: true,
            target_output_fps: 0.0,
            quality: QualityMode::Balanced,
            remove_repeats: true,
            vsync: true,
            mark_generated_frames: false,
            thermal_adaptation: true,
            capture_request: CaptureRequest::default(),
            remote_play: RemotePlaySettings::default(),
            upscaling: UpscalingMode::Ai,
            generator: FrameGenerator::OpticalFlow,
            split_compare: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineMetrics {
    pub source_kind: Option<SourceKind>,
    pub provider_state: ProviderState,
    pub format: Option<VideoFormat>,
    /// Pictures arriving per second.
    pub transport_fps: f64,
    /// Distinct pictures per second (after repeat removal).
    pub content_fps: f64,
    /// Pictures presented per second.
    pub output_fps: f64,
    pub generated_fps: f64,
    pub display_hz: f64,
    pub effective_output_fps: f64,
    pub interpolating: bool,
    pub status: String,
    /// Content instant -> on screen (planner latency).
    pub latency_ms: f64,
    /// A Remote Play session takes controller input.
    pub controls_linked: bool,
    pub feedback: FeedbackStats,
    /// Capture card + Remote Play controls link state ("" when not used).
    pub controls_status: String,
    /// Content instant -> arrival (capture/network/decode).
    pub transport_ms: f64,
    pub motion_gpu_ms: f64,
    pub synth_gpu_ms: f64,
    /// Arrival -> motion ready.
    pub processing_ms: f64,
    pub gpu_utilization: Option<f64>,
    pub memory_mb: f64,
    pub thermal: String,
    pub quality: QualityMode,
    pub repeats_removed: u64,
    pub hud_only_repeats: u64,
    pub engine_drops: u64,
    pub late_frames: u64,
    pub discontinuities: u64,
    pub real_presented: u64,
    pub generated_presented: u64,
    pub source: SourceDiagnostics,
    /// Output scaling in use ("AI 3840×2160", "Bilinear", "" when not scaling up).
    pub upscaler: String,
    /// Neural Engine time per upscaled picture.
    pub upscale_ms: f64,
    pub generator: FrameGenerator,
    pub ai_gen_ms: f64,
    pub ai_generated: u64,
    pub ai_fallbacks: u64,
    pub metalfx_generated: u64,
    /// Why MetalFX is not in use, when chosen.
    pub metalfx_status: String,
    pub errors: Vec<String>,
}
