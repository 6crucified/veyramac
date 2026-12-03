// SPDX-License-Identifier: GPL-3.0-only
import Testing
import VeyraEngine
import VeyraInput

@Suite("Game detection")
struct GameDetectionTests {
    @Test("Title ID is read from Store product IDs")
    func titleID() {
        #expect(GameNames.titleID(fromProductID: "UP9000-PPSA03016_00-MARVELSSPIDERMAN2") == "PPSA03016")
        #expect(GameNames.titleID(fromProductID: "EP1004-CUSA00419_00-GTAVDIGITALDOWNL") == "CUSA00419")
        #expect(GameNames.titleID(fromProductID: "nothing") == nil)
    }

    @Test("File names find supported games, whole words only")
    func fileNames() {
        #expect(SupportedGames.profile(fileName: "GTA_VI_gameplay_1080p30.mp4")?.key == "gta6")
        #expect(SupportedGames.profile(fileName: "Grand Theft Auto VI - Leonida drive.mov")?.key == "gta6")
        #expect(SupportedGames.profile(fileName: "gta6-heist.mp4")?.key == "gta6")
        #expect(SupportedGames.profile(fileName: "GTA Vice City.mp4") == nil)
        #expect(SupportedGames.profile(fileName: "007 First Light — mission 3.mp4")?.key == "007fl")
        #expect(SupportedGames.profile(fileName: "Marvel's Spider-Man 2 swinging.mp4")?.key == "msm2")
        #expect(SupportedGames.profile(fileName: "spiderman2_4k.mov")?.key == "msm2")
        #expect(SupportedGames.profile(fileName: "Spider-Man Miles Morales.mp4") == nil)
        #expect(SupportedGames.profile(fileName: "video.mp4") == nil)
    }

    @Test("Console reports resolve by title ID or name")
    func console() {
        #expect(DetectedGame.fromConsole(titleID: "PPSA03016", name: nil)?.profile?.key == "msm2")
        #expect(DetectedGame.fromConsole(titleID: "PPSA99999", name: "Grand Theft Auto VI")?.isEnhanced == true)
        #expect(DetectedGame.fromConsole(titleID: "PPSA99999", name: "Some Other Game")?.isEnhanced == false)
        #expect(DetectedGame.fromConsole(titleID: nil, name: nil) == nil)
    }

    @Test("Profiles override the user's settings only while detected")
    func enhanced() {
        var s = EngineSettings()
        s.quality = .performance
        let p = SupportedGames.profile(name: "Grand Theft Auto VI")!
        let e = s.enhanced(for: p)
        #expect(e.quality == .balanced && e.latencyMode == .balanced && e.frameGeneration == .on)
        #expect(s.enhanced(for: nil) == s)
        s.frameGeneration = .off
        #expect(s.enhanced(for: p).frameGeneration == .off)      // the user's "off" wins
    }
}
