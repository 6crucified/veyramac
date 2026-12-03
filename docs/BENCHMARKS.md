# Benchmarks

Measured on a **MacBook Air M3 (10-core GPU, 16 GB)**, macOS 27.3, on AC
power and at nominal thermals. Numbers are GPU times from
`MTLCommandBuffer.gpuStartTime/gpuEndTime`. Reproduce them with
`swift build -c release --product veyra-bench`.

## Per-stage GPU cost, 1080p (`veyra-bench gpu --frames 60`)

Source: synthetic 1920×1080 scene with a 24 px/frame camera pan and an
occluding object moving the other way (36 px/frame). PSNR is measured against
the exact rendered midpoint, excluding a 32 px border.

| Quality | Flow res | Ingest ms | Motion ms (p50/p95) | Synth ms (p50/p95) | Per 30→60 pair ms | PSNR generated | PSNR duplicate | PSNR blend |
|---|---|---|---|---|---|---|---|---|
| Performance | 480x270 | 0.22 | 0.92/2.12 | 0.60/1.30 | 1.75 | 54.1 dB | 15.3 dB | 18.4 dB |
| Balanced | 960x540 | 0.21 | 3.77/3.91 | 1.29/1.34 | 5.27 | 55.0 dB | 15.3 dB | 18.4 dB |
| Quality | 960x540 | 0.21 | 4.91/4.96 | 1.28/1.32 | 6.40 | 54.4 dB | 15.3 dB | 18.4 dB |

At 30→60 the budget is 33.3 ms per source picture, and each one needs one
ingest, one motion pass and one synthesis. Balanced uses about 16% of it.

PSNR at 960×540 in `swift test` is 40.3, 40.7 and 42.9 dB at phase 0.5, and
36.9 dB at phase 0.25. Duplication scores 16.7 dB and blending 19.9 dB.

The synthetic scene is easier than game footage: it has opaque objects,
texture and no motion blur. Treat absolute PSNR as a regression signal, not a
quality claim.

## Engine end to end (`veyra-bench live --seconds 8`)

The test-pattern provider delivers 30 unique 1080p pictures per second inside
a 60 Hz transport, as a PS5 running a 30 fps game over HDMI does. A virtual
60 Hz display drives `renderOutput` half a refresh ahead.

```
Status: Generating frames: 30 → 60 fps (Balanced)
Transport 60.2 fps · content 29.9 fps (repeats removed: 246) · output 60.0 fps · generated 30.0 fps
Presented: real 243, generated 239, refreshes without new picture 0, late 1, discontinuities 0, engine drops 0
Output interval ms: p50 16.67 p99 16.67 max 16.67
Latency (content→display) 66.1 ms · arrival→motion ready 11.9 ms · motion GPU 9.04 ms · synthesis GPU 3.18 ms · render CPU p50 0.063 ms
Memory 262 MB · thermal nominal · GPU utilisation 37 %
```

* The content rate is detected correctly (29.9 fps from a 60 Hz transport),
  and every repeat is removed.
* Real and generated pictures alternate exactly, so every real picture is
  shown once and each midpoint lands at phase 0.5. The single late frame is
  at startup, before latency statistics settle.
* Latency is 66 ms from content to display: one 33 ms source interval (the
  interpolation floor), about 10 ms of test-pattern CPU rendering counted as
  transport, about 12 ms of processing, and the alignment that phase-locks
  output to content.
* Motion GPU time is higher than in the isolated benchmark (9 ms against
  3.8 ms). The live load is bursty, so the GPU runs at lower clocks, and it
  shares time with synthesis and presentation. With the app's UI running and
  other GPU clients active, 13–14 ms was observed, still well inside the
  budget.

## In the app

*Stream › Start Test Pattern* on the M3 showed 59.7 fps in, 29.9 fps unique,
60.0 fps out and 30.0 fps generated, with about 70 ms latency. See
`docs/images/dashboard-test-pattern.jpg` and `docs/images/diagnostics.jpg`.

## Input-lag reductions (Nov 2026)

* Planner waits for picture B only until the first output that needs it
  (at 30→60 the midpoint, 16.7 ms after A), plus the measured decision lead,
  instead of a whole source period. `swift test --filter justInTime`: with a
  4 ms lead, mean latency over all content/vsync phases drops by more than
  10 ms against a display link that decides a whole refresh ahead.
* Just-in-time rendering in the app (test pattern, Balanced, windowed, M3):
  the wake-up budget settled at 7.7–9 ms before vsync (was 16.7 ms), with no
  missed refreshes in 40 s. Planner latency was 58 ms, against about 66–70 ms
  before.
* `veyra-bench live --quality Performance`: 65.9 ms before, 49.4 ms after
  (default lead and `--lead 5` both land on the same 16.7 ms phase slot in
  this synthetic run; the saving depends on where content lands relative to
  vsync, so only the average across phases is meaningful).
* Controller input is event driven (was a 4 ms poll). The default latency
  mode stayed Balanced: Lowest trades more late (repeated) pictures for a
  few ms.

## Offline conversion (`veyra-bench file`)

`TestMedia/testsrc2-1080p30.mp4` was generated with ffmpeg as a 6 s 1080p30
`testsrc2` clip with scrolling. Converting it produced
`testsrc2-1080p60-veyra.mov`: 180 source plus 179 generated frames, with 359
frames at 60/1 confirmed by ffprobe. Motion took 3.8 ms and synthesis 1.3 ms
of GPU time. Visual inspection shows correct motion for bars and text. A faint
ghost appears where a semi-transparent moving line crosses the periodic,
per-frame-noisy checkerboard, a known hard case for optical flow.

## Not measured

* Live HDMI capture latency (no capture card attached) and Remote Play over a
  real network (no PS5 available).
* Long-duration thermal behaviour on battery.
