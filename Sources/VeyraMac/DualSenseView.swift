// SPDX-License-Identifier: GPL-3.0-only
// Drawn DualSense: shows what the console receives right now (physical pad,
// keyboard, on-screen presses merged), and can still be clicked/dragged as an
// on-screen controller. Plus a gyroscope indicator for the controller
// connected to this Mac.
import SwiftUI
import VeyraInput

struct DualSenseView: View {
    @ObservedObject var pad: PadState
    /// Live state (session or physical controller); nil when nothing is connected.
    let live: PadSnapshot?
    let interactive: Bool
    let press: (PadButton, Bool) -> Void
    let stick: (_ right: Bool, _ x: Double, _ y: Double) -> Void

    static let size = CGSize(width: 330, height: 206)

    private func down(_ b: PadButton) -> Bool { pad.held.contains(b) || (live?.isDown(b) ?? false) }

    var body: some View {
        ZStack(alignment: .topLeading) {
            shell
            trigger(.l2, "L2", value: live?.l2 ?? 0, x: 34)
            trigger(.r2, "R2", value: live?.r2 ?? 0, x: 238)
            bumper(.l1, "L1", x: 34)
            bumper(.r1, "R1", x: 238)

            // touchpad + light bar
            key(.touchpad, x: 165, y: 70) { on in
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(on ? V.accent : Color.white.opacity(0.10))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Color.white.opacity(0.10)))
                    .frame(width: 110, height: 50)
            }
            lightBar(x: 108); lightBar(x: 222)

            // create / options
            key(.create, x: 98, y: 52) { on in Capsule().fill(on ? V.accent : Color.white.opacity(0.22)).frame(width: 7, height: 15) }
            key(.options, x: 232, y: 52) { on in Capsule().fill(on ? V.accent : Color.white.opacity(0.22)).frame(width: 7, height: 15) }

            // d-pad
            dpad(.up, x: 66, y: 66, rot: 0); dpad(.down, x: 66, y: 102, rot: 180)
            dpad(.left, x: 48, y: 84, rot: 270); dpad(.right, x: 84, y: 84, rot: 90)

            // face buttons
            face(.triangle, "triangle", x: 264, y: 64); face(.cross, "xmark", x: 264, y: 104)
            face(.square, "square", x: 244, y: 84); face(.circle, "circle", x: 284, y: 84)

            // sticks
            stickView(right: false, x: 122, y: 132)
            stickView(right: true, x: 208, y: 132)

