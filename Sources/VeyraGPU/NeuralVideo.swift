// SPDX-License-Identifier: GPL-3.0-only
// Apple Neural Engine video processing via VideoToolbox's VTFrameProcessor
// (macOS 26+):
//   * AISuperResolution — 2x ML super resolution (VTLowLatencySuperResolutionScaler).
//     The low-latency scaler takes at most 960 px per side at 2x, so a picture
//     is cut into overlapping tiles; each tile is upscaled and only its inner
//     part is kept, which hides tile seams.
//   * AIFrameGenerator — ML frame interpolation (VTLowLatencyFrameInterpolation)
//     between two real pictures at fixed phases.
// Both exchange pictures with the Metal pipeline through NV12 IOSurfaces.
import CoreMedia
import CoreVideo
import Foundation
import Metal
import VideoToolbox
import VeyraCore

/// NV12 <-> RGBA conversions on IOSurface-backed pixel buffers.
final class NV12Bridge {
    let ctx: MetalContext
    private let pToNV12: MTLComputePipelineState
    private let pToRGB: MTLComputePipelineState
    private let pMergeLuma: MTLComputePipelineState

    init(ctx: MetalContext) throws {
        self.ctx = ctx
        pToNV12 = try ctx.pipeline("rgb_to_nv12")
        pToRGB = try ctx.pipeline("nv12_to_rgb")
        pMergeLuma = try ctx.pipeline("sr_merge_luma")
    }

    /// Super-resolution merge: model luma from `pb` (region at `from`, `size`)
    /// over a bilinear upscale of `original`, written to `out` at `to`.
    func encodeMergeLuma(_ cb: MTLCommandBuffer, from pb: CVPixelBuffer, at from: (Int, Int), original: MTLTexture,
                         into out: MTLTexture, to: (Int, Int), size: (Int, Int)) throws {
        guard let (y, yr) = ctx.texture(from: pb, plane: 0, format: .r8Unorm),
              let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("NV12 read view") }
        enc.label = "sr-merge"
        var a = SIMD4<Int32>(Int32(from.0), Int32(from.1), Int32(to.0), Int32(to.1))
        var b = SIMD4<Int32>(Int32(size.0), Int32(size.1), 0, 0)
        enc.setTexture(y, index: 0)
        enc.setTexture(original, index: 1)
        enc.setTexture(out, index: 2)
        enc.setBytes(&a, length: 16, index: 0)
        enc.setBytes(&b, length: 16, index: 1)
        enc.dispatch2D(pMergeLuma, size.0, size.1)
        enc.endEncoding()
        let keep = yr
        cb.addCompletedHandler { _ in withExtendedLifetime((keep, pb)) {} }
    }

    /// Tags a buffer as BT.709 video so VideoToolbox reads the colours right.
    static func tag709(_ pb: CVPixelBuffer) {
        CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
    }

    /// Writes `src` (from `origin`, clamped to its edges) into `pb`.
    func encodeToNV12(_ cb: MTLCommandBuffer, src: MTLTexture, origin: (Int, Int) = (0, 0), into pb: CVPixelBuffer) throws {
        guard let (y, yr) = ctx.texture(from: pb, plane: 0, format: .r8Unorm, writable: true),
              let (c, cr) = ctx.texture(from: pb, plane: 1, format: .rg8Unorm, writable: true),
              let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("NV12 write view") }
        enc.label = "rgb->nv12"
        var r = SIMD4<Int32>(Int32(origin.0), Int32(origin.1), Int32(src.width), Int32(src.height))
        enc.setTexture(src, index: 0)
        enc.setTexture(y, index: 1)
        enc.setTexture(c, index: 2)
        enc.setBytes(&r, length: 16, index: 0)
        enc.dispatch2D(pToNV12, c.width, c.height)
        enc.endEncoding()
        let keep = [yr, cr]
        cb.addCompletedHandler { _ in withExtendedLifetime((keep, pb)) {} }
    }

    /// Copies `size` pixels from `pb` at `from` into `out` at `to`.
    func encodeToRGB(_ cb: MTLCommandBuffer, from pb: CVPixelBuffer, at from: (Int, Int) = (0, 0),
                     into out: MTLTexture, to: (Int, Int) = (0, 0), size: (Int, Int)? = nil, marker: Bool = false) throws {
        guard let (y, yr) = ctx.texture(from: pb, plane: 0, format: .r8Unorm),
              let (c, cr) = ctx.texture(from: pb, plane: 1, format: .rg8Unorm),
              let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("NV12 read view") }
        enc.label = "nv12->rgb"
        let (w, h) = size ?? (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb))
        var a = SIMD4<Int32>(Int32(from.0), Int32(from.1), Int32(to.0), Int32(to.1))
        var b = SIMD4<Int32>(Int32(w), Int32(h), marker ? 1 : 0, 0)
        enc.setTexture(y, index: 0)
        enc.setTexture(c, index: 1)
        enc.setTexture(out, index: 2)
        enc.setBytes(&a, length: 16, index: 0)
        enc.setBytes(&b, length: 16, index: 1)
        enc.dispatch2D(pToRGB, w, h)
        enc.endEncoding()
        let keep = [yr, cr]
        cb.addCompletedHandler { _ in withExtendedLifetime((keep, pb)) {} }
    }

    /// Pool of NV12 buffers matching a VideoToolbox processor's attributes,
    /// made Metal-compatible.
    static func makePool(_ attributes: [String: Any]) throws -> CVPixelBufferPool {
        var a = attributes
        a[kCVPixelBufferMetalCompatibilityKey as String] = true
        if a[kCVPixelBufferIOSurfacePropertiesKey as String] == nil { a[kCVPixelBufferIOSurfacePropertiesKey as String] = [:] as [String: Any] }
        var pool: CVPixelBufferPool?
        CVPixelBufferPoolCreate(nil, [kCVPixelBufferPoolMinimumBufferCountKey: 2] as CFDictionary, a as CFDictionary, &pool)
        guard let pool else { throw GPUError.resource("NV12 pool") }
        return pool
    }

    static func buffer(_ pool: CVPixelBufferPool) throws -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pb)
        guard let pb else { throw GPUError.resource("NV12 buffer") }
        tag709(pb)
        return pb
    }
}

