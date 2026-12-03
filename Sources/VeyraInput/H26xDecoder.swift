// SPDX-License-Identifier: GPL-3.0-only
// Hardware H.264 / HEVC decode of Annex-B access units (Remote Play stream)
// with VideoToolbox. Output pictures are NV12, IOSurface-backed and Metal
// compatible, so they go straight into the GPU ingest pass with no copy.
import CoreMedia
import Foundation
import VeyraCore
import VideoToolbox

public enum VideoCodec: String, Sendable, CaseIterable, Codable {
    case h264 = "H.264"
    case hevc = "HEVC"
}

public final class H26xDecoder: @unchecked Sendable {
    public typealias Output = (CVPixelBuffer, _ submitted: Double, _ decoded: Double, _ userTime: Double, _ tag: Int64) -> Void

    public let codec: VideoCodec
    private var format: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private var paramSets: [Data] = []
    private let output: Output
    private let lock = NSLock()
    public private(set) var decodeErrors = 0

    public init(codec: VideoCodec, output: @escaping Output) {
        self.codec = codec
        self.output = output
    }

    deinit { invalidate() }

    public func invalidate() {
        lock.lock(); defer { lock.unlock() }
        if let s = session { VTDecompressionSessionWaitForAsynchronousFrames(s); VTDecompressionSessionInvalidate(s) }
        session = nil
        format = nil
    }

    /// Splits an Annex-B byte stream into NAL units (without start codes).
    public static func nalUnits(_ data: UnsafeBufferPointer<UInt8>) -> [Range<Int>] {
        var units: [Range<Int>] = []
        var i = 0, start = -1
        let n = data.count
        while i + 2 < n {
            if data[i] == 0 && data[i + 1] == 0 && (data[i + 2] == 1 || (i + 3 < n && data[i + 2] == 0 && data[i + 3] == 1)) {
                let sc = data[i + 2] == 1 ? 3 : 4
                if start >= 0 {
                    var end = i
                    while end > start && data[end - 1] == 0 { end -= 1 }   // trailing zero bytes
                    units.append(start..<end)
                }
                i += sc
                start = i
                continue
            }
            i += 1
        }
        if start >= 0 && start < n { units.append(start..<n) }
        return units
    }

    /// True when the access unit starts a clean picture (H.264 IDR, HEVC IRAP).
    public static func isKeyframe(_ data: UnsafeBufferPointer<UInt8>, codec: VideoCodec) -> Bool {
        for u in nalUnits(data) where !u.isEmpty {
            let b = data[u.lowerBound]
            if codec == .h264 { if Int(b & 0x1F) == 5 { return true } }
            else { let t = Int((b >> 1) & 0x3F); if t >= 16 && t <= 21 { return true } }
        }
        return false
    }

    func nalType(_ b: UInt8) -> Int { codec == .h264 ? Int(b & 0x1F) : Int((b >> 1) & 0x3F) }
    func isParameterSet(_ t: Int) -> Bool { codec == .h264 ? (t == 7 || t == 8) : (t >= 32 && t <= 34) }

    /// Decodes one access unit. `userTime` and `tag` are echoed to the output callback.
    @discardableResult
    public func decode(_ bytes: UnsafeBufferPointer<UInt8>, userTime: Double, tag: Int64 = 0) -> Bool {
        let units = H26xDecoder.nalUnits(bytes)
        var params: [Data] = []
        var avcc = Data()
        for u in units where !u.isEmpty {
            let t = nalType(bytes[u.lowerBound])
            if isParameterSet(t) {
                params.append(Data(bytes[u]))
            } else {
                var len = UInt32(u.count).bigEndian
                avcc.append(Data(bytes: &len, count: 4))
                avcc.append(contentsOf: bytes[u])
            }
        }
        lock.lock(); defer { lock.unlock() }
        if !params.isEmpty && params != paramSets {
            paramSets = params
            guard rebuild() else { decodeErrors += 1; return false }
        }
        guard let session, let format, !avcc.isEmpty else { return params.isEmpty ? false : true }

        var block: CMBlockBuffer?
        let len = avcc.count
        guard CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: len, blockAllocator: nil,
                                                 customBlockSource: nil, offsetToData: 0, dataLength: len, flags: 0,
                                                 blockBufferOut: &block) == noErr, let block else { return false }
        avcc.withUnsafeBytes { _ = CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0, dataLength: len) }
        var sample: CMSampleBuffer?
        var size = len
        guard CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
                                        sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1,
                                        sampleSizeArray: &size, sampleBufferOut: &sample) == noErr, let sample else { return false }
        let submitted = HostClock.now()
        var flags = VTDecodeInfoFlags()
        let st = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [._EnableAsynchronousDecompression],
                                                   infoFlagsOut: &flags) { [weak self] status, _, image, _, _ in
            guard let self else { return }
            guard status == noErr, let pb = image else {
                self.decodeErrors += 1
                if self.decodeErrors <= 5 { FileHandle.standardError.write("[veyra] decode error \(status)\n".data(using: .utf8)!) }
                return
            }
            self.output(pb, submitted, HostClock.now(), userTime, tag)
        }
        if st != noErr { decodeErrors += 1 }
        return st == noErr
    }

    private func rebuild() -> Bool {
        if let s = session { VTDecompressionSessionWaitForAsynchronousFrames(s); VTDecompressionSessionInvalidate(s) }
        session = nil
        format = nil
        var desc: CMFormatDescription?
        let ptrs = paramSets.map { d -> UnsafePointer<UInt8> in
            let p = UnsafeMutablePointer<UInt8>.allocate(capacity: d.count)
            d.copyBytes(to: p, count: d.count)
            return UnsafePointer(p)
        }
        defer { ptrs.forEach { $0.deallocate() } }
        let sizes = paramSets.map(\.count)
        let st: OSStatus
        if codec == .h264 {
            st = CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: nil, parameterSetCount: ptrs.count,
                                                                     parameterSetPointers: ptrs, parameterSetSizes: sizes,
                                                                     nalUnitHeaderLength: 4, formatDescriptionOut: &desc)
        } else {
            st = CMVideoFormatDescriptionCreateFromHEVCParameterSets(allocator: nil, parameterSetCount: ptrs.count,
                                                                     parameterSetPointers: ptrs, parameterSetSizes: sizes,
                                                                     nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &desc)
        }
        guard st == noErr, let desc else {
            Log.remote.error("format description failed \(st)")
            FileHandle.standardError.write("[veyra] \(codec.rawValue) format description failed: \(st), \(paramSets.count) parameter sets\n".data(using: .utf8)!)
            return false
        }
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        let spec: [CFString: Any] = [kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: true]
        var s: VTDecompressionSession?
        let r = VTDecompressionSessionCreate(allocator: nil, formatDescription: desc, decoderSpecification: spec as CFDictionary,
                                             imageBufferAttributes: attrs as CFDictionary, outputCallback: nil, decompressionSessionOut: &s)
        guard r == noErr, let s else {
            Log.remote.error("decoder create failed \(r)")
            FileHandle.standardError.write("[veyra] decoder create failed: \(r)\n".data(using: .utf8)!)
            return false
        }
        FileHandle.standardError.write("[veyra] \(codec.rawValue) decoder ready (\(paramSets.count) parameter sets)\n".data(using: .utf8)!)
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        session = s
        format = desc
        return true
    }
}