            // PS + mute
            key(.ps, x: 165, y: 134) { on in
                Circle().fill(on ? V.accent : Color.white.opacity(0.14)).frame(width: 20, height: 20)
                    .overlay(Image(systemName: "playstation.logo").font(.system(size: 9, weight: .bold))
                        .foregroundStyle(on ? V.onAccent : V.text2))
            }
            Capsule().fill(Color.white.opacity(0.12)).frame(width: 16, height: 5).position(x: 165, y: 154)
        }
        .frame(width: Self.size.width, height: Self.size.height)
    }

    // MARK: parts

    private var shell: some View {
        let fill = LinearGradient(colors: [Color(white: 0.30), Color(white: 0.20)], startPoint: .top, endPoint: .bottom)
        return ZStack {
            RoundedRectangle(cornerRadius: 34, style: .continuous).fill(fill)
                .frame(width: 292, height: 104).position(x: 165, y: 92)
            Capsule().fill(fill).frame(width: 66, height: 126)
                .rotationEffect(.degrees(16)).position(x: 62, y: 140)
            Capsule().fill(fill).frame(width: 66, height: 126)
                .rotationEffect(.degrees(-16)).position(x: 268, y: 140)
            // dark core where the sticks sit
            RoundedRectangle(cornerRadius: 26, style: .continuous).fill(Color(white: 0.11))
                .frame(width: 150, height: 58).position(x: 165, y: 134)
        }
        .shadow(color: .black.opacity(0.45), radius: 10, y: 4)
    }

    private func lightBar(x: CGFloat) -> some View {
        Capsule().fill(live == nil ? Color.white.opacity(0.08) : V.accent.opacity(0.55))
            .frame(width: 3, height: 40).position(x: x, y: 70)
    }

    private func key<Content: View>(_ b: PadButton, x: CGFloat, y: CGFloat, @ViewBuilder _ content: (Bool) -> Content) -> some View {
        let on = down(b)
        return content(on)
            .scaleEffect(on ? 0.92 : 1)
            .animation(.easeOut(duration: 0.06), value: on)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0)
                .onChanged { _ in if interactive && !pad.held.contains(b) { press(b, true) } }
                .onEnded { _ in if pad.held.contains(b) { press(b, false) } })
            .position(x: x, y: y)
    }

    private func dpad(_ b: PadButton, x: CGFloat, y: CGFloat, rot: Double) -> some View {
        key(b, x: x, y: y) { on in
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .fill(on ? V.accent : Color.white.opacity(0.16))
                .frame(width: 17, height: 17)
                .overlay(Image(systemName: "arrowtriangle.up.fill").font(.system(size: 6))
                    .foregroundStyle(on ? V.onAccent : V.text3).rotationEffect(.degrees(rot)))
        }
    }

    private func face(_ b: PadButton, _ icon: String, x: CGFloat, y: CGFloat) -> some View {
        key(b, x: x, y: y) { on in
            Circle().fill(on ? V.accent : Color.white.opacity(0.16)).frame(width: 19, height: 19)
                .overlay(Image(systemName: icon).font(.system(size: 8, weight: .bold)).foregroundStyle(on ? V.onAccent : V.text2))
        }
    }

    private func bumper(_ b: PadButton, _ label: String, x: CGFloat) -> some View {
        key(b, x: x + 29, y: 33) { on in
            RoundedRectangle(cornerRadius: 5, style: .continuous)
                .fill(on ? V.accent : Color(white: 0.24))
                .frame(width: 58, height: 12)
                .overlay(Text(label).font(.system(size: 8, weight: .bold)).foregroundStyle(on ? V.onAccent : V.text3))
        }
    }

    /// Trigger with its analog pressure as a fill.
    private func trigger(_ b: PadButton, _ label: String, value: UInt8, x: CGFloat) -> some View {
        let held = pad.held.contains(b)
        let level = held ? 1 : CGFloat(value) / 255
        return key(b, x: x + 29, y: 12) { on in
            ZStack(alignment: .leading) {
                RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Color(white: 0.20))
                RoundedRectangle(cornerRadius: 6, style: .continuous).fill(V.accent.opacity(on ? 1 : 0.55))
                    .frame(width: 58 * level)
                Text(label).font(.system(size: 9, weight: .bold))
                    .foregroundStyle(level > 0.5 ? V.onAccent : V.text2)
                    .frame(maxWidth: .infinity)
            }
            .frame(width: 58, height: 16)
            .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
    }

    private func stickView(right: Bool, x: CGFloat, y: CGFloat) -> some View {
        let b: PadButton = right ? .r3 : .l3
        let local = right ? pad.right : pad.left
        let lx = right ? live?.rx : live?.lx, ly = right ? live?.ry : live?.ly
        let off = local != .zero ? local
            : CGSize(width: Double(lx ?? 0) / 32767, height: Double(ly ?? 0) / 32767)
        let r: CGFloat = 23, knob: CGFloat = 22, travel: CGFloat = 9
        let clicked = down(b)
        return ZStack {
            Circle().fill(Color.black.opacity(0.55)).frame(width: r * 2, height: r * 2)
            Circle().fill(clicked ? V.accent : Color(white: 0.30))
                .overlay(Circle().strokeBorder(Color.white.opacity(0.12)))
                .frame(width: knob, height: knob)
                .offset(x: off.width * travel, y: off.height * travel)
                .shadow(color: .black.opacity(0.5), radius: 3, y: 1)
        }
        .frame(width: r * 2, height: r * 2)
        .contentShape(Circle())
        .gesture(DragGesture(minimumDistance: 0)
            .onChanged { g in
                guard interactive else { return }
                var dx = (g.location.x - r) / travel / 2, dy = (g.location.y - r) / travel / 2
                let m = (dx * dx + dy * dy).squareRoot()
                if m > 1 { dx /= m; dy /= m }
                stick(right, dx, dy)
            }
            .onEnded { _ in stick(right, 0, 0) })
        .simultaneousGesture(TapGesture(count: 2).onEnded {
            guard interactive else { return }
            press(b, true)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { press(b, false) }
        })
        .animation(.spring(response: 0.15, dampingFraction: 0.75), value: off)
        .position(x: x, y: y)
    }
}

/// Tilt (a bubble level) and rotation speed of the controller connected to this Mac.
struct GyroIndicator: View {
    let motion: PadMotion?

    var body: some View {
        VStack(spacing: 8) {
            Text("GYRO").font(V.caps).tracking(1).foregroundStyle(V.text3)
            ZStack {
                Circle().strokeBorder(V.line, lineWidth: 1)
                Circle().strokeBorder(V.line, lineWidth: 1).padding(18)
                Rectangle().fill(V.line).frame(width: 1)
                Rectangle().fill(V.line).frame(height: 1)
                if let m = motion {
                    let t = tilt(m)
                    Circle().fill(V.accent).frame(width: 12, height: 12)
                        .shadow(color: V.accent.opacity(0.7), radius: 5)
                        .offset(x: t.width * 30, y: t.height * 30)
                }
            }
            .frame(width: 72, height: 72)
            if let m = motion {
                VStack(alignment: .leading, spacing: 1) {
                    rate("P", m.rotation.x); rate("Y", m.rotation.y); rate("R", m.rotation.z)
                }
            } else {
                Text("No controller").font(V.small).foregroundStyle(V.text3)
            }
        }
        .frame(width: 84)
    }

    /// Roll and pitch from gravity, -1...1 (sin of the angle).
    private func tilt(_ m: PadMotion) -> CGSize {
        let g = m.gravity
        let n = max(0.001, (g.x * g.x + g.y * g.y + g.z * g.z).squareRoot())
        return CGSize(width: max(-1, min(1, g.x / n)), height: max(-1, min(1, -g.z / n)))
    }

    private func rate(_ axis: String, _ v: Double) -> some View {
        Text(String(format: "%@ %+5.0f°/s", axis, v * 180 / .pi))
            .font(.system(size: 9.5, weight: .medium, design: .monospaced)).foregroundStyle(V.text3)
    }
}
