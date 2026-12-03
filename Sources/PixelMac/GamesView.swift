// SPDX-License-Identifier: GPL-3.0-only
// Games: the linked account's own games (PSN), Enhanced titles first, each
// Enhanced game's own page, and the "now playing" bar above the output.
import SwiftUI
import PixelEngine
import PixelInput

final class GameFilter: ObservableObject {
    @Published var query = ""
    @Published var enhanced = false
    @Published var installed = false
}

func isEnhanced(_ e: GameEntry) -> Bool { SupportedGames.profile(titleID: e.titleID, name: e.name) != nil }

extension OwnedGame {
    var profile: GameProfile? { SupportedGames.profile(titleID: titleID, name: name) }
    /// The Store entry for this game (Enhanced games are pinned), or one made
    /// from the PSN data, for install checks, launching and "now playing".
    var entry: GameEntry {
        if let p = profile, let e = GameCatalog.shared.entry(name: p.fullName) { return e }
        return GameCatalog.shared.entry(titleID: titleID) ?? GameEntry(id: titleID, name: name, titleID: titleID, coverURL: imageURL)
    }
}

/// Games tab: the linked account's own games (purchases and play history).
/// Enhanced games open their own page.
struct GamesView: View {
    @EnvironmentObject var model: AppModel
    @StateObject private var filter = GameFilter()

    private var results: [OwnedGame] {
        let q = GameNames.normalize(filter.query).trimmingCharacters(in: .whitespaces)
        return model.library.filter { g in
            (q.isEmpty || GameNames.normalize(g.name).contains(q))
                && (!filter.enhanced || g.profile != nil)
                && (!filter.installed || model.installed(g.entry) != nil)
        }
    }

    /// Enhanced profiles for games the account owns.
    private var ownedEnhanced: [GameProfile] { SupportedGames.all.filter { model.owned($0) != nil } }

    var body: some View {
        if let g = model.openGame {
            GamePage(game: g).id(g.titleID)
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 26) {
                    header
                    if !model.psnLinked {
                        linkPrompt
                    } else {
                        if filter.query.isEmpty && !ownedEnhanced.isEmpty { enhancedRow }
                        library
                    }
                }
                .padding(.horizontal, 32).padding(.vertical, 26)
            }
            .scrollIndicators(.never)
            .onAppear {
                model.refreshInstalled()
                if !model.libraryLoaded { model.refreshLibrary() }
            }
        }
    }

    private var header: some View {
        HStack(alignment: .bottom, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                Text("Games").font(V.title(26))
                Text(!model.psnLinked ? "Your PlayStation games"
                     : model.libraryLoaded ? "\(model.library.count) games in your PlayStation library"
                     : "Loading your PlayStation library…")
                    .font(V.small).foregroundStyle(V.text3)
            }
            Spacer()
            if model.psnLinked {
                Button { model.refreshLibrary(); model.refreshInstalled() } label: { Image(systemName: "arrow.clockwise") }
                    .buttonStyle(VButton(.ghost, compact: true)).help("Reload your games from PSN")
                TextField("Search your games", text: $filter.query).textFieldStyle(VField()).frame(width: 240)
            }
        }
    }

    private var linkPrompt: some View {
        VCard {
            HStack(spacing: 16) {
                Image(systemName: "person.crop.circle.badge.plus").font(.system(size: 26, weight: .light)).foregroundStyle(V.text2)
                VStack(alignment: .leading, spacing: 4) {
                    Text("Link your PlayStation account").font(V.label)
                    Text("Pixel lists the games you own and have played, and shows which ones have an Enhanced profile.")
                        .font(V.small).foregroundStyle(V.text3)
                }
                Spacer()
                Button("Link PSN") { model.showPSNLink = true }.buttonStyle(VButton(.primary, compact: true))
            }
        }
    }

    private var enhancedRow: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Text("ENHANCED").font(V.caps).tracking(1.2).foregroundStyle(V.text3)
                Text("Tuned profiles, applied automatically when Pixel sees the game").font(V.small).foregroundStyle(V.text3)
            }
            HStack(spacing: 14) {
                ForEach(ownedEnhanced) { p in EnhancedCard(profile: p) }
            }
        }
    }

    private var library: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(filter.query.isEmpty ? "YOUR GAMES" : "RESULTS").font(V.caps).tracking(1.2).foregroundStyle(V.text3)
                Text("\(results.count)").font(V.caps).foregroundStyle(V.text3)
                Spacer()
                FilterChip(title: "Enhanced", icon: "sparkles", isOn: $filter.enhanced)
                FilterChip(title: "Installed", icon: "checkmark.circle", isOn: $filter.installed)
            }
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 140, maximum: 180), spacing: 14)], spacing: 18) {
                ForEach(results) { g in OwnedGameCard(game: g) }
            }
            if let err = model.libraryError {
                HStack(spacing: 10) {
                    Text("Couldn't read your games from PSN: \(err)").font(V.small).foregroundStyle(V.warn)
                    Button("Retry") { model.refreshLibrary() }.buttonStyle(VButton(.secondary, compact: true))
                }
            } else if !model.libraryLoaded {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Loading your games from PSN…").font(V.small).foregroundStyle(V.text3)
                }
                .frame(maxWidth: .infinity).padding(.vertical, 18)
            } else if results.isEmpty {
                Text(filter.installed && model.cloudError != nil ? "Couldn't read your PS5 from PSN: \(model.cloudError!)"
                     : filter.enhanced && filter.installed ? "None of your installed games has an Enhanced profile."
                     : filter.enhanced ? "None of your games has an Enhanced profile yet."
                     : filter.installed ? "None of your games is installed on your PS5."
                     : filter.query.isEmpty ? "No games on this account yet." : "No game matches.")
                    .font(V.small).foregroundStyle(V.text3)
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
        // A filled image overflows its frame; .clipped() hides that but the
        // overflow still takes clicks (it swallowed the game page's back
        // button). Art is never interactive, so let clicks through.
        .allowsHitTesting(false)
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
        .contentShape(Rectangle())
        .onTapGesture { model.openGame = model.owned(profile) }
        .help("Open \(profile.fullName)")
        .contextMenu { Button("Set as now playing") { model.manualGame = .manual(profile) } }
    }
}

