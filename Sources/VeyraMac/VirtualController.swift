// SPDX-License-Identifier: GPL-3.0-only
// On-screen DualSense for Remote Play: shows live input (DualSenseView) and
// can be clicked/dragged.
// Input goes through RemotePlayProvider.setVirtual / setVirtualStick and is
// merged with any physical controller.
import SwiftUI
import VeyraInput

@MainActor
final class PadState: ObservableObject {
    @Published var held: Set<PadButton> = []
    @Published var left = CGSize.zero      // knob offsets, -1...1
    @Published var right = CGSize.zero
}

struct VirtualController: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var pad = PadState()

    private var active: Bool { model.isRunning && model.metrics.controlsLinked }

    var body: some View {
        HStack(alignment: .center, spacing: 20) {
            controller.fixedSize()
            Rectangle().fill(V.line).frame(width: 1).padding(.vertical, 4)
            VirtualKeyboard(physical: model.keyboard.physical, input: model.keyboard)
                .frame(width: 430)
        }
        .fixedSize()                     // hug the content: the divider would otherwise take all the height
        .padding(.horizontal, 18).padding(.vertical, 12)
        .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
        .onChange(of: active) { _, on in if !on { releaseAll() } }
        .onDisappear { releaseAll() }
    }

    private var controller: some View {
        VStack(spacing: 6) {
            // 60 Hz redraw: the drawing follows the controller, keyboard and console state live.
            TimelineView(.animation(minimumInterval: 1.0 / 60)) { _ in
                let live = model.engine?.remotePlay.livePad ?? PadSnapshot.physical()
                HStack(alignment: .center, spacing: 14) {
                    DualSenseView(pad: pad, live: live, interactive: active, press: press) { right, x, y in
                        if right { pad.right = CGSize(width: x, height: y) } else { pad.left = CGSize(width: x, height: y) }
                        model.engine?.remotePlay.setVirtualStick(right: right, x: x, y: y)
                    }
                    GyroIndicator(motion: PadMotion.read())
                }
            }
            if !active {
                Text(model.metrics.controlsStatus.isEmpty ? "Start Remote Play, or a capture card with a paired PS5, to send input" : model.metrics.controlsStatus)
                    .font(V.small).foregroundStyle(V.text3)
            }
        }
    }

    /// Lets go of everything the on-screen controller holds. A press cut off
    /// mid-gesture (controls going inactive, view leaving) never gets its
    /// release from the gesture, so the button would stay held on the console.
    private func releaseAll() {
        for b in pad.held { model.engine?.remotePlay.setVirtual(b, pressed: false) }
        pad.held.removeAll()
        if pad.left != .zero { model.engine?.remotePlay.setVirtualStick(right: false, x: 0, y: 0) }
        if pad.right != .zero { model.engine?.remotePlay.setVirtualStick(right: true, x: 0, y: 0) }
        pad.left = .zero; pad.right = .zero
    }

    private func press(_ b: PadButton, _ down: Bool) {
        if down { pad.held.insert(b) } else { pad.held.remove(b) }
        model.engine?.remotePlay.setVirtual(b, pressed: down)
    }

}
