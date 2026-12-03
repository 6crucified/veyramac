// SPDX-License-Identifier: GPL-3.0-only
// Pixel for macOS — data contracts shared by every input backend and the engine.
// Mirrors the role of upstream Veyra's pipeline/FramePacket.h: the frame
// generation engine never needs to know where a picture came from.
import CoreMedia
import CoreVideo
import Foundation

/// Where frames come from. Diagnostics differ per kind; processing does not.
public enum SourceKind: String, Sendable, CaseIterable, Codable {
    case captureCard = "HDMI Capture Card"
    case remotePlay = "PlayStation Remote Play"
    case file = "Test Video / File"
}

/// Timestamps for one picture.
///
/// `presentation` is the source's own clock (capture PTS, stream PTS, file PTS).
/// `hostTime` is the same instant mapped onto the mach host clock in seconds
/// (`CACurrentMediaTime()` base), which is what the display link uses.
/// `arrival` is when the picture reached the engine (host seconds).
public struct FrameTimestamp: Sendable, Equatable {
    public var presentation: CMTime
    public var hostTime: Double
    public var arrival: Double

    public init(presentation: CMTime, hostTime: Double, arrival: Double) {
        self.presentation = presentation
        self.hostTime = hostTime
        self.arrival = arrival
    }

    /// Transport delay between the picture's instant and its arrival.
    public var transportDelay: Double { arrival - hostTime }
}

public enum PixelLayout: String, Sendable {
    case bgra8 = "BGRA 8-bit"
    case nv12VideoRange = "NV12 4:2:0 video range"
    case nv12FullRange = "NV12 4:2:0 full range"
    case yuy2 = "YUY2 4:2:2"
    case unknown = "Unknown"

    public init(pixelFormat: OSType) {
        switch pixelFormat {
        case kCVPixelFormatType_32BGRA: self = .bgra8
        case kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange: self = .nv12VideoRange
        case kCVPixelFormatType_420YpCbCr8BiPlanarFullRange: self = .nv12FullRange
        case kCVPixelFormatType_422YpCbCr8_yuvs, kCVPixelFormatType_422YpCbCr8: self = .yuy2
        default: self = .unknown
        }
    }

    /// Pixel formats the GPU ingest pass reads directly (zero-copy via CVMetalTextureCache).
    public static let ingestFormats: [OSType] = [
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        kCVPixelFormatType_32BGRA,
    ]
}

/// Negotiated stream format.
public struct VideoFormat: Sendable, Equatable, CustomStringConvertible {
    public var width: Int
    public var height: Int
    /// Nominal transport rate (what the device/stream advertises). The actual
    /// content rate can be lower (a 30 fps game inside a 60 Hz HDMI signal).
    public var nominalFrameRate: Double
    public var layout: PixelLayout
    public var isHDR: Bool

    public init(width: Int, height: Int, nominalFrameRate: Double, layout: PixelLayout, isHDR: Bool = false) {
        self.width = width
        self.height = height
        self.nominalFrameRate = nominalFrameRate
        self.layout = layout
        self.isHDR = isHDR
    }

    public var description: String {
        String(format: "%dx%d @ %.2f Hz, %@%@", width, height, nominalFrameRate, layout.rawValue, isHDR ? ", HDR" : "")
    }
}

/// One decoded picture from any backend. The pixel buffer must be IOSurface
/// backed so Metal can wrap it without a copy.
public struct VideoFrame: @unchecked Sendable {
    public let pixelBuffer: CVPixelBuffer
    public let timestamp: FrameTimestamp
    /// Monotonic per-provider sequence number.
    public let sequence: UInt64
    /// Frames the transport reported lost immediately before this one.
    public let lostBefore: Int
    public let source: SourceKind

    public init(pixelBuffer: CVPixelBuffer, timestamp: FrameTimestamp, sequence: UInt64,
                lostBefore: Int = 0, source: SourceKind) {
        self.pixelBuffer = pixelBuffer
        self.timestamp = timestamp
        self.sequence = sequence
        self.lostBefore = lostBefore
        self.source = source
    }

    public var width: Int { CVPixelBufferGetWidth(pixelBuffer) }
    public var height: Int { CVPixelBufferGetHeight(pixelBuffer) }
    public var layout: PixelLayout { PixelLayout(pixelFormat: CVPixelBufferGetPixelFormatType(pixelBuffer)) }
}

/// Converts a CMClock-based time to host seconds.
public enum HostClock {
    public static func now() -> Double {
        CMClockGetTime(CMClockGetHostTimeClock()).seconds
    }

    /// Maps `time` measured on `clock` onto the host clock.
    public static func hostSeconds(_ time: CMTime, on clock: CMClock?) -> Double {
        guard let clock, time.isValid else { return now() }
        let host = CMClockGetHostTimeClock()
        if clock === host { return time.seconds }
        return CMSyncConvertTime(time, from: clock, to: host).seconds
    }
}
