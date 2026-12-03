// SPDX-License-Identifier: GPL-3.0-only
// Pixel's own look: one dark palette, one accent, a handful of controls.
// Everything here avoids SwiftUI's @State (macro plugin ships only with
// Xcode); per-control UI state lives in small ObservableObjects.
import AppKit
import SwiftUI

enum V {
    // palette
    static let bg = Color(red: 0.043, green: 0.043, blue: 0.051)          // #0B0B0D
    static let rail = Color(red: 0.035, green: 0.035, blue: 0.043)
    static let surface = Color.white.opacity(0.035)
    static let surfaceHi = Color.white.opacity(0.07)
    static let line = Color.white.opacity(0.07)
    static let text = Color.white.opacity(0.92)
    static let text2 = Color.white.opacity(0.55)
    static let text3 = Color.white.opacity(0.32)
    static let accent = Color(red: 0.47, green: 1.0, blue: 0.72)           // mint
    static let onAccent = Color(red: 0.03, green: 0.09, blue: 0.06)
    static let warn = Color(red: 1.0, green: 0.74, blue: 0.36)
    static let danger = Color(red: 1.0, green: 0.42, blue: 0.42)

    // metrics
    static let radius: CGFloat = 12
    static let radiusSmall: CGFloat = 8

    // type
    static func title(_ s: CGFloat = 22) -> Font { .system(size: s, weight: .semibold) }
    static let body = Font.system(size: 13)
    static let label = Font.system(size: 13, weight: .medium)
    static let small = Font.system(size: 11.5)
    static let caps = Font.system(size: 10.5, weight: .semibold)
    static func number(_ s: CGFloat = 22) -> Font { .system(size: s, weight: .medium, design: .monospaced) }
}

final class HoverState: ObservableObject { @Published var on = false }

// MARK: - containers

struct VCard<Content: View>: View {
    var padding: CGFloat = 18
    @ViewBuilder var content: Content
    var body: some View {
        content
            .padding(padding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
    }
}

/// Titled group of rows separated by hairlines.
struct VSection<Content: View>: View {
    let title: String
    var trailing: AnyView? = nil
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(title.uppercased()).font(V.caps).tracking(1.2).foregroundStyle(V.text3)
                Spacer()
                trailing
            }
            .padding(.horizontal, 4)
            VStack(spacing: 0) { content }
                .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
        }
    }
}

