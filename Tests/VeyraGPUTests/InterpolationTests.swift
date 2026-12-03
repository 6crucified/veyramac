// SPDX-License-Identifier: GPL-3.0-only
import CoreVideo
import Foundation
import Metal
import Testing
import VeyraCore
import VeyraInput
import VeyraEngine
@testable import VeyraGPU

private func context() throws -> MetalContext { try MetalContext.shared.get() }

/// Median of the x/y components of a flow field (inner region only).
private func medianFlow(_ f: [Float], w: Int, h: Int, comps: Int, region: (Int, Int, Int, Int)) -> (Float, Float) {
    var xs: [Float] = [], ys: [Float] = []
    for y in region.1..<region.3 { for x in region.0..<region.2 {
        let i = (y * w + x) * comps
        xs.append(f[i]); ys.append(f[i + 1])
    } }
    xs.sort(); ys.sort()
    return (xs[xs.count / 2], ys[ys.count / 2])
}

@Suite("GPU frame interpolation", .serialized)
struct InterpolationTests {
    let W = 960, H = 540

    @Test("Global translation is recovered to sub-pixel accuracy")
    func translation() throws {
        let ctx = try context()
        let scene = SyntheticScene(width: W, height: H, cameraStep: (20, -8), objectStep: (0, 0), objectSize: 0)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 3)
        let a = try interp.ingestSync(scene.render(at: 0)!, slot: 0, frameID: 1)
        let b = try interp.ingestSync(scene.render(at: 1)!, slot: 1, frameID: 2)
        let stats = try interp.motionSync(from: a, to: b)
        let (fw, fh) = interp.geometry.flowSize
        let fwd = try ctx.readbackFloats(a.motionFwd)
        let bwd = try ctx.readbackFloats(a.motionBwd)
        let region = (fw / 8, fh / 8, fw * 7 / 8, fh * 7 / 8)
        let (fx, fy) = medianFlow(fwd, w: fw, h: fh, comps: 4, region: region)
        let (bx, by) = medianFlow(bwd, w: fw, h: fh, comps: 4, region: region)
        // Camera moves +20,-8 px (full res) => content moves -20,+8; flow at half res = -10,+4.
        #expect(abs(fx - -10) < 0.25 && abs(fy - 4) < 0.25, "forward flow \(fx),\(fy)")
        #expect(abs(bx - 10) < 0.25 && abs(by - -4) < 0.25, "backward flow \(bx),\(by)")
        #expect(stats.inconsistentFraction < 0.05, "inconsistent \(stats.inconsistentFraction)")
        #expect(!stats.isDiscontinuity)
    }

    @Test("Large camera pan (64 px/frame) is tracked", arguments: [QualityMode.performance, .balanced, .quality])
    func largeMotion(quality: QualityMode) throws {
        let ctx = try context()
        let scene = SyntheticScene(width: W, height: H, cameraStep: (64, 18), objectStep: (0, 0), objectSize: 0)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: quality, slotCount: 3)
        let a = try interp.ingestSync(scene.render(at: 0)!, slot: 0, frameID: 1)
        let b = try interp.ingestSync(scene.render(at: 1)!, slot: 1, frameID: 2)
        try interp.motionSync(from: a, to: b)
        let (fw, fh) = interp.geometry.flowSize
        let s = Float(fw) / Float(W)
        let (fx, fy) = medianFlow(try ctx.readbackFloats(a.motionFwd), w: fw, h: fh, comps: 4,
                                  region: (fw / 8, fh / 8, fw * 7 / 8, fh * 7 / 8))
        #expect(abs(fx - -64 * s) < 0.5 && abs(fy - -18 * s) < 0.5, "\(quality): flow \(fx),\(fy)")
    }

    @Test("Interpolated midpoint beats duplication and blending against ground truth",
          arguments: [QualityMode.performance, .balanced, .quality])
    func midpointQuality(quality: QualityMode) throws {
        let ctx = try context()
        let scene = SyntheticScene(width: W, height: H, cameraStep: (16, -6), objectStep: (-24, 10), objectSize: 160)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: quality, slotCount: 3)
        let pa = scene.render(at: 0)!, pb = scene.render(at: 1)!, truth = pixelBytesBGRA(scene.render(at: 0.5)!)
        let a = try interp.ingestSync(pa, slot: 0, frameID: 1)
        let b = try interp.ingestSync(pb, slot: 1, frameID: 2)
        try interp.motionSync(from: a, to: b)
        let out = try interp.makeOutputTexture()
        try interp.synthesizeSync(a: a, b: b, phase: 0.5, output: out)
        let gen = try ctx.readbackBGRA(out)
        let bytesA = pixelBytesBGRA(pa), bytesB = pixelBytesBGRA(pb)
        let blend = zip(bytesA, bytesB).map { UInt8((Int($0) + Int($1) + 1) / 2) }
        let pGen = psnrBGRA(gen, truth, width: W, height: H)
        let pDup = psnrBGRA(bytesA, truth, width: W, height: H)
        let pBlend = psnrBGRA(blend, truth, width: W, height: H)
        print("[\(quality.rawValue)] PSNR generated \(String(format: "%.2f", pGen)) dB, duplicate \(String(format: "%.2f", pDup)) dB, blend \(String(format: "%.2f", pBlend)) dB")
        #expect(pGen > pDup + 6, "generated \(pGen) vs duplicate \(pDup)")
        #expect(pGen > pBlend + 6, "generated \(pGen) vs blend \(pBlend)")
        #expect(pGen > 27)
    }

    @Test("Quarter phases for 30 -> 120 are also correct")
    func quarterPhase() throws {
        let ctx = try context()
        let scene = SyntheticScene(width: W, height: H, cameraStep: (16, 8), objectStep: (-24, 12), objectSize: 160)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 3)
        let a = try interp.ingestSync(scene.render(at: 0)!, slot: 0, frameID: 1)
        let b = try interp.ingestSync(scene.render(at: 1)!, slot: 1, frameID: 2)
        try interp.motionSync(from: a, to: b)
        let out = try interp.makeOutputTexture()
        try interp.synthesizeSync(a: a, b: b, phase: 0.25, output: out)
        let p = psnrBGRA(try ctx.readbackBGRA(out), pixelBytesBGRA(scene.render(at: 0.25)!), width: W, height: H)
        let pDup = psnrBGRA(pixelBytesBGRA(scene.render(at: 0)!), pixelBytesBGRA(scene.render(at: 0.25)!), width: W, height: H)
        print("phase 0.25 PSNR \(p) (duplicate \(pDup))")
        #expect(p > pDup + 5)
    }

    @Test("Repeated pictures are detected, new pictures are not")
    func repeatDetection() throws {
        let ctx = try context()
        let scene = SyntheticScene(width: W, height: H, cameraStep: (2, 0), objectStep: (0, 0), objectSize: 0)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 3)
        let a = try interp.ingestSync(scene.render(at: 0)!, slot: 0, frameID: 1)
        let a2 = try interp.ingestSync(scene.render(at: 0)!, slot: 1, frameID: 2)
        let b = try interp.ingestSync(scene.render(at: 1)!, slot: 2, frameID: 3)
        let same = try interp.differenceSync(a, a2)
        let diff = try interp.differenceSync(a, b)
        let t = RepeatThresholds()
        #expect(same.meanAbsDiff <= t.meanAbsDiff && same.changedFraction <= t.changedFraction, "\(same)")
        #expect(diff.meanAbsDiff > t.meanAbsDiff || diff.changedFraction > t.changedFraction, "\(diff)")
    }

    @Test("Scene cuts are flagged as discontinuities")
    func sceneCut() throws {
        let ctx = try context()
        let s1 = SyntheticScene(width: W, height: H, seed: 1)
        let s2 = SyntheticScene(width: W, height: H, seed: 99)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 3)
        let a = try interp.ingestSync(s1.render(at: 0)!, slot: 0, frameID: 1)
        let b = try interp.ingestSync(s2.render(at: 0)!, slot: 1, frameID: 2)
        let stats = try interp.motionSync(from: a, to: b)
        #expect(stats.isDiscontinuity, "\(stats)")
    }

    @Test("NV12 video-range ingest matches BGRA ingest")
    func nv12Ingest() throws {
        let ctx = try context()
        let scene = SyntheticScene(width: W, height: H)
        let bgra = scene.render(at: 0)!
        let nv12 = try convertToNV12(bgra)
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .balanced, slotCount: 2)
        let a = try interp.ingestSync(bgra, slot: 0, frameID: 1)
        let ra = try ctx.readbackBGRA(a.rgba)
        let b = try interp.ingestSync(nv12, slot: 1, frameID: 2)
        let rb = try ctx.readbackBGRA(b.rgba)
        let p = psnrBGRA(ra, rb, width: W, height: H)
        #expect(p > 27, "NV12 vs BGRA PSNR \(p)")   // 4:2:0 chroma on saturated synthetic edges bounds this (~30 dB); a wrong matrix gives ~20 dB
    }
}

