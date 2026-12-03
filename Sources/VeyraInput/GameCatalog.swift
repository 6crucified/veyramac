// SPDX-License-Identifier: GPL-3.0-only
// PS5 game catalog and "which game is this" matching.
//
// Catalog: the PlayStation Store's public web API (the GraphQL endpoint
// store.playstation.com itself uses; no sign-in), category "PS5 games",
// all product classes. Each product carries its PS5 title ID inside its product
// ID (UP9000-PPSA03016_00-…) and the Store's artwork, including the game's
// official transparent LOGO. The list loads in chunks of 60 as the Games
// grid scrolls; nothing is downloaded up front. Enhanced games are pinned
// with their Store art so they resolve without any loading.
//
// Detection, best first:
//   1. Remote Play: the console's discovery reply names the running app
//      (running-app-titleid / running-app-name) — exact.
//   2. Video files: the file name, matched against known names and aliases.
//   3. Anything else (capture cards): the user picks the game.
import Foundation
import VeyraCore

public struct GameEntry: Codable, Hashable, Identifiable, Sendable {
    public var id: String              // Store product ID
    public var name: String
    public var titleID: String?        // PPSA01234 / CUSA01234
    public var logoURL: URL?
    public var coverURL: URL?          // portrait art for the catalog grid
    public var bannerURL: URL?         // 4:3 art
    public var kind: String?           // "Full Game", "Game Bundle", "Premium Edition", …

    public init(id: String, name: String, titleID: String? = nil, logoURL: URL? = nil, coverURL: URL? = nil,
                bannerURL: URL? = nil, kind: String? = nil) {
        self.id = id; self.name = name; self.titleID = titleID
        self.logoURL = logoURL; self.coverURL = coverURL; self.bannerURL = bannerURL; self.kind = kind
    }
}

public enum GameNames {
    /// Lower-case, symbols (™ ® © : - ' …) to spaces, single spaces, padded
    /// with spaces so `contains(" x ")` matches whole words only.
    public static func normalize(_ s: String) -> String {
        let folded = s.folding(options: [.diacriticInsensitive, .caseInsensitive, .widthInsensitive], locale: nil).lowercased()
        var out = ""
        var space = true
        for ch in folded.unicodeScalars {
            if CharacterSet.alphanumerics.contains(ch) && ch.isASCII {
                out.unicodeScalars.append(ch); space = false
            } else if !space {
                out.append(" "); space = true
            }
        }
        return " " + out.trimmingCharacters(in: .whitespaces) + " "
    }

    /// PS title ID inside a Store product ID ("UP9000-PPSA03016_00-…" → "PPSA03016").
    public static func titleID(fromProductID id: String) -> String? {
        guard let r = id.range(of: #"(PPSA|CUSA)\d{5}"#, options: .regularExpression) else { return nil }
        return String(id[r])
    }

    /// File name → words ("GTA_VI_gameplay-1080p.mp4" → " gta vi gameplay 1080p ").
    public static func normalize(fileName: String) -> String {
        normalize((fileName as NSString).deletingPathExtension)
    }
}

public final class GameCatalog: @unchecked Sendable {
    public static let shared = GameCatalog()
    /// Games per Store request (one screenful or two of the grid).
    public static let pageSize = 60

    private let lock = NSLock()
    private var games_: [GameEntry] = []
    private var index: [String: Int] = [:]          // normalized name -> position in games_
    private var byTitle: [String: GameEntry] = [:]
    private var pinned: [GameEntry] = []            // known up front (Enhanced games)
    private var nextOffset = 0
    private var total_: Int?
    private var loading = false

    /// Games loaded so far, newest release first.
    public var games: [GameEntry] { lock.lock(); defer { lock.unlock() }; return games_ }
    /// Size of the Store's PS5 list (known after the first page).
    public var total: Int? { lock.lock(); defer { lock.unlock() }; return total_ }
    public var reachedEnd: Bool { lock.lock(); defer { lock.unlock() }; return total_.map { nextOffset >= $0 } ?? false }

    private static let endpoint = URL(string: "https://web.np.playstation.com/api/graphql/v1/op")!
    /// Store category "PS5 games" and the persisted query store.playstation.com uses to list it.
    private static let ps5Category = "d71e8e6d-0940-4e03-bd02-404fc7d31a31"
    private static let gridQueryHash = "4ce7d410a4db2c8b635a48c1dcec375906ff63b19dadd87e073f8fd0c0481d35"

    public init() {}

    /// Entries that must resolve without loading the catalog (logos for Enhanced games).
    public func pin(_ entries: [GameEntry]) {
        lock.lock(); defer { lock.unlock() }
        pinned = entries
        for e in entries { if let t = e.titleID { byTitle[t] = e } }
    }