@available(macOS 26.0, *)
private func vtFrame(_ pb: CVPixelBuffer, _ t: Int64) throws -> VTFrameProcessorFrame {
    guard let f = VTFrameProcessorFrame(buffer: pb, presentationTimeStamp: CMTime(value: t, timescale: 600)) else {
        throw GPUError.resource("VTFrameProcessorFrame")
    }
    return f
}

// MARK: - super resolution

/// 2x ML super resolution of an RGBA picture, tiled to fit the low-latency
/// scaler's size limit. Not thread safe: one picture at a time per instance.
@available(macOS 26.0, *)
public final class AISuperResolution: @unchecked Sendable {
    public struct Tile: Sendable, Equatable {
        /// Part of the picture this tile is responsible for.
        public var content: (x: Int, y: Int, w: Int, h: Int)
        /// Where the (larger) tile starts in the picture.
        public var origin: (x: Int, y: Int)
        public static func == (a: Self, b: Self) -> Bool {
            a.content == b.content && a.origin == b.origin
        }
    }

    public static let scale = 2
    /// Context pixels around each tile's content (input space).
    public static let margin = 32

    public let inputWidth: Int
    public let inputHeight: Int
    public var outputWidth: Int { inputWidth * Self.scale }
    public var outputHeight: Int { inputHeight * Self.scale }
    public let tileWidth: Int
    public let tileHeight: Int
    public let tiles: [Tile]

    private let bridge: NV12Bridge
    /// One session per tile. The low-latency scaler keeps state between calls;
    /// feeding one session different regions in turn made it ~4x slower
    /// (M3, 1080p: 6.6 ms per picture with a session per tile, ~28 ms shared).
    private let processors: [VTFrameProcessor]
    /// Private copy of the picture being upscaled: the caller's texture may be
    /// reused while the Neural Engine works, and the merge needs its colours.
    private let colour: MTLTexture
    private let sources: [CVPixelBuffer]
    private let results: [CVPixelBuffer]
    private var counter: Int64 = 0

    /// Whether this Mac has the scaler at all.
    public static var isSupported: Bool { VTLowLatencySuperResolutionScalerConfiguration.isSupported }

