// SPDX-License-Identifier: GPL-3.0-only
// pixel-bench: measurements and verification without a window.
//
//   pixel-bench gpu  [--size 1920x1080] [--frames 60]   per-stage GPU timing + PSNR vs ground truth
//   pixel-bench live [--seconds 10] [--display 60]      engine end-to-end with the test pattern, virtual vsync
//   pixel-bench live --file <movie> [--metalfx]         same, playing a video file (with its audio)
//   pixel-bench file <in> <out.mov> [--quality q] [--metalfx]  offline 2x frame-rate conversion of a video file
//   pixel-bench clip <out.mp4> [--seconds 10]           write a 1080p30 test clip (synthetic scene + 1 Hz beep)
//   pixel-bench devices                                 capture devices, PS5 discovery, Remote Play backend
//   pixel-bench sr                                      AI super resolution stage timing (1080p -> 4K)
//   pixel-bench test [--sustain 20] [--apple-ai] [--bilinear]  performance test: 30->60 fps with 4K output?
import AVFoundation
import Foundation
import Metal
import PixelCore
import PixelEngine
import PixelGPU
import PixelInput

setvbuf(stdout, nil, _IOLBF, 0)
var args = Array(CommandLine.arguments.dropFirst())
func option(_ name: String) -> String? {
    guard let i = args.firstIndex(of: name), i + 1 < args.count else { return nil }
    let v = args[i + 1]
    args.removeSubrange(i...i + 1)
    return v
}
func fmt(_ v: Double, _ d: Int = 2) -> String { String(format: "%.\(d)f", v) }

func gpuBench() throws {
    let size = (option("--size") ?? "1920x1080").split(separator: "x").compactMap { Int($0) }
    let (W, H) = (size[0], size[1])
    let frames = Int(option("--frames") ?? "60") ?? 60
    let ctx = try MetalContext.shared.get()
    print("Device: \(ctx.device.name)  frame: \(W)x\(H)  pairs: \(frames)")
    let scene = SyntheticScene(width: W, height: H, cameraStep: (24, -8), objectStep: (-36, 14), objectSize: H * 3 / 10)
    // Pre-render source frames and midpoints (CPU) so only GPU work is timed.
    let sources = (0...frames).map { scene.render(at: Double($0))! }
    let truthIdx = Swift.stride(from: 0, to: frames, by: max(1, frames / 6)).map { $0 }
    let truths = Dictionary(uniqueKeysWithValues: truthIdx.map { ($0, pixelBytesBGRA(scene.render(at: Double($0) + 0.5)!)) })
    print("| Quality | Flow res | Ingest ms | Motion ms (p50/p95) | Synth ms (p50/p95) | Per 30→60 pair ms | PSNR gen | PSNR dup | PSNR blend |")
    print("|---|---|---|---|---|---|---|---|---|")
    for q in QualityMode.allCases {
        let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: q, slotCount: 3)
        let out = try interp.makeOutputTexture()
        var ingest = RollingStats(capacity: 1000), motion = RollingStats(capacity: 1000), synth = RollingStats(capacity: 1000)
        var pG = RollingStats(capacity: 100), pD = RollingStats(capacity: 100), pB = RollingStats(capacity: 100)
        var prev: FrameSlot?
        var prevPrev: FrameSlot?
        for i in 0...frames {
            let cb = ctx.processingQueue.makeCommandBuffer()!
            let slot = interp.slots[i % 3]
            try interp.encodeIngest(cb, pixelBuffer: sources[i], into: slot, frameID: UInt64(i + 1))
            cb.commit(); cb.waitUntilCompleted()
            ingest.add((cb.gpuEndTime - cb.gpuStartTime) * 1000)
            if let a = prev {
                let st = try interp.motionSync(from: a, to: slot, previous: prevPrev)
                motion.add(st.gpuSeconds * 1000)
                synth.add(try interp.synthesizeSync(a: a, b: slot, phase: 0.5, output: out) * 1000)
                if let truth = truths[i - 1] {
                    let gen = try ctx.readbackBGRA(out)
                    let ba = pixelBytesBGRA(sources[i - 1]), bb = pixelBytesBGRA(sources[i])
                    pG.add(psnrBGRA(gen, truth, width: W, height: H))
                    pD.add(psnrBGRA(ba, truth, width: W, height: H))
                    pB.add(psnrBGRA(zip(ba, bb).map { UInt8((Int($0) + Int($1) + 1) / 2) }, truth, width: W, height: H))
                }
            }
            prevPrev = prev
            prev = slot
        }
        let (fw, fh) = interp.geometry.flowSize
        let pair = ingest.percentile(0.5) + motion.percentile(0.5) + synth.percentile(0.5)
        print("| \(q.rawValue) | \(fw)x\(fh) | \(fmt(ingest.percentile(0.5))) | \(fmt(motion.percentile(0.5)))/\(fmt(motion.percentile(0.95))) | \(fmt(synth.percentile(0.5)))/\(fmt(synth.percentile(0.95))) | \(fmt(pair)) | \(fmt(pG.mean, 1)) dB | \(fmt(pD.mean, 1)) dB | \(fmt(pB.mean, 1)) dB |")
    }
    print("Budget at 30→60: one ingest + one motion per 33.3 ms, one synthesis per 33.3 ms (the other output is the real picture).")
}

