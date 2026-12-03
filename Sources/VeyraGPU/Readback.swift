// SPDX-License-Identifier: GPL-3.0-only
// GPU -> CPU copies for tests, benchmarks and offline export. Never used on
// the live path.
import CoreVideo
import Foundation
import Metal

public extension MetalContext {
    /// Raw bytes of a 2D texture (any format), tightly packed rows.
    func readback(_ tex: MTLTexture, bytesPerPixel: Int) throws -> [UInt8] {
        let row = tex.width * bytesPerPixel
        let len = row * tex.height
        guard let buf = device.makeBuffer(length: len, options: .storageModeShared),
              let cb = processingQueue.makeCommandBuffer(), let blit = cb.makeBlitCommandEncoder() else {
            throw GPUError.resource("readback")
        }
        blit.copy(from: tex, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(),
                  sourceSize: MTLSize(width: tex.width, height: tex.height, depth: 1),
                  to: buf, destinationOffset: 0, destinationBytesPerRow: row, destinationBytesPerImage: len)
        blit.endEncoding()
        cb.commit(); cb.waitUntilCompleted()
        return [UInt8](UnsafeBufferPointer(start: buf.contents().assumingMemoryBound(to: UInt8.self), count: len))
    }

    /// rgba8 texture -> BGRA bytes (matches CVPixelBuffer BGRA layout).
    func readbackBGRA(_ tex: MTLTexture) throws -> [UInt8] {
        var b = try readback(tex, bytesPerPixel: 4)
        var i = 0
        while i < b.count { b.swapAt(i, i + 2); i += 4 }
        return b
    }

    /// rgba32Float / rg32Float texture -> float components.
    func readbackFloats(_ tex: MTLTexture) throws -> [Float] {
        let comps = tex.pixelFormat == .rgba32Float ? 4 : tex.pixelFormat == .rg32Float ? 2 : 1
        let bytes = try readback(tex, bytesPerPixel: comps * 4)
        return bytes.withUnsafeBytes { Array($0.bindMemory(to: Float.self)) }
    }

    /// Copies an rgba8 texture into a new BGRA CVPixelBuffer (for video export).
    func pixelBuffer(from tex: MTLTexture, pool: CVPixelBufferPool) throws -> CVPixelBuffer {
        var pbOut: CVPixelBuffer?
        CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pbOut)
        guard let pb = pbOut else { throw GPUError.resource("pixel buffer") }
        let bgra = try readbackBGRA(tex)
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        let row = CVPixelBufferGetBytesPerRow(pb)
        let base = CVPixelBufferGetBaseAddress(pb)!.assumingMemoryBound(to: UInt8.self)
        bgra.withUnsafeBufferPointer { src in
            for y in 0..<tex.height { memcpy(base + y * row, src.baseAddress! + y * tex.width * 4, tex.width * 4) }
        }
        return pb
    }
}
