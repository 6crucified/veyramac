// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import SwiftUI
import PixelCore
import PixelEngine
import PixelGPU
import PixelInput

// MARK: - Video surfaces

struct VideoSurface: NSViewRepresentable {
    let engine: Engine
    let mode: PresentationView.Mode
    var vsync = true
    var justInTime = true
    func makeNSView(context: Context) -> PresentationView {
        let v = PresentationView(engine: engine, mode: mode)
        v.vsync = vsync
        v.justInTime = justInTime
        return v
    }
    func updateNSView(_ v: PresentationView, context: Context) {
        if v.vsync != vsync { v.vsync = vsync }
        if v.justInTime != justInTime { v.justInTime = justInTime }
    }
}

func fps(_ v: Double) -> String { v > 0 ? String(format: "%.1f", v) : "—" }
func ms(_ v: Double, _ d: Int = 1) -> String { v > 0 ? String(format: "%.\(d)f ms", v) : "—" }

extension EngineMetrics {
    var generatorLabel: String {
        switch generator {
        case .appleAI: return "Apple AI"
        case .metalFX: return "MetalFX"
        case .opticalFlow: return "Optical flow · \(quality.rawValue)"
        }
    }
}

/// Small stat tile (benchmark results).
struct Tile: View {
    let title: String, value: String, sub: String
    init(_ t: String, _ v: String, _ s: String) { title = t; value = v; sub = s }
    var body: some View {
        VCard(padding: 14) { VStat(label: title, value: value, sub: sub) }
    }
}

// MARK: - Dashboard (Play)

struct DashboardView: View {
    @EnvironmentObject var model: AppModel
    var m: EngineMetrics { model.metrics }
    var live: Bool { model.isRunning || model.isBusy }

    var body: some View {
        VStack(spacing: 14) {
            HStack(alignment: .top, spacing: 14) {
                VStack(spacing: 12) {
                    if live || model.manualGame != nil { NowPlayingBar() }
                    player
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                statsColumn
                    .frame(width: 176)
            }
            .frame(maxHeight: .infinity)
            HStack(alignment: .top, spacing: 14) {
                FPSMeter(history: model.fpsHistory, live: live)
                    .frame(minWidth: 220)
                VirtualController()
            }
            .fixedSize(horizontal: false, vertical: true)
        }
        .padding(18)
    }

    // player with overlays

    private var player: some View {
        ZStack {
            Color.black
            if live, let engine = model.engine {
                if let screen = model.outputScreenName {
                    VStack(spacing: 12) {
                        Image(systemName: "display").font(.system(size: 26, weight: .light)).foregroundStyle(V.text3)
                        Text("Playing on \(screen)").font(V.label).foregroundStyle(V.text2)
                        Button("Bring back") { model.closeOutputWindow() }.buttonStyle(VButton(.secondary, compact: true))
                    }
                } else {
                    VideoSurface(engine: engine, mode: .output, vsync: model.settings.vsync,
                                 justInTime: model.settings.justInTimeRendering)
                }
            } else {
                EmptyPlayer()
            }
        }
        .aspectRatio(16.0 / 9.0, contentMode: .fit)
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(V.line))
        .overlay(alignment: .topLeading) {
            if live {
                HStack(spacing: 6) {
                    VBadge(text: m.interpolating ? "\(Int(m.contentFPS.rounded())) → \(Int(m.outputFPS.rounded())) fps" : "\(fps(m.outputFPS)) fps",
                           tint: m.interpolating ? V.accent : V.text2, dot: true)
                    if m.interpolating { VBadge(text: m.generatorLabel) }
                }
                .padding(14)
            }
        }
        .overlay(alignment: .topTrailing) {
            if live && model.outputScreenName == nil {
                Button { model.openOutputWindow() } label: { Image(systemName: "arrow.up.left.and.arrow.down.right") }
                    .buttonStyle(VButton(.secondary, compact: true))
                    .help("Full screen on the output display (⌃⌘F)")
                    .padding(12)
            }
        }
        .overlay(alignment: .bottomTrailing) {
            if live, model.showSourcePreview, let engine = model.engine {
                VideoSurface(engine: engine, mode: .input)
                    .aspectRatio(16.0 / 9.0, contentMode: .fit)
                    .frame(width: 200)
                    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Color.white.opacity(0.15)))
                    .overlay(alignment: .topLeading) {
                        Text("SOURCE").font(V.caps).tracking(1).foregroundStyle(.white.opacity(0.7)).padding(6)
                    }
                    .shadow(color: .black.opacity(0.5), radius: 12, y: 4)
                    .padding(14)
            }
        }
    }

    private var statsColumn: some View {
        VStack(alignment: .leading, spacing: 0) {
            stat("Source", fps(m.contentFPS), "fps unique")
            stat("Output", fps(m.outputFPS), "\(Int(m.displayHz)) Hz display", tint: m.interpolating ? V.accent : V.text)
            stat("Generated", fps(m.generatedFPS), m.interpolating ? m.generatorLabel : "off")
            stat("Latency", ms(m.latencyMs, 0), "content → screen")
            stat("GPU", ms(m.synthGpuMs + m.motionGpuMs, 1), m.gpuUtilization.map { "\(Int($0)) % load" } ?? "per frame pair")
            stat("Resolution", m.format.map { "\($0.width)×\($0.height)" } ?? "—", m.upscaler.isEmpty ? "native" : m.upscaler, last: true)
            Spacer(minLength: 0)
            if live && m.sourceKind == .remotePlay { StreamHealth().padding(.horizontal, 14).padding(.vertical, 10) }
            if live && !m.metalFXStatus.isEmpty { VNote(text: m.metalFXStatus, tint: V.warn).padding(12) }
        }
        .frame(maxHeight: .infinity, alignment: .top)
        .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
        .opacity(live ? 1 : 0.55)
    }

    private func stat(_ l: String, _ v: String, _ sub: String, tint: Color = V.text, last: Bool = false) -> some View {
        VStack(spacing: 0) {
            VStat(label: l, value: v, sub: sub, tint: tint, compact: true).padding(.horizontal, 14).padding(.vertical, 7)
            if !last { Rectangle().fill(V.line).frame(height: 1).padding(.horizontal, 16) }
        }
    }
}

