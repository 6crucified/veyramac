// SPDX-License-Identifier: GPL-3.0-only
// Repeated-picture removal and content-rate detection for live sources.
//
// Port of the idea behind upstream Veyra's engine/ContentDedup.h and
// engine/ContentCadence.h: a game locked to 30 fps behind a 60 Hz capture
// repeats every picture. Interpolating across a still pair (or across a
// doubled step) produces judder, so repeats are dropped and the surviving
// pictures get content timestamps from a clamped phase-locked cadence.
// The picture comparison itself runs on the GPU (VeyraGPU.PictureDifference);
// this file holds the decision logic only.
import Foundation

/// GPU-measured difference between a new picture and the last kept picture,
/// computed on a downsampled luma plane (averaging suppresses capture noise).
public struct PictureDifference: Sendable, Equatable {
    /// Mean absolute luma difference, 0...1.
    public var meanAbsDiff: Double
    /// Fraction of compared samples whose difference exceeds the noise band.
    public var changedFraction: Double

    public init(meanAbsDiff: Double, changedFraction: Double) {
        self.meanAbsDiff = meanAbsDiff
        self.changedFraction = changedFraction
    }
}

public struct RepeatThresholds: Sendable, Equatable {
    /// Above this mean difference the picture is new.
    public var meanAbsDiff: Double = 0.6 / 255
    /// Above this fraction of changed samples the picture is new (small HUD changes count).
    public var changedFraction: Double = 0.0015
    /// A picture changing in less than this fraction of the frame, by much less
    /// than real new pictures, is a HUD-only redraw (see ContentCadence).
    public var localChangeFraction: Double = 0.06
    public init() {}
}

/// Snap a measured rate to a common video/game rate when close.
public func snapFrameRate(_ r: Double) -> Double {
    let common: [Double] = [23.976, 24, 25, 29.97, 30, 40, 45, 48, 50, 59.94, 60, 72, 90, 100, 119.88, 120, 144]
    guard r > 0 else { return 0 }
    if let best = common.min(by: { abs($0 - r) < abs($1 - r) }), abs(best - r) / best < 0.03 { return best }
    return r
}

public final class ContentCadence: @unchecked Sendable {
    public struct Decision: Sendable, Equatable {
        public var keep: Bool
        /// Content timestamp (host seconds) for kept pictures.
        public var contentTime: Double
        public var reason: String
    }

    public struct Stats: Sendable, Equatable {
        public var observed: UInt64 = 0
        public var kept: UInt64 = 0
        public var repeats: UInt64 = 0
        public var heldStatic: UInt64 = 0
        /// Repeats recognised despite a small local change (HUD/minimap redrawn at 60 Hz).
        public var partialRepeats: UInt64 = 0
    }

    public var thresholds = RepeatThresholds()
    public var dedupEnabled = true
    public private(set) var stats = Stats()

    private var lastSampleTime: Double?
    private var lastContentTime: Double?
    private var keptIntervals = RollingStats(capacity: 48)
    private var sampleIntervals = RollingStats(capacity: 48)
    private var repeatRun = 0
    /// Mean difference of recent genuinely new pictures (the scale of real motion).
    private var newDiffs = RollingStats(capacity: 16)

    public init() {}

    public func reset() {
        lastSampleTime = nil
        lastContentTime = nil
        keptIntervals.reset()
        sampleIntervals.reset()
        repeatRun = 0
        newDiffs.reset()
        stats = Stats()
    }

    /// Median interval between kept pictures (content period), seconds.
    public var contentPeriod: Double? {
        keptIntervals.sampleCount >= 4 ? keptIntervals.percentile(0.5) : nil
    }

    /// Median interval between transport samples, seconds.
    public var transportPeriod: Double? {
        sampleIntervals.sampleCount >= 4 ? sampleIntervals.percentile(0.5) : nil
    }

    public var contentRate: Double { contentPeriod.map { snapFrameRate(1 / $0) } ?? 0 }
    public var transportRate: Double { transportPeriod.map { snapFrameRate(1 / $0) } ?? 0 }

