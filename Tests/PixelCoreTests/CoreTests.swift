// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import Testing
@testable import PixelCore

private let new = PictureDifference(meanAbsDiff: 0.05, changedFraction: 0.4)
private let same = PictureDifference(meanAbsDiff: 0.0001, changedFraction: 0)

@Suite("Content cadence and repeat removal")
struct CadenceTests {
    @Test("30 fps game inside a 60 Hz signal: repeats dropped, content rate 30")
    func thirtyInSixty() {
        let c = ContentCadence()
        var kept = 0
        for i in 0..<120 {
            let t = Double(i) / 60
            let d = c.observe(sampleTime: t, difference: i == 0 ? nil : (i % 2 == 0 ? new : same))
            if d.keep { kept += 1 }
        }
        #expect(kept == 60)
        #expect(c.contentRate == 30)
        #expect(c.transportRate == 60)
        #expect(c.stats.repeats == 60)
    }

    @Test("Real 60 fps content is never dropped")
    func sixty() {
        let c = ContentCadence()
        for i in 0..<120 { _ = c.observe(sampleTime: Double(i) / 60, difference: i == 0 ? nil : new) }
        #expect(c.stats.kept == 120)
        #expect(c.contentRate == 60)
    }

    @Test("Jittered arrivals get cadence-corrected content timestamps")
    func jitter() {
        let c = ContentCadence()
        var times: [Double] = []
        var rng = SplitMix(seed: 3)
        for i in 0..<90 {
            let t = Double(i) / 30 + (rng.nextUnit() - 0.5) * 0.004   // ±2 ms capture jitter
            let d = c.observe(sampleTime: t, difference: i == 0 ? nil : new)
            times.append(d.contentTime)
        }
        let intervals = zip(times.dropFirst(), times).map { $0 - $1 }.suffix(60)
        let worst = intervals.map { abs($0 - 1.0 / 30) }.max()!
        #expect(worst < 0.0045, "content intervals deviate by \(worst)")
        #expect(abs(c.contentRate - 30) < 0.1)   // 29.97 or 30 depending on jitter
    }

