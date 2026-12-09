// SPDX-License-Identifier: GPL-3.0-only
// Headless benchmarks and tools. Port of Sources/PixelBench/main.swift.
//   pixel-bench gpu  [--size 1920x1080] [--frames 60]   per-stage GPU timing + PSNR vs ground truth
//   pixel-bench live [--seconds 10] [--display 60] [--quality Balanced] [--file <clip>] [--apple-ai|--metalfx] [--lead <ms>]
//   pixel-bench test [--sustain 20] [--apple-ai] [--bilinear]   performance test verdict
//   pixel-bench sr                                       AI super resolution stage timing
//   pixel-bench file <in> <out.mov> [--quality Q] [--metalfx]   offline 30 -> 60 conversion
//   pixel-bench clip <out.mp4> [--seconds 10]            1080p30 test clip with a beep every second
//   pixel-bench devices                                  capture devices, PS5 discovery, pairings
mod writer;

use std::collections::HashMap;
use std::time::Instant;

use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
use pixel_core::{RollingStats, SyntheticScene, psnr_bgra};
use pixel_gpu::pixbuf::render_scene;
use pixel_gpu::*;

pub(crate) fn option(args: &[String], name: &str) -> Option<String> {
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


fn fmt1(v: f64) -> String {
    format!("{v:.1}")
}

fn live_bench(args: &[String]) -> Result<(), String> {
    use pixel_engine::{Engine, EngineSettings, FrameGenerator};
    let seconds: f64 = option(args, "--seconds").and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let hz: f64 = option(args, "--display").and_then(|s| s.parse().ok()).unwrap_or(60.0);
    let engine = Engine::new().map_err(|e| e.0)?;
    let mut s = EngineSettings::default();
    s.quality = match option(args, "--quality").as_deref() {
        Some("Performance") => QualityMode::Performance,
        Some("Quality") => QualityMode::Quality,
        _ => QualityMode::Balanced,
    };
    if args.iter().any(|a| a == "--apple-ai") {
        s.generator = FrameGenerator::AppleAi;
    }
    if args.iter().any(|a| a == "--metalfx") {
        s.generator = FrameGenerator::MetalFx;
    }
    engine.update_settings(s);
    let file = option(args, "--file");
    let ep = pixel_core::InputEndpoint {
        id: file.clone().unwrap_or(pixel_input::file::TEST_PATTERN_ID.into()),
        name: file.clone().unwrap_or("pattern".into()),
        detail: String::new(),
        kind: pixel_core::SourceKind::File,
    };
    engine.start(&ep).map_err(|e| format!("start failed: {}", e.0))?;
    println!(
        "Engine running: {}; virtual display {} Hz, {} s",
        file.as_deref().unwrap_or("synthetic 1080p, 30 fps content in a 60 Hz transport"),
        hz as i64,
        seconds as i64
    );
    let interval = 1.0 / hz;
    // Decision lead before each refresh: a plain display link fires a whole
    // refresh ahead; the output view's just-in-time pacing a few ms ahead.
    let lead = option(args, "--lead").and_then(|s| s.parse::<f64>().ok()).unwrap_or(interval * 1000.0) / 1000.0;
    println!("Decision lead {} ms before each refresh", fmt1(lead * 1000.0));
    pixel_input::set_thread_qos(pixel_input::Qos::UserInteractive);
    pixel_input::set_thread_qos(pixel_input::Qos::UserInteractive);
    let start = pixel_input::host_now() + 0.1 + option(args, "--phase").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0) / 1000.0;
    let (mut k, mut none) = (0u64, 0u64);
    let (mut intervals, mut render_cpu) = (RollingStats::new(10000), RollingStats::new(10000));
    let mut last_out = 0.0;
    while pixel_input::host_now() < start + seconds {
        let tick = start + k as f64 * interval;
        let wait = tick - lead - pixel_input::host_now();
        if wait > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
        }
        let cb = engine.ctx.present_queue.commandBuffer().unwrap();
        let t0 = pixel_input::host_now();
        let tex = engine.render_output(tick, interval, &cb);
        render_cpu.add((pixel_input::host_now() - t0) * 1000.0);
        cb.commit();
        if tex.is_some() {
            if last_out > 0.0 {
                intervals.add((tick - last_out) * 1000.0);
            }
            last_out = tick;
        } else {
            none += 1;
        }
        k += 1;
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    let m = engine.metrics();
    println!("Status: {}", m.status);
    println!(
        "Transport {} fps · content {} fps (repeats removed: {}) · output {} fps · generated {} fps",
        fmt1(m.transport_fps), fmt1(m.content_fps), m.repeats_removed, fmt1(m.output_fps), fmt1(m.generated_fps)
    );
    println!(
        "Presented: real {}, generated {}, refreshes without new picture {none}, late {}, discontinuities {}, engine drops {}",
        m.real_presented, m.generated_presented, m.late_frames, m.discontinuities, m.engine_drops
    );
    println!("Output interval ms: p50 {:.2} p99 {:.2} max {:.2}", intervals.percentile(0.5), intervals.percentile(0.99), intervals.max());
    println!(
        "Latency (content→display) {} ms · arrival→motion ready {} ms · motion GPU {:.2} ms · synthesis GPU {:.2} ms · render CPU p50 {:.3} ms",
        fmt1(m.latency_ms), fmt1(m.processing_ms), m.motion_gpu_ms, m.synth_gpu_ms, render_cpu.percentile(0.5)
    );
    println!(
        "Generator {}: Apple AI made {}, fallbacks {}, {} ms per pair · MetalFX made {}{}",
        m.generator.label(), m.ai_generated, m.ai_fallbacks, fmt1(m.ai_gen_ms), m.metalfx_generated,
        if m.metalfx_status.is_empty() { String::new() } else { format!(" ({})", m.metalfx_status) }
    );
    println!(
        "Memory {:.0} MB · thermal {} · GPU utilisation {}",
        m.memory_mb, m.thermal, m.gpu_utilization.map(|u| format!("{u:.0} %")).unwrap_or("n/a".into())
    );
    engine.stop();
    Ok(())
}

