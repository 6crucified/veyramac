// SPDX-License-Identifier: GPL-3.0-only
// HDMI capture cards (UVC / USB Video Class devices such as Elgato HD60 X,
// AVerMedia Live Gamer, generic MS2130 dongles) through AVFoundation.
//
// HDCP: protected HDMI content is not decrypted. A PS5 must have
// Settings > System > HDMI > "Enable HDCP" turned off for capture cards to
// receive a picture; Veyra does nothing to bypass HDCP.
import AVFoundation
import CoreMedia
import Foundation
import VeyraCore

public struct CaptureRequest: Sendable, Equatable {
    public var width: Int = 1920
    public var height: Int = 1080
    public var maxFrameRate: Double = 60
    public init(width: Int = 1920, height: Int = 1080, maxFrameRate: Double = 60) {
        self.width = width
        self.height = height
        self.maxFrameRate = maxFrameRate
    }
}

public final class CaptureCardProvider: NSObject, VideoInputProvider, AVCaptureVideoDataOutputSampleBufferDelegate, @unchecked Sendable {
    public let kind = SourceKind.captureCard
    public weak var sink: (any VideoFrameSink)?
    public var request = CaptureRequest()

    private let state_ = Locked<ProviderState>(.idle)
    private let format_ = Locked<VideoFormat?>(nil)
    private let diag = Locked(SourceDiagnostics())
    public var state: ProviderState { state_.snapshot }
    public var format: VideoFormat? { format_.snapshot }
    public var diagnostics: SourceDiagnostics { diag.snapshot }

    private let sessionQueue = DispatchQueue(label: "veyra.capture.session")
    private let outputQueue = DispatchQueue(label: "veyra.capture.output", qos: .userInteractive)
    private var session: AVCaptureSession?
    private var deviceID: String?
    private var sequence: UInt64 = 0
    private var observers: [NSObjectProtocol] = []
    private var lastSize: (Int, Int) = (0, 0)

    public override init() { super.init() }

    public static func discoverySession() -> AVCaptureDevice.DiscoverySession {
        AVCaptureDevice.DiscoverySession(deviceTypes: [.external, .builtInWideAngleCamera, .continuityCamera],
                                         mediaType: .video, position: .unspecified)
    }

    public func endpoints() async -> [InputEndpoint] {
        CaptureCardProvider.discoverySession().devices
            .sorted { ($0.deviceType == .external ? 0 : 1) < ($1.deviceType == .external ? 0 : 1) }
            .map { d in
                let modes = d.formats.map { f -> (Int32, Int32, Double) in
                    let dim = CMVideoFormatDescriptionGetDimensions(f.formatDescription)
                    return (dim.width, dim.height, f.videoSupportedFrameRateRanges.map(\.maxFrameRate).max() ?? 0)
                }
                let top = modes.max { ($0.0 * $0.1, $0.2) < ($1.0 * $1.1, $1.2) }
                let best = top.map { "\($0.0)x\($0.1)@\(Int($0.2.rounded()))" } ?? ""
                let kindLabel = d.deviceType == .external ? "External (USB/UVC)" : "Built-in camera"
                return InputEndpoint(id: d.uniqueID, name: d.localizedName,
                                     detail: "\(kindLabel) · \(d.manufacturer) · up to \(best)", kind: .captureCard)
            }
    }

    /// Picks the format closest to the request (exact size preferred, then highest fps <= max, then 420v).
    static func bestFormat(for device: AVCaptureDevice, request: CaptureRequest) -> (AVCaptureDevice.Format, Double)? {
        var best: (AVCaptureDevice.Format, Double, Int)?
        for f in device.formats {
            let dim = CMVideoFormatDescriptionGetDimensions(f.formatDescription)
            let sub = CMFormatDescriptionGetMediaSubType(f.formatDescription)
            let fps = f.videoSupportedFrameRateRanges.map(\.maxFrameRate).filter { $0 <= request.maxFrameRate + 0.5 }.max() ?? 0
            guard fps > 0 else { continue }
            let sizePenalty = abs(Int(dim.width) - request.width) + abs(Int(dim.height) - request.height)
            let score = sizePenalty * 1000 - Int(fps * 10) - (sub == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ? 1 : 0)
            if best == nil || score < best!.2 { best = (f, fps, score) }
        }
        return best.map { ($0.0, $0.1) }
    }

