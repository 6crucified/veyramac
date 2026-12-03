// SPDX-License-Identifier: GPL-3.0-only
// Everything PSN knows about one game, for its page in the Games tab:
//   * Store details from the catalog (publisher, release date, genres, age
//     rating, description, artwork, features), per title ID;
//   * the signed-in account's trophy progress for it.
// Endpoints as used by PSNAWP (catalog/v2/titles/{id}/concepts,
// trophy/v1/users/me/titles/trophyTitles). The catalog reply is not
// documented, so parsing takes what is there and skips what is not.
import Foundation
import PixelCore

public struct GameDetails: Sendable, Equatable {
    public var name: String?
    public var publisher: String?
    public var releaseDate: Date?
    public var genres: [String] = []
    /// Plain text (the Store sends HTML).
    public var description: String?
    /// The Store's one-line pitch (its SHORT description), plain text.
    public var shortDescription: String?
    public var minimumAge: Int?
    /// "PEGI 18", "ESRB Mature 17+"…
    public var rating: String?
    public var ratingDescriptors: [String] = []
    /// Store features ("1 player", "Online play optional", "PS5 Pro Enhanced"…).
    public var features: [String] = []
    /// Artwork by Store role (MASTER, GAMEHUB_COVER_ART, LOGO, FOUR_BY_THREE_BANNER, BACKGROUND…).
    public var images: [String: URL] = [:]
    public var screenshots: [URL] = []
    public var conceptID: String?
    /// Store star rating (out of 5) and how many ratings.
    public var stars: Double?
    public var ratingsCount: Int?
    /// The Store's default edition ("Ultimate Edition") and its price ("€99,99").
    public var edition: String?
    public var price: String?
    public var subGenres: [String] = []
    /// Accessibility options the Store lists, readable.
    public var accessibility: [String] = []
    public var videoCount = 0

    public var heroURL: URL? {
        images["GAMEHUB_COVER_ART"] ?? images["BACKGROUND_LAYER_ART"] ?? images["BACKGROUND"]
            ?? images["FOUR_BY_THREE_BANNER"] ?? images["MASTER"] ?? screenshots.first
    }
    public var logoURL: URL? { images["LOGO"] }
}

public struct TrophyProgress: Sendable, Equatable {
    public struct Rare: Sendable, Equatable {
        public var name: String
        public var detail: String?
        public var grade: String                   // bronze/silver/gold/platinum
        public var earnedRate: Double?             // % of players
        public var earned: Bool
        public var iconURL: URL?
    }
    public var progress: Int                       // percent
    public var earned: [String: Int]               // bronze/silver/gold/platinum
    public var defined: [String: Int]
    public var lastUpdated: Date?
    /// The account's rarest trophies for the game, as PSN picks them.
    public var rarest: [Rare] = []
    public var earnedTotal: Int { earned.values.reduce(0, +) }
    public var definedTotal: Int { defined.values.reduce(0, +) }
}

public enum PSNGameInfo {
    static let catalogBase = "https://m.np.playstation.com/api/catalog/v2/titles/"
    static let trophyURL = "https://m.np.playstation.com/api/trophy/v1/users/me/titles/trophyTitles"

    /// Store details in the Mac's language where the Store has it, else US English.
    /// (A language/region pair the Store doesn't sell in, like French in the
    /// US, comes back as an `errorCode` reply.)
    public static func details(titleID: String) async throws -> GameDetails {
        let region = Locale.current.region?.identifier ?? "US"
        let lang = Locale.current.language.languageCode?.identifier ?? "en"
        var tries: [(String, String)] = [(region, "\(lang)-\(region)")]
        if let home = homeRegion[lang], home != region { tries.append((home, "\(lang)-\(home)")) }
        tries.append(("US", "en-US"))
        var last: Error = ProviderError("PSN has no Store details for \(titleID)")
        for (country, language) in tries.reduce(into: [(String, String)](), { if !$0.contains(where: { $0 == $1 }) { $0.append($1) } }) {
            do { return try await details(titleID: titleID, country: country, language: language) } catch { last = error }
        }
        throw last
    }

