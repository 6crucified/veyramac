// SPDX-License-Identifier: GPL-3.0-only
// A game's own page in the Games tab, for every game in the account's library:
// Store art and pitch, Store details, the account's copy and trophies, and
// what Pixel does for the game. Themed with the main colours of its art.
import SwiftUI
import PixelCore
import PixelEngine
import PixelGPU
import PixelInput

/// What the page loads from PSN, kept per title for the session.
@MainActor
final class GamePageData: ObservableObject {
    @Published var details: GameDetails?
    @Published var detailsFailed = false
    @Published var trophies: TrophyProgress?
    @Published var trophiesLoaded = false
    @Published var palette: ArtPalette?

    private static var detailsCache: [String: GameDetails] = [:]
    private static var trophyCache: [String: TrophyProgress?] = [:]

    func load(_ game: OwnedGame, fallbackArt: URL?) async {
        let id = game.titleID
        async let t: Void = loadTrophies(id)
        if let d = Self.detailsCache[id] {
            details = d
        } else {
            do {
                let d = try await PSNGameInfo.details(titleID: id)
                Self.detailsCache[id] = d
                details = d
            } catch {
                detailsFailed = true
                FileHandle.standardError.write("psn: details \(id) failed: \(error.localizedDescription)\n".data(using: .utf8)!)
            }
        }
        if let art = details?.heroURL ?? fallbackArt ?? game.imageURL { palette = await ArtPalette.load(art) }
        _ = await t
    }

    private func loadTrophies(_ id: String) async {
        if let hit = Self.trophyCache[id] { trophies = hit; trophiesLoaded = true; return }
        let t = try? await PSNGameInfo.trophies(titleID: id)
        Self.trophyCache[id] = t
        trophies = t
        trophiesLoaded = true
    }
}

struct GamePage: View {
    @EnvironmentObject var model: AppModel
    let game: OwnedGame
    @StateObject private var data = GamePageData()
    @StateObject private var more = HoverState()       // "More" on the description

