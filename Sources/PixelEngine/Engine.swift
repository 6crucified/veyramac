// SPDX-License-Identifier: GPL-3.0-only
// Pixel engine: any VideoInputProvider -> GPU ingest -> repeat removal ->
// bidirectional motion -> display-clocked synthesis/presentation.
//
// Threads:
//   provider queue   -> `provider(_:didOutput:)` hops to `queue` (serial engine queue)
//   engine queue     -> slot bookkeeping, encodes ingest/motion on the processing queue
//   Metal callbacks  -> hop back to the engine queue
//   display link     -> `renderOutput` (planner + synthesis on the present queue)
// The UI thread only reads `metrics` snapshots.
import CoreVideo
import Foundation
import Metal
import QuartzCore
import PixelCore
import PixelGPU
import PixelInput

public struct EngineSettings: Codable, Equatable, Sendable {
    /// Bumped when defaults change meaningfully; older saved settings are replaced.
    public var version = 3
    public var frameGeneration: FrameGenerationMode = .auto
    /// How much jitter buffering the output timeline keeps (input lag vs. late frames).
    public var latencyMode: LatencyMode = .balanced
    /// Plan and render each refresh just before its deadline instead of a whole
    /// refresh ahead (up to one refresh less input lag).
    public var justInTimeRendering = true
    /// Output frame rate; 0 = match the display refresh rate.
    public var targetOutputFPS: Double = 0
    public var quality: QualityMode = .balanced
    public var removeRepeats = true
    public var vsync = true
    public var markGeneratedFrames = false
    /// Drop to Performance automatically when the Mac gets hot (fanless MacBook Air).
    public var thermalAdaptation = true
    public var captureRequest = CaptureRequest()
    public var remotePlay = RemotePlaySettings()
    /// How the output is scaled up to the display.
    public var upscaling: UpscalingMode = .ai
    /// What makes the in-between pictures.
    public var generator: FrameGenerator = .opticalFlow
    public init() {}

    enum CodingKeys: String, CodingKey {
        case version, frameGeneration, latencyMode, justInTimeRendering, targetOutputFPS, quality, removeRepeats, vsync
        case markGeneratedFrames, thermalAdaptation, captureRequest, remotePlay, upscaling, generator
    }

    /// Missing keys (settings saved by an older build) keep their defaults.
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        func v<T: Decodable>(_ k: CodingKeys, _ def: T) -> T { (try? c.decodeIfPresent(T.self, forKey: k)) ?? def }
        let x = EngineSettings()
        version = v(.version, x.version)
        frameGeneration = v(.frameGeneration, x.frameGeneration)
        latencyMode = v(.latencyMode, x.latencyMode)
        justInTimeRendering = v(.justInTimeRendering, x.justInTimeRendering)
        targetOutputFPS = v(.targetOutputFPS, x.targetOutputFPS)
        quality = v(.quality, x.quality)
        removeRepeats = v(.removeRepeats, x.removeRepeats)
        vsync = v(.vsync, x.vsync)
        markGeneratedFrames = v(.markGeneratedFrames, x.markGeneratedFrames)
        thermalAdaptation = v(.thermalAdaptation, x.thermalAdaptation)
        captureRequest = v(.captureRequest, x.captureRequest)
        remotePlay = v(.remotePlay, x.remotePlay)
        upscaling = v(.upscaling, x.upscaling)
        generator = v(.generator, x.generator)
    }
}

public enum UpscalingMode: String, Codable, CaseIterable, Sendable {
    case ai = "AI Super Resolution"
    case standard = "Standard (bilinear)"
}

public enum FrameGenerator: String, Codable, CaseIterable, Sendable {
    case opticalFlow = "Pixel optical flow"
    case appleAI = "Apple AI (Neural Engine)"
    /// PixelFrameGen: MetalFX frame interpolation fed with Pixel's optical
    /// flow and a flat depth plane (macOS 26+, experimental). Midpoints only,
    /// so 30 -> 60; other phases use optical flow.
    case metalFX = "MetalFX (experimental)"

    /// Settings saved before the rename to Pixel say "Veyra optical flow".
    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        if raw == "Veyra optical flow" { self = .opticalFlow; return }
        guard let v = FrameGenerator(rawValue: raw) else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "Unknown generator \(raw)"))
        }
        self = v
    }
}

extension CaptureRequest: Codable {
    enum CodingKeys: CodingKey { case width, height, maxFrameRate }
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        self.init(width: try c.decode(Int.self, forKey: .width), height: try c.decode(Int.self, forKey: .height),
                  maxFrameRate: try c.decode(Double.self, forKey: .maxFrameRate))
    }
    public func encode(to e: Encoder) throws {
        var c = e.container(keyedBy: CodingKeys.self)
        try c.encode(width, forKey: .width); try c.encode(height, forKey: .height); try c.encode(maxFrameRate, forKey: .maxFrameRate)
    }
}

