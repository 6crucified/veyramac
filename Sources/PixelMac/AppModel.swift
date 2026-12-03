// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import Combine
import Foundation
import SwiftUI
import PixelCore
import PixelEngine
import PixelGPU
import PixelInput

@MainActor
final class AppModel: ObservableObject {
    let engine: Engine?
    let startupError: String?
    let perfTest = PerformanceTestModel()
    private var perfTestObserver: AnyCancellable?

    @Published var settings: EngineSettings {
        didSet {
            if oldValue.frameGeneration == .off && settings.frameGeneration != .off && frameGenEnabled { warnIfSourceAlreadyFast() }
            persist()
            pushSettings()
            if let v = outputWindow?.contentView as? PresentationView {
                v.vsync = settings.vsync
                v.justInTime = settings.justInTimeRendering
            }
        }
    }
    @Published var metrics = EngineMetrics() {
        didSet { detectGame(); updateKeyboardActive(); if isRunning { fpsHistory.add(metrics) } }
    }
    /// Frame-rate graph on the Play pane.
    let fpsHistory = FPSHistory()
    /// Keyboard/mouse -> controller mapping (Keyboard pane).
    let keyboard = KeyboardInput()
    /// Game on screen (nil = unknown). Its profile, if any, is applied on top of `settings`.
    @Published private(set) var nowPlaying: DetectedGame?
    /// Picked by the user (capture cards, or to override detection).
    @Published var manualGame: DetectedGame? { didSet { detectGame() } }
    @Published var catalog: [GameEntry] = []
    @Published var catalogStatus = ""
    @Published var catalogLoading = false
    @Published var showGamePicker = false
    /// PSN presence linked (game detection for Remote Play and capture cards).
    @Published var psnLinked = PSNPresence.isLinked
    @Published var showPSNLink = false
    private var presenceGame: PresenceGame?
    /// The account's PS5 consoles (PSN), with what is installed on each.
    @Published var cloudConsoles: [CloudConsole] = []
    @Published var launchingGame: String?
    @Published var cloudError: String?
    /// The account's own games (purchases + play history), for the Games tab.
    @Published var library: [OwnedGame] = []
    @Published var libraryLoaded = false
    @Published var libraryError: String?
    private var libraryLoading = false
    /// Enhanced game whose page is open in the Games tab.
    @Published var openGame: GameProfile?
    @Published var sourceKind: SourceKind = .captureCard
    @Published var endpoints: [InputEndpoint] = []
    @Published var selectedEndpointID: String?
    @Published var isRunning = false {
        didSet { updateKeyboardActive(); if isRunning && !oldValue { fpsHistory.reset() } }
    }
    @Published var isBusy = false
    @Published var alert: String?
    @Published var consoles: [DiscoveredConsole] = []
    @Published var paired: [PairedConsole] = []
    @Published var pairingStatus: String?
    @Published var loginPinRequest: Bool? = nil          // non-nil while the console asks; value = previous attempt incorrect
    @Published var outputScreenName: String?             // set while the output window is open
    @Published var selectedScreen: Int = 0
    @Published var pane: Pane = .dashboard
    @Published var pendingPairHost: String?
    @Published var showOnboarding = !UserDefaults.standard.bool(forKey: "onboarded")
    @Published var network: NetworkReport?
    @Published var awdlPaused = false
    /// Sidebar switches. Off overrides the user's settings and game profiles
    /// (which are kept for when the switch goes back on).
    @Published var frameGenEnabled = AppModel.storedSwitch("frameGenEnabled") {
        didSet {
            UserDefaults.standard.set(frameGenEnabled, forKey: "frameGenEnabled")
            pushSettings()
            if frameGenEnabled && !oldValue { warnIfSourceAlreadyFast() }
        }
    }
    @Published var upscalingEnabled = AppModel.storedSwitch("upscalingEnabled") {
        didSet { UserDefaults.standard.set(upscalingEnabled, forKey: "upscalingEnabled"); pushSettings() }
    }

    /// Reads a sidebar switch; the single "enhancements" switch of the previous
    /// build seeds both.
    private static func storedSwitch(_ key: String) -> Bool {
        let d = UserDefaults.standard
        return d.object(forKey: key) as? Bool ?? d.object(forKey: "enhancementsEnabled") as? Bool ?? true
    }

