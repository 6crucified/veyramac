// SPDX-License-Identifier: GPL-3.0-only
// Console -> local controller feedback for Remote Play: adaptive triggers,
// rumble and DualSense haptics.
//
// With DualSense mode on, the PS5 sends trigger effects as raw DualSense
// effect bytes and haptics as a 3 kHz stereo PCM stream (one channel per
// actuator). How it reaches the controller here:
// - Adaptive triggers: GCDualSenseAdaptiveTrigger (USB and Bluetooth).
// - Haptics, DualSense on USB: the controller is also a 4-channel audio
//   device whose channels 3-4 drive the actuators, so the PCM is upsampled to
//   48 kHz and played there (true HD haptics; same route as chiaki-ng).
// - Otherwise (Bluetooth, Xbox, ...): the PCM envelope and the console's rumble
//   events drive CoreHaptics through GCController.haptics.
// Effect byte layouts: Nielk1's DualSense trigger effect notes (as used by chiaki-ng).
import AudioToolbox
import CChiakiBridge
import CoreAudio
import CoreHaptics
import Foundation
import GameController
import PixelCore

// MARK: - trigger effects (pure, tested)

/// One adaptive trigger effect, decoded from the DualSense effect bytes.
public enum TriggerEffect: Equatable, Sendable {
    case off
    /// Constant resistance from `start` (0-1).
    case feedback(start: Float, strength: Float)
    /// Resistance per zone (10 zones, 0-1 each).
    case zonedFeedback([Float])
    /// Resistance between `start` and `end`, then a release ("trigger break").
    case weapon(start: Float, end: Float, strength: Float)
    /// Vibration from `start`; `frequency` normalised 0-1 (1 = 255 Hz).
    case vibration(start: Float, amplitude: Float, frequency: Float)
    /// Vibration amplitude per zone.
    case zonedVibration([Float], frequency: Float)

    /// `type` is the DualSense mode byte, `p` its (up to) 10 parameter bytes.
    public init(type: UInt8, params p: [UInt8]) {
        let b = p + [UInt8](repeating: 0, count: max(0, 10 - p.count))
        func u16(_ i: Int) -> UInt16 { UInt16(b[i]) | UInt16(b[i + 1]) << 8 }
        func u32(_ i: Int) -> UInt32 { UInt32(b[i]) | UInt32(b[i + 1]) << 8 | UInt32(b[i + 2]) << 16 | UInt32(b[i + 3]) << 24 }
        func zones(_ mask: UInt16) -> [Int] { (0..<10).filter { mask & (1 << $0) != 0 } }
        func z(_ i: Int) -> Float { Float(i) / 9 }
        func n(_ v: UInt8) -> Float { Float(v) / 255 }
        switch type {
        case 0x01:                                   // simple feedback: position, strength
            self = b[1] == 0 ? .off : .feedback(start: n(b[0]), strength: n(b[1]))
        case 0x02:                                   // simple weapon: start, end, strength
            let s = n(b[0]), e = max(n(b[1]), min(1, s + 0.05))
            self = b[2] == 0 ? .off : .weapon(start: s, end: e, strength: n(b[2]))
        case 0x06:                                   // simple vibration: frequency, amplitude, position
            self = b[1] == 0 || b[0] == 0 ? .off : .vibration(start: n(b[2]), amplitude: n(b[1]), frequency: n(b[0]))
        case 0x21:                                   // feedback: zone mask, 3-bit force per zone
            let mask = u16(0), force = u32(2)
            var v = [Float](repeating: 0, count: 10)
            for i in zones(mask) { v[i] = Float((force >> (3 * UInt32(i))) & 7 + 1) / 8 }
            self = mask == 0 ? .off : .zonedFeedback(v)
        case 0x22, 0x25:                             // bow / weapon: start and stop zone bits, 3-bit strength
            let zs = zones(u16(0))
            guard let s = zs.first, let e = zs.last, e > s else { self = .off; return }
            self = .weapon(start: z(s), end: z(e), strength: Float(b[2] & 7 + 1) / 8)
        case 0x26:                                   // vibration: zone mask, 3-bit amplitude per zone, frequency
            let mask = u16(0), amp = u32(2)
            var v = [Float](repeating: 0, count: 10)
            for i in zones(mask) { v[i] = Float((amp >> (3 * UInt32(i))) & 7 + 1) / 8 }
            self = mask == 0 || b[8] == 0 ? .off : .zonedVibration(v, frequency: n(b[8]))
        case 0x23, 0x27:                             // galloping / machine: approximated as vibration
            let zs = zones(u16(0))
            guard let s = zs.first, b[3] != 0 else { self = .off; return }
            let a = type == 0x27 ? Float(max(b[2] & 7, (b[2] >> 3) & 7) + 1) / 8 : 0.6
            self = .vibration(start: z(s), amplitude: a, frequency: n(b[3]))
        default:                                     // 0x05 off, 0x00 and unknown modes
            self = .off
        }
    }