/// BGRA -> NV12 (BT.709 video range) via VideoToolbox's pixel transfer.
import VideoToolbox
func convertToNV12(_ src: CVPixelBuffer) throws -> CVPixelBuffer {
    var session: VTPixelTransferSession?
    VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &session)
    guard let session else { throw GPUError.resource("transfer session") }
    var out: CVPixelBuffer?
    let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary]
    CVPixelBufferCreate(nil, CVPixelBufferGetWidth(src), CVPixelBufferGetHeight(src),
                        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, attrs as CFDictionary, &out)
    guard let out else { throw GPUError.resource("nv12") }
    CVBufferSetAttachment(out, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
    VTSessionSetProperty(session, key: kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
    let st = VTPixelTransferSessionTransferImage(session, from: src, to: out)
    guard st == noErr else { throw GPUError.resource("transfer \(st)") }
    return out
}

@Test("PSN account ID encoding and redirect parsing")
func psnAccountID() {
    // 8-byte little-endian base64, as chiaki-ng's to_bytes_little_endian + toBase64.
    #expect(PSNAccountLookup.accountID(fromUserID: 1) == "AQAAAAAAAAA=")
    #expect(PSNAccountLookup.accountID(fromUserID: 0x0102030405060708) == "CAcGBQQDAgE=")
    let url = URL(string: "https://remoteplay.dl.playstation.net/remoteplay/redirect?code=abc123&cid=x")!
    #expect(PSNAccountLookup.code(fromRedirect: url) == "abc123")
    #expect(PSNAccountLookup.code(fromRedirect: URL(string: "https://example.com/?code=1")!) == nil)
}

@Test("Annex-B NAL parsing and keyframe detection")
func nalParsing() {
    // HEVC: VPS(32) SPS(33) PPS(34) IDR_W_RADL(19) ; then a TRAIL_R(1) P-frame
    let idr: [UInt8] = [0,0,0,1, 0x40,0x01,0xAA, 0,0,0,1, 0x42,0x01,0xBB, 0,0,1, 0x44,0x01,0xCC, 0,0,0,1, 0x26,0x01,0xDD,0xEE]
    let p: [UInt8] = [0,0,0,1, 0x02,0x01,0x11,0x22]
    idr.withUnsafeBufferPointer { b in
        #expect(H26xDecoder.nalUnits(b).count == 4)
        #expect(H26xDecoder.isKeyframe(b, codec: .hevc))
    }
    p.withUnsafeBufferPointer { #expect(!H26xDecoder.isKeyframe($0, codec: .hevc)) }
    let h264idr: [UInt8] = [0,0,0,1, 0x67,0x42, 0,0,0,1, 0x68,0xCE, 0,0,0,1, 0x65,0x88]
    h264idr.withUnsafeBufferPointer { #expect(H26xDecoder.isKeyframe($0, codec: .h264)) }
}

@Suite("Performance test", .serialized)
struct PerformanceTestTests {
    @Test("Short run completes with a measurement for every quality mode")
    func shortRun() throws {
        var o = PerformanceTest.Options()
        o.warmupSeconds = 0.2
        o.sweepSecondsPerMode = 0.4
        o.sustainSeconds = 1.2
        let r = try PerformanceTest(options: o).run { _ in }
        let expected = QualityMode.allCases.reversed().map(\.rawValue) + (PerformanceTest.appleAIAvailable ? [PerformanceTestReport.appleAILabel] : [])
        #expect(r.sweep.map(\.quality) == expected)
        #expect(r.sweep.allSatisfy { $0.pairs > 0 && $0.pairMsP95 > 0 })
        #expect((r.sustained?.pairs ?? 0) > 0)
        #expect(r.verdict.expectedPairMs.isFinite)
    }

    @Test("Cancel stops the run")
    func cancel() throws {
        var o = PerformanceTest.Options()
        o.sustainSeconds = 30
        let t = try PerformanceTest(options: o)
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.5) { t.cancel() }
        let start = Date()
        #expect(throws: PerformanceTest.TestError.self) { try t.run { _ in } }
        #expect(Date().timeIntervalSince(start) < 5)
    }
}
