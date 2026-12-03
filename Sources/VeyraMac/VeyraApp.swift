// SPDX-License-Identifier: GPL-3.0-only
// Veyra for macOS — native Apple Silicon port of Veyra (GPL-3.0).
import AppKit
import SwiftUI
import VeyraEngine

@main
struct VeyraApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate
    @StateObject private var model = AppModel()

    var body: some Scene {
        WindowGroup("Veyra") {
            ContentView()
                .environmentObject(model)
                .frame(minWidth: 1080, minHeight: 700)
        }
        .windowStyle(.hiddenTitleBar)
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Setup Assistant…") { model.showOnboarding = true }
            }
            CommandGroup(replacing: .newItem) {
                Button("Open Video File…") { model.openFile() }.keyboardShortcut("o")
            }
            CommandMenu("Stream") {
                Button(model.isRunning ? "Stop" : "Start") { model.isRunning ? model.stop() : model.start() }
                    .keyboardShortcut(.return, modifiers: .command)
                Button("PS Button") { model.engine?.remotePlay.pressPSButton() }
                    .keyboardShortcut("p", modifiers: [.command, .shift])
                Button("PS Button (Hold — Home Screen)") { model.engine?.remotePlay.pressPSButton(hold: true) }
                    .keyboardShortcut("p", modifiers: [.command, .shift, .option])
                Button(model.autopilotRunning ? "Stop Autopilot" : "Free-roam Autopilot (3 min, test)") {
                    if model.autopilotRunning { model.autopilotRunning = false } else { model.runAutopilot(seconds: 180) }
                }
                Divider()
                Button("Start Test Pattern") { model.startTestPattern() }.keyboardShortcut("t", modifiers: [.command, .shift])
                Button("Open Output on Display") { model.openOutputWindow() }.keyboardShortcut("f", modifiers: [.command, .control])
                Button("Close Output Window") { model.closeOutputWindow() }
            }
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationWillFinishLaunching(_ notification: Notification) {
        // Opened from Finder / `open`, stderr goes nowhere; keep the engine's
        // trace lines in ~/Library/Logs/Veyra/veyra.log instead.
        if isatty(STDERR_FILENO) == 0, ProcessInfo.processInfo.environment["VEYRA_KEEP_STDERR"] == nil {
            let dir = FileManager.default.urls(for: .libraryDirectory, in: .userDomainMask)[0].appendingPathComponent("Logs/Veyra")
            try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let path = dir.appendingPathComponent("veyra.log").path
            if let attrs = try? FileManager.default.attributesOfItem(atPath: path), (attrs[.size] as? Int ?? 0) > 20 << 20 {
                try? FileManager.default.removeItem(atPath: path)
            }
            freopen(path, "a", stderr)
            setvbuf(stderr, nil, _IOLBF, 0)
            FileHandle.standardError.write("---- Veyra launched \(Date())\n".data(using: .utf8)!)
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // When launched as a bare executable (swift run), become a regular app.
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        for w in NSApp.windows {
            w.titlebarAppearsTransparent = true
            w.isMovableByWindowBackground = true
            w.backgroundColor = NSColor(red: 0.043, green: 0.043, blue: 0.051, alpha: 1)
        }
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}
