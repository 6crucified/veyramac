// SPDX-License-Identifier: GPL-3.0-only
// On-screen Mac keyboard next to the virtual controller: keys light up while
// held on the real keyboard. Labels come from the active input source, so an
// AZERTY or ISO keyboard shows its own characters and shape.
import Carbon.HIToolbox
import SwiftUI
import PixelInput

struct VirtualKeyboard: View {
    @ObservedObject var physical: PhysicalKeys
    @ObservedObject var input: KeyboardInput
    @StateObject private var layout = KeyboardLayout()

    private let gap: CGFloat = 3
    private let rowHeight: CGFloat = 22

    var body: some View {
        GeometryReader { geo in
            let unit = (geo.size.width - gap * 14) / 14.5 + gap
            VStack(alignment: .leading, spacing: gap) {
                ForEach(Array(layout.rows.enumerated()), id: \.offset) { _, row in
                    HStack(spacing: gap) {
                        ForEach(row) { k in cap(k, unit: unit) }
                    }
                }
            }
        }
        .frame(height: rowHeight * 5 + gap * 4)
        .onReceive(NotificationCenter.default.publisher(for: NSTextInputContext.keyboardSelectionDidChangeNotification)) { _ in
            layout.reload()
        }
    }

    @ViewBuilder
    private func cap(_ k: KeyCapSpec, unit: CGFloat) -> some View {
        let width = max(0, k.width * unit - gap)
        if let pair = k.stacked {
            VStack(spacing: 1) {
                keyFace(pair.0, label: label(for: pair.0), width: width, height: (rowHeight - 1) / 2)
                keyFace(pair.1, label: label(for: pair.1), width: width, height: (rowHeight - 1) / 2)
            }
        } else {
            keyFace(k.code, label: k.label ?? label(for: k.code), width: width, height: rowHeight, small: k.label != nil)
        }
    }

    private func label(for code: UInt16) -> String { layout.label(code) }

    private func keyFace(_ code: UInt16, label: String, width: CGFloat, height: CGFloat, small: Bool = false) -> some View {
        let down = physical.down.contains(code)
        let mapped = input.mapping.isBound(.key(code, ""))
        return Text(label)
            .font(.system(size: small || label.count > 1 ? 8.5 : 10, weight: .semibold, design: .rounded))
            .lineLimit(1).minimumScaleFactor(0.6)
            .foregroundStyle(down ? V.onAccent : (mapped ? V.text : V.text3))
            .frame(width: width, height: height)
            .background(down ? V.accent : (mapped ? V.surfaceHi.opacity(1.8) : V.surfaceHi),
                        in: RoundedRectangle(cornerRadius: 4, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 4, style: .continuous)
                .strokeBorder(mapped && !down ? V.accent.opacity(0.35) : V.line))
            .shadow(color: down ? V.accent.opacity(0.6) : .clear, radius: 4)
            .animation(.easeOut(duration: 0.06), value: down)
            .help(mapped ? "Mapped to a controller button (Keyboard pane)" : "")
    }
}

struct KeyCapSpec: Identifiable {
    let id = UUID()
    let code: UInt16
    var width: CGFloat = 1
    /// Fixed label (modifiers, specials); nil = from the keyboard layout.
    var label: String?
    /// Two half-height keys in one slot (up/down arrows).
    var stacked: (UInt16, UInt16)?
}

/// Rows of the Mac keyboard (ANSI or ISO) and the layout's characters.
@MainActor
final class KeyboardLayout: ObservableObject {
    @Published private(set) var rows: [[KeyCapSpec]] = []
    private var labels: [UInt16: String] = [:]

    init() { reload() }

    func label(_ code: UInt16) -> String { labels[code] ?? "" }

