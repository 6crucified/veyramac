// SPDX-License-Identifier: GPL-3.0-only
// Keyboard and mouse -> controller during Remote Play (mapping: KeyboardMapping).
// Keys count while a Pixel window is focused and no text field is being edited;
// mouse buttons count when clicked on the video. ⌘ shortcuts are left alone.
import AppKit
import SwiftUI
import PixelEngine
import PixelInput

/// Key codes physically held while Pixel is focused (virtual keyboard display).
@MainActor
final class PhysicalKeys: ObservableObject {
    @Published private(set) var down: Set<UInt16> = []

    func observe(_ e: NSEvent) {
        switch e.type {
        case .keyDown: if !e.isARepeat { down.insert(e.keyCode) }
        case .keyUp: down.remove(e.keyCode)
        case .flagsChanged:
            // Device-dependent bits tell left and right modifiers apart (IOLLEvent.h).
            let raw = e.modifierFlags.rawValue
            let side: [UInt16: UInt] = [56: 0x2, 60: 0x4, 59: 0x1, 62: 0x2000, 58: 0x20, 61: 0x40, 55: 0x8, 54: 0x10]
            let on: Bool
            if let bit = side[e.keyCode] { on = raw & bit != 0 }
            else if let flag = KeyboardInput.modifierFlag(e.keyCode) { on = e.modifierFlags.contains(flag) }   // caps lock: its toggle state
            else { return }
            if on { down.insert(e.keyCode) } else { down.remove(e.keyCode) }
            // macOS drops key-up events of keys released while ⌘ is held.
            if (e.keyCode == 55 || e.keyCode == 54) && !e.modifierFlags.contains(.command) {
                down = down.filter { KeyboardInput.modifierFlag($0) != nil }
            }
        default: break
        }
    }

    func clear() { if !down.isEmpty { down.removeAll() } }
}

@MainActor
final class KeyboardInput: ObservableObject {
    /// Every key held, mapped or not.
    let physical = PhysicalKeys()
    /// The keys in effect: the active preset with the user's changes to it.
    /// Edits made here are kept per preset.
    @Published var mapping: KeyboardMapping {
        didSet {
            guard !loading else { return }
            edits[preset.id] = mapping.bindings == preset.bindings ? nil : mapping.bindings
            UserDefaults.standard.set(mapping.enabled, forKey: "keyboard.enabled")
            if let d = try? JSONEncoder().encode(edits.mapValues { KeyboardMapping(bindings: $0) }) {
                UserDefaults.standard.set(d, forKey: "keyboard.edits")
            }
            push()
        }
    }
    @Published private(set) var preset: KeyboardPreset = KeyboardPresets.gta6
    var isModified: Bool { edits[preset.id] != nil }

    private var edits: [String: [PadTarget: InputKey]] = [:]
    private var loading = false
    /// Target waiting for a key press (Keyboard pane).
    @Published var capturing: PadTarget?
    /// Inputs held right now (shown highlighted in the Keyboard pane).
    @Published private(set) var held: Set<InputKey> = []

    /// Set by AppModel: true while a Remote Play session takes input.
    var active = false { didSet { if !active { releaseAll(); push() } } }
    weak var engine: Engine?

    private var monitor: Any?
    private var observers: [NSObjectProtocol] = []

    /// Mouse look: right stick from mouse movement while the look key is held.
    @Published var mouseSensitivity: Double = UserDefaults.standard.object(forKey: "keyboard.mouseSensitivity") as? Double ?? 1 {
        didSet { UserDefaults.standard.set(mouseSensitivity, forKey: "keyboard.mouseSensitivity"); look.sensitivity = mouseSensitivity }
    }
    private var look = MouseLook()
    private var lookStick: (x: Int16, y: Int16) = (0, 0)
    private var lookTimer: Timer?
    private var looking: Bool { lookTimer != nil }

