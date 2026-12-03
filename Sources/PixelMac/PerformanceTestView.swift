// SPDX-License-Identifier: GPL-3.0-only
// "Test" pane: runs PerformanceTest and answers Yes/No for 60 fps + 4K output.
import SwiftUI
import PixelCore
import PixelEngine
import PixelGPU

/// Test state lives outside AppModel so its progress ticks (10 per second) do
/// not redraw every other pane.
@MainActor
final class PerformanceTestModel: ObservableObject {
    enum Phase: Equatable {
        case idle
        case running(PerformanceTestProgress)
        case done(PerformanceTestReport)
        case failed(String)
    }
    @Published var phase: Phase = .idle
    private var test: PerformanceTest?

    var isRunning: Bool { if case .running = phase { return true }; return false }

    func start(settings: EngineSettings) {
        guard !isRunning else { return }
        let t: PerformanceTest
        var o = PerformanceTest.Options()
        o.preferAppleAI = settings.generator == .appleAI
        o.aiUpscaling = settings.upscaling == .ai
        do { t = try PerformanceTest(options: o) } catch { phase = .failed(error.localizedDescription); return }
        test = t
        phase = .running(PerformanceTestProgress(phase: "Starting…", fraction: 0, currentPairMs: 0))
        // The model lives as long as the app, so strong captures are fine.
        Thread.detachNewThread {
            let result = Result { try t.run { p in Task { @MainActor in
                if case .running = self.phase { self.phase = .running(p) }
            } } }
            Task { @MainActor in
                self.test = nil
                switch result {
                case .success(let r): self.phase = .done(r)
                case .failure(PerformanceTest.TestError.cancelled): self.phase = .idle
                case .failure(let e): self.phase = .failed(e.localizedDescription)
                }
            }
        }
    }

    func cancel() { test?.cancel() }
}

