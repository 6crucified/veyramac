// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import Testing
@testable import PixelEngine
@testable import PixelInput

@Suite("PSN game library")
struct PSNLibraryTests {
    @Test("Purchases: games only, active only, base title IDs")
    func entitlements() {
        let list: [[String: Any]] = [
            ["activeFlag": true, "titleMeta": ["titleId": "PPSA01547_00", "name": "Grand Theft Auto VI", "imageUrl": "https://x/gta.png"]],
            ["activeFlag": false, "titleMeta": ["titleId": "PPSA00001_00", "name": "Expired Plus game"]],
            ["activeFlag": true, "titleMeta": ["titleId": "CUSA00419_00", "name": "Grand Theft Auto V"]],
            ["activeFlag": true, "titleMeta": ["titleId": "NPWR12345_00", "name": "Not a game"]],
            ["activeFlag": true, "gameMeta": ["name": "No title"]],
        ]
        let g = PSNLibrary.parseEntitlements(list)
        #expect(g.map(\.titleID) == ["PPSA01547", "CUSA00419"])
        #expect(g[0].platform == .ps5 && g[1].platform == .ps4)
        #expect(g.filter { !$0.purchased }.isEmpty)
        #expect(g[0].imageURL?.absoluteString == "https://x/gta.png")
    }

    @Test("Play history: platform, play time, last played")
    func played() {
        let g = PSNLibrary.parsePlayed([
            ["titleId": "PPSA03016_00", "name": "Marvel's Spider-Man 2", "category": "ps5_native_game",
             "playCount": 12, "playDuration": "PT43H18M48S", "lastPlayedDateTime": "2026-11-30T21:04:11.000Z"],
            ["titleId": "CUSA00419_00", "name": "Grand Theft Auto V", "category": "ps4_game", "playDuration": "P1DT2H"],
        ])
        #expect(g.count == 2)
        #expect(g[0].platform == .ps5 && g[0].playCount == 12)
        let expected: TimeInterval = 43 * 3600 + 18 * 60 + 48
        #expect(g[0].playTime == expected)
        #expect(g[0].lastPlayed != nil)
        #expect(g[1].platform == .ps4 && g[1].playTime == 26 * 3600)
    }

    @Test("Merge: joined by title ID, PS4+PS5 copies shown once as PS5, recent first")
    func merge() {
        let day: TimeInterval = 86400
        let bought = [
            OwnedGame(titleID: "PPSA01547", name: "Grand Theft Auto VI", platform: .ps5, purchased: true),
            OwnedGame(titleID: "CUSA11111", name: "Ghost of Tsushima", platform: .ps4, purchased: true),
            OwnedGame(titleID: "PPSA22222", name: "Ghost of Tsushima", platform: .ps5, purchased: true),
            OwnedGame(titleID: "PPSA33333", name: "Astro Bot", platform: .ps5, purchased: true),
            OwnedGame(titleID: "CUSA00419", name: "Grand Theft Auto V (PS4™)", platform: .ps4, purchased: true),
            OwnedGame(titleID: "PPSA04264", name: "Grand Theft Auto V (PS5™)", platform: .ps5, purchased: true),
        ]
        let played = [
            OwnedGame(titleID: "PPSA01547", name: "Grand Theft Auto VI", platform: .ps5, lastPlayed: Date(), playTime: 3600),
            OwnedGame(titleID: "CUSA11111", name: "Ghost of Tsushima", platform: .ps4, lastPlayed: Date() - 3 * day, playTime: 7200),
            OwnedGame(titleID: "PPSA44444", name: "Disc Game", platform: .ps5, lastPlayed: Date() - day),
        ]
        let g = PSNLibrary.merge(purchased: bought, played: played)
        #expect(g.map(\.name) == ["Grand Theft Auto VI", "Disc Game", "Ghost of Tsushima", "Astro Bot", "Grand Theft Auto V (PS5™)"])
        let ghost = g.first { $0.name == "Ghost of Tsushima" }!
        #expect(ghost.titleID == "PPSA22222" && ghost.playTime == 7200 && ghost.purchased)
        #expect(g.first { $0.name == "Disc Game" }?.purchased == false)
        #expect(g[0].playTime == 3600 && g[0].purchased)
    }

    @Test("Settings saved before the rename still decode")
    func legacyGenerator() throws {
        let v = try JSONDecoder().decode([FrameGenerator].self, from: Data(#"["Veyra optical flow","Pixel optical flow"]"#.utf8))
        #expect(v == [.opticalFlow, .opticalFlow])
    }
}