fn devices() {
    use pixel_input::VideoInputProvider;
    println!("Capture devices (AVFoundation):");
    let eps = pixel_input::capture::CaptureCardProvider::new().endpoints();
    if eps.is_empty() {
        println!("  none found");
    }
    for e in eps {
        println!("  • {} — {}", e.name, e.detail);
    }
    println!(
        "Remote Play backend: {}",
        if pixel_input::remoteplay::backend_available() { pixel_input::remoteplay::backend_version() } else { "not built (run scripts/build-chiaki.sh)".into() }
    );
    println!("PS5 discovery (UDP 9302 broadcast, 1.5 s):");
    let found = pixel_input::discovery::search(None, 1.5);
    if found.is_empty() {
        println!("  no console answered");
    }
    for c in found {
        println!(
            "  • {} {} {} {} rtt {} ms · running {} {}",
            c.name, c.host, c.host_type, if c.is_awake { "ready" } else { "standby" }, fmt1(c.rtt_ms),
            c.running_app_name.as_deref().unwrap_or("-"), c.running_app_title_id.as_deref().unwrap_or("-")
        );
    }
    println!("Paired consoles in Keychain: {}", pixel_input::keychain::all_consoles().len());
}

/// AI super resolution stage timing: split (GPU) / model (Neural Engine) / merge (GPU).
fn sr_bench() -> Result<(), String> {
    use pixel_gpu::neural::AiSuperResolution;
    if !AiSuperResolution::is_supported() {
        println!("needs macOS 26");
        return Ok(());
    }
    let ctx = MetalContext::shared().map_err(|e| e.to_string())?;
    let (w, h) = (1920, 1080);
    let interp = FrameInterpolator::new(ctx.clone(), w, h, QualityMode::Performance, 1).map_err(|e| e.to_string())?;
    let slot = interp.ingest_sync(&render_scene(&SyntheticScene::default(), 1.0).unwrap(), 0, 1).map_err(|e| e.to_string())?;
    for count in [1usize, 2] {
        let mut srs: Vec<AiSuperResolution> =
            (0..count).map(|_| AiSuperResolution::new(ctx.clone(), w, h)).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        let outs: Vec<_> = srs.iter().map(|s| s.make_output_texture(&ctx, "sr.bench").unwrap()).collect();
        let (mut split, mut model, mut merge, mut total) =
            (RollingStats::new(200), RollingStats::new(200), RollingStats::new(200), RollingStats::new(200));
        for i in 0..60 {
            let t0 = pixel_input::host_now();
            let cb = ctx.present_queue.commandBuffer().unwrap();
            for s in &srs {
                s.encode_split(&cb, &slot.rgba).map_err(|e| e.to_string())?;
            }
            cb.commit();
            cb.waitUntilCompleted();
            let t1 = pixel_input::host_now();
            std::thread::scope(|sc| {
                for s in srs.iter_mut() {
                    sc.spawn(move || {
                        let _ = s.run_model();
                    });
                }
            });
            let t2 = pixel_input::host_now();
            let cb2 = ctx.present_queue.commandBuffer().unwrap();
            for (k, s) in srs.iter().enumerate() {
                s.encode_merge(&cb2, &outs[k]).map_err(|e| e.to_string())?;
            }
            cb2.commit();
            cb2.waitUntilCompleted();
            let t3 = pixel_input::host_now();
            if i >= 5 {
                split.add((t1 - t0) * 1000.0);
                model.add((t2 - t1) * 1000.0);
                merge.add((t3 - t2) * 1000.0);
                total.add((t3 - t0) * 1000.0);
            }
        }
        println!(
            "{count} picture(s), {} tiles of {}x{}: split {:.2} ms · model {:.2} ms (p95 {:.2}) · merge {:.2} ms · total {:.2} ms",
            srs[0].plan.tiles.len(), srs[0].plan.tile_w, srs[0].plan.tile_h, split.percentile(0.5), model.percentile(0.5),
            model.percentile(0.95), merge.percentile(0.5), total.percentile(0.5)
        );
    }
    Ok(())
}