    /// Scales strength/amplitude (console "trigger effect intensity").
    func scaled(_ k: Float) -> TriggerEffect {
        if k >= 0.999 { return self }
        if k <= 0 { return .off }
        switch self {
        case .off: return .off
        case .feedback(let s, let f): return .feedback(start: s, strength: f * k)
        case .zonedFeedback(let v): return .zonedFeedback(v.map { $0 * k })
        case .weapon(let s, let e, let f): return .weapon(start: s, end: e, strength: f * k)
        case .vibration(let s, let a, let f): return .vibration(start: s, amplitude: a * k, frequency: f)
        case .zonedVibration(let v, let f): return .zonedVibration(v.map { $0 * k }, frequency: f)
        }
    }

    func apply(to t: GCDualSenseAdaptiveTrigger) {
        switch self {
        case .off: t.setModeOff()
        case .feedback(let s, let f): t.setModeFeedbackWithStartPosition(s, resistiveStrength: f)
        case .zonedFeedback(let v):
            var p = GCDualSenseAdaptiveTrigger.PositionalResistiveStrengths()
            withUnsafeMutableBytes(of: &p.values) { raw in
                let f = raw.bindMemory(to: Float.self)
                for i in 0..<min(f.count, v.count) { f[i] = v[i] }
            }
            t.setModeFeedback(resistiveStrengths: p)
        case .weapon(let s, let e, let f): t.setModeWeaponWithStartPosition(s, endPosition: e, resistiveStrength: f)
        case .vibration(let s, let a, let f): t.setModeVibrationWithStartPosition(s, amplitude: a, frequency: f)
        case .zonedVibration(let v, let f):
            var p = GCDualSenseAdaptiveTrigger.PositionalAmplitudes()
            withUnsafeMutableBytes(of: &p.values) { raw in
                let a = raw.bindMemory(to: Float.self)
                for i in 0..<min(a.count, v.count) { a[i] = v[i] }
            }
            t.setModeVibration(amplitudes: p, frequency: f)
        }
    }
}

/// Console intensity setting (chiaki's ChiakiDualSenseEffectIntensity) as a gain.
func intensityGain(_ raw: UInt8) -> Float {
    switch raw { case 0: return 0; case 3: return 0.35; case 2: return 0.65; default: return 1 }
}

/// Mean absolute level of each channel of int16 stereo PCM, 0-1.
public func hapticEnvelope(_ pcm: UnsafeBufferPointer<Int16>) -> (left: Float, right: Float) {
    let frames = pcm.count / 2
    guard frames > 0 else { return (0, 0) }
    var l: Float = 0, r: Float = 0
    for i in 0..<frames { l += abs(Float(pcm[2 * i])); r += abs(Float(pcm[2 * i + 1])) }
    return (l / Float(frames) / 32768, r / Float(frames) / 32768)
}

// MARK: - feedback router

/// What the console has sent this session, for Diagnostics.
public struct FeedbackStats: Sendable, Equatable {
    public var dualSenseMode = false
    public var rumbleEvents: UInt64 = 0
    public var triggerEvents: UInt64 = 0
    public var hapticsPackets: UInt64 = 0
    public var hapticIntensity: UInt8 = 1
    public var triggerIntensity: UInt8 = 1
    public var hdRoute = false
    public var motorControllers = 0
    public var dualSenses = 0
    public var lastTriggers = ""
    public init() {}
}
public let feedbackStats = Locked(FeedbackStats())

/// Triggers whose motor is currently shaking the arm (vibration effects):
/// the forwarder needs a bigger dead zone on those, or the console reads the
/// vibration as the player pressing L2/R2.
let vibratingTriggers = Locked((left: false, right: false))

extension TriggerEffect {
    var movesArm: Bool {
        switch self {
        case .vibration, .zonedVibration: return true
        default: return false
        }
    }
}

