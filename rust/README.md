# Pixel in Rust

Full rewrite of Pixel (Swift/SwiftUI) in Rust, UI in [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui).
The Swift app under `../Sources` stays the shipping app until the Rust one reaches parity.

```bash
cargo build
cargo test
```

## Crates and Swift mapping

| Crate | Replaces | Main deps | Status |
|---|---|---|---|
| `pixel-core` | `PixelCore` | none | **done**, all Swift tests ported (38 pass) |
| `pixel-gpu` | `PixelGPU` | `objc2-metal`, `objc2-core-video`, `objc2-metal-fx`, `objc2-video-toolbox` | **done**: flow interpolation, MetalFX, Apple AI upscale + frame gen (13 GPU tests, PSNR identical to Swift). PipelinedUpscaler moves to pixel-engine |
| `pixel-input` | `PixelInput` | `objc2-av-foundation`, `objc2-video-toolbox`, `reqwest`, `security-framework` | todo |
| `chiaki-sys` | `CChiakiBridge` | `cc`, `bindgen` over `pixel_remoteplay.h` | todo |
| `pixel-engine` | `PixelEngine` | `objc2-quartz-core` (CAMetalLayer, CADisplayLink) | todo |
| `pixel-app` | `PixelMac` | `gpui` | todo |
| `pixel-bench` | `PixelBench` | none yet | `gpu` mode done; `live`, `file`, `test` need the engine |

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
