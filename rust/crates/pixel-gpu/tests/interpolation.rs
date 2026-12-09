// SPDX-License-Identifier: GPL-3.0-only
// Port of the GPU tests in Tests/PixelGPUTests/InterpolationTests.swift.
use std::sync::{Arc, Mutex};

use pixel_core::{RepeatThresholds, SyntheticScene, psnr_bgra};
use pixel_gpu::pixbuf::{bgra_to_nv12, render_scene};
use pixel_gpu::*;

const W: usize = 960;
const H: usize = 540;

/// GPU tests run one at a time (the Swift suite is `.serialized`).
static SERIAL: Mutex<()> = Mutex::new(());

fn ctx() -> Arc<MetalContext> {
    MetalContext::shared().expect("Metal")
}

fn scene(cam: (i64, i64), obj: (i64, i64), size: usize) -> SyntheticScene {
    SyntheticScene::new(W, H, cam, obj, size, 7)
}

fn bytes(s: &SyntheticScene, t: f64) -> Vec<u8> {
    render_scene(s, t).unwrap().bgra_bytes()
}

/// Median of the x/y components of a flow field (inner region only).
fn median_flow(f: &[f32], w: usize, comps: usize, region: (usize, usize, usize, usize)) -> (f32, f32) {
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    for y in region.1..region.3 {
        for x in region.0..region.2 {
            let i = (y * w + x) * comps;
            xs.push(f[i]);
            ys.push(f[i + 1]);
        }
    }
    xs.sort_by(f32::total_cmp);
    ys.sort_by(f32::total_cmp);
    (xs[xs.len() / 2], ys[ys.len() / 2])
}

fn inner(fw: usize, fh: usize) -> (usize, usize, usize, usize) {
    (fw / 8, fh / 8, fw * 7 / 8, fh * 7 / 8)
}

#[test]
fn all_kernels_compile() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    for k in [
        "ingest_nv12", "ingest_bgra", "downsample", "picture_diff", "dis_patch", "dis_densify", "flow_upsample",
        "flow_median", "flow_finalize", "claims_clear", "splat", "resolve", "fill_holes", "composite", "flow_visualize",
        "rgb_to_nv12", "nv12_to_rgb", "sr_merge_luma", "mfx_motion",
    ] {
        c.pipeline(k).unwrap_or_else(|e| panic!("{k}: {e}"));
    }
}

#[test]
fn translation_recovered() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    let s = scene((20, -8), (0, 0), 0);
    let interp = FrameInterpolator::new(c.clone(), W, H, QualityMode::Balanced, 3).unwrap();
    let a = interp.ingest_sync(&render_scene(&s, 0.0).unwrap(), 0, 1).unwrap();
    let b = interp.ingest_sync(&render_scene(&s, 1.0).unwrap(), 1, 2).unwrap();
    let stats = interp.motion_sync(&a, &b, None).unwrap();
    let (fw, fh) = interp.geometry.flow_size();
    let (fx, fy) = median_flow(&c.readback_floats(&a.motion_fwd).unwrap(), fw, 4, inner(fw, fh));
    let (bx, by) = median_flow(&c.readback_floats(&a.motion_bwd).unwrap(), fw, 4, inner(fw, fh));
    // Camera moves +20,-8 px (full res) => content moves -20,+8; flow at half res = -10,+4.
    assert!((fx + 10.0).abs() < 0.25 && (fy - 4.0).abs() < 0.25, "forward flow {fx},{fy}");
    assert!((bx - 10.0).abs() < 0.25 && (by + 4.0).abs() < 0.25, "backward flow {bx},{by}");
    assert!(stats.inconsistent_fraction < 0.05, "inconsistent {}", stats.inconsistent_fraction);
    assert!(!stats.is_discontinuity());
}

