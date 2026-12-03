// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import Testing
@testable import VeyraInput

@Suite("Keyboard mapping and controller feedback")
struct ControllerInputTests {
    @Test("Held keys become buttons, triggers and normalised sticks")
    func mappingState() {
        let m = KeyboardMapping.defaults
        let w = InputKey.key(13, "W"), d = InputKey.key(2, "D"), space = InputKey.key(49, "x")
        let s = m.state(held: [w, d, space, .mouseLeft])
        #expect(s.buttons == PadTarget.cross.bit)
        #expect(s.r2 == 255 && s.l2 == 0)
        // up-right diagonal at full deflection, y up negative
        #expect(s.lx == 23170 && s.ly == -23170)
        #expect(s.rx == 0 && s.ry == 0)
        // opposite directions cancel
        let a = InputKey.key(0, "A")
        #expect(m.state(held: [a, d]).lx == 0)
        var off = m; off.enabled = false
        #expect(off.state(held: [w, space]) == MappedPadState())
    }

    @Test("Binding a key moves it off its previous target")
    func rebind() {
        var m = KeyboardMapping.defaults
        m.bind(.circle, to: .key(49, "Space"))
        #expect(m.bindings[.circle] == .key(49, ""))
        #expect(m.bindings[.cross] == nil)
    }

    @Test("Mapping survives a JSON round trip and ignores unknown targets")
    func codable() throws {
        let data = try JSONEncoder().encode(KeyboardMapping.defaults)
        #expect(try JSONDecoder().decode(KeyboardMapping.self, from: data) == .defaults)
        let old = #"{"enabled":false,"bindings":{"cross":{"kind":"key","code":49,"label":"Space"},"jump":{"kind":"mouseLeft","code":0,"label":"x"}}}"#
        let m = try JSONDecoder().decode(KeyboardMapping.self, from: Data(old.utf8))
        #expect(!m.enabled && m.bindings == [.cross: .key(49, "Space")])
    }

    @Test("Presets: one key per control, found by game")
    func presets() {
        for p in KeyboardPresets.all {
            let keys = Array(p.bindings.values)
            #expect(Set(keys).count == keys.count, "\(p.id) binds a key twice")
            #expect(Set(p.actions.keys).isSubset(of: Set(p.bindings.keys)), "\(p.id) describes an unbound control")
        }
        #expect(KeyboardPresets.preset(forGame: "gta6")?.id == "gta6")
        #expect(KeyboardPresets.preset(forGame: "msm2") == nil)
        #expect(KeyboardPresets.preset(forGame: nil) == nil)
        #expect(Set(KeyboardPresets.all.map(\.id)).count == KeyboardPresets.all.count)
    }

    @Test("Mouse look: speed to stick, past the deadzone, back to centre when still")
    func mouseLook() {
        var l = MouseLook(sensitivity: 1)
        // 1000 px/s to the right and down for a while -> full deflection
        var s: (x: Int16, y: Int16) = (0, 0)
        for _ in 0..<10 { l.add(dx: 1000.0 / 120, dy: 1000.0 / 120); s = l.tick(dt: 1.0 / 120) }
        #expect(s.x > 32000 && s.y > 32000)
        // a slow nudge still clears the deadzone
        l.reset(); l.add(dx: -0.5, dy: 0)
        let n = l.tick(dt: 1.0 / 120)
        #expect(n.x < -Int16(0.15 * 0.65 * 32767) + 100 && n.y == 0)
        // no movement -> settles to zero
        for _ in 0..<20 { s = l.tick(dt: 1.0 / 120) }
        #expect(s == (0, 0))
    }

    @Test("DualSense trigger effect bytes decode")
    func triggers() {
        #expect(TriggerEffect(type: 0x05, params: []) == .off)
        #expect(TriggerEffect(type: 0x01, params: [0, 255]) == .feedback(start: 0, strength: 1))
        // weapon: zones 2..6, strength byte 7 -> 8/8
        #expect(TriggerEffect(type: 0x25, params: [0b0100_0100, 0, 7]) == .weapon(start: 2 / 9, end: 6 / 9, strength: 1))
        // feedback: zones 0 and 9, forces 3 (-> 4/8) and 7 (-> 8/8)
        let force: UInt32 = 3 | 7 << 27
        let fb = TriggerEffect(type: 0x21, params: [0x01, 0x02, UInt8(force & 0xff), UInt8(force >> 8 & 0xff), UInt8(force >> 16 & 0xff), UInt8(force >> 24)])
        var v = [Float](repeating: 0, count: 10); v[0] = 0.5; v[9] = 1
        #expect(fb == .zonedFeedback(v))
        if case .zonedVibration(_, let f) = TriggerEffect(type: 0x26, params: [0xff, 0x03, 0, 0, 0, 0, 0, 0, 51, 0]) {
            #expect(abs(f - 0.2) < 1e-6)
        } else { Issue.record("expected vibration") }
        #expect(TriggerEffect(type: 0x01, params: [10, 200]).scaled(0) == .off)
    }

    @Test("Haptic PCM envelope and HD ring")
    func haptics() {
        let pcm: [Int16] = [16384, 0, -16384, 0]
        let e = pcm.withUnsafeBufferPointer(hapticEnvelope)
        #expect(e.left == 0.5 && e.right == 0)

        var ring = HapticRing()
        var out = [Float](repeating: 1, count: 4 * 16)
        ring.push([Int16](repeating: 8192, count: 2 * 30), upsample: 16)    // one 10 ms packet = 480 frames
        out.withUnsafeMutableBufferPointer { ring.pull(16, into: $0.baseAddress!) }
        #expect(out.allSatisfy { $0 == 0 })                                   // not primed yet (< 15 ms)
        ring.push([Int16](repeating: 8192, count: 2 * 30), upsample: 16)
        out.withUnsafeMutableBufferPointer { ring.pull(16, into: $0.baseAddress!) }
        #expect(out[0] == 0 && out[1] == 0 && out[4 * 15 + 2] == 0.25 && out[4 * 15 + 3] == 0.25)
        for _ in 0..<10 { ring.push([Int16](repeating: 0, count: 60), upsample: 16) }
        #expect(ring.frames == 1920)                                          // capped at 40 ms
    }
}
