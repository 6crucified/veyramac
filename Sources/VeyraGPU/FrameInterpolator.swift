// SPDX-License-Identifier: GPL-3.0-only
// GPU frame interpolation: ingest -> pyramid -> bidirectional DIS motion ->
// occlusion-aware synthesis at an arbitrary phase t in (0, 1).
import CoreVideo
import Foundation
import Metal
import VeyraCore

public enum QualityMode: String, Sendable, CaseIterable, Codable {
    case performance = "Performance"
    case balanced = "Balanced"
    case quality = "Quality"

    /// Pyramid level holding the final motion field (level 0 = half resolution).
    var fineLevel: Int { self == .performance ? 1 : 0 }
    var iterations: Int { self == .performance ? 6 : self == .balanced ? 8 : 12 }
    var stride: Int { self == .quality ? 3 : 4 }
    var median: Bool { self != .performance }
}

/// Quality summary of one motion field, read back after the GPU finishes.
public struct MotionStats: Sendable, Equatable {
    /// Fraction of pixels failing the forward-backward check.
    public var inconsistentFraction: Double
    /// Mean |B(x + f) - A(x)| in 0...1 luma.
    public var meanWarpError: Double
    public var gpuSeconds: Double

    /// Scene cut / failed estimate: interpolating would produce a cross-fade, not motion.
    /// Keyed on photometric failure: flat regions (sky, menus, colour bars) make the
    /// forward-backward check fail for most pixels while the warp still matches.
    public var isDiscontinuity: Bool { meanWarpError > 0.08 || (inconsistentFraction > 0.6 && meanWarpError > 0.03) }
}

/// One picture in GPU memory with everything derived from it.
public final class FrameSlot: @unchecked Sendable {
    public let index: Int
    public let rgba: MTLTexture            // full resolution, rgba8
    public let pyramid: [MTLTexture]       // r16F luma, level 0 = half resolution
    public let motionFwd: MTLTexture       // this -> next kept picture (rgba32F: xy, consistency, photometric)
    public let motionBwd: MTLTexture       // next -> this
    /// Per-slot readback buffers (never shared between in-flight passes).
    let diffBuffer: MTLBuffer              // picture difference vs. the previous kept picture
    let statsBuffer: MTLBuffer             // motion statistics for motionFwd
    public internal(set) var frameID: UInt64 = 0
    public internal(set) var motionTo: UInt64? = nil
    public internal(set) var motionStats: MotionStats? = nil

    init(index: Int, rgba: MTLTexture, pyramid: [MTLTexture], fwd: MTLTexture, bwd: MTLTexture,
         diff: MTLBuffer, stats: MTLBuffer) {
        self.index = index
        self.diffBuffer = diff
        self.statsBuffer = stats
        self.rgba = rgba
        self.pyramid = pyramid
        self.motionFwd = fwd
        self.motionBwd = bwd
    }

    /// Picture difference written by `encodeDifference(into: self)`; valid after completion.
    public var difference: PictureDifference {
        let p = diffBuffer.contents().assumingMemoryBound(to: UInt32.self)
        let n = max(1, Double(p[2]))
        return PictureDifference(meanAbsDiff: Double(p[0]) / 4096 / n, changedFraction: Double(p[1]) / n)
    }
}

public struct InterpolatorGeometry: Sendable, Equatable {
    public let width: Int
    public let height: Int
    public let quality: QualityMode
    public let levelSizes: [(Int, Int)]
    public var flowLevel: Int { quality.fineLevel }
    public var flowSize: (Int, Int) { levelSizes[flowLevel] }
    /// Coarsest level used by the motion search (width >= 48 px).
    public var coarsestLevel: Int { levelSizes.lastIndex(where: { $0.0 >= 48 && $0.1 >= 24 }) ?? 0 }

    public init(width: Int, height: Int, quality: QualityMode) {
        self.width = width
        self.height = height
        self.quality = quality
        var sizes: [(Int, Int)] = []
        var w = (width + 1) / 2, h = (height + 1) / 2
        while sizes.count < 7 && w >= 16 && h >= 16 {
            sizes.append((w, h))
            w = (w + 1) / 2; h = (h + 1) / 2
        }
        levelSizes = sizes
    }