func liveBench() throws {
    let seconds = Double(option("--seconds") ?? "10") ?? 10
    let hz = Double(option("--display") ?? "60") ?? 60
    let engine = try Engine()
    var s = EngineSettings()
    s.quality = QualityMode(rawValue: option("--quality") ?? "Balanced") ?? .balanced
    if args.contains("--apple-ai") { s.generator = .appleAI }
    if args.contains("--metalfx") { s.generator = .metalFX }
    engine.update(settings: s)
    let filePath = option("--file")
    let endpoint = InputEndpoint(id: filePath ?? FileVideoProvider.testPatternID, name: filePath ?? "pattern", kind: .file)
    let sem = DispatchSemaphore(value: 0)
    Task {
        do { try await engine.start(endpoint) }
        catch { print("start failed: \(error.localizedDescription)"); exit(1) }
        sem.signal()
    }
    sem.wait()
    print("Engine running: \(filePath ?? "synthetic 1080p, 30 fps content in a 60 Hz transport"); virtual display \(Int(hz)) Hz, \(Int(seconds)) s")
    let interval = 1.0 / hz
    // Decision lead before each refresh: a plain display link fires a whole
    // refresh ahead; PresentationView's just-in-time pacing a few ms ahead.
    let lead = (Double(option("--lead") ?? "") ?? interval * 1000) / 1000
    print("Decision lead \(fmt(lead * 1000, 1)) ms before each refresh")
    let start = HostClock.now() + 0.1
    var k = 0
    var counts = (real: 0, generated: 0, none: 0)
    var intervals = RollingStats(capacity: 10000)
    var lastOut = 0.0
    var renderCPU = RollingStats(capacity: 10000)
    while HostClock.now() < start + seconds {
        let tick = start + Double(k) * interval
        let wait = tick - lead - HostClock.now()     // render `lead` ahead of the refresh (display link / just-in-time)
        if wait > 0 { usleep(UInt32(wait * 1e6)) }
        let cb = engine.ctx.presentQueue.makeCommandBuffer()!
        let t0 = HostClock.now()
        let tex = engine.renderOutput(tick: tick, displayInterval: interval, into: cb)
        renderCPU.add((HostClock.now() - t0) * 1000)
        cb.commit()
        if tex != nil {
            if lastOut > 0 { intervals.add((tick - lastOut) * 1000) }
            lastOut = tick
        } else { counts.none += 1 }
        k += 1
    }
    Thread.sleep(forTimeInterval: 0.3)
    let m = engine.metrics
    print("Status: \(m.status)")
    print("Transport \(fmt(m.transportFPS, 1)) fps · content \(fmt(m.contentFPS, 1)) fps (repeats removed: \(m.repeatsRemoved)) · output \(fmt(m.outputFPS, 1)) fps · generated \(fmt(m.generatedFPS, 1)) fps")
    print("Presented: real \(m.realPresented), generated \(m.generatedPresented), refreshes without new picture \(counts.none), late \(m.lateFrames), discontinuities \(m.discontinuities), engine drops \(m.engineDrops)")
    print("Output interval ms: p50 \(fmt(intervals.percentile(0.5))) p99 \(fmt(intervals.percentile(0.99))) max \(fmt(intervals.max))")
    print("Latency (content→display) \(fmt(m.latencyMs, 1)) ms · arrival→motion ready \(fmt(m.processingMs, 1)) ms · motion GPU \(fmt(m.motionGpuMs)) ms · synthesis GPU \(fmt(m.synthGpuMs)) ms · render CPU p50 \(fmt(renderCPU.percentile(0.5), 3)) ms")
    print("Generator \(m.generator.rawValue): Apple AI made \(m.aiGenerated), fallbacks \(m.aiFallbacks), \(fmt(m.aiGenMs, 1)) ms per pair · MetalFX made \(m.metalFXGenerated)\(m.metalFXStatus.isEmpty ? "" : " (\(m.metalFXStatus))")")
    print("Memory \(fmt(m.memoryMB, 0)) MB · thermal \(m.thermal) · GPU utilisation \(m.gpuUtilization.map { fmt($0, 0) + " %" } ?? "n/a")")
    let s2 = DispatchSemaphore(value: 0)
    Task { await engine.stop(); s2.signal() }
    s2.wait()
}

