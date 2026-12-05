// SPDX-License-Identifier: GPL-3.0-only
// Headless benchmarks. Port of Sources/PixelBench/main.swift.
//   pixel-bench gpu [--size 1920x1080] [--frames 60]   per-stage GPU timing + PSNR vs ground truth
use std::collections::HashMap;
use std::time::Instant;

use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
use pixel_core::{RollingStats, SyntheticScene, psnr_bgra};
use pixel_gpu::pixbuf::render_scene;
use pixel_gpu::*;

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn gpu_bench(args: &[String]) -> Result<(), GpuError> {
    let size: Vec<usize> =
        option(args, "--size").unwrap_or("1920x1080".into()).split('x').filter_map(|s| s.parse().ok()).collect();
    let (w, h) = (size[0], size[1]);
    let frames: usize = option(args, "--frames").and_then(|s| s.parse().ok()).unwrap_or(60);
    let ctx = MetalContext::shared()?;
    println!("Device: {}  frame: {w}x{h}  pairs: {frames}", ctx.device_name());
    let scene = SyntheticScene::new(w, h, (24, -8), (-36, 14), h * 3 / 10, 7);
    // Pre-render source frames and midpoints (CPU) so only GPU work is timed.
    let t0 = Instant::now();
    let sources: Vec<_> = (0..=frames).map(|i| render_scene(&scene, i as f64)).collect::<Result<_, _>>()?;
    let step = (frames / 6).max(1);
    let truths: HashMap<usize, Vec<u8>> = (0..frames)
        .step_by(step)
        .map(|i| Ok((i, render_scene(&scene, i as f64 + 0.5)?.bgra_bytes())))
        .collect::<Result<_, GpuError>>()?;
    println!("CPU scene render: {:.1} ms per picture", t0.elapsed().as_secs_f64() * 1000.0 / (frames + 1 + truths.len()) as f64);
    println!("| Quality | Flow res | Ingest ms | Motion ms (p50/p95) | Synth ms (p50/p95) | Per 30→60 pair ms | PSNR gen | PSNR dup | PSNR blend |");
    println!("|---|---|---|---|---|---|---|---|---|");
    for q in QualityMode::ALL {
        let interp = FrameInterpolator::new(ctx.clone(), w, h, q, 3)?;
        let out = interp.make_output_texture("output")?;
        let (mut ingest, mut motion, mut synth) = (RollingStats::new(1000), RollingStats::new(1000), RollingStats::new(1000));
        let (mut pg, mut pd, mut pb) = (RollingStats::new(100), RollingStats::new(100), RollingStats::new(100));
        let mut prev: Option<std::sync::Arc<FrameSlot>> = None;
        let mut prev_prev: Option<std::sync::Arc<FrameSlot>> = None;
        for i in 0..=frames {
            let cb = ctx.processing_queue.commandBuffer().unwrap();
            let slot = interp.slots[i % 3].clone();
            interp.encode_ingest(&cb, &sources[i], &slot, i as u64 + 1)?;
            cb.commit();
            cb.waitUntilCompleted();
            ingest.add((cb.GPUEndTime() - cb.GPUStartTime()) * 1000.0);
            if let Some(a) = &prev {
                let st = interp.motion_sync(a, &slot, prev_prev.as_deref())?;
                motion.add(st.gpu_seconds * 1000.0);
                synth.add(interp.synthesize_sync(a, &slot, 0.5, &out)? * 1000.0);
                if let Some(truth) = truths.get(&(i - 1)) {
                    let gen_px = ctx.readback_bgra(&out)?;
                    let (ba, bb) = (sources[i - 1].bgra_bytes(), sources[i].bgra_bytes());
                    pg.add(psnr_bgra(&gen_px, truth, w, h, 32));
                    pd.add(psnr_bgra(&ba, truth, w, h, 32));
                    let blend: Vec<u8> = ba.iter().zip(&bb).map(|(x, y)| ((*x as u16 + *y as u16 + 1) / 2) as u8).collect();
                    pb.add(psnr_bgra(&blend, truth, w, h, 32));
                }
            }
            prev_prev = prev.take();
            prev = Some(slot);
        }
        let (fw, fh) = interp.geometry.flow_size();
        let pair = ingest.percentile(0.5) + motion.percentile(0.5) + synth.percentile(0.5);
        println!(
            "| {} | {fw}x{fh} | {:.2} | {:.2}/{:.2} | {:.2}/{:.2} | {pair:.2} | {:.1} dB | {:.1} dB | {:.1} dB |",
            q.label(),
            ingest.percentile(0.5),
            motion.percentile(0.5),
            motion.percentile(0.95),
            synth.percentile(0.5),
            synth.percentile(0.95),
            pg.mean(),
            pd.mean(),
            pb.mean()
        );
    }
    println!("Budget at 30→60: one ingest + one motion per 33.3 ms, one synthesis per 33.3 ms (the other output is the real picture).");
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str).unwrap_or("gpu") {
        "gpu" => gpu_bench(&args),
        _ => {
            eprintln!("usage: pixel-bench gpu [--size WxH] [--frames N]");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