#[test]
fn large_motion_tracked() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    let s = scene((64, 18), (0, 0), 0);
    for q in QualityMode::ALL {
        let interp = FrameInterpolator::new(c.clone(), W, H, q, 3).unwrap();
        let a = interp.ingest_sync(&render_scene(&s, 0.0).unwrap(), 0, 1).unwrap();
        let b = interp.ingest_sync(&render_scene(&s, 1.0).unwrap(), 1, 2).unwrap();
        interp.motion_sync(&a, &b, None).unwrap();
        let (fw, fh) = interp.geometry.flow_size();
        let k = fw as f32 / W as f32;
        let (fx, fy) = median_flow(&c.readback_floats(&a.motion_fwd).unwrap(), fw, 4, inner(fw, fh));
        assert!((fx + 64.0 * k).abs() < 0.5 && (fy + 18.0 * k).abs() < 0.5, "{q:?}: flow {fx},{fy}");
    }
}

#[test]
fn midpoint_quality() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    let s = scene((16, -6), (-24, 10), 160);
    let (pa, pb) = (render_scene(&s, 0.0).unwrap(), render_scene(&s, 1.0).unwrap());
    let truth = bytes(&s, 0.5);
    let (ba, bb) = (pa.bgra_bytes(), pb.bgra_bytes());
    let blend: Vec<u8> = ba.iter().zip(&bb).map(|(x, y)| ((*x as u16 + *y as u16 + 1) / 2) as u8).collect();
    let p_dup = psnr_bgra(&ba, &truth, W, H, 32);
    let p_blend = psnr_bgra(&blend, &truth, W, H, 32);
    for q in QualityMode::ALL {
        let interp = FrameInterpolator::new(c.clone(), W, H, q, 3).unwrap();
        let a = interp.ingest_sync(&pa, 0, 1).unwrap();
        let b = interp.ingest_sync(&pb, 1, 2).unwrap();
        interp.motion_sync(&a, &b, None).unwrap();
        let out = interp.make_output_texture("out").unwrap();
        interp.synthesize_sync(&a, &b, 0.5, &out).unwrap();
        let p_gen = psnr_bgra(&c.readback_bgra(&out).unwrap(), &truth, W, H, 32);
        println!("[{}] PSNR generated {p_gen:.2} dB, duplicate {p_dup:.2} dB, blend {p_blend:.2} dB", q.label());
        assert!(p_gen > p_dup + 6.0, "{q:?}: generated {p_gen} vs duplicate {p_dup}");
        assert!(p_gen > p_blend + 6.0, "{q:?}: generated {p_gen} vs blend {p_blend}");
        assert!(p_gen > 27.0);
    }
}

#[test]
fn quarter_phase() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    let s = scene((16, 8), (-24, 12), 160);
    let interp = FrameInterpolator::new(c.clone(), W, H, QualityMode::Balanced, 3).unwrap();
    let a = interp.ingest_sync(&render_scene(&s, 0.0).unwrap(), 0, 1).unwrap();
    let b = interp.ingest_sync(&render_scene(&s, 1.0).unwrap(), 1, 2).unwrap();
    interp.motion_sync(&a, &b, None).unwrap();
    let out = interp.make_output_texture("out").unwrap();
    interp.synthesize_sync(&a, &b, 0.25, &out).unwrap();
    let truth = bytes(&s, 0.25);
    let p = psnr_bgra(&c.readback_bgra(&out).unwrap(), &truth, W, H, 32);
    let p_dup = psnr_bgra(&bytes(&s, 0.0), &truth, W, H, 32);
    println!("phase 0.25 PSNR {p:.2} (duplicate {p_dup:.2})");
    assert!(p > p_dup + 5.0);
}

#[test]
fn repeat_detection() {
    let _g = SERIAL.lock().unwrap();
    let s = scene((2, 0), (0, 0), 0);
    let interp = FrameInterpolator::new(ctx(), W, H, QualityMode::Balanced, 3).unwrap();
    let a = interp.ingest_sync(&render_scene(&s, 0.0).unwrap(), 0, 1).unwrap();
    let a2 = interp.ingest_sync(&render_scene(&s, 0.0).unwrap(), 1, 2).unwrap();
    let b = interp.ingest_sync(&render_scene(&s, 1.0).unwrap(), 2, 3).unwrap();
    let same = interp.difference_sync(&a, &a2).unwrap();
    let diff = interp.difference_sync(&a, &b).unwrap();
    let t = RepeatThresholds::default();
    assert!(same.mean_abs_diff <= t.mean_abs_diff && same.changed_fraction <= t.changed_fraction, "{same:?}");
    assert!(diff.mean_abs_diff > t.mean_abs_diff || diff.changed_fraction > t.changed_fraction, "{diff:?}");
}

