// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import os

public enum Log {
    public static let engine = Logger(subsystem: "app.veyra.mac", category: "engine")
    public static let input = Logger(subsystem: "app.veyra.mac", category: "input")
    public static let gpu = Logger(subsystem: "app.veyra.mac", category: "gpu")
    public static let remote = Logger(subsystem: "app.veyra.mac", category: "remoteplay")
}

/// Fixed-capacity sample window with mean/percentile. Not thread safe.
public struct RollingStats: Sendable {
    private var samples: [Double]
    private var head = 0
    private var count = 0

    public init(capacity: Int = 120) {
        samples = Array(repeating: 0, count: Swift.max(1, capacity))
    }

    public mutating func add(_ v: Double) {
        guard v.isFinite else { return }
        samples[head] = v
        head = (head + 1) % samples.count
        count = min(count + 1, samples.count)
    }

    public mutating func reset() { head = 0; count = 0 }
    public var isEmpty: Bool { count == 0 }
    public var sampleCount: Int { count }

    public var mean: Double {
        guard count > 0 else { return 0 }
        return values.reduce(0, +) / Double(count)
    }

    public var max: Double { values.max() ?? 0 }

    public func percentile(_ p: Double) -> Double {
        guard count > 0 else { return 0 }
        let s = values.sorted()
        let i = Int((Double(s.count - 1) * Swift.min(Swift.max(p, 0), 1)).rounded())
        return s[i]
    }

    public var values: [Double] {
        if count < samples.count { return Array(samples[0..<count]) }
        return Array(samples[head...] + samples[..<head])
    }
}

/// Counts events per second over a sliding window of timestamps.
public struct RateMeter: Sendable {
    private var times: [Double] = []
    public let window: Double

    public init(window: Double = 1.0) { self.window = window }

    public mutating func tick(at t: Double) {
        times.append(t)
        let cutoff = t - window
        if let first = times.firstIndex(where: { $0 >= cutoff }), first > 0 { times.removeFirst(first) }
    }

    public func rate(now: Double) -> Double {
        let recent = times.filter { $0 >= now - window }
        guard recent.count >= 2, let a = recent.first, let b = recent.last, b > a else { return 0 }
        return Double(recent.count - 1) / (b - a)
    }
}

/// Lock-protected value box for cross-thread metrics.
public final class Locked<Value>: @unchecked Sendable {
    private var value: Value
    private let lock = NSLock()
    public init(_ value: Value) { self.value = value }
    public func read<R>(_ body: (Value) -> R) -> R { lock.lock(); defer { lock.unlock() }; return body(value) }
    public func write<R>(_ body: (inout Value) -> R) -> R { lock.lock(); defer { lock.unlock() }; return body(&value) }
    public var snapshot: Value { read { $0 } }
}