    public func start(endpoint: InputEndpoint) async throws {
        await stop()
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: break
        case .notDetermined:
            guard await AVCaptureDevice.requestAccess(for: .video) else { throw ProviderError("Camera access denied. Allow Veyra in System Settings > Privacy & Security > Camera.") }
        default:
            throw ProviderError("Camera access denied. Allow Veyra in System Settings > Privacy & Security > Camera.")
        }
        setState(.connecting(endpoint.name))
        deviceID = endpoint.id
        installObservers()
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            sessionQueue.async {
                do { try self.configureAndRun(); cont.resume() } catch { cont.resume(throwing: error) }
            }
        }
    }

    private func configureAndRun() throws {
        guard let id = deviceID, let device = AVCaptureDevice(uniqueID: id) else {
            throw ProviderError("Capture device not found")
        }
        let session = AVCaptureSession()
        session.beginConfiguration()
        let input = try AVCaptureDeviceInput(device: device)
        guard session.canAddInput(input) else { throw ProviderError("Cannot use \(device.localizedName) as input") }
        session.addInput(input)

        let output = AVCaptureVideoDataOutput()
        let available = output.availableVideoPixelFormatTypes
        let pixel = PixelLayout.ingestFormats.first(where: available.contains) ?? kCVPixelFormatType_32BGRA
        output.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: pixel,
                                kCVPixelBufferMetalCompatibilityKey as String: true]
        output.alwaysDiscardsLateVideoFrames = true       // never queue stale pictures
        output.setSampleBufferDelegate(self, queue: outputQueue)
        guard session.canAddOutput(output) else { throw ProviderError("Cannot add video output") }
        session.addOutput(output)
        session.commitConfiguration()

        var fps = 30.0
        if let (fmt, rate) = CaptureCardProvider.bestFormat(for: device, request: request) {
            try device.lockForConfiguration()
            device.activeFormat = fmt
            let d = CMTime(value: 1000, timescale: CMTimeScale(rate * 1000))
            device.activeVideoMinFrameDuration = d
            device.activeVideoMaxFrameDuration = d
            device.unlockForConfiguration()
            fps = rate
        }
        let dim = CMVideoFormatDescriptionGetDimensions(device.activeFormat.formatDescription)
        let fmt = VideoFormat(width: Int(dim.width), height: Int(dim.height), nominalFrameRate: fps,
                              layout: PixelLayout(pixelFormat: pixel))
        format_.write { $0 = fmt }
        sink?.provider(self, didChange: fmt)
        session.startRunning()
        self.session = session
        Log.input.info("Capture started: \(device.localizedName, privacy: .public) \(fmt.description, privacy: .public)")
        setState(.running)
    }

    public func stop() async {
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            sessionQueue.async {
                self.session?.stopRunning()
                self.session = nil
                cont.resume()
            }
        }
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = []
        setState(.idle)
    }

    private func setState(_ s: ProviderState) {
        state_.write { $0 = s }
        sink?.provider(self, didChange: s)
    }

    private func installObservers() {
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: AVCaptureDevice.wasDisconnectedNotification, object: nil, queue: nil) { [weak self] n in
            guard let self, let d = n.object as? AVCaptureDevice, d.uniqueID == self.deviceID else { return }
            self.diag.write { $0.record(error: "Device disconnected") }
            self.setState(.interrupted("device disconnected — waiting for it to return"))
            self.sessionQueue.async { self.session?.stopRunning(); self.session = nil }
        })
        observers.append(nc.addObserver(forName: AVCaptureDevice.wasConnectedNotification, object: nil, queue: nil) { [weak self] n in
            guard let self, let d = n.object as? AVCaptureDevice, d.uniqueID == self.deviceID else { return }
            Log.input.info("Capture device reconnected")
            self.sessionQueue.async {
                do { try self.configureAndRun() } catch {
                    self.diag.write { $0.record(error: "Reconnect failed: \(error.localizedDescription)") }
                    self.setState(.failed(error.localizedDescription))
                }
            }
        })
        observers.append(nc.addObserver(forName: AVCaptureSession.runtimeErrorNotification, object: nil, queue: nil) { [weak self] n in
            guard let self, let s = n.object as? AVCaptureSession, s === self.session else { return }
            let err = (n.userInfo?[AVCaptureSessionErrorKey] as? Error)?.localizedDescription ?? "unknown"
            self.diag.write { $0.record(error: "Runtime error: \(err)") }
            self.setState(.interrupted(err))
            self.sessionQueue.asyncAfter(deadline: .now() + 1) { s.startRunning(); if s.isRunning { self.setState(.running) } }
        })
    }

    // MARK: AVCaptureVideoDataOutputSampleBufferDelegate

    public func captureOutput(_ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard let pb = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let arrival = HostClock.now()
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let host = HostClock.hostSeconds(pts, on: session?.synchronizationClock)
        let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
        if (w, h) != lastSize {
            lastSize = (w, h)
            if var f = format_.snapshot, f.width != w || f.height != h {
                f.width = w; f.height = h
                format_.write { $0 = f }
                sink?.provider(self, didChange: f)
            }
        }
        sequence += 1
        diag.write { $0.framesReceived += 1 }
        let frame = VideoFrame(pixelBuffer: pb,
                               timestamp: FrameTimestamp(presentation: pts, hostTime: min(host, arrival), arrival: arrival),
                               sequence: sequence, source: .captureCard)
        sink?.provider(self, didOutput: frame)
    }

    public func captureOutput(_ output: AVCaptureOutput, didDrop sampleBuffer: CMSampleBuffer, from connection: AVCaptureConnection) {
        diag.write { $0.framesDroppedBySource += 1 }
    }
}
