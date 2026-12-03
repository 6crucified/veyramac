// SPDX-License-Identifier: GPL-3.0-only
// Console control through PSN, the way the PlayStation App's "Play on
// Console" does it: list the account's PS5 consoles with their installed
// games, and send commands (start a game, wake, rest). Uses the same
// PlayStation App sign-in as PSNPresence.
//
// Endpoints as documented by the community (hudsonbrendon/ha-playstation,
// REVERSE_ENGINEERING.md); Sony does not publish them. The console must have
// "Stay connected to the internet" on (Settings › System › Power Saving ›
// Features Available in Rest Mode) for commands to reach it in rest mode.
import Foundation
import PixelCore

public struct CloudConsole: Sendable, Equatable, Identifiable {
    public var id: String { duid }
    public var duid: String
    public var name: String
    public var installed: [InstalledTitle]
}

public struct InstalledTitle: Sendable, Equatable {
    public var titleID: String        // what launchTitle wants (PPSA01547_00 or PPSA01547)
    public var name: String
    /// PPSA01547 (no suffix), for matching Store entries.
    public var baseID: String { String(titleID.prefix(9)) }
}

public enum PSNCloud {
    static let base = "https://m.np.playstation.com/api/cloudAssistedNavigation/v2/users/me"

    /// The account's PS5 consoles and what is installed on them.
    public static func consoles() async throws -> [CloudConsole] {
        var c = URLComponents(string: base + "/clients")!
        c.queryItems = [.init(name: "platform", value: "PS5"), .init(name: "includeFields", value: "device,systemData")]
        let json = try await request(c.url!, method: "GET", body: nil)
        return (json["clients"] as? [[String: Any]] ?? []).compactMap { cl in
            guard let duid = cl["duid"] as? String else { return nil }
            let device = cl["device"] as? [String: Any]
            let titles = ((cl["systemData"] as? [String: Any])?["installedTitles"] as? [String: Any])?["titles"] as? [[String: Any]] ?? []
            return CloudConsole(duid: duid, name: device?["name"] as? String ?? "PS5",
                                installed: titles.compactMap { t in
                                    guard let id = (t["titleId"] as? String) ?? (t["npTitleId"] as? String) else { return nil }
                                    return InstalledTitle(titleID: id, name: t["comment"] as? String ?? id)
                                })
        }
    }

    /// Starts an installed game. Wakes the console from rest mode first.
    public static func launch(titleID: String, on duid: String) async throws {
        try await command(duid: duid, type: "launchTitle", parameters: ["titleIds": [titleID]])
    }

    public static func wake(_ duid: String) async throws { try await command(duid: duid, type: "enterWorkingMode") }
    public static func rest(_ duid: String) async throws { try await command(duid: duid, type: "enterRestMode") }

    static func command(duid: String, type: String, parameters: [String: Any]? = nil) async throws {
        var detail: [String: Any] = ["platform": "PS5", "duid": duid, "commandType": type]
        if let parameters { detail["parameters"] = parameters }
        _ = try await request(URL(string: base + "/commands")!, method: "POST", body: ["commandDetail": detail])
    }

    private static func request(_ url: URL, method: String, body: [String: Any]?) async throws -> [String: Any] {
        var req = URLRequest(url: url, timeoutInterval: 20)
        req.httpMethod = method
        req.setValue("Bearer \(try await PSNPresence.accessToken())", forHTTPHeaderField: "Authorization")
        if let body {
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        let (data, resp) = try await URLSession.shared.data(for: req)
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(code) else {
            let msg = (try? JSONSerialization.jsonObject(with: data) as? [String: Any])
                .flatMap { ($0["error"] as? [String: Any])?["message"] as? String }
            throw ProviderError("PSN refused the console command (HTTP \(code))" + (msg.map { ": \($0)" } ?? ""))
        }
        return (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }
}
