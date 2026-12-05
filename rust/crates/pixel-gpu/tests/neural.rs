// SPDX-License-Identifier: GPL-3.0-only
// Port of Tests/PixelGPUTests/MetalFXTests.swift and NeuralVideoTests.swift.
// (The pipelined-upscaler test moves with PipelinedUpscaler to pixel-engine.)
use std::sync::{Arc, Condvar, Mutex};

use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
use pixel_core::{SyntheticScene, fourcc, psnr_bgra};
use pixel_gpu::metalfx::MetalFxFrameGenerator;
use pixel_gpu::neural::{AiFrameGenerator, AiSuperResolution};
use pixel_gpu::pixbuf::{PixelBuffer, render_scene};
use pixel_gpu::*;

static SERIAL: Mutex<()> = Mutex::new(());

fn ctx() -> Arc<MetalContext> {
    MetalContext::shared().expect("Metal")
}

fn wait<T: Send + 'static>(start: impl FnOnce(Box<dyn FnOnce(T) + Send>)) -> T {
    let pair = Arc::new((Mutex::new(None), Condvar::new()));
    let p2 = pair.clone();
    start(Box::new(move |v| {
        *p2.0.lock().unwrap() = Some(v);
        p2.1.notify_all();
    }));
    let mut g = pair.0.lock().unwrap();
    while g.is_none() {
        g = pair.1.wait(g).unwrap();
    }
    g.take().unwrap()
}

#[test]
fn metalfx_compatibility_reported() {
    let (_, reason) = MetalFxFrameGenerator::compatibility(&ctx());
    println!("MetalFX: {reason}");
}

/// MetalFX fed with DIS motion and flat depth vs. Pixel's own synthesis, both
/// against the exact midpoint, over several pairs so MetalFX uses its history.
#[test]
fn metalfx_midpoint() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    if !MetalFxFrameGenerator::compatibility(&c).0 {
        return;
    }
    for (w, h) in [(960, 540), (1920, 1080)] {
        let scene = SyntheticScene::new(w, h, (16, -6), (-24, 10), 160, 7);
        let interp = FrameInterpolator::new(c.clone(), w, h, QualityMode::Balanced, 3).unwrap();
        let mut fx = MetalFxFrameGenerator::new(&c, w, h).unwrap();
        let flow_out = interp.make_output_texture("flow").unwrap();
        let mut a = interp.ingest_sync(&render_scene(&scene, 0.0).unwrap(), 0, 1).unwrap();
        let mut results = Vec::new();
        for n in 1..=6usize {
            let b = interp.ingest_sync(&render_scene(&scene, n as f64).unwrap(), n % 3, n as u64 + 1).unwrap();
            interp.motion_sync(&a, &b, None).unwrap();
            let cb = c.present_queue.commandBuffer().unwrap();
            let (out, warm) = fx.encode_midpoint(&cb, &a, &b, 1.0 / 30.0).unwrap();
            cb.commit();
            cb.waitUntilCompleted();
            assert!(cb.error().is_none());
            interp.synthesize_sync(&a, &b, 0.5, &flow_out).unwrap();
            let truth = render_scene(&scene, n as f64 - 0.5).unwrap().bgra_bytes();
            let p_fx = psnr_bgra(&c.readback_bgra(&out).unwrap(), &truth, w, h, 32);
            let p_flow = psnr_bgra(&c.readback_bgra(&flow_out).unwrap(), &truth, w, h, 32);
            let p_dup = psnr_bgra(&render_scene(&scene, n as f64 - 1.0).unwrap().bgra_bytes(), &truth, w, h, 32);
            let ms = (cb.GPUEndTime() - cb.GPUStartTime()) * 1000.0;
            println!(
                "[MetalFX {w}x{h} pair {}] PSNR metalfx {p_fx:.2} dB, pixel flow {p_flow:.2} dB, duplicate {p_dup:.2} dB, gpu {ms:.2} ms{}",
                n - 1,
                if warm { "" } else { " (warming up)" }
            );
            results.push((p_fx, p_dup, warm));
            a = b;
        }
        // Pictures flagged warm must be real interpolations, never the warm-up copy.
        for (p_fx, p_dup, warm) in &results {
            if *warm {
                assert!(*p_fx > p_dup + 6.0, "MetalFX {p_fx} vs duplicate {p_dup}");
                assert!(*p_fx > 30.0);
            }
        }
        assert!(results.last().unwrap().2);
    }
}

#[test]
fn tile_plan_covers_picture() {
    let accepts = |w: usize, h: usize| w <= 960 && h <= 960 && w * h <= 921_600;
    for (w, h) in [(1920, 1080), (1280, 720), (2560, 1440), (640, 360)] {
        let p = AiSuperResolution::plan(w, h, accepts).expect("plan");
        assert!(accepts(p.tile_w, p.tile_h));
        let mut cover = vec![0u8; w * h];
        for t in &p.tiles {
            let (cx, cy, cw, ch) = t.content;
            assert!(t.origin.0 + p.tile_w <= w && t.origin.1 + p.tile_h <= h);
            assert!(cx >= t.origin.0 && cx + cw <= t.origin.0 + p.tile_w);
            assert!(cy >= t.origin.1 && cy + ch <= t.origin.1 + p.tile_h);
            for y in cy..cy + ch {
                for x in cx..cx + cw {
                    cover[y * w + x] += 1;
                }
            }
        }
        assert!(cover.iter().all(|&v| v == 1), "{w}x{h}: every pixel belongs to exactly one tile");
    }
    assert_eq!(AiSuperResolution::plan(1920, 1080, accepts).unwrap().tiles.len(), 6);
}