public final class ControllerFeedback {
    private let queue = DispatchQueue(label: "pixel.feedback", qos: .userInteractive)
    private var hapticGain: Float = 1
    private var triggerGain: Float = 1
    private var lastTriggers: (UInt8, [UInt8], UInt8, [UInt8])?
    private var rumble: [ObjectIdentifier: RumbleMotors] = [:]
    private var hd: DualSenseHDHaptics?
    private var hdChecked = false
    /// Latest values per source; motors play the stronger of rumble and PCM envelope.
    private var rumbleLevel: (Float, Float) = (0, 0)
    private var pcmLevel: (Float, Float) = (0, 0)
    private var lastPCM: Double = 0
    private var watchdog: DispatchSourceTimer?
    private var observers: [NSObjectProtocol] = []

    init() {
        feedbackStats.write { $0 = FeedbackStats(); $0.dualSenseMode = true; $0.dualSenses = Self.dualSenses().count }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.05, repeating: .milliseconds(30))
        t.setEventHandler { [weak self] in
            // Haptics PCM stops arriving when nothing plays: let the motors settle.
            guard let self, self.pcmLevel != (0, 0), HostClock.now() - self.lastPCM > 0.06 else { return }
            self.pcmLevel = (0, 0)
            self.updateMotors()
        }
        t.resume()
        watchdog = t
        let nc = NotificationCenter.default
        for name in [Notification.Name.GCControllerDidConnect, .GCControllerDidDisconnect] {
            observers.append(nc.addObserver(forName: name, object: nil, queue: nil) { [weak self] _ in
                self?.queue.async {
                    self?.rumble.removeAll(); self?.hdChecked = false
                    if let t = self?.lastTriggers { self?.applyTriggers(t) }
                }
            })
        }
    }

    deinit {
        observers.forEach(NotificationCenter.default.removeObserver)
        watchdog?.cancel()
    }

    /// Called on chiaki threads.
    func handle(kind: Int32, data: UnsafePointer<UInt8>, size: Int) {
        feedbackStats.write {
            switch Int(kind) {
            case Int(VRP_FEEDBACK_RUMBLE): $0.rumbleEvents += 1
            case Int(VRP_FEEDBACK_TRIGGERS): $0.triggerEvents += 1
                if size >= 2 { $0.lastTriggers = String(format: "L 0x%02X · R 0x%02X", data[0], data[1]) }
            case Int(VRP_FEEDBACK_HAPTICS): $0.hapticsPackets += 1
            case Int(VRP_FEEDBACK_HAPTIC_INTENSITY): $0.hapticIntensity = data[0]
            case Int(VRP_FEEDBACK_TRIGGER_INTENSITY): $0.triggerIntensity = data[0]
            default: break
            }
        }
        switch Int(kind) {
        case Int(VRP_FEEDBACK_RUMBLE) where size >= 2:
            let l = Float(data[0]) / 255, r = Float(data[1]) / 255
            queue.async { self.rumbleLevel = (l, r); self.updateMotors() }
        case Int(VRP_FEEDBACK_TRIGGERS) where size >= 22:
            let b = Array(UnsafeBufferPointer(start: data, count: 22))
            queue.async { self.applyTriggers((b[0], Array(b[2..<12]), b[1], Array(b[12..<22]))) }
        case Int(VRP_FEEDBACK_HAPTICS) where size >= 4 && size % 4 == 0:
            let pcm = Array(UnsafeRawBufferPointer(start: data, count: size).bindMemory(to: Int16.self))
            queue.async { self.haptics(pcm) }
        case Int(VRP_FEEDBACK_HAPTIC_INTENSITY) where size >= 1:
            let g = intensityGain(data[0])
            queue.async { self.hapticGain = g; self.hd?.gain = g; self.updateMotors() }
        case Int(VRP_FEEDBACK_TRIGGER_INTENSITY) where size >= 1:
            let g = intensityGain(data[0])
            queue.async { self.triggerGain = g; if let t = self.lastTriggers { self.applyTriggers(t) } }
        default: break
        }
    }

    /// Triggers off, motors stopped. Call when the session ends.
    func reset() {
        queue.sync {
            lastTriggers = nil
            vibratingTriggers.write { $0 = (false, false) }
            rumbleLevel = (0, 0); pcmLevel = (0, 0)
            rumble.values.forEach { $0.stop() }
            rumble.removeAll()
            hd?.stop(); hd = nil; hdChecked = false
        }
        DispatchQueue.main.async {
            for ds in Self.dualSenses() { ds.leftTrigger.setModeOff(); ds.rightTrigger.setModeOff() }
        }
    }

    /// Local check of the Mac -> controller half, no console involved: a short
    /// rumble on every controller with haptics and a weapon effect on the
    /// DualSense triggers for a few seconds.
    public static func test() {
        let q = DispatchQueue(label: "pixel.feedback.test")
        q.async {
            let motors = GCController.controllers().compactMap(RumbleMotors.init)
            motors.forEach { $0.set(left: 1, right: 1) }
            q.asyncAfter(deadline: .now() + 0.5) { motors.forEach { $0.set(left: 0, right: 0); $0.stop() } }
        }
        DispatchQueue.main.async {
            let w = TriggerEffect.weapon(start: 0.2, end: 0.6, strength: 1)
            let v = TriggerEffect.vibration(start: 0.1, amplitude: 1, frequency: 0.15)
            for ds in dualSenses() { w.apply(to: ds.leftTrigger); v.apply(to: ds.rightTrigger) }
            DispatchQueue.main.asyncAfter(deadline: .now() + 4) {
                for ds in dualSenses() { ds.leftTrigger.setModeOff(); ds.rightTrigger.setModeOff() }
            }
        }
    }

    static func dualSenses() -> [GCDualSenseGamepad] {
        GCController.controllers().compactMap { $0.extendedGamepad as? GCDualSenseGamepad }
    }

    private func applyTriggers(_ t: (UInt8, [UInt8], UInt8, [UInt8])) {
        lastTriggers = t
        let l = TriggerEffect(type: t.0, params: t.1).scaled(triggerGain)
        let r = TriggerEffect(type: t.2, params: t.3).scaled(triggerGain)
        vibratingTriggers.write { $0 = (l.movesArm, r.movesArm) }
        DispatchQueue.main.async {
            for ds in Self.dualSenses() { l.apply(to: ds.leftTrigger); r.apply(to: ds.rightTrigger) }
        }
    }

    private func haptics(_ pcm: [Int16]) {
        if !hdChecked {
            hdChecked = true
            hd = DualSenseHDHaptics.open()
            hd?.gain = hapticGain
            if hd != nil { Log.remote.info("DualSense HD haptics: USB audio route") }
            let on = hd != nil
            feedbackStats.write { $0.hdRoute = on }
        }
        if let hd, hd.push(pcm) { return }
        lastPCM = HostClock.now()
        let e = pcm.withUnsafeBufferPointer(hapticEnvelope)
        // Haptic PCM is quiet compared with rumble; x3 brings typical effects to a felt level.
        pcmLevel = (min(1, e.left * 3), min(1, e.right * 3))
        updateMotors()
    }

    private func updateMotors() {
        let l = max(rumbleLevel.0, pcmLevel.0) * hapticGain, r = max(rumbleLevel.1, pcmLevel.1) * hapticGain
        let pads = GCController.controllers().filter { $0.haptics != nil }
        for c in pads {
            let id = ObjectIdentifier(c)
            if rumble[id] == nil, let m = RumbleMotors(c) { rumble[id] = m }
            rumble[id]?.set(left: l, right: r)
        }
        let n = rumble.count
        feedbackStats.write { $0.motorControllers = n }
    }
}

