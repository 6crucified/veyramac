// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import SwiftUI
import UniformTypeIdentifiers
import PixelCore
import PixelEngine
import PixelGPU
import PixelInput

enum Pane: String, CaseIterable, Identifiable {
    case dashboard = "Play", games = "Games", settings = "Settings", remotePlay = "Remote Play", keyboard = "Keyboard", test = "Benchmark", diagnostics = "Diagnostics"
    var id: String { rawValue }
    var icon: String {
        switch self {
        case .dashboard: return "play.rectangle"
        case .games: return "square.grid.2x2"
        case .settings: return "slider.horizontal.3"
        case .remotePlay: return "gamecontroller"
        case .keyboard: return "keyboard"
        case .test: return "speedometer"
        case .diagnostics: return "waveform.path.ecg"
        }
    }
}

extension SourceKind {
    var short: String {
        switch self {
        case .file: return "File"
        case .remotePlay: return "Remote Play"
        case .captureCard: return "Capture"
        }
    }
}

struct ContentView: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        HStack(spacing: 0) {
            Sidebar()
            Rectangle().fill(V.line).frame(width: 1)
            VStack(spacing: 0) {
                TopBar()
                Rectangle().fill(V.line).frame(height: 1)
                Group {
                    if let err = model.startupError {
                        VStack(spacing: 10) {
                            Image(systemName: "exclamationmark.triangle").font(.system(size: 28)).foregroundStyle(V.warn)
                            Text("Metal unavailable").font(V.title(18)).foregroundStyle(V.text)
                            Text(err).font(V.body).foregroundStyle(V.text2)
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        switch model.pane {
                        case .dashboard: DashboardView()
                        case .games: GamesView()
                        case .settings: SettingsView()
                        case .remotePlay: RemotePlayView()
                        case .keyboard: KeyboardView(input: model.keyboard)
                        case .test: PerformanceTestView().environmentObject(model.perfTest)
                        case .diagnostics: DiagnosticsView()
                        }
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .background(V.bg)
        .foregroundStyle(V.text)
        .tint(V.accent)
        .focusEffectDisabled()
        .preferredColorScheme(.dark)
        .ignoresSafeArea(.container, edges: .top)
        .onDrop(of: [.fileURL], isTargeted: nil) { providers in
            guard let p = providers.first else { return false }
            _ = p.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                Task { @MainActor in model.pane = .dashboard; model.play(file: url) }
            }
            return true
        }
        .alert("Pixel", isPresented: Binding(get: { model.alert != nil }, set: { if !$0 { model.alert = nil } })) {
            Button("OK", role: .cancel) {}
        } message: { Text(model.alert ?? "") }
        .sheet(isPresented: Binding(get: { model.loginPinRequest != nil }, set: { _ in })) { LoginPinSheet() }
        .sheet(isPresented: $model.showGamePicker) { GamePickerSheet().environmentObject(model) }
        .sheet(isPresented: $model.showPSNLink) {
            PSNLoginSheet(kind: .presence) { result in
                model.showPSNLink = false
                switch result {
                case .success: model.psnLinked = true; model.refreshInstalled(); model.refreshLibrary()
                case .failure(let e): model.alert = "PSN sign-in failed: \(e.localizedDescription)"
                case nil: break
                }
            }
        }
        .sheet(isPresented: $model.showOnboarding) {
            OnboardingView().environmentObject(model)
                .background(V.bg).preferredColorScheme(.dark).tint(V.accent)
        }
    }
}

// MARK: - sidebar

struct Sidebar: View {
    @EnvironmentObject var model: AppModel
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                RoundedRectangle(cornerRadius: 4, style: .continuous).fill(V.accent).frame(width: 14, height: 14)
                Text("pixel").font(.system(size: 17, weight: .semibold)).tracking(0.5)
            }
            .padding(.horizontal, 18)
            .padding(.top, 52)      // clears the window buttons
            .padding(.bottom, 26)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(TitleBarArea())

            VStack(spacing: 2) {
                ForEach(Pane.allCases) { p in NavItem(pane: p) }
            }
            .padding(.horizontal, 10)

            Spacer()

            SidebarSwitch(icon: "film.stack", title: "Frame generation", isOn: $model.frameGenEnabled,
                          help: "Off: no generated frames; the source's own frames only")
            SidebarSwitch(icon: "sparkles", title: "AI upscaling", isOn: $model.upscalingEnabled,
                          help: "Off: plain (bilinear) scaling instead of AI Super Resolution")
                .padding(.bottom, 10)

            HStack(spacing: 11) {
                Image(systemName: "pip").font(.system(size: 13, weight: .medium)).frame(width: 18).foregroundStyle(V.text3)
                Text("Source preview").font(.system(size: 13, weight: .medium)).foregroundStyle(V.text2)
                Spacer()
                Toggle("", isOn: $model.showSourcePreview).toggleStyle(VSwitch()).labelsHidden()
            }
            .padding(.horizontal, 20)
            .help("Small picture of the incoming video over the player")

            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Circle().fill(statusColor).frame(width: 7, height: 7)
                        .shadow(color: statusColor.opacity(0.7), radius: model.metrics.interpolating ? 4 : 0)
                    Text(model.isRunning ? (model.metrics.interpolating ? "Generating" : "Running") : "Idle")
                        .font(V.label).foregroundStyle(V.text2)
                }
                Text(model.metrics.status).font(V.small).foregroundStyle(V.text3).lineLimit(3)
            }
            .padding(18)
        }
        .frame(width: 210)
        .frame(maxHeight: .infinity)
        .background(V.rail)
    }

    var statusColor: Color {
        if model.metrics.interpolating { return V.accent }
        if model.isRunning { return V.warn }
        return V.text3
    }
}

