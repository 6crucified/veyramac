// SPDX-License-Identifier: GPL-3.0-only
// Performance test: drives the real frame pipeline flat out on synthetic 1080p
// video and decides whether 30 -> 60 fps with 4K output fits on this Mac.
//
// Paced like live streaming (source pictures every 33 ms, one output picture
// per 16.7 ms refresh, each with its own deadline), not flat out: a serialized
// flat-out loop adds GPU and Neural Engine waits that overlap when streaming,
// and it under-reported capable Macs by a wide margin.
// Two stages run concurrently, like the live engine:
//   generation (engine side): ingest -> repeat check -> motion -> one generated
//     picture per pair (Veyra optical flow, or Apple AI on the Neural Engine)
//   presentation (display side): every output picture (real + generated)
//     upscaled to 3840x2160 with AI super resolution (bilinear where the Mac
//     has no Neural Engine scaler)
import AppKit
import CoreGraphics
import CoreVideo
import Foundation
import Metal
import VeyraCore
import VeyraGPU

public struct PerformanceTestProgress: Sendable, Equatable {
    public var phase: String
    public var fraction: Double
    /// Latest measured time per source frame, ms (0 until known).
    public var currentPairMs: Double
    public init(phase: String, fraction: Double, currentPairMs: Double) {
        self.phase = phase; self.fraction = fraction; self.currentPairMs = currentPairMs
    }
}

public struct PerformanceTestReport: Sendable, Equatable {
    public var target: PerformanceTarget
    public var verdict: PerformanceVerdict
    /// Configurations measured, in preference order ("Quality", …, "Apple AI").
    public var sweep: [QualityMeasurement]
    public var sustained: SustainedMeasurement?
    /// How the test upscaled to 4K ("AI Super Resolution (Neural Engine)" or "Bilinear …").
    public var upscaler: String
    public var upscaleIsAI: Bool
    /// When AI upscaling does not fit: the best mode measured with standard
    /// (bilinear) 4K upscaling instead, and whether it fits.
    public var standardUpscaling: QualityMeasurement?
    public var standardUpscalingFits: Bool { standardUpscaling.map { $0.fits(target, slowdown: verdict.slowdown) } ?? false }
    public var gpuName: String
    public var peakThermal: String
    /// Largest native resolution among connected displays.
    public var largestDisplay: (width: Int, height: Int)?
    public var has4KDisplay: Bool {
        guard let d = largestDisplay else { return false }
        return d.width >= 3840 && d.height >= 2160
    }
    public var seconds: Double

    public static let appleAILabel = "Apple AI"

    public static func == (a: Self, b: Self) -> Bool {
        a.verdict == b.verdict && a.sweep == b.sweep && a.sustained == b.sustained && a.seconds == b.seconds
    }
}

public final class PerformanceTest: @unchecked Sendable {
    public struct Options: Sendable {
        public var warmupSeconds = 1.0
        public var sweepSecondsPerMode = 3.0
        public var sustainSeconds = 20.0
        /// Rank Apple AI frame generation first (the user selected it).
        public var preferAppleAI = false
        /// Upscale with AI super resolution when the Mac supports it.
        public var aiUpscaling = true
        /// AI upscaling pipelined one refresh deep (`PipelinedUpscaler`), as the
        /// engine does when synchronous upscaling does not fit.
        /// Refreshes each AI upscale gets (`PipelinedUpscaler`), as in the
        /// engine; 0 = synchronous (VEYRA_TEST_PIPELINED overrides).
        public var pipelineDepth = Int(ProcessInfo.processInfo.environment["VEYRA_TEST_PIPELINED"] ?? "") ?? AIUpscalePipeline.depth
        public init() {}
    }

    public enum TestError: LocalizedError {
        case cancelled
        public var errorDescription: String? { "Test cancelled" }
    }

    private enum Generator {
        case flow(QualityMode)
        case appleAI
        var label: String {
            switch self {
            case .flow(let q): return q.rawValue
            case .appleAI: return PerformanceTestReport.appleAILabel
            }
        }
    }

    private let ctx: MetalContext
    private let target: PerformanceTarget
    private let options: Options
    private let cancelLock = NSLock()
    private var cancelled_ = false

    public init(target: PerformanceTarget = PerformanceTarget(), options: Options = Options()) throws {
        ctx = try MetalContext.shared.get()
        var target = target
        if options.aiUpscaling && Self.aiUpscalingAvailable { target.upscaleDepth = max(1, options.pipelineDepth) }
        self.target = target
        self.options = options
    }