    private var profile: GameProfile? { game.profile }
    private var entry: GameEntry { game.entry }
    private var installed: (CloudConsole, InstalledTitle)? { model.installed(entry) }
    private var isNowPlaying: Bool { model.nowPlaying?.entry?.titleID == entry.titleID || (profile != nil && model.nowPlaying?.profile == profile) }
    private var name: String { profile?.fullName ?? data.details?.name ?? game.name }
    /// Wide art made for a background (the PS5 game hub's), then the Store's other wide art.
    private var heroArt: URL? { data.details?.heroURL ?? entry.bannerURL ?? entry.coverURL ?? game.imageURL }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                hero
                HStack(alignment: .top, spacing: 22) {
                    VStack(alignment: .leading, spacing: 22) {
                        about
                        screenshots
                        storeInfo
                        accessibility
                    }
                    .frame(maxWidth: .infinity, alignment: .topLeading)
                    VStack(alignment: .leading, spacing: 22) {
                        yourCopy
                        trophies
                        pixel
                    }
                    .frame(width: 380, alignment: .topLeading)
                }
                .padding(.horizontal, 32).padding(.top, 8).padding(.bottom, 32)
            }
        }
        .scrollIndicators(.never)
        .background(ThemeBackground(palette: data.palette))
        .task(id: game.titleID) { await data.load(game, fallbackArt: entry.bannerURL ?? entry.coverURL) }
    }

    // MARK: hero

    /// Full-width 16:9 art (the PS5 game hub's background) that melts into the
    /// themed page: faded at the bottom, darkened on the left for the text.
    private var hero: some View {
        Color.clear
            .aspectRatio(16.0 / 9.0, contentMode: .fit)
            .frame(maxWidth: .infinity)
            .frame(maxHeight: 640)
            .overlay {
                // Sized exactly to the hero box: a filled image is larger than
                // its frame, and a mask on it would end below the visible
                // area, leaving a hard edge where the clip cuts it.
                GeometryReader { g in
                    ZStack {
                        StoreImage(url: heroArt).frame(width: g.size.width, height: g.size.height).clipped()
                        LinearGradient(stops: [.init(color: .black.opacity(0.65), location: 0), .init(color: .black.opacity(0.3), location: 0.4),
                                               .init(color: .clear, location: 0.75)],
                                       startPoint: .leading, endPoint: .trailing)
                    }
                    .frame(width: g.size.width, height: g.size.height)
                    .mask(Self.fade.frame(width: g.size.width, height: g.size.height))
                }
            }
            .overlay(alignment: .topLeading) {
                Button { model.openGame = nil } label: {
                    HStack(spacing: 6) { Image(systemName: "chevron.left"); Text("Games") }
                }
                .buttonStyle(VButton(.ghost, compact: true))
                .keyboardShortcut("[", modifiers: .command)
                .padding(.horizontal, 24).padding(.top, 18)
            }
            .overlay(alignment: .topTrailing) {
                HStack(spacing: 6) {
                    Badge(text: game.platform.rawValue)
                    if installed != nil { Badge(text: "INSTALLED") }
                    if profile != nil { EnhancedTag() }
                }
                .padding(.horizontal, 24).padding(.top, 22)
            }
            .overlay(alignment: .bottomLeading) {
                VStack(alignment: .leading, spacing: 12) {
                    if let logo = data.details?.logoURL ?? entry.logoURL {
                        StoreImage(url: logo, fit: true).frame(maxWidth: 340, maxHeight: 120, alignment: .bottomLeading)
                    } else {
                        Text(name).font(V.title(34)).lineLimit(2).shadow(color: .black.opacity(0.5), radius: 8)
                    }
                    if let line = data.details?.shortDescription {
                        Text(line).font(.system(size: 14)).foregroundStyle(.white.opacity(0.78)).lineLimit(3)
                            .frame(maxWidth: 560, alignment: .leading).fixedSize(horizontal: false, vertical: true)
                            .shadow(color: .black.opacity(0.6), radius: 6)
                    }
                    metaLine
                    HStack(spacing: 10) {
                        if installed != nil { PlayOnPS5Button(entry: entry) }
                        if isNowPlaying {
                            Label("Now playing", systemImage: "checkmark").font(V.label).foregroundStyle(V.accent)
                        } else {
                            Button("Set as now playing") { model.manualGame = profile.map { .manual($0) } ?? .manual(entry) }
                                .buttonStyle(VButton(.secondary, compact: true))
                        }
                    }
                    .padding(.top, 2)
                }
                .padding(.horizontal, 32).padding(.bottom, 30)
            }
    }

    /// Eased top-to-bottom fade (many stops, so no band or edge shows).
    static let fade = LinearGradient(stops: (0...12).map { i in
        let t = Double(i) / 12
        let a = t < 0.35 ? 1 : pow(cos((t - 0.35) / 0.65 * .pi / 2), 2)
        return .init(color: .black.opacity(a), location: t)
    }, startPoint: .top, endPoint: .bottom)

    private var metaLine: some View {
        let d = data.details
        let parts = [d?.publisher, d?.releaseDate.map { String(Calendar.current.component(.year, from: $0)) },
                     d.flatMap { $0.genres.isEmpty ? nil : $0.genres.prefix(3).joined(separator: ", ") }, d?.rating].compactMap { $0 }
        return Text(parts.joined(separator: "  ·  ")).font(V.small).foregroundStyle(.white.opacity(0.6))
    }

    // MARK: left column

    @ViewBuilder private var about: some View {
        if let text = data.details?.description {
            VStack(alignment: .leading, spacing: 10) {
                Text("ABOUT").font(V.caps).tracking(1.2).foregroundStyle(V.text3).padding(.horizontal, 4)
                PageCard {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(text).font(V.body).foregroundStyle(V.text2).lineSpacing(3)
                            .lineLimit(more.on ? nil : 6).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                        if text.count > 400 {
                            Button(more.on ? "Less" : "More") { more.on.toggle() }.buttonStyle(VButton(.ghost, compact: true))
                        }
                    }
                }
            }
        } else if !data.detailsFailed && data.details == nil {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Loading details from PlayStation…").font(V.small).foregroundStyle(V.text3)
            }
        }
    }

    @ViewBuilder private var screenshots: some View {
        if let shots = data.details?.screenshots, !shots.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                Text("SCREENSHOTS").font(V.caps).tracking(1.2).foregroundStyle(V.text3).padding(.horizontal, 4)
                ScrollView(.horizontal) {
                    HStack(spacing: 12) {
                        ForEach(shots, id: \.self) { u in
                            Color.clear.frame(width: 300, height: 169)
                                .overlay { StoreImage(url: u) }.clipped()
                                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                }
                .scrollIndicators(.never)
            }
        }
    }

    @ViewBuilder private var storeInfo: some View {
        let d = data.details
        PageSection(title: "PlayStation Store") {
            if let stars = d?.stars {
                VRow(title: "Player rating") {
                    HStack(spacing: 6) {
                        StarRow(score: stars)
                        Text(String(format: "%.2f", stars)).font(V.body).foregroundStyle(V.text2)
                        if let n = d?.ratingsCount { Text("(\(n.formatted()))").font(V.small).foregroundStyle(V.text3) }
                    }
                }
            }
            VRow(title: "Publisher") { value(d?.publisher ?? "—") }
            VRow(title: "Release date") { value(d?.releaseDate.map { $0.formatted(date: .long, time: .omitted) } ?? "—") }
            VRow(title: "Genres") { value(d.map { ($0.genres + $0.subGenres).isEmpty ? "—" : ($0.genres + $0.subGenres).joined(separator: ", ") } ?? "—") }
            if let ed = d?.edition {
                VRow(title: "Store edition") { value([ed, d?.price].compactMap { $0 }.joined(separator: " · ")) }
            }
            if let n = d?.videoCount, n > 0 {
                VRow(title: "Trailers") { value("\(n) on the PlayStation Store") }
            }
            VRow(title: "Age rating", note: d.flatMap { $0.ratingDescriptors.isEmpty ? nil : $0.ratingDescriptors.joined(separator: ", ") }) {
                value(d?.rating ?? d?.minimumAge.map { "\($0)+" } ?? "—")
            }
            if let f = d?.features, !f.isEmpty {
                VRow(title: "Features") { value(f.joined(separator: " · ")).multilineTextAlignment(.trailing) }
            }
            VRow(title: "Title ID", last: true) { value(game.titleID).textSelection(.enabled) }
        }
    }

    @ViewBuilder private var accessibility: some View {
        if let a = data.details?.accessibility, !a.isEmpty {
            PageSection(title: "Accessibility") {
                Text(a.joined(separator: " · ")).font(V.small).foregroundStyle(V.text2).lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(14).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    // MARK: right column

    private var yourCopy: some View {
        PageSection(title: "Your copy") {
            VRow(title: "In your library", note: game.purchased ? nil : "Known from play history (disc or PS Plus).") {
                value(game.viaSubscription ? "PS Plus" : game.purchased ? "Purchased" : "Played")
            }
            if let d = game.purchaseDate {
                VRow(title: game.viaSubscription ? "Claimed" : "Purchased on") { value(d.formatted(date: .abbreviated, time: .omitted)) }
            }
            VRow(title: "On your PS5") { value(installed.map { "Installed on \($0.0.name)" } ?? "Not installed") }
            VRow(title: "First played") { value(game.firstPlayed.map { $0.formatted(date: .abbreviated, time: .omitted) } ?? "Never") }
            VRow(title: "Last played") { value(game.lastPlayed.map(Self.relative) ?? "Never") }
            VRow(title: "Play time") { value(game.playTime.map(Self.hours) ?? "—") }
            VRow(title: "Sessions", last: true) { value(game.playCount.map(String.init) ?? "—") }
        }
    }

    @ViewBuilder private var trophies: some View {
        PageSection(title: "Trophies") {
            if let t = data.trophies {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(alignment: .firstTextBaseline) {
                        Text("\(t.progress)%").font(V.number(24))
                        Text("\(t.earnedTotal) of \(t.definedTotal) trophies").font(V.small).foregroundStyle(V.text3)
                        Spacer()
                    }
                    GeometryReader { g in
                        ZStack(alignment: .leading) {
                            Capsule().fill(V.surfaceHi)
                            Capsule().fill(LinearGradient(colors: [data.palette?.primary ?? V.accent, data.palette?.secondary ?? V.accent],
                                                          startPoint: .leading, endPoint: .trailing))
                                .frame(width: max(6, g.size.width * CGFloat(t.progress) / 100))
                        }
                    }
                    .frame(height: 6)
                    HStack(spacing: 14) {
                        ForEach(["platinum", "gold", "silver", "bronze"], id: \.self) { k in
                            if (t.defined[k] ?? 0) > 0 {
                                HStack(spacing: 5) {
                                    Image(systemName: "trophy.fill").font(.system(size: 11)).foregroundStyle(Self.trophyColor(k))
                                    Text("\(t.earned[k] ?? 0)/\(t.defined[k] ?? 0)").font(V.small).foregroundStyle(V.text2)
                                }
                                .help(k.capitalized)
                            }
                        }
                    }
                    if let d = t.lastUpdated {
                        Text("Last trophy \(Self.relative(d))").font(V.small).foregroundStyle(V.text3)
                    }
                    ForEach(Array(t.rarest.prefix(3).enumerated()), id: \.offset) { _, r in
                        HStack(alignment: .top, spacing: 10) {
                            Color.clear.frame(width: 36, height: 36)
                                .overlay { StoreImage(url: r.iconURL) }.clipped()
                                .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .opacity(r.earned ? 1 : 0.4)
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 5) {
                                    Image(systemName: "trophy.fill").font(.system(size: 9)).foregroundStyle(Self.trophyColor(r.grade))
                                    Text(r.name).font(V.label).lineLimit(1)
                                }
                                if let d = r.detail { Text(d).font(V.small).foregroundStyle(V.text3).lineLimit(2) }
                                Text([r.earned ? "Rarest earned" : "Not earned yet", r.earnedRate.map { String(format: "%.1f %% of players", $0) }]
                                        .compactMap { $0 }.joined(separator: " · "))
                                    .font(V.small).foregroundStyle(V.text3)
                            }
                        }
                    }
                }
                .padding(14)
            } else {
                Text(data.trophiesLoaded ? (game.lastPlayed == nil ? "No trophies yet: not played on this account." : "No trophy data for this game.")
                     : "Loading…")
                    .font(V.small).foregroundStyle(V.text3).padding(14).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder private var pixel: some View {
        if let p = profile {
            PageSection(title: "Enhanced profile") {
                Text(p.summary).font(V.small).foregroundStyle(V.text2).fixedSize(horizontal: false, vertical: true)
                    .padding(14).frame(maxWidth: .infinity, alignment: .leading)
                VRow(title: "Frame generator", note: generatorNote(p.tuning.generator)) { value(Self.generatorName(p.tuning.generator)) }
                VRow(title: "Motion quality") { value(p.tuning.quality.rawValue) }
                VRow(title: "Latency") { value(p.tuning.latency.rawValue) }
                VRow(title: "Frame generation", note: "Off in Settings still wins.") { value(p.tuning.frameGeneration.rawValue) }
                VRow(title: "Remove repeated pictures", last: true) { value(p.tuning.removeRepeats ? "On" : "Off") }
            }
        } else {
            let s = model.settings
            PageSection(title: "In Pixel") {
                Text("No Enhanced profile for this game yet. Pixel uses your own settings.")
                    .font(V.small).foregroundStyle(V.text2).fixedSize(horizontal: false, vertical: true)
                    .padding(14).frame(maxWidth: .infinity, alignment: .leading)
                VRow(title: "Frame generator") { value(Self.generatorName(s.generator)) }
                VRow(title: "Motion quality") { value(s.quality.rawValue) }
                VRow(title: "Latency") { value(s.latencyMode.rawValue) }
                VRow(title: "Frame generation", last: true) { value(s.frameGeneration.rawValue) }
            }
        }
    }

    // MARK: helpers

    private func generatorNote(_ g: FrameGenerator) -> String? {
        g == .metalFX && !PerformanceTest.metalFXAvailable ? "MetalFX needs macOS 26 on this Mac; optical flow is used instead." : nil
    }

    static func generatorName(_ g: FrameGenerator) -> String {
        switch g {
        case .opticalFlow: return "Pixel optical flow"
        case .appleAI: return "Apple AI"
        case .metalFX: return PerformanceTest.metalFXAvailable ? "MetalFX" : "Optical flow"
        }
    }

    static func trophyColor(_ k: String) -> Color {
        switch k {
        case "platinum": return Color(red: 0.78, green: 0.85, blue: 0.95)
        case "gold": return Color(red: 0.95, green: 0.77, blue: 0.3)
        case "silver": return Color(red: 0.75, green: 0.77, blue: 0.8)
        default: return Color(red: 0.8, green: 0.52, blue: 0.33)
        }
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

/// Small dark capsule label on artwork.
struct Badge: View {
    let text: String
    var body: some View {
        Text(text).font(.system(size: 9, weight: .bold)).tracking(0.8).foregroundStyle(V.text)
            .padding(.horizontal, 7).padding(.vertical, 3)
            .background(.black.opacity(0.6), in: Capsule())
    }
}

/// A page group without hard borders: a soft translucent panel that lets the
/// theme show through.
struct PageSection<Content: View>: View {
    let title: String
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title.uppercased()).font(V.caps).tracking(1.2).foregroundStyle(V.text3).padding(.horizontal, 4)
            VStack(spacing: 0) { content }
                .background(Color.black.opacity(0.22), in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        }
    }
}

struct PageCard<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        content.padding(18).frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.black.opacity(0.22), in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
    }
}

/// Five stars, filled to the score.
struct StarRow: View {
    let score: Double
    var body: some View {
        HStack(spacing: 2) {
            ForEach(0..<5) { i in
                Image(systemName: Double(i) + 0.75 <= score ? "star.fill" : Double(i) + 0.25 <= score ? "star.leadinghalf.filled" : "star")
                    .font(.system(size: 10)).foregroundStyle(Color(red: 1, green: 0.8, blue: 0.35))
            }
        }
    }
}