public struct EngineMetrics: Sendable, Equatable {
    public var sourceKind: SourceKind?
    public var providerState: ProviderState = .idle
    public var format: VideoFormat?
    public var transportFPS: Double = 0       // pictures arriving per second
    public var contentFPS: Double = 0         // distinct pictures per second (after repeat removal)
    public var outputFPS: Double = 0          // pictures presented per second
    public var generatedFPS: Double = 0
    public var displayHz: Double = 0
    public var effectiveOutputFPS: Double = 0
    public var interpolating = false
    public var status = "Idle"
    public var latencyMs: Double = 0          // content instant -> on screen (planner latency)
    /// A Remote Play session takes controller input (Remote Play, or the
    /// controls link next to a capture card).
    public var controlsLinked = false
    /// Rumble, trigger and haptics traffic from the console (Remote Play).
    public var feedback = FeedbackStats()
    /// Capture card + Remote Play controls link state ("" when not used).
    public var controlsStatus = ""
    public var transportMs: Double = 0        // content instant -> arrival (capture/network/decode)
    public var motionGpuMs: Double = 0
    public var synthGpuMs: Double = 0
    public var processingMs: Double = 0       // arrival -> motion ready
    public var gpuUtilization: Double?
    public var memoryMB: Double = 0
    public var thermal: String = "nominal"
    public var quality: QualityMode = .balanced
    public var repeatsRemoved: UInt64 = 0
    public var hudOnlyRepeats: UInt64 = 0
    public var engineDrops: UInt64 = 0
    public var lateFrames: UInt64 = 0
    public var discontinuities: UInt64 = 0
    public var realPresented: UInt64 = 0
    public var generatedPresented: UInt64 = 0
    public var source = SourceDiagnostics()
    /// Output scaling in use ("AI 3840×2160", "Bilinear", "" when not scaling up).
    public var upscaler = ""
    public var upscaleMs: Double = 0           // Neural Engine time per upscaled picture
    /// Frame generator in use for generated pictures.
    public var generator: FrameGenerator = .opticalFlow
    public var aiGenMs: Double = 0             // Neural Engine time per source pair
    public var aiGenerated: UInt64 = 0         // pictures made by Apple AI
    public var aiFallbacks: UInt64 = 0         // pairs where Apple AI failed (optical flow used)
    public var metalFXGenerated: UInt64 = 0    // pictures made by MetalFX
    public var metalFXStatus = ""              // why MetalFX is not in use, when chosen
    public var errors: [String] = []
    public init() {}
}

private struct AIPairState {
    var b: UInt64
    var arrival: Double
    var motionDone = false
    var motionOK = false
    var aiDone = false
    var aiOK = false
}

private struct KeptFrame {
    let id: UInt64
    let slot: FrameSlot
    let time: Double
    let arrival: Double
    var motionReady = false
}

public final class Engine: VideoFrameSink, @unchecked Sendable {
    public let ctx: MetalContext
    public let captureCard = CaptureCardProvider()
    public let remotePlay = RemotePlayProvider()
    public let file = FileVideoProvider()

    public private(set) var settings = EngineSettings()
    private let queue = DispatchQueue(label: "pixel.engine", qos: .userInteractive)
    private var provider: (any VideoInputProvider)?
    private var interp: FrameInterpolator?
    private var refcount: [Int] = []             // guarded by `refLock`
    private let refLock = NSLock()
    private var kept: [KeptFrame] = []           // newest last, guarded by `lock`
    private let lock = NSLock()
    private var nextID: UInt64 = 0
    private var ingestInFlight = 0
    private var effectiveQuality: QualityMode = .balanced

    private let cadence = ContentCadence()
    private let planner = PresentationPlanner()
    private let monitor = SystemMonitor()

    // metrics state
    private let metrics_ = Locked(EngineMetrics())
    private var arrivals = RateMeter(window: 1)
    private var keptRate = RateMeter(window: 1)
    private var presented = RateMeter(window: 1)
    private var generated = RateMeter(window: 1)
    private var motionGpu = RollingStats(capacity: 60)
    private var motionWindow = RollingStats(capacity: 90)
    private var synthGpu = RollingStats(capacity: 60)
    private var processing = RollingStats(capacity: 60)
    private var transport = RollingStats(capacity: 60)
    private var engineDrops: UInt64 = 0
    private var lowConfidencePairs: UInt64 = 0
    private var interpolating = false
    private var modeCandidateSince: Double?
    private var traceTick = 0
    private var errors: [String] = []
    private var metricsTimer: DispatchSourceTimer?

    // Apple AI frame generation (engine queue; read under presentLock)
    private var aiGenBox: AnyObject?
    private var aiRatio = 0
    private var aiFailedKey: String?
    private var aiPairs: [UInt64: AIPairState] = [:]     // keyed by pair start
    private var aiGenTimes = RollingStats(capacity: 60)
    private let aiCounters = Locked((generated: UInt64(0), fallbacks: UInt64(0)))

    // MetalFX frame interpolation (present thread, under presentLock)
    private var mfxBox: AnyObject?
    private var mfxFailedSize: (Int, Int)?
    private let mfxState = Locked((generated: UInt64(0), status: ""))

    // AI super resolution (present thread)
    private var srBox: AnyObject?
    private var srActive = false
    private var srFailedSize: (Int, Int)?
    private let srState = Locked((label: "", stats: RollingStats(capacity: 60)))
    /// 1 per refresh whose AI picture was late (repeated), else 0.
    private var srLate = RollingStats(capacity: 300)
    /// AI upscaling could not keep up with the display this session; bilinear is used.
    private let srOverBudget = Locked(false)
    public var aiUpscalingSuspended: Bool { srOverBudget.snapshot }

    // presentation
    private var outputs: [MTLTexture] = []
    private var outputIndex = 0
    private var blitPipeline: MTLRenderPipelineState?
    private var displayHz: Double = 60
    private var refreshIntervals = RollingStats(capacity: 240)
    /// Quality ceiling lowered when the GPU cannot keep motion estimation in budget.
    private var gpuQualityCap: QualityMode = .quality
    private var motionSamplesSinceBuild = 0
    private var presentLock = NSLock()

    public var metrics: EngineMetrics { metrics_.snapshot }
    public var onMetrics: (@Sendable (EngineMetrics) -> Void)?

    public init() throws {
        ctx = try MetalContext.shared.get()
        captureCard.sink = self
        remotePlay.sink = self
        file.sink = self
        blitPipeline = try Engine.makeBlitPipeline(ctx)
        monitor.onThermalChange = { [weak self] in self?.applyThermalPolicy() }
        monitor.onMemoryPressure = { [weak self] critical in
            guard let self else { return }
            self.ctx.flushTextureCache()
            self.noteError(critical ? "Critical memory pressure: texture cache flushed" : "Memory pressure warning")
        }
        startMetricsTimer()
    }

    // MARK: settings & sources

