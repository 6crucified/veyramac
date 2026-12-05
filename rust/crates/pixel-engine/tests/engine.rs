// SPDX-License-Identifier: GPL-3.0-only
// Ports of GameDetectionTests.swift, the engine-side tests in
// PSNLibraryTests/NeuralVideoTests/InterpolationTests, plus a headless live run.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
use pixel_core::{FrameGenerationMode, InputEndpoint, LatencyMode, PerformanceTarget, SourceKind, SyntheticScene, psnr_bgra};
use pixel_engine::games::{self, DetectedGame};
use pixel_engine::perf::{self, Options, PerformanceTest, TestError};
use pixel_engine::settings::{EngineSettings, FrameGenerator};
use pixel_engine::upscaler::{PipelinedUpscaler, Step};
use pixel_engine::Engine;
use pixel_gpu::neural::AiSuperResolution;
use pixel_gpu::pixbuf::render_scene;
use pixel_gpu::{FrameInterpolator, MetalContext, QualityMode};
use pixel_input::file::TEST_PATTERN_ID;
use pixel_input::host_now;

static SERIAL: Mutex<()> = Mutex::new(());

#[test]
fn file_names_find_supported_games() {
    let p = |f: &str| games::profile_by_file(f).map(|p| p.key);
    assert_eq!(p("GTA_VI_gameplay_1080p30.mp4"), Some("gta6"));
    assert_eq!(p("Grand Theft Auto VI - Leonida drive.mov"), Some("gta6"));
    assert_eq!(p("gta6-heist.mp4"), Some("gta6"));
    assert_eq!(p("GTA Vice City.mp4"), None);
    assert_eq!(p("007 First Light — mission 3.mp4"), Some("007fl"));
    assert_eq!(p("Marvel's Spider-Man 2 swinging.mp4"), Some("msm2"));
    assert_eq!(p("spiderman2_4k.mov"), Some("msm2"));
    assert_eq!(p("Spider-Man Miles Morales.mp4"), None);
    assert_eq!(p("video.mp4"), None);
}

#[test]
fn console_reports_resolve() {
    assert_eq!(DetectedGame::from_console(Some("PPSA03016"), None).and_then(|g| g.profile).map(|p| p.key), Some("msm2"));
    assert!(DetectedGame::from_console(Some("PPSA99999"), Some("Grand Theft Auto VI")).unwrap().is_enhanced());
    assert!(!DetectedGame::from_console(Some("PPSA99999"), Some("Some Other Game")).unwrap().is_enhanced());
    assert!(DetectedGame::from_console(None, None).is_none());
}

#[test]
fn profiles_override_only_while_detected() {
    let mut s = EngineSettings { quality: QualityMode::Performance, ..Default::default() };
    let p = games::profile_by_name("Grand Theft Auto VI").unwrap();
    let e = s.enhanced(Some(p));
    assert!(e.quality == QualityMode::Balanced && e.latency_mode == LatencyMode::Balanced && e.frame_generation == FrameGenerationMode::On);
    assert_eq!(s.enhanced(None), s);
    s.frame_generation = FrameGenerationMode::Off;
    assert_eq!(s.enhanced(Some(p)).frame_generation, FrameGenerationMode::Off); // the user's "off" wins
}