struct EmptyPlayer: View {
    @EnvironmentObject var model: AppModel
    var body: some View {
        VStack(spacing: 22) {
            VStack(spacing: 8) {
                Text("30 fps in. 60 fps out.").font(V.title(28)).foregroundStyle(V.text)
                Text("Drop a video here, or pick a source.").font(V.body).foregroundStyle(V.text2)
            }
            HStack(spacing: 10) {
                Button { model.openFile(); if model.sourceKind == .file, model.selectedEndpoint != nil,
                                              model.selectedEndpointID != FileVideoProvider.testPatternID { model.start() } } label: {
                    Label("Open video", systemImage: "film")
                }
                .buttonStyle(VButton(.primary))
                if let c = model.paired.first {
                    Button { model.startRemotePlay(c) } label: { Label(c.nickname, systemImage: "gamecontroller") }
                        .buttonStyle(VButton(.secondary))
                } else {
                    Button { model.showOnboarding = true } label: { Label("Connect PS5", systemImage: "gamecontroller") }
                        .buttonStyle(VButton(.secondary))
                }
                Button {
                    model.sourceKind = .captureCard
                    Task { await model.refreshEndpoints(); if model.selectedEndpoint != nil { model.start() } else { model.showOnboarding = true } }
                } label: { Label("Capture card", systemImage: "cable.connector") }
                .buttonStyle(VButton(.secondary))
                Button { model.startTestPattern() } label: { Text("Demo") }
                    .buttonStyle(VButton(.ghost))
            }
        }
        .padding(30)
    }
}

struct StreamHealth: View {
    @EnvironmentObject var model: AppModel
    var body: some View {
        let m = model.metrics
        VStack(alignment: .leading, spacing: 8) {
            if let n = model.network {
                Label(n.link == .ethernet ? "Ethernet" : "Wi-Fi", systemImage: n.link == .ethernet ? "cable.connector" : "wifi")
                    .foregroundStyle(V.text2)
            }
            if let rtt = m.source.networkRttMs { Text(String(format: "%.0f ms ping", rtt)).foregroundStyle(V.text3) }
            if m.source.streamDamage > 0 {
                Label("\(m.source.streamDamage) damaged frames hidden", systemImage: "exclamationmark.triangle").foregroundStyle(V.warn)
            } else {
                Label("Clean stream", systemImage: "checkmark").foregroundStyle(V.accent)
            }
            if let n = model.network, n.link == .wifi, n.awdlActive, !model.awdlPaused {
                Button("Fix Wi-Fi stutter") { model.optimizeWiFi() }
                    .buttonStyle(VButton(.secondary, compact: true))
                    .help("Pause AirDrop & Handoff while Pixel is open (one password prompt; restored when you quit)")
            }
        }
        .font(V.small)
        .onAppear { if let h = model.consoleHost { model.checkNetwork(host: h) } }
    }
}

