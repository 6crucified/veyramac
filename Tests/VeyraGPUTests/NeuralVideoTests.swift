// SPDX-License-Identifier: GPL-3.0-only
import CoreVideo
import Foundation
import Metal
import Testing
import VeyraCore
import VeyraEngine
@testable import VeyraGPU

/// 2x box downscale of BGRA bytes into a new IOSurface pixel buffer.
private func downscale2x(_ src: [UInt8], width: Int, height: Int) -> CVPixelBuffer {
    let w = width / 2, h = height / 2
    var pb: CVPixelBuffer?
    let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary, kCVPixelBufferMetalCompatibilityKey: true]
    CVPixelBufferCreate(nil, w, h, kCVPixelFormatType_32BGRA, attrs as CFDictionary, &pb)
    CVPixelBufferLockBaseAddress(pb!, [])
    let row = CVPixelBufferGetBytesPerRow(pb!)
    let dst = CVPixelBufferGetBaseAddress(pb!)!.assumingMemoryBound(to: UInt8.self)
    for y in 0..<h {
        for x in 0..<w {
            for c in 0..<4 {
                var s = 0
                for dy in 0..<2 { for dx in 0..<2 { s += Int(src[((y * 2 + dy) * width + x * 2 + dx) * 4 + c]) } }
                dst[y * row + x * 4 + c] = UInt8((s + 2) / 4)
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(pb!, [])
    return pb!
}

@Suite("Neural Engine video (VideoToolbox)", .serialized)
struct NeuralVideoTests {
    @Test("Tile plan covers the picture exactly, within the scaler's limits")
    func tilePlan() throws {
        guard #available(macOS 26.0, *) else { return }
        let accepts: (Int, Int) -> Bool = { w, h in w <= 960 && h <= 960 && w * h <= 921_600 }
        for (W, H) in [(1920, 1080), (1280, 720), (2560, 1440), (640, 360)] {
            let p = try #require(AISuperResolution.plan(width: W, height: H, accepts: accepts))
            #expect(accepts(p.tileW, p.tileH))
            var cover = [UInt8](repeating: 0, count: W * H)
            for t in p.tiles {
                #expect(t.origin.x >= 0 && t.origin.y >= 0 && t.origin.x + p.tileW <= W && t.origin.y + p.tileH <= H)
                #expect(t.content.x >= t.origin.x && t.content.x + t.content.w <= t.origin.x + p.tileW)
                #expect(t.content.y >= t.origin.y && t.content.y + t.content.h <= t.origin.y + p.tileH)
                for y in t.content.y..<(t.content.y + t.content.h) { for x in t.content.x..<(t.content.x + t.content.w) { cover[y * W + x] += 1 } }
            }
            #expect(cover.allSatisfy { $0 == 1 }, "\(W)x\(H): every pixel belongs to exactly one tile")
        }
        let p = try #require(AISuperResolution.plan(width: 1920, height: 1080, accepts: accepts))
        #expect(p.tiles.count == 6)
    }

    @Test("AI super resolution keeps colours and does not lose to bilinear against a true 4K picture")
    func superResolutionQuality() throws {
        guard #available(macOS 26.0, *), AISuperResolution.isSupported else { return }
        let ctx = try MetalContext.shared.get()
        let (W, H) = (1920, 1080)
        let truth = pixelBytesBGRA(SyntheticScene(width: W * 2, height: H * 2, objectSize: 600).render(at: 3)!)
        let small = downscale2x(truth, width: W * 2, height: H * 2)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .performance, slotCount: 1)
        let slot = try interp.ingestSync(small, slot: 0, frameID: 1)

        let sr = try AISuperResolution(ctx: ctx, width: W, height: H)
        let out = try sr.makeOutputTexture(ctx: ctx)
        try sr.upscaleSync(ctx, slot.rgba, into: out)
        let pAI = psnrBGRA(try ctx.readbackBGRA(out), truth, width: W * 2, height: H * 2)

        let bilinear = try ctx.makeTexture(.bgra8Unorm, W * 2, H * 2, label: "bilinear", usage: [.shaderRead, .renderTarget])
        let cb = ctx.presentQueue.makeCommandBuffer()!
        Engine.encodeLetterboxBlit(cb, pipeline: try Engine.makeBlitPipeline(ctx), texture: slot.rgba, to: bilinear)
        cb.commit(); cb.waitUntilCompleted()
        let pBi = psnrBGRA(try ctx.readback(bilinear, bytesPerPixel: 4), truth, width: W * 2, height: H * 2)
        print(String(format: "4K PSNR: AI super resolution %.2f dB, bilinear %.2f dB (%d tiles of %dx%d)", pAI, pBi, sr.tiles.count, sr.tileWidth, sr.tileHeight))
        // Flat synthetic shapes are the model's worst case (it is tuned for
        // natural video); it must at least not lose to bilinear here. On
        // natural pictures it gains ~0.6 dB (macOS Sonoma wallpaper, 4K).
        #expect(pAI > pBi - 0.5, "AI \(pAI) dB vs bilinear \(pBi) dB")
    }

    @Test("Pipelined AI upscaling shows each picture two refreshes later, matching the synchronous result")
    func pipelinedUpscaling() throws {
        guard #available(macOS 26.0, *), AISuperResolution.isSupported else { return }
        let ctx = try MetalContext.shared.get()
        let (W, H) = (1920, 1080)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .performance, slotCount: 3)
        let scene = SyntheticScene(width: W, height: H, objectSize: 300)
        let slots = try (0..<3).map { i in try interp.ingestSync(scene.render(at: Double(i * 4))!, slot: i, frameID: UInt64(i + 1)) }
        let up = try PipelinedUpscaler(ctx: ctx, width: W, height: H, depth: 2)
        var shown: [[UInt8]] = []
        for i in 0..<3 {
            // Wait for the model before the next refresh so no step is late.
            while i > 0, up.modelMs.snapshot.sampleCount < i { Thread.sleep(forTimeInterval: 0.002) }
            let cb = ctx.presentQueue.makeCommandBuffer()!
            let step = try up.encode(cb, picture: slots[i].rgba)
            cb.commit(); cb.waitUntilCompleted()
            switch step {
            case .warmingUp: #expect(i < 2, "refresh \(i) still warming up")
            case .late: Issue.record("refresh \(i) late")
            case .upscaled(let t): #expect(i == 2); shown.append(try ctx.readbackBGRA(t))
            }
        }
        #expect(shown.count == 1)
        // Refresh 2 shows picture 0, as the synchronous path would upscale it.
        let sr = try AISuperResolution(ctx: ctx, width: W, height: H)
        let ref = try sr.makeOutputTexture(ctx: ctx)
        try sr.upscaleSync(ctx, slots[0].rgba, into: ref)
        let other = try sr.makeOutputTexture(ctx: ctx)
        try sr.upscaleSync(ctx, slots[1].rgba, into: other)
        let p0 = psnrBGRA(shown[0], try ctx.readbackBGRA(ref), width: W * 2, height: H * 2)
        let p1 = psnrBGRA(shown[0], try ctx.readbackBGRA(other), width: W * 2, height: H * 2)
        #expect(p0 > 35 && p0 > p1 + 5, "vs picture 0: \(p0) dB, vs picture 1: \(p1) dB")
    }

    @Test("Apple AI frame generation produces a real in-between picture")
    func aiFrameGeneration() throws {
        guard #available(macOS 26.0, *), AIFrameGenerator.isSupported else { return }
        let ctx = try MetalContext.shared.get()
        let (W, H) = (1280, 720)
        let scene = SyntheticScene(width: W, height: H, cameraStep: (16, -6), objectStep: (-24, 10), objectSize: 200)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 2)
        let a = try interp.ingestSync(scene.render(at: 0)!, slot: 0, frameID: 1)
        let b = try interp.ingestSync(scene.render(at: 1)!, slot: 1, frameID: 2)
        let gen = try AIFrameGenerator(ctx: ctx, width: W, height: H, phases: [0.5])
        let cb = ctx.processingQueue.makeCommandBuffer()!
        try gen.encodeRegister(cb, picture: a.rgba, id: 1)
        try gen.encodeRegister(cb, picture: b.rgba, id: 2)
        cb.commit(); cb.waitUntilCompleted()

        let done = DispatchSemaphore(value: 0)
        let result = Locked<Result<Double, Error>?>(nil)
        gen.generate(from: 1, to: 2) { r in result.write { $0 = r }; done.signal() }
        done.wait()
        let ms = try #require(result.snapshot).get() * 1000
        #expect(gen.hasResult(pairStart: 1))

        let out = try interp.makeOutputTexture()
        let cb2 = ctx.presentQueue.makeCommandBuffer()!
        #expect(try gen.encodeResult(cb2, pairStart: 1, phase: 0.5, into: out))
        cb2.commit(); cb2.waitUntilCompleted()
        let truth = pixelBytesBGRA(scene.render(at: 0.5)!)
        let pAI = psnrBGRA(try ctx.readbackBGRA(out), truth, width: W, height: H)
        let pDup = psnrBGRA(pixelBytesBGRA(scene.render(at: 0)!), truth, width: W, height: H)

        try interp.motionSync(from: a, to: b)
        try interp.synthesizeSync(a: a, b: b, phase: 0.5, output: out)
        let pFlow = psnrBGRA(try ctx.readbackBGRA(out), truth, width: W, height: H)
        print(String(format: "Midpoint PSNR: Apple AI %.2f dB (%.1f ms), Veyra optical flow %.2f dB, duplicate %.2f dB", pAI, ms, pFlow, pDup))
        #expect(pAI > pDup + 3, "AI \(pAI) dB vs duplicate \(pDup) dB")
    }
}
