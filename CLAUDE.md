# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Pixel for macOS: native Apple Silicon port of [Veyra](https://github.com/Likely7/Veyra-NRVideo) (Windows/D3D12, GPL-3.0). Real-time frame interpolation (30 → 60 fps) of PS5 gameplay from an HDMI capture card, PlayStation Remote Play, or a file. Upstream's frame synthesis uses NVIDIA/AMD/Intel runtimes that do not exist on macOS; this port re-implements Veyra's algorithms (DIS optical flow, FlowClaim/FlowFill, ContentDedup/Cadence) in Metal. See `NOTICE.md` for the upstream-file → port-file mapping.

## Rust rewrite (branch `rust-rewrite`)

The app is being rewritten in Rust under `rust/` (Cargo workspace, UI in gpui). `scripts/build-app.sh` builds `build/Pixel Dev.app` from it (releases: `build/Pixel.app`) (`cargo build --release -p pixel-app`); the Swift sources below are kept for reference until cutover. Same constraints apply: CLT only (gpui feature `runtime_shaders`, Metal shaders compiled at runtime), never link x86_64 Homebrew, same Keychain services, bundle ID and UserDefaults keys as the Swift app. See `rust/README.md` for the crate map and app notes (test switches `PIXEL_NO_KEYCHAIN`, `PIXEL_PANE`, `PIXEL_DEBUG_VIEWS`).

## Releases and updates

Every push to `main` (merged PR) runs `.github/workflows/release.yml` on a GitHub macOS runner: builds chiaki-ng (cached), `PIXEL_VERSION=X.Y.Z scripts/build-app.sh`, `scripts/make-dmg.sh` (Pixel.app + /Applications link), then publishes Release `vX.Y.Z` "Pixel X.Y.Z" with the DMG. Highlights go in `RELEASE_NOTES.md`: the release made by a merge that changed it puts that text first (numbers in it must come from real `pixel-bench` runs). `X.Y` = `VERSION` file, `Z` = last `vX.Y.*` tag + 1. PRs build the DMG as an artifact only. Local builds are `<VERSION>-dev` and never auto-check for updates. App icons: `scripts/make-icons.sh` (draws with `scripts/make-icon.swift`) → `assets/Pixel.icns` for releases, `assets/PixelDev.icns` (Apple template plate, same mark) for local builds. In-app updater: `rust/crates/pixel-app/src/update.rs` (GitHub `releases/latest` API → download DMG → `hdiutil attach` → stage → detached `swap.sh` waits for exit, swaps the bundle, relaunches).

## Toolchain constraints (important)

The project builds with the **Command Line Tools only**; full Xcode is not required and may not be installed. This drives several non-obvious choices — keep them:

- **Metal shaders are a Swift string** (`Sources/PixelGPU/Shaders.swift`) compiled at runtime with `makeLibrary(source:)`. There is no offline `metal` compiler. Shader compile errors only surface at runtime (first `MetalContext` init / tests).
- **No SwiftUI `@State`** (its macro plugin ships only with Xcode). Use `ObservableObject` holders (`FormText`, `OnboardingState`) with `@StateObject`. `#Preview` is also unavailable.
- **Library targets use Swift 5 language mode**; test targets use Swift 6 plus an explicit `-plugin-path` to the CLT Swift Testing macros (see `testSettings` in `Package.swift`). Tests use Swift Testing (`import Testing`, `@Test`, `#expect`), not XCTest.
- **Homebrew on this machine is x86_64 (Rosetta)** — never link its libraries into arm64 builds. `scripts/build-chiaki.sh` builds every dependency from source and uses a PyPI `cmake` (arm64) because Rosetta cmake breaks `xcrun`.

## Commands

```bash
swift build                                   # debug build of everything
swift test                                    # all tests (~20 s; GPU tests need Metal)
swift test --filter PixelCoreTests            # pure-Swift logic only (fast)
swift test --filter midpointQuality           # single test by function name
scripts/build-app.sh [--open]                 # local build → "build/Pixel Dev.app" (ad-hoc signed; PIXEL_VERSION=X.Y.Z → build/Pixel.app)
scripts/build-chiaki.sh                       # optional: build chiaki-ng → ThirdParty/chiaki/ (~3 min)
swift build -c release --product pixel-bench
.build/release/pixel-bench gpu|live|file <in> <out.mov>|devices
```

`pixel-bench gpu` prints per-stage GPU ms and PSNR vs exact ground truth (synthetic scene); `live` runs the whole engine headless against the test pattern with a virtual 60 Hz display. Use these to check performance/quality changes.