#[test]
fn scene_cut_flagged() {
    let _g = SERIAL.lock().unwrap();
    let s1 = SyntheticScene::new(W, H, (24, -8), (-36, 14), 320, 1);
    let s2 = SyntheticScene::new(W, H, (24, -8), (-36, 14), 320, 99);
    let interp = FrameInterpolator::new(ctx(), W, H, QualityMode::Balanced, 3).unwrap();
    let a = interp.ingest_sync(&render_scene(&s1, 0.0).unwrap(), 0, 1).unwrap();
    let b = interp.ingest_sync(&render_scene(&s2, 0.0).unwrap(), 1, 2).unwrap();
    let stats = interp.motion_sync(&a, &b, None).unwrap();
    assert!(stats.is_discontinuity(), "{stats:?}");
}

#[test]
fn nv12_ingest_matches_bgra() {
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    let s = SyntheticScene::new(W, H, (24, -8), (-36, 14), 320, 7);
    let bgra = render_scene(&s, 0.0).unwrap();
    let nv12 = bgra_to_nv12(&bgra).unwrap();
    let interp = FrameInterpolator::new(c.clone(), W, H, QualityMode::Balanced, 2).unwrap();
    let a = interp.ingest_sync(&bgra, 0, 1).unwrap();
    let ra = c.readback_bgra(&a.rgba).unwrap();
    let b = interp.ingest_sync(&nv12, 1, 2).unwrap();
    let rb = c.readback_bgra(&b.rgba).unwrap();
    let p = psnr_bgra(&ra, &rb, W, H, 32);
    // 4:2:0 chroma on saturated synthetic edges bounds this (~30 dB); a wrong matrix gives ~20 dB.
    assert!(p > 27.0, "NV12 vs BGRA PSNR {p}");
}

#[test]
fn split_compare_halves() {
    use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
    let _g = SERIAL.lock().unwrap();
    let c = ctx();
    let s = scene((16, -6), (-24, 10), 160);
    let (pa, pb) = (render_scene(&s, 0.0).unwrap(), render_scene(&s, 1.0).unwrap());
    let interp = FrameInterpolator::new(c.clone(), W, H, QualityMode::Balanced, 3).unwrap();
    let a = interp.ingest_sync(&pa, 0, 1).unwrap();
    let b = interp.ingest_sync(&pb, 1, 2).unwrap();
    interp.motion_sync(&a, &b, None).unwrap();
    let out = interp.make_output_texture("out").unwrap();
    interp.synthesize_sync(&a, &b, 0.5, &out).unwrap();
    let (ra, rb, rgen) = (c.readback_bgra(&a.rgba).unwrap(), c.readback_bgra(&b.rgba).unwrap(), c.readback_bgra(&out).unwrap());
    let run = |shown: &Texture, target: &Texture| {
        let cb = c.processing_queue.commandBuffer().unwrap();
        readback::encode_split_compare(&cb, &a.rgba, shown, target).unwrap();
        cb.commit();
        cb.waitUntilCompleted();
        c.readback_bgra(target).unwrap()
    };
    // `halves(img, left, right)`: left half from `left`, right half from `right`.
    let halves = |img: &[u8], left: &[u8], right: &[u8]| {
        for y in 0..H {
            for x in 0..W {
                let i = (y * W + x) * 4;
                let want = if x < W / 2 { left } else { right };
                assert_eq!(&img[i..i + 4], &want[i..i + 4], "pixel ({x}, {y})");
            }
        }
    };
    // Generated in place (optical flow, Apple AI).
    halves(&run(&out, &out), &ra, &rgen);
    // Generated elsewhere (MetalFX): copied into the output first.
    let other = interp.make_output_texture("other").unwrap();
    halves(&run(&b.rgba, &other), &ra, &rb);
}
