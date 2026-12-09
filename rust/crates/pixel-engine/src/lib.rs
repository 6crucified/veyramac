// SPDX-License-Identifier: GPL-3.0-only
#![allow(deprecated, unused_unsafe)]
//! Pixel engine: wires a provider to the GPU interpolator and the
//! presentation planner, presents on a CAMetalLayer, adapts quality, and runs
//! the performance test. Rust port of the Swift `PixelEngine` target.

pub mod engine;
pub mod games;
pub mod monitor;
pub mod perf;
pub mod present;
pub mod render;
pub mod settings;
pub mod upscaler;

pub use engine::Engine;
pub use games::{DetectedGame, DetectionSource, GameProfile};
pub use settings::{EngineMetrics, EngineSettings, FrameGenerator, UpscalingMode};
