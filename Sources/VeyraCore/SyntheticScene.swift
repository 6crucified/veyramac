// SPDX-License-Identifier: GPL-3.0-only
// Deterministic moving test scene with exact ground truth at any instant:
// a panning textured background and an opaque textured object moving the
// other way (so there are real occlusions and disocclusions). Positions are
// integers at every half frame, so the true midpoint picture is rendered
// exactly and interpolation quality can be measured (PSNR) without a
// reference implementation.
import CoreVideo
import Foundation

public struct SyntheticScene: Sendable {
    public var width: Int
    public var height: Int
    /// Motion per source frame in pixels; use even numbers for exact midpoints.
    public var cameraStep: (x: Int, y: Int)
    public var objectStep: (x: Int, y: Int)
    public var objectSize: Int

    private let bgTexture: [UInt32]     // 1024x1024 BGRA
    private let objTexture: [UInt32]    // 256x256 BGRA
    private static let bgSize = 1024, objSize = 256

    public init(width: Int = 1920, height: Int = 1080,
                cameraStep: (x: Int, y: Int) = (24, -8),
                objectStep: (x: Int, y: Int) = (-36, 14),
                objectSize: Int = 320, seed: UInt64 = 7) {
        self.width = width
        self.height = height
        self.cameraStep = cameraStep
        self.objectStep = objectStep
        self.objectSize = objectSize
        var rng = SplitMix(seed: seed)
        bgTexture = SyntheticScene.makeTexture(size: SyntheticScene.bgSize, rng: &rng, shapes: 140, tint: (1.0, 0.9, 0.8))
        objTexture = SyntheticScene.makeTexture(size: SyntheticScene.objSize, rng: &rng, shapes: 30, tint: (0.5, 0.8, 1.2))
    }

