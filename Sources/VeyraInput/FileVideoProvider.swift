// SPDX-License-Identifier: GPL-3.0-only
// Test video / file input: decodes with AVAssetReader (VideoToolbox hardware
// decode) and releases pictures in real time according to their timestamps,
// so the engine sees a live-like source. Also hosts the synthetic test pattern.
import AVFoundation
import CoreMedia
import Foundation
import VeyraCore

public final class FileVideoProvider: VideoInputProvider, @unchecked Sendable {
    public let kind = SourceKind.file
    public weak var sink: (any VideoFrameSink)?
    public var loop = true
    /// The file's audio, delayed by the engine's presentation latency.
    public let audio = FileAudioPlayer()

    private let state_ = Locked<ProviderState>(.idle)
    private let format_ = Locked<VideoFormat?>(nil)
    private let diag = Locked(SourceDiagnostics())
    public var state: ProviderState { state_.snapshot }
    public var format: VideoFormat? { format_.snapshot }
    public var diagnostics: SourceDiagnostics { diag.snapshot }

    private var task: Task<Void, Never>?
    private var sequence: UInt64 = 0

    /// Special endpoint id for the built-in synthetic scene.
    public static let testPatternID = "veyra:test-pattern"
    /// Synthetic scene settings: content rate and transport rate (60 with content 30 => repeats).
    public var patternContentRate: Double = 30
    public var patternTransportRate: Double = 60

    public init() {}

    public func endpoints() async -> [InputEndpoint] {
        [InputEndpoint(id: FileVideoProvider.testPatternID, name: "Synthetic test pattern",
                       detail: "1080p moving scene, 30 fps content in a 60 Hz transport (exercises repeat removal)", kind: .file)]
    }

    public func start(endpoint: InputEndpoint) async throws {
        await stop()
        setState(.connecting(endpoint.name))
        if endpoint.id == FileVideoProvider.testPatternID {
            startPattern()
            return
        }
        let url = URL(fileURLWithPath: endpoint.id)
        let asset = AVURLAsset(url: url)
        guard let track = try await asset.loadTracks(withMediaType: .video).first else {
            throw ProviderError("No video track in \(url.lastPathComponent)")
        }
        let size = try await track.load(.naturalSize)
        let fps = try await track.load(.nominalFrameRate)
        let fmt = VideoFormat(width: Int(size.width), height: Int(size.height), nominalFrameRate: Double(fps), layout: .nv12VideoRange)
        format_.write { $0 = fmt }
        sink?.provider(self, didChange: fmt)
        task = Task.detached(priority: .userInitiated) { [weak self] in
            await self?.playLoop(asset: asset, track: track)
        }
    }

    public func stop() async {
        task?.cancel()
        await task?.value
        task = nil
        audio.stop()
        setState(.idle)
    }

    private func setState(_ s: ProviderState) {
        state_.write { $0 = s }
        sink?.provider(self, didChange: s)
    }

    private func playLoop(asset: AVAsset, track: AVAssetTrack) async {
        setState(.running)
        var hostBase = HostClock.now() + 0.05
        var firstPass = true
        repeat {
            do {
                let reader = try AVAssetReader(asset: asset)
                let out = AVAssetReaderTrackOutput(track: track, outputSettings: [
                    kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                    kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
                    kCVPixelBufferMetalCompatibilityKey as String: true,
                ])
                out.alwaysCopiesSampleData = false
                reader.add(out)
                guard reader.startReading() else { throw reader.error ?? ProviderError("cannot read file") }
                var firstPTS: CMTime?
                var lastHost = hostBase
                while !Task.isCancelled, let sb = out.copyNextSampleBuffer() {
                    guard let pb = CMSampleBufferGetImageBuffer(sb) else { continue }
                    let pts = CMSampleBufferGetPresentationTimeStamp(sb)
                    if firstPTS == nil {
                        firstPTS = pts
                        // Loop passes follow the previous pass's audio; the first one starts fresh.
                        audio.play(asset: asset, anchorPTS: pts, anchorHost: hostBase, flush: firstPass)
                        firstPass = false
                    }
                    let due = hostBase + (pts - firstPTS!).seconds
                    let wait = due - HostClock.now()
                    if wait > 0 { try? await Task.sleep(nanoseconds: UInt64(wait * 1e9)) }
                    let now = HostClock.now()
                    if now - due > 0.25 {                           // stalled (debugger, sleep): re-anchor
                        hostBase += now - due
                        audio.play(asset: asset, anchorPTS: pts, anchorHost: hostBase + (pts - firstPTS!).seconds, flush: true)
                    }
                    sequence += 1
                    diag.write { $0.framesReceived += 1 }
                    lastHost = due
                    sink?.provider(self, didOutput: VideoFrame(
                        pixelBuffer: pb, timestamp: FrameTimestamp(presentation: pts, hostTime: due, arrival: max(now, due)),
                        sequence: sequence, source: .file))
                }
                if reader.status == .failed { throw reader.error ?? ProviderError("decode failed") }
                hostBase = lastHost + 1.0 / max(1, Double(format?.nominalFrameRate ?? 30))
            } catch {
                diag.write { $0.record(error: error.localizedDescription) }
                setState(.failed(error.localizedDescription))
                return
            }
        } while loop && !Task.isCancelled
        setState(.idle)
    }

    private func startPattern() {
        let scene = SyntheticScene(width: 1920, height: 1080, cameraStep: (24, -6), objectStep: (-30, 12), objectSize: 300)
        let fmt = VideoFormat(width: 1920, height: 1080, nominalFrameRate: patternTransportRate, layout: .bgra8)
        format_.write { $0 = fmt }
        sink?.provider(self, didChange: fmt)
        let contentRate = patternContentRate, transport = patternTransportRate
        task = Task.detached(priority: .userInitiated) { [weak self] in
            guard let self else { return }
            var pool: CVPixelBufferPool?
            let attrs: [CFString: Any] = [kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
                                          kCVPixelBufferWidthKey: 1920, kCVPixelBufferHeightKey: 1080,
                                          kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
                                          kCVPixelBufferMetalCompatibilityKey: true]
            CVPixelBufferPoolCreate(nil, [kCVPixelBufferPoolMinimumBufferCountKey: 6] as CFDictionary, attrs as CFDictionary, &pool)
            self.setState(.running)
            let start = HostClock.now() + 0.05
            var n = 0
            var cached: (Int, CVPixelBuffer)?
            while !Task.isCancelled {
                let due = start + Double(n) / transport
                let wait = due - HostClock.now()
                if wait > 0 { try? await Task.sleep(nanoseconds: UInt64(wait * 1e9)) }
                // Content advances at contentRate; the transport repeats pictures in between.
                let contentIndex = Int((Double(n) * contentRate / transport).rounded(.down))
                let pb: CVPixelBuffer
                if let c = cached, c.0 == contentIndex { pb = c.1 }
                else {
                    // Wrap the scene every 8 s so the object stays on screen.
                    guard let r = scene.render(at: Double(contentIndex % Int(contentRate * 8)), pool: pool) else { continue }
                    pb = r
                    cached = (contentIndex, r)
                }
                self.sequence += 1
                self.diag.write { $0.framesReceived += 1 }
                let now = HostClock.now()
                self.sink?.provider(self, didOutput: VideoFrame(
                    pixelBuffer: pb, timestamp: FrameTimestamp(presentation: CMTime(value: CMTimeValue(n), timescale: CMTimeScale(transport)),
                                                               hostTime: due, arrival: max(now, due)),
                    sequence: self.sequence, source: .file))
                n += 1
            }
            self.setState(.idle)
        }
    }
}
