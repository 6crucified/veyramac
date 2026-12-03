// SPDX-License-Identifier: GPL-3.0-only
// Looks up the PSN account ID needed for Remote Play pairing.
//
// Flow adapted from chiaki-ng gui/src/psnaccountid.cpp and
// gui/include/psnaccountid.h (commit 0e16950165f06e5c3291537c2eeba6e852be7120,
// AGPL-3.0-only with OpenSSL exception): the user signs in on Sony's own page
// (shown in a web view by the app), Sony redirects to the Remote Play redirect
// URL with an authorization code, the code is exchanged for a short-lived token,
// and the token info carries the numeric user id. The account ID is that id as
// 8 little-endian bytes, base64-encoded. The token is used once and discarded;
// nothing but the resulting account ID is kept.
import Foundation
import VeyraCore

public enum PSNAccountLookup {
    static let clientID = "ba495a24-818c-472b-b12d-ff231c1b5745"
    static let clientSecret = "mvaiZkRsAsI1IBkY"
    static let scope = "psn:clientapp referenceDataService:countryConfig.read pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update"
    public static let redirectHost = "remoteplay.dl.playstation.net"
    static let redirect = "https://remoteplay.dl.playstation.net/remoteplay/redirect"
    static let tokenURL = URL(string: "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token")!

    /// Sony sign-in page. Open it in a web view and watch for a navigation to `redirectHost`.
    public static var loginURL: URL {
        var c = URLComponents(string: "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize")!
        c.queryItems = [
            .init(name: "service_entity", value: "urn:service-entity:psn"),
            .init(name: "response_type", value: "code"),
            .init(name: "client_id", value: clientID),
            .init(name: "redirect_uri", value: redirect),
            .init(name: "scope", value: scope),
            .init(name: "request_locale", value: "en_US"),
            .init(name: "ui", value: "pr"),
            .init(name: "service_logo", value: "ps"),
            .init(name: "layout_type", value: "popup"),
            .init(name: "smcid", value: "remoteplay"),
            .init(name: "prompt", value: "always"),
            .init(name: "PlatformPrivacyWs1", value: "minimal"),
        ]
        return c.url!
    }

    /// Same sign-in on Sony's current account host (ca.account.sony.com, v3).
    /// Used to open a web session for PSN presence linking: some resolvers
    /// fail on the older auth.api.sonyentertainmentnetwork.com name.
    public static var loginURLv3: URL {
        var c = URLComponents(string: "https://ca.account.sony.com/api/authz/v3/oauth/authorize")!
        // v3 takes standard OAuth parameters only (it rejects v2 extras such as prompt=always).
        c.queryItems = [
            .init(name: "response_type", value: "code"),
            .init(name: "client_id", value: clientID),
            .init(name: "redirect_uri", value: redirect),
            .init(name: "scope", value: scope),
            .init(name: "access_type", value: "offline"),
        ]
        return c.url!
    }

    /// Extracts the authorization code from the redirect URL, if this is it.
    public static func code(fromRedirect url: URL) -> String? {
        guard url.host == redirectHost else { return nil }
        return URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "code" }?.value
    }

    /// 8-byte little-endian base64 form used by Remote Play registration.
    public static func accountID(fromUserID id: UInt64) -> String {
        withUnsafeBytes(of: id.littleEndian) { Data($0) }.base64EncodedString()
    }

    /// Exchanges the code and returns the base64 account ID.
    public static func accountID(code: String) async throws -> String {
        let auth = "Basic " + Data("\(clientID):\(clientSecret)".utf8).base64EncodedString()
        var form = URLComponents()
        form.queryItems = [.init(name: "grant_type", value: "authorization_code"), .init(name: "code", value: code),
                           .init(name: "scope", value: scope), .init(name: "redirect_uri", value: redirect)]
        var req = URLRequest(url: tokenURL)
        req.httpMethod = "POST"
        req.setValue(auth, forHTTPHeaderField: "Authorization")
        req.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        req.httpBody = form.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B").data(using: .utf8)
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard (resp as? HTTPURLResponse)?.statusCode == 200,
              let json = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let token = json["access_token"] as? String else {
            throw ProviderError("Sony sign-in did not return a token (HTTP \((resp as? HTTPURLResponse)?.statusCode ?? 0)). Try again.")
        }
        var info = URLRequest(url: tokenURL.appendingPathComponent(token))
        info.setValue(auth, forHTTPHeaderField: "Authorization")
        let (d2, r2) = try await URLSession.shared.data(for: info)
        guard (r2 as? HTTPURLResponse)?.statusCode == 200,
              let j2 = try JSONSerialization.jsonObject(with: d2) as? [String: Any] else {
            throw ProviderError("Could not read account info from Sony (HTTP \((r2 as? HTTPURLResponse)?.statusCode ?? 0)).")
        }
        let raw = j2["user_id"]
        guard let id = (raw as? String).flatMap(UInt64.init) ?? (raw as? NSNumber)?.uint64Value else {
            throw ProviderError("Sony's reply had no user id.")
        }
        return accountID(fromUserID: id)
    }
}