/// Icon, title and switch in the sidebar's bottom block.
struct SidebarSwitch: View {
    let icon: String
    let title: String
    @Binding var isOn: Bool
    let help: String
    var body: some View {
        HStack(spacing: 11) {
            Image(systemName: icon).font(.system(size: 13, weight: .medium)).frame(width: 18)
                .foregroundStyle(isOn ? V.accent : V.text3)
            Text(title).font(.system(size: 13, weight: .medium)).foregroundStyle(V.text2)
                .lineLimit(1).minimumScaleFactor(0.8)
            Spacer()
            Toggle("", isOn: $isOn).toggleStyle(VSwitch()).labelsHidden()
        }
        .padding(.horizontal, 20)
        .padding(.bottom, 8)
        .help(help)
    }
}

struct NavItem: View {
    @EnvironmentObject var model: AppModel
    let pane: Pane
    @StateObject private var hover = HoverState()
    var body: some View {
        let on = model.pane == pane
        Button { model.pane = pane } label: {
            HStack(spacing: 11) {
                Image(systemName: pane.icon).font(.system(size: 13, weight: .medium)).frame(width: 18)
                    .foregroundStyle(on ? V.accent : V.text3)
                Text(pane.rawValue).font(.system(size: 13, weight: on ? .semibold : .medium))
                    .foregroundStyle(on ? V.text : (hover.on ? V.text : V.text2))
                Spacer()
            }
            .padding(.horizontal, 10).padding(.vertical, 8)
            .background(on ? V.surfaceHi : (hover.on ? V.surface : .clear),
                        in: RoundedRectangle(cornerRadius: V.radiusSmall, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hover.on = $0 }
    }
}

// MARK: - top bar (source + start)

struct TopBar: View {
    @EnvironmentObject var model: AppModel
    var body: some View {
        HStack(spacing: 10) {
            VSegmented(selection: Binding(get: { model.sourceKind }, set: { k in
                guard !model.isRunning else { return }
                model.sourceKind = k
                Task { await model.refreshEndpoints() }
            }), options: [(SourceKind.file, SourceKind.file.short),
                          (.remotePlay, SourceKind.remotePlay.short),
                          (.captureCard, SourceKind.captureCard.short)])
                .opacity(model.isRunning ? 0.5 : 1)

            VSelect(selection: Binding(get: { model.selectedEndpointID ?? "" }, set: { model.selectedEndpointID = $0 }),
                    options: model.endpoints.map { ($0.id, $0.name) }, width: 240,
                    placeholder: model.sourceKind == .file ? "Open a video…" : "No inputs found")
                .disabled(model.isRunning)
                .opacity(model.isRunning ? 0.5 : 1)

            if model.sourceKind == .file {
                Button { model.openFile() } label: { Image(systemName: "folder") }
                    .buttonStyle(VButton(.ghost, compact: true)).help("Open a video file (⌘O)")
                    .disabled(model.isRunning)
            }
            Button { Task { await model.refreshEndpoints() } } label: { Image(systemName: "arrow.clockwise") }
                .buttonStyle(VButton(.ghost, compact: true)).help("Refresh inputs")
                .disabled(model.isRunning)

            Spacer()

            if model.isRunning && model.metrics.controlsLinked {
                Button { model.engine?.remotePlay.pressPSButton() } label: { Image(systemName: "playstation.logo") }
                    .buttonStyle(VButton(.ghost, compact: true)).help("PS button")
            }
            Button {
                model.isRunning ? model.stop() : model.start()
            } label: {
                HStack(spacing: 7) {
                    Image(systemName: model.isRunning ? "stop.fill" : "play.fill").font(.system(size: 10))
                    Text(model.isRunning ? "Stop" : "Start")
                }
                .frame(minWidth: 64)
            }
            .buttonStyle(VButton(model.isRunning ? .secondary : .primary))
            .keyboardShortcut(.return, modifiers: .command)
            .disabled(model.isBusy || model.perfTest.isRunning)
        }
        .padding(.horizontal, 20)
        .frame(height: 56)
        .padding(.top, 6)
        .background(TitleBarArea())
    }
}

/// The window's title bar is hidden and our own views cover it, so AppKit never
/// sees a double-click there. This sits behind the top bar's controls and does
/// what a real title bar does: double-click follows System Settings › Desktop &
/// Dock › "Double-click a window's title bar to" (zoom by default), drag moves.
struct TitleBarArea: NSViewRepresentable {
    final class AreaView: NSView {
        override var mouseDownCanMoveWindow: Bool { true }
        override func mouseDown(with event: NSEvent) {
            guard let window else { return }
            if event.clickCount == 2 {
                switch UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick") {
                case "Minimize": window.performMiniaturize(nil)
                case "None": break
                default: window.performZoom(nil)
                }
            } else {
                window.performDrag(with: event)
            }
        }
    }
    func makeNSView(context: Context) -> AreaView { AreaView() }
    func updateNSView(_ nsView: AreaView, context: Context) {}
}

// MARK: - sheets

struct LoginPinSheet: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var form = FormText()
    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Console passcode").font(V.title(18))
            Text(model.loginPinRequest == true ? "That passcode was wrong. Try again." : "Your PS5 user has a login passcode.")
                .font(V.body).foregroundStyle(V.text2)
            SecureField("Passcode", text: $form.a).textFieldStyle(VField())
            HStack {
                Spacer()
                Button("Cancel") { model.answerLoginPin(nil) }.buttonStyle(VButton(.ghost))
                Button("Continue") { model.answerLoginPin(form.a) }.buttonStyle(VButton(.primary))
                    .keyboardShortcut(.defaultAction).disabled(form.a.isEmpty)
            }
        }
        .padding(24)
        .frame(width: 360)
        .background(V.bg)
        .preferredColorScheme(.dark)
    }
}

/// Local text state. (SwiftUI's @State is a compiler macro whose plugin ships
/// only with full Xcode; this keeps the app buildable with the Command Line Tools.)
final class FormText: ObservableObject {
    @Published var a = ""
    @Published var b = ""
    @Published var c = ""
}
