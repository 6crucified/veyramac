// SPDX-License-Identifier: GPL-3.0-only
// The linked account's own games, for the Games tab.
//
// Two PSN lists, merged by title ID, with the same PlayStation App sign-in as
// PSNPresence:
//   * purchases (entitlements): every game the account bought or claimed,
//     played or not, but not disc copies;
//   * played titles (gamelist): every PS4/PS5 game the account has started,
//     disc copies included, with play time.
// Endpoints as used by the community PSNAWP library (isFakeAccount/psnawp);
// Sony does not publish them.
import Foundation
import PixelCore

public struct OwnedGame: Sendable, Hashable, Identifiable {
    public enum Platform: String, Sendable { case ps5 = "PS5", ps4 = "PS4" }
    public var id: String { titleID }
    /// PPSA01547 / CUSA01234 (no _00 suffix).
    public var titleID: String
    public var name: String
    public var platform: Platform
    public var imageURL: URL?
    /// Bought or claimed on the account (false: only known from play history, e.g. a disc).
    public var purchased = false
    /// When it was bought or claimed.
    public var purchaseDate: Date?
    /// Claimed through a subscription (PS Plus); playable while subscribed.
    public var viaSubscription = false
    public var firstPlayed: Date?
    public var lastPlayed: Date?
    public var playCount: Int?
    /// Seconds.
    public var playTime: TimeInterval?

    public init(titleID: String, name: String, platform: Platform, imageURL: URL? = nil, purchased: Bool = false,
                lastPlayed: Date? = nil, playCount: Int? = nil, playTime: TimeInterval? = nil) {
        self.titleID = titleID; self.name = name; self.platform = platform; self.imageURL = imageURL
        self.purchased = purchased; self.lastPlayed = lastPlayed; self.playCount = playCount; self.playTime = playTime
    }
}

public enum PSNLibrary {
    static let entitlementsURL = "https://m.np.playstation.com/api/entitlement/v2/users/me/internal/entitlements"
    static let playedURL = "https://m.np.playstation.com/api/gamelist/v2/users/me/titles"

    /// Everything the account owns or has played, most recently played first,
    /// then by name. Fails only when both lists fail.
    public static func games() async throws -> [OwnedGame] {
        async let bought = Result { try await purchased() }
        async let played = Result { try await playedTitles() }
        let (b, p) = await (bought, played)
        switch (b, p) {
        case (.failure(let e), .failure): throw e
        default: return merge(purchased: (try? b.get()) ?? [], played: (try? p.get()) ?? [])
        }
    }

    // MARK: lists

    static func purchased() async throws -> [OwnedGame] {
        var out: [OwnedGame] = []
        var offset = 0
        let limit = 200
        while true {
            var c = URLComponents(string: entitlementsURL)!
            c.queryItems = [
                .init(name: "entitlementType", value: "1,2,3,4,5"),
                .init(name: "fields", value: "titleMeta,gameMeta,conceptMeta,rewardMeta"),
                .init(name: "gameMetaPackageType", value: "PSGD,PS4GD"),
                .init(name: "limit", value: String(limit)),
                .init(name: "offset", value: String(offset)),
            ]
            let json = try await get(c.url!, what: "purchases")
            let list = json["entitlements"] as? [[String: Any]] ?? []
            out += parseEntitlements(list)
            offset += list.count
            let total = json["totalResults"] as? Int ?? 0
            if list.isEmpty || offset >= total || offset >= 5000 { break }
        }
        return out
    }

    static func playedTitles() async throws -> [OwnedGame] {
        var out: [OwnedGame] = []
        var offset = 0
        while true {
            var c = URLComponents(string: playedURL)!
            c.queryItems = [.init(name: "categories", value: "ps4_game,ps5_native_game"),
                            .init(name: "limit", value: "200"), .init(name: "offset", value: String(offset))]
            let json = try await get(c.url!, what: "play history")
            out += parsePlayed(json["titles"] as? [[String: Any]] ?? [])
            guard let next = json["nextOffset"] as? Int, next > offset, next < 5000 else { break }
            offset = next
        }
        return out
    }

