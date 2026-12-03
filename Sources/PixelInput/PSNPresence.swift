// SPDX-License-Identifier: GPL-3.0-only
// "What is this account playing?" from PSN presence (the status friends see).
//
// A PS5 does not name the running game in its Remote Play discovery reply
// (a PS4 did), and a capture card carries only pictures, so the reliable
// source is the player's own PSN presence. Sign-in happens on Sony's page in
// a web view using the PlayStation App's public OAuth client (the same flow
// community PSN libraries such as psn-api use); Pixel receives a code, trades
// it for tokens and keeps the refresh token in the login Keychain only. The
// only thing it ever reads is the signed-in account's own basic presence.
import Foundation
import Security
import PixelCore

public struct PresenceGame: Sendable, Equatable {
    public var titleID: String        // PPSA01547
    public var name: String
    public var iconURL: URL?
}

public enum PSNPresence {
    static let clientID = "09515159-7237-4370-9b40-3806e67c0891"
    static let basicAuth = "Basic MDk1MTUxNTktNzIzNy00MzcwLTliNDAtMzgwNmU2N2MwODkxOnVjUGprYTV0bnRCMktxc1A="
    static let redirectScheme = "com.scee.psxandroid.scecompcall"
    static let redirect = "com.scee.psxandroid.scecompcall://redirect"
    static let scope = "psn:mobile.v2.core psn:clientapp"
    static let tokenURL = URL(string: "https://ca.account.sony.com/api/authz/v3/oauth/token")!
    static let presenceURL = URL(string: "https://m.np.playstation.com/api/userProfile/v1/internal/users/me/basicPresences?type=primary")!
    // Service name from before the rename to Pixel; kept so a linked PSN account survives.
    static let keychainService = "app.veyra.mac.psn"

    /// Sony sign-in page. Open in a web view and watch for a navigation to `redirectScheme`.
    public static var loginURL: URL {
        var c = URLComponents(string: "https://ca.account.sony.com/api/authz/v3/oauth/authorize")!
        c.queryItems = [
            .init(name: "access_type", value: "offline"),
            .init(name: "client_id", value: clientID),
            .init(name: "redirect_uri", value: redirect),
            .init(name: "response_type", value: "code"),
            .init(name: "scope", value: scope),
        ]
        return c.url!
    }

    public static func isRedirect(_ url: URL) -> Bool { url.scheme == redirectScheme }

