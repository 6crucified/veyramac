// SPDX-License-Identifier: GPL-3.0-only
//! Performance test: drives the real frame pipeline on synthetic 1080p video
//! and decides whether 30 -> 60 fps with 4K output fits on this Mac.
//!
//! Paced like live streaming (source pictures every 33 ms, one output picture
//! per 16.7 ms refresh, each with its own deadline), not flat out: a
//! serialized flat-out loop adds GPU and Neural Engine waits that overlap when
//! streaming, and it under-reported capable Macs by a wide margin.
//! Two stages run concurrently, like the live engine:
//!   generation: ingest -> repeat check -> motion -> one generated picture per
//!     pair (Pixel optical flow, or Apple AI on the Neural Engine)
//!   presentation: every output picture upscaled to 3840x2160 with AI super
//!     resolution (bilinear where the Mac has no Neural Engine scaler)

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use objc2::rc::Retained;
use objc2_metal::{MTLCommandBuffer, MTLCommandQueue, MTLPixelFormat, MTLTextureUsage};
use pixel_core::{PerformanceTarget, PerformanceVerdict, QualityMeasurement, SustainedMeasurement, SyntheticScene, fourcc};
use pixel_gpu::metalfx::MetalFxFrameGenerator;
use pixel_gpu::neural::{AiFrameGenerator, AiSuperResolution};
use pixel_gpu::pixbuf::{PixelBuffer, render_scene};
use pixel_gpu::{FrameInterpolator, FrameSlot, GpuError, MetalContext, QualityMode, Texture};
use pixel_input::host_now;

use crate::present::FramePacer;
use crate::render::{encode_letterbox_blit, make_blit_pipeline};
use crate::upscaler::{DEPTH, PipelinedUpscaler, Step};

pub const APPLE_AI_LABEL: &str = "Apple AI";

pub fn metalfx_available() -> bool {
    MetalContext::shared().map(|c| MetalFxFrameGenerator::compatibility(&c).0).unwrap_or(false)
}

pub fn apple_ai_available() -> bool {
    AiFrameGenerator::is_supported()
}

pub fn ai_upscaling_available() -> bool {
    AiSuperResolution::is_supported()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub phase: String,
    pub fraction: f64,
    /// Latest measured time per source frame, ms (0 until known).
    pub current_pair_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub target: PerformanceTarget,
    pub verdict: PerformanceVerdict,
    /// Configurations measured, in preference order ("Quality", …, "Apple AI").
    pub sweep: Vec<QualityMeasurement>,
    pub sustained: Option<SustainedMeasurement>,
    pub upscaler: String,
    pub upscale_is_ai: bool,
    /// When AI upscaling does not fit: the best mode measured with standard
    /// (bilinear) 4K upscaling instead.
    pub standard_upscaling: Option<QualityMeasurement>,
    pub gpu_name: String,
    pub peak_thermal: String,
    /// Largest native resolution among connected displays.
    pub largest_display: Option<(usize, usize)>,
    pub seconds: f64,
}