/// Offline conversion: every source frame plus one generated midpoint.
func fileConvert() throws {
    let quality = QualityMode(rawValue: option("--quality") ?? "Balanced") ?? .balanced
    guard args.count >= 3 else { print("usage: pixel-bench file <input> <output.mov>"); exit(2) }
    let inURL = URL(fileURLWithPath: args[1]), outURL = URL(fileURLWithPath: args[2])
    try? FileManager.default.removeItem(at: outURL)
    let asset = AVURLAsset(url: inURL)
    let sem = DispatchSemaphore(value: 0)
    var trackOpt: AVAssetTrack?
    Task { trackOpt = try? await asset.loadTracks(withMediaType: .video).first; sem.signal() }
    sem.wait()
    guard let track = trackOpt else { print("no video track"); exit(1) }
    let reader = try AVAssetReader(asset: asset)
    let ro = AVAssetReaderTrackOutput(track: track, outputSettings: [
        kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
        kCVPixelBufferMetalCompatibilityKey as String: true])
    reader.add(ro)
    reader.startReading()
    let ctx = try MetalContext.shared.get()
    var interp: FrameInterpolator?
    var writer: AVAssetWriter?
    var input: AVAssetWriterInput?
    var adaptor: AVAssetWriterInputPixelBufferAdaptor?
    var prev: (FrameSlot, CMTime)?
    var prevPrev: FrameSlot?
    var n = 0, generatedCount = 0, fallbacks = 0
    var out: MTLTexture?
    // --metalfx: PixelFrameGen midpoints (MetalFX, guided by Pixel's motion).
    var mfx: AnyObject?
    var mfxMade = 0
    var motionMs = RollingStats(capacity: 100000), synthMs = RollingStats(capacity: 100000)
    let t0 = Date()
    func append(_ pb: CVPixelBuffer, _ t: CMTime) {
        while !input!.isReadyForMoreMediaData { usleep(1000) }
        adaptor!.append(pb, withPresentationTime: t)
    }
    while let sb = ro.copyNextSampleBuffer() {
        guard let pb = CMSampleBufferGetImageBuffer(sb) else { continue }
        let pts = CMSampleBufferGetPresentationTimeStamp(sb)
        let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
        if interp == nil {
            interp = try FrameInterpolator(ctx: ctx, width: w, height: h, quality: quality, slotCount: 3)
            out = try interp!.makeOutputTexture()
            if args.contains("--metalfx") {
                if #available(macOS 26.0, *) { mfx = try MetalFXFrameGenerator(ctx: ctx, width: w, height: h) }
                else { print("MetalFX needs macOS 26"); exit(1) }
            }
            writer = try AVAssetWriter(outputURL: outURL, fileType: .mov)
            input = AVAssetWriterInput(mediaType: .video, outputSettings: [AVVideoCodecKey: AVVideoCodecType.hevc, AVVideoWidthKey: w, AVVideoHeightKey: h])
            input!.expectsMediaDataInRealTime = false
            adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input!, sourcePixelBufferAttributes: [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA, kCVPixelBufferWidthKey as String: w,
                kCVPixelBufferHeightKey as String: h, kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any]])
            writer!.add(input!)
            writer!.startWriting()
            writer!.startSession(atSourceTime: pts)
        }
        let slot = try interp!.ingestSync(pb, slot: n % 3, frameID: UInt64(n + 1))
        if let (a, ta) = prev {
            let st = try interp!.motionSync(from: a, to: slot, previous: prevPrev)
            motionMs.add(st.gpuSeconds * 1000)
            if ProcessInfo.processInfo.environment["PIXEL_DEBUG"] != nil && n < 6 {
                print("  pair \(n): inconsistent \(fmt(st.inconsistentFraction * 100, 1)) %, warp error \(fmt(st.meanWarpError * 255, 2))/255")
            }
            let mid = CMTimeMultiplyByRatio(CMTimeAdd(ta, pts), multiplier: 1, divisor: 2)
            if st.isDiscontinuity {
                fallbacks += 1      // scene cut: repeat A rather than cross-fade
                append(try ctx.pixelBuffer(from: a.rgba, pool: adaptor!.pixelBufferPool!), mid)
            } else {
                var picture: MTLTexture = out!
                if #available(macOS 26.0, *), let fx = mfx as? MetalFXFrameGenerator {
                    let cb = ctx.presentQueue.makeCommandBuffer()!
                    let r = try fx.encodeMidpoint(cb, a: a, b: slot, deltaTime: (pts - ta).seconds)
                    cb.commit(); cb.waitUntilCompleted()
                    if r.warm { picture = r.texture; mfxMade += 1; synthMs.add((cb.gpuEndTime - cb.gpuStartTime) * 1000) }
                }
                if picture === out! { synthMs.add(try interp!.synthesizeSync(a: a, b: slot, phase: 0.5, output: out!) * 1000) }
                append(try ctx.pixelBuffer(from: picture, pool: adaptor!.pixelBufferPool!), mid)
                generatedCount += 1
            }
        }
        append(try ctx.pixelBuffer(from: slot.rgba, pool: adaptor!.pixelBufferPool!), pts)
        prevPrev = prev?.0
        prev = (slot, pts)
        n += 1
        if n % 60 == 0 { print("  \(n) source frames…") }
    }
    input?.markAsFinished()
    let done = DispatchSemaphore(value: 0)
    writer?.finishWriting { done.signal() }
    done.wait()
    print("Wrote \(outURL.path): \(n) source + \(generatedCount) generated frames (\(fallbacks) scene-cut fallbacks\(mfx != nil ? ", \(mfxMade) by MetalFX" : "")) in \(fmt(Date().timeIntervalSince(t0), 1)) s")
    print("Motion GPU p50 \(fmt(motionMs.percentile(0.5))) ms, synthesis GPU p50 \(fmt(synthMs.percentile(0.5))) ms (offline path includes CPU readback for encoding)")
}