    /// A region whose Store sells in that language.
    static let homeRegion = ["fr": "FR", "de": "DE", "es": "ES", "it": "IT", "nl": "NL", "pt": "PT", "ja": "JP", "ko": "KR",
                             "pl": "PL", "ru": "RU", "sv": "SE", "da": "DK", "fi": "FI", "nb": "NO", "tr": "TR", "zh": "HK", "en": "US"]

    static func details(titleID: String, country: String, language: String) async throws -> GameDetails {
        var c = URLComponents(string: catalogBase + titleID + "_00/concepts")!
        c.queryItems = [.init(name: "age", value: "99"), .init(name: "country", value: country), .init(name: "language", value: language)]
        let json = try await PSNLibrary.getJSON(c.url!, what: "game details")
        let concept = (json as? [[String: Any]])?.first ?? (json as? [String: Any])
        guard let concept, concept["errorCode"] == nil, concept["name"] != nil else {
            throw ProviderError("PSN has no Store details for \(titleID) in \(language)")
        }
        return parseConcept(concept)
    }

    /// The account's trophies for a game; nil when it has none (never played, or no trophies).
    public static func trophies(titleID: String) async throws -> TrophyProgress? {
        var c = URLComponents(string: trophyURL)!
        c.queryItems = [.init(name: "npTitleIds", value: titleID + "_00")]
        let json = try await PSNLibrary.get(c.url!, what: "trophies")
        return parseTrophies(json)
    }

    // MARK: parsing (pure, tested)

    static func parseTrophies(_ json: [String: Any]) -> TrophyProgress? {
        let titles = json["titles"] as? [[String: Any]] ?? []
        guard let t = titles.flatMap({ $0["trophyTitles"] as? [[String: Any]] ?? [] }).first else { return nil }
        func set(_ v: Any?) -> [String: Int] {
            var out: [String: Int] = [:]
            for (k, n) in v as? [String: Any] ?? [:] { if let n = n as? Int { out[k] = n } }
            return out
        }
        let rarest: [TrophyProgress.Rare] = (t["rarestTrophies"] as? [[String: Any]] ?? []).compactMap { r in
            guard let name = r["trophyName"] as? String else { return nil }
            let rate = (r["trophyEarnedRate"] as? String).flatMap(Double.init) ?? r["trophyEarnedRate"] as? Double
            return .init(name: name, detail: r["trophyDetail"] as? String, grade: r["trophyType"] as? String ?? "bronze",
                         earnedRate: rate, earned: r["earned"] as? Bool ?? false,
                         iconURL: (r["trophyIconUrl"] as? String).flatMap(URL.init(string:)))
        }
        return TrophyProgress(progress: t["progress"] as? Int ?? 0, earned: set(t["earnedTrophies"]), defined: set(t["definedTrophies"]),
                              lastUpdated: PSNLibrary.isoDate(t["lastUpdatedDateTime"]), rarest: rarest)
    }