impl Report {
    pub fn standard_upscaling_fits(&self) -> bool {
        self.standard_upscaling.as_ref().is_some_and(|m| m.fits(&self.target, self.verdict.slowdown))
    }
    pub fn has_4k_display(&self) -> bool {
        self.largest_display.is_some_and(|(w, h)| w >= 3840 && h >= 2160)
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub warmup_seconds: f64,
    pub sweep_seconds_per_mode: f64,
    pub sustain_seconds: f64,
    /// Rank Apple AI frame generation first (the user selected it).
    pub prefer_apple_ai: bool,
    /// Upscale with AI super resolution when the Mac supports it.
    pub ai_upscaling: bool,
    /// Refreshes each AI upscale gets (as in the engine); 0 = synchronous.
    pub pipeline_depth: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            warmup_seconds: 1.0,
            sweep_seconds_per_mode: 3.0,
            sustain_seconds: 20.0,
            prefer_apple_ai: false,
            ai_upscaling: true,
            pipeline_depth: std::env::var("PIXEL_TEST_PIPELINED").ok().and_then(|v| v.parse().ok()).unwrap_or(DEPTH),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Generator {
    Flow(QualityMode),
    AppleAi,
}

impl Generator {
    fn label(self) -> String {
        match self {
            Generator::Flow(q) => q.label().into(),
            Generator::AppleAi => APPLE_AI_LABEL.into(),
        }
    }
}

#[derive(Default)]
struct LoadResult {
    generation: Vec<f64>,
    present: Vec<f64>,
    windows: Vec<f64>,
    pairs: usize,
    outputs: usize,
    late_sources: usize,
    missed_refreshes: usize,
    skipped_refreshes: usize,
    seconds: f64,
}

fn pct(v: &[f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[(((s.len() - 1) as f64 * q).round() as usize).min(s.len() - 1)]
}

/// Load of the tighter stage, in ms of one source period.
fn load_of(gen_ms: f64, present: f64, period: f64, interval: f64) -> f64 {
    (gen_ms / period).max(present / interval) * period
}

impl LoadResult {
    fn load_ms(&self, q: f64, period: f64, interval: f64) -> f64 {
        load_of(pct(&self.generation, q), pct(&self.present, q), period, interval)
    }
    /// Late source pictures + missed refreshes over all deadlines.
    fn missed_fraction(&self) -> f64 {
        let n = self.pairs + self.outputs + self.skipped_refreshes;
        if n > 0 { (self.late_sources + self.missed_refreshes + self.skipped_refreshes) as f64 / n as f64 } else { 0.0 }
    }
    fn measurement(&self, label: String, period: f64, interval: f64) -> QualityMeasurement {
        QualityMeasurement {
            quality: label,
            pair_ms_p50: self.load_ms(0.5, period, interval),
            pair_ms_p95: self.load_ms(0.95, period, interval),
            pairs: self.pairs,
            generation_ms_p95: pct(&self.generation, 0.95),
            present_ms_p95: pct(&self.present, 0.95),
            missed_fraction: self.missed_fraction(),
        }
    }
}

pub struct PerformanceTest {
    ctx: Arc<MetalContext>,
    target: PerformanceTarget,
    options: Options,
    cancelled: Arc<AtomicBool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TestError {
    Cancelled,
    Gpu(String),
}

impl std::fmt::Display for TestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestError::Cancelled => f.write_str("Test cancelled"),
            TestError::Gpu(s) => f.write_str(s),
        }
    }
}

impl From<GpuError> for TestError {
    fn from(e: GpuError) -> Self {
        TestError::Gpu(e.to_string())
    }
}

/// Newest finished pair, handed from generation to presentation.
#[derive(Clone)]
struct TexPair(Retained<Texture>, Retained<Texture>);
unsafe impl Send for TexPair {}
unsafe impl Sync for TexPair {}
type Latest = Arc<Mutex<Option<TexPair>>>;

struct SendPtr<T>(T);
unsafe impl<T> Send for SendPtr<T> {}

impl PerformanceTest {
    pub fn new(mut target: PerformanceTarget, options: Options) -> Result<Self, TestError> {
        let ctx = MetalContext::shared()?;
        if options.ai_upscaling && ai_upscaling_available() {
            target.upscale_depth = options.pipeline_depth.max(1) as u32;
        }
        Ok(Self { ctx, target, options, cancelled: Arc::new(AtomicBool::new(false)) })
    }