/// Test clip for the file path: SyntheticScene at 1080p30 (H.264) plus a
/// 48 kHz stereo track with a 50 ms beep on every whole second (A/V sync check:
/// the beep coincides with the picture at t = n s).
func writeClip() throws {
    let seconds = Double(option("--seconds") ?? "10") ?? 10
    guard args.count >= 2 else { print("usage: pixel-bench clip <out.mp4> [--seconds 10]"); exit(2) }
    let url = URL(fileURLWithPath: args[1])
    try? FileManager.default.removeItem(at: url)
    let (w, h, fps) = (1920, 1080, 30)
    let scene = SyntheticScene(width: w, height: h, cameraStep: (24, -6), objectStep: (-30, 12), objectSize: 300)
    let writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
    let vIn = AVAssetWriterInput(mediaType: .video, outputSettings: [AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: w, AVVideoHeightKey: h])
    let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: vIn, sourcePixelBufferAttributes: nil)
    let aIn = AVAssetWriterInput(mediaType: .audio, outputSettings: [AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: 48_000,
                                                                     AVNumberOfChannelsKey: 2, AVEncoderBitRateKey: 128_000])
    vIn.expectsMediaDataInRealTime = false
    aIn.expectsMediaDataInRealTime = false
    writer.add(vIn); writer.add(aIn)
    writer.startWriting()
    writer.startSession(atSourceTime: .zero)
    var asbd = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatLinearPCM,
                                           mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
                                           mBytesPerPacket: 4, mFramesPerPacket: 1, mBytesPerFrame: 4, mChannelsPerFrame: 2,
                                           mBitsPerChannel: 16, mReserved: 0)
    var afmt: CMAudioFormatDescription?
    CMAudioFormatDescriptionCreate(allocator: nil, asbd: &asbd, layoutSize: 0, layout: nil, magicCookieSize: 0, magicCookie: nil,
                                   extensions: nil, formatDescriptionOut: &afmt)
    let frames = Int(seconds) * fps
    var v = 0, aChunk = 0
    let chunk = 4800    // 100 ms of audio per sample buffer
    let totalAudio = Int(seconds * 48_000)
    // Interleave both inputs; AVAssetWriter needs them to progress together.
    while v < frames || aChunk * chunk < totalAudio {
        var progressed = false
        if v < frames, vIn.isReadyForMoreMediaData, let pb = scene.render(at: Double(v)) {
            adaptor.append(pb, withPresentationTime: CMTime(value: CMTimeValue(v), timescale: CMTimeScale(fps)))
            v += 1; progressed = true
        }
        if aChunk * chunk < totalAudio, aIn.isReadyForMoreMediaData {
            let start = aChunk * chunk
            var pcm = [Int16](repeating: 0, count: chunk * 2)
            for i in 0..<chunk {
                let n = start + i
                let beep = n % 48_000 < 2_400 ? Int16(sin(Double(n) * 2 * .pi * 880 / 48_000) * 12_000) : 0
                pcm[2 * i] = beep; pcm[2 * i + 1] = beep
            }
            var block: CMBlockBuffer?
            CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: pcm.count * 2, blockAllocator: nil,
                                               customBlockSource: nil, offsetToData: 0, dataLength: pcm.count * 2, flags: 0, blockBufferOut: &block)
            pcm.withUnsafeBytes { _ = CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block!, offsetIntoDestination: 0, dataLength: pcm.count * 2) }
            var sb: CMSampleBuffer?
            CMAudioSampleBufferCreateReadyWithPacketDescriptions(allocator: nil, dataBuffer: block!, formatDescription: afmt!, sampleCount: chunk,
                                                                 presentationTimeStamp: CMTime(value: CMTimeValue(start), timescale: 48_000),
                                                                 packetDescriptions: nil, sampleBufferOut: &sb)
            aIn.append(sb!)
            aChunk += 1; progressed = true
        }
        if !progressed { usleep(1000) }
    }
    vIn.markAsFinished(); aIn.markAsFinished()
    let done = DispatchSemaphore(value: 0)
    writer.finishWriting { done.signal() }
    done.wait()
    if writer.status != .completed { print("write failed: \(writer.error?.localizedDescription ?? "?")"); exit(1) }
    print("Wrote \(url.path): \(frames) frames 1920x1080 @ 30 fps + 48 kHz stereo beep track, \(fmt(seconds, 0)) s")
}