// MARK: - CoreHaptics motors

/// Two continuous haptic players (left handle: low/heavy, right handle: high/light)
/// whose intensity follows the console. Falls back to one engine when the
/// controller has no per-handle localities.
private final class RumbleMotors {
    private struct Motor { let engine: CHHapticEngine; let player: CHHapticAdvancedPatternPlayer; var level: Float = -1 }
    private var left: Motor?
    private var right: Motor?

    init?(_ c: GCController) {
        guard let h = c.haptics else { return nil }
        let split = h.supportedLocalities.contains(.leftHandle) && h.supportedLocalities.contains(.rightHandle)
        left = Self.motor(h, split ? .leftHandle : .default, sharpness: 0.15)
        right = split ? Self.motor(h, .rightHandle, sharpness: 0.85) : nil
        if left == nil && right == nil { return nil }
    }

    private static func motor(_ h: GCDeviceHaptics, _ loc: GCHapticsLocality, sharpness: Float) -> Motor? {
        guard let engine = h.createEngine(withLocality: loc) else { return nil }
        do {
            engine.playsHapticsOnly = true
            engine.isAutoShutdownEnabled = false
            try engine.start()
            let event = CHHapticEvent(eventType: .hapticContinuous, parameters: [
                CHHapticEventParameter(parameterID: .hapticIntensity, value: 1),
                CHHapticEventParameter(parameterID: .hapticSharpness, value: sharpness),
            ], relativeTime: 0, duration: 30)
            let player = try engine.makeAdvancedPlayer(with: CHHapticPattern(events: [event], parameters: []))
            player.loopEnabled = true
            try player.sendParameters([CHHapticDynamicParameter(parameterID: .hapticIntensityControl, value: 0, relativeTime: 0)],
                                      atTime: CHHapticTimeImmediate)
            try player.start(atTime: CHHapticTimeImmediate)
            engine.resetHandler = { [weak engine, weak player] in
                try? engine?.start(); try? player?.start(atTime: CHHapticTimeImmediate)
            }
            return Motor(engine: engine, player: player)
        } catch {
            return nil
        }
    }

