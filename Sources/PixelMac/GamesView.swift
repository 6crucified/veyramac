// SPDX-License-Identifier: GPL-3.0-only
// Games: the PS5 catalog (PlayStation Store), Enhanced titles first, and the
// "now playing" bar above the output.
import SwiftUI
import PixelEngine
import PixelInput

final class GameFilter: ObservableObject {
    enum Show: Hashable { case all, enhanced, installed }
    @Published var query = ""
    @Published var show = Show.all
}

func isEnhanced(_ e: GameEntry) -> Bool { SupportedGames.profile(titleID: e.titleID, name: e.name) != nil }

struct GamesView: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var filter = GameFilter()

    private var results: [GameEntry] {
        let q = GameNames.normalize(filter.query).trimmingCharacters(in: .whitespaces)
        let pool: [GameEntry]
        if filter.show == .installed {
            // Straight from the console list, so they show without paging the Store.
            pool = model.cloudConsoles.flatMap(\.installed).map { t in
                GameCatalog.shared.entry(titleID: t.baseID) ?? GameCatalog.shared.entry(name: t.name)
                    ?? GameEntry(id: t.titleID, name: t.name, titleID: t.baseID)
            }
        } else {
            pool = model.catalog
        }
        return pool.filter { e in
            (q.isEmpty || GameNames.normalize(e.name).contains(q)) && (filter.show != .enhanced || isEnhanced(e))
        }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 26) {
                header
                if filter.query.isEmpty { enhancedRow }
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Text(filter.query.isEmpty ? "ALL PS5 GAMES" : "RESULTS").font(V.caps).tracking(1.2).foregroundStyle(V.text3)
                        Text("\(results.count)").font(V.caps).foregroundStyle(V.text3)
                        Spacer()
                        VSegmented(selection: $filter.show, options: model.psnLinked
                                   ? [(.all, "All"), (.enhanced, "Enhanced"), (.installed, "On my PS5")]
                                   : [(.all, "All"), (.enhanced, "Enhanced")])
                    }
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 150, maximum: 200), spacing: 14)], spacing: 18) {
                        ForEach(results) { e in GameCard(entry: e) }
                    }
                    if filter.show == .installed {
                        if let err = model.cloudError {
                            HStack(spacing: 10) {
                                Text("Couldn't read your PS5 from PSN: \(err)").font(V.small).foregroundStyle(V.warn)
                                Button("Retry") { model.refreshInstalled() }.buttonStyle(VButton(.secondary, compact: true))
                            }
                        } else if model.cloudConsoles.isEmpty {
                            Text("Loading your PS5's games from PSN…").font(V.small).foregroundStyle(V.text3)
                        }
                    } else {
                        LoadMoreSentinel(note: filter.query.isEmpty ? nil : "Searching as more of the Store loads…")
                    }
                }
            }
            .padding(.horizontal, 32).padding(.vertical, 26)
        }
        .scrollIndicators(.never)
        .onAppear { model.refreshInstalled() }
    }

    private var header: some View {
        HStack(alignment: .bottom, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                Text("Games").font(V.title(26))
                Text(model.catalogStatus.isEmpty ? "PS5 games from the PlayStation Store" : model.catalogStatus)
                    .font(V.small).foregroundStyle(V.text3)
            }
            Spacer()
            TextField("Search games", text: $filter.query).textFieldStyle(VField()).frame(width: 240)
        }
    }

    private var enhancedRow: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Text("ENHANCED").font(V.caps).tracking(1.2).foregroundStyle(V.text3)
                Text("Tuned profiles, applied automatically when Pixel sees the game").font(V.small).foregroundStyle(V.text3)
            }
            HStack(spacing: 14) {
                ForEach(SupportedGames.all) { p in EnhancedCard(profile: p) }
            }
        }
    }
}

/// Starts the game on the PS5 through PSN, then opens Remote Play.
struct PlayOnPS5Button: View {
    @EnvironmentObject var model: AppModel
    let entry: GameEntry
    var body: some View {
        Button { model.launchOnPS5(entry) } label: {
            HStack(spacing: 6) {
                if model.launchingGame == entry.name { ProgressView().controlSize(.mini) }
                else { Image(systemName: "play.fill").font(.system(size: 9)) }
                Text(model.launchingGame == entry.name ? "Starting…" : "Play on PS5")
            }
        }
        .buttonStyle(VButton(.primary, compact: true))
        .disabled(model.launchingGame != nil)
    }
}