    @Test("Dedup disabled keeps everything")
    func disabled() {
        let c = ContentCadence()
        c.dedupEnabled = false
        for i in 0..<10 { #expect(c.observe(sampleTime: Double(i) / 60, difference: same).keep) }
    }

    @Test("Static picture is refreshed at the content cadence, flagged static-hold")
    func staticHold() {
        let c = ContentCadence()
        for i in 0..<20 { _ = c.observe(sampleTime: Double(i) / 30, difference: i == 0 ? nil : new) }
        var holds = 0
        for i in 20..<80 {
            let d = c.observe(sampleTime: Double(i) / 60 + 0.34, difference: same)
            if d.keep { #expect(d.reason == "static-hold"); holds += 1 }
        }
        #expect(holds > 0 && holds < 20)
    }

    @Test("Rate snapping")
    func snapping() {
        #expect(snapFrameRate(29.6) == 29.97)
        #expect(snapFrameRate(30.4) == 30)
        #expect(snapFrameRate(59.2) == 59.94)
        #expect(snapFrameRate(37) == 37)
    }

    @Test("Interpolation policy: only when the output rate is well above the source")
    func policy() {
        #expect(shouldInterpolate(contentRate: 30, outputRate: 60, mode: .auto))
        #expect(shouldInterpolate(contentRate: 30, outputRate: 120, mode: .auto))
        #expect(shouldInterpolate(contentRate: 40, outputRate: 60, mode: .auto))
        #expect(!shouldInterpolate(contentRate: 60, outputRate: 60, mode: .auto))
        #expect(!shouldInterpolate(contentRate: 50, outputRate: 60, mode: .auto))
        #expect(shouldInterpolate(contentRate: 50, outputRate: 60, mode: .on))
        #expect(!shouldInterpolate(contentRate: 30, outputRate: 60, mode: .off))
    }
}

@Suite("Presentation planner")
struct PlannerTests {
    /// Simulates a source and a display, returns the decisions in steady state.
    func run(source: Double, display: Double, seconds: Double = 3, interpolate: Bool = true, target: Double = 0,
             motionDelay: Double = 0.008, transport: Double = 0.004, lead: Double? = nil, offset: Double = 0,
             planner: PresentationPlanner = PresentationPlanner()) -> [PresentationDecision] {
        let p = planner
        p.config.interpolate = interpolate
        p.config.targetOutputRate = target
        var frames: [PlannerFrame] = []
        var arrivals: [(Double, PlannerFrame)] = []
        for i in 0..<Int(seconds * source) + 2 {
            let t = 1.0 + offset + Double(i) / source
            arrivals.append((t + transport, PlannerFrame(id: UInt64(i + 1), time: t, motionReady: false)))
        }
        var out: [PresentationDecision] = []
        let di = 1 / display
        let ahead = lead ?? di          // the decision is taken this long before the refresh is visible
        var tick = 1.0
        while tick < 1 + seconds {
            // deliver frames that have arrived; motion for frame i-1 becomes ready motionDelay after frame i arrives
            while let a = arrivals.first, a.0 <= tick - ahead {
                arrivals.removeFirst()
                p.recordTransport(delay: transport)
                p.recordProcessing(seconds: motionDelay)
                frames.append(a.1)
            }
            for i in frames.indices.dropLast() where !frames[i].motionReady {
                if frames[i + 1].time + transport + motionDelay <= tick - ahead { frames[i].motionReady = true }
            }
            if frames.count > 6 { frames.removeFirst(frames.count - 6) }
            let d = p.plan(tick: tick, displayInterval: di, frames: frames, now: tick - ahead)
            if tick > 1.5 { out.append(d) }
            tick += di
        }
        return out
    }

    @Test("30 → 60: alternating real picture and generated midpoint, never late")
    func thirtyToSixty() {
        let d = run(source: 30, display: 60)
        let gen = d.compactMap { if case .generated(_, _, let ph) = $0 { return ph } else { return nil } }
        let real = d.filter { if case .real = $0 { return true } else { return false } }
        #expect(abs(gen.count - real.count) <= 2, "gen \(gen.count) real \(real.count)")
        #expect(gen.allSatisfy { abs($0 - 0.5) < 0.05 }, "phases \(Set(gen.map { ($0 * 100).rounded() / 100 }))")
        // every real picture shown exactly once (no judder)
        var ids: [UInt64] = []
        for x in d { if case .real(let id) = x { ids.append(id) } }
        if Set(ids).count != ids.count { print(d.prefix(40).map { "\($0)" }.joined(separator: "\n")) }
        #expect(Set(ids).count == ids.count)
    }

    @Test("30 → 60 waits for B only until the midpoint is due, not a whole source period")
    func waitsOnlyForMidpoint() {
        let p = PresentationPlanner()
        _ = run(source: 30, display: 60, planner: p)
        // period - one output interval + lead + transport + processing + margin, plus < one interval of phase alignment
        let floor = 1.0 / 30 - 1.0 / 60 + 1.0 / 60 + 0.004 + 0.008 + LatencyMode.balanced.margin
        #expect(p.stats.latency >= floor - 0.001 && p.stats.latency < floor + 1.0 / 60, "latency \(p.stats.latency)")
        #expect(p.stats.late <= 1)
    }

    @Test("Deciding just before the refresh (4 ms lead) cuts latency and stays judder-free")
    func justInTime() {
        // Content phase relative to vsync is arbitrary; average over it.
        var saved = 0.0
        for k in 0..<8 {
            let slow = PresentationPlanner(), fast = PresentationPlanner()
            let off = Double(k) / 8 / 60
            _ = run(source: 30, display: 60, offset: off, planner: slow)
            _ = run(source: 30, display: 60, lead: 0.004, offset: off, planner: fast)
            #expect(fast.stats.latency <= slow.stats.latency + 0.0005)
            #expect(fast.stats.late <= 1)
            saved += (slow.stats.latency - fast.stats.latency) / 8
        }
        #expect(saved > 0.010, "mean saving \(saved)")
        let fast = PresentationPlanner()
        let d = run(source: 30, display: 60, lead: 0.004, offset: 0.003, planner: fast)
        let gen = d.compactMap { if case .generated(_, _, let ph) = $0 { return ph } else { return nil } }
        var ids: [UInt64] = []
        for x in d { if case .real(let id) = x { ids.append(id) } }
        #expect(abs(gen.count - ids.count) <= 2, "gen \(gen.count) real \(ids.count)")
        #expect(gen.allSatisfy { abs($0 - 0.5) < 0.05 })
        #expect(Set(ids).count == ids.count)
        #expect(fast.stats.late <= 1)
    }

    @Test("30 → 120: phases 0.25 / 0.5 / 0.75")
    func thirtyTo120() {
        let d = run(source: 30, display: 120)
        let phases = Set(d.compactMap { if case .generated(_, _, let ph) = $0 { return (ph * 4).rounded() / 4 } else { return nil } })
        #expect(phases == [0.25, 0.5, 0.75])
    }

    @Test("24 → 60: monotonic content time, no repeated generated phase")
    func film() {
        let d = run(source: 24, display: 60)
        var last = -1.0
        var ok = true
        for x in d {
            switch x {
            case .real(let id): let t = Double(id); if t < last { ok = false }; last = t
            case .generated(let a, _, let ph): let t = Double(a) + ph; if t < last { ok = false }; last = t
            default: break
            }
        }
        #expect(ok)
    }

    @Test("Target 60 on a 120 Hz display presents every other refresh")
    func targetRate() {
        let d = run(source: 30, display: 120, target: 60)
        let repeats = d.filter { $0 == .repeatLast }.count
        #expect(abs(Double(repeats) / Double(d.count) - 0.5) < 0.05)
    }

    @Test("Pass-through shows the newest picture with low latency")
    func passThrough() {
        let p = PresentationPlanner()
        p.config.interpolate = false
        let frames = [PlannerFrame(id: 1, time: 1.0, motionReady: false), PlannerFrame(id: 2, time: 1.0167, motionReady: false)]
        #expect(p.plan(tick: 1.03, displayInterval: 1.0 / 60, frames: frames) == .real(id: 2))
    }

    @Test("Large gap (pause, hitch) is never interpolated")
    func gap() {
        let p = PresentationPlanner()
        let frames = [PlannerFrame(id: 1, time: 1.0, motionReady: true), PlannerFrame(id: 2, time: 1.5, motionReady: false)]
        var generated = false
        for k in 0..<60 {
            if case .generated = p.plan(tick: 1.5 + Double(k) / 60, displayInterval: 1.0 / 60, frames: frames) { generated = true }
        }
        #expect(!generated)
    }

    @Test("Motion not ready in time falls back to a real picture and raises latency")
    func lateFallback() {
        let d = run(source: 30, display: 60, motionDelay: 0.030)
        let gen = d.filter { if case .generated = $0 { return true } else { return false } }.count
        #expect(gen > d.count / 3)   // adapts: latency grows until motion is ready
    }
}

@Suite("Stats helpers")
struct StatsTests {
    @Test func rolling() {
        var r = RollingStats(capacity: 4)
        for v in [1.0, 2, 3, 4, 5, 6] { r.add(v) }
        #expect(r.values == [3, 4, 5, 6])
        #expect(r.mean == 4.5)
        #expect(r.percentile(0) == 3 && r.percentile(1) == 6)
    }

    @Test func rate() {
        var m = RateMeter(window: 1)
        for i in 0..<61 { m.tick(at: Double(i) / 60) }
        #expect(abs(m.rate(now: 1.0) - 60) < 0.5)
    }
}

@Suite("HUD-aware repeat removal")
struct HUDCadenceTests {
    @Test("30 fps world with a 60 Hz HUD: HUD-only pictures are repeats, content rate 30")
    func hudAt60() {
        let c = ContentCadence()
        let world = PictureDifference(meanAbsDiff: 6.0 / 255, changedFraction: 0.55)
        let hudOnly = PictureDifference(meanAbsDiff: 0.4 / 255 + 0.3 / 255, changedFraction: 0.03)   // minimap redraw
        for i in 0..<180 { _ = c.observe(sampleTime: Double(i) / 60, difference: i == 0 ? nil : (i % 2 == 0 ? world : hudOnly)) }
        #expect(c.contentRate == 30)
        #expect(c.stats.partialRepeats > 80)
    }

    @Test("Genuine 60 fps with small motion everywhere is not mistaken for HUD redraws")
    func smallGlobalMotion() {
        let c = ContentCadence()
        let big = PictureDifference(meanAbsDiff: 5.0 / 255, changedFraction: 0.5)
        let slow = PictureDifference(meanAbsDiff: 0.9 / 255, changedFraction: 0.3)    // slow pan: small but global
        for i in 0..<120 { _ = c.observe(sampleTime: Double(i) / 60, difference: i == 0 ? nil : (i < 60 ? big : slow)) }
        #expect(c.stats.partialRepeats == 0)
        #expect(c.contentRate == 60)
    }
}

@Suite("Latency robustness")
struct LatencyTests {
    @Test("A 30 fps stream never loses slow real pictures to HUD-only repeat detection")
    func slowRealFramesKept() {
        let c = ContentCadence()
        let fast = PictureDifference(meanAbsDiff: 6.0 / 255, changedFraction: 0.5)
        let slow = PictureDifference(meanAbsDiff: 0.9 / 255, changedFraction: 0.04)   // car slowing down
        for i in 0..<120 { _ = c.observe(sampleTime: Double(i) / 30, difference: i == 0 ? nil : (i < 60 ? fast : slow)) }
        #expect(c.stats.partialRepeats == 0)
        #expect(c.stats.kept >= 118)
    }

    /// Drives the planner through steady play, a long still scene, and resumed play.
    func latencies(mode: LatencyMode, jitter: Double = 0.0) -> (steady: Double, afterStill: Double) {
        let p = PresentationPlanner()
        p.config.latencyMode = mode
        let di = 1.0 / 60
        var frames: [PlannerFrame] = []
        var id: UInt64 = 0
        var t = 1.0
        var rng = SplitMix(seed: 5)
        var steady = 0.0, after = 0.0
        func deliver(until now: Double, motion: Bool) {
            while t <= now - 0.004 {
                id += 1
                frames.append(PlannerFrame(id: id, time: t, motionReady: false))
                p.recordTransport(delay: 0.004 + rng.nextUnit() * jitter)
                p.recordProcessing(seconds: 0.010 + rng.nextUnit() * jitter)
                if frames.count >= 2 { frames[frames.count - 2].motionReady = true }
                if frames.count > 5 { frames.removeFirst() }
                t += motion ? 1.0 / 30 : 0.133                     // still scene: slow hold refreshes
            }
        }
        var tick = 1.0
        while tick < 12 {
            let moving = tick < 4 || tick > 8
            deliver(until: tick, motion: moving)
            _ = p.plan(tick: tick, displayInterval: di, frames: frames)
            if abs(tick - 3.9) < di / 2 { steady = p.stats.latency }
            if abs(tick - 11.9) < di / 2 { after = p.stats.latency }
            tick += di
        }
        return (steady, after)
    }

    @Test("Latency returns to its steady value after a still scene")
    func recoversAfterStill() {
        let r = latencies(mode: .balanced, jitter: 0.008)
        #expect(r.afterStill < r.steady + 0.018, "steady \(r.steady) after still \(r.afterStill)")
    }

    @Test("Lowest latency really is lower than Smoothest")
    func modesOrdered() {
        let lo = latencies(mode: .lowest, jitter: 0.040).steady
        let hi = latencies(mode: .smoothest, jitter: 0.040).steady
        #expect(lo < hi - 0.008, "lowest \(lo) smoothest \(hi)")
    }
}

@Suite("Stream clock (Remote Play de-jitter)")
struct StreamClockTests {
    @Test("Console frame numbers count frames chiaki skipped silently")
    func consoleIndexGap() {
        var c = StreamClock(period: 1.0 / 30)
        var t = 10.0
        _ = c.next(arrival: t, consoleIndex: 100, lost: 0)
        t += 1.0 / 30
        let a = c.next(arrival: t, consoleIndex: 101, lost: 0)
        t += 6.0 / 30                                     // 5 frames skipped while waiting for a keyframe
        let b = c.next(arrival: t, consoleIndex: 107, lost: 0)   // transport reported none of them
        #expect(b.missing == 5)
        #expect(abs((b.hostTime - a.hostTime) - 6.0 / 30) < 1e-9)
    }

    @Test("Frame number wraps at 16 bits")
    func wrap() {
        var c = StreamClock(period: 1.0 / 30)
        _ = c.next(arrival: 1, consoleIndex: 65534, lost: 0)
        _ = c.next(arrival: 1 + 1.0 / 30, consoleIndex: 65535, lost: 0)
        let s = c.next(arrival: 1 + 3.0 / 30, consoleIndex: 1, lost: 0)
        #expect(s.missing == 1)
        #expect(!s.restarted)
    }

    @Test("Jittered arrivals land on the nominal grid (within 0.1 ms)")
    func jitter() {
        var c = StreamClock(period: 1.0 / 30)
        var rng = SplitMix(seed: 9)
        var times: [Double] = []
        for i in 0..<300 {
            let arrival = 5.0 + Double(i) / 30 + 0.003 + rng.nextUnit() * 0.012
            times.append(c.next(arrival: arrival, consoleIndex: UInt16(i), lost: 0).hostTime)
        }
        let gaps = zip(times.dropFirst(150), times.dropFirst(149)).map { $0 - $1 }
        #expect(gaps.allSatisfy { abs($0 - 1.0 / 30) < 1e-4 }, "gaps \(Set(gaps.map { ($0 * 1e5).rounded() }))")
    }

    @Test("A frame number that runs ahead of real time stops costing latency within seconds")
    func indexJumpRecovers() {
        var c = StreamClock(period: 1.0 / 60)
        var idx: UInt16 = 0
        var lag = 0.0
        for i in 0..<600 {                       // 10 s at 60 fps, 2 ms jitter
            let arrival = 3.0 + Double(i) / 60 + 0.002 * Double(i % 3)
            idx &+= (i % 60 == 30) ? 7 : 1       // once a second the counter jumps 6 frames ahead
            let s = c.next(arrival: arrival, consoleIndex: idx, lost: 0)
            lag = arrival - s.hostTime
        }
        // the old fixed rise left ~0.6 s of accumulated phantom delay here
        #expect(lag < 0.12, "lag \(lag)")
        var steady = StreamClock(period: 1.0 / 60)
        for i in 0..<400 {
            let arrival = 3.0 + Double(i) / 60 + 0.002 * Double(i % 3)
            lag = arrival - steady.next(arrival: arrival, consoleIndex: UInt16(i), lost: 0).hostTime
        }
        #expect(lag < 0.005, "steady lag \(lag)")
    }

    @Test("Without frame numbers, reported losses still advance the grid")
    func fallback() {
        var c = StreamClock(period: 1.0 / 30)
        _ = c.next(arrival: 1, consoleIndex: nil, lost: 0)
        let s = c.next(arrival: 1 + 3.0 / 30, consoleIndex: nil, lost: 2)
        #expect(s.missing == 2)
        #expect(abs(s.hostTime - (1 + 3.0 / 30)) < 1e-9)
    }
}
