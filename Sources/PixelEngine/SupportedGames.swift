// SPDX-License-Identifier: GPL-3.0-only
// Supported ("Enhanced") games: titles Pixel has a tuned profile for, and
// the logic that decides which game is on screen.
//
// Motion stays at Balanced: with MetalFX it only guides the interpolator,
// and Quality motion overloaded an M3 Air during GTA VI free-roam (motion
// > 20 ms, forced quality drop and a pipeline rebuild mid-game).
//
// A profile is a tuned set of engine settings for how that game looks and
// moves (camera speed, HUD, frame-rate cap), applied on top of the user's
// settings while the game is detected and dropped when it is not.
import Foundation
import PixelCore
import PixelGPU
import PixelInput

public struct GameProfile: Sendable, Hashable, Identifiable {
    public var id: String { key }
    public let key: String
    public let fullName: String
    /// Other ways people (and file names) write it.
    public let aliases: [String]
    /// PS5 title IDs (US Store; other regions use other IDs, names cover those).
    public let titleIDs: Set<String>
    /// One line on what the profile changes, for the UI.
    public let summary: String
    public let tuning: Tuning

    public struct Tuning: Sendable, Hashable {
        public var generator: FrameGenerator
        public var quality: QualityMode
        public var latency: LatencyMode
        public var frameGeneration: FrameGenerationMode
        public var removeRepeats = true
    }

    /// Normalized names this profile answers to.
    var keys: [String] { ([fullName] + aliases).map { GameNames.normalize($0) } }
}

public enum SupportedGames {
    public static let all: [GameProfile] = [
        GameProfile(
            key: "gta6", fullName: "Grand Theft Auto VI",
            aliases: ["GTA VI", "GTA 6", "GTA6", "GTAVI", "Grand Theft Auto 6"],
            titleIDs: ["PPSA01547"],
            summary: "30 fps open world with fast driving and a busy HUD: MetalFX midpoints guided by Balanced motion, always on.",
            tuning: .init(generator: .metalFX, quality: .balanced, latency: .balanced, frameGeneration: .on)),
        GameProfile(
            key: "007fl", fullName: "007 First Light",
            aliases: ["007: First Light", "007 FirstLight", "Bond First Light"],
            titleIDs: ["PPSA11386"],
            summary: "Cinematic third-person action: MetalFX midpoints guided by Balanced motion.",
            tuning: .init(generator: .metalFX, quality: .balanced, latency: .balanced, frameGeneration: .auto)),
        GameProfile(
            key: "msm2", fullName: "Marvel's Spider-Man 2",
            aliases: ["Marvel’s Spider-Man 2", "Spider-Man 2", "Spiderman 2", "SpiderMan2", "Spider Man 2"],
            titleIDs: ["PPSA03016"],
            summary: "Very fast web-swinging: MetalFX with Balanced motion; pass-through when the game runs its 60 fps mode.",
            tuning: .init(generator: .metalFX, quality: .balanced, latency: .balanced, frameGeneration: .auto)),
    ]

    /// Store entries (US Store art) for the Enhanced games, so their real logos
    /// show without loading the catalog. Pinned into `GameCatalog` at launch.
    public static let storeEntries: [GameEntry] = {
        func u(_ s: String) -> URL? { URL(string: "https://image.api.playstation.com/vulcan/ap/rnd/" + s) }
        return [
            GameEntry(id: "EP1004-PPSA01547_00-GTAVISTANDARD001", name: "Grand Theft Auto VI", titleID: "PPSA01547",
                      logoURL: u("202606/2315/939d117f7c92cfdd07f93a1474b0eb0c196b32514007a4d6.png"),
                      coverURL: u("202606/1818/2ebe6fa868c682fcd3d7c5bc866bc95697c02aa4c8f16dc2.jpg"),
                      bannerURL: u("202606/1818/e63f579c61876bb569825f90a925245a9a76fb398663926e.jpg"), kind: "Game Bundle"),
            GameEntry(id: "EP3969-PPSA11386_00-007FIRSTLIGHT000", name: "007 First Light", titleID: "PPSA11386",
                      logoURL: u("202507/0215/05536b7400a29dce7d1ff70658ecd47d82782493dbfc1134.png"),
                      coverURL: u("202507/0215/f54f11bcf773a3bcace540344dc12154973f53d3490b93fc.png"),
                      bannerURL: u("202507/0215/6f46c5453eed7810945ab46d64a15cb634cca0e867c4c0ff.png"), kind: "Full Game"),
            GameEntry(id: "UP9000-PPSA03016_00-MARVELSPIDERMAN2", name: "Marvel’s Spider-Man 2", titleID: "PPSA03016",
                      logoURL: u("202306/1219/7efc65605ba3d2fbeb1334beb6ec902121f3e9a6aa509e38.png"),
                      coverURL: u("202306/1219/60eca3ac155247e21850c7d075d01ebf0f3f5dbf19ccd2a1.jpg"),
                      bannerURL: u("202306/1219/2028edeaf4c0b60142550a3d6e024b6009853ceb9f51591e.jpg"), kind: "Full Game"),
        ]
    }()