/// Sits under a list: when it scrolls into view it loads the next chunk of
/// the Store list. Its identity changes with every chunk, so it fires again
/// while it stays visible (short search results keep loading).
struct LoadMoreSentinel: View {
    @EnvironmentObject var model: AppModel
    var note: String? = nil
    var body: some View {
        Group {
            if GameCatalog.shared.reachedEnd {
                Text("That's every PS5 game on the Store.").font(V.small).foregroundStyle(V.text3)
            } else if model.catalogStatus.hasPrefix("PlayStation Store unavailable") {
                HStack(spacing: 10) {
                    Text(model.catalogStatus).font(V.small).foregroundStyle(V.warn)
                    Button("Retry") { model.loadMoreGames() }.buttonStyle(VButton(.secondary, compact: true))
                }
            } else {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    if let note { Text(note).font(V.small).foregroundStyle(V.text3) }
                }
                .onAppear { model.loadMoreGames() }
            }
        }
        .id(model.catalog.count)
        .frame(maxWidth: .infinity)
        .padding(.vertical, 18)
    }
}

/// Store artwork with a quiet placeholder.
struct StoreImage: View {
    let url: URL?
    var fit = false
    var body: some View {
        AsyncImage(url: url, transaction: Transaction(animation: .easeOut(duration: 0.2))) { phase in
            if let img = phase.image {
                if fit { img.resizable().scaledToFit() } else { img.resizable().scaledToFill() }
            } else {
                Rectangle().fill(V.surface)
            }
        }
    }
}

struct EnhancedTag: View {
    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: "sparkles").font(.system(size: 8, weight: .bold))
            Text("ENHANCED").font(.system(size: 9, weight: .bold)).tracking(0.8)
        }
        .foregroundStyle(V.onAccent)
        .padding(.horizontal, 7).padding(.vertical, 3)
        .background(V.accent, in: Capsule())
    }
}

struct EnhancedCard: View {
    @EnvironmentObject var model: AppModel
    let profile: GameProfile
    @StateObject private var hover = HoverState()
    var entry: GameEntry? { GameCatalog.shared.entry(name: profile.fullName) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ZStack(alignment: .bottomLeading) {
                StoreImage(url: entry?.bannerURL ?? entry?.coverURL)
                    .frame(maxWidth: .infinity).frame(height: 150).clipped()
                LinearGradient(colors: [.clear, .black.opacity(0.85)], startPoint: .top, endPoint: .bottom)
                if let logo = entry?.logoURL {
                    StoreImage(url: logo, fit: true).frame(maxWidth: 170, maxHeight: 52, alignment: .leading).padding(14)
                } else {
                    Text(profile.fullName).font(V.title(17)).padding(14)
                }
            }
            .frame(height: 150)
            .overlay(alignment: .topTrailing) { EnhancedTag().padding(10) }
            VStack(alignment: .leading, spacing: 6) {
                Text(profile.fullName).font(V.label)
                Text(profile.summary).font(V.small).foregroundStyle(V.text3).lineLimit(3).fixedSize(horizontal: false, vertical: true)
                if let e = entry, model.installed(e) != nil { PlayOnPS5Button(entry: e).padding(.top, 4) }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(maxWidth: .infinity)
        .background(V.surface)
        .clipShape(RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous).strokeBorder(hover.on ? V.accent.opacity(0.5) : V.line))
        .onHover { hover.on = $0 }
        .contextMenu { Button("Set as now playing") { model.manualGame = .manual(profile) } }
    }
}

struct GameCard: View {
    @EnvironmentObject var model: AppModel
    let entry: GameEntry
    @StateObject private var hover = HoverState()

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            // A fixed 3:4 box with the art filled into it. Putting the
            // scaledToFill image itself under .aspectRatio let wide (landscape)
            // Store art report its filled size, so cards grew past their
            // column and overlapped the neighbours.
            Color.clear
                .aspectRatio(3.0 / 4.0, contentMode: .fit)
                .frame(maxWidth: .infinity)
                .overlay { StoreImage(url: entry.coverURL) }
                .clipped()
                .contentShape(Rectangle())
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(hover.on ? V.accent.opacity(0.5) : V.line))
                .overlay(alignment: .topTrailing) { if isEnhanced(entry) { EnhancedTag().padding(8) } }
                .overlay(alignment: .bottom) {
                    if hover.on {
                        if model.installed(entry) != nil {
                            PlayOnPS5Button(entry: entry).padding(10)
                        } else {
                            Button("Set as playing") { model.manualGame = .manual(entry) }
                                .buttonStyle(VButton(.secondary, compact: true)).padding(10)
                        }
                    }
                }
                .overlay(alignment: .topLeading) {
                    if model.installed(entry) != nil {
                        Image(systemName: "checkmark.circle.fill").font(.system(size: 13)).foregroundStyle(V.text)
                            .shadow(radius: 3).padding(8).help("Installed on your PS5")
                    }
                }
                .scaleEffect(hover.on ? 1.02 : 1)
                .animation(.easeOut(duration: 0.15), value: hover.on)
            Text(entry.name).font(.system(size: 12, weight: .medium)).foregroundStyle(V.text2).lineLimit(2)
        }
        .onHover { hover.on = $0 }
        .contextMenu { Button("Set as now playing") { model.manualGame = .manual(entry) } }
    }
}