    /// - Parameters:
    ///   - sampleTime: host time of this transport sample.
    ///   - difference: comparison against the last kept picture, nil when unavailable
    ///     (first frame, format change) — such samples are always kept.
    public func observe(sampleTime: Double, difference: PictureDifference?) -> Decision {
        stats.observed += 1
        if let last = lastSampleTime {
            let d = sampleTime - last
            if d > 0 && d < 0.25 { sampleIntervals.add(d) }
            if d <= 0 || d > 0.5 {               // clock jump or long gap: restart cadence
                lastContentTime = nil
                keptIntervals.reset()
            }
        }
        defer { lastSampleTime = sampleTime }

        var partial = false
        let isRepeat: Bool = {
            guard dedupEnabled, let diff = difference, lastContentTime != nil else { return false }
            if diff.meanAbsDiff <= thresholds.meanAbsDiff && diff.changedFraction <= thresholds.changedFraction { return true }
            // HUD-aware: games such as GTA VI run the world at 30 fps but redraw
            // the HUD/minimap every 60 Hz refresh. Such a picture changes only in
            // a small area, by far less than real new pictures do; it is a repeat
            // of the world picture. Static scenes (tiny real diffs) never qualify.
            // Only when the transport is faster than the content could be (a 60 Hz
            // signal with a 30 fps world). On a 30 fps stream every picture is
            // real: dropping a slow-moving one would be a skipped frame.
            let fastTransport = (transportPeriod ?? 1.0 / 30) < 0.025
            if fastTransport && newDiffs.sampleCount >= 6 {
                let typical = newDiffs.percentile(0.5)
                if typical > 1.0 / 255 && diff.changedFraction < thresholds.localChangeFraction
                    && diff.meanAbsDiff < typical * 0.25 {
                    partial = true
                    return true
                }
            }
            return false
        }()

        if isRepeat {
            repeatRun += 1
            // A static picture (menu, pause) is still refreshed at the content
            // cadence so downstream timing never starves; such refreshes are
            // flagged so they are never interpolated against.
            if let period = contentPeriod, let lc = lastContentTime, sampleTime - lc >= period * 4 {
                stats.heldStatic += 1
                lastContentTime = sampleTime
                return Decision(keep: true, contentTime: sampleTime, reason: "static-hold")
            }
            stats.repeats += 1
            if partial { stats.partialRepeats += 1 }
            return Decision(keep: false, contentTime: lastContentTime ?? sampleTime, reason: "repeat")
        }

        var contentTime = sampleTime
        var reason = "new"
        if let lc = lastContentTime, let period = contentPeriod {
            // The picture changed after the previous transport sample and no later
            // than this one: clamp the cadence prediction into that window.
            let predicted = lc + period
            let lower = (lastSampleTime ?? lc) + 1e-4
            if predicted >= lower && predicted <= sampleTime && abs(predicted - sampleTime) < period * 0.5 {
                contentTime = predicted
                reason = "cadence"
            }
        }
        if let lc = lastContentTime {
            let d = contentTime - lc
            if d > 0 && d < 0.25 { keptIntervals.add(d) }
        }
        lastContentTime = contentTime
        repeatRun = 0
        stats.kept += 1
        if let diff = difference, diff.meanAbsDiff > thresholds.meanAbsDiff { newDiffs.add(diff.meanAbsDiff) }
        return Decision(keep: true, contentTime: contentTime, reason: reason)
    }
}

/// Decides whether frame generation should run for a content/output rate pair.
/// A 60 fps Remote Play stream on a 60 Hz display is passed through untouched;
/// a 30 fps game inside a 60 Hz capture is interpolated.
public enum FrameGenerationMode: String, Sendable, CaseIterable, Codable {
    case auto = "Auto"
    case on = "Always"
    case off = "Off (pass-through)"
}

public func shouldInterpolate(contentRate: Double, outputRate: Double, mode: FrameGenerationMode) -> Bool {
    switch mode {
    case .off: return false
    case .on: return contentRate > 0 && outputRate > contentRate * 1.05
    case .auto: return contentRate > 0 && outputRate / contentRate >= 1.45
    }
}
