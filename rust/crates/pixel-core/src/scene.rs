// SPDX-License-Identifier: GPL-3.0-only
//! Deterministic moving test scene with exact ground truth at any instant:
//! a panning textured background and an opaque textured object moving the
//! other way (so there are real occlusions and disocclusions). Positions are
//! integers at every half frame, so the true midpoint picture is rendered
//! exactly and interpolation quality can be measured (PSNR) without a
//! reference implementation.

use std::sync::Arc;

const BG_SIZE: usize = 1024;
const OBJ_SIZE: usize = 256;

#[derive(Clone)]
pub struct SyntheticScene {
    pub width: usize,
    pub height: usize,
    /// Motion per source frame in pixels; use even numbers for exact midpoints.
    pub camera_step: (i64, i64),
    pub object_step: (i64, i64),
    pub object_size: usize,
    /// 1024x1024 BGRA (little-endian u32: B | G<<8 | R<<16 | A<<24).
    bg_texture: Arc<Vec<u32>>,
    /// 256x256 BGRA.
    obj_texture: Arc<Vec<u32>>,
}

impl Default for SyntheticScene {
    fn default() -> Self {
        Self::new(1920, 1080, (24, -8), (-36, 14), 320, 7)
    }
}

impl SyntheticScene {
    pub fn new(
        width: usize,
        height: usize,
        camera_step: (i64, i64),
        object_step: (i64, i64),
        object_size: usize,
        seed: u64,
    ) -> Self {
        let mut rng = SplitMix::new(seed);
        let bg = make_texture(BG_SIZE, &mut rng, 140, (1.0, 0.9, 0.8));
        let obj = make_texture(OBJ_SIZE, &mut rng, 30, (0.5, 0.8, 1.2));
        Self {
            width,
            height,
            camera_step,
            object_step,
            object_size,
            bg_texture: Arc::new(bg),
            obj_texture: Arc::new(obj),
        }
    }

    /// Renders the scene at continuous frame time `t` (t = 0, 1, 2 are source
    /// frames; 0.5 is the true midpoint) into a new tightly packed BGRA buffer.
    pub fn render(&self, t: f64) -> Vec<u32> {
        let mut out = vec![0u32; self.width * self.height];
        self.render_into(t, &mut out, self.width);
        out
    }

    /// Renders into `dst` with `row_words` u32s per row (CVPixelBuffer stride / 4).
    pub fn render_into(&self, t: f64, dst: &mut [u32], row_words: usize) {
        let (w, h, os) = (self.width as i64, self.height as i64, self.object_size as i64);
        let cx = (self.camera_step.0 as f64 * t).round() as i64;
        let cy = (self.camera_step.1 as f64 * t).round() as i64;
        let ox = w / 2 - os / 2 + (self.object_step.0 as f64 * t).round() as i64 - self.object_step.0;
        let oy = h / 2 - os / 2 + (self.object_step.1 as f64 * t).round() as i64 - self.object_step.1;
        let bm = BG_SIZE as i64 - 1;
        let om = OBJ_SIZE as i64;
        let (bg, obj) = (&self.bg_texture[..], &self.obj_texture[..]);
        for y in 0..h {
            let row = &mut dst[y as usize * row_words..y as usize * row_words + self.width];
            let by = (((y + cy) & bm) * BG_SIZE as i64) as usize;
            let in_obj_y = y >= oy && y < oy + os;
            let obj_row = if in_obj_y { ((y - oy) * om / os) * om } else { 0 };
            for x in 0..w {
                row[x as usize] = if in_obj_y && x >= ox && x < ox + os {
                    obj[(obj_row + (x - ox) * om / os) as usize]
                } else {
                    bg[by + ((x + cx) & bm) as usize]
                };
            }
        }
    }
}

fn make_texture(size: usize, rng: &mut SplitMix, shapes: usize, tint: (f64, f64, f64)) -> Vec<u32> {
    // Smooth value noise base + random hard-edged rectangles/discs (game-like edges).
    let mut chan = [vec![0f32; size * size], vec![0f32; size * size], vec![0f32; size * size]];
    let cell = 32;
    let grid_n = size / cell + 2;
    let lattice: Vec<f32> = (0..grid_n * grid_n * 3).map(|_| rng.next_unit() as f32).collect();
    let l = |a: usize, b: usize, c: usize| lattice[((b % grid_n) * grid_n + (a % grid_n)) * 3 + c];
    for y in 0..size {
        let (gy, fy) = (y / cell, (y % cell) as f32 / cell as f32);
        let sy = fy * fy * (3.0 - 2.0 * fy);
        for x in 0..size {
            let (gx, fx) = (x / cell, (x % cell) as f32 / cell as f32);
            let sx = fx * fx * (3.0 - 2.0 * fx);
            for (c, ch) in chan.iter_mut().enumerate() {
                let v = (l(gx, gy, c) * (1.0 - sx) + l(gx + 1, gy, c) * sx) * (1.0 - sy)
                    + (l(gx, gy + 1, c) * (1.0 - sx) + l(gx + 1, gy + 1, c) * sx) * sy;
                ch[y * size + x] = v;
            }
        }
    }
    for _ in 0..shapes {
        let w = 8 + (rng.next_unit() * 90.0) as usize;
        let h = 8 + (rng.next_unit() * 90.0) as usize;
        let x0 = (rng.next_unit() * size as f64) as usize;
        let y0 = (rng.next_unit() * size as f64) as usize;
        let col = [rng.next_unit() as f32, rng.next_unit() as f32, rng.next_unit() as f32];
        let disc = rng.next_unit() < 0.4;
        for yy in 0..h {
            for xx in 0..w {
                if disc {
                    let dx = xx as f32 - w as f32 / 2.0;
                    let dy = yy as f32 - h as f32 / 2.0;
                    // integer division on purpose (matches the Swift original)
                    if dx * dx / ((w * w / 4) as f32) + dy * dy / ((h * h / 4) as f32) > 1.0 {
                        continue;
                    }
                }
                let i = ((y0 + yy) % size) * size + (x0 + xx) % size;
                for c in 0..3 {
                    chan[c][i] = col[c];
                }
            }
        }
    }
    let q = |v: f32, k: f64| -> u32 { (v as f64 * 255.0 * k).clamp(0.0, 255.0) as u32 };
    (0..size * size)
        .map(|i| q(chan[2][i], tint.2) | (q(chan[1][i], tint.1) << 8) | (q(chan[0][i], tint.0) << 16) | (0xFF << 24))
        .collect()
}

/// Small deterministic PRNG (SplitMix64).
#[derive(Clone, Debug)]
pub struct SplitMix {
    state: u64,
}

impl SplitMix {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Peak signal-to-noise ratio between two BGRA buffers (RGB only), dB.
/// `border` excludes an edge band where content enters/leaves the frame.
pub fn psnr_bgra(a: &[u8], b: &[u8], width: usize, height: usize, border: usize) -> f64 {
    let mut se = 0f64;
    let mut n = 0usize;
    for y in border..height.saturating_sub(border) {
        for x in border..width.saturating_sub(border) {
            let i = (y * width + x) * 4;
            for c in 0..3 {
                let d = a[i + c] as f64 - b[i + c] as f64;
                se += d * d;
            }
            n += 3;
        }
    }
    let mse = se / n.max(1) as f64;
    if mse == 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() }
}

/// Reinterprets packed BGRA words as bytes (B, G, R, A order).
pub fn bgra_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}