    public static func == (a: Self, b: Self) -> Bool {
        a.width == b.width && a.height == b.height && a.quality == b.quality
    }
}

public final class FrameInterpolator: @unchecked Sendable {
    public let ctx: MetalContext
    public let geometry: InterpolatorGeometry
    public let slots: [FrameSlot]
    /// Paint a magenta border on generated pictures (diagnostics).
    public var markGenerated = false

    private let motion: MotionEstimator
    private let synth: Synthesizer
    private let pIngestNV12, pIngestBGRA, pDownsample, pDiff: MTLComputePipelineState

    public init(ctx: MetalContext, width: Int, height: Int, quality: QualityMode, slotCount: Int = 6) throws {
        guard width >= 64, height >= 64 else { throw GPUError.unsupportedFormat("frame too small: \(width)x\(height)") }
        self.ctx = ctx
        let geo = InterpolatorGeometry(width: width, height: height, quality: quality)
        geometry = geo
        let (fw, fh) = geo.flowSize
        slots = try (0..<slotCount).map { i in
            let rgba = try ctx.makeTexture(.rgba8Unorm, width, height, label: "slot\(i).rgba")
            let pyr = try geo.levelSizes.enumerated().map { l, s in
                try ctx.makeTexture(.r16Float, s.0, s.1, label: "slot\(i).pyr\(l)")
            }
            guard let diff = ctx.device.makeBuffer(length: 16, options: .storageModeShared),
                  let stats = ctx.device.makeBuffer(length: 16, options: .storageModeShared) else { throw GPUError.resource("slot buffers") }
            return FrameSlot(index: i, rgba: rgba, pyramid: pyr,
                             fwd: try ctx.makeTexture(.rgba32Float, fw, fh, label: "slot\(i).fwd"),
                             bwd: try ctx.makeTexture(.rgba32Float, fw, fh, label: "slot\(i).bwd"),
                             diff: diff, stats: stats)
        }
        motion = try MotionEstimator(ctx: ctx, geometry: geo)
        synth = try Synthesizer(ctx: ctx, geometry: geo)
        pIngestNV12 = try ctx.pipeline("ingest_nv12")
        pIngestBGRA = try ctx.pipeline("ingest_bgra")
        pDownsample = try ctx.pipeline("downsample")
        pDiff = try ctx.pipeline("picture_diff")
    }

    // MARK: ingest

