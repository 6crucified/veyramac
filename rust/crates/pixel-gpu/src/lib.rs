// SPDX-License-Identifier: GPL-3.0-only
//! Pixel GPU: Metal frame interpolation (ingest -> luma pyramid ->
//! bidirectional DIS motion -> occlusion-aware synthesis). Rust port of the
//! Swift `PixelGPU` target.

pub mod context;
pub mod interpolator;
pub mod metalfx;
pub mod neural;
pub mod pixbuf;
pub mod readback;

pub use context::*;
pub use interpolator::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GpuError {
    NoDevice,
    Compile(String),
    Resource(String),
    UnsupportedFormat(String),
    CommandBuffer(String),
}

impl std::fmt::Display for GpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GpuError::NoDevice => write!(f, "No Metal device available"),
            GpuError::Compile(s) => write!(f, "Metal shader compilation failed: {s}"),
            GpuError::Resource(s) => write!(f, "GPU resource allocation failed: {s}"),
            GpuError::UnsupportedFormat(s) => write!(f, "Unsupported pixel format: {s}"),
            GpuError::CommandBuffer(s) => write!(f, "GPU command failed: {s}"),
        }
    }
}

impl std::error::Error for GpuError {}