    /// Renders the scene at continuous frame time `t` (t = 0, 1, 2 are source
    /// frames; 0.5 is the true midpoint) into a new IOSurface-backed BGRA buffer.
    public func render(at t: Double, pool: CVPixelBufferPool? = nil) -> CVPixelBuffer? {
        var pbOut: CVPixelBuffer?
        if let pool {
            CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pbOut)
        } else {
            let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
                                          kCVPixelBufferMetalCompatibilityKey: true]
            CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA, attrs as CFDictionary, &pbOut)
        }
        guard let pb = pbOut else { return nil }
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        guard let base = CVPixelBufferGetBaseAddress(pb) else { return nil }
        let rowWords = CVPixelBufferGetBytesPerRow(pb) / 4
        let dst = base.assumingMemoryBound(to: UInt32.self)

        let cx = Int((Double(cameraStep.x) * t).rounded()), cy = Int((Double(cameraStep.y) * t).rounded())
        let ox = width / 2 - objectSize / 2 + Int((Double(objectStep.x) * t).rounded()) - objectStep.x
        let oy = height / 2 - objectSize / 2 + Int((Double(objectStep.y) * t).rounded()) - objectStep.y
        let bm = SyntheticScene.bgSize - 1
        let om = SyntheticScene.objSize
        bgTexture.withUnsafeBufferPointer { bg in
            objTexture.withUnsafeBufferPointer { obj in
                for y in 0..<height {
                    let row = dst + y * rowWords
                    let by = ((y + cy) & bm) * SyntheticScene.bgSize
                    let inObjY = y >= oy && y < oy + objectSize
                    let objRow = inObjY ? ((y - oy) * om / objectSize) * om : 0
                    for x in 0..<width {
                        if inObjY && x >= ox && x < ox + objectSize {
                            row[x] = obj[objRow + (x - ox) * om / objectSize]
                        } else {
                            row[x] = bg[by + ((x + cx) & bm)]
                        }
                    }
                }
            }
        }
        return pb
    }

    private static func makeTexture(size: Int, rng: inout SplitMix, shapes: Int, tint: (Double, Double, Double)) -> [UInt32] {
        // Smooth value noise base + random hard-edged rectangles/discs (game-like edges).
        var r = [Float](repeating: 0, count: size * size)
        var g = r, b = r
        let cell = 32
        let gridN = size / cell + 2
        var lattice = [Float](repeating: 0, count: gridN * gridN * 3)
        for i in 0..<lattice.count { lattice[i] = Float(rng.nextUnit()) }
        for y in 0..<size {
            let gy = y / cell, fy = Float(y % cell) / Float(cell)
            let sy = fy * fy * (3 - 2 * fy)
            for x in 0..<size {
                let gx = x / cell, fx = Float(x % cell) / Float(cell)
                let sx = fx * fx * (3 - 2 * fx)
                for c in 0..<3 {
                    func L(_ a: Int, _ b: Int) -> Float { lattice[((b % gridN) * gridN + (a % gridN)) * 3 + c] }
                    let v = (L(gx, gy) * (1 - sx) + L(gx + 1, gy) * sx) * (1 - sy) + (L(gx, gy + 1) * (1 - sx) + L(gx + 1, gy + 1) * sx) * sy
                    let i = y * size + x
                    if c == 0 { r[i] = v } else if c == 1 { g[i] = v } else { b[i] = v }
                }
            }
        }
        for _ in 0..<shapes {
            let w = 8 + Int(rng.nextUnit() * 90), h = 8 + Int(rng.nextUnit() * 90)
            let x0 = Int(rng.nextUnit() * Double(size)), y0 = Int(rng.nextUnit() * Double(size))
            let col = (Float(rng.nextUnit()), Float(rng.nextUnit()), Float(rng.nextUnit()))
            let disc = rng.nextUnit() < 0.4
            for yy in 0..<h { for xx in 0..<w {
                if disc {
                    let dx = Float(xx) - Float(w) / 2, dy = Float(yy) - Float(h) / 2
                    if dx * dx / Float(w * w / 4) + dy * dy / Float(h * h / 4) > 1 { continue }
                }
                let i = ((y0 + yy) % size) * size + (x0 + xx) % size
                r[i] = col.0; g[i] = col.1; b[i] = col.2
            } }
        }
        return (0..<size * size).map { i in
            func q(_ v: Float, _ k: Double) -> UInt32 { UInt32(max(0, min(255, Double(v) * 255 * k))) }
            return q(b[i], tint.2) | (q(g[i], tint.1) << 8) | (q(r[i], tint.0) << 16) | (0xFF << 24)
        }
    }
}

/// Small deterministic PRNG (SplitMix64).
public struct SplitMix: Sendable {
    private var state: UInt64
    public init(seed: UInt64) { state = seed }
    public mutating func next() -> UInt64 {
        state &+= 0x9E3779B97F4A7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58476D1CE4E5B9
        z = (z ^ (z >> 27)) &* 0x94D049BB133111EB
        return z ^ (z >> 31)
    }
    public mutating func nextUnit() -> Double { Double(next() >> 11) / Double(1 << 53) }
}

/// Peak signal-to-noise ratio between two BGRA buffers (RGB only), dB.
/// `border` excludes an edge band where content enters/leaves the frame.
public func psnrBGRA(_ a: [UInt8], _ b: [UInt8], width: Int, height: Int, border: Int = 32) -> Double {
    var se: Double = 0
    var n = 0
    for y in border..<(height - border) {
        for x in border..<(width - border) {
            let i = (y * width + x) * 4
            for c in 0..<3 {
                let d = Double(Int(a[i + c]) - Int(b[i + c]))
                se += d * d
            }
            n += 3
        }
    }
    let mse = se / Double(max(n, 1))
    return mse == 0 ? 99 : 10 * log10(255 * 255 / mse)
}

public func pixelBytesBGRA(_ pb: CVPixelBuffer) -> [UInt8] {
    CVPixelBufferLockBaseAddress(pb, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
    let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
    let row = CVPixelBufferGetBytesPerRow(pb)
    let base = CVPixelBufferGetBaseAddress(pb)!.assumingMemoryBound(to: UInt8.self)
    var out = [UInt8](repeating: 0, count: w * h * 4)
    for y in 0..<h { memcpy(&out[y * w * 4], base + y * row, w * 4) }
    return out
}