    /// Converts a source picture into `slot` (RGBA + luma pyramid). The source
    /// buffer is retained only until the command buffer completes.
    public func encodeIngest(_ cb: MTLCommandBuffer, pixelBuffer pb: CVPixelBuffer, into slot: FrameSlot, frameID: UInt64) throws {
        let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
        guard w == geometry.width, h == geometry.height else {
            throw GPUError.unsupportedFormat("frame \(w)x\(h) does not match pipeline \(geometry.width)x\(geometry.height)")
        }
        let fmt = CVPixelBufferGetPixelFormatType(pb)
        let (hw, hh) = geometry.levelSizes[0]
        var params = [UInt32(w), UInt32(h), UInt32(hw), UInt32(hh), 0, 0, 0, 0]
        guard let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("encoder") }
        enc.label = "ingest"
        var keep: [CVMetalTexture] = []
        switch fmt {
        case kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange:
            guard let (y, yr) = ctx.texture(from: pb, plane: 0, format: .r8Unorm),
                  let (c, cr) = ctx.texture(from: pb, plane: 1, format: .rg8Unorm) else {
                enc.endEncoding(); throw GPUError.unsupportedFormat("NV12 not IOSurface backed")
            }
            keep = [yr, cr]
            params[4] = fmt == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ? 1 : 2
            enc.setTexture(y, index: 0)
            enc.setTexture(c, index: 1)
            enc.setTexture(slot.rgba, index: 2)
            enc.setTexture(slot.pyramid[0], index: 3)
            enc.setBytes(&params, length: params.count * 4, index: 0)
            enc.dispatch2D(pIngestNV12, hw, hh)
        case kCVPixelFormatType_32BGRA:
            guard let (t, tr) = ctx.texture(from: pb, plane: 0, format: .bgra8Unorm) else {
                enc.endEncoding(); throw GPUError.unsupportedFormat("BGRA not IOSurface backed")
            }
            keep = [tr]
            enc.setTexture(t, index: 0)
            enc.setTexture(slot.rgba, index: 2)
            enc.setTexture(slot.pyramid[0], index: 3)
            enc.setBytes(&params, length: params.count * 4, index: 0)
            enc.dispatch2D(pIngestBGRA, hw, hh)
        default:
            enc.endEncoding()
            throw GPUError.unsupportedFormat(String(format: "0x%08x", fmt))
        }
        for l in 1..<slot.pyramid.count {
            enc.setTexture(slot.pyramid[l - 1], index: 0)
            enc.setTexture(slot.pyramid[l], index: 1)
            enc.dispatch2D(pDownsample, slot.pyramid[l].width, slot.pyramid[l].height)
        }
        enc.endEncoding()
        slot.frameID = frameID
        slot.motionTo = nil
        slot.motionStats = nil
        cb.addCompletedHandler { _ in withExtendedLifetime(keep) {} }
    }

    // MARK: repeated-picture test

    /// Compares picture `a` with the reference `b` on a coarse pyramid level.
    /// The result lands in `a.difference` once the command buffer completes.
    public func encodeDifference(_ cb: MTLCommandBuffer, _ a: FrameSlot, _ b: FrameSlot) {
        let level = min(2, a.pyramid.count - 1)
        let p = a.diffBuffer.contents().assumingMemoryBound(to: UInt32.self)
        p[0] = 0; p[1] = 0; p[2] = 0
        guard let enc = cb.makeComputeCommandEncoder() else { return }
        enc.label = "picture-diff"
        var noise: Float = 2.5 / 255
        enc.setTexture(a.pyramid[level], index: 0)
        enc.setTexture(b.pyramid[level], index: 1)
        enc.setBuffer(a.diffBuffer, offset: 0, index: 0)
        enc.setBytes(&noise, length: 4, index: 1)
        enc.dispatch2D(pDiff, a.pyramid[level].width, a.pyramid[level].height)
        enc.endEncoding()
    }

    // MARK: motion + synthesis

    /// Estimates motion a -> b (both directions) into `a`'s motion textures.
    /// `previous` (the slot before `a`, whose motion points at `a`) seeds the
    /// search with a temporal predictor.
    public func encodeMotion(_ cb: MTLCommandBuffer, from a: FrameSlot, to b: FrameSlot, previous: FrameSlot?) throws {
        let temporal = (previous?.motionTo == a.frameID) ? previous?.motionFwd : nil
        try motion.encode(cb, a: a, b: b, temporal: temporal)
        a.motionTo = b.frameID
        let start = CFAbsoluteTimeGetCurrent()
        cb.addCompletedHandler { cb in
            let gpu = cb.gpuEndTime > cb.gpuStartTime ? cb.gpuEndTime - cb.gpuStartTime : CFAbsoluteTimeGetCurrent() - start
            var s = MotionEstimator.readStats(a.statsBuffer)
            s.gpuSeconds = gpu
            a.motionStats = s
        }
    }

    /// Generates the picture at phase t between a and b into `output`
    /// (rgba8, full resolution). Requires `encodeMotion(from: a, to: b)` first.
    public func encodeSynthesis(_ cb: MTLCommandBuffer, a: FrameSlot, b: FrameSlot, phase t: Double, output: MTLTexture) throws {
        try synth.encode(cb, a: a, b: b, t: Float(t), output: output, overlay: markGenerated)
    }

    public func makeOutputTexture(label: String = "output") throws -> MTLTexture {
        try ctx.makeTexture(.rgba8Unorm, geometry.width, geometry.height, label: label,
                            usage: [.shaderRead, .shaderWrite, .renderTarget])
    }

    // MARK: synchronous helpers (tests, benchmark, offline processing)

    public func ingestSync(_ pb: CVPixelBuffer, slot: Int, frameID: UInt64) throws -> FrameSlot {
        guard let cb = ctx.processingQueue.makeCommandBuffer() else { throw GPUError.resource("cb") }
        try encodeIngest(cb, pixelBuffer: pb, into: slots[slot], frameID: frameID)
        cb.commit(); cb.waitUntilCompleted()
        if let e = cb.error { throw e }
        return slots[slot]
    }

    @discardableResult
    public func motionSync(from a: FrameSlot, to b: FrameSlot, previous: FrameSlot? = nil) throws -> MotionStats {
        guard let cb = ctx.processingQueue.makeCommandBuffer() else { throw GPUError.resource("cb") }
        try encodeMotion(cb, from: a, to: b, previous: previous)
        cb.commit(); cb.waitUntilCompleted()
        if let e = cb.error { throw e }
        return a.motionStats ?? MotionStats(inconsistentFraction: 1, meanWarpError: 1, gpuSeconds: 0)
    }

    /// Returns GPU seconds spent.
    @discardableResult
    public func synthesizeSync(a: FrameSlot, b: FrameSlot, phase: Double, output: MTLTexture) throws -> Double {
        guard let cb = ctx.presentQueue.makeCommandBuffer() else { throw GPUError.resource("cb") }
        try encodeSynthesis(cb, a: a, b: b, phase: phase, output: output)
        cb.commit(); cb.waitUntilCompleted()
        if let e = cb.error { throw e }
        return cb.gpuEndTime - cb.gpuStartTime
    }

    public func differenceSync(_ a: FrameSlot, _ b: FrameSlot) throws -> PictureDifference {
        guard let cb = ctx.processingQueue.makeCommandBuffer() else { throw GPUError.resource("cb") }
        encodeDifference(cb, a, b)
        cb.commit(); cb.waitUntilCompleted()
        return a.difference
    }
}