    public func cancel() { cancelLock.lock(); cancelled_ = true; cancelLock.unlock() }
    private var cancelled: Bool { cancelLock.lock(); defer { cancelLock.unlock() }; return cancelled_ }

    public static var metalFXAvailable: Bool {
        guard #available(macOS 26.0, *), let d = MTLCreateSystemDefaultDevice() else { return false }
        return MetalFXFrameGenerator.compatibility(device: d).supported
    }

    public static var appleAIAvailable: Bool {
        if #available(macOS 26.0, *) { return AIFrameGenerator.isSupported }
        return false
    }

    public static var aiUpscalingAvailable: Bool {
        if #available(macOS 26.0, *) { return AISuperResolution.isSupported }
        return false
    }

    /// Blocking; call off the main thread. Takes about
    /// warmup + (number of configurations) x sweep + sustain seconds.
    public func run(progress: @escaping @Sendable (PerformanceTestProgress) -> Void) throws -> PerformanceTestReport {
        let t0 = HostClock.now()
        var configs: [Generator] = [.flow(.quality), .flow(.balanced), .flow(.performance)]
        if Self.appleAIAvailable {
            if options.preferAppleAI { configs.insert(.appleAI, at: 0) } else { configs.append(.appleAI) }
        }
        let useAIUpscale = options.aiUpscaling && Self.aiUpscalingAvailable
        let total = options.warmupSeconds + Double(configs.count) * options.sweepSecondsPerMode + options.sustainSeconds
        var elapsedBefore = 0.0
        var peakThermal = ProcessInfo.processInfo.thermalState
        func report(_ phase: String, _ local: Double, _ ms: Double) {
            peakThermal = Self.hotter(peakThermal, ProcessInfo.processInfo.thermalState)
            progress(PerformanceTestProgress(phase: phase, fraction: min(1, (elapsedBefore + local) / total), currentPairMs: ms))
        }

        report("Preparing test video…", 0, 0)
        let frames = try makeFrames()

        // Warm-up (shader compilation, Neural Engine model load, clocks ramp up).
        _ = try load(.flow(.balanced), aiUpscale: useAIUpscale, frames: frames, seconds: options.warmupSeconds, window: 0.5) { t, ms in
            report("Warming up GPU and Neural Engine…", t, ms)
        }
        elapsedBefore += options.warmupSeconds

        var sweep: [QualityMeasurement] = []
        for g in configs {
            let r = try load(g, aiUpscale: useAIUpscale, frames: frames, seconds: options.sweepSecondsPerMode, window: 0.5) { t, ms in
                report("Measuring \(g.label)\(g.label == PerformanceTestReport.appleAILabel ? " frame generation" : " quality")…", t, ms)
            }
            sweep.append(r.measurement(g.label, period: target.pairBudgetMs, interval: useAIUpscale ? target.upscaleBudgetMs : target.outputIntervalMs))
            elapsedBefore += options.sweepSecondsPerMode
        }

        // Sustained stress with the first configuration that fits (or the lightest).
        let fits = sweep.first { $0.fits(target) }
        let chosen = configs.first { $0.label == fits?.quality } ?? .flow(.performance)
        let r = try load(chosen, aiUpscale: useAIUpscale, frames: frames, seconds: options.sustainSeconds, window: 1) { t, ms in
            report("Full load for \(Int(self.options.sustainSeconds)) s (\(chosen.label))…", t, ms)
        }
        let sustained = SustainedMeasurement(quality: chosen.label, windowCostMs: r.windows, pairs: r.pairs, seconds: r.seconds,
                                             missedFraction: r.missedFraction)
        peakThermal = Self.hotter(peakThermal, ProcessInfo.processInfo.thermalState)

        let verdict = PerformanceVerdict.evaluate(target: target, sweep: sweep, sustained: sustained,
                                                  thermalCritical: peakThermal == .critical)

        // AI 4K does not fit: does standard 4K upscaling? (best flow mode first)
        var standard: QualityMeasurement?
        if !verdict.possible && useAIUpscale {
            for q in [QualityMode.quality, .balanced, .performance] {
                let r = try load(.flow(q), aiUpscale: false, frames: frames, seconds: 2, window: 0.5) { t, ms in
                    report("Checking standard 4K upscaling (\(q.rawValue))…", min(t, 0.1), ms)
                }
                let m = r.measurement(q.rawValue, period: target.pairBudgetMs, interval: target.outputIntervalMs)
                standard = m
                if m.fits(target, slowdown: verdict.slowdown) { break }
            }
        }
        return PerformanceTestReport(target: target, verdict: verdict, sweep: sweep, sustained: sustained,
                                     upscaler: useAIUpscale ? "AI Super Resolution (Neural Engine)"
                                        : "Bilinear (AI super resolution needs macOS 26 on Apple silicon)",
                                     upscaleIsAI: useAIUpscale, standardUpscaling: standard,
                                     gpuName: ctx.device.name, peakThermal: Self.label(peakThermal),
                                     largestDisplay: Self.largestDisplay(), seconds: HostClock.now() - t0)
    }