// MARK: - now playing

struct NowPlayingBar: View {
    @EnvironmentObject var model: AppModel
    var body: some View {
        HStack(spacing: 14) {
            if let g = model.nowPlaying {
                if let logo = g.entry?.logoURL {
                    StoreImage(url: logo, fit: true).frame(maxWidth: 160, maxHeight: 40, alignment: .leading)
                } else {
                    StoreImage(url: g.entry?.coverURL).frame(width: 30, height: 40).clipShape(RoundedRectangle(cornerRadius: 5))
                }
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        Text(g.name).font(V.label)
                        if g.isEnhanced { EnhancedTag() }
                    }
                    Text(g.isEnhanced ? "\(g.source.rawValue) · \(g.profile!.tuning.quality.rawValue) motion, \(model.effectiveSettings.generator == .metalFX ? "MetalFX" : "optical flow")"
                                      : g.source.rawValue)
                        .font(V.small).foregroundStyle(V.text3)
                }
            } else {
                Image(systemName: "questionmark.square.dashed").font(.system(size: 20, weight: .light)).foregroundStyle(V.text3)
                VStack(alignment: .leading, spacing: 3) {
                    Text("Unknown game").font(V.label).foregroundStyle(V.text2)
                    Text(model.psnLinked ? "Your PSN status shows no game yet. Pick it to apply its profile."
                         : model.metrics.sourceKind == .file ? "Not recognised from the file name. Pick it to apply its profile."
                         : "Link PSN so Pixel sees what you play, or pick the game.")
                        .font(V.small).foregroundStyle(V.text3)
                }
            }
            Spacer()
            if model.nowPlaying == nil && !model.psnLinked && model.metrics.sourceKind != .file {
                Button("Link PSN to detect") { model.showPSNLink = true }.buttonStyle(VButton(.primary, compact: true))
                    .help("Sign in once with PlayStation: Pixel reads which game your account is playing")
            }
            if model.manualGame != nil {
                Button("Auto-detect") { model.manualGame = nil }.buttonStyle(VButton(.ghost, compact: true))
            }
            Button(model.nowPlaying == nil ? "Choose game" : "Change") { model.showGamePicker = true }
                .buttonStyle(VButton(.secondary, compact: true))
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .frame(minHeight: 60)
        .background(V.surface, in: RoundedRectangle(cornerRadius: V.radius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: V.radius, style: .continuous)
            .strokeBorder(model.nowPlaying?.isEnhanced == true ? V.accent.opacity(0.35) : V.line))
    }
}

struct GamePickerSheet: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var filter = GameFilter()

    private var results: [GameEntry] {
        let q = GameNames.normalize(filter.query).trimmingCharacters(in: .whitespaces)
        guard !q.isEmpty else { return [] }
        return Array(model.catalog.filter { GameNames.normalize($0.name).contains(q) }.prefix(60))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("What are you playing?").font(V.title(18))
                Spacer()
                Button("Close") { model.showGamePicker = false }.buttonStyle(VButton(.ghost, compact: true))
            }
            TextField("Search PS5 games", text: $filter.query).textFieldStyle(VField())
            ScrollView {
                VStack(spacing: 2) {
                    if filter.query.isEmpty {
                        ForEach(SupportedGames.all) { p in
                            row(name: p.fullName, image: GameCatalog.shared.entry(name: p.fullName)?.coverURL, enhanced: true) {
                                model.manualGame = .manual(p)
                            }
                        }
                    }
                    ForEach(results) { e in
                        row(name: e.name, image: e.coverURL, enhanced: isEnhanced(e)) { model.manualGame = .manual(e) }
                    }
                    if !filter.query.isEmpty { LoadMoreSentinel(note: "Searching as more of the Store loads…") }
                }
            }
            .scrollIndicators(.never)
        }
        .padding(22)
        .frame(width: 460, height: 520)
        .background(V.bg)
        .preferredColorScheme(.dark)
    }

    private func row(name: String, image: URL?, enhanced: Bool, pick: @escaping () -> Void) -> some View {
        Button {
            pick()
            model.showGamePicker = false
        } label: {
            HStack(spacing: 12) {
                StoreImage(url: image).frame(width: 30, height: 40).clipShape(RoundedRectangle(cornerRadius: 5))
                Text(name).font(V.body).foregroundStyle(V.text)
                Spacer()
                if enhanced { EnhancedTag() }
            }
            .padding(8)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background(V.surface, in: RoundedRectangle(cornerRadius: 8))
    }
}