// MARK: - Motion estimation

final class MotionEstimator: @unchecked Sendable {
    let ctx: MetalContext
    let geo: InterpolatorGeometry
    let pPatch, pDensify, pUpsample, pMedian, pFinalize: MTLComputePipelineState
    var dense: [[MTLTexture]] = []      // [direction][level]
    var initFlow: [[MTLTexture]] = []
    var patchBuf: [MTLBuffer] = []
    let medianTmp: [MTLTexture]
    let zero: MTLTexture

    init(ctx: MetalContext, geometry: InterpolatorGeometry) throws {
        self.ctx = ctx
        geo = geometry
        pPatch = try ctx.pipeline("dis_patch")
        pDensify = try ctx.pipeline("dis_densify")
        pUpsample = try ctx.pipeline("flow_upsample")
        pMedian = try ctx.pipeline("flow_median")
        pFinalize = try ctx.pipeline("flow_finalize")
        for d in 0..<2 {
            dense.append(try geometry.levelSizes.enumerated().map { l, s in try ctx.makeTexture(.rg32Float, s.0, s.1, label: "dense\(d).\(l)") })
            initFlow.append(try geometry.levelSizes.enumerated().map { l, s in try ctx.makeTexture(.rg32Float, s.0, s.1, label: "init\(d).\(l)") })
            let (w, h) = geometry.levelSizes[geometry.flowLevel]
            let n = MotionEstimator.patchGrid(w, h, geometry.quality.stride)
            guard let b = ctx.device.makeBuffer(length: max(16, n.0 * n.1 * 16), options: .storageModePrivate) else { throw GPUError.resource("patches") }
            patchBuf.append(b)
        }
        let (fw, fh) = geometry.flowSize
        medianTmp = try (0..<2).map { try ctx.makeTexture(.rg32Float, fw, fh, label: "median\($0)") }
        zero = try ctx.makeTexture(.rg32Float, 1, 1, label: "zero")
    }

    static func patchGrid(_ w: Int, _ h: Int, _ stride: Int) -> (Int, Int) {
        (max(1, (w - 8 + stride - 1) / stride + 1), max(1, (h - 8 + stride - 1) / stride + 1))
    }

    struct PatchParams {
        var w: UInt32, h: UInt32, patchesX: UInt32, patchesY: UInt32
        var stride: UInt32, iterations: UInt32, hasInit: UInt32, hasTemporal: UInt32
        var temporalCoordScale: SIMD2<Float>, temporalValueScale: SIMD2<Float>
        var searchRadius: Int32, temporalSign: Float
        var pad0: UInt32 = 0, pad1: UInt32 = 0
    }