    pub fn canceller(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Blocking; call off the main thread.
    pub fn run(&self, progress: impl Fn(Progress)) -> Result<Report, TestError> {
        let t0 = host_now();
        let mut configs = vec![Generator::Flow(QualityMode::Quality), Generator::Flow(QualityMode::Balanced), Generator::Flow(QualityMode::Performance)];
        if apple_ai_available() {
            if self.options.prefer_apple_ai {
                configs.insert(0, Generator::AppleAi);
            } else {
                configs.push(Generator::AppleAi);
            }
        }
        let ai_up = self.options.ai_upscaling && ai_upscaling_available();
        let o = &self.options;
        let total = o.warmup_seconds + configs.len() as f64 * o.sweep_seconds_per_mode + o.sustain_seconds;
        let elapsed_before = std::cell::Cell::new(0.0);
        let peak = std::cell::Cell::new(crate::monitor::thermal_level());
        let report = |phase: &str, local: f64, ms: f64| {
            peak.set(peak.get().max(crate::monitor::thermal_level()));
            progress(Progress { phase: phase.into(), fraction: ((elapsed_before.get() + local) / total).min(1.0), current_pair_ms: ms });
        };
        report("Preparing test video…", 0.0, 0.0);
        let frames = self.make_frames()?;

        // Warm-up (shader compilation, Neural Engine model load, clocks ramp up).
        self.load(Generator::Flow(QualityMode::Balanced), ai_up, &frames, o.warmup_seconds, 0.5, &|t, ms| {
            report("Warming up GPU and Neural Engine…", t, ms)
        })?;
        elapsed_before.set(elapsed_before.get() + o.warmup_seconds);

        let present_interval = if ai_up { self.target.upscale_budget_ms() } else { self.target.output_interval_ms() };
        let mut sweep = Vec::new();
        for g in &configs {
            let what = if *g == Generator::AppleAi { " frame generation" } else { " quality" };
            let r = self.load(*g, ai_up, &frames, o.sweep_seconds_per_mode, 0.5, &|t, ms| {
                report(&format!("Measuring {}{what}…", g.label()), t, ms)
            })?;
            sweep.push(r.measurement(g.label(), self.target.pair_budget_ms(), present_interval));
            elapsed_before.set(elapsed_before.get() + o.sweep_seconds_per_mode);
        }

        // Sustained stress with the first configuration that fits (or the lightest).
        let fits = sweep.iter().find(|m| m.fits(&self.target, 1.0)).map(|m| m.quality.clone());
        let chosen = configs.iter().copied().find(|c| Some(c.label()) == fits).unwrap_or(Generator::Flow(QualityMode::Performance));
        let r = self.load(chosen, ai_up, &frames, o.sustain_seconds, 1.0, &|t, ms| {
            report(&format!("Full load for {} s ({})…", o.sustain_seconds as i64, chosen.label()), t, ms)
        })?;
        let sustained = SustainedMeasurement {
            quality: chosen.label(),
            window_cost_ms: r.windows.clone(),
            pairs: r.pairs,
            seconds: r.seconds,
            missed_fraction: r.missed_fraction(),
        };
        peak.set(peak.get().max(crate::monitor::thermal_level()));
        let verdict = PerformanceVerdict::evaluate(&self.target, &sweep, Some(&sustained), peak.get() >= 3);

        // AI 4K does not fit: does standard 4K upscaling? (best flow mode first)
        let mut standard = None;
        if !verdict.possible && ai_up {
            for q in [QualityMode::Quality, QualityMode::Balanced, QualityMode::Performance] {
                let r = self.load(Generator::Flow(q), false, &frames, 2.0, 0.5, &|t, ms| {
                    report(&format!("Checking standard 4K upscaling ({})…", q.label()), t.min(0.1), ms)
                })?;
                let m = r.measurement(q.label().into(), self.target.pair_budget_ms(), self.target.output_interval_ms());
                let ok = m.fits(&self.target, verdict.slowdown);
                standard = Some(m);
                if ok {
                    break;
                }
            }
        }
        Ok(Report {
            target: self.target,
            verdict,
            sweep,
            sustained: Some(sustained),
            upscaler: if ai_up {
                "AI Super Resolution (Neural Engine)".into()
            } else {
                "Bilinear (AI super resolution needs macOS 26 on Apple silicon)".into()
            },
            upscale_is_ai: ai_up,
            standard_upscaling: standard,
            gpu_name: self.ctx.device_name(),
            peak_thermal: crate::monitor::thermal_label_of(peak.get()).into(),
            largest_display: largest_display(),
            seconds: host_now() - t0,
        })
    }

    /// Moving 1080p pictures; the last one jumps back to the first (a scene
    /// cut once per cycle, like real video).
    fn make_frames(&self) -> Result<Vec<PixelBuffer>, TestError> {
        let (w, h) = (self.target.source_width as usize, self.target.source_height as usize);
        let scene = SyntheticScene::new(w, h, (24, -8), (-36, 14), h * 3 / 10, 7);
        (0..12)
            .map(|i| {
                if self.is_cancelled() {
                    return Err(TestError::Cancelled);
                }
                Ok(render_scene(&scene, i as f64)?)
            })
            .collect()
    }

    /// Runs the pipeline the way live streaming does: a source picture arrives
    /// every source period and is generated on the processing queue, while
    /// the presentation side upscales one output picture per refresh. Both
    /// run at once and compete for the GPU and Neural Engine.
    fn load(
        &self,
        generator: Generator,
        ai_upscale: bool,
        frames: &[PixelBuffer],
        seconds: f64,
        window: f64,
        tick: &dyn Fn(f64, f64),
    ) -> Result<LoadResult, TestError> {
        let ctx = self.ctx.clone();
        let target = self.target;
        let (sw, sh) = (target.source_width as usize, target.source_height as usize);
        let quality = if let Generator::Flow(q) = generator { q } else { QualityMode::Performance };
        let interp = Arc::new(FrameInterpolator::new(ctx.clone(), sw, sh, quality, 8)?);
        let outputs: Vec<Retained<Texture>> = (0..4).map(|_| interp.make_output_texture("test.out")).collect::<Result<_, _>>()?;
        let latest: Latest = Arc::new(Mutex::new(None));
        let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (period, interval) = (1.0 / target.source_fps, 1.0 / target.output_fps);
        let gen_times: Arc<Mutex<Vec<(f64, f64)>>> = Arc::new(Mutex::new(vec![]));
        let late_sources = Arc::new(Mutex::new(0usize));
        let start = host_now() + 0.05;
        // First half second: sessions and models load (a one-off stall a stream
        // pays once, at start). Not measured.
        let measure_from = start + 0.5f64.min(seconds * 0.25);
        let ai_gen = if generator == Generator::AppleAi {
            Some(Arc::new(AiFrameGenerator::new(ctx.clone(), sw, sh, AiFrameGenerator::phases_for(target.outputs_per_pair() as usize))?))
        } else {
            None
        };

        // Generation: one source picture per period.
        let producer = {
            let (ctx, interp, frames) = (ctx.clone(), interp.clone(), SendPtr(frames.to_vec()));
            let outputs = SendPtr(outputs.clone());
            let (latest, failure, stop, gen_times, late_sources, ai_gen) =
                (latest.clone(), failure.clone(), stop.clone(), gen_times.clone(), late_sources.clone(), ai_gen.clone());
            std::thread::spawn(move || {
                pixel_input::set_thread_qos(pixel_input::Qos::UserInteractive);
                let (frames, outputs) = (frames, outputs);
                let r = (|| -> Result<(), String> {
                    let mut prev: Option<Arc<FrameSlot>> = None;
                    let mut prev_prev: Option<Arc<FrameSlot>> = None;
                    let mut i = 0usize;
                    let mut due = start;
                    while !stop.load(Ordering::Relaxed) {
                        FramePacer::sleep_until(due);
                        let cb = ctx.processing_queue.commandBuffer().ok_or("command buffer")?;
                        let slot = interp.slots[i % interp.slots.len()].clone();
                        let id = i as u64 + 1;
                        interp.encode_ingest(&cb, &frames.0[i % frames.0.len()], &slot, id).map_err(|e| e.to_string())?;
                        let out = outputs.0[i % outputs.0.len()].clone();
                        if let Some(a) = &prev {
                            interp.encode_difference(&cb, &slot, a);
                            interp.encode_motion(&cb, a, &slot, prev_prev.as_deref()).map_err(|e| e.to_string())?;
                            if let Generator::Flow(_) = generator {
                                interp.encode_synthesis(&cb, a, &slot, 0.5, &out).map_err(|e| e.to_string())?;
                            }
                        }
                        if let Some(g) = &ai_gen {
                            g.encode_register(&cb, &slot.rgba, id).map_err(|e| e.to_string())?;
                        }
                        cb.commit();
                        cb.waitUntilCompleted();
                        if let Some(e) = cb.error() {
                            return Err(e.localizedDescription().to_string());
                        }
                        if let Some(a) = &prev {
                            if let Some(g) = &ai_gen {
                                let pair = Arc::new((Mutex::new(None), Condvar::new()));
                                let p2 = pair.clone();
                                g.generate(a.frame_id(), id, move |r| {
                                    *p2.0.lock().unwrap() = Some(r);
                                    p2.1.notify_all();
                                });
                                let mut gd = pair.0.lock().unwrap();
                                while gd.is_none() {
                                    gd = pair.1.wait(gd).unwrap();
                                }
                                if let Some(Err(e)) = gd.take() {
                                    return Err(e.to_string());
                                }
                                let cb2 = ctx.processing_queue.commandBuffer().ok_or("command buffer")?;
                                g.encode_result(&cb2, a.frame_id(), 0.5, &out, false).map_err(|e| e.to_string())?;
                                cb2.commit();
                                cb2.waitUntilCompleted();
                            }
                            *latest.lock().unwrap() = Some(TexPair(a.rgba.clone(), out.clone()));
                            let now = host_now();
                            let ms = (now - due) * 1000.0;
                            if due >= measure_from {
                                gen_times.lock().unwrap().push((now, ms));
                                if ms > period * 1000.0 {
                                    *late_sources.lock().unwrap() += 1;
                                }
                            }
                        }
                        prev_prev = prev.take();
                        prev = Some(slot);
                        i += 1;
                        due += period;
                        let now = host_now();
                        if now > due + period {
                            due = now; // far behind: a real source would have dropped pictures
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = r {
                    *failure.lock().unwrap() = Some(e);
                }
            })
        };
        struct StopOnDrop(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        let _guard = StopOnDrop(stop.clone(), Some(producer));

        // Presentation (this thread): one output picture per refresh, to 4K.
        let mut sr: Option<AiSuperResolution> = None;
        let mut sr_out: Option<Retained<Texture>> = None;
        let mut piped: Option<PipelinedUpscaler> = None;
        let model_dues: Arc<Mutex<std::collections::VecDeque<f64>>> = Arc::default();
        let model_done: Arc<Mutex<Vec<(f64, f64)>>> = Arc::default();
        if ai_upscale {
            let s = AiSuperResolution::new(ctx.clone(), sw, sh)?;
            sr_out = Some(s.make_output_texture(&ctx, "sr.out")?);
            sr = Some(s);
            if self.options.pipeline_depth > 0 {
                let mut p = PipelinedUpscaler::new(ctx.clone(), sw, sh, self.options.pipeline_depth)?;
                let (dues, done) = (model_dues.clone(), model_done.clone());
                p.on_model_done = Some(Arc::new(move |now| {
                    if let Some(due) = dues.lock().unwrap().pop_front() {
                        if due >= measure_from {
                            done.lock().unwrap().push((now, (now - due) * 1000.0));
                        }
                    }
                }));
                piped = Some(p);
            }
        }
        let present_budget = interval * if piped.is_none() { 1.0 } else { self.options.pipeline_depth as f64 };
        let blit = make_blit_pipeline(&ctx)?;
        let final_4k = ctx.make_texture_usage(
            MTLPixelFormat::BGRA8Unorm,
            target.output_width as usize,
            target.output_height as usize,
            "test.4k",
            MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget,
        )?;
        let trace = std::env::var("PIXEL_TEST_TRACE").is_ok();
        let mut r = LoadResult::default();
        let mut present_times: Vec<(f64, f64)> = vec![];
        let mut k = 0usize;
        let (mut last_tick, mut window_start, mut last_window_ms) = (start, measure_from, 0.0);
        let wait = |cb: &pixel_gpu::CommandBuffer| -> Result<(), TestError> {
            cb.commit();
            cb.waitUntilCompleted();
            match cb.error() {
                Some(e) => Err(TestError::Gpu(e.localizedDescription().to_string())),
                None => Ok(()),
            }
        };
        while host_now() - start < seconds {
            if self.is_cancelled() {
                return Err(TestError::Cancelled);
            }
            if let Some(e) = failure.lock().unwrap().clone() {
                return Err(TestError::Gpu(e));
            }
            let due = start + k as f64 * interval;
            FramePacer::sleep_until(due);
            k += 1;
            let Some(TexPair(real, generated)) = latest.lock().unwrap().clone() else { continue };
            let picture = if k % target.outputs_per_pair() as usize == 0 { real } else { generated };
            let cb_a = ctx.present_queue.commandBuffer().ok_or(TestError::Gpu("command buffer".into()))?;
            let mut stale = false;
            if let Some(p) = piped.as_mut() {
                // Pipelined: merge the previous picture, split this one.
                match p.encode(&cb_a, &picture)? {
                    Step::Upscaled(t) => encode_letterbox_blit(&cb_a, &blit, &t, &final_4k),
                    Step::Late(t) => {
                        stale = true;
                        encode_letterbox_blit(&cb_a, &blit, &t, &final_4k)
                    }
                    Step::WarmingUp => encode_letterbox_blit(&cb_a, &blit, &picture, &final_4k),
                }
                if !stale {
                    model_dues.lock().unwrap().push_back(due);
                }
                wait(&cb_a)?;
                if trace && r.outputs % 30 == 0 {
                    let m = p.model_ms.lock().unwrap().clone();
                    eprintln!(
                        "TRACE pipelined gpu {:.1} wall {:.1} model p50 {:.1} p95 {:.1}{}",
                        (cb_a.GPUEndTime() - cb_a.GPUStartTime()) * 1000.0,
                        (host_now() - due) * 1000.0,
                        m.percentile(0.5),
                        m.percentile(0.95),
                        if stale { " LATE" } else { "" }
                    );
                }
            } else if let (Some(s), Some(out)) = (sr.as_mut(), sr_out.as_ref()) {
                s.encode_split(&cb_a, &picture)?;
                wait(&cb_a)?;
                s.run_model()?;
                let cb_b = ctx.present_queue.commandBuffer().ok_or(TestError::Gpu("command buffer".into()))?;
                s.encode_merge(&cb_b, out)?;
                encode_letterbox_blit(&cb_b, &blit, out, &final_4k);
                wait(&cb_b)?;
            } else {
                encode_letterbox_blit(&cb_a, &blit, &picture, &final_4k);
                wait(&cb_a)?;
            }
            let now = host_now();
            let ms = (now - due) * 1000.0;
            let next = ((now - start) / interval).ceil() as usize;
            if due >= measure_from {
                if piped.is_none() {
                    present_times.push((now, ms));
                }
                r.outputs += 1;
                if ms > interval * 1000.0 || stale {
                    r.missed_refreshes += 1;
                }
                // Refreshes that passed while this one was still rendering are missed too.
                if next > k {
                    r.skipped_refreshes += next - k;
                }
            }
            if next > k {
                k = next;
            }
            if due >= measure_from && now - window_start >= window {
                let g: Vec<f64> = gen_times.lock().unwrap().iter().filter(|x| x.0 >= window_start).map(|x| x.1).collect();
                if piped.is_some() {
                    present_times.append(&mut model_done.lock().unwrap());
                }
                let pr: Vec<f64> = present_times.iter().filter(|x| x.0 >= window_start).map(|x| x.1).collect();
                last_window_ms = load_of(pct(&g, 0.95), pct(&pr, 0.95), period * 1000.0, present_budget * 1000.0);
                r.windows.push(last_window_ms);
                window_start = now;
            }
            if now - last_tick >= 0.1 {
                last_tick = now;
                tick(now - start, last_window_ms);
            }
        }
        stop.store(true, Ordering::Relaxed);
        r.seconds = host_now() - start;
        let gens = gen_times.lock().unwrap().clone();
        r.generation = gens.iter().map(|x| x.1).collect();
        r.pairs = gens.len();
        r.late_sources = *late_sources.lock().unwrap();
        present_times.append(&mut model_done.lock().unwrap());
        r.present = present_times.iter().map(|x| x.1).collect();
        if trace {
            eprintln!(
                "TRACE {}: pairs {} late {} · outputs {} missed {} skipped {}",
                generator.label(),
                r.pairs,
                r.late_sources,
                r.outputs,
                r.missed_refreshes,
                r.skipped_refreshes
            );
        }
        if r.windows.is_empty() {
            r.windows = vec![r.load_ms(0.95, period * 1000.0, present_budget * 1000.0)];
        }
        Ok(r)
    }
}

/// Largest native panel resolution over all connected displays (scaled HiDPI
/// modes can exceed the panel, so only the native mode counts).
pub fn largest_display() -> Option<(usize, usize)> {
    use objc2_core_graphics::{CGDisplayCopyAllDisplayModes, CGDisplayMode, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGGetActiveDisplayList};
    unsafe {
        let mut count = 0u32;
        CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count);
        if count == 0 {
            return None;
        }
        let mut ids = vec![0u32; count as usize];
        CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count);
        let mut best: Option<(usize, usize)> = None;
        for id in ids {
            let mut native: Option<(usize, usize)> = None;
            if let Some(modes) = CGDisplayCopyAllDisplayModes(id, None) {
                let modes: &objc2_core_foundation::CFArray<CGDisplayMode> = modes.cast_unchecked();
                for m in modes.iter() {
                    if CGDisplayMode::io_flags(Some(&m)) & 0x0200_0000 != 0 {
                        let (w, h) = (CGDisplayMode::pixel_width(Some(&m)), CGDisplayMode::pixel_height(Some(&m)));
                        if native.is_none_or(|n| w * h > n.0 * n.1) {
                            native = Some((w, h));
                        }
                    }
                }
            }
            let (w, h) = native.unwrap_or((CGDisplayPixelsWide(id), CGDisplayPixelsHigh(id)));
            if best.is_none_or(|b| w * h > b.0 * b.1) {
                best = Some((w, h));
            }
        }
        best
    }
}

#[allow(dead_code)]
fn _fourcc() -> u32 {
    fourcc::BGRA
}