func devices() async {
    print("Capture devices (AVFoundation):")
    let eps = await CaptureCardProvider().endpoints()
    if eps.isEmpty { print("  none found") }
    for e in eps { print("  • \(e.name) — \(e.detail)") }
    print("Remote Play backend: \(RemotePlayProvider.backendAvailable ? RemotePlayProvider.backendVersion : "not built (run scripts/build-chiaki.sh)")")
    print("PS5 discovery (UDP 9302 broadcast, 1.5 s):")
    let found = await PS5Discovery.search(timeout: 1.5)
    if found.isEmpty { print("  no console answered") }
    for c in found { print("  • \(c.name) \(c.host) \(c.hostType) \(c.isAwake ? "ready" : "standby") rtt \(fmt(c.rttMs, 1)) ms · running \(c.runningAppName ?? "-") \(c.runningAppTitleID ?? "-")") }
    print("Paired consoles in Keychain: \(RemotePlayKeychain.all().count)")
}

/// AI super resolution stage timing: split (GPU) / model (Neural Engine) / merge (GPU).
func srBench() throws {
    guard #available(macOS 26.0, *) else { print("needs macOS 26"); return }
    let ctx = try MetalContext.shared.get()
    let (W, H) = (1920, 1080)
    let interp = try FrameInterpolator(ctx: ctx, width: W, height: H, quality: .performance, slotCount: 1)
    let slot = try interp.ingestSync(SyntheticScene().render(at: 1)!, slot: 0, frameID: 1)
    for count in [1, 2] {
        let srs = try (0..<count).map { _ in try AISuperResolution(ctx: ctx, width: W, height: H) }
        let outs = try srs.map { try $0.makeOutputTexture(ctx: ctx) }
        var split = RollingStats(capacity: 200), model = RollingStats(capacity: 200), merge = RollingStats(capacity: 200), total = RollingStats(capacity: 200)
        for i in 0..<60 {
            let t0 = HostClock.now()
            let cb = ctx.presentQueue.makeCommandBuffer()!
            for sr in srs { try sr.encodeSplit(cb, source: slot.rgba) }
            cb.commit(); cb.waitUntilCompleted()
            let t1 = HostClock.now()
            DispatchQueue.concurrentPerform(iterations: count) { k in _ = try? srs[k].runModel() }
            let t2 = HostClock.now()
            let cb2 = ctx.presentQueue.makeCommandBuffer()!
            for (k, sr) in srs.enumerated() { try sr.encodeMerge(cb2, into: outs[k]) }
            cb2.commit(); cb2.waitUntilCompleted()
            let t3 = HostClock.now()
            if i >= 5 {
                split.add((t1 - t0) * 1000); model.add((t2 - t1) * 1000); merge.add((t3 - t2) * 1000); total.add((t3 - t0) * 1000)
                _ = (cb.gpuEndTime, cb2.gpuEndTime)
            }
        }
        print("\(count) picture(s), \(srs[0].tiles.count) tiles of \(srs[0].tileWidth)x\(srs[0].tileHeight): split \(fmt(split.percentile(0.5))) ms · model \(fmt(model.percentile(0.5))) ms (p95 \(fmt(model.percentile(0.95)))) · merge \(fmt(merge.percentile(0.5))) ms · total \(fmt(total.percentile(0.5))) ms")
    }
}