    init() {
        let d = UserDefaults.standard
        mapping = .defaults
        edits = d.data(forKey: "keyboard.edits")
            .flatMap { try? JSONDecoder().decode([String: KeyboardMapping].self, from: $0) }?.mapValues(\.bindings) ?? [:]
        // Mapping saved by the first version (no presets then): keep only its on/off switch.
        if let old = d.data(forKey: "keyboardMapping").flatMap({ try? JSONDecoder().decode(KeyboardMapping.self, from: $0) }) {
            d.set(old.enabled, forKey: "keyboard.enabled")
            d.removeObject(forKey: "keyboardMapping")
        }
        edits = edits.filter { KeyboardPresets.preset(id: $0.key) != nil }
        // Right click moved from L2 to mouse look: carry that over into saved edits.
        if var e = edits["gta6"], e[.mouseLook] == nil, e[.l2] == .mouseRight {
            e[.l2] = KeyboardPresets.gta6.bindings[.l2]
            e[.mouseLook] = .mouseRight
            edits["gta6"] = e == KeyboardPresets.gta6.bindings ? nil : e
        }
        look.sensitivity = mouseSensitivity
        reload()
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp, .flagsChanged,
                                                             .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp,
                                                             .mouseMoved, .leftMouseDragged, .rightMouseDragged]) { [weak self] e in
            // Local monitors run on the main thread.
            nonisolated(unsafe) let ev = e
            let keep = MainActor.assumeIsolated { self?.handle(ev) != nil || self == nil }
            return keep ? ev : nil
        }
        // Keys released while another app has focus never arrive: let go of everything.
        observers.append(NotificationCenter.default.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.releaseAll(); self?.physical.clear(); self?.capturing = nil }
        })
    }

    /// Back to the preset's own keys.
    func resetToDefaults() { mapping.bindings = preset.bindings }

    private func reload() {
        // One preset for now (GTA VI); more games will each get theirs.
        let p = KeyboardPresets.gta6
        let enabled = UserDefaults.standard.object(forKey: "keyboard.enabled") as? Bool ?? true
        loading = true
        preset = p
        mapping = KeyboardMapping(enabled: enabled, bindings: edits[p.id] ?? p.bindings)
        loading = false
        capturing = nil
        releaseAll()
        push()
    }

    // MARK: events

    /// nil swallows the event.
    private func handle(_ e: NSEvent) -> NSEvent? {
        physical.observe(e)
        if let target = capturing { return capture(e, for: target) }
        guard active, mapping.enabled else { return e }
        switch e.type {
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged:
            if looking { look.add(dx: Double(e.deltaX), dy: Double(e.deltaY)) }
            return e
        case .keyUp:
            // A held key is always let go, whatever modifiers or focus say now:
            // E pressed, ⌘ pressed, E released used to leave L2 held for good.
            let k = key(e)
            if held.contains(k) { set(k, false); return nil }
            return e
        case .keyDown:
            if e.modifierFlags.contains(.command) || editingText(e) { return e }
            let k = key(e)
            guard mapping.isBound(k) else { return e }
            if !e.isARepeat { set(k, true) }
            return nil                                   // no beep, no SwiftUI shortcut
        case .flagsChanged:
            // macOS never sends key-up for keys released while ⌘ is down:
            // when ⌘ goes up, let go of every held key that isn't a modifier.
            if (e.keyCode == 55 || e.keyCode == 54) && !e.modifierFlags.contains(.command) {
                for k in held where k.kind == .key && Self.modifierFlag(k.code) == nil { set(k, false) }
            }
            let k = key(e)
            guard mapping.isBound(k), let flag = Self.modifierFlag(e.keyCode) else { return e }
            set(k, e.modifierFlags.contains(flag))
            return e
        case .leftMouseDown, .rightMouseDown:
            let k: InputKey = e.type == .leftMouseDown ? .mouseLeft : .mouseRight
            guard mapping.isBound(k), onVideo(e) else { return e }
            set(k, true)
            return nil
        case .leftMouseUp, .rightMouseUp:
            let k: InputKey = e.type == .leftMouseUp ? .mouseLeft : .mouseRight
            guard held.contains(k) else { return e }
            set(k, false)
            return nil
        default:
            return e
        }
    }

    private func capture(_ e: NSEvent, for target: PadTarget) -> NSEvent? {
        switch e.type {
        case .keyDown:
            if e.keyCode == 53 { capturing = nil; return nil }          // Esc cancels
            if e.isARepeat { return nil }
            mapping.bind(target, to: key(e))
        case .flagsChanged:
            // Assign a modifier on press, not release.
            guard let flag = Self.modifierFlag(e.keyCode), e.modifierFlags.contains(flag) else { return nil }
            mapping.bind(target, to: key(e))
        case .leftMouseDown: mapping.bind(target, to: .mouseLeft)
        case .rightMouseDown: mapping.bind(target, to: .mouseRight)
        default: return nil
        }
        capturing = nil
        return nil
    }

    private func set(_ k: InputKey, _ down: Bool) {
        if down { guard held.insert(k).inserted else { return } } else { guard held.remove(k) != nil else { return } }
        if mapping.bindings[.mouseLook] == k { down ? startLook() : stopLook() }
        push()
    }

    private func releaseAll() {
        stopLook()
        guard !held.isEmpty else { return }
        held.removeAll()
        push()
    }

    private func push() {
        guard active else { engine?.remotePlay.setKeyboard(MappedPadState()); return }
        var s = mapping.state(held: held)
        if lookStick != (0, 0) { s.rx = lookStick.x; s.ry = lookStick.y }
        engine?.remotePlay.setKeyboard(s)
    }

    // MARK: mouse look

    private func startLook() {
        guard !looking else { return }
        look.reset()
        NSApp.keyWindow?.acceptsMouseMovedEvents = true
        // Pin the cursor in place: movement still reports deltas, the pointer
        // can't hit a screen edge or wander onto other windows.
        CGAssociateMouseAndMouseCursorPosition(0)
        NSCursor.hide()
        let t = Timer(timeInterval: 1.0 / 120, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.lookTick() }
        }
        RunLoop.main.add(t, forMode: .common)
        lookTimer = t
    }

    private func stopLook() {
        guard let t = lookTimer else { return }
        t.invalidate()
        lookTimer = nil
        CGAssociateMouseAndMouseCursorPosition(1)
        NSCursor.unhide()
        look.reset()
        if lookStick != (0, 0) { lookStick = (0, 0); push() }
    }

    private func lookTick() {
        let s = look.tick(dt: 1.0 / 120)
        guard s != lookStick else { return }
        lookStick = s
        push()
    }

    private func editingText(_ e: NSEvent) -> Bool {
        (e.window ?? NSApp.keyWindow)?.firstResponder is NSText
    }

    /// True when the click landed on the video (player or output window).
    private func onVideo(_ e: NSEvent) -> Bool {
        guard let w = e.window, let content = w.contentView else { return false }
        if content is PresentationView { return true }                  // full-screen output window
        var v = content.hitTest(content.convert(e.locationInWindow, from: nil))
        while let view = v {
            if view is PresentationView { return true }
            v = view.superview
        }
        return false
    }

    private func key(_ e: NSEvent) -> InputKey { .key(e.keyCode, Self.label(e)) }

    // MARK: key names

    static func modifierFlag(_ code: UInt16) -> NSEvent.ModifierFlags? {
        switch code {
        case 55, 54: return .command
        case 56, 60: return .shift
        case 59, 62: return .control
        case 58, 61: return .option
        case 57: return .capsLock
        case 63: return .function
        default: return nil
        }
    }

    private static let names: [UInt16: String] = [
        36: "Return", 48: "Tab", 49: "Space", 51: "Delete", 53: "Esc", 117: "⌦",
        56: "Shift", 60: "Right Shift", 59: "Control", 62: "Right Control", 58: "Option", 61: "Right Option",
        57: "Caps Lock", 63: "fn", 123: "←", 124: "→", 125: "↓", 126: "↑",
        115: "Home", 119: "End", 116: "Page Up", 121: "Page Down", 76: "Enter",
        122: "F1", 120: "F2", 99: "F3", 118: "F4", 96: "F5", 97: "F6", 98: "F7", 100: "F8", 101: "F9", 109: "F10", 103: "F11", 111: "F12",
    ]

    static func label(_ e: NSEvent) -> String {
        if let n = names[e.keyCode] { return n }
        if e.type == .keyDown || e.type == .keyUp, let c = e.charactersIgnoringModifiers, !c.isEmpty,
           c.unicodeScalars.allSatisfy({ !CharacterSet.controlCharacters.contains($0) }) {
            return c.uppercased()
        }
        return "Key \(e.keyCode)"
    }
}