    public static func profile(titleID: String?, name: String?) -> GameProfile? {
        if let t = titleID?.uppercased(), let p = all.first(where: { $0.titleIDs.contains(t) }) { return p }
        // Store entries resolved from the title ID carry the canonical name.
        if let t = titleID, let e = GameCatalog.shared.entry(titleID: t), let p = profile(name: e.name) { return p }
        return name.flatMap(profile(name:))
    }

    public static func profile(name: String) -> GameProfile? {
        let n = GameNames.normalize(name)
        return all.first { $0.keys.contains(n) }
            ?? all.first { p in p.keys.contains { n.hasPrefix($0) && n.count - $0.count <= 24 } }   // "Grand Theft Auto VI PS5"
    }

    /// Longest alias found as whole words in a file name.
    public static func profile(fileName: String) -> GameProfile? {
        let f = GameNames.normalize(fileName: fileName)
        var best: (GameProfile, Int)?
        for p in all { for k in p.keys where f.contains(k) && k.count > (best?.1 ?? 0) { best = (p, k.count) } }
        return best?.0
    }
}

/// The game on screen and how Pixel knows.
public struct DetectedGame: Sendable, Equatable {
    public enum Source: String, Sendable { case console = "Reported by the console", psn = "From your PSN status", fileName = "From the file name", manual = "Chosen by you" }
    public var name: String
    public var entry: GameEntry?
    public var profile: GameProfile?
    public var source: Source
    public var isEnhanced: Bool { profile != nil }

    public static func == (a: Self, b: Self) -> Bool { a.name == b.name && a.entry?.id == b.entry?.id && a.source == b.source }

    /// From the account's PSN presence.
    public static func fromPresence(_ p: PresenceGame) -> DetectedGame? {
        guard var g = fromConsole(titleID: p.titleID, name: p.name) else { return nil }
        g.source = .psn
        if g.entry == nil { g.entry = GameEntry(id: p.titleID, name: p.name, titleID: p.titleID, coverURL: p.iconURL) }
        return g
    }

    /// From the console's running-app fields (Remote Play).
    public static func fromConsole(titleID: String?, name: String?) -> DetectedGame? {
        guard titleID != nil || name != nil else { return nil }
        let entry = titleID.flatMap(GameCatalog.shared.entry(titleID:)) ?? name.flatMap(GameCatalog.shared.entry(name:))
        let profile = SupportedGames.profile(titleID: titleID, name: entry?.name ?? name)
        let shown = profile?.fullName ?? entry?.name ?? name ?? titleID!
        return DetectedGame(name: shown, entry: entry ?? profile.flatMap { GameCatalog.shared.entry(name: $0.fullName) }, profile: profile, source: .console)
    }

    /// From a video file's name.
    public static func fromFile(_ path: String) -> DetectedGame? {
        let file = (path as NSString).lastPathComponent
        if let p = SupportedGames.profile(fileName: file) {
            return DetectedGame(name: p.fullName, entry: GameCatalog.shared.entry(name: p.fullName), profile: p, source: .fileName)
        }
        guard let e = GameCatalog.shared.entry(fileName: file) else { return nil }
        return DetectedGame(name: e.name, entry: e, profile: SupportedGames.profile(name: e.name), source: .fileName)
    }

    public static func manual(_ e: GameEntry) -> DetectedGame {
        DetectedGame(name: e.name, entry: e, profile: SupportedGames.profile(titleID: e.titleID, name: e.name), source: .manual)
    }

    public static func manual(_ p: GameProfile) -> DetectedGame {
        DetectedGame(name: p.fullName, entry: GameCatalog.shared.entry(name: p.fullName), profile: p, source: .manual)
    }
}

extension EngineSettings {
    /// The user's settings with a game's tuned profile on top.
    public func enhanced(for profile: GameProfile?) -> EngineSettings {
        guard let t = profile?.tuning else { return self }
        var s = self
        s.generator = t.generator == .metalFX && !PerformanceTest.metalFXAvailable ? .opticalFlow : t.generator
        s.quality = t.quality
        s.latencyMode = t.latency
        if s.frameGeneration != .off { s.frameGeneration = t.frameGeneration }
        s.removeRepeats = t.removeRepeats
        return s
    }
}
