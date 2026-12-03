// SPDX-License-Identifier: GPL-3.0-only
// Output timeline: decides, for every display refresh, which picture to show.
//
// Output instant tau maps to source instant s = tau - latency. The two kept
// pictures bracketing s give the interpolation phase. The latency is the
// smallest delay that still has picture B (and its motion field) ready when
// the first generated frame between A and B is due, rounded up so that it phase-locks the output grid to the content cadence so
// that a 30 -> 60 conversion shows every real picture plus one generated
// midpoint (phase 0.5), instead of only off-grid generated pictures.
//
// Plays the role of upstream Veyra's PresentationScheduler / CfrTimeline.
import Foundation

public struct PlannerFrame: Sendable, Equatable {
    public var id: UInt64
    public var time: Double         // content time, host seconds
    public var motionReady: Bool    // motion field from this frame to the next kept frame exists
    public init(id: UInt64, time: Double, motionReady: Bool) {
        self.id = id
        self.time = time
        self.motionReady = motionReady
    }
}

public enum PresentationDecision: Sendable, Equatable {
    case real(id: UInt64)
    case generated(a: UInt64, b: UInt64, phase: Double)
    case repeatLast                 // output grid slower than display: keep current picture
    case nothing                    // no frames yet
}

/// How aggressively the output trades delay for guaranteed-ready frames.
/// The planner waits for the p-th percentile of recent transport + processing
/// time; a lower percentile means less delay but more late (duplicated) frames.
public enum LatencyMode: String, Sendable, CaseIterable, Codable {
    case lowest = "Lowest latency"
    case balanced = "Balanced"
    case smoothest = "Smoothest"

    var percentile: Double { switch self { case .lowest: return 0.75; case .balanced: return 0.90; case .smoothest: return 0.98 } }
    var margin: Double { switch self { case .lowest: return 0.001; case .balanced: return 0.003; case .smoothest: return 0.006 } }
}

public struct PlannerConfig: Sendable, Equatable {
    public var latencyMode = LatencyMode.balanced
    public var interpolate = true
    /// Output frame rate; 0 = every display refresh.
    public var targetOutputRate: Double = 0
    /// Extra safety margin added to the measured minimum latency (seconds).
    public var safetyMargin: Double = 0.003
    /// Pictures further apart than this are a discontinuity, never interpolated.
    public var maxPairGap: Double = 0.120
    public init() {}
}

public struct PlannerStats: Sendable, Equatable {
    public var real: UInt64 = 0
    public var generated: UInt64 = 0
    public var late: UInt64 = 0          // pair or motion not ready in time: fell back to a real picture
    public var discontinuities: UInt64 = 0
    public var latency: Double = 0
}

public final class PresentationPlanner: @unchecked Sendable {
    public var config = PlannerConfig()
    public private(set) var stats = PlannerStats()

    private var transport = RollingStats(capacity: 150)   // arrival - content time
    private var processing = RollingStats(capacity: 150)  // arrival -> motion ready
    private var lead = RollingStats(capacity: 120)        // decision time -> tick (display-link lead)
    private var lastPeriod = 1.0 / 30
    private var lowerSince: Double?
    private var lateBoost: Double = 0
    private var lockedLatency: Double?
    private var smoothedLatency: Double?
    private var lastOutputSlot: Int64 = .min
    private var lastLateTick: Double = 0

    public init() {}

    public func reset() {
        stats = PlannerStats()
        transport.reset()
        processing.reset()
        lead.reset()
        lateBoost = 0
        lockedLatency = nil
        smoothedLatency = nil
        lastOutputSlot = .min
        lastPeriod = 1.0 / 30
        lowerSince = nil
    }

    public func recordTransport(delay: Double) { transport.add(max(0, min(delay, 0.25))) }
    public func recordProcessing(seconds: Double) { processing.add(max(0, min(seconds, 0.1))) }

    /// Minimum latency for a content period `period`.
    ///
    /// Picture B (and the motion field A -> B) is first needed for the earliest
    /// output between A and B that is not A itself. On a phase-locked grid that
    /// is one output interval after A, so the wait is `period - firstGenerated`,
    /// not a whole source period: at 30 -> 60 the midpoint is due 16.7 ms after
    /// A, and B only has to be ready by then. The decision is taken `lead`
    /// seconds before the refresh becomes visible (display-link lead), so B
    /// must be ready that much earlier.
    public func baseLatency(period: Double, firstGenerated: Double = 0) -> Double {
        let q = config.latencyMode.percentile
        let margin = config.latencyMode.margin
        let t = transport.isEmpty ? 0.004 : transport.percentile(q)
        let p = processing.isEmpty ? 0.006 : processing.percentile(q)
        let l = lead.isEmpty ? 0 : lead.percentile(0.9)
        if !config.interpolate { return t + margin }
        return max(0, period - firstGenerated) + l + t + p + margin + lateBoost
    }

