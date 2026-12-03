# Architecture

## Upstream Veyra, and what could come over

Veyra (Windows, C++20, Qt/QML, CMake + vcpkg) is a D3D12 enhancement graph.
Its sources are capture cards via Media Foundation/DirectShow and Magewell,
files via FFmpeg, PS5 Remote Play via chiaki-ng, and Xbox/Moonlight. Every
source feeds `EnhanceGraph`, which runs super resolution, denoising, HDR
and frame generation, and then a presenter. The frame-generation backends are
**vendor runtimes**:

| Upstream backend | Platform dependency | On macOS |
|---|---|---|
| NVIDIA Video Frame Generation (VFG), DLSS-G via NGX | NVIDIA RTX 40/50 driver, D3D12 | unavailable |
| AMD FSR 3 FG, AMF FRC | AMD driver, D3D12 | unavailable |
| Intel XeSS-FG | Intel driver, D3D12 | unavailable |
| Guidance: NVOF, FidelityFX OF, **GPU DIS** (`third_party/gpu-dis`) | D3D12 HLSL | **algorithm portable** |

Other Windows-specific pieces are D3D12 device, queues and fences, DXGI
present and swap chains, Win32/HWND, DPAPI credential storage, Media
Foundation capture, NVAPI/Reflex, and the OBS virtual camera.

These parts are portable and were re-implemented natively, without copying
Windows code:

* the source-agnostic frame contract (`FramePacket`, `IGuidanceProvider`:
  motion current→previous plus confidence) → `VideoFrame` / `VideoInputProvider`;
* repeated-picture removal and content cadence (`ContentDedup`, `ContentCadence`) → `ContentCadence.swift`;
* DIS optical flow (OpenCV-derived) → Metal `dis_patch` / `dis_densify`;
* disocclusion handling via quality-ranked atomic claims (`FlowClaim`, `FlowFill`) → `splat` / `resolve` / `fill_holes`;
* the shot-change guard (`VfgShotChange`) → `MotionStats.isDiscontinuity`;
* chiaki-ng Remote Play at the same pinned commit → `CChiakiBridge`.

## Pipeline

```
 provider thread            engine queue (serial)                processing MTLCommandQueue
 ───────────────            ─────────────────────                ──────────────────────────
 VideoFrame ───────────────► pick free slot ─► encode ingest ──► NV12/BGRA → RGBA8 + luma pyramid
 (CVPixelBuffer,             + picture_diff vs last kept          + coarse-level diff (dedup)
  host timestamps)                │ completion
                                  ▼
                            ContentCadence: repeat? ── yes ─► slot freed
                                  │ no: kept, content time
                                  ▼
                            encode motion(prev → new) ──────► DIS both directions, coarse→fine,
                                  │ completion                  median, fwd/bwd consistency
                                  ▼
                            prev.motionReady (unless scene cut)

 display link thread (CADisplayLink, per refresh)            present MTLCommandQueue
 ─────────────────────────────────────────────              ──────────────────────
 PresentationPlanner.plan(tick) → real(id) | generated(a,b,t) ──► splat → resolve → fill → composite
                                                                  → letterboxed blit → drawable
```

### Memory and copies

* Capture, VideoToolbox and AVAssetReader buffers are IOSurface-backed.
  Metal wraps them with `CVMetalTextureCache`, so there is no CPU copy. One GPU
  pass converts each picture into a pooled RGBA8 slot texture, so the
  capture/decoder buffer pool is released right away; holding those buffers
  starves AVFoundation.
* Eight slots are allocated once, along with flow textures per slot and
  synthesis scratch. Nothing is allocated per frame. The working set at 1080p
  is about 150 MB of textures, and the process footprint is about 260 MB.
* Reference counts keep a slot alive while any command buffer reads it.
  Ingest is bounded at two in flight; beyond that, frames are dropped and
  counted as engine drops. The live path never queues stale work.
* There are two command queues, so a 4–9 ms motion pass never blocks a vsync's
  synthesis or blit. The CPU never waits on the GPU on the live path; all
  readback (diff and motion stats, 16 bytes) happens in completion handlers.

### Motion estimation (DIS on Metal)

* The luma pyramid starts at half resolution (960×540 for 1080p) and goes down
  to about 60×34.
* There is one patch per SIMD-group: 8×8 patches with stride 4 (3 in
  Quality), 32 lanes × 2 pixels, and every reduction is a `simd_sum`. This
  avoids large per-thread arrays and register spills.
