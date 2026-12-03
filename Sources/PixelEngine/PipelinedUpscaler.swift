// SPDX-License-Identifier: GPL-3.0-only
// AI super resolution pipelined one refresh deep.
//
// Done synchronously, each refresh pays split (GPU) + model (Neural Engine) +
// merge (GPU) in a row; with frame generation also using the GPU that takes
// 18-30 ms on an M3, more than a 16.7 ms refresh. Pipelined, refresh N shows
// the picture rendered at refresh N-1: one command buffer merges that
// picture's model output and splits picture N, and the model for N runs on
// the Neural Engine while the GPU is free for other work. Each stage gets a
// whole refresh, at the cost of one refresh of extra latency.
import Foundation
import Metal
import PixelCore
import PixelGPU

public enum AIUpscalePipeline {
    /// Depth the engine uses. 1 (show the next refresh) missed ~30 % of
    /// refreshes on an M3 with frame generation running: the model alone
    /// takes 9-21 ms then. 2 missed 0-3 %.
    public static let depth = 2
}

@available(macOS 26.0, *)
public final class PipelinedUpscaler: @unchecked Sendable {
    public enum Step {
        /// AI picture of the input taken `depth` refreshes ago: show it.
        case upscaled(MTLTexture)
        /// The model has not finished that picture: show this again (a
        /// repeated refresh). The input was not taken.
        case late(MTLTexture)
        /// Nothing upscaled yet (first pictures after a reset): show the input
        /// itself, scaled normally.
        case warmingUp
    }

    /// One scaler with its own sessions and buffers; lanes run concurrently.
    private final class Lane: @unchecked Sendable {
        let sr: AISuperResolution
        let state = Locked(State())
        init(_ sr: AISuperResolution) { self.sr = sr }
    }
    private struct State {
        var busy = false        // split or model in flight
        var ready = false       // model output waiting to be merged
        var generation = 0
        var failure: Error?
    }

    /// Refreshes between taking a picture and showing it upscaled.
    public var depth: Int { lanes.count }
    public var inputWidth: Int { lanes[0].sr.inputWidth }
    public var inputHeight: Int { lanes[0].sr.inputHeight }
    public var outputWidth: Int { lanes[0].sr.outputWidth }
    public var outputHeight: Int { lanes[0].sr.outputHeight }
    private let lanes: [Lane]
    private var cursor = 0
    private let outputs: [MTLTexture]
    private var outputIndex = 0
    private var lastShown: MTLTexture?
    /// Model time per picture, ms.
    public let modelMs = Locked(RollingStats(capacity: 120))
    /// Called with the host time each model run finished (perf test).
    public var onModelDone: (@Sendable (Double) -> Void)?

    /// `depth` scalers (each with one Neural Engine session per tile) used in
    /// turn: each model run gets `depth` refreshes.
    public init(ctx: MetalContext, width: Int, height: Int, depth: Int) throws {
        let lanes = try (0..<max(1, depth)).map { _ in Lane(try AISuperResolution(ctx: ctx, width: width, height: height)) }
        self.lanes = lanes
        outputs = try (0..<2).map { _ in try lanes[0].sr.makeOutputTexture(ctx: ctx, label: "sr.pipelined") }
    }

    /// Forget pictures in flight (input size, scene or mode changed). Model
    /// runs still going finish but are not shown.
    public func reset() {
        for l in lanes { l.state.write { $0.generation += 1; $0.ready = false } }
        lastShown = nil
    }

    /// Encodes this refresh's work into `cb`: the merge of the picture taken
    /// `depth` refreshes ago (when ready), then the split of `picture`. Its
    /// model starts when `cb` completes. Call once per refresh, from one
    /// thread. Throws a model error from an earlier refresh, if any.
    public func encode(_ cb: MTLCommandBuffer, picture: MTLTexture) throws -> Step {
        let lane = lanes[cursor]
        let s = lane.state.snapshot
        if let e = s.failure { lane.state.write { $0.failure = nil; $0.busy = false }; throw e }
        if s.busy {
            if let last = lastShown { return .late(last) }
            return .warmingUp       // after a reset with a run still going: keep showing live input
        }
        var step = Step.warmingUp
        if s.ready {
            outputIndex = (outputIndex + 1) % outputs.count
            let out = outputs[outputIndex]
            try lane.sr.encodeMerge(cb, into: out)
            lastShown = out
            step = .upscaled(out)
        }
        try lane.sr.encodeSplit(cb, source: picture)
        cursor = (cursor + 1) % lanes.count
        let generation = s.generation
        lane.state.write { $0.busy = true; $0.ready = false }
        cb.addCompletedHandler { [weak self] cb in
            if let e = cb.error {
                lane.state.write { $0.busy = false; $0.failure = e }
                return
            }
            lane.sr.startModel { [weak self] result in
                let now = HostClock.now()
                lane.state.write {
                    $0.busy = false
                    switch result {
                    case .success: $0.ready = $0.generation == generation
                    case .failure(let e): $0.failure = e
                    }
                }
                if case .success(let seconds) = result, let self {
                    self.modelMs.write { $0.add(seconds * 1000) }
                    self.onModelDone?(now)
                }
            }
            _ = self
        }
        return step
    }
}