    func set(left l: Float, right r: Float) {
        if right == nil { update(&left, max(l, r)) } else { update(&left, l); update(&right, r) }
    }

    private func update(_ m: inout Motor?, _ v: Float) {
        guard var mm = m, abs(mm.level - v) > 0.015 else { return }
        mm.level = v
        try? mm.player.sendParameters([CHHapticDynamicParameter(parameterID: .hapticIntensityControl, value: v, relativeTime: 0)],
                                      atTime: CHHapticTimeImmediate)
        m = mm
    }

    func stop() {
        for m in [left, right].compactMap({ $0 }) { try? m.player.stop(atTime: CHHapticTimeImmediate); m.engine.stop() }
        left = nil; right = nil
    }
}

// MARK: - DualSense HD haptics over USB audio

/// Plays the console's haptics PCM on a USB DualSense's actuator channels (3-4).
final class DualSenseHDHaptics {
    private var unit: AudioUnit?
    private let ring = Locked(HapticRing())
    var gain: Float {
        get { ring.read { $0.gain } }
        set { ring.write { $0.gain = newValue } }
    }

    static let rate: Double = 48000
    private static let upsample = 16          // 3 kHz -> 48 kHz

    /// The first output device named DualSense with at least 4 channels (USB only).
    static func findDevice() -> AudioDeviceID? {
        var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices,
                                              mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size) == noErr else { return nil }
        var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &ids) == noErr else { return nil }
        for id in ids {
            var nameAddr = AudioObjectPropertyAddress(mSelector: kAudioObjectPropertyName,
                                                      mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
            var name: Unmanaged<CFString>?
            var ns = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
            guard AudioObjectGetPropertyData(id, &nameAddr, 0, nil, &ns, &name) == noErr,
                  let n = name?.takeRetainedValue() as String?, n.localizedCaseInsensitiveContains("DualSense") else { continue }
            if outputChannels(id) >= 4 { return id }
        }
        return nil
    }

    private static func outputChannels(_ id: AudioDeviceID) -> Int {
        var addr = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreamConfiguration,
                                              mScope: kAudioObjectPropertyScopeOutput, mElement: kAudioObjectPropertyElementMain)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(id, &addr, 0, nil, &size) == noErr, size > 0 else { return 0 }
        let raw = UnsafeMutableRawPointer.allocate(byteCount: Int(size), alignment: 16)
        defer { raw.deallocate() }
        guard AudioObjectGetPropertyData(id, &addr, 0, nil, &size, raw) == noErr else { return 0 }
        let list = UnsafeMutableAudioBufferListPointer(raw.assumingMemoryBound(to: AudioBufferList.self))
        return list.reduce(0) { $0 + Int($1.mNumberChannels) }
    }

    static func open() -> DualSenseHDHaptics? {
        guard let dev = findDevice() else { return nil }
        let h = DualSenseHDHaptics()
        return h.start(device: dev) ? h : nil
    }

    private func start(device: AudioDeviceID) -> Bool {
        var desc = AudioComponentDescription(componentType: kAudioUnitType_Output, componentSubType: kAudioUnitSubType_HALOutput,
                                             componentManufacturer: kAudioUnitManufacturer_Apple, componentFlags: 0, componentFlagsMask: 0)
        guard let comp = AudioComponentFindNext(nil, &desc) else { return false }
        var u: AudioUnit?
        guard AudioComponentInstanceNew(comp, &u) == noErr, let u else { return false }
        var dev = device
        var fmt = AudioStreamBasicDescription(mSampleRate: Self.rate, mFormatID: kAudioFormatLinearPCM,
                                              mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                                              mBytesPerPacket: 16, mFramesPerPacket: 1, mBytesPerFrame: 16,
                                              mChannelsPerFrame: 4, mBitsPerChannel: 32, mReserved: 0)
        var cb = AURenderCallbackStruct(inputProc: hdRender, inputProcRefCon: Unmanaged.passUnretained(self).toOpaque())
        let ok = AudioUnitSetProperty(u, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, &dev, UInt32(MemoryLayout<AudioDeviceID>.size)) == noErr
            && AudioUnitSetProperty(u, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &fmt, UInt32(MemoryLayout<AudioStreamBasicDescription>.size)) == noErr
            && AudioUnitSetProperty(u, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &cb, UInt32(MemoryLayout<AURenderCallbackStruct>.size)) == noErr
            && AudioUnitInitialize(u) == noErr
            && AudioOutputUnitStart(u) == noErr
        if !ok { AudioComponentInstanceDispose(u); return false }
        unit = u
        return true
    }

    /// Queues one PCM packet (int16 stereo, 3 kHz). False if the device is gone.
    func push(_ pcm: [Int16]) -> Bool {
        guard unit != nil else { return false }
        ring.write { $0.push(pcm, upsample: Self.upsample) }
        return true
    }

    func stop() {
        if let u = unit { AudioOutputUnitStop(u); AudioUnitUninitialize(u); AudioComponentInstanceDispose(u) }
        unit = nil
    }

    deinit { stop() }

    fileprivate func render(_ frames: Int, _ out: UnsafeMutablePointer<Float>) {
        ring.write { $0.pull(frames, into: out) }
    }
}