    /// Smallest grid of equal tiles (content + margin) the scaler accepts at 2x.
    public static func plan(width: Int, height: Int,
                            accepts: (Int, Int) -> Bool = { w, h in
                                VTLowLatencySuperResolutionScalerConfiguration
                                    .supportedScaleFactors(frameWidth: w, frameHeight: h).contains(Float(scale))
                            }) -> (tileW: Int, tileH: Int, tiles: [Tile])? {
        func even(_ v: Int) -> Int { (v + 1) & ~1 }
        var best: (Int, Int, Int, Int)?
        for count in 1...64 {
            for cols in 1...count where count % cols == 0 {
                let rows = count / cols
                let cw = even((width + cols - 1) / cols), ch = even((height + rows - 1) / rows)
                let tw = min(even(cw + 2 * margin), width & ~1), th = min(even(ch + 2 * margin), height & ~1)
                if accepts(tw, th) { best = (cols, rows, tw, th); break }
            }
            if best != nil { break }
        }
        guard let (cols, rows, tw, th) = best else { return nil }
        let cw = even((width + cols - 1) / cols), ch = even((height + rows - 1) / rows)
        var tiles: [Tile] = []
        for r in 0..<rows {
            for c in 0..<cols {
                let x = c * cw, y = r * ch
                let w = min(cw, width - x), h = min(ch, height - y)
                guard w > 0, h > 0 else { continue }
                let ox = max(0, min(x - margin, width - tw)), oy = max(0, min(y - margin, height - th))
                tiles.append(Tile(content: (x, y, w, h), origin: (ox, oy)))
            }
        }
        return (tw, th, tiles)
    }

    public init(ctx: MetalContext, width: Int, height: Int) throws {
        guard Self.isSupported else { throw GPUError.unsupportedFormat("AI super resolution is not available on this Mac") }
        guard let p = Self.plan(width: width, height: height) else {
            throw GPUError.unsupportedFormat("AI super resolution: no tile size fits \(width)x\(height)")
        }
        inputWidth = width
        inputHeight = height
        tileWidth = p.tileW
        tileHeight = p.tileH
        tiles = p.tiles
        bridge = try NV12Bridge(ctx: ctx)
        colour = try ctx.makeTexture(.rgba8Unorm, width, height, label: "sr.colour", usage: [.shaderRead])
        let cfg = VTLowLatencySuperResolutionScalerConfiguration(frameWidth: p.tileW, frameHeight: p.tileH, scaleFactor: Float(Self.scale))
        processors = try p.tiles.map { _ in
            let proc = VTFrameProcessor()
            try proc.startSession(configuration: cfg)
            return proc
        }
        let srcPool = try NV12Bridge.makePool(cfg.sourcePixelBufferAttributes as [String: Any])
        let dstPool = try NV12Bridge.makePool(cfg.destinationPixelBufferAttributes as [String: Any])
        sources = try tiles.map { _ in try NV12Bridge.buffer(srcPool) }
        results = try tiles.map { _ in try NV12Bridge.buffer(dstPool) }
    }

    deinit { processors.forEach { $0.endSession() } }

    /// Step 1 (GPU): copy `source` (inputWidth x inputHeight, rgba8) and cut it
    /// into tiles. `source` is free for reuse once `cb` completes.
    public func encodeSplit(_ cb: MTLCommandBuffer, source: MTLTexture) throws {
        guard source.width == inputWidth, source.height == inputHeight, let blit = cb.makeBlitCommandEncoder() else {
            throw GPUError.unsupportedFormat("super resolution input \(source.width)x\(source.height)")
        }
        blit.copy(from: source, to: colour)
        blit.endEncoding()
        for (i, t) in tiles.enumerated() {
            try bridge.encodeToNV12(cb, src: colour, origin: (t.origin.x, t.origin.y), into: sources[i])
        }
    }

