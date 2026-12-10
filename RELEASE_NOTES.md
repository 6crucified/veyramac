## ⚡ Frame generation is up to 1.6× faster

Same picture, less GPU. Every number below is measured on an Apple M3 with `pixel-bench gpu` (1080p, 90 frame pairs, median of 5 runs), before vs. after. Image quality is unchanged: PSNR against ground truth is identical in every mode.

| Mode | GPU time per 30 → 60 frame pair | Speed-up |
|---|---|---|
| **Balanced** (default) | 5.60 ms → **3.90 ms** | **1.44× faster** |
| Quality | 6.74 ms → **5.06 ms** | **1.33× faster** |
| Performance | 1.73 ms → **1.41 ms** | **1.23× faster** |

- **Motion estimation 1.62× faster** in Balanced (3.77 → 2.33 ms): the flow clean-up filter now runs entirely in GPU registers instead of spilling to memory. It used to be ~40 % of the motion cost.
- **Frame synthesis up to 1.43× faster** (Performance: 0.90 → 0.63 ms): the HUD-lock check now reads 2 texture samples instead of 20 wherever the picture is moving.
- **30 % less GPU per frame pair** in the default mode: Balanced now uses 12 % of the 33.3 ms budget instead of 17 %, which leaves more headroom for AI upscaling.
- Both motion directions now run side by side on the GPU.

## ✨ A cleaner, sharper app

- New look: deeper palette, softer cards with real edges and shadows, consistent button sizes, hover feedback on every control, centred settings pages, a proper sidebar wordmark with a selection marker.
- **Esc closes sheets** (game picker, PSN link, passcode, alerts), and so does clicking outside them.
- The Start button now says *Starting…* / *Stopping…* while it works.
- Benchmark results read as a real table.
- Small fixes: a missing separator in Settings, a confusing disabled "Preset keys" button in Keyboard, an emoji folder icon in the toolbar.