/// 2x box downscale of BGRA bytes into a new IOSurface pixel buffer.
fn downscale_2x(src: &[u8], width: usize, height: usize) -> PixelBuffer {
    let (w, h) = (width / 2, height / 2);
    let pb = PixelBuffer::new(w, h, fourcc::BGRA).unwrap();
    pb.with_locked(false, |planes| {
        let (base, row) = planes[0];
        for y in 0..h {
            for x in 0..w {
                for c in 0..4 {
                    let mut s = 0u32;
                    for dy in 0..2 {
                        for dx in 0..2 {
                            s += src[((y * 2 + dy) * width + x * 2 + dx) * 4 + c] as u32;
                        }
                    }
                    unsafe { *base.add(y * row + x * 4 + c) = ((s + 2) / 4) as u8 };
                }
            }
        }
    });
    pb
}

/// 2x bilinear upscale (pixel centres), the same sampling as the engine's blit.
fn bilinear_2x(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (ow, oh) = (w * 2, h * 2);
    let mut out = vec![0u8; ow * oh * 4];
    for y in 0..oh {
        let sy = ((y as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, fy) = (sy.floor() as usize, sy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..ow {
            let sx = ((x as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, fx) = (sx.floor() as usize, sx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..4 {
                let p = |xx: usize, yy: usize| src[(yy * w + xx) * 4 + c] as f32;
                let v = (p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx) * (1.0 - fy) + (p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx) * fy;
                out[(y * ow + x) * 4 + c] = v.round() as u8;
            }
        }
    }
    out
}

#[test]
fn super_resolution_quality() {
    let _g = SERIAL.lock().unwrap();
    if !AiSuperResolution::is_supported() {
        return;
    }
    let c = ctx();
    let (w, h) = (1920, 1080);
    let truth = render_scene(&SyntheticScene::new(w * 2, h * 2, (24, -8), (-36, 14), 600, 7), 3.0).unwrap().bgra_bytes();
    let small = downscale_2x(&truth, w * 2, h * 2);
    let interp = FrameInterpolator::new(c.clone(), w, h, QualityMode::Performance, 1).unwrap();
    let slot = interp.ingest_sync(&small, 0, 1).unwrap();
    let mut sr = AiSuperResolution::new(c.clone(), w, h).unwrap();
    let out = sr.make_output_texture(&c, "sr.out").unwrap();
    let t0 = std::time::Instant::now();
    sr.upscale_sync(&c, &slot.rgba, &out).unwrap();
    let first_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t0 = std::time::Instant::now();
    sr.upscale_sync(&c, &slot.rgba, &out).unwrap();
    let warm_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let p_ai = psnr_bgra(&c.readback_bgra(&out).unwrap(), &truth, w * 2, h * 2, 32);
    let p_bi = psnr_bgra(&bilinear_2x(&small.bgra_bytes(), w, h), &truth, w * 2, h * 2, 32);
    println!(
        "4K PSNR: AI super resolution {p_ai:.2} dB, bilinear {p_bi:.2} dB ({} tiles of {}x{}), {first_ms:.1} ms first, {warm_ms:.1} ms warm",
        sr.plan.tiles.len(),
        sr.plan.tile_w,
        sr.plan.tile_h
    );
    // Flat synthetic shapes are the model's worst case; it must not lose to bilinear.
    assert!(p_ai > p_bi - 0.5, "AI {p_ai} dB vs bilinear {p_bi} dB");
}

#[test]
fn ai_frame_generation() {
    let _g = SERIAL.lock().unwrap();
    if !AiFrameGenerator::is_supported() {
        return;
    }
    let c = ctx();
    let (w, h) = (1280, 720);
    let scene = SyntheticScene::new(w, h, (16, -6), (-24, 10), 200, 7);
    let interp = FrameInterpolator::new(c.clone(), w, h, QualityMode::Balanced, 2).unwrap();
    let a = interp.ingest_sync(&render_scene(&scene, 0.0).unwrap(), 0, 1).unwrap();
    let b = interp.ingest_sync(&render_scene(&scene, 1.0).unwrap(), 1, 2).unwrap();
    let gen_ai = Arc::new(AiFrameGenerator::new(c.clone(), w, h, vec![0.5]).unwrap());
    let cb = c.processing_queue.commandBuffer().unwrap();
    gen_ai.encode_register(&cb, &a.rgba, 1).unwrap();
    gen_ai.encode_register(&cb, &b.rgba, 2).unwrap();
    cb.commit();
    cb.waitUntilCompleted();

    let g2 = gen_ai.clone();
    let ms = wait(move |done| g2.generate(1, 2, move |r| done(r))).unwrap() * 1000.0;
    assert!(gen_ai.has_result(1));

    let out = interp.make_output_texture("out").unwrap();
    let cb2 = c.present_queue.commandBuffer().unwrap();
    assert!(gen_ai.encode_result(&cb2, 1, 0.5, &out, false).unwrap());
    cb2.commit();
    cb2.waitUntilCompleted();
    let truth = render_scene(&scene, 0.5).unwrap().bgra_bytes();
    let p_ai = psnr_bgra(&c.readback_bgra(&out).unwrap(), &truth, w, h, 32);
    let p_dup = psnr_bgra(&render_scene(&scene, 0.0).unwrap().bgra_bytes(), &truth, w, h, 32);
    interp.motion_sync(&a, &b, None).unwrap();
    interp.synthesize_sync(&a, &b, 0.5, &out).unwrap();
    let p_flow = psnr_bgra(&c.readback_bgra(&out).unwrap(), &truth, w, h, 32);
    println!("Midpoint PSNR: Apple AI {p_ai:.2} dB ({ms:.1} ms), Pixel optical flow {p_flow:.2} dB, duplicate {p_dup:.2} dB");
    assert!(p_ai > p_dup + 3.0, "AI {p_ai} dB vs duplicate {p_dup} dB");
}