    /// Step 2 (Neural Engine): upscale every tile. Blocks until all are done;
    /// the split must have completed on the GPU. Returns elapsed seconds.
    @discardableResult
    public func runModel() throws -> Double {
        let t0 = HostClock.now()
        counter += 1
        let group = DispatchGroup()
        let lock = NSLock()
        var failure: Error?
        for i in tiles.indices {
            let params = VTLowLatencySuperResolutionScalerParameters(sourceFrame: try vtFrame(sources[i], counter),
                                                                     destinationFrame: try vtFrame(results[i], counter))
            group.enter()
            processors[i].process(parameters: params) { _, error in
                if let error { lock.lock(); failure = error; lock.unlock() }
                group.leave()
            }
        }
        group.wait()
        if let failure { throw failure }
        return HostClock.now() - t0
    }

    /// Step 2, non-blocking: upscale every tile and call `completion` (on a
    /// Video Toolbox queue) with the elapsed seconds once all are done. The
    /// split must have completed on the GPU; do not start another split or
    /// model run until `completion` has been called.
    public func startModel(completion: @escaping @Sendable (Result<Double, Error>) -> Void) {
        let t0 = HostClock.now()
        counter += 1
        let group = DispatchGroup()
        let failure = Locked<Error?>(nil)
        do {
            for i in tiles.indices {
                let params = VTLowLatencySuperResolutionScalerParameters(sourceFrame: try vtFrame(sources[i], counter),
                                                                         destinationFrame: try vtFrame(results[i], counter))
                group.enter()
                processors[i].process(parameters: params) { _, error in
                    if let error { failure.write { $0 = error } }
                    group.leave()
                }
            }
        } catch {
            failure.write { $0 = error }
        }
        group.notify(queue: .global(qos: .userInteractive)) {
            if let e = failure.snapshot { completion(.failure(e)) } else { completion(.success(HostClock.now() - t0)) }
        }
    }

    /// Step 3 (GPU): stitch the tiles' inner parts into `output` (outputWidth x
    /// outputHeight, rgba8). Colours come from the split picture (bilinear),
    /// detail from the model's luma.
    public func encodeMerge(_ cb: MTLCommandBuffer, into output: MTLTexture) throws {
        let s = Self.scale
        for (i, t) in tiles.enumerated() {
            try bridge.encodeMergeLuma(cb, from: results[i], at: ((t.content.x - t.origin.x) * s, (t.content.y - t.origin.y) * s),
                                       original: colour, into: output, to: (t.content.x * s, t.content.y * s),
                                       size: (t.content.w * s, t.content.h * s))
        }
    }

    public func makeOutputTexture(ctx: MetalContext, label: String = "sr.output") throws -> MTLTexture {
        try ctx.makeTexture(.rgba8Unorm, outputWidth, outputHeight, label: label, usage: [.shaderRead, .shaderWrite])
    }

    /// Convenience for tests and offline use: split, run, merge; blocks.
    public func upscaleSync(_ ctx: MetalContext, _ source: MTLTexture, into output: MTLTexture) throws {
        guard let cb1 = ctx.presentQueue.makeCommandBuffer() else { throw GPUError.resource("cb") }
        try encodeSplit(cb1, source: source)
        cb1.commit(); cb1.waitUntilCompleted()
        if let e = cb1.error { throw e }
        try runModel()
        guard let cb2 = ctx.presentQueue.makeCommandBuffer() else { throw GPUError.resource("cb") }
        try encodeMerge(cb2, into: output)
        cb2.commit(); cb2.waitUntilCompleted()
        if let e = cb2.error { throw e }
    }
}

// MARK: - frame generation

/// Apple's ML frame interpolation between consecutive kept pictures.
/// Pictures are registered by id (converted to NV12 once); `generate` makes
/// the in-between pictures for a pair at the configured phases.
@available(macOS 26.0, *)
public final class AIFrameGenerator: @unchecked Sendable {
    public let width: Int
    public let height: Int
    /// Interpolation phases, e.g. [0.5] for 30 -> 60, [0.25, 0.5, 0.75] for 30 -> 120.
    public let phases: [Double]

    private let bridge: NV12Bridge
    private let processor = VTFrameProcessor()
    private let srcPool: CVPixelBufferPool
    private let dstPool: CVPixelBufferPool
    private let lock = NSLock()
    private var pictures: [(id: UInt64, buffer: CVPixelBuffer)] = []         // newest last
    private var results: [(pairStart: UInt64, frames: [(phase: Double, buffer: CVPixelBuffer)])] = []

    public static var isSupported: Bool { VTLowLatencyFrameInterpolationConfiguration.isSupported }