func perfTest() throws {
    var o = PerformanceTest.Options()
    o.sustainSeconds = Double(option("--sustain") ?? "20") ?? 20
    o.preferAppleAI = args.contains("--apple-ai")
    o.aiUpscaling = !args.contains("--bilinear")
    let test = try PerformanceTest(options: o)
    final class Last: @unchecked Sendable { var phase = "" }
    let last = Last()
    let r = try test.run { p in
        if p.phase != last.phase { last.phase = p.phase; print("  [\(Int(p.fraction * 100)) %] \(p.phase)") }
    }
    print("Upscaling: \(r.upscaler)")
    print("GPU: \(r.gpuName) · peak thermal \(r.peakThermal) · largest display \(r.largestDisplay.map { "\($0.width)x\($0.height)" } ?? "none") · \(fmt(r.seconds, 1)) s")
    for m in r.sweep {
        print("  \(m.quality): generation p95 \(fmt(m.generationMsP95, 1)) / \(fmt(r.target.pairBudgetMs, 1)) ms · 4K upscale p95 \(fmt(m.presentMsP95, 1)) / \(fmt(r.target.upscaleBudgetMs, 1)) ms · missed \(fmt(m.missedFraction * 100, 1)) % · busiest stage \(fmt(m.pairMsP95 / r.target.pairBudgetMs * 100, 0)) %")
    }
    if let s = r.sustained {
        print("  Sustained \(s.quality) \(fmt(s.seconds, 0)) s: missed \(fmt(s.missedFraction * 100, 1)) %, load early \(fmt(s.earlyCostMs)) ms → late \(fmt(s.lateCostMs)) ms (slowdown ×\(fmt(s.slowdown)))")
    }
    print("Verdict: \(r.verdict.possible ? "YES" : "NO")\(r.verdict.recommendedQuality.map { " (\($0) mode)" } ?? "") — \(fmt(r.verdict.budgetShare * 100, 0)) % of the frame time")
    for reason in r.verdict.reasons { print("  • \(reason)") }
    if let s = r.standardUpscaling {
        print("  Standard (bilinear) 4K instead: \(r.standardUpscalingFits ? "YES" : "no") — \(s.quality), busiest stage \(fmt(s.pairMsP95 / r.target.pairBudgetMs * 100, 0)) %")
    }
}

do {
    switch args.first ?? "gpu" {
    case "test": try perfTest()
    case "sr": try srBench()
    case "gpu": try gpuBench()
    case "live": try liveBench()
    case "file": try fileConvert()
    case "clip": try writeClip()
    case "devices":
        let sem = DispatchSemaphore(value: 0)
        Task { await devices(); sem.signal() }
        sem.wait()
    default:
        print("usage: pixel-bench gpu|live|file|devices|test")
        exit(2)
    }
} catch {
    print("error: \(error.localizedDescription)")
    exit(1)
}
