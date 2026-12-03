// swift-tools-version:6.0
// Pixel for macOS — native Apple Silicon port of Pixel's real-time frame generation.
// SPDX-License-Identifier: GPL-3.0-only
import PackageDescription
import Foundation

// The PlayStation Remote Play session backend links chiaki-ng's C library,
// built by scripts/build-chiaki.sh into ThirdParty/chiaki. Without it the
// bridge still compiles and reports Remote Play sessions as unavailable;
// console discovery and the VideoToolbox decode path work either way.
let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().path
let chiaki = "\(root)/ThirdParty/chiaki"
let hasChiaki = FileManager.default.fileExists(atPath: "\(chiaki)/lib/libchiaki.a")

var bridgeC: [CSetting] = []
var bridgeLink: [LinkerSetting] = []
if hasChiaki {
    // Same preprocessor definitions chiaki-lib was compiled with: they change
    // struct layouts (ChiakiSession) in its headers.
    let defines = ((try? String(contentsOfFile: "\(chiaki)/DEFINES", encoding: .utf8)) ?? "-DCHIAKI_LIB_ENABLE_MBEDTLS")
        .split(whereSeparator: \.isNewline).map(String.init).filter { $0.hasPrefix("-D") }
    bridgeC = [.define("PIXEL_HAS_CHIAKI", to: "1"), .unsafeFlags(["-I\(chiaki)/include"] + defines)]
    let libs = (try? FileManager.default.contentsOfDirectory(atPath: "\(chiaki)/lib")) ?? []
    let names = libs.filter { $0.hasPrefix("lib") && $0.hasSuffix(".a") }
        .map { String($0.dropFirst(3).dropLast(2)) }
    bridgeLink = [.unsafeFlags(["-L\(chiaki)/lib"] + names.map { "-l\($0)" }),
                  .linkedFramework("SystemConfiguration"), .linkedFramework("CoreFoundation"),
                  .linkedFramework("Security")]
}

// With only the Command Line Tools installed, SwiftPM does not always pass the
// Swift Testing macro plugin to test targets; point at it explicitly.
let cltTestingPlugins = "/Library/Developer/CommandLineTools/usr/lib/swift/host/plugins/testing"
var testSettings: [SwiftSetting] = [.swiftLanguageMode(.v6)]
if FileManager.default.fileExists(atPath: cltTestingPlugins) {
    testSettings.append(.unsafeFlags(["-plugin-path", cltTestingPlugins]))
}

let package = Package(
    name: "PixelMac",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "PixelMac", targets: ["PixelMac"]),
        .executable(name: "pixel-bench", targets: ["PixelBench"]),
        .library(name: "PixelEngine", targets: ["PixelEngine"]),
    ],
    targets: [
        // Platform-neutral data contracts and timing/cadence logic (pure Swift).
        .target(name: "PixelCore"),
        // Metal optical flow, frame synthesis, presentation.
        .target(name: "PixelGPU", dependencies: ["PixelCore"]),
        // C shim over chiaki-ng (optional at build time).
        .target(name: "CChiakiBridge", cSettings: bridgeC, linkerSettings: bridgeLink),
        // Input backends: capture card, file, PlayStation Remote Play.
        .target(name: "PixelInput", dependencies: ["PixelCore", "CChiakiBridge"]),
        // Engine wiring inputs -> cadence -> interpolation -> presentation.
        .target(name: "PixelEngine", dependencies: ["PixelCore", "PixelGPU", "PixelInput"]),
        .executableTarget(name: "PixelMac", dependencies: ["PixelEngine"]),
        .executableTarget(name: "PixelBench", dependencies: ["PixelEngine"]),
        .testTarget(name: "PixelCoreTests", dependencies: ["PixelCore"], swiftSettings: testSettings),
        .testTarget(name: "PixelGPUTests", dependencies: ["PixelGPU", "PixelInput", "PixelEngine"], swiftSettings: testSettings),
    ],
    // Metal/AVFoundation objects are not Sendable; concurrency is managed with
    // explicit serial queues and locks instead of Swift 6 strict checking.
    swiftLanguageModes: [.v5]
)
