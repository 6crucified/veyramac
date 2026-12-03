// SPDX-License-Identifier: GPL-3.0-only
// Keyboard pane: assign keys and mouse buttons to controller buttons.
import SwiftUI
import PixelInput

struct KeyboardView: View {
    @EnvironmentObject var model: AppModel
    @ObservedObject var input: KeyboardInput

    private static let groups: [(String, [PadTarget])] = [
        ("Face buttons", [.cross, .circle, .square, .triangle]),
        ("Shoulders & triggers", [.l1, .r1, .l2, .r2]),
        ("Left stick", [.leftUp, .leftDown, .leftLeft, .leftRight, .l3]),
        ("Right stick", [.mouseLook, .rightUp, .rightDown, .rightLeft, .rightRight, .r3]),
        ("D-pad", [.dpadUp, .dpadDown, .dpadLeft, .dpadRight]),
        ("System", [.options, .create, .touchpad, .ps]),
    ]

    private var live: Bool { model.isRunning && model.metrics.controlsLinked }

    var body: some View {
        VPage(title: "Keyboard",
              subtitle: "Play with keyboard and mouse: each key or click presses a controller button during Remote Play. Works alongside a real controller.",
              maxWidth: 980) {
            VSection(title: "Keyboard & mouse") {
                VRow(title: "Preset", note: "We will add support for more games soon.") {
                    Text(input.preset.name + (input.isModified ? " (your changes)" : ""))
                        .font(V.label).foregroundStyle(V.text2)
                }
                VToggleRow(title: "Use keyboard & mouse as controller",
                           note: live ? (input.mapping.enabled ? "Active. Clicks count on the video only; ⌘ shortcuts still work."
                                                               : "Off.")
                                      : "Takes effect while Remote Play is running.",
                           isOn: Binding(get: { input.mapping.enabled }, set: { input.mapping.enabled = $0 }))
                VRow(title: "Mouse look sensitivity", note: "How little mouse movement it takes to turn the camera at full speed. The top turn speed is set by the game's own camera sensitivity.") {
                    HStack(spacing: 10) {
                        Slider(value: $input.mouseSensitivity, in: 0.25...8, step: 0.25).frame(width: 180)
                        Text(String(format: "%.2f×", input.mouseSensitivity))
                            .font(.system(size: 12, weight: .medium, design: .monospaced)).foregroundStyle(V.text2)
                            .frame(width: 48, alignment: .trailing)
                    }
                }
                VRow(title: "Assign", note: "Click a key box, then press a key or click a mouse button. Esc cancels. Changes are kept for this preset.", last: true) {
                    Button(input.isModified ? "Reset to preset" : "Preset keys") { input.resetToDefaults() }
                        .buttonStyle(VButton(.ghost, compact: true))
                        .disabled(!input.isModified)
                }
            }
            HStack(alignment: .top, spacing: 20) {
                VStack(spacing: 24) { ForEach(0..<3, id: \.self) { group(Self.groups[$0]) } }
                VStack(spacing: 24) { ForEach(3..<6, id: \.self) { group(Self.groups[$0]) } }
            }
            .opacity(input.mapping.enabled ? 1 : 0.5)
        }
        .onDisappear { input.capturing = nil }
    }

    private func group(_ g: (String, [PadTarget])) -> some View {
        VSection(title: g.0) {
            ForEach(Array(g.1.enumerated()), id: \.element) { i, t in
                VRow(title: t.title, note: input.preset.actions[t], last: i == g.1.count - 1) {
                    KeyCap(target: t, input: input)
                }
            }
        }
        .frame(maxWidth: .infinity)
    }
}

/// The key assigned to one target; click to reassign.
struct KeyCap: View {
    let target: PadTarget
    @ObservedObject var input: KeyboardInput

    var body: some View {
        let key = input.mapping.bindings[target]
        let waiting = input.capturing == target
        let down = key.map(input.held.contains) ?? false
        HStack(spacing: 6) {
            Button { input.capturing = waiting ? nil : target } label: {
                HStack(spacing: 6) {
                    if let key, !waiting, key.kind != .key {
                        Image(systemName: "computermouse").font(.system(size: 10))
                    }
                    Text(waiting ? "Press a key…" : (key.map(KeyboardLayout.displayName) ?? "—"))
                        .font(.system(size: 12, weight: .semibold, design: waiting ? .default : .rounded))
                }
                .foregroundStyle(waiting || down ? V.onAccent : (key == nil ? V.text3 : V.text))
                .frame(minWidth: 96).padding(.horizontal, 10).padding(.vertical, 5)
                .background(waiting || down ? V.accent : V.surfaceHi,
                            in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(V.line))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Click, then press a key or mouse button")
            Button { input.mapping.bindings[target] = nil } label: {
                Image(systemName: "xmark").font(.system(size: 9, weight: .bold)).foregroundStyle(V.text3)
                    .frame(width: 18, height: 18).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .opacity(key == nil ? 0 : 1)
            .disabled(key == nil)
            .help("Unassign")
        }
    }
}