    /// Frame generation only adds pictures when the source is slower than the
    /// display. Switching it on over a 60 fps game on a 60 Hz screen does
    /// nothing visible, so say so instead of leaving the user wondering.
    private func warnIfSourceAlreadyFast() {
        guard isRunning else { return }
        let fps = metrics.contentFPS, hz = metrics.displayHz
        guard fps > 0, hz > 0, fps >= hz * 0.9 else { return }
        let game = nowPlaying?.name ?? "The source"
        alert = """
        \(game) is already running at \(Int(fps.rounded())) fps, the full refresh rate of your \(Int(hz.rounded())) Hz display, so there are no gaps for frame generation to fill. Pixel keeps showing the real frames untouched (no added latency).

        Frame generation stays armed: it starts by itself if the game drops to 30 fps (many games do in their quality mode), or on a 120 Hz display. To use it now, pick the game's 30 fps / quality mode.
        """
    }

    /// Small picture of the incoming (non-generated) video over the player.
    @Published var showSourcePreview = UserDefaults.standard.object(forKey: "showSourcePreview") as? Bool ?? true {
        didSet { UserDefaults.standard.set(showSourcePreview, forKey: "showSourcePreview") }
    }
    /// Remember the user's choice: pause AirDrop/Handoff automatically on Wi-Fi.
    @Published var autoOptimizeWiFi = UserDefaults.standard.bool(forKey: "autoOptimizeWiFi") {
        didSet { UserDefaults.standard.set(autoOptimizeWiFi, forKey: "autoOptimizeWiFi") }
    }

    private var openedFiles: [InputEndpoint] = []
    private var loginPinContinuation: CheckedContinuation<String?, Never>?
    private var outputWindow: NSWindow?
    private var deviceObservers: [NSObjectProtocol] = []

