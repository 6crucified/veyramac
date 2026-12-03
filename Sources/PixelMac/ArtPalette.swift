// SPDX-License-Identifier: GPL-3.0-only
// A game page's theme: the two main colours of its artwork, turned into a
// dark gradient behind the page.
import AppKit
import SwiftUI

struct ArtPalette: Equatable {
    var primary: Color
    var secondary: Color

    private static let cache = NSCache<NSURL, Box>()
    private final class Box { let value: ArtPalette; init(_ v: ArtPalette) { value = v } }

    /// Downloads (through the shared URL cache) and analyses the image.
    static func load(_ url: URL) async -> ArtPalette? {
        if let hit = cache.object(forKey: url as NSURL) { return hit.value }
        guard let (data, _) = try? await URLSession.shared.data(from: url),
              let image = NSImage(data: data)?.cgImage(forProposedRect: nil, context: nil, hints: nil),
              let palette = dominant(in: image) else { return nil }
        cache.setObject(Box(palette), forKey: url as NSURL)
        return palette
    }

    /// The most present colourful colour, then the most present one with a
    /// clearly different hue (or a darker take on the first). Greys and near
    /// black/white count less: they make a flat theme.
    static func dominant(in image: CGImage) -> ArtPalette? {
        let side = 40
        var px = [UInt8](repeating: 0, count: side * side * 4)
        guard let ctx = CGContext(data: &px, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side * 4,
                                  space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        ctx.interpolationQuality = .medium
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: side, height: side))

        struct Bin { var r = 0.0, g = 0.0, b = 0.0, n = 0.0, w = 0.0 }
        var bins: [Int: Bin] = [:]
        for i in stride(from: 0, to: px.count, by: 4) where px[i + 3] > 200 {
            let r = Double(px[i]) / 255, g = Double(px[i + 1]) / 255, b = Double(px[i + 2]) / 255
            let mx = max(r, g, b), mn = min(r, g, b)
            let sat = mx == 0 ? 0 : (mx - mn) / mx
            let weight = 0.15 + sat * (mx > 0.12 && mx < 0.97 ? 1 : 0.3)
            let key = (Int(r * 7) << 6) | (Int(g * 7) << 3) | Int(b * 7)
            var bin = bins[key, default: Bin()]
            bin.r += r; bin.g += g; bin.b += b; bin.n += 1; bin.w += weight
            bins[key] = bin
        }
        let ranked = bins.values.sorted { $0.w > $1.w }.map { b in NSColor(srgbRed: b.r / b.n, green: b.g / b.n, blue: b.b / b.n, alpha: 1) }
        guard let first = ranked.first else { return nil }
        let second = ranked.dropFirst().first { hueDistance($0, first) > 0.12 && $0.saturationComponent > 0.2 }
            ?? first.blended(withFraction: 0.35, of: .white) ?? first
        return ArtPalette(primary: Color(nsColor: vivid(first)), secondary: Color(nsColor: vivid(second)))
    }

    /// Same hue, pushed to a bright, saturated but not neon tone, so the theme
    /// reads as colour (not mud) yet stays calm enough to fade smoothly.
    static func vivid(_ c: NSColor) -> NSColor {
        let c = c.usingColorSpace(.sRGB) ?? c
        let s = c.saturationComponent < 0.08 ? c.saturationComponent : min(max(c.saturationComponent, 0.55), 0.85)
        return NSColor(hue: c.hueComponent, saturation: s, brightness: min(max(c.brightnessComponent, 0.7), 0.88), alpha: 1)
    }

    private static func hueDistance(_ a: NSColor, _ b: NSColor) -> CGFloat {
        let d = abs(a.hueComponent - b.hueComponent)
        return min(d, 1 - d)
    }
}

/// The page's theme: soft light in the artwork's colours over the whole
/// page, fading into the app background. Only wide, smooth gradients: no
/// shape has an edge you can see.
struct ThemeBackground: View {
    let palette: ArtPalette?
    var body: some View {
        GeometryReader { g in
            let r = max(g.size.width, g.size.height)
            ZStack {
                V.bg
                if let p = palette {
                    LinearGradient(stops: [.init(color: p.primary.opacity(0.42), location: 0),
                                           .init(color: p.secondary.opacity(0.26), location: 0.45),
                                           .init(color: p.secondary.opacity(0.10), location: 0.8),
                                           .init(color: .clear, location: 1)],
                                   startPoint: .top, endPoint: .bottom)
                    RadialGradient(colors: [p.secondary.opacity(0.38), p.secondary.opacity(0.12), .clear],
                                   center: .topTrailing, startRadius: 0, endRadius: r * 0.85)
                    RadialGradient(colors: [p.primary.opacity(0.30), p.primary.opacity(0.08), .clear],
                                   center: .bottomLeading, startRadius: 0, endRadius: r * 0.9)
                }
            }
            .frame(width: g.size.width, height: g.size.height)
        }
        .animation(.easeOut(duration: 0.5), value: palette)
        .allowsHitTesting(false)
    }
}
