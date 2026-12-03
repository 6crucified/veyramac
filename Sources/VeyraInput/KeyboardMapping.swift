// SPDX-License-Identifier: GPL-3.0-only
// Keyboard and mouse buttons mapped onto DualSense controls for Remote Play.
// Pure data: the app captures the events (KeyboardInput in VeyraMac), this
// turns the set of held inputs into a controller state.
import CChiakiBridge
import Foundation

/// A key or mouse button. Keys are macOS virtual key codes; `label` is only for display.
public struct InputKey: Hashable, Codable, Sendable {
    public enum Kind: String, Codable, Sendable { case key, mouseLeft, mouseRight }
    public var kind: Kind
    public var code: UInt16
    public var label: String

    public init(kind: Kind, code: UInt16 = 0, label: String) { self.kind = kind; self.code = code; self.label = label }
    public static func key(_ code: UInt16, _ label: String) -> InputKey { InputKey(kind: .key, code: code, label: label) }
    public static let mouseLeft = InputKey(kind: .mouseLeft, label: "Left click")
    public static let mouseRight = InputKey(kind: .mouseRight, label: "Right click")

    // Identity ignores the label (it depends on the keyboard layout at capture time).
    public static func == (a: InputKey, b: InputKey) -> Bool { a.kind == b.kind && a.code == b.code }
    public func hash(into h: inout Hasher) { h.combine(kind); h.combine(code) }
}

/// A controller input a key can drive.
public enum PadTarget: String, Codable, CaseIterable, Sendable, Identifiable {
    case cross, circle, square, triangle
    case dpadUp, dpadDown, dpadLeft, dpadRight
    case l1, r1, l2, r2, l3, r3
    case leftUp, leftDown, leftLeft, leftRight
    case rightUp, rightDown, rightLeft, rightRight
    /// Hold to steer the right stick (camera) with mouse movement.
    case mouseLook
    case options, create, touchpad, ps

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .cross: return "Cross"
        case .circle: return "Circle"
        case .square: return "Square"
        case .triangle: return "Triangle"
        case .dpadUp: return "D-pad up"
        case .dpadDown: return "D-pad down"
        case .dpadLeft: return "D-pad left"
        case .dpadRight: return "D-pad right"
        case .l1: return "L1"
        case .r1: return "R1"
        case .l2: return "L2"
        case .r2: return "R2"
        case .l3: return "L3 (left stick press)"
        case .r3: return "R3 (right stick press)"
        case .leftUp: return "Left stick up"
        case .leftDown: return "Left stick down"
        case .leftLeft: return "Left stick left"
        case .leftRight: return "Left stick right"
        case .rightUp: return "Right stick up"
        case .rightDown: return "Right stick down"
        case .rightLeft: return "Right stick left"
        case .rightRight: return "Right stick right"
        case .mouseLook: return "Camera: hold, move mouse"
        case .options: return "Options"
        case .create: return "Create"
        case .touchpad: return "Touchpad press"
        case .ps: return "PS button"
        }
    }

    var bit: UInt32 {
        switch self {
        case .cross: return UInt32(VRP_BTN_CROSS)
        case .circle: return UInt32(VRP_BTN_CIRCLE)
        case .square: return UInt32(VRP_BTN_SQUARE)
        case .triangle: return UInt32(VRP_BTN_TRIANGLE)
        case .dpadUp: return UInt32(VRP_BTN_DPAD_UP)
        case .dpadDown: return UInt32(VRP_BTN_DPAD_DOWN)
        case .dpadLeft: return UInt32(VRP_BTN_DPAD_LEFT)
        case .dpadRight: return UInt32(VRP_BTN_DPAD_RIGHT)
        case .l1: return UInt32(VRP_BTN_L1)
        case .r1: return UInt32(VRP_BTN_R1)
        case .l3: return UInt32(VRP_BTN_L3)
        case .r3: return UInt32(VRP_BTN_R3)
        case .options: return UInt32(VRP_BTN_OPTIONS)
        case .create: return UInt32(VRP_BTN_CREATE)
        case .touchpad: return UInt32(VRP_BTN_TOUCHPAD)
        case .ps: return UInt32(VRP_BTN_PS)
        default: return 0
        }
    }
}