    public func update(settings new: EngineSettings) {
        queue.async { [self] in
            let old = settings
            settings = new
            captureCard.request = new.captureRequest
            remotePlay.settings = new.remotePlay
            cadence.dedupEnabled = new.removeRepeats
            planner.config.targetOutputRate = new.targetOutputFPS
            planner.config.latencyMode = new.latencyMode
            if new.quality != old.quality || new.generator != old.generator { gpuQualityCap = .quality; applyThermalPolicy() }
            if new.generator != old.generator {
                setAIGenerator(nil); aiPairs.removeAll()
                presentLock.lock(); mfxBox = nil; mfxFailedSize = nil; presentLock.unlock()
                mfxState.write { $0.status = "" }
                if let i = interp { prewarmMetalFX(width: i.geometry.width, height: i.geometry.height) }
            }
            if new.upscaling == .ai && old.upscaling != .ai { srOverBudget.write { $0 = false } }
            interp?.markGenerated = new.markGeneratedFrames
        }
    }

    public func provider(for kind: SourceKind) -> any VideoInputProvider {
        switch kind {
        case .captureCard: return captureCard
        case .remotePlay: return remotePlay
        case .file: return file
        }
    }

    public func start(_ endpoint: InputEndpoint) async throws {
        await stop()
        let p = provider(for: endpoint.kind)
        remotePlay.controlsOnly = false
        queue.sync { resetPipeline(); provider = p }
        srOverBudget.write { $0 = false }
        do {
            try await p.start(endpoint: endpoint)
        } catch {
            noteError(error.localizedDescription)
            throw error
        }
        if endpoint.kind == .captureCard { startControlsLink() }
    }

    public func stop() async {
        let link = controlsTask
        controlsTask = nil
        link?.cancel()
        let p = queue.sync { provider }
        await p?.stop()
        if remotePlay.controlsOnly {
            await remotePlay.stop()
            await link?.value
            remotePlay.controlsOnly = false
        }
        queue.sync { provider = nil; resetPipeline() }
    }

    // MARK: capture card + Remote Play controls

    private var controlsTask: Task<Void, Never>?

    /// Capture card for picture and sound, Remote Play for input: opens a
    /// controls-only session to the first paired console. Runs in the
    /// background so the capture picture shows at once.
    private func startControlsLink() {
        guard settings.remotePlay.captureControls, RemotePlayProvider.backendAvailable,
              let console = RemotePlayKeychain.all().first else { return }
        remotePlay.controlsOnly = true
        let endpoint = InputEndpoint(id: console.hostID, name: console.nickname, kind: .remotePlay)
        controlsTask = Task { [remotePlay] in
            do {
                try await remotePlay.start(endpoint: endpoint)
                if Task.isCancelled { await remotePlay.stop() }        // stopped while connecting
            } catch { if !Task.isCancelled { self.noteError("Controls link to \(console.nickname) failed: \(error.localizedDescription)") } }
        }
    }

    private func resetPipeline() {
        cadence.reset()
        planner.reset()
        lock.lock(); kept.removeAll(); lock.unlock()
        refLock.lock(); refcount = Array(repeating: 0, count: interp?.slots.count ?? 0); refLock.unlock()
        ingestInFlight = 0
        aiPairs.removeAll()
    }

    private func noteError(_ s: String) {
        Log.engine.error("\(s, privacy: .public)")
        FileHandle.standardError.write("engine notice: \(s)\n".data(using: .utf8)!)
        queue.async { [self] in
            errors.append("\(DateFormatter.localizedString(from: Date(), dateStyle: .none, timeStyle: .medium))  \(s)")
            if errors.count > 30 { errors.removeFirst() }
        }
    }

    private func applyThermalPolicy() {
        queue.async { [self] in
            var q = settings.quality
            let order: [QualityMode] = [.performance, .balanced, .quality]
            if order.firstIndex(of: gpuQualityCap)! < order.firstIndex(of: q)! { q = gpuQualityCap }
            if settings.thermalAdaptation && monitor.thermalState.rawValue >= ProcessInfo.ThermalState.serious.rawValue { q = .performance }
            // With Apple AI generating the pictures, motion only gates scene
            // cuts and serves as the fallback: the lightest mode is enough.
            if settings.generator == .appleAI { q = .performance }
            guard q != effectiveQuality || interp == nil else { return }
            effectiveQuality = q
            if let i = interp { rebuildInterpolator(width: i.geometry.width, height: i.geometry.height) }
        }
    }

    private func rebuildInterpolator(width: Int, height: Int) {
        // Build outside presentLock: the display keeps showing the old pipeline
        // meanwhile, and only the swap blocks a refresh.
        let sameSize = interp.map { $0.geometry.width == width && $0.geometry.height == height } ?? false
        do {
            let i = try FrameInterpolator(ctx: ctx, width: width, height: height, quality: effectiveQuality, slotCount: 10)
            i.markGenerated = settings.markGeneratedFrames
            let outs = try (0..<3).map { try i.makeOutputTexture(label: "output\($0)") }
            presentLock.lock()
            interp = i
            outputs = outs
            if sameSize {
                // Quality change only: the source cadence and output phase are
                // unchanged, so keep them; just drop pictures held in old slots.
                lock.lock(); kept.removeAll(); lock.unlock()
                refLock.lock(); refcount = Array(repeating: 0, count: i.slots.count); refLock.unlock()
                ingestInFlight = 0
                aiPairs.removeAll()
            } else {
                resetPipeline()
            }
            presentLock.unlock()
            motionSamplesSinceBuild = 0
            motionWindow.reset()
            Log.engine.info("Interpolator \(width)x\(height) \(self.effectiveQuality.rawValue, privacy: .public)")
            prewarmMetalFX(width: width, height: height)
        } catch {
            presentLock.lock(); interp = nil; presentLock.unlock()
            noteError("GPU pipeline: \(error.localizedDescription)")
        }
    }