    init() {
        let saved = UserDefaults.standard.data(forKey: "settings").flatMap { try? JSONDecoder().decode(EngineSettings.self, from: $0) }
        settings = (saved?.version == EngineSettings().version ? saved : nil) ?? EngineSettings()
        do {
            let e = try Engine()
            engine = e
            startupError = nil
            e.update(settings: settings)
            keyboard.engine = e
            e.onMetrics = { [weak self] m in Task { @MainActor in self?.metrics = m } }
            e.remotePlay.loginPinHandler = { [weak self] incorrect in
                await withCheckedContinuation { cont in
                    Task { @MainActor in
                        self?.loginPinContinuation = cont
                        self?.loginPinRequest = incorrect
                    }
                }
            }
        } catch {
            engine = nil
            startupError = error.localizedDescription
        }
        let nc = NotificationCenter.default
        for name in [Notification.Name.AVCaptureDeviceWasConnected, .AVCaptureDeviceWasDisconnected] {
            deviceObservers.append(nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor in if self?.sourceKind == .captureCard { await self?.refreshEndpoints() } }
            })
        }
        Task {
            await refreshEndpoints()
            // Diagnostics: PIXEL_AUTOSTART=remoteplay starts the first paired console on
            // launch; PIXEL_AUTOSTART=pattern starts the synthetic test pattern.
            switch ProcessInfo.processInfo.environment["PIXEL_AUTOSTART"] {
            case "remoteplay":
                sourceKind = .remotePlay
                await refreshEndpoints()
                start()
            case "pattern":
                startTestPattern()
            default: break
            }
            // PIXEL_AUTOPLAY=<seconds>: free-roam autopilot once a Remote Play stream shows pictures.
            if let secs = ProcessInfo.processInfo.environment["PIXEL_AUTOPLAY"].flatMap(Double.init) {
                while !(isRunning && metrics.sourceKind == .remotePlay && metrics.contentFPS > 20) {
                    try? await Task.sleep(nanoseconds: 500_000_000)
                }
                try? await Task.sleep(nanoseconds: 3_000_000_000)
                runAutopilot(seconds: secs)
            }
        }
        paired = RemotePlayKeychain.all()
        URLCache.shared = URLCache(memoryCapacity: 64 << 20, diskCapacity: 512 << 20)   // Store artwork
        GameCatalog.shared.pin(SupportedGames.storeEntries)
        startPresencePolling()
        // Refresh the toolbar (Start is disabled while the test runs) only when running flips.
        perfTestObserver = perfTest.$phase.map { if case .running = $0 { return true } else { return false } }
            .removeDuplicates().sink { [weak self] _ in self?.objectWillChange.send() }
    }

    private func updateKeyboardActive() {
        let on = isRunning && metrics.controlsLinked
        if keyboard.active != on { keyboard.active = on }
    }

    /// Sends the user's settings, with the detected game's profile on top, to the engine.
    private func pushSettings() {
        engine?.update(settings: effectiveSettings)
    }

    /// The settings the engine actually runs with.
    var effectiveSettings: EngineSettings {
        var s = settings.enhanced(for: nowPlaying?.profile)
        if !frameGenEnabled { s.frameGeneration = .off }      // sidebar switches win over settings and profiles
        if !upscalingEnabled { s.upscaling = .standard }
        return s
    }

    // MARK: games

    private var fileDetection: (path: String, game: DetectedGame?)?

    private func detectGame() {
        var g: DetectedGame?
        if let m = manualGame {
            g = m
        } else if isRunning || isBusy {
            switch metrics.sourceKind {
            case .remotePlay, .captureCard:
                // PS4 consoles name the game in discovery; PS5 consoles and capture cards need PSN presence.
                g = DetectedGame.fromConsole(titleID: metrics.source.runningAppTitleID, name: metrics.source.runningAppName)
                    ?? presenceGame.flatMap(DetectedGame.fromPresence)
            case .file:
                if let id = selectedEndpointID, id != FileVideoProvider.testPatternID {
                    if fileDetection?.path != id { fileDetection = (id, DetectedGame.fromFile(id)) }
                    g = fileDetection?.game
                }
            default: break
            }
        }
        guard g != nowPlaying else { return }
        let profileChanged = g?.profile != nowPlaying?.profile
        nowPlaying = g
        if profileChanged { pushSettings() }
    }

    /// Every 5 s while a console stream or capture runs: what the linked PSN account is playing.
    private func startPresencePolling() {
        Task { @MainActor in
            while true {
                if psnLinked, isRunning, metrics.sourceKind != .file {
                    do {
                        let p = try await PSNPresence.currentGame()
                        if p != presenceGame { presenceGame = p; detectGame() }
                    } catch {
                        if !PSNPresence.isLinked { psnLinked = false; presenceGame = nil; detectGame() }
                    }
                } else if presenceGame != nil && !isRunning {
                    presenceGame = nil
                }
                try? await Task.sleep(nanoseconds: 5_000_000_000)
            }
        }
    }

    /// Reloads consoles and installed games from PSN (Games page, after linking).
    func refreshInstalled() {
        guard psnLinked else { return }
        cloudError = nil
        Task {
            do {
                cloudConsoles = try await PSNCloud.consoles()
                FileHandle.standardError.write("psn: \(cloudConsoles.count) console(s), \(cloudConsoles.map(\.installed.count).reduce(0, +)) installed games\n".data(using: .utf8)!)
            } catch {
                cloudError = error.localizedDescription
                FileHandle.standardError.write("psn: console list failed: \(error.localizedDescription)\n".data(using: .utf8)!)
                if !PSNPresence.isLinked { psnLinked = false }
            }
        }
    }

    /// Reloads the account's games from PSN (Games tab).
    func refreshLibrary() {
        guard psnLinked, !libraryLoading else { return }
        libraryLoading = true
        libraryError = nil
        Task {
            do {
                library = try await PSNLibrary.games()
                FileHandle.standardError.write("psn: library \(library.count) games\n".data(using: .utf8)!)
            } catch {
                libraryError = error.localizedDescription
                FileHandle.standardError.write("psn: library failed: \(error.localizedDescription)\n".data(using: .utf8)!)
                if !PSNPresence.isLinked { psnLinked = false }
            }
            libraryLoaded = true
            libraryLoading = false
        }
    }

    /// The owned game an Enhanced profile matches (title ID, then name: other regions use other IDs).
    func owned(_ p: GameProfile) -> OwnedGame? {
        library.first { p.titleIDs.contains($0.titleID) } ?? library.first { SupportedGames.profile(name: $0.name) == p }
    }

    /// The console and installed copy of a Store game, if any (title ID first, then name:
    /// a European console has other IDs than the US Store).
    func installed(_ e: GameEntry) -> (CloudConsole, InstalledTitle)? {
        let n = GameNames.normalize(e.name)
        for c in cloudConsoles {
            if let id = e.titleID, let t = c.installed.first(where: { $0.baseID == id }) { return (c, t) }
            if let t = c.installed.first(where: { GameNames.normalize($0.name) == n }) { return (c, t) }
        }
        return nil
    }

    /// Starts the game on the PS5 through PSN (wakes it from rest mode), then opens Remote Play.
    func launchOnPS5(_ e: GameEntry) {
        guard let (console, title) = installed(e) else { alert = "\(e.name) is not installed on your PS5."; return }
        launchingGame = e.name
        Task {
            do {
                try await PSNCloud.launch(titleID: title.titleID, on: console.duid)
                pane = .dashboard
                if !isRunning, let c = paired.first {
                    // The console wakes and loads the game; Remote Play waits for it to answer.
                    try? await Task.sleep(nanoseconds: 4_000_000_000)
                    startRemotePlay(c)
                }
            } catch {
                alert = "Could not start \(e.name): \(error.localizedDescription)\n\nOn the PS5, turn on Settings › System › Power Saving › Features Available in Rest Mode › Stay Connected to the Internet."
            }
            launchingGame = nil
        }
    }

    // MARK: autopilot (test)

    @Published var autopilotRunning = false

    /// Free-roam test driver: feeds the on-screen controller for `seconds`
    /// (forward + sprint taps, camera pans both ways, turns), the kind of
    /// motion that stresses frame generation. Remote Play only.
    func runAutopilot(seconds: Double) {
        guard !autopilotRunning, let rp = engine?.remotePlay else { return }
        autopilotRunning = true
        FileHandle.standardError.write("autopilot: start \(Int(seconds)) s\n".data(using: .utf8)!)
        Task { @MainActor in
            let start = Date()
            var phase = 0
            while Date().timeIntervalSince(start) < seconds, isRunning, autopilotRunning {
                let t = Date().timeIntervalSince(start)
                phase += 1
                // 8 s cycle: run forward, pan right, run, pan left, run while turning.
                let cycle = Int(t) % 8
                let lx = cycle == 6 || cycle == 7 ? 0.6 : 0
                rp.setVirtualStick(right: false, x: lx, y: -1)
                let rx: Double = cycle == 2 || cycle == 3 ? 0.7 : cycle == 4 || cycle == 5 ? -0.7 : 0
                rp.setVirtualStick(right: true, x: rx, y: 0)
                if phase % 3 == 0 { rp.setVirtual(.cross, pressed: true) }        // sprint taps
                try? await Task.sleep(nanoseconds: 120_000_000)
                rp.setVirtual(.cross, pressed: false)
                try? await Task.sleep(nanoseconds: 130_000_000)
                if phase % 40 == 0 {
                    FileHandle.standardError.write(String(format: "autopilot: t=%.0f s\n", t).data(using: .utf8)!)
                }
            }
            rp.setVirtualStick(right: false, x: 0, y: 0)
            rp.setVirtualStick(right: true, x: 0, y: 0)
            rp.setVirtual(.cross, pressed: false)
            FileHandle.standardError.write("autopilot: stop\n".data(using: .utf8)!)
            autopilotRunning = false
        }
    }

    func unlinkPSN() {
        PSNPresence.unlink()
        psnLinked = false
        cloudConsoles = []
        library = []
        libraryLoaded = false
        openGame = nil
        presenceGame = nil
        detectGame()
    }

    /// Loads the next chunk of the PS5 list (Games grid scrolled to its end).
    func loadMoreGames() {
        guard !catalogLoading, !GameCatalog.shared.reachedEnd else { return }
        catalogLoading = true
        Task {
            do {
                try await GameCatalog.shared.loadNextPage()
                catalog = GameCatalog.shared.games
                catalogStatus = GameCatalog.shared.total.map { "\(catalog.count) of \($0) PS5 products · PlayStation Store" } ?? ""
                fileDetection = nil
                detectGame()
            } catch {
                catalogStatus = "PlayStation Store unavailable: \(error.localizedDescription)"
            }
            catalogLoading = false
        }
    }

    private func persist() {
        if let d = try? JSONEncoder().encode(settings) { UserDefaults.standard.set(d, forKey: "settings") }
    }

    var selectedEndpoint: InputEndpoint? { endpoints.first { $0.id == selectedEndpointID } }

    func refreshEndpoints() async {
        guard let engine else { return }
        var list = await engine.provider(for: sourceKind).endpoints()
        // Opened files are not discovered by the provider; keep them listed.
        if sourceKind == .file { list = openedFiles.reversed() + list }
        endpoints = list
        if selectedEndpointID == nil || !list.contains(where: { $0.id == selectedEndpointID }) {
            selectedEndpointID = list.first(where: { !$0.id.hasPrefix("unpaired:") })?.id
        }
    }

    func openFile() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.movie, .mpeg4Movie, .quickTimeMovie]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        select(file: url)
    }

    /// Makes `url` the selected input (file picker, drag and drop).
    func select(file url: URL) {
        sourceKind = .file
        let ep = InputEndpoint(id: url.path, name: url.lastPathComponent, detail: "Video file", kind: .file)
        openedFiles.removeAll { $0 == ep }
        openedFiles.append(ep)
        if !endpoints.contains(ep) { endpoints.insert(ep, at: 0) }
        selectedEndpointID = ep.id
    }

    /// Opens a file and starts playing it straight away.
    func play(file url: URL) {
        if isRunning { stop() }
        select(file: url)
        Task { @MainActor in
            while isBusy || isRunning { try? await Task.sleep(nanoseconds: 50_000_000) }
            select(file: url)
            start()
        }
    }

    func start() {
        if perfTest.isRunning { alert = "Wait for the performance test to finish, or cancel it, before starting a stream."; return }
        guard let engine, let ep = selectedEndpoint else { alert = "Select an input first."; return }
        if ep.id.hasPrefix("unpaired:") {
            // Take the user straight to pairing with the console's address filled in.
            pendingPairHost = ep.detail.split(separator: " ").first.map(String.init)
            pairingStatus = "\(ep.name) is not paired yet. Sign in with PlayStation, enter the PIN from the PS5 (Settings › System › Remote Play › Link Device), then press Pair."
            pane = .remotePlay
            return
        }
        isBusy = true
        Task {
            // Remote Play on Wi-Fi: apply the optimization the user opted into.
            if ep.kind == .remotePlay, let host = consoleHost {
                let r = await Task.detached { NetworkAdvisor.report(host: host) }.value
                network = r
                if r.link == .wifi && r.awdlActive && autoOptimizeWiFi && !awdlPaused {
                    let ok = await Task.detached { NetworkAdvisor.pauseAWDLWhileRunning() }.value
                    awdlPaused = ok
                }
            }
            do {
                try await engine.start(ep)
                isRunning = true
            } catch {
                alert = error.localizedDescription
                isRunning = false
            }
            isBusy = false
        }
    }

    /// Built-in synthetic source: verifies the whole pipeline without hardware.
    func startTestPattern() {
        if isRunning { stop() }
        sourceKind = .file
        Task {
            await refreshEndpoints()
            selectedEndpointID = FileVideoProvider.testPatternID
            start()
        }
    }

    func stop() {
        guard let engine else { return }
        isBusy = true
        Task {
            await engine.stop()
            isRunning = false
            isBusy = false
        }
    }

    // MARK: Remote Play

    func discoverConsoles() {
        Task {
            paired = RemotePlayKeychain.all()
            // Broadcast, plus a direct query to every console seen before: some
            // networks (and macOS local-network rules) drop broadcasts.
            let known = Set(paired.map(\.lastHost) + (UserDefaults.standard.stringArray(forKey: "knownConsoleHosts") ?? []))
            async let broadcast = PS5Discovery.search(timeout: 2)
            var found: [String: DiscoveredConsole] = [:]
            for h in known { for c in await PS5Discovery.search(host: h, timeout: 1) { found[c.hostID] = c } }
            for c in await broadcast { found[c.hostID] = c }
            consoles = found.values.sorted { $0.name < $1.name }
            let hosts = Array(Set(consoles.map(\.host)).union(known)).prefix(8)
            UserDefaults.standard.set(Array(hosts), forKey: "knownConsoleHosts")
        }
    }

    func pair(host: String, accountID: String, pin: String) {
        Task { _ = await pairNow(host: host, accountID: accountID, pin: pin) }
    }

    /// Pairs and refreshes state; returns the paired console or nil (status explains).
    func pairNow(host: String, accountID: String, pin: String) async -> PairedConsole? {
        guard let engine else { return nil }
        pairingStatus = "Pairing with \(host)…"
        do {
            let c = try await engine.remotePlay.pair(host: host, accountID: accountID, pin: pin)
            pairingStatus = "Paired with \(c.nickname)."
            paired = RemotePlayKeychain.all()
            if sourceKind == .remotePlay { await refreshEndpoints() }
            return c
        } catch {
            pairingStatus = "Pairing failed: \(error.localizedDescription)"
            return nil
        }
    }

    // MARK: network tuning

    func checkNetwork(host: String) {
        Task {
            let r = await Task.detached { NetworkAdvisor.report(host: host) }.value
            network = r
            if r.awdlActive { awdlPaused = false }
        }
    }

    /// One administrator prompt; AirDrop/Handoff return automatically when Pixel quits.
    func optimizeWiFi() {
        Task {
            let ok = await Task.detached { NetworkAdvisor.pauseAWDLWhileRunning() }.value
            if ok { awdlPaused = true; autoOptimizeWiFi = true }
            if let h = consoleHost { checkNetwork(host: h) }
        }
    }

    /// Host of the selected or first paired console.
    var consoleHost: String? {
        paired.first(where: { $0.hostID == selectedEndpointID })?.lastHost ?? paired.first?.lastHost ?? consoles.first?.host
    }

    func finishOnboarding() {
        UserDefaults.standard.set(true, forKey: "onboarded")
        showOnboarding = false
    }

    func startRemotePlay(_ console: PairedConsole) {
        sourceKind = .remotePlay
        Task {
            await refreshEndpoints()
            selectedEndpointID = console.hostID
            start()
        }
    }

    func unpair(_ c: PairedConsole) {
        RemotePlayKeychain.remove(hostID: c.hostID)
        paired = RemotePlayKeychain.all()
    }

    func answerLoginPin(_ pin: String?) {
        loginPinContinuation?.resume(returning: pin)
        loginPinContinuation = nil
        loginPinRequest = nil
    }

    // MARK: output display

    var screens: [NSScreen] { NSScreen.screens }

    func openOutputWindow() {
        guard let engine else { return }
        closeOutputWindow()
        let screen = screens.indices.contains(selectedScreen) ? screens[selectedScreen] : (NSScreen.main ?? screens[0])
        let w = NSWindow(contentRect: screen.frame, styleMask: [.borderless], backing: .buffered, defer: false, screen: screen)
        w.level = .normal
        w.collectionBehavior = [.fullScreenPrimary]
        w.backgroundColor = .black
        w.isReleasedWhenClosed = false
        let view = PresentationView(engine: engine, mode: .output)
        view.vsync = settings.vsync
        view.justInTime = settings.justInTimeRendering
        w.contentView = view
        w.setFrame(screen.frame, display: true)
        w.makeKeyAndOrderFront(nil)
        w.toggleFullScreen(nil)
        outputWindow = w
        outputScreenName = screen.localizedName
        NotificationCenter.default.addObserver(forName: NSWindow.willCloseNotification, object: w, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.outputWindow = nil; self?.outputScreenName = nil }
        }
    }

    func closeOutputWindow() {
        outputWindow?.close()
        outputWindow = nil
        outputScreenName = nil
    }

    var displayEDR: String {
        let s = NSScreen.main
        let edr = s?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1
        return edr > 1 ? String(format: "EDR capable (%.1f× headroom)", edr) : "SDR display"
    }
}