    // MARK: workload

    private struct LoadResult {
        var generation: [Double] = []     // ms from a source picture's arrival to its generated picture
        var present: [Double] = []        // ms from a refresh start to its 4K picture done
        var windows: [Double] = []        // per-window p95 load, ms of a source period
        var pairs = 0
        var outputs = 0
        var lateSources = 0
        var missedRefreshes = 0
        var seconds = 0.0

        static func p(_ v: [Double], _ q: Double) -> Double {
            guard !v.isEmpty else { return 0 }
            let s = v.sorted()
            return s[min(s.count - 1, Int((Double(s.count - 1) * q).rounded()))]
        }
        /// Load of the tighter stage, in ms of one source period.
        static func load(gen: Double, present: Double, period: Double, interval: Double) -> Double {
            max(gen / period, present / interval) * period
        }
        func loadMs(_ q: Double, period: Double, interval: Double) -> Double {
            Self.load(gen: Self.p(generation, q), present: Self.p(present, q), period: period, interval: interval)
        }
        var skippedRefreshes = 0
        /// Late source pictures + missed refreshes over all deadlines (rendered or skipped).
        var missedFraction: Double {
            let n = pairs + outputs + skippedRefreshes
            return n > 0 ? Double(lateSources + missedRefreshes + skippedRefreshes) / Double(n) : 0
        }
        func measurement(_ label: String, period: Double, interval: Double) -> QualityMeasurement {
            QualityMeasurement(quality: label, pairMsP50: loadMs(0.5, period: period, interval: interval),
                               pairMsP95: loadMs(0.95, period: period, interval: interval), pairs: pairs,
                               generationMsP95: Self.p(generation, 0.95), presentMsP95: Self.p(present, 0.95),
                               missedFraction: missedFraction)
        }
    }

    /// Moving 1080p pictures; the last one jumps back to the first (a scene
    /// cut once per cycle, like real video).
    private func makeFrames() throws -> [CVPixelBuffer] {
        let scene = SyntheticScene(width: target.sourceWidth, height: target.sourceHeight,
                                   cameraStep: (24, -8), objectStep: (-36, 14), objectSize: target.sourceHeight * 3 / 10)
        return try (0..<12).map { i in
            if cancelled { throw TestError.cancelled }
            guard let pb = scene.render(at: Double(i)) else { throw GPUError.resource("test frame") }
            return pb
        }
    }

    /// Newest finished pair, handed from generation to presentation (like the
    /// engine's kept pictures: presentation never waits for generation).
    private final class Latest: @unchecked Sendable {
        private let lock = NSLock()
        private var item: (real: MTLTexture, generated: MTLTexture)?
        func set(_ i: (real: MTLTexture, generated: MTLTexture)) { lock.lock(); item = i; lock.unlock() }
        var value: (real: MTLTexture, generated: MTLTexture)? { lock.lock(); defer { lock.unlock() }; return item }
    }