    public init(ctx: MetalContext, width: Int, height: Int, phases: [Double]) throws {
        guard Self.isSupported else { throw GPUError.unsupportedFormat("Apple AI frame generation is not available on this Mac") }
        guard !phases.isEmpty, let cfg = VTLowLatencyFrameInterpolationConfiguration(frameWidth: width, frameHeight: height,
                                                                                     numberOfInterpolatedFrames: phases.count) else {
            throw GPUError.unsupportedFormat("Apple AI frame generation does not support \(width)x\(height)")
        }
        self.width = width
        self.height = height
        self.phases = phases
        bridge = try NV12Bridge(ctx: ctx)
        try processor.startSession(configuration: cfg)
        srcPool = try NV12Bridge.makePool(cfg.sourcePixelBufferAttributes as [String: Any])
        dstPool = try NV12Bridge.makePool(cfg.destinationPixelBufferAttributes as [String: Any])
    }

    deinit { processor.endSession() }

    /// Converts a kept picture for the model. It is usable by `generate` once
    /// `cb` has completed.
    public func encodeRegister(_ cb: MTLCommandBuffer, picture: MTLTexture, id: UInt64) throws {
        let pb = try NV12Bridge.buffer(srcPool)
        try bridge.encodeToNV12(cb, src: picture, into: pb)
        lock.lock()
        pictures.append((id, pb))
        if pictures.count > 3 { pictures.removeFirst(pictures.count - 3) }
        lock.unlock()
    }

    public func hasPicture(_ id: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return pictures.contains { $0.id == id }
    }

    /// Interpolates between registered pictures `a` and `b` (both converted).
    /// `completion` runs on a VideoToolbox queue with the elapsed seconds.
    public func generate(from a: UInt64, to b: UInt64, completion: @escaping @Sendable (Result<Double, Error>) -> Void) {
        lock.lock()
        let pa = pictures.first { $0.id == a }?.buffer, pb = pictures.first { $0.id == b }?.buffer
        lock.unlock()
        guard let pa, let pb else { completion(.failure(GPUError.resource("picture not registered"))); return }
        do {
            let outs = try phases.map { _ in try NV12Bridge.buffer(dstPool) }
            let base = Int64(a) * 600
            let dst = try zip(phases, outs).map { try vtFrame($1, base + Int64($0 * 600)) }
            guard let params = VTLowLatencyFrameInterpolationParameters(sourceFrame: try vtFrame(pb, base + 600),
                                                                        previousFrame: try vtFrame(pa, base),
                                                                        interpolationPhase: phases.map { Float($0) },
                                                                        destinationFrames: dst) else {
                throw GPUError.resource("interpolation parameters")
            }
            let t0 = HostClock.now()
            processor.process(parameters: params) { [weak self] _, error in
                if let error { completion(.failure(error)); return }
                guard let self else { return }
                self.lock.lock()
                self.results.append((a, Array(zip(self.phases, outs).map { ($0, $1) })))
                if self.results.count > 6 { self.results.removeFirst(self.results.count - 6) }
                self.lock.unlock()
                completion(.success(HostClock.now() - t0))
            }
        } catch {
            completion(.failure(error))
        }
    }

    public func hasResult(pairStart a: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return results.contains { $0.pairStart == a }
    }

    /// Writes the generated picture nearest to `phase` for the pair starting at
    /// `a` into `output` (rgba8). False if the pair has no result.
    public func encodeResult(_ cb: MTLCommandBuffer, pairStart a: UInt64, phase: Double, into output: MTLTexture, marker: Bool = false) throws -> Bool {
        lock.lock()
        let frames = results.last { $0.pairStart == a }?.frames
        lock.unlock()
        guard let best = frames?.min(by: { abs($0.phase - phase) < abs($1.phase - phase) }) else { return false }
        try bridge.encodeToRGB(cb, from: best.buffer, into: output, marker: marker)
        return true
    }

    /// Phases for an integer output/content ratio (2 -> [0.5], 4 -> [0.25, 0.5, 0.75]).
    public static func phases(ratio: Int) -> [Double] {
        let n = max(2, min(4, ratio))
        return (1..<n).map { Double($0) / Double(n) }
    }
}