* Candidates are the coarse-level prediction (the default), its four corners,
  a temporal predictor (the previous pair's flow), zero, and a ±3 integer grid
  at the coarsest level, which covers pans beyond 200 px/frame at 1080p. A
  candidate must beat the default by a margin, so textureless patches keep the
  coherent coarse flow instead of an arbitrary tie-winner.
* Refinement is inverse-compositional Gauss–Newton on zero-mean gradients
  (mean-normalised SSD), 6/8/12 iterations, with DIS's rejection of updates
  that move more than a patch.
* Densification weights each overlapping patch by 1/max(1, |I₁(x+u) − I₀(x)|).
* Finalize computes forward-backward consistency and photometric error for
  both directions, plus frame statistics for scene-cut detection.

### Synthesis at phase t

1. Each flow pixel of A splats to `x + t·F_AB` (2×2 footprint). An
   `atomic_fetch_max` claim is keyed on consistency rank and pixel index, so
   the pixel that is also visible in B wins; occluded pixels fail the check.
   B is splatted the same way with `(1−t)·F_BA`.
2. Resolve turns claims into backward vectors from the output pixel into A
   and into B, each with a confidence `exp(−(c/σ)²)`.
3. Holes are disocclusions. Each borrows a nearby confident vector; when the
   other side sees the pixel, the candidate whose sample agrees with it wins,
   since uncovered background matches background.
4. Composite runs at full resolution. Vectors are fetched bilinearly where
   they agree and nearest across motion boundaries. The result is
   `(1−t)·w_A·A(p+v_A) + t·w_B·B(p+v_B)`, normalised.

### Output timing (PresentationPlanner)

* An output instant τ shows source instant `s = τ − L`. L is the smallest
  latency that has B and its motion ready when the first output after A that
  needs B is due: `(source period − one output interval) + decision lead +
  transport pXX + processing pXX + margin`, where pXX follows the latency mode
  (Lowest p75, Balanced p90, Smoothest p98). At 30→60 the midpoint is due
  16.7 ms after A, so B only has to be ready then, not a whole source period
  later. The decision lead is how long before the refresh the planner runs:
  a plain display link fires a whole refresh early; `PresentationView`
  renders just in time (`FramePacer`: it calibrates where presentation
  normally lands, then shrinks the wake-up budget towards the measured
  render time and backs off by 2 ms on any missed refresh). It is then rounded up so that output slots land on
  content times when the ratio is an integer (30→60, 30→120). In that case
  every real picture is shown exactly once, plus generated phases 0.5 (or
  0.25/0.5/0.75). Hysteresis keeps the lock stable while measured latencies
  fluctuate. Non-integer ratios such as 24→60 generate every picture at its
  true phase.
* If B or its motion field is late, a real picture is shown and latency adapts
  upward by 2 ms. Gaps over 120 ms and scene cuts are never interpolated.
* A target output rate lower than the display (60 on 120 Hz) presents on every
  n-th refresh.

### Remote Play

`RemotePlayProvider` drives chiaki-ng through `CChiakiBridge`, a C API in
which no chiaki struct crosses into Swift. Its parts:

* discovery: native UDP SRCH on port 9302, also used as an RTT probe;
* wake-up: chiaki;
* registration with PIN and PSN account ID: chiaki, with keys stored in the Keychain;
* session: chiaki;
* decode: VideoToolbox, Annex-B → AVCC, hardware decoder, NV12 IOSurface output;
* timing: a de-jitter clock that reconstructs the negotiated cadence from
  decode times with a sliding minimum offset, and advances on reported lost
  frames;
* audio: Opus through `AVAudioConverter` and `AVAudioPlayerNode`, with the
  queue depth held at the engine's current presentation latency for A/V sync;
* gamepad: GameController, mapped to the DualSense layout at 250 Hz;
* reconnects: exponential backoff, up to 5 attempts.

Content times come from `StreamClock`: the console's own 16-bit frame
number places each picture on the nominal grid (chiaki silently skips
P-frames while waiting for a keyframe, so counting delivered pictures
under-counts), shifted by a sliding-minimum arrival offset that follows
drops at once and rises slowly. Pictures with more than one missing stream
frame before them are never interpolated against their predecessor.

The engine claims a free slot for a new picture under the same lock the
display thread holds while it plans and retains, and never reuses a slot
still listed in `kept`, so a picture cannot be overwritten while shown.

Network RTT, packet loss, jitter, bitrate and decode latency are reported
separately from interpolation latency.

### Thermal and memory (fanless MacBook Air)

* When `ProcessInfo.thermalState` reaches `.serious`, the engine drops to
  Performance quality: quarter-resolution flow, about 1.8 ms per pair.
* A memory-pressure source flushes the CVMetalTextureCache and logs the event.
* The phys_footprint memory figure and the driver's whole-GPU utilisation
  appear in Diagnostics.

## Why not a neural model (yet)

Neural interpolators such as RIFE and FILM work well offline. A Core ML
conversion of RIFE 4.x at 1080p would be expected to cost on the order of
tens of milliseconds on an M3 GPU or ANE, which eats most of the 33 ms budget
at 30→60, adds latency, and makes a fanless Air throttle. That estimate was
not measured here. Model weights also carry their own licenses. The Metal DIS
interpolator runs at 5 ms per pair at Balanced. The engine is backend-agnostic
(`FrameInterpolator` encodes motion and synthesis into command buffers), so a
Core ML synthesis stage can be added later behind the same planner.

## Build system notes

* Shaders are a Swift string compiled with `makeLibrary(source:)` (about
  100 ms at startup), because the offline `metal` compiler ships only with
  Xcode.
* SwiftUI's `@State` is a macro whose plugin ships only with Xcode. The UI uses
  `ObservableObject` holders so it builds with the Command Line Tools.
* `scripts/build-chiaki.sh` uses a PyPI `cmake` (native arm64) because a
  Rosetta Homebrew cmake cannot drive the arm64-only CLT `xcrun`.
