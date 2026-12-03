// SPDX-License-Identifier: GPL-3.0-only
// Looks at how the Mac reaches the console and what could hurt a stream,
// so the app can tune itself and offer one-click fixes instead of asking
// users to run commands.
//
// AWDL (Apple Wireless Direct Link: AirDrop, Handoff, Sidecar, Universal
// Control) periodically takes the Wi-Fi radio to another channel. Packets
// stall for tens of milliseconds and arrive in bursts, which shows up as FEC
// failures and uneven frame timing in game streaming. Turning it off while
// streaming is the standard remedy; Pixel does it only after the user
// confirms with the system's own administrator prompt, and restores it.
import CoreWLAN
import Darwin
import Foundation
import PixelCore

public struct NetworkReport: Sendable, Equatable {
    public enum Link: String, Sendable { case ethernet = "Ethernet", wifi = "Wi-Fi", other = "Network", unknown = "Unknown" }
    public var link: Link
    public var interface: String
    public var awdlActive: Bool
    public var wifiRateMbps: Double?

    /// Bitrate that keeps damaged frames rare on this link (kbit/s).
    public var recommendedBitrateKbps: Int {
        switch link {
        case .ethernet: return 30000
        case .wifi: return awdlActive ? 15000 : 25000
        default: return 15000
        }
    }

    public var summary: String {
        switch link {
        case .ethernet: return "Mac on Ethernet — ideal"
        case .wifi: return awdlActive ? "Mac on Wi-Fi, AirDrop/Handoff radio active — may cause glitches" : "Mac on Wi-Fi — optimized"
        default: return "Network: \(interface)"
        }
    }
}

public enum NetworkAdvisor {
    /// Interface used to reach `host` (e.g. "en0").
    public static func routeInterface(to host: String) -> String? {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/sbin/route")
        p.arguments = ["-n", "get", host]
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return nil }
        p.waitUntilExit()
        let out = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        return out.split(separator: "\n").first { $0.contains("interface:") }
            .map { $0.split(separator: ":").last!.trimmingCharacters(in: .whitespaces) }
    }

    public static var awdlActive: Bool {
        var addrs: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&addrs) == 0, let first = addrs else { return false }
        defer { freeifaddrs(addrs) }
        var p: UnsafeMutablePointer<ifaddrs>? = first
        while let cur = p {
            if String(cString: cur.pointee.ifa_name) == "awdl0" { return (cur.pointee.ifa_flags & UInt32(IFF_UP)) != 0 }
            p = cur.pointee.ifa_next
        }
        return false
    }

    public static func report(host: String) -> NetworkReport {
        let iface = routeInterface(to: host) ?? "?"
        let wifi = CWWiFiClient.shared().interfaces()?.first { $0.interfaceName == iface }
        let link: NetworkReport.Link
        if wifi != nil { link = .wifi }
        else if iface.hasPrefix("en") { link = .ethernet }
        else if iface == "?" { link = .unknown }
        else { link = .other }
        return NetworkReport(link: link, interface: iface, awdlActive: awdlActive, wifiRateMbps: wifi?.transmitRate())
    }

    /// Pauses AWDL until this app quits, with a single administrator prompt:
    /// a small root watcher restores it as soon as the process exits (even on
    /// a crash). Returns false if the user cancelled the prompt.
    @discardableResult
    public static func pauseAWDLWhileRunning() -> Bool {
        let pid = ProcessInfo.processInfo.processIdentifier
        let script = "/sbin/ifconfig awdl0 down; /usr/bin/nohup /bin/sh -c 'while /bin/kill -0 \(pid) 2>/dev/null; do /bin/sleep 2; done; /sbin/ifconfig awdl0 up' >/dev/null 2>&1 &"
        let src = "do shell script \"\(script)\" with administrator privileges with prompt \"Pixel will pause AirDrop and Handoff while it is open, for smoother streaming. They come back automatically when you quit Pixel.\""
        var err: NSDictionary?
        NSAppleScript(source: src)?.executeAndReturnError(&err)
        if let err { Log.remote.info("AWDL pause not applied: \(err.description, privacy: .public)") }
        return err == nil
    }
}