/// Controller state produced by mapped keys (same units as the console:
/// sticks -32767...32767 with y down positive, triggers 0-255).
public struct MappedPadState: Equatable, Sendable {
    public var buttons: UInt32 = 0
    public var l2: UInt8 = 0, r2: UInt8 = 0
    public var lx: Int16 = 0, ly: Int16 = 0, rx: Int16 = 0, ry: Int16 = 0
    public init() {}
}

public struct KeyboardMapping: Codable, Equatable, Sendable {
    public var enabled = true
    /// One input per controller target.
    public var bindings: [PadTarget: InputKey]

    public init(enabled: Bool = true, bindings: [PadTarget: InputKey]) { self.enabled = enabled; self.bindings = bindings }

    /// The GTA VI preset's keys (the only preset so far).
    public static var defaults: KeyboardMapping { KeyboardMapping(bindings: KeyboardPresets.gta6.bindings) }

    /// Assigns `key` to `target`, removing it from any other target.
    public mutating func bind(_ target: PadTarget, to key: InputKey) {
        for (t, k) in bindings where k == key && t != target { bindings[t] = nil }
        bindings[target] = key
    }

    public func isBound(_ key: InputKey) -> Bool { bindings.values.contains(key) }

    /// Controller state for the inputs currently held.
    public func state(held: Set<InputKey>) -> MappedPadState {
        var s = MappedPadState()
        guard enabled else { return s }
        func on(_ t: PadTarget) -> Bool { bindings[t].map(held.contains) ?? false }
        for t in PadTarget.allCases where t.bit != 0 && on(t) { s.buttons |= t.bit }
        if on(.l2) { s.l2 = 255 }
        if on(.r2) { s.r2 = 255 }
        func stick(_ up: PadTarget, _ down: PadTarget, _ left: PadTarget, _ right: PadTarget) -> (Int16, Int16) {
            var x: Double = 0, y: Double = 0
            if on(left) { x -= 1 }
            if on(right) { x += 1 }
            if on(up) { y -= 1 }
            if on(down) { y += 1 }
            let m = (x * x + y * y).squareRoot()
            guard m > 0 else { return (0, 0) }
            return (Int16((x / m * 32767).rounded()), Int16((y / m * 32767).rounded()))   // diagonals keep full deflection
        }
        (s.lx, s.ly) = stick(.leftUp, .leftDown, .leftLeft, .leftRight)
        (s.rx, s.ry) = stick(.rightUp, .rightDown, .rightLeft, .rightRight)
        return s
    }

    enum CodingKeys: String, CodingKey { case enabled, bindings }

    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        enabled = (try? c.decode(Bool.self, forKey: .enabled)) ?? true
        // Stored by raw value so targets added later don't break old data.
        let raw = (try? c.decode([String: InputKey].self, forKey: .bindings)) ?? [:]
        bindings = Dictionary(uniqueKeysWithValues: raw.compactMap { k, v in PadTarget(rawValue: k).map { ($0, v) } })
    }

    public func encode(to e: Encoder) throws {
        var c = e.container(keyedBy: CodingKeys.self)
        try c.encode(enabled, forKey: .enabled)
        try c.encode(Dictionary(uniqueKeysWithValues: bindings.map { ($0.key.rawValue, $0.value) }), forKey: .bindings)
    }
}

// MARK: - presets

/// A built-in key layout, optionally tied to a game (`gameKey` = GameProfile.key).
/// Users can retune a preset's keys but not create presets.
public struct KeyboardPreset: Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let gameKey: String?
    public let bindings: [PadTarget: InputKey]
    /// What each control does in the game, shown beside the key.
    public let actions: [PadTarget: String]
}

