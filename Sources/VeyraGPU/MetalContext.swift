// SPDX-License-Identifier: GPL-3.0-only
import CoreVideo
import Foundation
import Metal
import VeyraCore

public enum GPUError: LocalizedError {
    case noDevice
    case compile(String)
    case resource(String)
    case unsupportedFormat(String)

    public var errorDescription: String? {
        switch self {
        case .noDevice: return "No Metal device available"
        case .compile(let s): return "Metal shader compilation failed: \(s)"
        case .resource(let s): return "GPU resource allocation failed: \(s)"
        case .unsupportedFormat(let s): return "Unsupported pixel format: \(s)"
        }
    }
}

/// Device, queues, compiled pipelines and the CoreVideo texture cache.
public final class MetalContext: @unchecked Sendable {
    public let device: MTLDevice
    /// Ingest + motion estimation.
    public let processingQueue: MTLCommandQueue
    /// Synthesis + presentation (kept separate so a long motion pass never delays a vsync).
    public let presentQueue: MTLCommandQueue
    public let library: MTLLibrary
    public let textureCache: CVMetalTextureCache
    private var pipelines: [String: MTLComputePipelineState] = [:]
    private let lock = NSLock()

    public static let shared: Result<MetalContext, Error> = Result { try MetalContext() }

    public init(device: MTLDevice? = MTLCreateSystemDefaultDevice()) throws {
        guard let device else { throw GPUError.noDevice }
        self.device = device
        guard let pq = device.makeCommandQueue(maxCommandBufferCount: 16),
              let rq = device.makeCommandQueue(maxCommandBufferCount: 16) else { throw GPUError.resource("command queue") }
        pq.label = "veyra.processing"
        rq.label = "veyra.present"
        processingQueue = pq
        presentQueue = rq
        let opts = MTLCompileOptions()
        if #available(macOS 15.0, *) { opts.mathMode = .fast } else { opts.fastMathEnabled = true }
        opts.languageVersion = .version3_1
        do {
            library = try device.makeLibrary(source: ShaderSource.all, options: opts)
        } catch {
            throw GPUError.compile("\(error)")
        }
        var cache: CVMetalTextureCache?
        CVMetalTextureCacheCreate(nil, nil, device, nil, &cache)
        guard let cache else { throw GPUError.resource("CVMetalTextureCache") }
        textureCache = cache
        Log.gpu.info("Metal ready on \(device.name, privacy: .public)")
    }

    public func pipeline(_ name: String) throws -> MTLComputePipelineState {
        lock.lock(); defer { lock.unlock() }
        if let p = pipelines[name] { return p }
        guard let fn = library.makeFunction(name: name) else { throw GPUError.compile("missing function \(name)") }
        let p = try device.makeComputePipelineState(function: fn)
        pipelines[name] = p
        return p
    }

    public func makeTexture(_ format: MTLPixelFormat, _ w: Int, _ h: Int, label: String,
                            usage: MTLTextureUsage = [.shaderRead, .shaderWrite]) throws -> MTLTexture {
        let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: format, width: max(1, w), height: max(1, h), mipmapped: false)
        d.usage = usage
        d.storageMode = .private
        guard let t = device.makeTexture(descriptor: d) else { throw GPUError.resource(label) }
        t.label = label
        return t
    }

    /// Zero-copy Metal view of one plane of an IOSurface-backed pixel buffer.
    public func texture(from pb: CVPixelBuffer, plane: Int, format: MTLPixelFormat,
                        writable: Bool = false) -> (MTLTexture, CVMetalTexture)? {
        let planar = CVPixelBufferIsPlanar(pb)
        let w = planar ? CVPixelBufferGetWidthOfPlane(pb, plane) : CVPixelBufferGetWidth(pb)
        let h = planar ? CVPixelBufferGetHeightOfPlane(pb, plane) : CVPixelBufferGetHeight(pb)
        var cvTex: CVMetalTexture?
        let usage: MTLTextureUsage = writable ? [.shaderRead, .shaderWrite] : [.shaderRead]
        let attrs = [kCVMetalTextureUsage: NSNumber(value: usage.rawValue)] as CFDictionary
        let r = CVMetalTextureCacheCreateTextureFromImage(nil, textureCache, pb, attrs, format, w, h, plane, &cvTex)
        guard r == kCVReturnSuccess, let cvTex, let tex = CVMetalTextureGetTexture(cvTex) else { return nil }
        return (tex, cvTex)
    }

    public func flushTextureCache() { CVMetalTextureCacheFlush(textureCache, 0) }
}

extension MTLComputeCommandEncoder {
    /// Dispatches a 2D grid with non-uniform threadgroups.
    func dispatch2D(_ p: MTLComputePipelineState, _ w: Int, _ h: Int) {
        setComputePipelineState(p)
        let tw = p.threadExecutionWidth
        let th = max(1, p.maxTotalThreadsPerThreadgroup / tw / 2)
        dispatchThreads(MTLSize(width: w, height: h, depth: 1),
                        threadsPerThreadgroup: MTLSize(width: tw, height: min(th, 8), depth: 1))
    }

    func dispatch1D(_ p: MTLComputePipelineState, _ n: Int, group: Int = 256) {
        setComputePipelineState(p)
        dispatchThreads(MTLSize(width: n, height: 1, depth: 1),
                        threadsPerThreadgroup: MTLSize(width: min(group, p.maxTotalThreadsPerThreadgroup), height: 1, depth: 1))
    }
}