    func encode(_ cb: MTLCommandBuffer, a: FrameSlot, b: FrameSlot, temporal: MTLTexture?) throws {
        guard let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("encoder") }
        enc.label = "motion"
        let fine = geo.flowLevel, coarse = max(geo.coarsestLevel, fine)
        let pstride = geo.quality.stride
        for dir in 0..<2 {
            let src = dir == 0 ? a : b, dst = dir == 0 ? b : a
            for level in stride(from: coarse, through: fine, by: -1) {
                let (w, h) = geo.levelSizes[level]
                let hasInit = level < coarse
                if hasInit {
                    enc.setTexture(dense[dir][level + 1], index: 0)
                    enc.setTexture(initFlow[dir][level], index: 1)
                    enc.dispatch2D(pUpsample, w, h)
                }
                let grid = MotionEstimator.patchGrid(w, h, pstride)
                let tex = temporal
                var p = PatchParams(
                    w: UInt32(w), h: UInt32(h), patchesX: UInt32(grid.0), patchesY: UInt32(grid.1),
                    stride: UInt32(pstride), iterations: UInt32(geo.quality.iterations),
                    hasInit: hasInit ? 1 : 0, hasTemporal: tex != nil ? 1 : 0,
                    temporalCoordScale: SIMD2(Float(a.motionFwd.width) / Float(w), Float(a.motionFwd.height) / Float(h)),
                    temporalValueScale: SIMD2(Float(w) / Float(a.motionFwd.width), Float(h) / Float(a.motionFwd.height)),
                    searchRadius: level == coarse ? 3 : 0, temporalSign: dir == 0 ? 1 : -1)
                enc.setTexture(src.pyramid[level], index: 0)
                enc.setTexture(dst.pyramid[level], index: 1)
                enc.setTexture(hasInit ? initFlow[dir][level] : zero, index: 2)
                enc.setTexture(tex ?? zero, index: 3)
                enc.setBuffer(patchBuf[dir], offset: 0, index: 0)
                enc.setBytes(&p, length: MemoryLayout<PatchParams>.stride, index: 1)
                enc.dispatch1D(pPatch, grid.0 * grid.1 * 32)
                enc.setTexture(src.pyramid[level], index: 0)
                enc.setTexture(dst.pyramid[level], index: 1)
                enc.setTexture(dense[dir][level], index: 2)
                enc.dispatch2D(pDensify, w, h)
            }
        }
        var fAB = dense[0][fine], fBA = dense[1][fine]
        if geo.quality.median {
            let (fw, fh) = geo.flowSize
            for dir in 0..<2 {
                enc.setTexture(dense[dir][fine], index: 0)
                enc.setTexture(medianTmp[dir], index: 1)
                enc.dispatch2D(pMedian, fw, fh)
            }
            fAB = medianTmp[0]; fBA = medianTmp[1]
        }
        let s = a.statsBuffer.contents().assumingMemoryBound(to: UInt32.self)
        s[0] = 0; s[1] = 0; s[2] = 0
        var inconsistentPx: Float = 1.5
        enc.setTexture(fAB, index: 0)
        enc.setTexture(fBA, index: 1)
        enc.setTexture(a.pyramid[fine], index: 2)
        enc.setTexture(b.pyramid[fine], index: 3)
        enc.setTexture(a.motionFwd, index: 4)
        enc.setTexture(a.motionBwd, index: 5)
        enc.setBuffer(a.statsBuffer, offset: 0, index: 0)
        enc.setBytes(&inconsistentPx, length: 4, index: 1)
        enc.dispatch2D(pFinalize, a.motionFwd.width, a.motionFwd.height)
        enc.endEncoding()
    }

    static func readStats(_ buf: MTLBuffer) -> MotionStats {
        let s = buf.contents().assumingMemoryBound(to: UInt32.self)
        let n = max(1, Double(s[2]))
        return MotionStats(inconsistentFraction: Double(s[0]) / n, meanWarpError: Double(s[1]) / 4096 / n, gpuSeconds: 0)
    }
}

// MARK: - Synthesis

