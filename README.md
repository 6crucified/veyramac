# Veyra for macOS

A native Apple Silicon port of [Veyra](https://github.com/Likely7/Veyra-NRVideo).
It does real-time frame interpolation for console gameplay: take a 1080p30 PS5
feed from an HDMI capture card, over PlayStation Remote Play, or from a video
file, generate a motion-compensated picture between every pair of source
pictures, and show the result at 60 Hz or more.

![Dashboard running the built-in test pattern: 60 Hz in, 30 unique fps detected, 60 fps out with 30 generated](docs/images/dashboard-test-pattern.jpg)

* **Generated frames are real interpolations.** Each one comes from optical flow
  computed in both directions between pictures A and B, occlusion-aware
  forward splatting to the intermediate time, hole filling and weighted
  compositing, all on Metal. Frames are never duplicated and the reported FPS
  is never inflated. The UI counts real and generated pictures separately, and
  *Mark generated frames* tints the generated ones.
* **It works out the real source rate.** A 30 fps game inside a 60 Hz HDMI
  signal repeats each picture. Veyra drops the repeats on the GPU and measures
  the content rate. It interpolates only when the output rate is at least
  1.45× the source rate, so 30→60 is interpolated and 60→60 passes through.
* **Three inputs feed one engine:** HDMI capture card (AVFoundation),
  PlayStation Remote Play (chiaki-ng + VideoToolbox), and test video or file.

* **AI on the Neural Engine (macOS 26+):** *AI Super Resolution* upscales the
  output 2× (1080p → 3840×2160) with Apple's machine-learning scaler in
  VideoToolbox, and *Apple AI frame interpolation* can replace Veyra's optical
  flow as the frame generator. Both are optional, and Settings › Display and
  Settings › Frame generation say what each costs.

Upstream Veyra uses vendor runtimes (NVIDIA VFG, DLSS-G, FSR, XeSS) that do not
exist on macOS. This port's default generator is a Metal optical-flow
interpolator (see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)); the AI paths
use Apple's own models through `VTFrameProcessor`, with no downloaded weights.

## Requirements

* A Mac with Apple Silicon (developed on a MacBook Air M3 with 16 GB) running macOS 14 or later.
* Xcode **or** the Command Line Tools only (`xcode-select --install`). Full
  Xcode is not required: shaders compile at runtime and the app bundle is
  assembled by a script.
* Optional, for Remote Play: `cmake` is fetched automatically into a private
  Python venv. Homebrew is not used.

## Build

```bash
swift build -c release
```

```bash
scripts/build-app.sh --open
```

`scripts/build-app.sh` produces `build/Veyra.app` (arm64, ad-hoc signed,
Info.plist with camera and local-network usage strings).

### Remote Play backend (optional)

```bash
scripts/build-chiaki.sh
```

This builds chiaki-ng's C library (pinned to the same commit as upstream
Veyra) and its dependencies from source for arm64, into
`ThirdParty/chiaki/`. `Package.swift` detects it and links the Remote Play
session backend. Without it, everything else still builds; console discovery
works, and sessions report "backend not built". The first build takes about
3 minutes.

## Test and benchmark

```bash
swift test
```

```bash
swift build -c release --product veyra-bench && .build/release/veyra-bench gpu
```

| Command | What it checks |
|---|---|
| `swift test` | 32 tests: optical-flow accuracy (sub-pixel, 64 px/frame pans), interpolation PSNR against exact ground truth at phases 0.5 and 0.25, repeat detection, scene-cut detection, NV12 ingest, cadence and dedup logic, output-planner phase lock (30→60, 30→120, 24→60), pass-through, late fallback, performance-test verdict and a short performance-test run |
| `veyra-bench gpu` | Per-stage GPU timing and PSNR at 1080p for each quality mode |
| `veyra-bench live` | Engine end to end with the synthetic 60 Hz/30 fps source and a virtual 60 Hz display: cadence, latency, drops |
| `veyra-bench file in.mp4 out.mov` | Offline 2× frame-rate conversion of any video (verification on real footage) |
| `veyra-bench sr` | AI super resolution stage timing, 1080p → 4K (GPU split / Neural Engine / GPU merge) |
| `veyra-bench test` | The in-app performance test, headless: Yes/No for 30→60 fps with 4K output |
| `veyra-bench devices` | Capture-device enumeration, PS5 discovery, Remote Play backend status |

Measured results are in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
In short, on an M3 at 1080p with Balanced quality: motion takes 3.8 ms and
synthesis 1.3 ms of GPU time per source pair, against a 33 ms budget.

## Usage

On first launch a **setup assistant** asks how the PS5 is connected (Remote
Play, capture card, or demo) and walks through the rest: it finds the console,
handles **Sign in with PlayStation** and the Link Device PIN, checks the
network (Ethernet vs. Wi-Fi), picks the bitrate, and offers a one-click fix for
Wi-Fi stutter (pausing AirDrop/Handoff while Veyra is open; restored
automatically on quit). Reopen it any time from **Veyra › Setup Assistant…**.
Afterwards the Dashboard shows a **Play on <console>** button.

Manual control:

