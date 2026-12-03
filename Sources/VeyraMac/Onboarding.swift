// SPDX-License-Identifier: GPL-3.0-only
// First-run setup assistant: gets a user from "just installed" to "playing"
// without visiting Settings or a terminal.
import AppKit
import SwiftUI
import VeyraCore
import VeyraEngine
import VeyraInput

final class OnboardingState: ObservableObject {
    enum Path { case none, remotePlay, capture }
    enum RPStep: Int { case find, signIn, pin, network }

    @Published var path: Path = .none
    @Published var rpStep: RPStep = .find
    @Published var host = ""
    @Published var consoleName = ""
    @Published var accountID = ""
    @Published var pin = ""
    @Published var busy = false
    @Published var message: String?
    @Published var showLogin = false
    @Published var paired: PairedConsole?
}

struct OnboardingView: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var st = OnboardingState()

    var body: some View {
        VStack(spacing: 0) {
            Group {
                switch st.path {
                case .none: welcome
                case .remotePlay: remotePlay
                case .capture: capture
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .padding(28)
            Rectangle().fill(V.line).frame(height: 1)
            HStack {
                if st.path != .none {
                    Button("Back") { back() }.buttonStyle(VButton(.secondary)).disabled(st.busy)
                }
                Spacer()
                Button("Skip setup") { model.finishOnboarding() }.buttonStyle(VButton(.ghost))
            }
            .padding(14)
        }
        .frame(width: 640, height: 520)
        .sheet(isPresented: $st.showLogin) {
            PSNLoginSheet { result in
                st.showLogin = false
                switch result {
                case .success(let id): st.accountID = id; st.message = nil; st.rpStep = .pin
                case .failure(let e): st.message = "Sign-in failed: \(e.localizedDescription)"
                case nil: break
                }
            }
        }
    }

    private func back() {
        st.message = nil
        if st.path == .remotePlay, st.rpStep != .find, st.paired == nil {
            st.rpStep = OnboardingState.RPStep(rawValue: st.rpStep.rawValue - 1) ?? .find
        } else { st.path = .none; st.rpStep = .find }
    }

    // MARK: welcome

    private var welcome: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("Welcome to Veyra").font(V.title(28))
            Text("Make your PS5 games play smoother: Veyra turns 30 fps gameplay into 60 fps by generating the frames in between, right on your Mac's GPU.")
                .foregroundStyle(.secondary)
            Text("What do you want to play?").font(V.label).foregroundStyle(V.text2).padding(.top, 6)
            choice("gamecontroller.fill", "PlayStation Remote Play", "Over your home network. No extra hardware. Easiest.") {
                st.path = .remotePlay; st.rpStep = .find; model.discoverConsoles()
            }
            choice("cable.connector", "HDMI capture card", "Cleanest picture and lowest delay. Needs a USB capture card (Elgato, AVerMedia…).") {
                st.path = .capture
                model.sourceKind = .captureCard
                Task { await model.refreshEndpoints() }
            }
            choice("film", "A video file", "Play a 30 fps recording at 60 fps. No console needed.") {
                model.finishOnboarding()
                model.pane = .dashboard
                model.openFile()
                if model.selectedEndpointID != FileVideoProvider.testPatternID, model.selectedEndpoint?.kind == .file { model.start() }
            }
            choice("sparkles.tv", "Just show me a demo", "Run a built-in moving scene to see frame generation work.") {
                model.finishOnboarding()
                model.startTestPattern()
            }
        }
    }

    private func choice(_ icon: String, _ title: String, _ detail: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 14) {
                Image(systemName: icon).font(.title2).frame(width: 36).foregroundStyle(V.accent)
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.headline)
                    Text(detail).font(.callout).foregroundStyle(.secondary)
                }
                Spacer()
                Image(systemName: "chevron.right").foregroundStyle(.tertiary)
            }
            .padding(14)
            .contentShape(Rectangle())
            .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
        }
        .buttonStyle(.plain)
    }

    // MARK: Remote Play

    private var stepHeader: some View {
        let titles = ["Find your PS5", "Sign in", "Link", "Optimize"]
        return HStack(spacing: 8) {
            ForEach(0..<titles.count, id: \.self) { i in
                HStack(spacing: 6) {
                    Image(systemName: i < st.rpStep.rawValue ? "checkmark.circle.fill" : (i == st.rpStep.rawValue ? "\(i + 1).circle.fill" : "\(i + 1).circle"))
                        .foregroundStyle(i <= st.rpStep.rawValue ? Color.accentColor : .secondary)
                    Text(titles[i]).font(.callout).foregroundStyle(i == st.rpStep.rawValue ? .primary : .secondary)
                }
                if i < titles.count - 1 { Rectangle().fill(.quaternary).frame(height: 1) }
            }
        }
        .padding(.bottom, 18)
    }

    @ViewBuilder private var remotePlay: some View {
        VStack(alignment: .leading, spacing: 14) {
            stepHeader
            if !RemotePlayProvider.backendAvailable {
                Label("This build has no Remote Play backend. Run scripts/build-chiaki.sh and rebuild.", systemImage: "exclamationmark.triangle")
            } else {
                switch st.rpStep {
                case .find: findStep
                case .signIn: signInStep
                case .pin: pinStep
                case .network: networkStep
                }
            }
            if let m = st.message { Text(m).font(.callout).foregroundStyle(.orange) }
        }
    }

    private var findStep: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Turn on your PS5 and make sure it's on the same network as this Mac. On the PS5, enable Settings › System › Remote Play › Enable Remote Play.")
                .foregroundStyle(.secondary)
            if model.consoles.isEmpty {
                HStack(spacing: 10) { ProgressView().controlSize(.small); Text("Looking for consoles…") }
                    .padding(.vertical, 6)
            }
            ForEach(model.consoles) { c in
                Button {
                    st.host = c.host; st.consoleName = c.name
                    if let p = model.paired.first(where: { $0.hostID == c.hostID }) { st.paired = p; st.rpStep = .network; model.checkNetwork(host: c.host) }
                    else { st.rpStep = .signIn }
                } label: {
                    HStack {
                        Image(systemName: "playstation.logo").font(.title3)
                        VStack(alignment: .leading) {
                            Text(c.name).font(.headline)
                            Text("\(c.host) · \(c.isAwake ? "on" : "rest mode")").font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Text(model.paired.contains { $0.hostID == c.hostID } ? "Already linked" : "Select").foregroundStyle(Color.accentColor)
                    }
                    .padding(12)
                    .background(.background.secondary, in: RoundedRectangle(cornerRadius: 10))
                }
                .buttonStyle(.plain)
            }
            HStack {
                Button("Search again") { model.discoverConsoles() }
                Spacer()
                TextField("Or type the PS5's IP address", text: $st.host).frame(width: 220)
                Button("Use") { st.consoleName = st.host; st.rpStep = .signIn }.disabled(st.host.isEmpty)
            }
        }
        .onAppear { if model.consoles.isEmpty { model.discoverConsoles() } }
    }

    private var signInStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Sign in with the PlayStation account you play with on \(st.consoleName). Veyra only reads your account number to link with the console. Your password goes to Sony, never to Veyra.")
                .foregroundStyle(.secondary)
            Button { st.showLogin = true } label: {
                Label("Sign in with PlayStation", systemImage: "person.crop.circle").frame(minWidth: 240).padding(.vertical, 4)
            }
            .buttonStyle(VButton(.primary))
            DisclosureGroup("I know my account ID") {
                HStack {
                    TextField("Account ID (base64 or number)", text: $st.accountID)
                    Button("Continue") { st.rpStep = .pin }.disabled(st.accountID.isEmpty)
                }
            }
            .font(.callout)
        }
    }

    private var pinStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("On your PS5, open **Settings › System › Remote Play › Link Device**. Type the 8-digit number it shows.")
            TextField("12345678", text: $st.pin)
                .font(.system(size: 34, weight: .semibold, design: .monospaced))
                .textFieldStyle(VField())
                .frame(width: 260)
                .onChange(of: st.pin) { _, v in
                    let digits = String(v.filter(\.isNumber).prefix(8))
                    if digits != v { st.pin = digits }
                }
            HStack {
                Button {
                    st.busy = true; st.message = nil
                    Task {
                        if let c = await model.pairNow(host: st.host, accountID: st.accountID, pin: st.pin) {
                            st.paired = c
                            st.rpStep = .network
                            model.checkNetwork(host: st.host)
                        } else {
                            st.message = (model.pairingStatus ?? "Linking failed.") + " The PIN changes every few minutes; get a fresh one if needed."
                        }
                        st.busy = false
                    }
                } label: { Text("Link").frame(minWidth: 120) }
                .buttonStyle(VButton(.primary))
                .disabled(st.pin.count != 8 || st.busy)
                if st.busy { ProgressView().controlSize(.small) }
            }
        }
    }

    private var networkStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Label("Linked with \(st.paired?.nickname ?? st.consoleName)", systemImage: "checkmark.seal.fill").font(.title3).foregroundStyle(.green)
            if let n = model.network {
                Label(n.summary, systemImage: n.link == .ethernet ? "cable.connector" : "wifi")
                Text("Veyra streams at 30 fps and generates 60, at \(n.recommendedBitrateKbps / 1000) Mbit/s for this connection. You can change this later in Remote Play settings.")
                    .font(.callout).foregroundStyle(.secondary)
                if n.link == .wifi && n.awdlActive && !model.awdlPaused {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Smoother Wi-Fi streaming").font(.headline)
                        Text("AirDrop and Handoff briefly borrow your Wi-Fi radio about once a second, which makes streamed video stutter. Veyra can pause them while it's open; they come back when you quit Veyra. macOS asks for your password once.")
                            .font(.callout).foregroundStyle(.secondary)
                        Button("Pause AirDrop & Handoff while Veyra is open") { model.optimizeWiFi() }
                    }
                    .padding(12)
                    .background(.background.secondary, in: RoundedRectangle(cornerRadius: 10))
                } else if model.awdlPaused {
                    Label("AirDrop & Handoff paused while Veyra is open", systemImage: "checkmark.circle").foregroundStyle(.green)
                }
            } else {
                HStack { ProgressView().controlSize(.small); Text("Checking your connection…") }
            }
            Spacer()
            Button {
                model.finishOnboarding()
                if let c = st.paired { model.startRemotePlay(c) }
            } label: { Label("Start playing", systemImage: "play.fill").frame(minWidth: 200).padding(.vertical, 4) }
            .buttonStyle(VButton(.primary))
        }
    }

    // MARK: capture card

    private var capture: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("HDMI capture card").font(.title2.weight(.semibold))
            VStack(alignment: .leading, spacing: 8) {
                check("PS5 → HDMI out → capture card → USB-C → this Mac")
                check("On the PS5: Settings › System › HDMI › **Enable HDCP: Off** (otherwise the picture is black)")
                check("On the PS5: Settings › Screen and Video › **HDR: Off**, resolution 1080p")
            }
            Text("Your capture card").font(.headline).padding(.top, 6)
            let cards = model.endpoints.filter { $0.kind == .captureCard }
            if cards.isEmpty {
                Text("No capture device found. Plug it in. It appears here automatically.").foregroundStyle(.secondary)
            }
            ForEach(cards) { e in
                Button {
                    model.selectedEndpointID = e.id
                    model.finishOnboarding()
                    model.start()
                } label: {
                    HStack {
                        Image(systemName: e.detail.contains("External") ? "cable.connector" : "camera")
                        VStack(alignment: .leading) { Text(e.name).font(.headline); Text(e.detail).font(.caption).foregroundStyle(.secondary) }
                        Spacer()
                        Text("Start").foregroundStyle(Color.accentColor)
                    }
                    .padding(12)
                    .background(.background.secondary, in: RoundedRectangle(cornerRadius: 10))
                }
                .buttonStyle(.plain)
            }
        }
    }

    private func check(_ s: LocalizedStringKey) -> some View {
        Label { Text(s) } icon: { Image(systemName: "checkmark.circle").foregroundStyle(Color.accentColor) }
    }
}