    public static func code(fromRedirect url: URL) -> String? {
        guard isRedirect(url) else { return nil }
        return URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "code" }?.value
    }

    /// Where an already signed-in web session reads its SSO token ({"npsso": "…"}).
    public static let ssoCookieURL = URL(string: "https://ca.account.sony.com/api/v1/ssocookie")!

    /// Links with an `npsso` SSO token: asks the authorize endpoint for a code
    /// (no UI: the cookie signs the request in) and trades it for tokens.
    public static func link(npsso: String) async throws {
        var req = URLRequest(url: loginURL, timeoutInterval: 20)
        // Send our cookie as-is: with cookie handling on, URLSession replaces the
        // header from its (empty) store and Sony sees a signed-out request.
        req.httpShouldHandleCookies = false
        req.setValue("npsso=\(npsso)", forHTTPHeaderField: "Cookie")
        let cfg = URLSessionConfiguration.ephemeral
        cfg.httpShouldSetCookies = false
        cfg.httpCookieAcceptPolicy = .never
        let session = URLSession(configuration: cfg, delegate: NoRedirects(), delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }
        let resp: URLResponse
        do { (_, resp) = try await session.data(for: req) } catch let e as URLError {
            throw ProviderError("Sony sign-in request failed (\(e.failingURL?.host ?? "?")): \(e.localizedDescription)")
        }
        let http = resp as? HTTPURLResponse
        let loc = http?.value(forHTTPHeaderField: "Location") ?? ""
        guard let url = URL(string: loc), let code = URLComponents(url: url, resolvingAgainstBaseURL: false)?
                .queryItems?.first(where: { $0.name == "code" })?.value else {
            if loc.contains("signin") || loc.contains("my.account.sony.com") {
                throw ProviderError("Sony did not accept that npsso (it asks to sign in again). Copy a fresh one right after signing in.")
            }
            throw ProviderError("Sony did not return a sign-in code (HTTP \(http?.statusCode ?? 0)).")
        }
        do { try await link(code: code) } catch let e as URLError {
            throw ProviderError("Sony token request failed (\(e.failingURL?.host ?? "?")): \(e.localizedDescription)")
        }
    }

    private final class NoRedirects: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
            completionHandler(nil)      // keep the 302: its Location carries the code
        }
    }

    /// True when an account is linked (a refresh token is stored).
    public static var isLinked: Bool { refreshToken != nil }

    /// Trades the sign-in code for tokens and stores them.
    public static func link(code: String) async throws {
        try await token(form: [("code", code), ("redirect_uri", redirect), ("grant_type", "authorization_code"), ("token_format", "jwt")])
    }

    public static func unlink() {
        SecItemDelete([kSecClass: kSecClassGenericPassword, kSecAttrService: keychainService] as CFDictionary)
        cache.write { $0 = nil }
    }

    /// The game the linked account is playing on PS5/PS4, nil when none (or offline).
    public static func currentGame() async throws -> PresenceGame? {
        let access = try await accessToken()
        var req = URLRequest(url: presenceURL, timeoutInterval: 10)
        req.setValue("Bearer \(access)", forHTTPHeaderField: "Authorization")
        let (data, resp) = try await URLSession.shared.data(for: req)
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        if code == 401 { cache.write { $0 = nil } }               // token revoked: refresh next time
        guard code == 200, let root = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let p = root["basicPresence"] as? [String: Any] else {
            throw ProviderError("PSN presence unavailable (HTTP \(code))")
        }
        guard let g = (p["gameTitleInfoList"] as? [[String: Any]])?.first,
              let np = g["npTitleId"] as? String, let name = g["titleName"] as? String else { return nil }
        return PresenceGame(titleID: String(np.prefix(9)), name: name,
                            iconURL: (g["conceptIconUrl"] as? String ?? g["npTitleIconUrl"] as? String).flatMap(URL.init(string:)))
    }

    // MARK: tokens

    private static let cache = Locked<(access: String, expires: Date)?>(nil)

    static func accessToken() async throws -> String {
        if let c = cache.snapshot, c.expires > Date().addingTimeInterval(60) { return c.access }
        guard let refresh = refreshToken else { throw ProviderError("PSN not linked") }
        try await token(form: [("refresh_token", refresh), ("grant_type", "refresh_token"), ("scope", scope), ("token_format", "jwt")])
        guard let c = cache.snapshot else { throw ProviderError("PSN sign-in expired; link again") }
        return c.access
    }

    private static func token(form items: [(String, String)]) async throws {
        var form = URLComponents()
        form.queryItems = items.map { URLQueryItem(name: $0.0, value: $0.1) }
        var req = URLRequest(url: tokenURL, timeoutInterval: 15)
        req.httpMethod = "POST"
        req.setValue(basicAuth, forHTTPHeaderField: "Authorization")
        req.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        req.httpBody = form.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B").data(using: .utf8)
        let (data, resp) = try await URLSession.shared.data(for: req)
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        guard code == 200, let j = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let access = j["access_token"] as? String else {
            if code == 400 || code == 401 { unlink() }           // refresh token expired (about two months)
            throw ProviderError("Sony sign-in failed (HTTP \(code))")
        }
        let expires = Date().addingTimeInterval((j["expires_in"] as? Double) ?? 3600)
        cache.write { $0 = (access, expires) }
        if let r = j["refresh_token"] as? String { refreshToken = r }
    }

    private static var refreshToken: String? {
        get {
            var out: CFTypeRef?
            let q: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: keychainService,
                                      kSecAttrAccount: "refresh", kSecReturnData: true, kSecMatchLimit: kSecMatchLimitOne]
            guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
            return String(data: d, encoding: .utf8)
        }
        set {
            let base: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: keychainService, kSecAttrAccount: "refresh"]
            SecItemDelete(base as CFDictionary)
            guard let v = newValue else { return }
            var add = base
            add[kSecValueData] = Data(v.utf8)
            add[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlock
            SecItemAdd(add as CFDictionary, nil)
        }
    }
}