fn perf_test(args: &[String]) -> Result<(), String> {
    use pixel_engine::perf::{Options, PerformanceTest};
    let o = Options {
        sustain_seconds: option(args, "--sustain").and_then(|s| s.parse().ok()).unwrap_or(20.0),
        prefer_apple_ai: args.iter().any(|a| a == "--apple-ai"),
        ai_upscaling: !args.iter().any(|a| a == "--bilinear"),
        ..Default::default()
    };
    let test = PerformanceTest::new(pixel_core::PerformanceTarget::default(), o).map_err(|e| e.to_string())?;
    let last = std::cell::RefCell::new(String::new());
    let r = test
        .run(|p| {
            if *last.borrow() != p.phase {
                *last.borrow_mut() = p.phase.clone();
                println!("  [{} %] {}", (p.fraction * 100.0) as i64, p.phase);
            }
        })
        .map_err(|e| e.to_string())?;
    let t = &r.target;
    println!("Upscaling: {}", r.upscaler);
    println!(
        "GPU: {} · peak thermal {} · largest display {} · {} s",
        r.gpu_name, r.peak_thermal, r.largest_display.map(|(w, h)| format!("{w}x{h}")).unwrap_or("none".into()), fmt1(r.seconds)
    );
    for m in &r.sweep {
        println!(
            "  {}: generation p95 {} / {} ms · 4K upscale p95 {} / {} ms · missed {} % · busiest stage {:.0} %",
            m.quality, fmt1(m.generation_ms_p95), fmt1(t.pair_budget_ms()), fmt1(m.present_ms_p95), fmt1(t.upscale_budget_ms()),
            fmt1(m.missed_fraction * 100.0), m.pair_ms_p95 / t.pair_budget_ms() * 100.0
        );
    }
    if let Some(s) = &r.sustained {
        println!(
            "  Sustained {} {:.0} s: missed {} %, load early {:.2} ms → late {:.2} ms (slowdown ×{:.2})",
            s.quality, s.seconds, fmt1(s.missed_fraction * 100.0), s.early_cost_ms(), s.late_cost_ms(), s.slowdown()
        );
    }
    println!(
        "Verdict: {}{} — {:.0} % of the frame time",
        if r.verdict.possible { "YES" } else { "NO" },
        r.verdict.recommended_quality.as_ref().map(|q| format!(" ({q} mode)")).unwrap_or_default(),
        r.verdict.budget_share * 100.0
    );
    for reason in &r.verdict.reasons {
        println!("  • {reason}");
    }
    if let Some(s) = &r.standard_upscaling {
        println!(
            "  Standard (bilinear) 4K instead: {} — {}, busiest stage {:.0} %",
            if r.standard_upscaling_fits() { "YES" } else { "no" }, s.quality, s.pair_ms_p95 / t.pair_budget_ms() * 100.0
        );
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str).unwrap_or("gpu") {
        "gpu" => gpu_bench(&args).map_err(|e| e.to_string()),
        "live" => live_bench(&args),
        "test" => perf_test(&args),
        "sr" => sr_bench(),
        "file" => writer::file_convert(&args),
        "clip" => writer::write_clip(&args),
        "devices" => {
            devices();
            Ok(())
        }
        _ => {
            eprintln!("usage: pixel-bench gpu|live|test|sr|file|clip|devices");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