    // MARK: parsing (pure, tested)

    /// Base title ID ("PPSA01547_00" → "PPSA01547"), nil for anything that is not a PS4/PS5 game.
    static func baseTitleID(_ s: String?) -> String? {
        guard let s, let r = s.range(of: #"^(PPSA|CUSA)\d{5}"#, options: .regularExpression) else { return nil }
        return String(s[r])
    }

    static func parseEntitlements(_ list: [[String: Any]]) -> [OwnedGame] {
        return list.compactMap { e in
            if (e["activeFlag"] as? Bool) == false { return nil }          // expired (PS Plus ended, refunded)
            let title = e["titleMeta"] as? [String: Any]
            let game = e["gameMeta"] as? [String: Any]
            let concept = e["conceptMeta"] as? [String: Any]
            guard let id = baseTitleID(title?["titleId"] as? String) else { return nil }
            let name = (title?["name"] as? String) ?? (game?["name"] as? String) ?? (concept?["name"] as? String) ?? id
            let image = (title?["imageUrl"] as? String) ?? (game?["iconUrl"] as? String) ?? (concept?["iconUrl"] as? String)
            var g = OwnedGame(titleID: id, name: name.trimmingCharacters(in: .whitespaces),
                              platform: id.hasPrefix("PPSA") ? .ps5 : .ps4,
                              imageURL: image.flatMap(URL.init(string:)), purchased: true)
            g.purchaseDate = isoDate(e["activeDate"])
            // rewardServiceType: 0 = bought; anything else = a subscription reward (PS Plus).
            let reward = (e["rewardMeta"] as? [String: Any])?["rewardServiceType"]
            let rewarded = (reward as? Int).map { $0 != 0 } ?? (reward as? String).map { !$0.isEmpty && $0 != "0" && $0 != "NONE" } ?? false
            g.viaSubscription = (e["isSubscription"] as? Bool) == true || rewarded
            return g
        }
    }

    /// PSN timestamps, with or without fractional seconds.
    static func isoDate(_ v: Any?) -> Date? {
        guard let s = v as? String else { return nil }
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return iso.date(from: s) ?? ISO8601DateFormatter().date(from: s)
    }

    static func parsePlayed(_ list: [[String: Any]]) -> [OwnedGame] {
        let date = isoDate
        return list.compactMap { t in
            guard let id = baseTitleID(t["titleId"] as? String), let name = t["name"] as? String else { return nil }
            let platform: OwnedGame.Platform = (t["category"] as? String) == "ps4_game" ? .ps4
                : (t["category"] as? String) == "ps5_native_game" ? .ps5 : (id.hasPrefix("PPSA") ? .ps5 : .ps4)
            var g = OwnedGame(titleID: id, name: name.trimmingCharacters(in: .whitespaces), platform: platform,
                              imageURL: (t["imageUrl"] as? String).flatMap(URL.init(string:)),
                              lastPlayed: date(t["lastPlayedDateTime"]), playCount: t["playCount"] as? Int,
                              playTime: duration(t["playDuration"] as? String))
            g.firstPlayed = date(t["firstPlayedDateTime"])
            return g
        }
    }

    /// ISO 8601 duration as PSN writes it ("PT243H18M48S", "P1DT2H") → seconds.
    static func duration(_ s: String?) -> TimeInterval? {
        guard let s, s.hasPrefix("P") else { return nil }
        var total: TimeInterval = 0
        var number = ""
        var inTime = false
        for ch in s.dropFirst() {
            switch ch {
            case "T": inTime = true
            case "0"..."9", ".": number.append(ch)
            default:
                let v = Double(number) ?? 0
                number = ""
                switch (ch, inTime) {
                case ("D", false): total += v * 86400
                case ("H", true): total += v * 3600
                case ("M", true): total += v * 60
                case ("S", true): total += v
                default: break
                }
            }
        }
        return total
    }

    /// One entry per game: purchases and play history joined by title ID; a
    /// game owned on both PS4 and PS5 (same name) shows once, as PS5.
    static func merge(purchased: [OwnedGame], played: [OwnedGame]) -> [OwnedGame] {
        var byID: [String: OwnedGame] = [:]
        for g in purchased where byID[g.titleID] == nil { byID[g.titleID] = g }
        for p in played {
            if var g = byID[p.titleID] {
                g.lastPlayed = p.lastPlayed; g.playCount = p.playCount; g.playTime = p.playTime; g.firstPlayed = p.firstPlayed
                if g.imageURL == nil { g.imageURL = p.imageURL }
                byID[p.titleID] = g
            } else {
                byID[p.titleID] = p
            }
        }
        var byName: [String: OwnedGame] = [:]
        for g in byID.values {
            // "Grand Theft Auto V (PS5™)" and "(PS4™)" are one game.
            let k = GameNames.normalize(g.name).replacingOccurrences(of: " ps5 ", with: " ").replacingOccurrences(of: " ps4 ", with: " ")
            guard let other = byName[k] else { byName[k] = g; continue }
            var keep = g.platform == .ps5 && other.platform == .ps4 ? g : other.platform == .ps5 && g.platform == .ps4 ? other
                : (g.lastPlayed ?? .distantPast) > (other.lastPlayed ?? .distantPast) ? g : other
            let drop = keep.titleID == g.titleID ? other : g
            keep.purchased = keep.purchased || drop.purchased
            keep.playTime = [keep.playTime, drop.playTime].compactMap { $0 }.reduce(nil) { ($0 ?? 0) + $1 }
            keep.playCount = [keep.playCount, drop.playCount].compactMap { $0 }.reduce(nil) { ($0 ?? 0) + $1 }
            if (drop.lastPlayed ?? .distantPast) > (keep.lastPlayed ?? .distantPast) { keep.lastPlayed = drop.lastPlayed }
            if let f = drop.firstPlayed, f < (keep.firstPlayed ?? .distantFuture) { keep.firstPlayed = f }
            if keep.purchaseDate == nil { keep.purchaseDate = drop.purchaseDate }
            byName[k] = keep
        }
        return byName.values.sorted {
            switch ($0.lastPlayed, $1.lastPlayed) {
            case let (a?, b?) where a != b: return a > b
            case (_?, nil): return true
            case (nil, _?): return false
            default: return $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending
            }
        }
    }

    // MARK: HTTP

    static func get(_ url: URL, what: String) async throws -> [String: Any] {
        try await getJSON(url, what: what) as? [String: Any] ?? [:]
    }

    /// Authorized GET. With PIXEL_DUMP_PSN=<dir>, also writes the raw reply there (development).
    static func getJSON(_ url: URL, what: String) async throws -> Any {
        var req = URLRequest(url: url, timeoutInterval: 20)
        req.setValue("Bearer \(try await PSNPresence.accessToken())", forHTTPHeaderField: "Authorization")
        let (data, resp) = try await URLSession.shared.data(for: req)
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        if let dir = ProcessInfo.processInfo.environment["PIXEL_DUMP_PSN"] {
            let name = what.replacingOccurrences(of: " ", with: "-") + "-" + String(UInt32(truncatingIfNeeded: url.absoluteString.hashValue))
            try? data.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name + ".json"))
        }
        guard (200..<300).contains(code), let json = try? JSONSerialization.jsonObject(with: data) else {
            throw ProviderError("PSN \(what) unavailable (HTTP \(code))")
        }
        return json
    }
}

private extension Result where Failure == Error {
    init(_ body: () async throws -> Success) async {
        do { self = .success(try await body()) } catch { self = .failure(error) }
    }
}
