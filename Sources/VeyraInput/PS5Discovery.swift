// SPDX-License-Identifier: GPL-3.0-only
// LAN discovery of PlayStation 5 consoles (the unauthenticated "SRCH" query
// Remote Play clients send to UDP 9302, as implemented by chiaki-ng's
// lib/src/discovery.c). Also used as a lightweight network RTT probe during a
// session, since the console answers SRCH while streaming.
import Darwin
import Foundation
import VeyraCore

public struct DiscoveredConsole: Sendable, Hashable, Identifiable {
    public var id: String { hostID }
    public var host: String          // IPv4 address
    public var hostID: String        // stable console id (hex)
    public var name: String
    public var hostType: String      // "PS5"
    public var isAwake: Bool         // 200 = ready, 620 = standby
    public var systemVersion: String
    public var rttMs: Double
    /// Game in the foreground, as the console reports it ("running-app-*" fields; nil on the home screen).
    public var runningAppName: String? = nil
    public var runningAppTitleID: String? = nil
}

public enum PS5Discovery {
    public static let port: UInt16 = 9302
    static let request = "SRCH * HTTP/1.1\ndevice-discovery-protocol-version:00030010\n"

    /// Parses a discovery response. Returns nil for anything that is not a console reply.
    public static func parse(_ text: String, from host: String, rttMs: Double) -> DiscoveredConsole? {
        let lines = text.split(whereSeparator: \.isNewline).map(String.init)
        guard let status = lines.first, status.hasPrefix("HTTP/1.1") else { return nil }
        let code = status.split(separator: " ").dropFirst().first.map(String.init) ?? ""
        var fields: [String: String] = [:]
        for l in lines.dropFirst() {
            guard let colon = l.firstIndex(of: ":") else { continue }
            fields[l[..<colon].lowercased()] = String(l[l.index(after: colon)...]).trimmingCharacters(in: .whitespaces)
        }
        guard let id = fields["host-id"] else { return nil }
        return DiscoveredConsole(host: host, hostID: id, name: fields["host-name"] ?? "PlayStation",
                                 hostType: fields["host-type"] ?? "?", isAwake: code == "200",
                                 systemVersion: fields["system-version"] ?? "", rttMs: rttMs,
                                 runningAppName: fields["running-app-name"].flatMap { $0.isEmpty ? nil : $0 },
                                 runningAppTitleID: fields["running-app-titleid"].flatMap { $0.isEmpty ? nil : $0 })
    }

    /// Broadcasts (or unicasts to `host`) a SRCH and collects replies for `timeout` seconds.
    public static func search(host: String? = nil, timeout: Double = 1.5) async -> [DiscoveredConsole] {
        await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                cont.resume(returning: searchBlocking(host: host, timeout: timeout))
            }
        }
    }

    static func searchBlocking(host: String?, timeout: Double) -> [DiscoveredConsole] {
        let fd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP)
        guard fd >= 0 else { return [] }
        defer { close(fd) }
        var yes: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_BROADCAST, &yes, socklen_t(MemoryLayout<Int32>.size))
        var tv = timeval(tv_sec: 0, tv_usec: 100_000)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr.s_addr = host.map { inet_addr($0) } ?? INADDR_BROADCAST
        let payload = Array(request.utf8)
        let sent = HostClock.now()
        _ = withUnsafePointer(to: &addr) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { sendto(fd, payload, payload.count, 0, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        }
        var found: [String: DiscoveredConsole] = [:]
        var buf = [UInt8](repeating: 0, count: 2048)
        let deadline = sent + timeout
        while HostClock.now() < deadline {
            var from = sockaddr_in()
            var len = socklen_t(MemoryLayout<sockaddr_in>.size)
            let n = withUnsafeMutablePointer(to: &from) { p in
                p.withMemoryRebound(to: sockaddr.self, capacity: 1) { recvfrom(fd, &buf, buf.count, 0, $0, &len) }
            }
            guard n > 0 else { continue }
            let ip = String(cString: inet_ntoa(from.sin_addr))
            let rtt = (HostClock.now() - sent) * 1000
            if let c = parse(String(decoding: buf[0..<n], as: UTF8.self), from: ip, rttMs: rtt), found[c.hostID] == nil {
                found[c.hostID] = c
                if host != nil { break }
            }
        }
        return Array(found.values).sorted { $0.name < $1.name }
    }
}