/// One settings line: title (+ optional note) on the left, control on the right.
struct VRow<Control: View>: View {
    let title: String
    var note: String? = nil
    var noteColor: Color = V.text3
    var last = false
    @ViewBuilder var control: Control
    var body: some View {
        VStack(spacing: 0) {
            HStack(alignment: .center, spacing: 16) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(V.label).foregroundStyle(V.text)
                    if let note {
                        Text(note).font(V.small).foregroundStyle(noteColor).fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer(minLength: 12)
                control
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            if !last { Rectangle().fill(V.line).frame(height: 1).padding(.leading, 16) }
        }
    }
}

/// Read-only key/value line (diagnostics).
struct VKeyValue: View {
    let key: String, value: String
    var last = false
    var body: some View {
        VRow(title: key, last: last) {
            Text(value).font(.system(size: 12.5, design: .monospaced)).foregroundStyle(V.text2)
                .textSelection(.enabled).multilineTextAlignment(.trailing)
        }
    }
}

struct VStat: View {
    let label: String, value: String
    var sub: String? = nil
    var tint: Color = V.text
    var compact = false
    var body: some View {
        VStack(alignment: .leading, spacing: compact ? 2 : 6) {
            Text(label.uppercased()).font(V.caps).tracking(1).foregroundStyle(V.text3)
            Text(value).font(V.number(compact ? 16 : 22)).foregroundStyle(tint).lineLimit(1).minimumScaleFactor(0.5)
            if let sub { Text(sub).font(V.small).foregroundStyle(V.text3).lineLimit(1) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct VBadge: View {
    let text: String
    var tint: Color = V.text2
    var dot = false
    var body: some View {
        HStack(spacing: 6) {
            if dot { Circle().fill(tint).frame(width: 6, height: 6) }
            Text(text).font(.system(size: 11, weight: .medium, design: .monospaced))
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 9).padding(.vertical, 4)
        .background(.black.opacity(0.55), in: Capsule())
        .overlay(Capsule().strokeBorder(V.line))
    }
}

struct VNote: View {
    let text: String
    var tint: Color = V.text3
    var body: some View {
        Text(text).font(V.small).foregroundStyle(tint).fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - buttons

struct VButton: ButtonStyle {
    enum Kind { case primary, secondary, ghost, danger }
    var kind: Kind = .secondary
    var compact = false
    init(_ kind: Kind = .secondary, compact: Bool = false) { self.kind = kind; self.compact = compact }
    func makeBody(configuration: Configuration) -> some View { StyledButton(cfg: configuration, kind: kind, compact: compact) }

    struct StyledButton: View {
        let cfg: Configuration
        let kind: Kind
        let compact: Bool
        @Environment(\.isEnabled) private var enabled
        @StateObject private var hover = HoverState()
        var body: some View {
            cfg.label
                .font(.system(size: compact ? 12 : 13, weight: .medium))
                .padding(.horizontal, compact ? 10 : 14)
                .padding(.vertical, compact ? 5 : 8)
                .foregroundStyle(fg)
                .background(bg, in: RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous)
                    .strokeBorder(kind == .secondary ? V.line : .clear))
                .opacity(enabled ? (cfg.isPressed ? 0.75 : 1) : 0.35)
                .contentShape(Rectangle())
                .onHover { hover.on = $0 }
                .animation(.easeOut(duration: 0.12), value: hover.on)
        }
        var fg: Color {
            switch kind {
            case .primary: return V.onAccent
            case .danger: return V.danger
            case .ghost: return hover.on ? V.text : V.text2
            case .secondary: return V.text
            }
        }
        var bg: Color {
            switch kind {
            case .primary: return hover.on && enabled ? V.accent.opacity(0.88) : V.accent
            case .secondary: return hover.on && enabled ? V.surfaceHi.opacity(1.6) : V.surfaceHi
            case .ghost: return hover.on && enabled ? V.surface : .clear
            case .danger: return hover.on && enabled ? V.danger.opacity(0.18) : V.danger.opacity(0.1)
            }
        }
    }
}

// MARK: - selection controls

/// Pill segmented control for 2–4 options.
struct VSegmented<T: Hashable>: View {
    @Binding var selection: T
    let options: [(T, String)]
    var body: some View {
        HStack(spacing: 2) {
            ForEach(Array(options.enumerated()), id: \.offset) { _, o in
                let on = o.0 == selection
                Button { selection = o.0 } label: {
                    Text(o.1)
                        .font(.system(size: 12, weight: on ? .semibold : .medium))
                        .foregroundStyle(on ? V.text : V.text2)
                        .padding(.horizontal, 11).padding(.vertical, 5)
                        .background(on ? V.surfaceHi.opacity(1.8) : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusable(false)
            }
        }
        .padding(2)
        .background(Color.black.opacity(0.35), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(V.line))
        .animation(.easeOut(duration: 0.15), value: selection)
    }
}

/// Drop-down: our own button; the list is a plain NSMenu popped under it
/// (SwiftUI's Menu ignores custom labels on macOS).
struct VSelect<T: Hashable>: View {
    @Binding var selection: T
    let options: [(T, String)]
    var disabled: Set<T> = []
    var width: CGFloat? = nil
    var placeholder = "—"
    @StateObject private var hover = HoverState()
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        Button { pop() } label: {
            HStack(spacing: 8) {
                Text(options.first { $0.0 == selection }?.1 ?? placeholder)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(options.contains { $0.0 == selection } ? V.text : V.text2)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).foregroundStyle(V.text3)
            }
            .padding(.horizontal, 11).padding(.vertical, 6)
            .frame(width: width)
            .background(hover.on && enabled ? V.surfaceHi.opacity(1.6) : V.surfaceHi,
                        in: RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous).strokeBorder(V.line))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusable(false)
        .onHover { hover.on = $0 }
        .fixedSize()
    }

    private func pop() {
        guard !options.isEmpty else { return }
        let menu = NSMenu()
        menu.autoenablesItems = false
        let target = MenuTarget()
        for (i, o) in options.enumerated() {
            let item = NSMenuItem(title: o.1, action: #selector(MenuTarget.pick(_:)), keyEquivalent: "")
            item.tag = i
            item.target = target
            item.state = o.0 == selection ? .on : .off
            item.isEnabled = !disabled.contains(o.0)
            menu.addItem(item)
        }
        let binding = $selection, values = options.map(\.0)
        target.onPick = { binding.wrappedValue = values[$0] }
        objc_setAssociatedObject(menu, &MenuTarget.key, target, .OBJC_ASSOCIATION_RETAIN)
        if let ev = NSApp.currentEvent, let view = ev.window?.contentView {
            let p = view.convert(ev.locationInWindow, from: nil)
            menu.popUp(positioning: nil, at: NSPoint(x: p.x - 20, y: p.y - 14), in: view)
        }
    }
}

private final class MenuTarget: NSObject {
    static var key = 0
    var onPick: ((Int) -> Void)?
    @objc func pick(_ item: NSMenuItem) { onPick?(item.tag) }
}

struct VSwitch: ToggleStyle {
    func makeBody(configuration: Configuration) -> some View {
        Button { configuration.isOn.toggle() } label: {
            ZStack(alignment: configuration.isOn ? .trailing : .leading) {
                Capsule().fill(configuration.isOn ? V.accent : V.surfaceHi.opacity(1.6))
                    .frame(width: 34, height: 20)
                Circle().fill(configuration.isOn ? V.onAccent : V.text2)
                    .frame(width: 14, height: 14).padding(3)
            }
            .animation(.spring(response: 0.25, dampingFraction: 0.8), value: configuration.isOn)
        }
        .buttonStyle(.plain)
    }
}

/// Settings row with a switch.
struct VToggleRow: View {
    let title: String
    var note: String? = nil
    @Binding var isOn: Bool
    var last = false
    var body: some View {
        VRow(title: title, note: note, last: last) { Toggle("", isOn: $isOn).toggleStyle(VSwitch()).labelsHidden() }
    }
}

struct VField: TextFieldStyle {
    func _body(configuration: TextField<Self._Label>) -> some View {
        configuration
            .textFieldStyle(.plain)
            .font(.system(size: 13))
            .foregroundStyle(V.text)
            .padding(.horizontal, 11).padding(.vertical, 8)
            .background(Color.black.opacity(0.35), in: RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous).strokeBorder(V.line))
    }
}

/// Page scaffold: big title, optional subtitle, scrolling content.
struct VPage<Content: View>: View {
    let title: String
    var subtitle: String? = nil
    var maxWidth: CGFloat = 820
    @ViewBuilder var content: Content
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(title).font(V.title(26)).foregroundStyle(V.text)
                    if let subtitle { Text(subtitle).font(V.body).foregroundStyle(V.text2) }
                }
                content
            }
            .padding(.horizontal, 36).padding(.vertical, 28)
            .frame(maxWidth: maxWidth, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .scrollIndicators(.never)
    }
}
