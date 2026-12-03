// SPDX-License-Identifier: GPL-3.0-only
// Live frame-rate graph (testing/development): pink = distinct pictures the
// source really produces, green = pictures Pixel shows (real + generated).
import SwiftUI
import PixelEngine

/// The last 30 s of frame rates, one sample per metrics update (4 Hz).
@MainActor
final class FPSHistory: ObservableObject {
    static let capacity = 120
    @Published private(set) var source: [Double] = []
    @Published private(set) var output: [Double] = []

    func add(_ m: EngineMetrics) {
        source.append(m.contentFPS)
        output.append(m.outputFPS)
        if source.count > Self.capacity { source.removeFirst(source.count - Self.capacity) }
        if output.count > Self.capacity { output.removeFirst(output.count - Self.capacity) }
    }

    func reset() { source.removeAll(); output.removeAll() }
}

enum FPSColors {
    static let source = Color(red: 1.0, green: 0.42, blue: 0.72)     // pink
    static let output = V.accent                                     // green
}

struct FPSMeter: View {
    @ObservedObject var history: FPSHistory
    let live: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 18) {
                reading("Source", history.source.last, FPSColors.source)
                reading("Pixel", history.output.last, FPSColors.output)
                Spacer(minLength: 0)
                Text("30 s").font(V.small).foregroundStyle(V.text3)
            }
            FPSGraph(source: history.source, output: history.output)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .padding(.horizontal, 16).padding(.vertical, 12)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
        .opacity(live ? 1 : 0.55)
    }

    private func reading(_ label: String, _ v: Double?, _ tint: Color) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Circle().fill(tint).frame(width: 7, height: 7).alignmentGuide(.firstTextBaseline) { $0[.bottom] }
            Text(label.uppercased()).font(V.caps).tracking(1).foregroundStyle(V.text3)
            Text(live ? v.map { String(format: "%.1f", $0) } ?? "—" : "—")
                .font(V.number(18)).foregroundStyle(tint)
                .monospacedDigit()
            Text("fps").font(V.small).foregroundStyle(V.text3)
        }
    }
}

/// Two lines over a fixed 30 s window, newest on the right; grid at 30 and 60 fps.
struct FPSGraph: View {
    let source: [Double]
    let output: [Double]

    var body: some View {
        Canvas { ctx, size in
            let top = max(70, ((source + output).max() ?? 0) * 1.1)
            func y(_ v: Double) -> CGFloat { size.height - CGFloat(min(v, top) / top) * size.height }
            let step = size.width / CGFloat(FPSHistory.capacity - 1)

            for g in [30.0, 60.0] where g < top {
                var p = Path()
                p.move(to: CGPoint(x: 0, y: y(g)))
                p.addLine(to: CGPoint(x: size.width, y: y(g)))
                ctx.stroke(p, with: .color(V.line), style: StrokeStyle(lineWidth: 1, dash: [3, 4]))
                ctx.draw(Text("\(Int(g))").font(.system(size: 9, weight: .medium, design: .monospaced)).foregroundColor(V.text3),
                         at: CGPoint(x: 2, y: y(g) - 2), anchor: .bottomLeading)
            }

            func line(_ values: [Double], _ color: Color) {
                guard values.count > 1 else { return }
                let x0 = size.width - CGFloat(values.count - 1) * step
                var p = Path()
                for (i, v) in values.enumerated() {
                    let pt = CGPoint(x: x0 + CGFloat(i) * step, y: y(v))
                    if i == 0 { p.move(to: pt) } else { p.addLine(to: pt) }
                }
                ctx.stroke(p, with: .color(color), style: StrokeStyle(lineWidth: 1.8, lineCap: .round, lineJoin: .round))
            }
            line(source, FPSColors.source)
            line(output, FPSColors.output)
        }
        .overlay(Rectangle().fill(V.line).frame(height: 1), alignment: .bottom)
    }
}