/// On/off filter for the games grid.
struct FilterChip: View {
    let title: String
    let icon: String
    @Binding var isOn: Bool
    var body: some View {
        Button { isOn.toggle() } label: {
            HStack(spacing: 5) {
                Image(systemName: isOn ? "checkmark" : icon).font(.system(size: 10, weight: .semibold))
                Text(title).font(.system(size: 12, weight: .medium))
            }
            .foregroundStyle(isOn ? V.onAccent : V.text2)
            .padding(.horizontal, 11).padding(.vertical, 5)
            .background(isOn ? V.accent : V.surfaceHi, in: Capsule())
            .overlay(Capsule().strokeBorder(isOn ? .clear : V.line))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }
}

/// One of the account's games; opens its page on click.
struct OwnedGameCard: View {
    @EnvironmentObject var model: AppModel
    let game: OwnedGame
    @StateObject private var hover = HoverState()

    var body: some View {
        let entry = game.entry
        let profile = game.profile
        VStack(alignment: .leading, spacing: 8) {
            // Fixed square box with the art filled in (PSN art is square). The
            // image must not size the box: wide art would push cards into
            // their neighbours.
            Color.clear
                .aspectRatio(1, contentMode: .fit)
                .frame(maxWidth: .infinity)
                .overlay { StoreImage(url: game.imageURL ?? entry.coverURL) }
                .clipped()
                .contentShape(Rectangle())
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(hover.on ? V.accent.opacity(0.5) : V.line))
                .overlay(alignment: .topTrailing) { if profile != nil { EnhancedTag().padding(8) } }
                .overlay(alignment: .topLeading) {
                    HStack(spacing: 5) {
                        if model.installed(entry) != nil {
                            Image(systemName: "checkmark.circle.fill").font(.system(size: 13)).foregroundStyle(V.text)
                                .shadow(radius: 3).help("Installed on your PS5")
                        }
                        if game.platform == .ps4 {
                            Text("PS4").font(.system(size: 9, weight: .bold)).foregroundStyle(V.text)
                                .padding(.horizontal, 5).padding(.vertical, 2).background(.black.opacity(0.6), in: Capsule())
                        }
                    }
                    .padding(8)
                }
                .overlay(alignment: .bottom) {
                    if hover.on && model.installed(entry) != nil { PlayOnPS5Button(entry: entry).padding(10) }
                }
                .scaleEffect(hover.on ? 1.02 : 1)
                .animation(.easeOut(duration: 0.15), value: hover.on)
                .onTapGesture { model.openGame = game }
            Text(profile?.fullName ?? game.name).font(.system(size: 12, weight: .medium)).foregroundStyle(V.text2).lineLimit(2)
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
