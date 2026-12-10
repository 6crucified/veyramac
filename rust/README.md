# Pixel in Rust

Full rewrite of Pixel (Swift/SwiftUI) in Rust, UI in [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui).
`scripts/build-app.sh` now builds `build/Pixel Dev.app` (releases: `build/Pixel.app`) from this workspace. The Swift sources under `../Sources` stay for reference until the Rust app has been used day to day.

```bash
cargo build
cargo test
```

## Crates and Swift mapping

| Crate | Replaces | Main deps | Status |
|---|---|---|---|
| `pixel-core` | `PixelCore` | none | **done** (38 tests) |
| `pixel-gpu` | `PixelGPU` | `objc2-metal`, `objc2-core-video`, `objc2-metal-fx`, `objc2-video-toolbox` | **done**: flow interpolation, MetalFX, Apple AI upscale + frame gen (13 GPU tests, PSNR identical to Swift) |
| `pixel-input` | `PixelInput` | `objc2-av-foundation`, `objc2-video-toolbox`, `ureq`, `security-framework` | **done**: file, capture card, Remote Play, PSN, discovery, keychain, gamepad, haptics (18 tests) |
| `chiaki-sys` | `CChiakiBridge` | `cc` over `pixel_remoteplay.h` | **done** (same defines and Mbed TLS 2.28 headers as Swift) |
| `pixel-engine` | `PixelEngine` | `objc2-quartz-core` (CAMetalLayer, CADisplayLink) | **done**: engine, presentation view, pipelined upscaler, performance test (8 tests) |
| `pixel-app` | `PixelMac` | `gpui` (`runtime_shaders`, CLT only) | **done**: every pane, onboarding, sheets, menus; video views sit under gpui's view |
| `pixel-bench` | `PixelBench` | none | **done**: `gpu`, `live`, `test`, `sr`, `devices`, `file`, `clip` |

## Phases

1. **Core** (done): data contracts, `ContentCadence`, `PresentationPlanner`, `StreamClock`,
   `SyntheticScene`, `PerformanceVerdict`. Pure Rust, platform-free.
2. **GPU**: `MetalContext`, `FrameInterpolator` (DIS flow, splat/resolve/fill/composite).
   Shaders: reuse the MSL source from `Shaders.swift` as a `.metal` file, compiled at runtime
   with `newLibraryWithSource` (same CLT-only constraint). Port GPU tests (PSNR on the synthetic scene).
   Then `NeuralVideo` (VTFrameProcessor) and `MetalFXFrameGen`.
3. **Input**: file provider (AVAssetReader) + synthetic pattern first, then capture card,
   then Remote Play (chiaki-sys, VideoToolbox H.26x decode, Opus, gamepad), PSN clients.
4. **Engine**: provider → GPU → planner wiring, metrics, quality adaptation, presentation
   on a CAMetalLayer with a CADisplayLink thread. `pixel-bench gpu|live` to compare with Swift numbers.
5. **App (gpui)**: rebuild every pane with the same layout and look as the SwiftUI app
   (sidebar, Games grid + per-game page themed from art, Remote Play pane, onboarding,
   settings, performance test, DualSense view). Video view = gpui element hosting the
   engine's CAMetalLayer as a sublayer of the window's view.
6. **Cutover**: `scripts/build-app.sh` builds the Rust bundle; remove Swift sources.

## Rules carried over from the Swift app

- Toolchain: no full Xcode needed; Metal shaders compiled at runtime.
- Homebrew is x86_64 here: never link its libraries into arm64 builds.
- chiaki-ng: same pinned commit, Mbed TLS 2.28, identical defines (struct layout must match).
- Engine invariants (slot ref-counting, no `presentLock` → engine-queue wait, per-slot readback
  buffers, ≤2 ingests in flight) hold in the Rust engine too.

## App notes

- Video: the engine's `PresentationView`s (CAMetalLayer + CADisplayLink) are added under
  gpui's view in the same window; gpui draws with a transparent background, so overlays
  still draw on top of the picture. A `canvas` element reports the slot's bounds each frame.
- gpui layout: `flex_1()` has a 0 % basis, which behaves like content width inside scroll
  containers; use `.flex_basis(px(0.)).min_w_0()` where columns must share space.
- macOS stops drawing covered windows (gpui and the video views both pause), so a window
  screenshot of a covered window is stale.
- Test switches: `PIXEL_NO_KEYCHAIN=1` (skip Keychain reads, avoids the access prompt each
  rebuild), `PIXEL_PANE=<pane title>` (open a pane), `PIXEL_DEBUG_VIEWS=1` (log video view
  frames), plus `PIXEL_AUTOSTART=pattern|remoteplay` as before.
- Split compare (Settings → Frame generation, `EngineSettings::split_compare`): on generated
  refreshes the left half of the output is overwritten with the last real picture, so the left
  half plays at the source rate and the right half with frame generation. One blit per
  generated refresh (`pixel_gpu::readback::encode_split_compare`); real refreshes are untouched.