    func reload() {
        let iso = KBGetLayoutType(Int16(LMGetKbdType())) == kKeyboardISO
        rows = Self.rows(iso: iso)
        var l: [UInt16: String] = [:]
        for row in rows {
            for k in row where k.label == nil && k.stacked == nil { l[k.code] = Self.character(k.code) ?? "" }
        }
        labels = l
    }

    private static func k(_ c: UInt16, _ w: CGFloat = 1, _ label: String? = nil) -> KeyCapSpec { KeyCapSpec(code: c, width: w, label: label) }

    private static func rows(iso: Bool) -> [[KeyCapSpec]] {
        let letters1: [UInt16] = [12, 13, 14, 15, 17, 16, 32, 34, 31, 35, 33, 30]
        let letters2: [UInt16] = [0, 1, 2, 3, 5, 4, 38, 40, 37, 41, 39]
        let letters3: [UInt16] = [6, 7, 8, 9, 11, 45, 46, 43, 47, 44]
        let numbers: [UInt16] = [18, 19, 20, 21, 23, 22, 26, 28, 25, 29, 27, 24]
        let bottom: [KeyCapSpec] = [
            k(63, 1, "fn"), k(59, 1, "⌃"), k(58, 1, "⌥"), k(55, 1.25, "⌘"), k(49, 5, ""), k(54, 1.25, "⌘"), k(61, 1, "⌥"),
            k(123, 1, "←"), KeyCapSpec(code: 126, stacked: (126, 125)), k(124, 1, "→"),
        ]
        if iso {
            // ISO: extra key beside left shift (50), key left of 1 is 10, Return spans two rows.
            return [
                [k(10)] + numbers.map { k($0) } + [k(51, 1.5, "⌫")],
                [k(48, 1.5, "⇥")] + letters1.map { k($0) } + [k(36, 1, "⏎")],
                [k(57, 1.75, "⇪")] + letters2.map { k($0) } + [k(42), k(36, 0.75, " ")],
                [k(56, 1.25, "⇧"), k(50)] + letters3.map { k($0) } + [k(60, 2.25, "⇧")],
                bottom,
            ]
        }
        return [
            [k(50)] + numbers.map { k($0) } + [k(51, 1.5, "⌫")],
            [k(48, 1.5, "⇥")] + letters1.map { k($0) } + [k(42)],
            [k(57, 1.75, "⇪")] + letters2.map { k($0) } + [k(36, 1.75, "⏎")],
            [k(56, 2.25, "⇧")] + letters3.map { k($0) } + [k(60, 2.25, "⇧")],
            bottom,
        ]
    }

    /// Name to show for a bound input: the current layout's character for
    /// printing keys (Z on AZERTY for the W position), else the stored label.
    static func displayName(_ k: InputKey) -> String {
        guard k.kind == .key, !k.label.isEmpty, k.label.count == 1 else { return k.label }
        return character(k.code) ?? k.label
    }

    /// The character a key types with no modifiers in the current layout.
    static func character(_ code: UInt16) -> String? {
        guard let src = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
              let ptr = TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData) else { return nil }
        let data = Unmanaged<CFData>.fromOpaque(ptr).takeUnretainedValue() as Data
        return data.withUnsafeBytes { raw -> String? in
            guard let layout = raw.baseAddress?.assumingMemoryBound(to: UCKeyboardLayout.self) else { return nil }
            var dead: UInt32 = 0
            var chars = [UniChar](repeating: 0, count: 4)
            var n = 0
            let err = UCKeyTranslate(layout, code, UInt16(kUCKeyActionDisplay), 0, UInt32(LMGetKbdType()),
                                     OptionBits(kUCKeyTranslateNoDeadKeysBit), &dead, chars.count, &n, &chars)
            guard err == noErr, n > 0 else { return nil }
            let s = String(utf16CodeUnits: chars, count: n).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !s.isEmpty, s.unicodeScalars.allSatisfy({ !CharacterSet.controlCharacters.contains($0) && $0.value < 0xF700 }) else { return nil }
            return s.uppercased()
        }
    }
}
