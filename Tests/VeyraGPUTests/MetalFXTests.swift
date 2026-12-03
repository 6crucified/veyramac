// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import Metal
import Testing
import VeyraCore
@testable import VeyraGPU

@Suite("MetalFX frame interpolation (experimental)", .serialized)
struct MetalFXTests {
    @Test("Compatibility is reported")
    func compatibility() throws {
        let ctx = try MetalContext.shared.get()
        guard #available(macOS 26.0, *) else { return }
        let c = MetalFXFrameGenerator.compatibility(device: ctx.device)
        print("MetalFX: \(c.reason)")
    }

    /// MetalFX fed with DIS motion and flat depth vs. Veyra's own synthesis,
    /// both against the exact midpoint. Steady motion over several pairs so
    /// MetalFX can use its history.
    @Test("MetalFX midpoint beats duplicating a picture", arguments: [(960, 540), (1920, 1080)])
    func midpoint(size: (Int, Int)) throws {
        let (W, H) = size
        let ctx = try MetalContext.shared.get()
        guard #available(macOS 26.0, *), MetalFXFrameGenerator.compatibility(device: ctx.device).supported else { return }
        let scene = SyntheticScene(width: W, height: H, cameraStep: (16, -6), objectStep: (-24, 10), objectSize: 160)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 3)
        let fx = try MetalFXFrameGenerator(ctx: ctx, width: W, height: H)
        let flowOut = try interp.makeOutputTexture()
        var a = try interp.ingestSync(scene.render(at: 0)!, slot: 0, frameID: 1)
        var results: [(fx: Double, flow: Double, dup: Double, ms: Double, warm: Bool)] = []
        for n in 1...6 {
            let b = try interp.ingestSync(scene.render(at: Double(n))!, slot: n % 3, frameID: UInt64(n + 1))
            try interp.motionSync(from: a, to: b)
            let cb = ctx.presentQueue.makeCommandBuffer()!
            let (out, warm) = try fx.encodeMidpoint(cb, a: a, b: b, deltaTime: 1.0 / 30)
            cb.commit(); cb.waitUntilCompleted()
            if let e = cb.error { throw e }
            try interp.synthesizeSync(a: a, b: b, phase: 0.5, output: flowOut)
            let truth = pixelBytesBGRA(scene.render(at: Double(n) - 0.5)!)
            let pFx = psnrBGRA(try ctx.readbackBGRA(out), truth, width: W, height: H)
            let pFlow = psnrBGRA(try ctx.readbackBGRA(flowOut), truth, width: W, height: H)
            let pDup = psnrBGRA(pixelBytesBGRA(scene.render(at: Double(n) - 1)!), truth, width: W, height: H)
            results.append((pFx, pFlow, pDup, (cb.gpuEndTime - cb.gpuStartTime) * 1000, warm))
            a = b
        }
        for (i, r) in results.enumerated() {
            print(String(format: "[MetalFX %dx%d pair %d] PSNR metalfx %.2f dB, veyra flow %.2f dB, duplicate %.2f dB, gpu %.2f ms%@",
                         W, H, i, r.fx, r.flow, r.dup, r.ms, r.warm ? "" : " (warming up)"))
        }
        // Pictures flagged warm must be real interpolations, never the warm-up copy.
        for r in results where r.warm {
            #expect(r.fx > r.dup + 6, "MetalFX \(r.fx) vs duplicate \(r.dup)")
            #expect(r.fx > 30)
        }
        #expect(results.last!.warm)
    }
}