struct PerformanceTestView: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var test: PerformanceTestModel
    private let target = PerformanceTarget()

    var body: some View {
        VPage(title: "Benchmark", subtitle: "Can this Mac boost to 60 fps and upscale to 4K?") {
            intro
            switch test.phase {
            case .idle: EmptyView()
            case .running(let p): running(p)
            case .done(let r): result(r)
            case .failed(let e):
                Label("The test could not run: \(e)", systemImage: "exclamationmark.triangle").foregroundStyle(V.danger)
            }
        }
    }

    private var intro: some View {
        VCard {
            VStack(alignment: .leading, spacing: 14) {
                Text("The test runs Pixel's full pipeline exactly as it streams, for about 35 seconds: 1080p 30 fps video in, a generated picture between every pair, and every output picture upscaled to \(target.outputWidth)×\(target.outputHeight) with \(model.settings.upscaling == .ai && PerformanceTest.aiUpscalingAvailable ? "AI Super Resolution" : "bilinear scaling"). It tries each quality mode\(PerformanceTest.appleAIAvailable ? " and Apple AI frame generation" : ""), then keeps streaming for 20 s to catch slowdowns as the Mac heats up. It counts every picture that would miss its refresh. Your fans may spin up.")
                    .font(V.body).foregroundStyle(V.text2)
                    .fixedSize(horizontal: false, vertical: true)
                HStack(spacing: 12) {
                    if test.isRunning {
                        Button { test.cancel() } label: { Label("Cancel", systemImage: "xmark") }.buttonStyle(VButton(.secondary))
                    } else {
                        Button { test.start(settings: model.settings) } label: {
                            Label(isDone ? "Run Again" : "Run Test", systemImage: "speedometer")
                        }
                        .buttonStyle(VButton(.primary))
                        .disabled(model.isRunning || model.isBusy)
                    }
                    if model.isRunning && !test.isRunning {
                        Text("Stop the stream first, so it does not share the GPU with the test.")
                            .font(V.small).foregroundStyle(V.text3)
                    }
                }
            }
        }
    }

    private var isDone: Bool { if case .done = test.phase { return true }; return false }

    private func running(_ p: PerformanceTestProgress) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ProgressView(value: p.fraction) {
                Text(p.phase)
            } currentValueLabel: {
                Text(p.currentPairMs > 0
                     ? String(format: "%.0f %% · busiest stage at %.0f %% of its deadline", p.fraction * 100, p.currentPairMs / target.pairBudgetMs * 100)
                     : String(format: "%.0f %%", p.fraction * 100))
                    .monospacedDigit()
            }
        }
    }

    private func result(_ r: PerformanceTestReport) -> some View {
        let v = r.verdict
        let color: Color = v.possible ? V.accent : V.danger
        return VStack(alignment: .leading, spacing: 16) {
            HStack(alignment: .center, spacing: 16) {
                Image(systemName: v.possible ? "checkmark.circle.fill" : "xmark.circle.fill")
                    .font(.system(size: 54)).foregroundStyle(color)
                VStack(alignment: .leading, spacing: 4) {
                    Text(v.possible ? "Yes" : "No").font(.system(size: 40, weight: .bold)).foregroundStyle(color)
                    Text(v.possible
                         ? "This Mac can boost to \(Int(target.outputFPS)) fps and upscale to 4K\(v.recommendedQuality.map { $0 == PerformanceTestReport.appleAILabel ? " with Apple AI frame generation" : " in \($0) mode" } ?? "")."
                         : "This Mac cannot reliably boost to \(Int(target.outputFPS)) fps while upscaling to 4K.")
                        .font(.headline)
                    Text("Upscaling: \(r.upscaler)").font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(color.opacity(0.08), in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(color.opacity(0.25)))

            ForEach(v.reasons, id: \.self) { Label($0, systemImage: "info.circle").fixedSize(horizontal: false, vertical: true) }
            if let s = r.standardUpscaling {
                Label(r.standardUpscalingFits
                      ? String(format: "With standard (bilinear) 4K upscaling instead of AI it fits: %@ mode, busiest stage at %.0f %% of its deadline.", s.quality, s.pairMsP95 / target.pairBudgetMs * 100)
                      : String(format: "Standard (bilinear) 4K upscaling does not fit either (%@ mode, busiest stage at %.0f %% of its deadline).", s.quality, s.pairMsP95 / target.pairBudgetMs * 100),
                      systemImage: r.standardUpscalingFits ? "checkmark.circle" : "xmark.circle")
                    .foregroundStyle(r.standardUpscalingFits ? V.accent : V.text2)
                    .fixedSize(horizontal: false, vertical: true)
                if r.standardUpscalingFits, let q = QualityMode(rawValue: s.quality) {
                    Button("Use standard upscaling in \(q.rawValue) mode") {
                        model.settings.upscaling = .standard; model.settings.quality = q; model.settings.generator = .opticalFlow
                    }.buttonStyle(VButton(.secondary))
                }
            }
            if !r.has4KDisplay {
                Label("No 4K display is connected\(r.largestDisplay.map { " (largest: \($0.width)×\($0.height))" } ?? ""). Connect one to see 4K output.",
                      systemImage: "display").foregroundStyle(V.warn)
            }

            LazyVGrid(columns: [GridItem(.adaptive(minimum: 150), spacing: 12)], spacing: 12) {
                Tile("Busiest stage", String(format: "%.0f %%", min(v.budgetShare, 9.99) * 100), "of its deadline (worst case)")
                if let best = r.sweep.first(where: { $0.quality == (v.recommendedQuality ?? r.sustained?.quality) }) {
                    Tile("Generation", ms(best.generationMsP95), String(format: "of %.1f ms per source frame", target.pairBudgetMs))
                    Tile("4K upscale", ms(best.presentMsP95), String(format: "of %.1f ms deadline", r.target.upscaleBudgetMs))
                }
                if let s = r.sustained {
                    Tile("Missed frames", String(format: "%.1f %%", s.missedFraction * 100), "over \(Int(s.seconds)) s (\(s.quality))")
                    Tile("Heat slowdown", s.slowdown > 1.005 ? String(format: "+%.0f %%", (s.slowdown - 1) * 100) : "none", "thermal \(r.peakThermal)")
                }
                Tile("GPU", r.gpuName.replacingOccurrences(of: "Apple ", with: ""), String(format: "%.0f s test", r.seconds))
            }

            VSection(title: "Frame generation modes") {
                Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 6) {
                    GridRow {
                        Text("Mode").bold(); Text("Generation p95").bold(); Text("4K upscale p95").bold(); Text("Missed").bold(); Text("Fits").bold()
                    }
                    ForEach(r.sweep, id: \.quality) { m in
                        let fits = m.fits(r.target, slowdown: v.slowdown)
                        GridRow {
                            Text(m.quality)
                            Text(ms(m.generationMsP95, 1) + String(format: " / %.1f", target.pairBudgetMs)).monospacedDigit()
                            Text(ms(m.presentMsP95, 1) + String(format: " / %.1f", r.target.upscaleBudgetMs)).monospacedDigit()
                            Text(String(format: "%.1f %%", m.missedFraction * 100)).monospacedDigit()
                            Image(systemName: fits ? "checkmark" : "xmark").foregroundStyle(fits ? V.accent : V.danger)
                        }
                    }
                }
                .font(V.body)
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            if v.recommendedQuality == PerformanceTestReport.appleAILabel, model.settings.generator != .appleAI {
                Button("Use Apple AI frame generation") { model.settings.generator = .appleAI }.buttonStyle(VButton(.primary))
            } else if let q = v.recommendedQuality.flatMap(QualityMode.init(rawValue:)),
                      model.settings.quality != q || model.settings.generator != .opticalFlow {
                Button("Use \(q.rawValue) Mode") { model.settings.quality = q; model.settings.generator = .opticalFlow }.buttonStyle(VButton(.primary))
            }
            if r.upscaleIsAI, model.settings.upscaling != .ai {
                Button("Turn on AI Super Resolution") { model.settings.upscaling = .ai }.buttonStyle(VButton(.secondary))
            }
            Text("A Yes means both stages stay under \(Int(target.maxBudgetShare * 100)) % of their deadline at the 95th percentile (the same limit the engine uses while streaming) and at most \(Int(target.maxMissedFraction * 100)) % of frames miss. Generation and upscaling run at the same time, paced like a real stream.")
                .font(V.small).foregroundStyle(V.text3).fixedSize(horizontal: false, vertical: true)
        }
    }
}