    /// Runs the pipeline the way live streaming does: a source picture arrives
    /// every source period and is generated on the processing queue, while the
    /// presentation side upscales one output picture per refresh, exactly like
    /// `Engine.encodePresentation`. Both run at once and compete for the GPU
    /// and Neural Engine. A source picture is late when its generated picture is
    /// not ready within one period; a refresh is missed when its 4K picture is
    /// not done within one refresh interval.
    private func load(_ generator: Generator, aiUpscale: Bool, frames: [CVPixelBuffer], seconds: Double, window: Double,
                      tick: (Double, Double) -> Void) throws -> LoadResult {
        let quality: QualityMode
        if case .flow(let q) = generator { quality = q } else { quality = .performance }
        let interp = try FrameInterpolator(ctx: ctx, width: target.sourceWidth, height: target.sourceHeight, quality: quality, slotCount: 8)
        let outputs = try (0..<4).map { _ in try interp.makeOutputTexture(label: "test.out") }
        let latest = Latest()
        let failure = Locked<Error?>(nil)
        let stop = Locked(false)
        let producerDone = DispatchSemaphore(value: 0)
        let period = 1 / target.sourceFPS, interval = 1 / target.outputFPS
        let genTimes = Locked<[(at: Double, ms: Double)]>([])
        let lateSources = Locked(0)
        let start = HostClock.now() + 0.05
        // First half second: sessions and Neural Engine models load (a one-off
        // 50-100 ms stall that a stream only pays once, at start). Not measured.
        let measureFrom = start + min(0.5, seconds * 0.25)

        var aiGen: AnyObject?
        if case .appleAI = generator, #available(macOS 26.0, *) {
            aiGen = try AIFrameGenerator(ctx: ctx, width: target.sourceWidth, height: target.sourceHeight,
                                         phases: AIFrameGenerator.phases(ratio: target.outputsPerPair))
        }
        let ctx = self.ctx
        // Generation: one source picture per period.
        let producer = Thread {
            defer { producerDone.signal() }
            do {
                var prev: FrameSlot?, prevPrev: FrameSlot?
                var i = 0
                var due = start
                while !stop.snapshot {
                    FramePacer.sleep(until: due)
                    guard let cb = ctx.processingQueue.makeCommandBuffer() else { throw GPUError.resource("command buffer") }
                    let slot = interp.slots[i % interp.slots.count]
                    let id = UInt64(i + 1)
                    try interp.encodeIngest(cb, pixelBuffer: frames[i % frames.count], into: slot, frameID: id)
                    let out = outputs[i % outputs.count]
                    if let a = prev {
                        interp.encodeDifference(cb, slot, a)
                        try interp.encodeMotion(cb, from: a, to: slot, previous: prevPrev)
                        if case .flow = generator { try interp.encodeSynthesis(cb, a: a, b: slot, phase: 0.5, output: out) }
                    }
                    if #available(macOS 26.0, *), let g = aiGen as? AIFrameGenerator {
                        try g.encodeRegister(cb, picture: slot.rgba, id: id)
                    }
                    cb.commit(); cb.waitUntilCompleted()
                    if let e = cb.error { throw e }
                    if let a = prev {
                        if #available(macOS 26.0, *), let g = aiGen as? AIFrameGenerator {
                            let done = DispatchSemaphore(value: 0)
                            let result = Locked<Result<Double, Error>?>(nil)
                            g.generate(from: a.frameID, to: id) { r in result.write { $0 = r }; done.signal() }
                            done.wait()
                            if case .failure(let e)? = result.snapshot { throw e }
                            guard let cb2 = ctx.processingQueue.makeCommandBuffer() else { throw GPUError.resource("command buffer") }
                            _ = try g.encodeResult(cb2, pairStart: a.frameID, phase: 0.5, into: out)
                            cb2.commit(); cb2.waitUntilCompleted()
                            if let e = cb2.error { throw e }
                        }
                        latest.set((real: a.rgba, generated: out))
                        let now = HostClock.now()
                        let ms = (now - due) * 1000
                        if due >= measureFrom {
                            genTimes.write { $0.append((now, ms)) }
                            if ms > period * 1000 { lateSources.write { $0 += 1 } }
                        }
                    }
                    prevPrev = prev
                    prev = slot
                    i += 1
                    due += period
                    let now = HostClock.now()
                    if now > due + period { due = now }       // far behind: a real source would have dropped pictures
                }
            } catch {
                failure.write { $0 = error }
            }
        }
        producer.qualityOfService = .userInteractive
        producer.start()
        defer { stop.write { $0 = true }; producerDone.wait() }

        // Presentation (this thread): one output picture per refresh, to 4K.
        var sr: AnyObject?
        var srOut: MTLTexture?
        var piped: AnyObject?
        // Due time of each refresh whose picture is with the model, oldest first.
        let modelDues = Locked<[Double]>([])
        let modelDone = Locked<[(at: Double, ms: Double)]>([])
        if aiUpscale, #available(macOS 26.0, *) {
            let s = try AISuperResolution(ctx: ctx, width: target.sourceWidth, height: target.sourceHeight)
            sr = s
            srOut = try s.makeOutputTexture(ctx: ctx)
            if options.pipelineDepth > 0 {
                let p = try PipelinedUpscaler(ctx: ctx, width: target.sourceWidth, height: target.sourceHeight,
                                              depth: options.pipelineDepth)
                p.onModelDone = { now in
                    guard let due = modelDues.write({ $0.isEmpty ? nil : $0.removeFirst() }) else { return }
                    if due >= measureFrom { modelDone.write { $0.append((now, (now - due) * 1000)) } }
                }
                piped = p
            }
        }
        let presentBudget = interval * Double(piped == nil ? 1 : options.pipelineDepth)
        let blit = try Engine.makeBlitPipeline(ctx)
        let final4K = try ctx.makeTexture(.bgra8Unorm, target.outputWidth, target.outputHeight, label: "test.4k", usage: [.shaderRead, .renderTarget])

        var r = LoadResult()
        var presentTimes: [(at: Double, ms: Double)] = []
        var k = 0
        var lastTick = start, windowStart = measureFrom, lastWindowMs = 0.0
        while HostClock.now() - start < seconds {
            if cancelled { throw TestError.cancelled }
            if let e = failure.snapshot { throw e }
            let due = start + Double(k) * interval
            FramePacer.sleep(until: due)
            k += 1
            guard let pair = latest.value else { continue }
            let picture = k % target.outputsPerPair == 0 ? pair.real : pair.generated
            guard let cbA = ctx.presentQueue.makeCommandBuffer() else { throw GPUError.resource("command buffer") }
            var stale = false
            if #available(macOS 26.0, *), let p = piped as? PipelinedUpscaler {
                // Pipelined: this refresh merges the previous picture and
                // splits this one; its 4K picture is ready when the model is.
                let step = try p.encode(cbA, picture: picture)
                switch step {
                case .upscaled(let t): Engine.encodeLetterboxBlit(cbA, pipeline: blit, texture: t, to: final4K)
                case .late(let t): stale = true; Engine.encodeLetterboxBlit(cbA, pipeline: blit, texture: t, to: final4K)
                case .warmingUp: Engine.encodeLetterboxBlit(cbA, pipeline: blit, texture: picture, to: final4K)
                }
                if !stale { modelDues.write { $0.append(due) } }
                cbA.commit(); cbA.waitUntilCompleted()
                if let e = cbA.error { throw e }
                if ProcessInfo.processInfo.environment["VEYRA_TEST_TRACE"] != nil, r.outputs % 30 == 0 {
                    FileHandle.standardError.write(String(format: "TRACE pipelined gpu %.1f wall %.1f model p50 %.1f p95 %.1f%@\n",
                        (cbA.gpuEndTime - cbA.gpuStartTime) * 1000, (HostClock.now() - due) * 1000,
                        p.modelMs.snapshot.percentile(0.5), p.modelMs.snapshot.percentile(0.95),
                        (stale ? " LATE" : "") + " ready " + modelDone.snapshot.suffix(8).map { String(format: "%.0f", $0.ms) }.joined(separator: ",")).data(using: .utf8)!)
                }
            } else if #available(macOS 26.0, *), let s = sr as? AISuperResolution, let srOut {
                try s.encodeSplit(cbA, source: picture)
                cbA.commit(); cbA.waitUntilCompleted()
                if let e = cbA.error { throw e }
                let tSplit = HostClock.now()
                _ = try s.runModel()
                let tModel = HostClock.now()
                if ProcessInfo.processInfo.environment["VEYRA_TEST_TRACE"] != nil, r.outputs % 30 == 0 {
                    FileHandle.standardError.write(String(format: "TRACE split %.1f (gpu %.1f, queued %.1f) model %.1f\n",
                        (tSplit - due) * 1000, (cbA.gpuEndTime - cbA.gpuStartTime) * 1000, (cbA.gpuStartTime - due) * 1000, (tModel - tSplit) * 1000).data(using: .utf8)!)
                }
                guard let cbB = ctx.presentQueue.makeCommandBuffer() else { throw GPUError.resource("command buffer") }
                try s.encodeMerge(cbB, into: srOut)
                Engine.encodeLetterboxBlit(cbB, pipeline: blit, texture: srOut, to: final4K)
                cbB.commit(); cbB.waitUntilCompleted()
                if let e = cbB.error { throw e }
                if ProcessInfo.processInfo.environment["VEYRA_TEST_TRACE"] != nil, r.outputs % 30 == 0 {
                    FileHandle.standardError.write(String(format: "TRACE merge gpu %.1f wall %.1f\n",
                        (cbB.gpuEndTime - cbB.gpuStartTime) * 1000, (HostClock.now() - tModel) * 1000).data(using: .utf8)!)
                }
            } else {
                Engine.encodeLetterboxBlit(cbA, pipeline: blit, texture: picture, to: final4K)
                cbA.commit(); cbA.waitUntilCompleted()
                if let e = cbA.error { throw e }
            }
            let now = HostClock.now()
            let ms = (now - due) * 1000
            let next = Int(((now - start) / interval).rounded(.up))
            if due >= measureFrom {
                if piped == nil { presentTimes.append((now, ms)) }
                r.outputs += 1
                if ms > interval * 1000 || stale { r.missedRefreshes += 1 }
                // Refreshes that passed while this one was still rendering are missed too.
                if next > k { r.skippedRefreshes += next - k }
            }
            if next > k { k = next }

            if due >= measureFrom, now - windowStart >= window {
                let g = genTimes.snapshot.filter { $0.at >= windowStart }.map(\.ms)
                if piped != nil { presentTimes.append(contentsOf: modelDone.write { d in defer { d.removeAll() }; return d }) }
                let pr = presentTimes.filter { $0.at >= windowStart }.map(\.ms)
                lastWindowMs = LoadResult.load(gen: LoadResult.p(g, 0.95), present: LoadResult.p(pr, 0.95),
                                               period: period * 1000, interval: presentBudget * 1000)
                r.windows.append(lastWindowMs)
                windowStart = now
            }
            if now - lastTick >= 0.1 { lastTick = now; tick(now - start, lastWindowMs) }
        }
        stop.write { $0 = true }
        r.seconds = HostClock.now() - start
        let gens = genTimes.snapshot
        r.generation = gens.map(\.ms)
        r.pairs = gens.count
        r.lateSources = lateSources.snapshot
        presentTimes.append(contentsOf: modelDone.snapshot)
        r.present = presentTimes.map(\.ms)
        if ProcessInfo.processInfo.environment["VEYRA_TEST_TRACE"] != nil {
            FileHandle.standardError.write(String(format: "TRACE %@: pairs %d late %d · outputs %d missed %d skipped %d\n", generator.label,
                r.pairs, r.lateSources, r.outputs, r.missedRefreshes, r.skippedRefreshes).data(using: .utf8)!)
        }
        if r.windows.isEmpty { r.windows = [r.loadMs(0.95, period: period * 1000, interval: presentBudget * 1000)] }
        return r
    }

    // MARK: system info

    static func hotter(_ a: ProcessInfo.ThermalState, _ b: ProcessInfo.ThermalState) -> ProcessInfo.ThermalState {
        a.rawValue >= b.rawValue ? a : b
    }

    static func label(_ s: ProcessInfo.ThermalState) -> String {
        switch s {
        case .nominal: return "nominal"
        case .fair: return "fair"
        case .serious: return "serious"
        case .critical: return "critical"
        @unknown default: return "unknown"
        }
    }

    /// Largest native panel resolution over all connected displays (scaled
    /// HiDPI modes can exceed the panel, so only the native mode counts).
    static func largestDisplay() -> (width: Int, height: Int)? {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        guard count > 0 else { return nil }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &ids, &count)
        let kDisplayModeNativeFlag: UInt32 = 0x0200_0000
        let opts = [kCGDisplayShowDuplicateLowResolutionModes: kCFBooleanTrue] as CFDictionary
        var best: (width: Int, height: Int)?
        for id in ids {
            let modes = (CGDisplayCopyAllDisplayModes(id, opts) as? [CGDisplayMode]) ?? []
            let native = modes.filter { $0.ioFlags & kDisplayModeNativeFlag != 0 }
                .max { $0.pixelWidth * $0.pixelHeight < $1.pixelWidth * $1.pixelHeight }
            let w = native?.pixelWidth ?? CGDisplayPixelsWide(id), h = native?.pixelHeight ?? CGDisplayPixelsHigh(id)
            if best == nil || w * h > best!.width * best!.height { best = (w, h) }
        }
        return best
    }
}
