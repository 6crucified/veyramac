// SPDX-License-Identifier: GPL-3.0-only
// Audio for video files: a second AVAssetReader (independent of the video
// reader, so neither stalls the other) decodes the file's audio to float PCM,
// streamed ~1 s ahead into an AVAudioPlayerNode. The first buffer of a run is
// scheduled at a host time on the same clock the video pictures are released
// on, plus `targetDelay` (the engine's presentation latency: interpolation
// shows each picture about one source period late, so audio waits as long).
// Later buffers play back-to-back. When the engine's latency moves by more
// than 30 ms the run is re-anchored at the current position.
import AVFoundation
import Foundation
import PixelCore

public final class FileAudioPlayer: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!
    private var task: Task<Void, Never>?
    private let lock = NSLock()
    private var generation = 0

    /// Seconds the audio is held back (set from the engine's video latency).
    public var targetDelay: Double {
        get { delay_.snapshot }
        set { delay_.write { $0 = newValue } }
    }
    private let delay_ = Locked(0.07)
    public var volume: Float = 1 { didSet { player.volume = volume } }

    public init() {
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: format)
    }

    /// Plays `asset`'s audio so that media time `anchorPTS` is heard at host
    /// time `anchorHost` + `targetDelay`. `flush` drops what is still queued
    /// (seek, re-anchor); without it the new run follows the old one (loop).
    public func play(asset: AVAsset, anchorPTS: CMTime, anchorHost: Double, flush: Bool) {
        lock.lock()
        task?.cancel()
        generation += 1
        let gen = generation
        lock.unlock()
        if flush { player.stop() }
        task = Task.detached(priority: .userInitiated) { [weak self] in
            await self?.run(asset: asset, from: anchorPTS, anchorPTS: anchorPTS, anchorHost: anchorHost, generation: gen)
        }
    }

    public func stop() {
        lock.lock()
        task?.cancel()
        task = nil
        generation += 1
        lock.unlock()
        player.stop()
        engine.stop()
    }

    private func current(_ gen: Int) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return gen == generation && !Task.isCancelled
    }

    private func run(asset: AVAsset, from start: CMTime, anchorPTS: CMTime, anchorHost: Double, generation gen: Int) async {
        guard let tracks = try? await asset.loadTracks(withMediaType: .audio), !tracks.isEmpty else { return }
        var from = start
        while current(gen) {
            guard let reader = try? AVAssetReader(asset: asset) else { return }
            reader.timeRange = CMTimeRange(start: from, duration: .positiveInfinity)
            let out = AVAssetReaderAudioMixOutput(audioTracks: tracks, audioSettings: [
                AVFormatIDKey: kAudioFormatLinearPCM,
                AVSampleRateKey: format.sampleRate,
                AVNumberOfChannelsKey: 2,
                AVLinearPCMBitDepthKey: 32,
                AVLinearPCMIsFloatKey: true,
                AVLinearPCMIsNonInterleaved: true,
                AVLinearPCMIsBigEndianKey: false,
            ])
            out.alwaysCopiesSampleData = false
            guard reader.canAdd(out) else { return }
            reader.add(out)
            guard reader.startReading() else {
                Log.engine.error("file audio: \(reader.error?.localizedDescription ?? "cannot read", privacy: .public)")
                return
            }
            if !engine.isRunning {
                do { try engine.start() } catch {
                    Log.engine.error("file audio engine: \(error.localizedDescription, privacy: .public)")
                    return
                }
            }
            if !player.isPlaying { player.play() }
            let delay = targetDelay
            var first = true
            var queuedUntil = anchorHost + delay          // host time the scheduled audio runs out
            var reanchorAt: CMTime?
            while current(gen), let sb = out.copyNextSampleBuffer() {
                let pts = CMSampleBufferGetPresentationTimeStamp(sb)
                let frames = CMSampleBufferGetNumSamples(sb)
                guard frames > 0, let buf = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames)) else { continue }
                buf.frameLength = AVAudioFrameCount(frames)
                guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sb, at: 0, frameCount: Int32(frames),
                                                                   into: buf.mutableAudioBufferList) == noErr else { continue }
                let due = anchorHost + delay + (pts - anchorPTS).seconds
                if first {
                    if due < HostClock.now() - 0.02 { continue }  // already late: skip to the present
                    player.scheduleBuffer(buf, at: AVAudioTime(hostTime: AVAudioTime.hostTime(forSeconds: due)), options: [], completionHandler: nil)
                    first = false
                } else {
                    player.scheduleBuffer(buf, at: nil, options: [], completionHandler: nil)
                }
                queuedUntil = due + Double(frames) / format.sampleRate
                // Stay about one second ahead; check the video latency meanwhile.
                while current(gen), queuedUntil - HostClock.now() > 1.0 {
                    try? await Task.sleep(nanoseconds: 50_000_000)
                }
                if abs(targetDelay - delay) > 0.03 {
                    // Re-anchor: resume at what is being heard now, with the new delay.
                    let heard = anchorPTS + CMTime(seconds: HostClock.now() - anchorHost - delay, preferredTimescale: 48_000)
                    reanchorAt = CMTimeMaximum(heard, from)
                    break
                }
            }
            reader.cancelReading()
            guard let r = reanchorAt, current(gen) else { return }
            // Same media-time ↔ host-time mapping; only the delay changes.
            player.stop()
            from = r
        }
    }
}