    static func parseConcept(_ c: [String: Any]) -> GameDetails {
        var d = GameDetails()
        d.name = string(c["name"])
        d.publisher = string(c["publisherName"])
        d.conceptID = (c["id"] as? Int).map(String.init) ?? string(c["id"])
        d.minimumAge = c["minimumAge"] as? Int
        let product = c["defaultProduct"] as? [String: Any] ?? [:]
        if let r = c["releaseDate"] as? [String: Any] { d.releaseDate = PSNLibrary.isoDate(r["date"] ?? r["value"]) }
        else { d.releaseDate = PSNLibrary.isoDate(c["releaseDate"]) }
        if d.releaseDate == nil { d.releaseDate = PSNLibrary.isoDate(product["releaseDate"]) }
        if let s = (c["starRating"] ?? product["starRating"]) as? [String: Any] {
            d.stars = (s["score"] as? NSNumber)?.doubleValue
            d.ratingsCount = (s["total"] as? NSNumber)?.intValue
        }
        d.edition = string((product["edition"] as? [String: Any])?["name"])
        d.price = string((product["skus"] as? [[String: Any]])?.first?["displayPrice"])
        d.subGenres = strings(c["localizedSubGenres"])
        if d.publisher == nil { d.publisher = string(product["leadPublisherName"]) }
        d.accessibility = (c["accessibilityNotices"] as? [[String: Any]] ?? product["accessibilityNotices"] as? [[String: Any]] ?? [])
            .filter { ($0["value"] as? Bool) != false && string($0["value"]) != "false" }
            .compactMap { string($0["type"]).map(readable) }
        d.videoCount = ((c["media"] as? [String: Any])?["videos"] as? [Any])?.count ?? 0

        // Genres: localized names when there are any, else the raw codes made readable.
        let localized = strings(c["localizedGenres"])
        d.genres = localized.isEmpty ? strings(c["genres"]).map(readable) : localized
        if d.genres.isEmpty { d.genres = strings(c["subGenres"]).map(readable) }

        // Descriptions ({type: SHORT/LONG/…, value: HTML}), HTML stripped.
        let descs: [(type: String, text: String)] = (c["descriptions"] as? [[String: Any]] ?? []).compactMap { e in
            guard let v = e["desc"] as? String ?? e["value"] as? String ?? e["text"] as? String else { return nil }
            let t = plainText(v)
            return t.isEmpty ? nil : ((e["type"] as? String ?? "").uppercased(), t)
        }
        let prose = descs.filter { !$0.type.contains("COPYRIGHT") && !$0.type.contains("LEGAL") }
        d.description = (prose.first { $0.type == "LONG" } ?? prose.max { $0.text.count < $1.text.count })?.text
        d.shortDescription = prose.first { $0.type == "SHORT" }?.text
            ?? d.description.map(firstSentence)

        // Age rating.
        if let r = (c["contentRating"] as? [String: Any]).flatMap({ $0.isEmpty ? nil : $0 }) ?? product["contentRating"] as? [String: Any] {
            let authority = string(r["authority"])
            let desc = string(r["description"]) ?? string(r["name"]).map(readable)
            // "PEGI 18" already names its authority.
            d.rating = (desc.map { d in authority.map { d.hasPrefix($0) } ?? true } ?? false ? desc : [authority, desc].compactMap { $0 }.joined(separator: " ").nonEmpty)
            d.ratingDescriptors = ((r["descriptors"] as? [[String: Any]] ?? []) + (r["interactiveElements"] as? [[String: Any]] ?? []))
                .compactMap { string($0["description"]) ?? string($0["name"]).map(readable) }
        }

        // Features / compatibility notices ({type, value}).
        d.features = (c["compatibilityNotices"] as? [[String: Any]] ?? []).compactMap(feature)

        // Artwork.
        let media = c["media"] as? [String: Any] ?? [:]
        let images = (media["images"] as? [[String: Any]] ?? []) + ((c["localizedMedia"] as? [String: Any])?["images"] as? [[String: Any]] ?? [])
        for img in images {
            guard let type = string(img["type"] ?? img["role"]), let url = string(img["url"]).flatMap(URL.init(string:)) else { continue }
            if type == "SCREENSHOT" { d.screenshots.append(url) } else if d.images[type] == nil { d.images[type] = url }
        }
        return d
    }

