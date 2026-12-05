// SPDX-License-Identifier: GPL-3.0-only
//! A game page's theme: the two main colours of its artwork, turned into a
//! dark gradient behind the page.

use gpui::Rgba;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArtPalette {
    pub primary: Rgba,
    pub secondary: Rgba,
}

fn hsb(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let d = mx - mn;
    let h = if d == 0.0 {
        0.0
    } else if mx == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if mx == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h, if mx == 0.0 { 0.0 } else { d / mx }, mx)
}

fn from_hsb(h: f32, s: f32, v: f32) -> Rgba {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - f * s), v * (1.0 - (1.0 - f) * s));
    let (r, g, b) = match i as i32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Rgba { r, g, b, a: 1.0 }
}

/// Same hue, pushed to a bright, saturated but not neon tone.
fn vivid(c: (f32, f32, f32)) -> Rgba {
    let (h, s, v) = hsb(c.0, c.1, c.2);
    let s = if s < 0.08 { s } else { s.clamp(0.55, 0.85) };
    from_hsb(h, s, v.clamp(0.7, 0.88))
}

impl ArtPalette {
    /// The most present colourful colour, then the most present one with a
    /// clearly different hue (or a lighter take on the first). Greys and near
    /// black/white count less: they make a flat theme.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let img = image::load_from_memory(bytes).ok()?.resize_exact(40, 40, image::imageops::FilterType::Triangle).to_rgba8();
        #[derive(Default)]
        struct Bin {
            r: f32,
            g: f32,
            b: f32,
            n: f32,
            w: f32,
        }
        let mut bins: std::collections::HashMap<u32, Bin> = Default::default();
        for p in img.pixels() {
            if p[3] <= 200 {
                continue;
            }
            let (r, g, b) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
            let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
            let sat = if mx == 0.0 { 0.0 } else { (mx - mn) / mx };
            let weight = 0.15 + sat * if mx > 0.12 && mx < 0.97 { 1.0 } else { 0.3 };
            let key = ((r * 7.0) as u32) << 6 | ((g * 7.0) as u32) << 3 | (b * 7.0) as u32;
            let e = bins.entry(key).or_default();
            e.r += r;
            e.g += g;
            e.b += b;
            e.n += 1.0;
            e.w += weight;
        }
        let mut ranked: Vec<&Bin> = bins.values().collect();
        ranked.sort_by(|a, b| b.w.total_cmp(&a.w));
        let avg = |b: &Bin| (b.r / b.n, b.g / b.n, b.b / b.n);
        let first = avg(ranked.first()?);
        let fh = hsb(first.0, first.1, first.2).0;
        let second = ranked
            .iter()
            .skip(1)
            .map(|b| avg(b))
            .find(|c| {
                let (h, s, _) = hsb(c.0, c.1, c.2);
                let d = (h - fh).abs();
                d.min(1.0 - d) > 0.12 && s > 0.2
            })
            .unwrap_or((first.0 + (1.0 - first.0) * 0.35, first.1 + (1.0 - first.1) * 0.35, first.2 + (1.0 - first.2) * 0.35));
        Some(Self { primary: vivid(first), secondary: vivid(second) })
    }
}
