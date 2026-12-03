// SPDX-License-Identifier: GPL-3.0-only
import Foundation

public enum ProviderState: Sendable, Equatable {
    case idle
    case connecting(String)
    case running
    case interrupted(String)   // transient: device unplugged, network loss; provider retries
    case failed(String)        // needs user action

    public var label: String {
        switch self {
        case .idle: return "Idle"
        case .connecting(let s): return "Connecting: \(s)"
        case .running: return "Running"
        case .interrupted(let s): return "Interrupted: \(s)"
        case .failed(let s): return "Failed: \(s)"
        }
    }
}

/// Selectable input endpoint (a capture device, a paired console, a file).
public struct InputEndpoint: Sendable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var detail: String
    public var kind: SourceKind

    public init(id: String, name: String, detail: String = "", kind: SourceKind) {
        self.id = id
        self.name = name
        self.detail = detail
        self.kind = kind
    }
}

/// Per-source diagnostics. Network fields are populated by Remote Play only.
public struct SourceDiagnostics: Sendable, Equatable {
    public var framesReceived: UInt64 = 0
    public var framesDroppedBySource: UInt64 = 0
    public var errors: [String] = []
    public var decodeLatencyMs: Double? = nil
    public var networkRttMs: Double? = nil
    public var packetLossPercent: Double? = nil
    public var jitterMs: Double? = nil
    public var bitrateMbps: Double? = nil
    public var codec: String? = nil
    /// Times a damaged stream picture was hidden (held the last good one).
    public var streamDamage: UInt64 = 0
    /// Game the console reports as running (Remote Play discovery), if any.
    public var runningAppName: String? = nil
    public var runningAppTitleID: String? = nil

    public init() {}

    public mutating func record(error: String) {
        errors.append(error)
        if errors.count > 20 { errors.removeFirst(errors.count - 20) }
    }
}

/// Receives frames on an arbitrary provider-owned queue. Must return fast.
public protocol VideoFrameSink: AnyObject, Sendable {
    func provider(_ provider: any VideoInputProvider, didOutput frame: VideoFrame)
    func provider(_ provider: any VideoInputProvider, didChange state: ProviderState)
    func provider(_ provider: any VideoInputProvider, didChange format: VideoFormat)
}

/// Common contract of every input backend (capture card, Remote Play, file).
public protocol VideoInputProvider: AnyObject, Sendable {
    var kind: SourceKind { get }
    var state: ProviderState { get }
    var format: VideoFormat? { get }
    var diagnostics: SourceDiagnostics { get }
    var sink: (any VideoFrameSink)? { get set }

    /// Lists endpoints this backend can open right now.
    func endpoints() async -> [InputEndpoint]
    func start(endpoint: InputEndpoint) async throws
    func stop() async
}

public struct ProviderError: LocalizedError, Sendable {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}