    static func feature(_ n: [String: Any]) -> String? {
        guard let type = string(n["type"]) else { return nil }
        let v = n["value"]
        // JSON true/false arrive as NSNumber, which also casts to Int: check for booleans first.
        let value: String?
        if let b = v as? NSNumber, CFGetTypeID(b) == CFBooleanGetTypeID() { value = b.boolValue ? "true" : "false" }
        else { value = (v as? Int).map(String.init) ?? string(v) }
        switch type {
        case "NO_OF_PLAYERS": return value.map { $0 == "1" ? "1 player" : "\($0) players" }
        case "NO_OF_ONLINE_PLAYERS", "NO_OF_NETWORK_PLAYERS": return value.map { "\($0) online players" }
        case "OFFLINE_PLAY_MODE": return value == "true" || value == nil ? "Playable offline" : nil
        case "ONLINE_PLAY_MODE": return value == "REQUIRED" ? "Online play required" : value == "OPTIONAL" ? "Online play optional" : "Online play"
        case "IN_GAME_PURCHASES": return value == "false" ? nil : "In-game purchases"
        case "PS5_VIBRATION", "VIBRATION_FUNCTION_REQUIRED": return "Vibration"
        case "PS5_TRIGGER_EFFECT", "TRIGGER_EFFECT": return "Adaptive triggers"
        case "PS5_PRO_ENHANCED": return "PS5 Pro Enhanced"
        case "REMOTE_PLAY_SUPPORTED": return value == "false" ? nil : "Remote Play"
        case "PS_PLUS_REQUIRED", "ONLINE_PLAY_PS_PLUS_REQUIRED": return value == "false" ? nil : "PS Plus for online play"
        case "VR_SUPPORT", "PSVR2_SUPPORT", "PS_VR2_SUPPORT": return value == "false" ? nil : "PS VR2"
        default:
            let label = readable(type)
            return value.map { $0 == "true" ? label : $0 == "false" ? nil : "\(label): \(readable($0))" } ?? label
        }
    }

    // MARK: helpers

    /// First sentence of a text (up to the first ". ", "! " or "? ", or line break).
    static func firstSentence(_ s: String) -> String {
        let line = s.components(separatedBy: "\n").first { !$0.trimmingCharacters(in: .whitespaces).isEmpty } ?? s
        if let r = line.range(of: #"[.!?](\s|$)"#, options: .regularExpression) { return String(line[..<r.upperBound]).trimmingCharacters(in: .whitespaces) }
        return line
    }

    static func string(_ v: Any?) -> String? {
        if let s = v as? String { return s.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty }
        if let d = v as? [String: Any] { return string(d["value"] ?? d["name"] ?? d["text"]) }
        return nil
    }

    static func strings(_ v: Any?) -> [String] { (v as? [Any] ?? []).compactMap(string) }

    /// "ACTION_ADVENTURE" → "Action Adventure".
    static func readable(_ code: String) -> String {
        guard code == code.uppercased(), code.contains(where: \.isLetter) else { return code }
        return code.replacingOccurrences(of: "_", with: " ").lowercased().capitalized
    }

    /// Store HTML → plain text with line breaks kept.
    static func plainText(_ html: String) -> String {
        var s = html.replacingOccurrences(of: #"<br\s*/?>"#, with: "\n", options: [.regularExpression, .caseInsensitive])
            .replacingOccurrences(of: #"</p>|</li>"#, with: "\n", options: [.regularExpression, .caseInsensitive])
            .replacingOccurrences(of: #"<li[^>]*>"#, with: "• ", options: [.regularExpression, .caseInsensitive])
            .replacingOccurrences(of: #"<[^>]+>"#, with: "", options: .regularExpression)
        for (e, c) in [("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&apos;", "'"), ("&nbsp;", " "), ("&rsquo;", "’"), ("&lsquo;", "‘"), ("&rdquo;", "”"), ("&ldquo;", "“"), ("&mdash;", "—"), ("&ndash;", "–"), ("&hellip;", "…"), ("&reg;", "®"), ("&trade;", "™"), ("&copy;", "©")] {
            s = s.replacingOccurrences(of: e, with: c)
        }
        return s.replacingOccurrences(of: #"\n{3,}"#, with: "\n\n", options: .regularExpression).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

extension String {
    var nonEmpty: String? { isEmpty ? nil : self }
}
