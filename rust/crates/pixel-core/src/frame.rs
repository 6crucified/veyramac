// SPDX-License-Identifier: GPL-3.0-only
//! Data contracts shared by every input backend and the engine.
//! Mirrors the role of upstream Veyra's pipeline/FramePacket.h: the frame
//! generation engine never needs to know where a picture came from.
//!
//! The picture itself (an IOSurface-backed CVPixelBuffer) lives in the
//! platform crates; this crate only carries its metadata.

use std::fmt;

/// Where frames come from. Diagnostics differ per kind; processing does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    CaptureCard,
    RemotePlay,
    File,
}

impl SourceKind {
    pub const ALL: [SourceKind; 3] = [SourceKind::CaptureCard, SourceKind::RemotePlay, SourceKind::File];

    pub fn label(self) -> &'static str {
        match self {
            SourceKind::CaptureCard => "HDMI Capture Card",
            SourceKind::RemotePlay => "PlayStation Remote Play",
            SourceKind::File => "Test Video / File",
        }
    }
}

/// Rational time on a source clock (CMTime equivalent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaTime {
    pub value: i64,
    pub timescale: i32,
}

impl MediaTime {
    pub const INVALID: MediaTime = MediaTime { value: 0, timescale: 0 };

    pub fn new(value: i64, timescale: i32) -> Self {
        Self { value, timescale }
    }

    pub fn from_seconds(s: f64, timescale: i32) -> Self {
        Self { value: (s * timescale as f64).round() as i64, timescale }
    }

    pub fn is_valid(self) -> bool {
        self.timescale > 0
    }

    pub fn seconds(self) -> f64 {
        if self.timescale == 0 { f64::NAN } else { self.value as f64 / self.timescale as f64 }
    }
}

/// Timestamps for one picture.
///
/// `presentation` is the source's own clock (capture PTS, stream PTS, file PTS).
/// `host_time` is the same instant mapped onto the mach host clock in seconds,
/// which is what the display link uses. `arrival` is when the picture reached
/// the engine (host seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameTimestamp {
    pub presentation: MediaTime,
    pub host_time: f64,
    pub arrival: f64,
}

impl FrameTimestamp {
    /// Transport delay between the picture's instant and its arrival.
    pub fn transport_delay(&self) -> f64 {
        self.arrival - self.host_time
    }
}

/// Four-character pixel format codes (CoreVideo `OSType`).
pub mod fourcc {
    pub const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
    pub const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
    pub const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
    pub const YUVS: u32 = u32::from_be_bytes(*b"yuvs");
    pub const UYVY: u32 = u32::from_be_bytes(*b"2vuy");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelLayout {
    Bgra8,
    Nv12VideoRange,
    Nv12FullRange,
    Yuy2,
    Unknown,
}

impl PixelLayout {
    /// Pixel formats the GPU ingest pass reads directly (zero-copy).
    pub const INGEST_FORMATS: [u32; 3] = [fourcc::NV12_VIDEO, fourcc::NV12_FULL, fourcc::BGRA];

    pub fn from_pixel_format(f: u32) -> Self {
        match f {
            fourcc::BGRA => PixelLayout::Bgra8,
            fourcc::NV12_VIDEO => PixelLayout::Nv12VideoRange,
            fourcc::NV12_FULL => PixelLayout::Nv12FullRange,
            fourcc::YUVS | fourcc::UYVY => PixelLayout::Yuy2,
            _ => PixelLayout::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PixelLayout::Bgra8 => "BGRA 8-bit",
            PixelLayout::Nv12VideoRange => "NV12 4:2:0 video range",
            PixelLayout::Nv12FullRange => "NV12 4:2:0 full range",
            PixelLayout::Yuy2 => "YUY2 4:2:2",
            PixelLayout::Unknown => "Unknown",
        }
    }
}

/// Negotiated stream format.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    /// Nominal transport rate (what the device/stream advertises). The actual
    /// content rate can be lower (a 30 fps game inside a 60 Hz HDMI signal).
    pub nominal_frame_rate: f64,
    pub layout: PixelLayout,
    pub is_hdr: bool,
}

impl fmt::Display for VideoFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}x{} @ {:.2} Hz, {}{}",
            self.width,
            self.height,
            self.nominal_frame_rate,
            self.layout.label(),
            if self.is_hdr { ", HDR" } else { "" }
        )
    }
}

/// Metadata of one decoded picture. The platform crates pair it with the
/// pixel buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameInfo {
    pub timestamp: FrameTimestamp,
    /// Monotonic per-provider sequence number.
    pub sequence: u64,
    /// Frames the transport reported lost immediately before this one.
    pub lost_before: u32,
    pub source: SourceKind,
}
