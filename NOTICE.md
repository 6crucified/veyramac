# Notices

**Pixel for macOS** is a native Apple Silicon port of **Veyra**
(https://github.com/Likely7/Veyra-NRVideo), created by Likely7 and its
contributors. It is licensed under the **GNU General Public License v3.0**
(`LICENSE`), the same license as upstream Veyra.

## What comes from upstream Veyra

This port does not copy Veyra's Windows source files. Upstream depends on
D3D12, Win32 capture and vendor runtimes (NVIDIA VFG/DLSS-FG/NGX, AMD FSR/AMF,
Intel XeSS), and none of those run on macOS. What the port takes from Veyra is
its architecture and algorithms, re-implemented for Metal and AVFoundation.
Each item lists the upstream file and the macOS file that implements it:

| Upstream Veyra (commit `c6633121`) | macOS port |
|---|---|
| `include/veyra/pipeline/FramePacket.h`, `guidance/IGuidanceProvider.h` (source-agnostic frame contract; motion current→previous plus confidence) | `Sources/PixelCore/VideoFrame.swift`, `VideoInputProvider.swift` |
| `include/veyra/engine/ContentDedup.h`, `ContentCadence.h` (repeated-picture removal, clamped phase-locked cadence, content-rate detection) | `Sources/PixelCore/ContentCadence.swift`, `picture_diff` kernel |
| `third_party/gpu-dis` (GPU port of OpenCV DIS optical flow) | `dis_patch` / `dis_densify` kernels in `Sources/PixelGPU/Shaders.swift`: an independent Metal implementation of the same DIS structure |
| `shaders/FlowClaim.hlsl`, `shaders/FlowFill.hlsl` (atomic claims ranked by match quality; disocclusion fill) | `splat`, `resolve`, `fill_holes` kernels |
| `shaders/VfgShotChange.hlsl` (shot-change guard) | `MotionStats.isDiscontinuity` |
| `engine/PresentationScheduler`, `CfrTimeline` | `Sources/PixelCore/PresentationPlanner.swift` |
| `src/remoteplay/*` (chiaki-ng integration, pinned commit) | `Sources/CChiakiBridge`, `Sources/PixelInput/RemotePlay*.swift` |

## Third-party components

* **OpenCV DIS optical flow.** The algorithm follows `modules/video/src/dis_flow.cpp`
  by Intel Corporation and Willow Garage, as ported to the GPU in
  XeSS-GPU-Motion (`gggz114514-oss`, Apache-2.0) and vendored by Veyra. No
  OpenCV code is copied here, but the algorithm design is credited. Upstream
  terms are kept in `licenses/OpenCV-DIS-BSD.txt` and `licenses/Apache-2.0.txt`.
* **chiaki-ng** (https://github.com/streetpea/chiaki-ng), commit
  `0e16950165f06e5c3291537c2eeba6e852be7120`, the same pin as upstream Veyra.
  It provides the PlayStation Remote Play protocol, pairing and sessions.
  `Sources/PixelInput/PSNAccountLookup.swift` adapts chiaki-ng's PSN account-ID
  sign-in flow (`gui/src/psnaccountid.cpp`, `gui/include/psnaccountid.h`),
  including its public OAuth client identifiers.
  `Sources/PixelInput/ControllerFeedback.swift` follows chiaki-ng's DualSense
  feedback handling (`gui/src/streamsession.cpp`: haptics PCM format, routing it
  to a USB DualSense's actuator audio channels 3-4, rumble fallback from the PCM
  envelope; trigger effect bytes as passed to `Controller::SetTriggerEffects`).
  License: **AGPL-3.0-only with an OpenSSL exception** (`licenses/remoteplay/CHIAKI_AGPL3_OPENSSL.txt`,
  `licenses/AGPL-3.0.txt`). `scripts/build-chiaki.sh` builds it from source. A
  binary that links it is a combined work under GPL-3.0 §13 and AGPL-3.0, so
  anyone distributing such a binary must offer the corresponding source of
  the whole combination, including to users who interact with it over a network.
* **PSNAWP** (https://github.com/isFakeAccount/psnawp, MIT). `Sources/PixelInput/PSNLibrary.swift`
  calls the PSN endpoints PSNAWP documents for a user's purchased games
  (entitlements) and played titles (gamelist), with its request parameters.
  No PSNAWP code is copied.
* Libraries built for chiaki-ng: **Mbed TLS** (Apache-2.0), **curl** (curl
  license), **json-c** (MIT), **miniupnpc** (BSD-3), **libevent** (BSD-3),
  **nanopb** (zlib), **Jerasure / GF-Complete** (BSD-3). Their license texts
  are in `licenses/remoteplay/`.

PlayStation, PS5, DualSense and Remote Play are trademarks of Sony Interactive
Entertainment. This project is not affiliated with or endorsed by Sony, Apple,
NVIDIA, AMD or Intel.