    /// Loads the next chunk of the list. Returns how many new games it added
    /// (0 at the end, or when a load is already running).
    @discardableResult
    public func loadNextPage() async throws -> Int {
        let offset: Int? = lock.withLock {
            if loading || (total_.map { nextOffset >= $0 } ?? false) { return nil }
            loading = true
            return nextOffset
        }
        guard let offset else { return 0 }
        do {
            let (page, count) = try await fetchPage(offset: offset, size: Self.pageSize)
            return lock.withLock {
                loading = false
                total_ = count
                nextOffset = page.isEmpty ? count : offset + Self.pageSize
                return page.reduce(0) { $0 + (merge($1) ? 1 : 0) }
            }
        } catch {
            lock.withLock { loading = false }
            throw error
        }
    }

    /// One entry per game name; the plain full game wins over bundles of the same name.
    private func merge(_ g: GameEntry) -> Bool {
        let rank: (GameEntry) -> Int = { $0.kind == "Full Game" ? 0 : $0.kind == "Premium Edition" ? 1 : 2 }
        if let t = g.titleID, byTitle[t] == nil || (rank(g) < rank(byTitle[t]!) && !pinned.contains { $0.titleID == t }) { byTitle[t] = g }
        let k = GameNames.normalize(g.name)
        if let i = index[k] {
            if rank(g) < rank(games_[i]) { games_[i] = g }
            return false
        }
        index[k] = games_.count
        games_.append(g)
        return true
    }

    private func fetchPage(offset: Int, size: Int) async throws -> ([GameEntry], Int) {
        let body: [String: Any] = [
            "operationName": "categoryGridRetrieve",
            "variables": [
                "id": Self.ps5Category,
                "pageArgs": ["size": size, "offset": offset],
                "sortBy": ["name": "productReleaseDate", "isAscending": false],
                // No class filter: some publishers (Rockstar…) sell only bundles / editions.
                "filterBy": [] as [String],
                "facetOptions": [] as [String],
            ] as [String: Any],
            "extensions": ["persistedQuery": ["version": 1, "sha256Hash": Self.gridQueryHash]],
        ]
        var req = URLRequest(url: Self.endpoint, timeoutInterval: 30)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "content-type")
        req.setValue("en-US", forHTTPHeaderField: "x-psn-store-locale-override")
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard (resp as? HTTPURLResponse)?.statusCode == 200 else {
            throw ProviderError("PlayStation Store answered HTTP \((resp as? HTTPURLResponse)?.statusCode ?? 0)")
        }
        guard let root = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let grid = (root["data"] as? [String: Any])?["categoryGridRetrieve"] as? [String: Any] else {
            throw ProviderError("Unexpected PlayStation Store response")
        }
        let info = grid["pageInfo"] as? [String: Any]
        let products = grid["products"] as? [[String: Any]] ?? []
        let entries: [GameEntry] = products.compactMap { p in
            guard let id = p["id"] as? String, let name = p["name"] as? String else { return nil }
            var media: [String: URL] = [:]
            for m in p["media"] as? [[String: Any]] ?? [] {
                guard let role = m["role"] as? String, media[role] == nil,
                      (m["type"] as? String) == "IMAGE", let u = (m["url"] as? String).flatMap(URL.init(string:)) else { continue }
                media[role] = u
            }
            return GameEntry(id: id, name: name.trimmingCharacters(in: .whitespaces), titleID: GameNames.titleID(fromProductID: id),
                             logoURL: media["LOGO"],
                             coverURL: media["PORTRAIT_BANNER"] ?? media["GAMEHUB_COVER_ART"] ?? media["EDITION_KEY_ART"],
                             bannerURL: media["FOUR_BY_THREE_BANNER"] ?? media["EDITION_KEY_ART"],
                             kind: p["localizedStoreDisplayClassification"] as? String)
        }
        return (entries, info?["totalCount"] as? Int ?? offset + entries.count)
    }

    // MARK: lookup (pinned entries + whatever has been loaded)

    public func entry(titleID: String) -> GameEntry? { lock.lock(); defer { lock.unlock() }; return byTitle[titleID.uppercased()] }

    public func entry(name: String) -> GameEntry? {
        let k = GameNames.normalize(name)
        lock.lock(); defer { lock.unlock() }
        if let p = pinned.first(where: { GameNames.normalize($0.name) == k }) { return p }
        if let i = index[k] { return games_[i] }
        // Store names sometimes carry a suffix the console omits (" PS4 & PS5", " – Standard Edition").
        return games_.first { let n = GameNames.normalize($0.name); return n.hasPrefix(k) && n.count - k.count <= 24 }
    }

    /// Longest loaded game name contained (as whole words) in a file name.
    public func entry(fileName: String) -> GameEntry? {
        let f = GameNames.normalize(fileName: fileName)
        lock.lock(); defer { lock.unlock() }
        return index.filter { $0.key.count >= 10 && f.contains($0.key) }.max { $0.key.count < $1.key.count }.map { games_[$0.value] }
    }
}
