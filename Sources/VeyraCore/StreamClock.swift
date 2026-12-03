// SPDX-License-Identifier: GPL-3.0-only
// De-jitter clock for network streams (Remote Play).
//
// Pictures arrive with network and decode jitter. Each one is placed on the
// stream's nominal grid (index × period) and shifted by the smallest recent
// arrival offset (a sliding minimum), so the content time is the earliest
// instant the picture could have arrived and the rest is measured jitter.
//
// The grid index comes from the console's own frame number when available.
// Counting delivered pictures is not enough: chiaki drops P-frames silently
// while it waits for a keyframe after packet loss, and the damaged-picture
// hold hides more. Under-counting squeezes real time, so frame generation
// would interpolate a 150 ms jump as if it were 33 ms (warped, smeared
// pictures after every loss burst) and the planner would see the picture as
// very late.
import Foundation

public struct StreamClock: Sendable {
    public struct Sample: Sendable, Equatable {
        /// Content time on the nominal grid (host seconds).
        public var hostTime: Double
        /// Stream frames missing between the previous delivered picture and this one.
        public var missing: Int
        /// True when the clock restarted (first picture, long stall).
        public var restarted: Bool
    }

    public var period: Double
    private var index: Int64 = -1
    private var lastConsole: UInt16?
    private var offsets: [(Int64, Double)] = []
    private var offset: Double?
    /// Offsets are kept for this many stream frames (4 s at 30 fps).
    public var window: Int64 = 120

    public init(period: Double) { self.period = period }

    public mutating func reset() {
        index = -1
        lastConsole = nil
        offsets.removeAll()
        offset = nil
    }

    /// - Parameters:
    ///   - arrival: host time the picture became available (decoded).
    ///   - consoleIndex: the console's 16-bit frame number, nil if unknown.
    ///   - lost: frames the transport reported lost before this one (fallback).
    public mutating func next(arrival: Double, consoleIndex: UInt16?, lost: Int) -> Sample {
        var step = 1 + max(0, lost)
        if let c = consoleIndex, let l = lastConsole {
            let d = Int(c &- l)
            if d >= 1 && d < 2000 { step = d }      // 0 or huge: reordered/reset stream, keep the fallback
        }
        if consoleIndex != nil { lastConsole = consoleIndex }
        if index < 0 {
            index = 0
            offsets = [(0, arrival)]
            offset = arrival
            return Sample(hostTime: arrival, missing: 0, restarted: true)
        }
        index += Int64(step)
        let nominal = Double(index) * period
        offsets.append((index, arrival - nominal))
        offsets.removeAll { index - $0.0 > window }
        // Follow a lower minimum at once (the path got faster); rise gradually
        // when an old minimum leaves the window, so content times never jump.
        // The rise is proportional to the gap: a console frame number that
        // runs ahead of real time (encoder skips, wrapped counters) drops the
        // minimum by a whole frame or more. Rising at a fixed 20 µs per frame
        // took minutes to undo that, and every such event stacked on the last:
        // content times ended up ~100 ms behind arrivals with only 5 ms of
        // real jitter, and the planner waited out that phantom delay.
        let floor = offsets.map(\.1).min() ?? (arrival - nominal)
        let previous = self.offset ?? floor
        let gap = floor - previous
        let offset = gap <= 0 ? floor : previous + min(gap, max(0.00002, gap * 0.03))
        self.offset = offset
        // Long stall (Wi-Fi hiccup, console menu) or a stream that sped up for
        // good: restart rather than report a huge transport delay.
        if arrival - (nominal + offset) > 0.5 {
            index = 0
            offsets = [(0, arrival)]
            self.offset = arrival
            return Sample(hostTime: arrival, missing: step - 1, restarted: true)
        }
        return Sample(hostTime: nominal + offset, missing: step - 1, restarted: false)
    }
}