Logs go to `~/Library/Logs/Pixel/pixel.log`. Local builds are named "Pixel Dev" (`build/Pixel Dev.app`, template icon); run one next to an installed Pixel with `open -n "build/Pixel Dev.app"`. The engine prints an `engine: …` trace line every 5 s (rates, real/generated counts, late frames, latency, GPU ms, mode); Remote Play prints `stream t+Ns: …` lines and chiaki warnings/errors; the output view prints `present: just-in-time budget … missed refreshes …` every ~5 s. `PIXEL_AUTOSTART=remoteplay` starts the first paired console on launch, `PIXEL_AUTOSTART=pattern` the synthetic test pattern. `pixel-bench live --lead <ms>` sets how far ahead of each refresh the planner decides (default one refresh, like a plain display link). Each rebuild changes the ad-hoc signature, so macOS re-prompts for Keychain access to the Remote Play pairing.

## Architecture

SwiftPM targets, layered bottom-up:

- **PixelCore** (pure Swift, no Metal): data contracts (`VideoFrame`, `FrameTimestamp`, `VideoFormat`, `VideoInputProvider`, `VideoFrameSink`), `ContentCadence` (repeat removal incl. HUD-only redraws, content-rate detection), `PresentationPlanner` (per-refresh decision: real picture vs generated at phase t), `SyntheticScene` (moving test scene with exact ground truth at any instant — used by tests, bench and the app's demo source).
- **PixelGPU**: `MetalContext` (device, two command queues, pipeline cache, CVMetalTextureCache), `FrameInterpolator` (fixed pool of `FrameSlot`s; `MotionEstimator`; `Synthesizer`), `NeuralVideo` (`AISuperResolution`, `AIFrameGenerator`: Apple ML models via `VTFrameProcessor`, macOS 26+, NV12 IOSurface exchange), `Readback` (tests/bench only).
- **CChiakiBridge**: narrow C API over chiaki-ng (`include/pixel_remoteplay.h`). Compiles to stubs when `ThirdParty/chiaki/lib/libchiaki.a` is absent; `Package.swift` detects the library and adds `PIXEL_HAS_CHIAKI` plus chiaki's own compile defines from `ThirdParty/chiaki/DEFINES`.
- **PixelInput**: `CaptureCardProvider` (AVFoundation), `FileVideoProvider` (AVAssetReader, real-time paced; also hosts the synthetic test pattern), `RemotePlayProvider` (chiaki session, `H26xDecoder` VideoToolbox, de-jitter clock, Opus audio, gamepad forwarding, damaged-frame hold), `PS5Discovery` (native UDP SRCH), `PSNAccountLookup`, `RemotePlayKeychain`, `NetworkAdvisor` (route/Wi-Fi/AWDL detection).
- **PixelEngine**: `Engine` (wires provider → GPU → planner, metrics, thermal/GPU-load quality adaptation), `PresentationView` (CAMetalLayer + CADisplayLink on its own thread).
- **PixelMac**: SwiftUI app (`AppModel` is the single `@MainActor` state object; panes in `Panes.swift`; `Onboarding.swift` setup assistant; `PSNLoginSheet` WKWebView sign-in).

### Frame pipeline (Engine)

1. Provider delivers `VideoFrame` (IOSurface CVPixelBuffer + host-clock timestamps) on its own queue → hops to the serial engine queue.
2. Ingest (processing queue): NV12/BGRA → RGBA8 slot texture + half-res luma pyramid, plus a coarse-level `picture_diff` against the last kept slot. Source buffers are released as soon as this completes.
3. On completion: `ContentCadence.observe` decides repeat vs new and assigns a content timestamp. Repeats free the slot immediately.
4. For a kept picture: bidirectional DIS motion (prev → new) into the *previous* slot's `motionFwd/motionBwd`; completion marks it `motionReady` unless `MotionStats` says scene cut or unreliable.
5. Display link (present queue): `PresentationPlanner.plan` picks `.real(id)` or `.generated(a, b, phase)`; synthesis = splat (atomic claims ranked by fwd/bwd consistency) → resolve → hole fill → composite (ghost suppression + HUD lock) → letterboxed blit.

Invariants to preserve:
- Slots are reference-counted (`retain`/`release` under `refLock`) while any command buffer reads them; never take `presentLock` and then wait on the engine queue (deadlock).
- Per-slot readback buffers (`diffBuffer`, `statsBuffer`) exist because passes overlap on the GPU — don't share them.
- Ingest is bounded (≤2 in flight); excess frames are dropped and counted, never queued.
- Interpolating A→B requires waiting for B: latency ≥ one source period + transport + processing. The planner phase-locks output slots to content times so 30→60 shows each real picture exactly once.

### Neural Engine paths (macOS 26+)

- `VTLowLatencySuperResolutionScaler` accepts at most 960 px per side at 2×, so `AISuperResolution` tiles the picture (1080p → 3×2 tiles of 704×604, 32 px overlap) and keeps each tile's inner part. **Use one `VTFrameProcessor` session per tile**: the scaler keeps state between calls, and one shared session made it ~4× slower (6.6 ms vs ~28 ms per 1080p picture on M3).
- The merge keeps only the model's *luma detail*, masked to edges, over a bilinear upscale of the original RGBA. Using the model's full output shifted colours (NV12 4:2:0 + its colour handling) and added grain on smooth gradients; measured by `NeuralVideoTests` / photo comparisons (AI beats bilinear only with the mask).
- AI upscaling is pipelined `AIUpscalePipeline.depth` = 2 refreshes deep (`PipelinedUpscaler`, used by `Engine.encodePresentation` and the perf test): each refresh's command buffer merges the picture taken two refreshes ago and splits the current one; the model runs (async `startModel`) when it completes, on one of two scalers used in turn. Costs +33 ms latency vs bilinear. Depth 1 missed ~30 % of refreshes on the M3 (model alone 9–21 ms while frame generation runs); depth 2 misses ~1–3 %. If >5 % of refreshes come out late over 300 refreshes, the engine falls back to bilinear for the session (`aiUpscalingSuspended`).
- Apple AI frame generation (`EngineSettings.generator = .appleAI`): pictures are registered (NV12) as they are kept; a pair becomes `motionReady` only when both Pixel's motion (still run, at Performance, for scene-cut gating and fallback) and the AI result are done. Adds ~16 ms latency. `VTFrameRateConversion` (high quality) takes ~39 ms at 1080p: too slow for live use.
- `VTFrameProcessor` logs "Resolved compile flags" lines to stderr on session start; harmless.
- The performance test (`PerformanceTest`, `pixel-bench test`) is **paced like a live stream** (source pictures every 33 ms, one AI upscale started per 16.7 ms refresh with a 2-refresh deadline, generation concurrent) and counts missed deadlines; a stage fits at p95 ≤ 75 % of its deadline, the same limit the engine uses to drop AI upscaling. An earlier flat-out serialized version was meaningless (Performance measured slower than Quality). `PIXEL_TEST_TRACE=1` prints per-stage timings and a miss breakdown; `PIXEL_TEST_PIPELINED=<depth>` overrides the pipeline depth (0 = synchronous). On the M3, synchronous AI 4K takes 18–30 ms with frame generation running and does not fit; 2-deep pipelined it lands at p95 ~18–24 ms of 33 ms with 1–3 % missed (coincident GPU-wide stalls), right at the 1 % limit.

### PixelFrameGen: MetalFX frame interpolation (experimental, macOS 26+)

- `EngineSettings.generator = .metalFX` → `MetalFXFrameGenerator` (`Sources/PixelGPU/MetalFXFrameGen.swift`) wraps `MTLFXFrameInterpolator`. Video has no depth or motion vectors, so the motion comes from Pixel's DIS flow (`motionBwd`, B → A, upsampled to full-res rg16Float by `mfx_motion`) and depth is a flat depth32Float plane. Runtime check: `MTLFXFrameInterpolatorDescriptor.supportsDevice`.
- MetalFX has no phase input: midpoints only (30 → 60). Other phases, scene cuts and the warm-up use optical flow. After a history reset MetalFX returns a plain copy of A for the first **2 pairs** (measured), so `encodeMidpoint` reports `warm` and the engine shows flow until it's warm. History resets on its own when a pair doesn't start where the last one ended (frame IDs are monotonic).
- Measured on M3 (synthetic scene, `MetalFXTests`): 1080p MetalFX ~48–51 dB vs flow ~44 dB, 6–15 ms GPU per midpoint. `pixel-bench live --file <clip> --metalfx` holds 60 fps with 0 late frames.
- File audio: `FileAudioPlayer` (its own AVAssetReader, AVAudioPlayerNode) plays on the same host clock as the video, delayed by the planner latency. It re-anchors when that latency moves by more than 30 ms. `pixel-bench clip <out.mp4>` writes a 1080p30 test clip with a beep every second for A/V checks.

### Games, detection, Enhanced profiles

- Games tab = the linked account's own games: `PSNLibrary` (PixelInput) merges purchases (`entitlement/v2/users/me/internal/entitlements`, active PS4/PS5 game entitlements) with play history (`gamelist/v2/users/me/titles`, adds disc games + play time), one entry per title ID and per name (a PS4+PS5 pair shows once, as PS5). Endpoints follow PSNAWP. Not linked → link prompt, no Store grid. Every game opens `GamePage` (`AppModel.openGame`), filled by `PSNGameInfo`: Store details from `catalog/v2/titles/{id}_00/concepts` (needs a country/language the Store sells in: French in the US returns `{errorCode: 3166081}`, so it tries Mac locale → language's home region → US English; fields: `descriptions[].desc` SHORT/LONG, `releaseDate.date`, `contentRating`, `starRating`, `media.images[].type` with `GAMEHUB_COVER_ART` = 16:9 hero art, `accessibilityNotices`, `defaultProduct`) and trophies from `trophy/v1/users/me/titles/trophyTitles?npTitleIds={id}_00` (incl. `rarestTrophies`). Page theme = two dominant art colours (`ArtPalette`) as full-page gradients; no hard edges anywhere (hero art is masked to exact size). `PIXEL_DUMP_PSN=<dir>` writes raw PSN replies there. Grid filters: Enhanced / Installed toggles.
- Catalog: `GameCatalog` (PixelInput) pages the PlayStation Store's public GraphQL (`categoryGridRetrieve`, PS5 category `d71e8e6d…`, persisted-query hash in the file) **60 products per request**, now only for the game picker's search (`LoadMoreSentinel`); nothing is downloaded up front. No class filter: Rockstar sells GTA only as "Game Bundle". Product IDs embed the PS5 title ID (`UP9000-PPSA03016_00-…`); `LOGO` media is the real transparent logo.
- Supported/Enhanced games: `SupportedGames.all` (PixelEngine) with aliases, US title IDs and a tuning; `storeEntries` pins their Store art so logos show without loading the catalog. `EngineSettings.enhanced(for:)` puts the profile on top of the user's settings (user's "Off" wins); `AppModel.pushSettings()` sends that to the engine, persisted settings stay the user's.
- Detection order (`AppModel.detectGame`): manual pick → PS4 discovery `running-app-*` fields → PSN presence (`PSNPresence`, PlayStation App OAuth client, refresh token in Keychain service `app.veyra.mac.psn`, polled every 5 s while streaming/capturing) → file name. **A PS5 does not send `running-app-*` in discovery** (checked with `pixel-bench devices`), so PS5 needs PSN linked.
- My shell sandbox can't reach Sony hosts; the app can.
- Launch on PS5: `PSNCloud` uses the PlayStation App's cloud API (`m.np.playstation.com/api/cloudAssistedNavigation/v2/users/me`): `GET /clients?platform=PS5&includeFields=device,systemData` lists consoles (`duid`) and installed titles; `POST /commands` with `{"commandDetail":{"platform":"PS5","duid":…,"commandType":"launchTitle","parameters":{"titleIds":[…]}}}` starts a game (also `enterWorkingMode`/`enterRestMode`). Source: hudsonbrendon/ha-playstation REVERSE_ENGINEERING.md. Needs "Stay connected to the internet" in rest mode.
- PSN linking in the app: the user's DNS filter blocks `my.account.sony.com` (Sony's login SPA), so the working path is pasting an `npsso` (`PSNPresence.link(npsso:)`, cookie sent with `httpShouldHandleCookies = false`, redirects refused). Launch the app with `open -n "build/Pixel Dev.app"` (launching from the sandboxed shell inherits its network block).

### Remote Play specifics

- chiaki-ng is pinned to the same commit as upstream Veyra (`0e169501…`), built with **Mbed TLS 2.28**. The bridge must compile with identical defines and the exact 2.28 headers shipped in `ThirdParty/chiaki/include`; otherwise `ChiakiSession`'s layout differs and callbacks/log pointers get corrupted (this happened — the `#error`/`_Static_assert` guards in `pixel_remoteplay.c` exist for that reason).
- Pairing material lives only in the login Keychain. The file-based keychain rejects `kSecReturnData` with `kSecMatchLimitAll`, so `RemotePlayKeychain.all()` lists accounts first, then reads each.
- chiaki INFO logging is off on purpose: it hex-dumps session messages.
- Default stream is 30 fps with automatic bitrate (`NetworkAdvisor`); Pixel generates 60. AWDL is paused only via `NetworkAdvisor.pauseAWDLWhileRunning()` after an explicit user click (one admin prompt; a root watcher restores it when the app exits).

## Licensing

GPL-3.0 (same as upstream). Binaries linked with chiaki-ng are also subject to AGPL-3.0 with OpenSSL exception. When adapting code or algorithms from upstream Veyra or chiaki-ng, record it in `NOTICE.md`; third-party license texts live in `licenses/`.
