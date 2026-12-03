// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import Testing
@testable import PixelCore

private func m(_ q: String, _ p95: Double, missed: Double = 0) -> QualityMeasurement {
    QualityMeasurement(quality: q, pairMsP50: p95 * 0.8, pairMsP95: p95, pairs: 100,
                       generationMsP95: p95 * 0.6, presentMsP95: p95 / 2, missedFraction: missed)
}
private func sustained(_ q: String, early: Double, late: Double, missed: Double = 0) -> SustainedMeasurement {
    let windows = Array(repeating: early, count: 5) + Array(repeating: (early + late) / 2, count: 10) + Array(repeating: late, count: 5)
    return SustainedMeasurement(quality: q, windowCostMs: windows, pairs: 600, seconds: 20, missedFraction: missed)
}

@Suite("Performance test verdict")
struct PerformanceVerdictTests {
    let target = PerformanceTarget()   // 30 -> 60 fps, 4K output, busiest stage <= 75 %: limit 25 ms

    @Test("Fast GPU: Yes at the highest quality that fits")
    func fastGPU() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 9), m("Balanced", 7.5), m("Performance", 3.5)],
                                            sustained: sustained("Quality", early: 7.8, late: 7.7), thermalCritical: false)
        #expect(v.possible)
        #expect(v.recommendedQuality == "Quality")
        #expect(abs(v.budgetShare - 9 / (1000.0 / 30)) < 1e-9)
    }

    @Test("Highest quality too slow: falls back to a lighter mode")
    func fallsBack() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 30), m("Balanced", 20), m("Performance", 8)],
                                            sustained: sustained("Balanced", early: 18, late: 18), thermalCritical: false)
        #expect(v.possible)
        #expect(v.recommendedQuality == "Balanced")
    }

    @Test("Thermal slowdown pushes a borderline mode over the limit")
    func throttling() {
        // Balanced fits cold (20 ms) but the GPU ends 40 % slower: 28 ms > 25.
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 30), m("Balanced", 20), m("Performance", 8)],
                                            sustained: sustained("Balanced", early: 10, late: 14), thermalCritical: false)
        #expect(abs(v.slowdown - 1.4) < 1e-9)
        #expect(v.possible)
        #expect(v.recommendedQuality == "Performance")
    }

    @Test("Slow GPU: No")
    func slowGPU() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 60), m("Balanced", 45), m("Performance", 30)],
                                            sustained: sustained("Performance", early: 28, late: 29, missed: 0.2), thermalCritical: false)
        #expect(!v.possible)
        #expect(v.recommendedQuality == nil)
        #expect(!v.reasons.isEmpty)
    }

    @Test("Critical thermal state: No even when timing fits")
    func critical() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 9)],
                                            sustained: sustained("Quality", early: 8, late: 8), thermalCritical: true)
        #expect(!v.possible)
    }

    @Test("Missed frames over the long run: No")
    func missedLongRun() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 9)],
                                            sustained: sustained("Quality", early: 8, late: 8, missed: 0.03), thermalCritical: false)
        #expect(!v.possible)
    }

    @Test("A mode that misses frames in the sweep does not fit, even with low p95")
    func missedInSweep() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 12, missed: 0.05), m("Balanced", 14)],
                                            sustained: sustained("Balanced", early: 14, late: 14), thermalCritical: false)
        #expect(v.recommendedQuality == "Balanced")
    }

    @Test("65 % load with no missed frames is a Yes (it was a No under the old 50 % rule)")
    func sixtyFivePercent() {
        let v = PerformanceVerdict.evaluate(target: target, sweep: [m("Quality", 21.7)],
                                            sustained: sustained("Quality", early: 21, late: 21.5), thermalCritical: false)
        #expect(v.possible)
    }

    @Test("No measurements: No")
    func empty() {
        #expect(!PerformanceVerdict.evaluate(target: target, sweep: [], sustained: nil, thermalCritical: false).possible)
    }
}