public enum KeyboardPresets {
    /// GTA VI (PS5 default control scheme "Par défaut"), ported to PC-style keys:
    /// WASD to move, hold right click and move the mouse to look, left click
    /// shoots/accelerates, E aims/brakes,
    /// Space jump/handbrake, Shift sprint, F interact/exit vehicle, R melee,
    /// Q cover, C crouch, Tab holster, T phone, G explosives, M map, Esc pause.
    /// Keys are positions, so an AZERTY keyboard gets ZQSD, A for cover, etc.
    public static let gta6 = KeyboardPreset(
        id: "gta6", name: "Grand Theft Auto VI", gameKey: "gta6",
        bindings: [
            .leftUp: .key(13, "W"), .leftLeft: .key(0, "A"), .leftDown: .key(1, "S"), .leftRight: .key(2, "D"),
            .rightUp: .key(126, "↑"), .rightLeft: .key(123, "←"), .rightDown: .key(125, "↓"), .rightRight: .key(124, "→"),
            .cross: .key(49, "Space"), .circle: .key(8, "C"), .square: .key(15, "R"), .triangle: .key(3, "F"),
            .l1: .key(48, "Tab"), .r1: .key(12, "Q"), .l2: .key(14, "E"), .r2: .mouseLeft, .mouseLook: .mouseRight,
            .l3: .key(56, "Shift"), .r3: .key(9, "V"),
            .dpadUp: .key(17, "T"), .dpadLeft: .key(7, "X"), .dpadDown: .key(6, "Z"), .dpadRight: .key(5, "G"),
            .options: .key(53, "Esc"), .touchpad: .key(46, "M"),
        ],
        actions: [
            .leftUp: "Move · steer", .leftDown: "Move · steer", .leftLeft: "Move · steer", .leftRight: "Move · steer",
            .rightUp: "Camera", .rightDown: "Camera", .rightLeft: "Camera", .rightRight: "Camera",
            .mouseLook: "Look around",
            .cross: "Jump / climb · Handbrake · Open parachute",
            .circle: "Crouch · Headlights · Bunny hop",
            .square: "Melee · Roll left (aircraft)",
            .triangle: "Interact · Enter / exit vehicle · Quick weapon swap",
            .l1: "Holster weapon",
            .r1: "Take cover · Shoot from vehicle · Dive",
            .l2: "Aim · Brake / reverse",
            .r2: "Shoot · Accelerate",
            .l3: "Sprint · Horn / nitro · Landing gear",
            .r3: "Look behind · Throw trajectory",
            .dpadUp: "Phone · Zoom in",
            .dpadLeft: "Radio · Swap shoulder · Left indicator",
            .dpadDown: "Objective / mini-map · Zoom out",
            .dpadRight: "Drop explosives · Right indicator",
            .options: "Pause",
            .touchpad: "Map",
        ])

    public static let all: [KeyboardPreset] = [gta6]

    public static func preset(id: String) -> KeyboardPreset? { all.first { $0.id == id } }
    public static func preset(forGame key: String?) -> KeyboardPreset? { key.flatMap { k in all.first { $0.gameKey == k } } }
}

// MARK: - mouse look

/// Turns mouse movement into right-stick deflection while the look key is held.
/// Mouse speed maps to stick deflection (a stick sets turn *speed*), lifted past
/// the deadzone games put around the stick centre, lightly smoothed.
public struct MouseLook: Sendable {
    /// 1 = full deflection at 1000 px/s of mouse movement.
    public var sensitivity: Double = 1
    /// Stick fraction games ignore around the centre; small motions start just past it.
    public var deadzone: Double = 0.15
    private var dx = 0.0, dy = 0.0
    private var out = (0.0, 0.0)

    public init(sensitivity: Double = 1) { self.sensitivity = sensitivity }

    /// Mouse deltas in points (y down positive, like the stick).
    public mutating func add(dx: Double, dy: Double) { self.dx += dx; self.dy += dy }

    /// Stick for the last `dt` seconds of movement; call at a steady rate.
    public mutating func tick(dt: Double) -> (x: Int16, y: Int16) {
        let full = 1000 / max(0.05, sensitivity)            // px/s at full deflection
        func shape(_ d: Double) -> Double {
            let v = d / dt / full
            guard abs(v) > 0.002 else { return 0 }
            let m = min(1, deadzone + (1 - deadzone) * abs(v))
            return v < 0 ? -m : m
        }
        let tx = shape(dx), ty = shape(dy)
        dx = 0; dy = 0
        out = (out.0 * 0.35 + tx * 0.65, out.1 * 0.35 + ty * 0.65)
        if abs(out.0) < 0.01 { out.0 = 0 }
        if abs(out.1) < 0.01 { out.1 = 0 }
        return (Int16((out.0 * 32767).rounded()), Int16((out.1 * 32767).rounded()))
    }

    public mutating func reset() { dx = 0; dy = 0; out = (0, 0) }
}
