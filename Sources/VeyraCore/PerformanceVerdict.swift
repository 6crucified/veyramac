// SPDX-License-Identifier: GPL-3.0-only
// Yes/No decision for the performance test: can this Mac interpolate a
// 1080p30 source to 60 fps and upscale every output picture to 4K in real time?
import Foundation

/// What the test checks for.
public struct PerformanceTarget: Sendable, Equatable {
    public var sourceWidth = 1920
    public var sourceHeight = 1080
    public var sourceFPS = 30.0
    public var outputFPS = 60.0
    public var outputWidth = 3840
    public var outputHeight = 2160
    /// Share of each deadline a stage may use at p95: generation per source
    /// period, upscale + present per output refresh. 0.75 is the live engine's
    /// own limit (above it, it drops AI upscaling to avoid stutter), so a Yes
    /// means the engine will keep running this configuration.
    public var maxBudgetShare = 0.75
    /// Missed deadlines (late source pictures + late output refreshes) allowed.
    public var maxMissedFraction = 0.01
    /// Refreshes each AI upscale may take: AI upscaling runs pipelined this
    /// many refreshes deep (`PipelinedUpscaler`), 1 = synchronous.
    public var upscaleDepth = 1

    public init() {}

    /// One source period. Results are reported as "ms of this period": the
    /// tighter of the two stages, scaled to it (see `QualityMeasurement`).
    public var pairBudgetMs: Double { 1000 / sourceFPS }
    public var outputIntervalMs: Double { 1000 / outputFPS }
    /// Deadline of one 4K upscale: `upscaleDepth` refreshes.
    public var upscaleBudgetMs: Double { outputIntervalMs * Double(max(1, upscaleDepth)) }
    public var limitMs: Double { pairBudgetMs * maxBudgetShare }
    /// Output pictures per source picture (2 at 30 → 60).
    public var outputsPerPair: Int { max(1, Int((outputFPS / sourceFPS).rounded())) }
}

/// Measurement of one configuration, paced like live streaming: source pairs
/// arrive at the source rate and every output picture has its own refresh
/// deadline, with generation and upscaling running concurrently.
///
/// `pairMsP50/P95` are the load of the tighter stage expressed in ms of one
/// source period: max(generation / source period, presentation / output
/// interval) x source period. 25 ms means the busier stage uses 75 % of its
/// deadline.
public struct QualityMeasurement: Sendable, Equatable {
    public var quality: String
    public var pairMsP50: Double
    public var pairMsP95: Double
    public var pairs: Int
    /// Generation (ingest + motion + generated picture), ms from its arrival, p95.
    public var generationMsP95: Double
    /// One output picture: upscale + present, ms from its refresh start, p95.
    public var presentMsP95: Double
    /// Late source pictures and missed output refreshes, 0...1.
    public var missedFraction: Double
    public init(quality: String, pairMsP50: Double, pairMsP95: Double, pairs: Int,
                generationMsP95: Double = 0, presentMsP95: Double = 0, missedFraction: Double = 0) {
        self.quality = quality; self.pairMsP50 = pairMsP50; self.pairMsP95 = pairMsP95; self.pairs = pairs
        self.generationMsP95 = generationMsP95; self.presentMsP95 = presentMsP95; self.missedFraction = missedFraction
    }

    public func fits(_ target: PerformanceTarget, slowdown: Double = 1) -> Bool {
        pairMsP95 * slowdown <= target.limitMs && missedFraction <= target.maxMissedFraction
    }
}

/// Long paced run of one configuration; `windowCostMs` holds the p95 load
/// (same unit as `QualityMeasurement.pairMsP95`) of each one-second window.
public struct SustainedMeasurement: Sendable, Equatable {
    public var quality: String
    public var windowCostMs: [Double]
    public var pairs: Int
    public var seconds: Double
    public var missedFraction: Double
    public init(quality: String, windowCostMs: [Double], pairs: Int, seconds: Double, missedFraction: Double = 0) {
        self.quality = quality; self.windowCostMs = windowCostMs; self.pairs = pairs; self.seconds = seconds
        self.missedFraction = missedFraction
    }