    /// Creates the MetalFX interpolator on the engine queue, so its pipeline
    /// compile never stalls a refresh (the present path only looks it up).
    private func prewarmMetalFX(width: Int, height: Int) {
        guard settings.generator == .metalFX, #available(macOS 26.0, *) else { return }
        presentLock.lock()
        let have = (mfxBox as? MetalFXFrameGenerator).map { $0.width == width && $0.height == height } ?? false
        let failed = mfxFailedSize.map { $0 == (width, height) } ?? false
        presentLock.unlock()
        guard !have, !failed else { return }
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in   // pipeline compile: off every hot queue
            guard let self else { return }
            do {
                let t0 = HostClock.now()
                let g = try MetalFXFrameGenerator(ctx: self.ctx, width: width, height: height)
                self.presentLock.lock(); self.mfxBox = g; self.presentLock.unlock()
                FileHandle.standardError.write(String(format: "engine: MetalFX %dx%d ready in %.0f ms (prewarmed)\n", width, height, (HostClock.now() - t0) * 1000).data(using: .utf8)!)
            } catch {
                self.presentLock.lock(); self.mfxFailedSize = (width, height); self.presentLock.unlock()
                self.mfxState.write { $0.status = "MetalFX unavailable: \(error.localizedDescription)" }
            }
        }
    }

    // MARK: VideoFrameSink

    public func provider(_ provider: any VideoInputProvider, didChange state: ProviderState) {
        metrics_.write { $0.providerState = state }
        if case .failed(let m) = state { noteError(m) }
        if case .interrupted(let m) = state { noteError(m); queue.async { self.cadence.reset(); self.planner.reset() } }
    }

    public func provider(_ provider: any VideoInputProvider, didChange format: VideoFormat) {
        metrics_.write { $0.format = format }
    }

    public func provider(_ provider: any VideoInputProvider, didOutput frame: VideoFrame) {
        queue.async { [self] in
            guard provider === self.provider else { return }
            arrivals.tick(at: frame.timestamp.arrival)
            ingest(frame)
        }
    }

    // MARK: pipeline (engine queue)

    /// A slot nobody can read: not in `kept` (the display thread plans from it)
    /// and not referenced by in-flight GPU work. Checked and claimed under
    /// `lock`, the same lock `renderOutput` holds while it picks and retains,
    /// so a picture can never be overwritten while it is being shown (that
    /// race produced half-old/half-new, torn-looking frames).
    private func claimFreeSlot() -> FrameSlot? {
        guard let interp else { return nil }
        lock.lock(); defer { lock.unlock() }
        let inUse = Set(kept.map(\.slot.index))
        refLock.lock(); defer { refLock.unlock() }
        guard let slot = interp.slots.first(where: { refcount[$0.index] == 0 && !inUse.contains($0.index) }) else { return nil }
        refcount[slot.index] += 1
        return slot
    }

    /// Slot references keep pictures alive while GPU work reads them.
    private func retain(_ slots: [FrameSlot]) {
        refLock.lock(); slots.forEach { refcount[$0.index] += 1 }; refLock.unlock()
    }

    private func release(_ slots: [FrameSlot]) {
        refLock.lock(); slots.forEach { refcount[$0.index] = max(0, refcount[$0.index] - 1) }; refLock.unlock()
    }

    private func ingest(_ frame: VideoFrame) {
        if interp == nil || interp!.geometry.width != frame.width || interp!.geometry.height != frame.height {
            rebuildInterpolator(width: frame.width, height: frame.height)
        }
        guard let interp else { return }
        // Bounded queue: never let GPU work pile up behind the live source.
        guard ingestInFlight < 2, let cb = ctx.processingQueue.makeCommandBuffer(), let slot = claimFreeSlot() else {
            engineDrops += 1
            return
        }
        nextID += 1
        let id = nextID
        lock.lock(); let reference = kept.last; lock.unlock()
        do {
            try interp.encodeIngest(cb, pixelBuffer: frame.pixelBuffer, into: slot, frameID: id)
        } catch {
            release([slot])
            noteError("Ingest: \(error.localizedDescription)")
            return
        }
        if let reference { interp.encodeDifference(cb, slot, reference.slot) }
        let held = [slot] + (reference.map { [$0.slot] } ?? [])
        if let reference { retain([reference.slot]) }      // `slot` was retained when claimed
        ingestInFlight += 1
        cb.addCompletedHandler { [weak self] cb in
            self?.queue.async {
                guard let self else { return }
                self.ingestInFlight -= 1
                self.release(held)
                if let e = cb.error { self.noteError("GPU ingest failed: \(e.localizedDescription)"); return }
                self.ingested(frame, slot: slot, id: id, compared: reference != nil)
            }
        }
        cb.commit()
    }

    private func ingested(_ frame: VideoFrame, slot: FrameSlot, id: UInt64, compared: Bool) {
        guard let interp, slot.frameID == id else { return }
        let ts = frame.timestamp
        let decision = cadence.observe(sampleTime: ts.hostTime, difference: compared ? slot.difference : nil)
        guard decision.keep else { return }    // repeat: slot is immediately reusable

        keptRate.tick(at: ts.arrival)
        transport.add((ts.arrival - decision.contentTime) * 1000)
        planner.recordTransport(delay: ts.arrival - decision.contentTime)

        lock.lock()
        let previous = kept.last
        let beforePrevious = kept.count >= 2 ? kept[kept.count - 2] : nil
        kept.append(KeptFrame(id: id, slot: slot, time: decision.contentTime, arrival: ts.arrival))
        if kept.count > 5 { kept.removeFirst(kept.count - 5) }
        lock.unlock()

        let outRate = effectiveOutputFPS
        let wanted = shouldInterpolate(contentRate: cadence.contentRate > 0 ? cadence.contentRate : (1 / max(0.001, decision.contentTime - (previous?.time ?? 0))),
                                       outputRate: outRate, mode: settings.frameGeneration)
        // Hysteresis: the measured content rate wobbles (HUD redraws, hitches);
        // switch modes only after the new answer has held for a second.
        let now = HostClock.now()
        if wanted != interpolating {
            if modeCandidateSince == nil { modeCandidateSince = now }
            if now - modeCandidateSince! > 2.0 || settings.frameGeneration != .auto { interpolating = wanted; modeCandidateSince = nil }
        } else { modeCandidateSince = nil }
        let interpolate = interpolating
        planner.config.interpolate = interpolate
        // Never interpolate across missing stream frames (loss, damaged-picture
        // hold) beyond one: the motion between the survivors is too large and
        // partly invisible, which is where warped, smeared pictures come from.
        let useAI = settings.generator == .appleAI && interpolate && prepareAIGenerator(width: interp.geometry.width, height: interp.geometry.height)
        if useAI { registerForAI(slot: slot, id: id) }
        guard interpolate, let a = previous, decision.contentTime - a.time < planner.config.maxPairGap,
              decision.reason != "static-hold", frame.lostBefore <= 1,
              let cb = ctx.processingQueue.makeCommandBuffer() else { return }
        do {
            try interp.encodeMotion(cb, from: a.slot, to: slot, previous: beforePrevious?.slot)
        } catch {
            noteError("Motion: \(error.localizedDescription)")
            return
        }
        if useAI {
            aiPairs[a.id] = AIPairState(b: id, arrival: ts.arrival)
            if aiPairs.count > 8, let oldest = aiPairs.keys.min() { aiPairs[oldest] = nil }
        }
        retain([a.slot, slot])
        cb.addCompletedHandler { [weak self] _ in
            self?.queue.async {
                guard let self else { return }
                self.release([a.slot, slot])
                guard a.slot.frameID == a.id, let stats = a.slot.motionStats else { return }
                self.motionGpu.add(stats.gpuSeconds * 1000)
                self.motionWindow.add(stats.gpuSeconds * 1000)
                // GPU overload: if motion estimation keeps exceeding ~60% of the
                // source interval, frames arrive late (visible stutter). Step the
                // quality down rather than stutter.
                // Ignore the first seconds after a (re)build: pipeline warm-up and
                // the game's own loading spikes are not a sustained overload.
                self.motionSamplesSinceBuild += 1
                if self.motionSamplesSinceBuild > 150, self.motionWindow.sampleCount >= 90, self.motionWindow.percentile(0.9) > 20,
                   self.effectiveQuality != .performance {
                    self.gpuQualityCap = self.effectiveQuality == .quality ? .balanced : .performance
                    self.motionWindow.reset()
                    self.noteError("GPU busy (motion > 20 ms): quality lowered to \(self.gpuQualityCap.rawValue) to keep frames on time")
                    self.applyThermalPolicy()
                }
                // Confidence gate: a pair whose motion is mostly unreliable would
                // produce a smeared picture; show the real ones instead.
                let unreliable = !stats.isDiscontinuity && stats.inconsistentFraction > 0.5 && stats.meanWarpError > 0.035
                if unreliable { self.lowConfidencePairs += 1 }
                let ok = !stats.isDiscontinuity && !unreliable
                if self.aiPairs[a.id] != nil {
                    self.aiPairs[a.id]?.motionDone = true
                    self.aiPairs[a.id]?.motionOK = ok
                    self.finishAIPair(a.id)
                } else {
                    self.markReady(a.id, ok: ok, arrival: ts.arrival)
                }
            }
        }
        cb.commit()
    }

    /// The pair starting at `a` can be shown as generated pictures.
    private func markReady(_ a: UInt64, ok: Bool, arrival: Double) {
        let ready = HostClock.now()
        processing.add((ready - arrival) * 1000)
        planner.recordProcessing(seconds: ready - arrival)
        lock.lock()
        if let i = kept.firstIndex(where: { $0.id == a }) { kept[i].motionReady = ok }
        lock.unlock()
    }

    // MARK: Apple AI frame generation (engine queue)

    /// Makes sure a generator matching the picture size and output/content
    /// ratio exists. False when Apple AI is unavailable (optical flow is used).
    private func prepareAIGenerator(width: Int, height: Int) -> Bool {
        guard #available(macOS 26.0, *) else { return false }
        let content = cadence.contentRate > 0 ? cadence.contentRate : 30
        let ratio = max(2, min(4, Int((effectiveOutputFPS / content).rounded())))
        if let g = aiGenBox as? AIFrameGenerator, g.width == width, g.height == height, aiRatio == ratio { return true }
        let key = "\(width)x\(height)@\(ratio)"
        if aiFailedKey == key { return false }          // already failed for this size/ratio
        do {
            setAIGenerator(try AIFrameGenerator(ctx: ctx, width: width, height: height, phases: AIFrameGenerator.phases(ratio: ratio)))
            aiRatio = ratio
            aiPairs.removeAll()
            Log.engine.info("Apple AI frame generation \(width)x\(height), \(ratio)x")
            return true
        } catch {
            setAIGenerator(nil)
            aiFailedKey = key
            noteError("Apple AI frame generation unavailable (\(error.localizedDescription)); using optical flow")
            return false
        }
    }

    private func setAIGenerator(_ g: AnyObject?) {
        presentLock.lock()
        aiGenBox = g
        presentLock.unlock()
        if g == nil { aiRatio = 0 }
    }

    /// Converts a kept picture for the model; when done, starts generation for
    /// the pair that ends at it.
    private func registerForAI(slot: FrameSlot, id: UInt64) {
        guard #available(macOS 26.0, *), let g = aiGenBox as? AIFrameGenerator,
              let cb = ctx.processingQueue.makeCommandBuffer() else { return }
        do { try g.encodeRegister(cb, picture: slot.rgba, id: id) } catch {
            noteError("Apple AI: \(error.localizedDescription)")
            return
        }
        retain([slot])
        cb.addCompletedHandler { [weak self] cb in
            self?.queue.async {
                guard let self else { return }
                self.release([slot])
                guard let a = self.aiPairs.first(where: { $0.value.b == id })?.key else { return }
                guard cb.error == nil, g === self.aiGenBox, g.hasPicture(a) else { self.aiFinished(a, ok: false, seconds: nil); return }
                g.generate(from: a, to: id) { [weak self] result in
                    self?.queue.async {
                        switch result {
                        case .success(let s): self?.aiFinished(a, ok: true, seconds: s)
                        case .failure(let e):
                            self?.noteError("Apple AI frame generation: \(e.localizedDescription)")
                            self?.aiFinished(a, ok: false, seconds: nil)
                        }
                    }
                }
            }
        }
        cb.commit()
    }

    private func aiFinished(_ a: UInt64, ok: Bool, seconds: Double?) {
        if let seconds { aiGenTimes.add(seconds * 1000) }
        aiPairs[a]?.aiDone = true
        aiPairs[a]?.aiOK = ok
        finishAIPair(a)
    }

    private func finishAIPair(_ a: UInt64) {
        guard let st = aiPairs[a], st.motionDone, st.aiDone else { return }
        aiPairs[a] = nil
        if !st.aiOK { aiCounters.write { $0.fallbacks += 1 } }
        markReady(a, ok: st.motionOK, arrival: st.arrival)
    }

    // MARK: output

    /// Newest kept picture (input preview).
    public var latestInputTexture: MTLTexture? {
        lock.lock(); defer { lock.unlock() }
        return kept.last?.slot.rgba
    }

    /// Plans one refresh. Returns the texture to show (nil = keep previous) and
    /// encodes any synthesis into `cb`. Holds slot references until `cb` completes.
    public func renderOutput(tick: Double, displayInterval: Double, into cb: MTLCommandBuffer) -> MTLTexture? {
        presentLock.lock()
        defer { presentLock.unlock() }
        guard let interp else { return nil }
        // A missed refresh makes one interval twice as long; never let that
        // change the display rate (it would flip frame generation off).
        refreshIntervals.add(displayInterval)
        let interval = refreshIntervals.percentile(0.1)
        displayHz = (1 / interval).rounded()
        // Plan and retain under `lock`: a slot chosen here cannot be claimed
        // for a new picture until this command buffer completes.
        lock.lock()
        let frames = kept
        let decision = planner.plan(tick: tick, displayInterval: interval,
                                    frames: frames.map { PlannerFrame(id: $0.id, time: $0.time, motionReady: $0.motionReady) },
                                    now: HostClock.now())
        var picked: [FrameSlot] = []
        switch decision {
        case .real(let id): picked = frames.filter { $0.id == id }.map(\.slot)
        case .generated(let a, let b, _): picked = frames.filter { $0.id == a || $0.id == b }.map(\.slot)
        default: break
        }
        retain(picked)
        lock.unlock()
        cb.addCompletedHandler { [weak self] _ in self?.release(picked) }
        switch decision {
        case .nothing, .repeatLast:
            return nil
        case .real(let id):
            guard let f = frames.first(where: { $0.id == id }) else { return nil }
            presented.tick(at: tick)
            return f.slot.rgba
        case .generated(let a, let b, let phase):
            guard let fa = frames.first(where: { $0.id == a }), let fb = frames.first(where: { $0.id == b }) else { return nil }
            outputIndex = (outputIndex + 1) % outputs.count
            let out = outputs[outputIndex]
            if settings.generator == .appleAI, #available(macOS 26.0, *), let g = aiGenBox as? AIFrameGenerator,
               (try? g.encodeResult(cb, pairStart: a, phase: phase, into: out, marker: settings.markGeneratedFrames)) == true {
                aiCounters.write { $0.generated += 1 }
                presented.tick(at: tick)
                generated.tick(at: tick)
                return out
            }
            if settings.generator == .metalFX, abs(phase - 0.5) < 0.05, #available(macOS 26.0, *),
               let fx = metalFXGenerator(width: interp.geometry.width, height: interp.geometry.height) {
                do {
                    let r = try fx.encodeMidpoint(cb, a: fa.slot, b: fb.slot, deltaTime: fb.time - fa.time)
                    if r.warm {
                        mfxState.write { $0.generated += 1 }
                        cb.addCompletedHandler { [weak self] cb in
                            let ms = (cb.gpuEndTime - cb.gpuStartTime) * 1000
                            self?.queue.async { self?.synthGpu.add(ms) }
                        }
                        presented.tick(at: tick)
                        generated.tick(at: tick)
                        return r.texture
                    }
                    // Still building history: show optical flow this time.
                } catch {
                    noteError("MetalFX frame interpolation failed (\(error.localizedDescription)); using optical flow")
                    mfxFailedSize = (interp.geometry.width, interp.geometry.height)
                    mfxBox = nil
                    mfxState.write { $0.status = "MetalFX failed; using optical flow" }
                }
            }
            do {
                try interp.encodeSynthesis(cb, a: fa.slot, b: fb.slot, phase: phase, output: out)
            } catch {
                noteError("Synthesis: \(error.localizedDescription)")
                return fa.slot.rgba
            }
            cb.addCompletedHandler { [weak self] cb in
                let ms = (cb.gpuEndTime - cb.gpuStartTime) * 1000
                self?.queue.async { self?.synthGpu.add(ms) }
            }
            presented.tick(at: tick)
            generated.tick(at: tick)
            return out
        }
    }

    /// MetalFX generator for the picture size (present thread, presentLock held).
    @available(macOS 26.0, *)
    private func metalFXGenerator(width: Int, height: Int) -> MetalFXFrameGenerator? {
        if let g = mfxBox as? MetalFXFrameGenerator, g.width == width, g.height == height { return g }
        if let f = mfxFailedSize, f == (width, height) { return nil }
        do {
            let t0 = HostClock.now()
            let g = try MetalFXFrameGenerator(ctx: ctx, width: width, height: height)
            mfxBox = g
            mfxState.write { $0.status = "" }
            Log.engine.info("MetalFX frame interpolation \(width)x\(height) ready in \(Int((HostClock.now() - t0) * 1000)) ms")
            return g
        } catch {
            mfxFailedSize = (width, height)
            mfxBox = nil
            mfxState.write { $0.status = "MetalFX unavailable: \(error.localizedDescription)" }
            noteError("MetalFX frame interpolation unavailable (\(error.localizedDescription)); using optical flow")
            return nil
        }
    }

    /// Draws `texture` into `drawable`, letterboxed.
    public func encodeBlit(_ cb: MTLCommandBuffer, texture: MTLTexture, to drawable: CAMetalDrawable) {
        guard let blitPipeline else { return }
        Engine.encodeLetterboxBlit(cb, pipeline: blitPipeline, texture: texture, to: drawable.texture)
    }

    /// Output path (present thread): scales `texture` to `drawable`. When the
    /// display is notably larger than the picture and AI upscaling is on, the
    /// picture goes through 2x AI super resolution on the Neural Engine,
    /// pipelined `AIUpscalePipeline.depth` refreshes deep (`PipelinedUpscaler`):
    /// this refresh shows the picture rendered that many refreshes ago, and
    /// the model runs while the GPU does other work. Present and commit the
    /// returned buffer (currently always `cb`).
    public func encodePresentation(_ cb: MTLCommandBuffer, texture: MTLTexture, to drawable: CAMetalDrawable) -> MTLCommandBuffer {
        let target = drawable.texture
        let wantsAI = settings.upscaling == .ai && !srOverBudget.snapshot
            // The model always doubles; below ~1.5x the 4K result is mostly thrown
            // away by the downscale (a 1080p stream in a ~2400 px window paid for
            // a full 4K pass and then missed refreshes on an M3 Air).
            && Double(target.width) >= Double(texture.width) * 1.5 && Double(target.height) >= Double(texture.height) * 1.5
        guard wantsAI, #available(macOS 26.0, *), let up = superResolution(for: texture) else {
            if #available(macOS 26.0, *), let up = srBox as? PipelinedUpscaler, srActive { up.reset() }
            srActive = false
            srState.write { $0.label = target.width > texture.width ? (srOverBudget.snapshot ? "Bilinear (AI too slow)" : "Bilinear") : "" }
            encodeBlit(cb, texture: texture, to: drawable)
            return cb
        }
        srActive = true
        do {
            let step = try up.encode(cb, picture: texture)
            var late = 0.0
            switch step {
            case .upscaled(let out): encodeBlit(cb, texture: out, to: drawable)
            case .late(let out): late = 1; encodeBlit(cb, texture: out, to: drawable)
            case .warmingUp: encodeBlit(cb, texture: texture, to: drawable)
            }
            // Keep up with the display or step back: if the model keeps
            // missing its deadline, pictures repeat (stutter). Fall back to
            // bilinear for this session.
            srLate.add(late)
            if srLate.sampleCount >= 300, srLate.mean > 0.05 {
                let share = srLate.mean
                srLate.reset()
                srOverBudget.write { $0 = true }
                up.reset()
                noteError(String(format: "AI upscaling missed %.0f %% of refreshes on this Mac; switched to standard upscaling to avoid stutter (choose AI Super Resolution again in Settings to retry)", share * 100))
            }
            let modelMs = up.modelMs.snapshot
            srState.write {
                $0.label = "AI \(up.outputWidth)×\(up.outputHeight)"
                if !modelMs.isEmpty { $0.stats = modelMs }
            }
        } catch {
            noteError("AI upscaling failed (\(error.localizedDescription)); using bilinear")
            srFailedSize = (texture.width, texture.height)
            srBox = nil
            srActive = false
            encodeBlit(cb, texture: texture, to: drawable)
        }
        return cb
    }

    @available(macOS 26.0, *)
    private func superResolution(for texture: MTLTexture) -> PipelinedUpscaler? {
        if let up = srBox as? PipelinedUpscaler, up.inputWidth == texture.width, up.inputHeight == texture.height { return up }
        if let f = srFailedSize, f == (texture.width, texture.height) { return nil }
        do {
            let up = try PipelinedUpscaler(ctx: ctx, width: texture.width, height: texture.height, depth: AIUpscalePipeline.depth)
            srBox = up
            srLate.reset()
            Log.engine.info("AI super resolution \(texture.width)x\(texture.height) -> \(up.outputWidth)x\(up.outputHeight), \(up.depth) deep")
            return up
        } catch {
            srFailedSize = (texture.width, texture.height)
            srBox = nil
            noteError("AI upscaling unavailable (\(error.localizedDescription)); using bilinear")
            return nil
        }
    }

    /// Output scaler: bilinear, bgra8 target (the drawable format).
    public static func makeBlitPipeline(_ ctx: MetalContext) throws -> MTLRenderPipelineState {
        let rp = MTLRenderPipelineDescriptor()
        rp.vertexFunction = ctx.library.makeFunction(name: "blit_vertex")
        rp.fragmentFunction = ctx.library.makeFunction(name: "blit_fragment")
        rp.colorAttachments[0].pixelFormat = .bgra8Unorm
        return try ctx.device.makeRenderPipelineState(descriptor: rp)
    }

    /// Scales `texture` into `target` (any size), letterboxed. Used for the
    /// display and by the performance test's 4K upscale.
    public static func encodeLetterboxBlit(_ cb: MTLCommandBuffer, pipeline: MTLRenderPipelineState,
                                           texture: MTLTexture, to target: MTLTexture) {
        let rp = MTLRenderPassDescriptor()
        rp.colorAttachments[0].texture = target
        rp.colorAttachments[0].loadAction = .clear
        rp.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        rp.colorAttachments[0].storeAction = .store
        guard let enc = cb.makeRenderCommandEncoder(descriptor: rp) else { return }
        let dw = Double(target.width), dh = Double(target.height)
        let s = min(dw / Double(texture.width), dh / Double(texture.height))
        let w = Double(texture.width) * s, h = Double(texture.height) * s
        enc.setViewport(MTLViewport(originX: (dw - w) / 2, originY: (dh - h) / 2, width: w, height: h, znear: 0, zfar: 1))
        enc.setRenderPipelineState(pipeline)
        enc.setFragmentTexture(texture, index: 0)
        enc.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        enc.endEncoding()
    }

    /// Output rate actually achievable: the display shows each output picture for
    /// a whole number of refreshes, so 40 fps needs 120 Hz (3 refreshes) and
    /// becomes 30 fps on a 60 Hz panel.
    public var effectiveOutputFPS: Double {
        let hz = displayHz
        guard settings.targetOutputFPS > 0 else { return hz }
        let n = max(1, (hz / settings.targetOutputFPS).rounded())
        return hz / n
    }

    /// Latency the audio path should match (Remote Play A/V sync).
    public var presentationLatency: Double { planner.stats.latency }

    // MARK: metrics

    private func startMetricsTimer() {
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.25, repeating: 0.25)
        t.setEventHandler { [weak self] in self?.publishMetrics() }
        t.resume()
        metricsTimer = t
    }

    private func publishMetrics() {
        let now = HostClock.now()
        let ps = planner.stats
        let cs = cadence.stats
        let source = provider?.diagnostics ?? SourceDiagnostics()
        remotePlay.audio.targetDelay = max(0.03, ps.latency)
        if ps.latency > 0 { file.audio.targetDelay = ps.latency }
        var m = metrics_.snapshot
        m.sourceKind = provider?.kind
        m.transportFPS = arrivals.rate(now: now)
        m.contentFPS = keptRate.rate(now: now)
        m.outputFPS = presented.rate(now: now)
        m.generatedFPS = generated.rate(now: now)
        m.displayHz = displayHz
        m.effectiveOutputFPS = effectiveOutputFPS
        m.interpolating = planner.config.interpolate && m.generatedFPS > 0
        m.latencyMs = ps.latency * 1000
        m.controlsLinked = remotePlay.acceptsInput
        m.feedback = feedbackStats.snapshot
        if remotePlay.controlsOnly {
            switch remotePlay.state {
            case .running: m.controlsStatus = "Controls via Remote Play"
            case .connecting(let what): m.controlsStatus = "Controls: connecting (\(what))"
            case .failed(let why), .interrupted(let why): m.controlsStatus = "Controls: \(why)"
            default: m.controlsStatus = "Controls: off"
            }
        } else { m.controlsStatus = "" }
        m.transportMs = transport.isEmpty ? 0 : transport.percentile(0.5)
        m.motionGpuMs = motionGpu.isEmpty ? 0 : motionGpu.percentile(0.5)
        m.synthGpuMs = synthGpu.isEmpty ? 0 : synthGpu.percentile(0.5)
        m.processingMs = processing.isEmpty ? 0 : processing.percentile(0.5)
        m.gpuUtilization = monitor.gpuUtilization()
        m.memoryMB = monitor.memoryFootprintMB()
        m.thermal = monitor.thermalLabel
        m.quality = effectiveQuality
        m.repeatsRemoved = cs.repeats
        m.hudOnlyRepeats = cs.partialRepeats
        m.engineDrops = engineDrops
        m.lateFrames = ps.late
        m.discontinuities = ps.discontinuities
        m.realPresented = ps.real
        m.generatedPresented = ps.generated
        m.source = source
        let sr = srState.snapshot
        m.upscaler = provider == nil ? "" : sr.label
        m.upscaleMs = sr.stats.isEmpty ? 0 : sr.stats.percentile(0.5)
        let mfx = mfxState.snapshot
        m.metalFXGenerated = mfx.generated
        m.metalFXStatus = settings.generator == .metalFX ? mfx.status : ""
        m.generator = (settings.generator == .appleAI && aiGenBox != nil) ? .appleAI
            : (settings.generator == .metalFX && mfx.status.isEmpty && mfx.generated > 0) ? .metalFX : .opticalFlow
        m.aiGenMs = aiGenTimes.isEmpty ? 0 : aiGenTimes.percentile(0.5)
        let ai = aiCounters.snapshot
        m.aiGenerated = ai.generated
        m.aiFallbacks = ai.fallbacks
        m.errors = errors
        m.status = statusText(m)
        metrics_.write { $0 = m }
        traceTick += 1
        if traceTick % 20 == 0, provider != nil {     // every 5 s, for field logs
            let line = String(format: "engine: transport %.1f content %.1f out %.1f gen %.1f | real %llu gen %llu late %llu cuts %llu lowconf %llu | repeats %llu (hud %llu) | latency %.0f ms motion %.1f ms synth %.1f ms | mode %@",
                              m.transportFPS, m.contentFPS, m.outputFPS, m.generatedFPS, m.realPresented, m.generatedPresented, m.lateFrames,
                              m.discontinuities, lowConfidencePairs, m.repeatsRemoved, m.hudOnlyRepeats, m.latencyMs, m.motionGpuMs, m.synthGpuMs,
                              interpolating ? "interpolate" : "pass-through")
                + String(format: " | gen %@ ai %.1f ms (made %llu, fallback %llu) metalfx %llu | upscale %@ %.1f ms",
                         m.generator == .appleAI ? "apple-ai" : m.generator == .metalFX ? "metalfx" : "flow",
                         m.aiGenMs, m.aiGenerated, m.aiFallbacks, m.metalFXGenerated,
                         m.upscaler.isEmpty ? "none" : m.upscaler, m.upscaleMs)
            FileHandle.standardError.write((line + "\n").data(using: .utf8)!)
        }
        onMetrics?(m)
    }

    private func statusText(_ m: EngineMetrics) -> String {
        guard provider != nil else { return "Idle" }
        if case .running = m.providerState {} else { return m.providerState.label }
        if m.transportFPS < 1 { return "Waiting for pictures" }
        let c = Int(m.contentFPS.rounded()), o = Int(m.outputFPS.rounded())
        if settings.frameGeneration == .off { return "Pass-through (frame generation off)" }
        if !planner.config.interpolate { return "Pass-through: \(c) fps source already matches \(Int(m.displayHz)) Hz output" }
        let up = m.upscaler.hasPrefix("AI") ? " · \(m.upscaler)" : ""
        if m.interpolating && m.generator == .appleAI { return "Generating frames: \(c) → \(o) fps (Apple AI)\(up)" }
        if m.interpolating && m.generator == .metalFX { return "Generating frames: \(c) → \(o) fps (MetalFX)\(up)" }
        if m.interpolating { return "Generating frames: \(c) → \(o) fps (\(m.quality.rawValue))\(up)" }
        return "Interpolation armed, waiting for motion"
    }
}