1. **Pick a source** in the toolbar: *HDMI Capture Card*, *PlayStation Remote
   Play* or *Test Video / File*. **Stream › Start Test Pattern** (⇧⌘T) runs
   the built-in synthetic scene without any hardware.
2. Press **Start** (⌘↩). The Dashboard shows input and output previews, input,
   source, output and generated FPS, latency, GPU time, GPU load and status.
3. **Performance Test** (sidebar) answers Yes or No: can this Mac boost a
   1080p30 source to 60 fps and upscale every output picture to 4K (with AI
   Super Resolution when it is on)? It runs generation and upscaling together
   flat out for about 35 seconds (each quality mode and Apple AI, then
   sustained load to catch thermal slowdown), requires 50 % headroom, and
   recommends the best mode that fits. When AI 4K does not fit, it also checks
   standard 4K upscaling. On an M3 MacBook Air: AI 4K takes ~23 ms per source
   frame (No); standard 4K takes ~10 ms (Yes).
4. **Full screen output** (⌃⌘F) opens the output on the display chosen in
   Settings › Display.

### Capture card (PS5 → HDMI → USB capture → Mac)

* On the PS5, turn off **Settings › System › HDMI › Enable HDCP**. With HDCP on,
  the console encrypts HDMI and capture cards show black. Veyra does not and
  will not circumvent HDCP.
* Set the PS5 to 1080p, with **HDR off** (Veyra processes SDR Rec. 709). Use
  60 Hz output: GTA-style 30 fps games then arrive as 30 unique pictures in a
  60 Hz signal, and Veyra removes the repeats automatically.
* UVC-class cards (Elgato HD60 X / Cam Link, AVerMedia, generic MS2130/MS2109
  dongles) appear as cameras. macOS asks for camera permission the first time.
* Cards that need a vendor driver or only deliver MJPEG at 1080p60 may be
  limited: MJPEG is decoded by macOS before Veyra sees it.

### PlayStation Remote Play

1. Open **Remote Play** and press **Search**. Your PS5 (on, or in rest mode
   with Remote Play enabled) should appear.
2. On the PS5, go to **Settings › System › Remote Play › Link Device** to get
   an 8-digit PIN. Enter the console IP, your **PSN account ID** (base64 or
   decimal; chiaki-ng's documentation explains how to look it up) and the PIN,
   then press **Pair**. Pairing keys are kept only in your login Keychain.
3. Select the console as the input and press **Start**. Veyra wakes it from rest
   mode, connects, decodes H.264/HEVC with VideoToolbox, plays audio delayed to
   match the video, and forwards a connected game controller (DualSense, Xbox
   or MFi).
4. Stream at **60 fps** when the game supports it. Remote Play then needs no
   interpolation on a 60 Hz display, and Veyra passes it through. A 30 fps game
   streamed at 60 shows up as repeats and is interpolated; a 30 fps stream is
   interpolated too.

## Repository layout

```
Sources/VeyraCore     frame contracts, cadence/dedup, output planner, synthetic scene (pure Swift)
Sources/VeyraGPU      Metal shaders (runtime-compiled), ingest, DIS motion, synthesis, readback
Sources/VeyraInput    CaptureCardProvider, FileVideoProvider, RemotePlayProvider, H26xDecoder, PS5Discovery
Sources/CChiakiBridge narrow C API over chiaki-ng (compiles to stubs without it)
Sources/VeyraEngine   Engine (slots, pipeline, metrics), PresentationView (CAMetalLayer + CADisplayLink)
Sources/VeyraMac      SwiftUI app: Dashboard, Settings, Remote Play, Diagnostics
Sources/VeyraBench    veyra-bench CLI
scripts/              build-app.sh, build-chiaki.sh
```

## Known limitations

* **No AI model.** No Core ML frame-interpolation model ships with this port
  (see docs/ARCHITECTURE.md, "Why not a neural model"). Quality is that of a
  good optical-flow interpolator: large uniform areas, periodic textures,
  transparent overlays and HUD elements over motion can show ghosting.
  Content with no real correspondence, such as per-frame noise or particles,
  gets blended.
* **Latency.** Interpolating between A and B means waiting for B. Total latency
  is one source interval (33 ms at 30 fps) plus capture/transport and
  processing. It measured about 66 ms from content to display in the headless
  run. Like upstream, frame generation improves smoothness, not responsiveness.
* **SDR only.** 10-bit or HDR input is converted as 8-bit Rec. 709.
* **Remote Play** was built and linked, and discovery was exercised on the
  LAN, but no PS5 was available here. Pairing and streaming against a real
  console are **untested**. Network RTT comes from the console's discovery
  reply time, because chiaki-ng does not expose stream RTT.
* **Capture cards.** No HDMI capture card was attached during development.
  AVFoundation enumeration was verified with the built-in and Continuity
  cameras. The capture path itself is standard AVCaptureVideoDataOutput.
* **GPU load** shows whole-GPU utilisation from the driver, not Veyra's own
  share. Veyra's own GPU time per stage is shown separately.

## License

GPL-3.0, as upstream Veyra. See [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
Binaries linked with the optional chiaki-ng backend are also subject to
AGPL-3.0 (with OpenSSL exception) for the combined work.