    private func mean(_ s: ArraySlice<Double>) -> Double { s.isEmpty ? 0 : s.reduce(0, +) / Double(s.count) }
    private var quarter: Int { max(1, windowCostMs.count / 4) }
    /// Mean cost in the first and last quarter of the run (before/after heat-up).
    public var earlyCostMs: Double { mean(windowCostMs.prefix(quarter)) }
    public var lateCostMs: Double { mean(windowCostMs.suffix(quarter)) }
    /// How much slower the GPU got by the end (1 = no throttling).
    public var slowdown: Double { earlyCostMs > 0 ? max(1, lateCostMs / earlyCostMs) : 1 }
    public var pairsPerSecond: Double { seconds > 0 ? Double(pairs) / seconds : 0 }
}

public struct PerformanceVerdict: Sendable, Equatable {
    public var possible: Bool
    /// Highest quality mode that fits, if any.
    public var recommendedQuality: String?
    /// Expected worst-case (p95, after heat-up) GPU time per source pair at the recommended mode.
    public var expectedPairMs: Double
    /// expectedPairMs / one source period.
    public var budgetShare: Double
    public var slowdown: Double
    public var reasons: [String]

    /// `sweep` is ordered from highest to lowest quality.
    public static func evaluate(target: PerformanceTarget, sweep: [QualityMeasurement],
                                sustained: SustainedMeasurement?, thermalCritical: Bool) -> PerformanceVerdict {
        var reasons: [String] = []
        let slowdown = sustained?.slowdown ?? 1
        if slowdown > 1.15 {
            reasons.append(String(format: "The GPU slowed down by %.0f %% under sustained load (heat).", (slowdown - 1) * 100))
        }
        // Worst case for each mode = short-run p95 scaled by the sustained slowdown.
        let pick = sweep.first { $0.fits(target, slowdown: slowdown) }
        let shown = pick ?? sweep.min { $0.pairMsP95 < $1.pairMsP95 }
        let expected = (shown?.pairMsP95 ?? .infinity) * slowdown
        var possible = pick != nil
        if sweep.isEmpty {
            possible = false
            reasons.append("No measurement completed.")
        } else if let pick {
            reasons.append(String(format: "%@: generation takes %.1f ms of each %.1f ms source frame and 4K upscaling %.1f ms of its %.1f ms deadline (worst case, both running at once); %.1f %% of deadlines missed.",
                                  pick.quality, pick.generationMsP95 * slowdown, target.pairBudgetMs, pick.presentMsP95 * slowdown,
                                  target.upscaleBudgetMs, pick.missedFraction * 100))
        } else if let shown {
            reasons.append(String(format: "Even the best option, %@, needs %.1f ms of each %.1f ms source frame for generation and %.1f ms of its %.1f ms deadline for 4K upscaling (limit %.0f %% of each), missing %.1f %% of deadlines.",
                                  shown.quality, shown.generationMsP95 * slowdown, target.pairBudgetMs, shown.presentMsP95 * slowdown,
                                  target.upscaleBudgetMs, target.maxBudgetShare * 100, shown.missedFraction * 100))
        }
        if let s = sustained, pick?.quality == s.quality, s.missedFraction > target.maxMissedFraction {
            possible = false
            reasons.append(String(format: "Over the long run %.1f %% of deadlines were missed (visible stutter); at most %.0f %% is acceptable.",
                                  s.missedFraction * 100, target.maxMissedFraction * 100))
        }
        if thermalCritical {
            possible = false
            reasons.append("The Mac reached a critical thermal state during the test.")
        }
        return PerformanceVerdict(possible: possible, recommendedQuality: possible ? pick?.quality : nil,
                                  expectedPairMs: expected, budgetShare: expected / target.pairBudgetMs,
                                  slowdown: slowdown, reasons: reasons)
    }
}
