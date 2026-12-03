// SPDX-License-Identifier: GPL-3.0-only
// Remote Play audio: Opus packets -> AVAudioConverter -> AVAudioPlayerNode.
// Video is delayed by the interpolation pipeline (one source frame plus
// processing), so audio is held back by the same amount to stay in sync:
// the engine publishes its current presentation latency via `targetDelay`.
import AVFoundation
import Foundation
import PixelCore

public final class RemotePlayAudio: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private var converter: AVAudioConverter?
    private var opusFormat: AVAudioFormat?
    private var pcmFormat: AVAudioFormat?
    private let queue = DispatchQueue(label: "pixel.remoteplay.audio")
    private var scheduledFrames: Int64 = 0
    private var frameSize: AVAudioFrameCount = 480
    public private(set) var droppedPackets = 0

    /// Desired audio delay (seconds) — set from the engine's video latency.
    public var targetDelay: Double = 0.08
    public var volume: Float = 1 { didSet { player.volume = volume } }

    public init() {}

    public func configure(channels: Int, rate: Double, frameSize: Int) {
        queue.async { [self] in
            stopLocked()
            guard let opus = AVAudioFormat(settings: [AVFormatIDKey: kAudioFormatOpus, AVSampleRateKey: rate,
                                                      AVNumberOfChannelsKey: channels]),
                  let pcm = AVAudioFormat(standardFormatWithSampleRate: rate, channels: AVAudioChannelCount(channels)),
                  let conv = AVAudioConverter(from: opus, to: pcm) else {
                Log.remote.error("Opus decoder unavailable")
                return
            }
            self.frameSize = AVAudioFrameCount(max(120, frameSize))
            opusFormat = opus; pcmFormat = pcm; converter = conv
            engine.attach(player)
            engine.connect(player, to: engine.mainMixerNode, format: pcm)
            do { try engine.start() } catch { Log.remote.error("audio engine: \(error.localizedDescription)"); return }
            scheduledFrames = 0
            player.play()
        }
    }

    public func push(packet: Data) {
        queue.async { [self] in
            guard let conv = converter, let opus = opusFormat, let pcm = pcmFormat else { return }
            let comp = AVAudioCompressedBuffer(format: opus, packetCapacity: 1, maximumPacketSize: max(packet.count, 1))
            packet.withUnsafeBytes { comp.data.copyMemory(from: $0.baseAddress!, byteCount: packet.count) }
            comp.byteLength = UInt32(packet.count)
            comp.packetCount = 1
            comp.packetDescriptions?.pointee = AudioStreamPacketDescription(mStartOffset: 0, mVariableFramesInPacket: 0,
                                                                             mDataByteSize: UInt32(packet.count))
            guard let out = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: frameSize * 2) else { return }
            var fed = false
            var err: NSError?
            conv.convert(to: out, error: &err) { _, status in
                if fed { status.pointee = .noDataNow; return nil }
                fed = true
                status.pointee = .haveData
                return comp
            }
            guard err == nil, out.frameLength > 0 else { return }

            // Keep the queued duration near targetDelay: pad with silence when
            // short (also at start), drop when far ahead.
            let rate = pcm.sampleRate
            let played = player.lastRenderTime.flatMap { player.playerTime(forNodeTime: $0) }?.sampleTime ?? 0
            let queued = Double(scheduledFrames - played) / rate
            if queued > targetDelay + 0.06 { droppedPackets += 1; return }
            if queued < targetDelay - 0.02, let silence = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: AVAudioFrameCount((targetDelay - queued) * rate)) {
                silence.frameLength = silence.frameCapacity
                player.scheduleBuffer(silence)
                scheduledFrames += Int64(silence.frameLength)
            }
            player.scheduleBuffer(out)
            scheduledFrames += Int64(out.frameLength)
        }
    }

    public func stop() { queue.sync { stopLocked() } }

    private func stopLocked() {
        player.stop()
        engine.stop()
        if engine.attachedNodes.contains(player) { engine.detach(player) }
        converter = nil
    }
}
