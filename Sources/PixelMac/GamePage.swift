// SPDX-License-Identifier: GPL-3.0-only
// An Enhanced game's own page in the Games tab: its art, what its profile
// changes, and the account's copy (installed, play time).
import SwiftUI
import PixelCore
import PixelEngine
import PixelGPU
import PixelInput

struct GamePage: View {
    @EnvironmentObject var model: AppModel
    let profile: GameProfile

    private var entry: GameEntry? { GameCatalog.shared.entry(name: profile.fullName) }
    private var owned: OwnedGame? { model.owned(profile) }
    private var installed: (CloudConsole, InstalledTitle)? { entry.flatMap(model.installed) }
    private var isNowPlaying: Bool { model.nowPlaying?.profile == profile }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                Button { model.openGame = nil } label: {
                    HStack(spacing: 6) { Image(systemName: "chevron.left"); Text("Games") }
                }
                .buttonStyle(VButton(.ghost, compact: true))
                .keyboardShortcut("[", modifiers: .command)

                hero

                HStack(alignment: .top, spacing: 20) {
                    VSection(title: "Enhanced profile") {
                        VRow(title: "Frame generator", note: generatorNote) { value(generatorName) }
                        VRow(title: "Motion quality") { value(profile.tuning.quality.rawValue) }
                        VRow(title: "Latency") { value(profile.tuning.latency.rawValue) }
                        VRow(title: "Frame generation", note: "Off in Settings still wins.") { value(profile.tuning.frameGeneration.rawValue) }
                        VRow(title: "Remove repeated pictures", last: true) { value(profile.tuning.removeRepeats ? "On" : "Off") }
                    }
                    .frame(maxWidth: .infinity)

                    VSection(title: "Your copy") {
                        VRow(title: "Platform") { value(owned?.platform.rawValue ?? "—") }
                        VRow(title: "In your library", note: owned?.purchased == false ? "Known from play history (disc or PS Plus)." : nil) {
                            value(owned == nil ? "No" : owned!.purchased ? "Purchased" : "Played")
                        }
                        VRow(title: "On your PS5") { value(installed.map { "Installed on \($0.0.name)" } ?? "Not installed") }
                        VRow(title: "Last played") { value(owned?.lastPlayed.map(Self.relative) ?? "Never") }
                        VRow(title: "Play time", last: true) { value(owned?.playTime.map(Self.hours) ?? "—") }
                    }
                    .frame(maxWidth: .infinity)
                }

                Text("Pixel applies this profile on top of your settings while it sees \(profile.fullName) (from your PSN status, the console, or a file name), and drops it when the game changes.")
                    .font(V.small).foregroundStyle(V.text3).fixedSize(horizontal: false, vertical: true)
            }
            .padding(.horizontal, 32).padding(.vertical, 26)
        }
        .scrollIndicators(.never)
    }

    private var hero: some View {
        ZStack(alignment: .bottomLeading) {
            StoreImage(url: entry?.bannerURL ?? entry?.coverURL ?? owned?.imageURL)
                .frame(maxWidth: .infinity).frame(height: 300).clipped()
            LinearGradient(colors: [.black.opacity(0.85), .black.opacity(0.55), .clear], startPoint: .leading, endPoint: .trailing)
            LinearGradient(colors: [.clear, .black.opacity(0.7)], startPoint: .center, endPoint: .bottom)
            VStack(alignment: .leading, spacing: 14) {
                if let logo = entry?.logoURL {
                    StoreImage(url: logo, fit: true).frame(maxWidth: 280, maxHeight: 90, alignment: .leading)
                } else {
                    Text(profile.fullName).font(V.title(30))
                }
                Text(profile.summary).font(V.body).foregroundStyle(V.text2).frame(maxWidth: 560, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
                HStack(spacing: 10) {
                    if let e = entry, installed != nil { PlayOnPS5Button(entry: e) }
                    if isNowPlaying {
                        Label("Now playing", systemImage: "checkmark").font(V.label).foregroundStyle(V.accent)
                    } else {
                        Button("Set as now playing") { model.manualGame = .manual(profile) }
                            .buttonStyle(VButton(.secondary, compact: true))
                    }
                }
            }
            .padding(24)
        }
        .frame(height: 300)
        .overlay(alignment: .topTrailing) { EnhancedTag().padding(14) }
        .clipShape(RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(V.line))
    }

    private var generatorName: String {
        switch profile.tuning.generator {
        case .opticalFlow: return "Pixel optical flow"
        case .appleAI: return "Apple AI"
        case .metalFX: return PerformanceTest.metalFXAvailable ? "MetalFX" : "Optical flow"
        }
    }

    private var generatorNote: String? {
        profile.tuning.generator == .metalFX && !PerformanceTest.metalFXAvailable
            ? "MetalFX needs macOS 26 on this Mac; optical flow is used instead." : nil
    }

    private func value(_ s: String) -> some View { Text(s).font(V.body).foregroundStyle(V.text2) }

    static func relative(_ d: Date) -> String {
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return f.localizedString(for: d, relativeTo: Date())
    }

    static func hours(_ t: TimeInterval) -> String {
        let h = Int(t) / 3600, m = Int(t) % 3600 / 60
        return h > 0 ? "\(h) h \(m) min" : "\(m) min"
    }
}