/// 48 kHz stereo haptic samples waiting for the device. Small on purpose:
/// haptics that arrive late feel wrong, so the oldest are dropped past 40 ms.
struct HapticRing {
    var gain: Float = 1
    private var buf: [Float] = []          // interleaved L R
    private var head = 0
    private var last: (Float, Float) = (0, 0)
    private var primed = false
    private static let maxFrames = 1920    // 40 ms
    private static let primeFrames = 720   // 15 ms before (re)starting after an underrun

    var frames: Int { (buf.count - head) / 2 }

    mutating func push(_ pcm: [Int16], upsample n: Int) {
        if head > 0 && head * 2 > buf.count { buf.removeFirst(head); head = 0 }
        let count = pcm.count / 2
        buf.reserveCapacity(buf.count + count * n * 2)
        for i in 0..<count {
            let l = Float(pcm[2 * i]) / 32768, r = Float(pcm[2 * i + 1]) / 32768
            for k in 1...n {                // linear interpolation from the previous sample
                let t = Float(k) / Float(n)
                buf.append(last.0 + (l - last.0) * t)
                buf.append(last.1 + (r - last.1) * t)
            }
            last = (l, r)
        }
        let excess = frames - Self.maxFrames
        if excess > 0 { head += excess * 2 }
    }

    mutating func pull(_ n: Int, into out: UnsafeMutablePointer<Float>) {
        if !primed && frames >= Self.primeFrames { primed = true }
        for i in 0..<n {
            var l: Float = 0, r: Float = 0
            if primed && frames > 0 {
                l = buf[head] * gain; r = buf[head + 1] * gain
                head += 2
            } else {
                primed = false
            }
            out[4 * i] = 0; out[4 * i + 1] = 0           // speakers silent
            out[4 * i + 2] = max(-1, min(1, l))          // actuators
            out[4 * i + 3] = max(-1, min(1, r))
        }
    }
}

private let hdRender: AURenderCallback = { ref, _, _, _, frames, data in
    guard let data else { return noErr }
    let h = Unmanaged<DualSenseHDHaptics>.fromOpaque(ref).takeUnretainedValue()
    let list = UnsafeMutableAudioBufferListPointer(data)
    if let p = list.first?.mData?.assumingMemoryBound(to: Float.self) { h.render(Int(frames), p) }
    return noErr
}
