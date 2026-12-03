// SPDX-License-Identifier: GPL-3.0-only
// VeyraFrameGen (experimental): Apple's MetalFX frame interpolator
// (`MTLFXFrameInterpolator`, macOS 26+) driven from video instead of a game.
//
// MetalFX expects what a game renderer has: colour, depth, per-pixel motion
// vectors and camera parameters. Prerecorded video has only colour, so:
//   - motion vectors come from Veyra's DIS optical flow (B -> A, the
//     `motionBwd` field of the pair's first slot), upsampled to full
//     resolution by the `mfx_motion` kernel;
//   - depth is a constant plane (no parallax information is available);
//   - camera parameters are plausible defaults (they only matter for the
//     model's depth-based reasoning, which a flat depth makes moot).
// MetalFX has no phase input: it always produces the picture halfway between
// the previous and the current colour. That is exactly 30 -> 60; other ratios
// (30 -> 120) fall back to Veyra's own synthesis for the other phases.
import Foundation
import Metal
import MetalFX
import VeyraCore

@available(macOS 26.0, *)
public final class MetalFXFrameGenerator: @unchecked Sendable {
    public let width: Int
    public let height: Int
    private let ctx: MetalContext
    private let fx: any MTLFXFrameInterpolator
    private let pMotion: MTLComputePipelineState
    private let prevColor, curColor, motion, depth: MTLTexture
    private var outputs: [MTLTexture]
    private var outputIndex = 0
    /// Pair whose midpoint the newest output holds (cached: a 30 -> 60 pair is shown once, but planner retries reuse it).
    private var cached: (a: UInt64, b: UInt64, texture: MTLTexture)?
    /// Pair end shown last: when the next pair starts there, MetalFX may keep its history.
    private var lastPairEnd: UInt64?
    private var depthCleared = false
    /// Consecutive pairs encoded without a history reset. MetalFX returns a
    /// plain copy of the previous picture until it has two pairs of history
    /// (measured: pairs 0 and 1 after a reset match "duplicate" exactly).
    private var history = 0
    public static let warmUpPairs = 2

    /// MetalFX frame interpolation on this GPU and OS, or why not.
    public static func compatibility(device: MTLDevice) -> (supported: Bool, reason: String) {
        if !MTLFXFrameInterpolatorDescriptor.supportsDevice(device) {
            return (false, "\(device.name) does not support MetalFX frame interpolation")
        }
        return (true, "MetalFX frame interpolation supported on \(device.name)")
    }

    public init(ctx: MetalContext, width: Int, height: Int) throws {
        let c = MetalFXFrameGenerator.compatibility(device: ctx.device)
        guard c.supported else { throw GPUError.unsupportedFormat(c.reason) }
        self.ctx = ctx
        self.width = width
        self.height = height
        let d = MTLFXFrameInterpolatorDescriptor()
        d.colorTextureFormat = .rgba8Unorm
        d.outputTextureFormat = .rgba8Unorm
        d.depthTextureFormat = .depth32Float
        d.motionTextureFormat = .rg16Float
        d.inputWidth = width
        d.inputHeight = height
        d.outputWidth = width
        d.outputHeight = height
        guard let fx = d.makeFrameInterpolator(device: ctx.device) else {
            throw GPUError.resource("MetalFX frame interpolator \(width)x\(height)")
        }
        self.fx = fx
        pMotion = try ctx.pipeline("mfx_motion")
        prevColor = try ctx.makeTexture(.rgba8Unorm, width, height, label: "mfx.prev", usage: fx.colorTextureUsage.union(.shaderRead))
        curColor = try ctx.makeTexture(.rgba8Unorm, width, height, label: "mfx.cur", usage: fx.colorTextureUsage.union(.shaderRead))
        motion = try ctx.makeTexture(.rg16Float, width, height, label: "mfx.motion", usage: fx.motionTextureUsage.union(.shaderWrite))
        depth = try ctx.makeTexture(.depth32Float, width, height, label: "mfx.depth", usage: fx.depthTextureUsage.union(.renderTarget))
        outputs = try (0..<3).map {
            try ctx.makeTexture(.rgba8Unorm, width, height, label: "mfx.out\($0)",
                                usage: fx.outputTextureUsage.union([.shaderRead, .shaderWrite, .renderTarget]))
        }
        fx.motionVectorScaleX = 1
        fx.motionVectorScaleY = 1
        fx.nearPlane = 0.1
        fx.farPlane = 1000
        fx.fieldOfView = 60
        fx.aspectRatio = Float(width) / Float(height)
        fx.isDepthReversed = true
        fx.jitterOffsetX = 0
        fx.jitterOffsetY = 0
    }

    /// Encodes the midpoint between `a` and `b` (whose motion `a.motionBwd`
    /// must be ready). `deltaTime`: seconds between the two pictures.
    /// `warm` is false while MetalFX is still building history after a reset:
    /// the texture is then only a copy of `a`, and the caller should show its
    /// own synthesis instead (it must still call this to build the history).
    public func encodeMidpoint(_ cb: MTLCommandBuffer, a: FrameSlot, b: FrameSlot,
                               deltaTime: Double) throws -> (texture: MTLTexture, warm: Bool) {
        if let c = cached, c.a == a.frameID, c.b == b.frameID { return (c.texture, history > MetalFXFrameGenerator.warmUpPairs) }
        guard a.rgba.width == width, a.rgba.height == height else {
            throw GPUError.unsupportedFormat("MetalFX generator is \(width)x\(height), picture \(a.rgba.width)x\(a.rgba.height)")
        }
        if !depthCleared {
            // Constant depth: video carries no depth; a flat plane keeps MetalFX on pure 2D motion.
            let rp = MTLRenderPassDescriptor()
            rp.depthAttachment.texture = depth
            rp.depthAttachment.loadAction = .clear
            rp.depthAttachment.clearDepth = 0.5
            rp.depthAttachment.storeAction = .store
            cb.makeRenderCommandEncoder(descriptor: rp)?.endEncoding()
            depthCleared = true
        }
        guard let blit = cb.makeBlitCommandEncoder() else { throw GPUError.resource("blit encoder") }
        blit.label = "mfx.copy"
        blit.copy(from: a.rgba, to: prevColor)
        blit.copy(from: b.rgba, to: curColor)
        blit.endEncoding()
        guard let enc = cb.makeComputeCommandEncoder() else { throw GPUError.resource("encoder") }
        enc.label = "mfx.motion"
        enc.setTexture(a.motionBwd, index: 0)
        enc.setTexture(motion, index: 1)
        enc.dispatch2D(pMotion, width, height)
        enc.endEncoding()

        outputIndex = (outputIndex + 1) % outputs.count
        let out = outputs[outputIndex]
        fx.colorTexture = curColor
        fx.prevColorTexture = prevColor
        fx.motionTexture = motion
        fx.depthTexture = depth
        fx.outputTexture = out
        fx.deltaTime = Float(max(0.001, deltaTime))
        let reset = lastPairEnd != a.frameID
        history = reset ? 1 : history + 1
        fx.shouldResetHistory = reset
        fx.encode(commandBuffer: cb)
        lastPairEnd = b.frameID
        cached = (a.frameID, b.frameID, out)
        return (out, history > MetalFXFrameGenerator.warmUpPairs)
    }

    /// Forget history (seek, scene cut, new stream).
    public func reset() {
        cached = nil
        lastPairEnd = nil
        history = 0
    }
}