#[test]
fn legacy_settings_decode() {
    let v: Vec<FrameGenerator> = serde_json::from_str(r#"["Veyra optical flow","Pixel optical flow"]"#).unwrap();
    assert_eq!(v, [FrameGenerator::OpticalFlow, FrameGenerator::OpticalFlow]);
    // Missing keys (saved by an older build) keep their defaults.
    let s: EngineSettings = serde_json::from_str(r#"{"version":3,"quality":"Quality","latencyMode":"Lowest latency","targetOutputFPS":120}"#).unwrap();
    assert_eq!(s.quality, QualityMode::Quality);
    assert_eq!(s.latency_mode, LatencyMode::Lowest);
    assert_eq!(s.target_output_fps, 120.0);
    assert!(s.remove_repeats && s.vsync);
    let back: EngineSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

/// The whole engine on the synthetic 30-in-60 source with a virtual 60 Hz
/// display (what `pixel-bench live` does): repeats removed, 30 -> 60 with
/// generated midpoints, nothing shown twice in a row.
#[test]
fn live_engine_generates_frames() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let engine = Engine::new().unwrap();
    // Always: Auto waits 2 s before generating, which made this flaky.
    engine.update_settings(EngineSettings {
        upscaling: pixel_engine::UpscalingMode::Standard,
        frame_generation: pixel_core::FrameGenerationMode::On,
        ..Default::default()
    });
    let ep = InputEndpoint { id: TEST_PATTERN_ID.into(), name: "pattern".into(), detail: String::new(), kind: SourceKind::File };
    engine.start(&ep).unwrap();
    let interval = 1.0 / 60.0;
    let start = host_now() + 0.1;
    let mut k = 0;
    while host_now() < start + 6.0 {
        let tick = start + k as f64 * interval;
        let wait = tick - interval - host_now();
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        let cb = engine.ctx.present_queue.commandBuffer().unwrap();
        let _ = engine.render_output(tick, interval, &cb);
        cb.commit();
        k += 1;
    }
    std::thread::sleep(Duration::from_millis(400));
    let m = engine.metrics();
    println!("{} | transport {:.1} content {:.1} out {:.1} gen {:.1} | real {} gen {} late {} | latency {:.1} ms", m.status,
        m.transport_fps, m.content_fps, m.output_fps, m.generated_fps, m.real_presented, m.generated_presented, m.late_frames, m.latency_ms);
    engine.stop();
    assert!(m.repeats_removed > 50, "repeats {}", m.repeats_removed);
    assert!((m.content_fps - 30.0).abs() < 3.0, "content {}", m.content_fps);
    assert!(m.generated_presented > 40 && (m.generated_fps - 30.0).abs() < 3.0, "generated {}", m.generated_presented);
    assert!(m.real_presented > 60, "real {}", m.real_presented);
    assert!(m.late_frames < 10, "late {}", m.late_frames);
    assert!(m.status.starts_with("Generating frames"), "{}", m.status);
}

#[test]
fn perf_test_short_run() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let o = Options { warmup_seconds: 0.2, sweep_seconds_per_mode: 0.4, sustain_seconds: 1.2, ..Default::default() };
    let r = PerformanceTest::new(PerformanceTarget::default(), o).unwrap().run(|_| {}).unwrap();
    let mut expected = vec!["Quality", "Balanced", "Performance"];
    if perf::apple_ai_available() {
        expected.push(perf::APPLE_AI_LABEL);
    }
    assert_eq!(r.sweep.iter().map(|m| m.quality.as_str()).collect::<Vec<_>>(), expected);
    assert!(r.sweep.iter().all(|m| m.pairs > 0 && m.pair_ms_p95 > 0.0));
    assert!(r.sustained.as_ref().unwrap().pairs > 0);
    assert!(r.verdict.expected_pair_ms.is_finite());
    println!("verdict {:?}: {:?}", r.verdict.recommended_quality, r.verdict.reasons);
}

#[test]
fn perf_test_cancels() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let o = Options { sustain_seconds: 30.0, ..Default::default() };
    let t = PerformanceTest::new(PerformanceTarget::default(), o).unwrap();
    let c = t.canceller();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        c.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let start = Instant::now();
    assert_eq!(t.run(|_| {}).unwrap_err(), TestError::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// Pipelined AI upscaling shows each picture two refreshes later, matching
/// the synchronous result.
#[test]
fn pipelined_upscaling() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if !AiSuperResolution::is_supported() {
        return;
    }
    let ctx = MetalContext::shared().unwrap();
    let (w, h) = (1920, 1080);
    let interp = FrameInterpolator::new(ctx.clone(), w, h, QualityMode::Performance, 3).unwrap();
    let scene = SyntheticScene::new(w, h, (24, -8), (-36, 14), 300, 7);
    let slots: Vec<_> = (0..3).map(|i| interp.ingest_sync(&render_scene(&scene, (i * 4) as f64).unwrap(), i, i as u64 + 1).unwrap()).collect();
    let mut up = PipelinedUpscaler::new(ctx.clone(), w, h, 2).unwrap();
    let mut shown = vec![];
    for (i, slot) in slots.iter().enumerate() {
        // Wait for the model before the next refresh so no step is late.
        while i > 0 && up.model_ms.lock().unwrap().sample_count() < i {
            std::thread::sleep(Duration::from_millis(2));
        }
        let cb = ctx.present_queue.commandBuffer().unwrap();
        let step = up.encode(&cb, &slot.rgba).unwrap();
        cb.commit();
        cb.waitUntilCompleted();
        match step {
            Step::WarmingUp => assert!(i < 2, "refresh {i} still warming up"),
            Step::Late(_) => panic!("refresh {i} late"),
            Step::Upscaled(t) => {
                assert_eq!(i, 2);
                shown.push(ctx.readback_bgra(&t).unwrap());
            }
        }
    }
    assert_eq!(shown.len(), 1);
    let mut sr = AiSuperResolution::new(ctx.clone(), w, h).unwrap();
    let r0 = sr.make_output_texture(&ctx, "ref0").unwrap();
    sr.upscale_sync(&ctx, &slots[0].rgba, &r0).unwrap();
    let r1 = sr.make_output_texture(&ctx, "ref1").unwrap();
    sr.upscale_sync(&ctx, &slots[1].rgba, &r1).unwrap();
    let p0 = psnr_bgra(&shown[0], &ctx.readback_bgra(&r0).unwrap(), w * 2, h * 2, 32);
    let p1 = psnr_bgra(&shown[0], &ctx.readback_bgra(&r1).unwrap(), w * 2, h * 2, 32);
    assert!(p0 > 35.0 && p0 > p1 + 5.0, "vs picture 0: {p0} dB, vs picture 1: {p1} dB");
}

#[allow(dead_code)]
fn _arc(_: Arc<()>) {}