    /// - Parameters:
    ///   - tick: host time at which this refresh will be visible.
    ///   - displayInterval: refresh interval (1/60 for 60 Hz).
    ///   - frames: kept pictures, oldest first.
    ///   - now: host time at which this decision is taken; defaults to one
    ///     refresh before `tick` (a display link firing at the previous vsync).
    ///     Rendering closer to the deadline lowers the latency by the difference.
    public func plan(tick: Double, displayInterval: Double, frames: [PlannerFrame], now: Double? = nil) -> PresentationDecision {
        lead.add(max(0, min(0.1, tick - (now ?? tick - displayInterval))))
        guard let newest = frames.last else { return .nothing }

        // Output grid: present new content only on slots of the target rate.
        let outInterval: Double = {
            guard config.targetOutputRate > 0 else { return displayInterval }
            let n = max(1, (1 / config.targetOutputRate / displayInterval).rounded())
            return n * displayInterval
        }()
        let slot = Int64((tick / outInterval).rounded(.down))
        if outInterval > displayInterval * 1.5 {
            if slot == lastOutputSlot { return .repeatLast }
        }
        lastOutputSlot = slot

        if !config.interpolate {
            // Pass-through: newest picture, lowest latency.
            stats.real += 1
            stats.latency = max(0, tick - newest.time)
            return .real(id: newest.id)
        }

        // Content period from the regular gaps only: a still scene refreshes
        // slowly (static-hold, ~130 ms apart); counting those would inflate
        // the latency for the whole time it takes to recover after movement.
        let period: Double = {
            let gaps = zip(frames.dropFirst(), frames).map { $0.time - $1.time }.filter { $0 > 0.004 && $0 <= 0.075 }.sorted()
            if gaps.count >= 2 { lastPeriod = gaps[gaps.count / 2] }
            return lastPeriod
        }()
        let ratio = period / outInterval
        let lockable = ratio >= 0.95 && abs(ratio - ratio.rounded()) < 0.08
        // Earliest output after A that needs B: one output interval on a locked
        // grid; otherwise just past A's snap window.
        let base = baseLatency(period: period, firstGenerated: lockable && ratio > 1.5 ? outInterval : min(outInterval, period) * 0.25)

        // Phase-lock: choose the total latency L >= base such that output slots
        // land exactly on content times, i.e. (tick - L - contentTime) is a whole
        // number of output intervals. Keep the locked L while it stays within a
        // hysteresis band around base, so ordinary fluctuation of the measured
        // processing time never moves the output phase (which would show one
        // real picture twice). Only meaningful when the content period is an
        // integer number of output intervals (30->60, 30->120, 60->120); for
        // 24->60 every output picture is generated at its true phase and L
        // simply follows base (up at once, down slowly).
        let target = tick - newest.time
        var latency: Double
        if lockable {
            let cand = base + positiveMod(target - base, outInterval)          // cheapest valid slot
            if let prev = lockedLatency, prev >= base - 0.002,
               abs(wrappedDiff(target, prev, outInterval)) < displayInterval * 0.25 {
                let drift = wrappedDiff(target, prev, outInterval) * 0.05      // follow clock drift
                if prev - cand >= outInterval * 0.9 {
                    // A whole slot cheaper is available (latency recovered after a
                    // hitch). Take it once it has held for 1.5 s, so a base that
                    // wobbles around a slot boundary never flaps between slots.
                    if lowerSince == nil { lowerSince = tick }
                    if tick - lowerSince! > 1.5 { latency = cand; lowerSince = nil } else { latency = prev + drift }
                } else {
                    lowerSince = nil
                    latency = prev + drift
                }
            } else {
                latency = cand
                lowerSince = nil
            }
            lockedLatency = latency
        } else {
            lockedLatency = nil
            latency = max(base, (smoothedLatency ?? base) - 0.0001)
        }
        smoothedLatency = latency
        stats.latency = latency
        let s = tick - latency

        // Locate A <= s < B.
        guard let bIndex = frames.firstIndex(where: { $0.time > s }) else {
            // B not arrived yet: show the newest real picture. On time when the
            // output instant is the newest picture itself (B is not needed yet).
            // Only a late frame if pictures are still flowing; a still scene has
            // no B to wait for.
            let onNewest = s - newest.time <= min(outInterval, period) * 0.25
            if !onNewest && tick - newest.time < period * 2.5 { noteLate(tick) }
            stats.real += 1
            return .real(id: newest.id)
        }
        if bIndex == 0 {
            stats.real += 1
            return .real(id: frames[0].id)
        }
        let a = frames[bIndex - 1], b = frames[bIndex]
        let gap = b.time - a.time
        let snap = min(outInterval, gap) * 0.25
        if s - a.time <= snap { stats.real += 1; return .real(id: a.id) }
        if b.time - s <= snap { stats.real += 1; return .real(id: b.id) }
        if gap > config.maxPairGap {
            stats.discontinuities += 1
            stats.real += 1
            return .real(id: a.id)
        }
        if !a.motionReady {
            noteLate(tick)
            stats.real += 1
            return .real(id: (s - a.time) < gap / 2 ? a.id : b.id)
        }
        stats.generated += 1
        relaxLate(tick)
        return .generated(a: a.id, b: b.id, phase: min(max((s - a.time) / gap, 0), 1))
    }

    private func noteLate(_ tick: Double) {
        stats.late += 1
        lateBoost = min(lateBoost + 0.002, 0.020)
        lastLateTick = tick
    }

    private func relaxLate(_ tick: Double) {
        if tick - lastLateTick > 1 { lateBoost = max(0, lateBoost - 0.0002) }
    }
}

@inline(__always) func positiveMod(_ x: Double, _ m: Double) -> Double {
    let r = x.truncatingRemainder(dividingBy: m)
    return r < 0 ? r + m : r
}

@inline(__always) func wrappedDiff(_ a: Double, _ b: Double, _ m: Double) -> Double {
    var d = (a - b).truncatingRemainder(dividingBy: m)
    if d > m / 2 { d -= m }
    if d < -m / 2 { d += m }
    return d
}