final class Synthesizer: @unchecked Sendable {
    let geo: InterpolatorGeometry
    let pClear, pSplat, pResolve, pFill, pComposite: MTLComputePipelineState
    let claims: [MTLBuffer]
    let mid: [MTLTexture]      // resolved A, B
    let filled: [MTLTexture]   // hole-filled A, B
    let indexBits: UInt32

    struct SynthParams {
        var fw: UInt32, fh: UInt32, indexBits: UInt32, pad0: UInt32 = 0
        var t: Float, consSigma: Float, scale: Float, overlay: UInt32
    }

    init(ctx: MetalContext, geometry: InterpolatorGeometry) throws {
        geo = geometry
        pClear = try ctx.pipeline("claims_clear")
        pSplat = try ctx.pipeline("splat")
        pResolve = try ctx.pipeline("resolve")
        pFill = try ctx.pipeline("fill_holes")
        pComposite = try ctx.pipeline("composite")
        let (fw, fh) = geometry.flowSize
        let n = fw * fh
        claims = try (0..<2).map { _ in
            guard let b = ctx.device.makeBuffer(length: n * 4, options: .storageModePrivate) else { throw GPUError.resource("claims") }
            return b
        }
        mid = try (0..<2).map { try ctx.makeTexture(.rgba16Float, fw, fh, label: "mid\($0)") }
        filled = try (0..<2).map { try ctx.makeTexture(.rgba16Float, fw, fh, label: "filled\($0)") }
        indexBits = UInt32(max(16, Int(ceil(log2(Double(n + 2))))))
    }

    func encode(_ cb: MTLCommandBuffer, a: FrameSlot, b: FrameSlot, t: Float, output: MTLTexture, overlay: Bool) throws {
        guard let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("encoder") }
        enc.label = "synthesis"
        let (fw, fh) = geo.flowSize
        var n = UInt32(fw * fh)
        let scale = Float(geo.width) / Float(fw)
        func params(_ side: Int) -> SynthParams {
            SynthParams(fw: UInt32(fw), fh: UInt32(fh), indexBits: indexBits,
                        t: side == 0 ? t : 1 - t, consSigma: 1.0, scale: scale, overlay: overlay ? 1 : 0)
        }
        let flows = [a.motionFwd, a.motionBwd]
        let lum = [a.pyramid[geo.flowLevel], b.pyramid[geo.flowLevel]]
        for side in 0..<2 {
            enc.setBuffer(claims[side], offset: 0, index: 0)
            enc.setBytes(&n, length: 4, index: 1)
            enc.dispatch1D(pClear, Int(n))
        }
        for side in 0..<2 {
            var p = params(side)
            enc.setTexture(flows[side], index: 0)
            enc.setBuffer(claims[side], offset: 0, index: 0)
            enc.setBytes(&p, length: MemoryLayout<SynthParams>.stride, index: 1)
            enc.dispatch2D(pSplat, fw, fh)
        }
        for side in 0..<2 {
            var p = params(side)
            enc.setBuffer(claims[side], offset: 0, index: 0)
            enc.setTexture(flows[side], index: 0)
            enc.setTexture(mid[side], index: 1)
            enc.setBytes(&p, length: MemoryLayout<SynthParams>.stride, index: 1)
            enc.dispatch2D(pResolve, fw, fh)
        }
        for side in 0..<2 {
            var p = params(side)
            enc.setTexture(mid[side], index: 0)
            enc.setTexture(mid[1 - side], index: 1)
            enc.setTexture(lum[side], index: 2)
            enc.setTexture(lum[1 - side], index: 3)
            enc.setTexture(filled[side], index: 4)
            enc.setBytes(&p, length: MemoryLayout<SynthParams>.stride, index: 1)
            enc.dispatch2D(pFill, fw, fh)
        }
        var p = params(0)
        enc.setTexture(a.rgba, index: 0)
        enc.setTexture(b.rgba, index: 1)
        enc.setTexture(filled[0], index: 2)
        enc.setTexture(filled[1], index: 3)
        enc.setTexture(output, index: 4)
        enc.setBytes(&p, length: MemoryLayout<SynthParams>.stride, index: 1)
        enc.dispatch2D(pComposite, output.width, output.height)
        enc.endEncoding()
    }
}