// MARK: - Settings

struct SettingsView: View {
    @EnvironmentObject var model: AppModel
    private var s: Binding<EngineSettings> { $model.settings }

    var body: some View {
        VPage(title: "Settings") {
            if let g = model.nowPlaying, let p = g.profile {
                VCard(padding: 14) {
                    HStack(spacing: 10) {
                        EnhancedTag()
                        Text("\(p.fullName) profile is active: it sets generator, quality, latency and repeat removal while the game is on screen. Your choices below come back afterwards.")
                            .font(V.small).foregroundStyle(V.text2).fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            if model.sourceKind == .captureCard { captureSection }
            generationSection
            displaySection
        }
    }

    private var captureSection: some View {
        VSection(title: "Capture card") {
            VRow(title: "Resolution") {
                VSelect(selection: Binding(get: { model.settings.captureRequest.height }, set: { h in
                    model.settings.captureRequest.height = h
                    model.settings.captureRequest.width = h == 2160 ? 3840 : h == 1440 ? 2560 : h == 720 ? 1280 : 1920
                }), options: [(720, "1280×720"), (1080, "1920×1080"), (1440, "2560×1440"), (2160, "3840×2160")])
            }
            VRow(title: "Max frame rate",
                 note: "PS5: turn off Settings › System › HDMI › Enable HDCP, or the card gets no picture.", last: true) {
                VSegmented(selection: s.captureRequest.maxFrameRate, options: [(30.0, "30"), (60.0, "60"), (120.0, "120")])
            }
        }
    }

    private var generationSection: some View {
        VSection(title: "Frame generation") {
            VRow(title: "Mode", note: "Auto generates when the display is at least 1.45× the source rate.") {
                VSegmented(selection: s.frameGeneration, options: [(.auto, "Auto"), (.on, "Always"), (.off, "Off")])
            }
            VRow(title: "Generator", note: generatorNote) {
                VSelect(selection: s.generator,
                        options: [(.opticalFlow, "Optical flow"), (.metalFX, "MetalFX"), (.appleAI, "Apple AI")],
                        disabled: Set([PerformanceTest.metalFXAvailable ? nil : FrameGenerator.metalFX,
                                       PerformanceTest.appleAIAvailable ? nil : FrameGenerator.appleAI].compactMap { $0 }),
                        width: 150)
            }
            if model.settings.generator != .appleAI {
                VRow(title: "Quality", note: model.settings.generator == .metalFX ? "Quality of the motion MetalFX is guided by." : nil) {
                    VSegmented(selection: s.quality, options: QualityMode.allCases.map { ($0, $0.rawValue) })
                }
            }
            VRow(title: "Output frame rate", note: fpsMismatch, noteColor: V.warn) {
                VSelect(selection: s.targetOutputFPS,
                        options: [(0.0, "Match display")] + [30.0, 40, 45, 50, 60, 90, 120].map { ($0, "\(Int($0)) fps") }, width: 150)
            }
            VRow(title: "Latency", note: "Lower waits less for late pictures; it backs off by itself if they keep arriving late.") {
                VSegmented(selection: s.latencyMode, options: [(.lowest, "Lowest"), (.balanced, "Balanced"), (.smoothest, "Smoothest")])
            }
            VToggleRow(title: "Remove repeated pictures", note: "For 30 fps games inside a 60 Hz signal.", isOn: s.removeRepeats)
            VToggleRow(title: "Lower quality when hot", isOn: s.thermalAdaptation)
            VToggleRow(title: "Mark generated frames", note: "Magenta border, for comparing generators.", isOn: s.markGeneratedFrames, last: true)
        }
    }

    private var generatorNote: String {
        switch model.settings.generator {
        case .opticalFlow: return "Pixel's DIS optical flow with occlusion-aware splatting, on the GPU."
        case .metalFX:
            return PerformanceTest.metalFXAvailable
                ? "Apple MetalFX, guided by Pixel's motion. Midpoints only (30 → 60); flow covers cuts and warm-up."
                : "Needs macOS 26 and a supported GPU."
        case .appleAI:
            return PerformanceTest.appleAIAvailable
                ? "Apple's ML interpolator on the Neural Engine. About 16 ms more lag."
                : "Needs macOS 26 on Apple silicon."
        }
    }

    private var fpsMismatch: String? {
        let t = model.settings.targetOutputFPS, e = model.metrics.effectiveOutputFPS
        guard t > 0, e > 0, abs(e - t) > 0.5 else { return nil }
        return "This \(Int(model.metrics.displayHz)) Hz display shows \(Int(e.rounded())) fps evenly."
    }

    private var displaySection: some View {
        VSection(title: "Display") {
            VRow(title: "Upscaling", note: model.settings.upscaling == .ai
                 ? "Neural Engine super resolution when the screen is bigger than the picture. Adds ~33 ms lag."
                 : "Bilinear. Lowest lag.") {
                VSegmented(selection: s.upscaling, options: PerformanceTest.aiUpscalingAvailable
                           ? [(.ai, "AI"), (.standard, "Standard")] : [(.standard, "Standard")])
            }
            VToggleRow(title: "VSync", note: "Off tears the picture.", isOn: s.vsync)
            VToggleRow(title: "Just-in-time rendering", note: "Up to one refresh less lag.", isOn: s.justInTimeRendering)
            VRow(title: "Output display") {
                HStack(spacing: 8) {
                    VSelect(selection: $model.selectedScreen,
                            options: model.screens.enumerated().map { ($0.offset, $0.element.localizedName) }, width: 170)
                    if model.outputScreenName != nil {
                        Button("Close") { model.closeOutputWindow() }.buttonStyle(VButton(.secondary, compact: true))
                    } else {
                        Button("Full screen") { model.openOutputWindow() }.buttonStyle(VButton(.secondary, compact: true))
                    }
                }
            }
            VRow(title: "HDR", note: "\(model.displayEDR). Processing is SDR (Rec. 709): set the PS5 to HDR Off.", last: true) { EmptyView() }
        }
    }
}

// MARK: - Remote Play

struct RemotePlayView: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var form = FormText()   // a: host, b: account id, c: PIN
    @StateObject private var login = FormText()  // a: "open" while the sheet shows

    private var pairMissing: [String] {
        var m: [String] = []
        if !RemotePlayProvider.backendAvailable { m.append("Remote Play backend (scripts/build-chiaki.sh)") }
        if form.a.trimmingCharacters(in: .whitespaces).isEmpty { m.append("console IP") }
        if form.b.trimmingCharacters(in: .whitespaces).isEmpty { m.append("account ID") }
        if form.c.filter(\.isNumber).count != 8 { m.append("8-digit PIN") }
        return m
    }

    var body: some View {
        VPage(title: "Remote Play",
              subtitle: RemotePlayProvider.backendAvailable ? "Sony's own Link Device pairing, via \(RemotePlayProvider.backendVersion)."
                                                            : "Backend not built. Run scripts/build-chiaki.sh.") {
            VSection(title: "On this network",
                     trailing: AnyView(Button("Search") { model.discoverConsoles() }.buttonStyle(VButton(.ghost, compact: true)))) {
                if model.consoles.isEmpty {
                    VRow(title: "No consoles found yet", last: true) { EmptyView() }
                }
                ForEach(Array(model.consoles.enumerated()), id: \.element.id) { i, c in
                    VRow(title: c.name,
                         note: "\(c.host) · \(c.hostType) · \(c.isAwake ? "ready" : "standby") · \(String(format: "%.0f ms", c.rttMs))"
                            + (c.runningAppName.map { " · playing \($0)" } ?? ""),
                         last: i == model.consoles.count - 1) {
                        Button("Use") { form.a = c.host }.buttonStyle(VButton(.secondary, compact: true))
                    }
                }
            }

            VSection(title: "Pair a PS5") {
                VStack(alignment: .leading, spacing: 10) {
                    TextField("Console IP address", text: $form.a).textFieldStyle(VField())
                    HStack(spacing: 8) {
                        TextField("PSN account ID", text: $form.b).textFieldStyle(VField())
                        Button("Sign in…") { login.a = "open" }.buttonStyle(VButton(.secondary))
                    }
                    SecureField("8-digit PIN  (PS5 › Settings › System › Remote Play › Link Device)", text: $form.c)
                        .textFieldStyle(VField())
                    HStack(spacing: 12) {
                        Button("Pair") { model.pair(host: form.a, accountID: form.b, pin: form.c) }
                            .buttonStyle(VButton(.primary)).disabled(!pairMissing.isEmpty)
                        if let s = model.pairingStatus { VNote(text: s, tint: V.text2) }
                        else if !pairMissing.isEmpty { VNote(text: "Needs " + pairMissing.joined(separator: ", ")) }
                    }
                }
                .padding(16)
            }

            VSection(title: "Paired") {
                if model.paired.isEmpty { VRow(title: "None yet", last: true) { EmptyView() } }
                ForEach(Array(model.paired.enumerated()), id: \.element.id) { i, c in
                    VRow(title: c.nickname, note: c.lastHost, last: i == model.paired.count - 1) {
                        HStack(spacing: 8) {
                            Button("Play") { model.pane = .dashboard; model.startRemotePlay(c) }.buttonStyle(VButton(.primary, compact: true))
                            Button("Remove") { model.unpair(c) }.buttonStyle(VButton(.danger, compact: true))
                        }
                    }
                }
            }

            VSection(title: "Game detection") {
                VRow(title: model.psnLinked ? "PSN linked" : "PSN not linked",
                     note: "A PS5 doesn't say which game is running, so Pixel reads your PSN status (what friends see) while you stream or capture. Enhanced games then get their profile automatically.",
                     last: true) {
                    if model.psnLinked {
                        Button("Unlink") { model.unlinkPSN() }.buttonStyle(VButton(.danger, compact: true))
                    } else {
                        Button("Sign in…") { model.showPSNLink = true }.buttonStyle(VButton(.primary, compact: true))
                    }
                }
            }

            VSection(title: "Stream") {
                VRow(title: "Resolution") {
                    VSegmented(selection: $model.settings.remotePlay.resolution, options: [(.p720, "720p"), (.p1080, "1080p")])
                }
                VRow(title: "Frame rate", note: "30 recommended: Pixel generates 60.") {
                    VSegmented(selection: $model.settings.remotePlay.fps, options: [(30, "30"), (60, "60")])
                }
                VRow(title: "Codec") {
                    VSegmented(selection: $model.settings.remotePlay.codec, options: VideoCodec.allCases.map { ($0, $0.rawValue) })
                }
                VRow(title: "Bitrate") {
                    VSelect(selection: $model.settings.remotePlay.bitrateKbps,
                            options: [(0, "Automatic")] + [10000, 15000, 20000, 25000, 30000, 40000].map { ($0, "\($0 / 1000) Mbit/s") }, width: 140)
                }
                VToggleRow(title: "Pause AirDrop & Handoff on Wi-Fi", note: "Smoother stream; restored when Pixel quits.", isOn: $model.autoOptimizeWiFi)
                VToggleRow(title: "Play audio", isOn: $model.settings.remotePlay.playAudio)
                VToggleRow(title: "Forward game controller", note: "DualSense, Xbox, MFi.", isOn: $model.settings.remotePlay.forwardGamepad)
                VToggleRow(title: "Controls with a capture card",
                           note: "When you play from a capture card, Pixel also links to your paired PS5 over Remote Play for controls only: keyboard & mouse, the on-screen controller and haptics. Picture and sound stay on the capture card.",
                           isOn: $model.settings.remotePlay.captureControls)
                VToggleRow(title: "Haptics & adaptive triggers",
                           note: "Plays the console's vibration and trigger effects on your controller. DualSense over USB gets full HD haptics; Bluetooth and other controllers get rumble. Applies from the next session.",
                           isOn: $model.settings.remotePlay.controllerFeedback, last: true)
            }
        }
        .sheet(isPresented: Binding(get: { login.a == "open" }, set: { if !$0 { login.a = "" } })) {
            PSNLoginSheet { result in
                login.a = ""
                switch result {
                case .success(let id): form.b = id; model.pairingStatus = "Account ID filled in. Enter the PIN from the PS5 and press Pair."
                case .failure(let e): model.pairingStatus = "Sign-in failed: \(e.localizedDescription)"
                case nil: break
                }
            }
        }
        .onAppear {
            model.discoverConsoles()
            if let h = model.pendingPairHost { form.a = h; model.pendingPairHost = nil }
        }
        .onChange(of: model.pendingPairHost) { _, h in
            if let h { form.a = h; model.pendingPairHost = nil }
        }
    }
}

// MARK: - Diagnostics

struct DiagnosticsView: View {
    @EnvironmentObject var model: AppModel
    var m: EngineMetrics { model.metrics }

    var body: some View {
        VPage(title: "Diagnostics") {
            group("Pipeline", [
                ("Source", m.sourceKind?.rawValue ?? "—"),
                ("State", m.providerState.label),
                ("Format", m.format?.description ?? "—"),
                ("Transport / source / output fps", "\(fps(m.transportFPS)) / \(fps(m.contentFPS)) / \(fps(m.outputFPS))"),
                ("Shown real / generated", "\(m.realPresented) / \(m.generatedPresented)"),
                ("Generator", m.generatorLabel + (m.generator == .metalFX ? " · \(m.metalFXGenerated) made" : "")),
                ("Upscaling", m.upscaler.isEmpty ? "—" : m.upscaler + (m.upscaleMs > 0 ? String(format: " · %.1f ms", m.upscaleMs) : "")),
            ])
            group("Latency", [
                ("Capture / network / decode", ms(m.transportMs)),
                ("Arrival → motion ready", ms(m.processingMs)),
                ("Motion GPU", ms(m.motionGpuMs, 2)),
                ("Synthesis GPU", ms(m.synthGpuMs, 2)),
                ("Content → display", ms(m.latencyMs)),
            ])
            group("Drops", [
                ("Repeats removed (HUD-only)", "\(m.repeatsRemoved) (\(m.hudOnlyRepeats))"),
                ("Dropped by source", "\(m.source.framesDroppedBySource)"),
                ("Dropped by engine", "\(m.engineDrops)"),
                ("Late", "\(m.lateFrames)"),
                ("Scene cuts / gaps", "\(m.discontinuities)"),
            ])
            if m.sourceKind == .remotePlay {
                group("Network", [
                    ("Round trip", m.source.networkRttMs.map { String(format: "%.1f ms", $0) } ?? "—"),
                    ("Packet loss", m.source.packetLossPercent.map { String(format: "%.2f %%", $0) } ?? "—"),
                    ("Jitter (p95–p5)", m.source.jitterMs.map { String(format: "%.1f ms", $0) } ?? "—"),
                    ("Bitrate", m.source.bitrateMbps.map { String(format: "%.1f Mbit/s", $0) } ?? "—"),
                    ("Decode", m.source.decodeLatencyMs.map { String(format: "%.2f ms", $0) } ?? "—"),
                    ("Codec", m.source.codec ?? "—"),
                ])
            }
            VSection(title: "Controller feedback") {
                let f = m.feedback
                VKeyValue(key: "DualSense mode (console sends triggers & haptics)", value: f.dualSenseMode ? "on" : "off")
                VKeyValue(key: "DualSense connected to this Mac", value: "\(f.dualSenses)")
                VKeyValue(key: "Rumble events / trigger effects / haptic packets", value: "\(f.rumbleEvents) / \(f.triggerEvents) / \(f.hapticsPackets)")
                VKeyValue(key: "Last trigger effect", value: f.lastTriggers.isEmpty ? "—" : f.lastTriggers)
                VKeyValue(key: "Console intensity (haptics / triggers)", value: "\(intensity(f.hapticIntensity)) / \(intensity(f.triggerIntensity))")
                VKeyValue(key: "Haptics route", value: f.hdRoute ? "USB audio (HD haptics)" : (f.motorControllers > 0 ? "Rumble motors (\(f.motorControllers) controller)" : "—"))
                VRow(title: "Test on this Mac", note: "Short rumble, then trigger resistance (L2) and vibration (R2) for 4 s. No console involved.", last: true) {
                    Button("Test vibration") { ControllerFeedback.test() }.buttonStyle(VButton(.secondary, compact: true))
                }
            }
            group("System", [
                ("Memory", String(format: "%.0f MB", m.memoryMB)),
                ("GPU load", m.gpuUtilization.map { "\(Int($0)) %" } ?? "n/a"),
                ("Thermal", m.thermal),
                ("Effective quality", m.quality.rawValue),
            ])
            VSection(title: "Errors") {
                let errs = m.errors + m.source.errors
                if errs.isEmpty { VRow(title: "None", last: true) { EmptyView() } }
                ForEach(Array(errs.enumerated().reversed()), id: \.offset) { i, e in
                    Text(e).font(.system(size: 11.5, design: .monospaced)).foregroundStyle(V.text2)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16).padding(.vertical, 8)
                }
            }
        }
    }

    private func intensity(_ v: UInt8) -> String {
        switch v { case 0: return "off"; case 2: return "medium"; case 3: return "weak"; default: return "strong" }
    }

    private func group(_ title: String, _ rows: [(String, String)]) -> some View {
        VSection(title: title) {
            ForEach(Array(rows.enumerated()), id: \.offset) { i, r in
                VKeyValue(key: r.0, value: r.1, last: i == rows.count - 1)
            }
        }
    }
}
