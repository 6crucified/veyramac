// SPDX-License-Identifier: GPL-3.0-only
// Pairing material for paired consoles, stored only in the login Keychain.
// Registration keys are never logged, written to UserDefaults or files.
import CChiakiBridge
import Foundation
import Security

public struct PairedConsole: Codable, Sendable, Hashable, Identifiable {
    public var id: String { hostID }
    public var hostID: String
    public var nickname: String
    public var lastHost: String
    var registKey: Data      // 16 bytes
    var morning: Data        // 16 bytes

    var bridgeCredentials: VRPCredentials {
        var c = VRPCredentials()
        withUnsafeMutableBytes(of: &c.regist_key) { dst in registKey.prefix(16).copyBytes(to: dst.bindMemory(to: UInt8.self)) }
        withUnsafeMutableBytes(of: &c.morning) { dst in morning.prefix(16).copyBytes(to: dst.bindMemory(to: UInt8.self)) }
        return c
    }
}

public enum RemotePlayKeychain {
    // Service name from before the rename to Pixel; kept so existing pairings still load.
    static let service = "app.veyra.mac.remoteplay"

    public static func save(_ console: PairedConsole) throws {
        let data = try JSONEncoder().encode(console)
        let query: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: console.hostID]
        SecItemDelete(query as CFDictionary)
        var add = query
        add[kSecValueData] = data
        add[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        add[kSecAttrLabel] = "Pixel Remote Play pairing (\(console.nickname))"
        let st = SecItemAdd(add as CFDictionary, nil)
        guard st == errSecSuccess else { throw NSError(domain: NSOSStatusErrorDomain, code: Int(st)) }
    }

    public static func all() -> [PairedConsole] {
        // The file-based login keychain rejects kSecReturnData together with
        // kSecMatchLimitAll (errSecParam), so list accounts first, then read each.
        let q: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service,
                                  kSecMatchLimit: kSecMatchLimitAll, kSecReturnAttributes: true]
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let items = out as? [[String: Any]] else { return [] }
        return items.compactMap { $0[kSecAttrAccount as String] as? String }.compactMap(load)
    }

    static func load(hostID: String) -> PairedConsole? {
        let q: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: hostID,
                                  kSecMatchLimit: kSecMatchLimitOne, kSecReturnData: true]
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { return nil }
        return try? JSONDecoder().decode(PairedConsole.self, from: data)
    }

    public static func remove(hostID: String) {
        let q: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: hostID]
        SecItemDelete(q as CFDictionary)
    }
}
