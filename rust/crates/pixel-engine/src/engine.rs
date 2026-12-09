// SPDX-License-Identifier: GPL-3.0-only
//! Pixel engine: any provider -> GPU ingest -> repeat removal ->
//! bidirectional motion -> display-clocked synthesis/presentation.
//!
//! Threads:
//!   provider threads -> `FrameSink::on_frame` hops to the engine thread
//!   engine thread    -> slot bookkeeping, encodes ingest/motion on the processing queue
//!   Metal callbacks  -> hop back to the engine thread
//!   display thread   -> `render_output` (planner + synthesis on the present queue)
//! The UI only reads `metrics()` snapshots.
//!
//! Locks are always taken in the order present -> kept -> refcount, and the
//! display thread never waits for the engine thread (that was a deadlock).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_metal::{MTLCommandBuffer, MTLCommandQueue, MTLTexture};
use pixel_core::{
    ContentCadence, FrameGenerationMode, InputEndpoint, PlannerFrame, PresentationDecision, PresentationPlanner,
    ProviderError, ProviderState, RateMeter, RollingStats, SourceDiagnostics, SourceKind, VideoFormat, should_interpolate,
};
use pixel_gpu::metalfx::MetalFxFrameGenerator;
use pixel_gpu::neural::AiFrameGenerator;
use pixel_gpu::{CommandBuffer, FrameInterpolator, FrameSlot, MetalContext, QualityMode, Texture, on_completed};
use pixel_input::capture::CaptureCardProvider;
use pixel_input::feedback::FEEDBACK_STATS;
use pixel_input::file::FileVideoProvider;
use pixel_input::remoteplay::RemotePlayProvider;
use pixel_input::{FrameSink, VideoFrame, VideoInputProvider, host_now, keychain};

use crate::monitor;
use crate::render::{RenderPipeline, encode_letterbox_blit, make_blit_pipeline};
use crate::settings::{EngineMetrics, EngineSettings, FrameGenerator, UpscalingMode};
use crate::upscaler::{DEPTH, PipelinedUpscaler, Step};

#[derive(Clone)]
struct KeptFrame {
    id: u64,
    slot: Arc<FrameSlot>,
    time: f64,
    #[allow(dead_code)]
    arrival: f64,
    motion_ready: bool,
}

#[derive(Clone, Copy)]
struct AiPair {
    b: u64,
    #[allow(dead_code)]
    arrival: f64,
    motion_done: bool,
    motion_ok: bool,
    ai_done: bool,
    ai_ok: bool,
}

/// Display-side state, guarded by the present lock.
struct Present {
    interp: Option<Arc<FrameInterpolator>>,
    outputs: Vec<Retained<Texture>>,
    output_index: usize,
    blit: Retained<RenderPipeline>,
    display_hz: f64,
    refresh_intervals: RollingStats,
    ai_gen: Option<Arc<AiFrameGenerator>>,
    mfx: Option<MetalFxFrameGenerator>,
    mfx_failed: Option<(usize, usize)>,
    sr: Option<PipelinedUpscaler>,
    sr_active: bool,
    sr_failed: Option<(usize, usize)>,
    /// 1 per refresh whose AI picture was late (repeated), else 0.
    sr_late: RollingStats,
}

unsafe impl Send for Present {}

type Job = Box<dyn FnOnce(&mut EngineState) + Send>;

struct Inner {
    ctx: Arc<MetalContext>,
    capture_card: Arc<CaptureCardProvider>,
    remote_play: Arc<RemotePlayProvider>,
    file: Arc<FileVideoProvider>,
    tx: Mutex<Sender<Job>>,
    settings: Mutex<EngineSettings>,
    present: Mutex<Present>,
    kept: Mutex<Vec<KeptFrame>>,
    refcount: Mutex<Vec<i32>>,
    planner: Mutex<PresentationPlanner>,
    metrics: Mutex<EngineMetrics>,
    on_metrics: Mutex<Option<Arc<dyn Fn(&EngineMetrics) + Send + Sync>>>,
    presented: Mutex<RateMeter>,
    generated: Mutex<RateMeter>,
    synth_gpu: Mutex<RollingStats>,
    ai_counters: Mutex<(u64, u64)>,
    mfx_state: Mutex<(u64, String)>,
    sr_state: Mutex<(String, RollingStats)>,
    /// AI upscaling could not keep up with the display this session; bilinear is used.
    sr_over_budget: AtomicBool,
    errors: Mutex<Vec<String>>,
    provider: Mutex<Option<SourceKind>>,
    controls_cancel: Mutex<Arc<AtomicBool>>,
    controls_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// GPU utilisation, memory MB, thermal label, thermal level: sampled on
    /// their own thread (the IOKit query takes ~6 ms and stalled the engine
    /// thread four times a second, adding ~9 ms of planner latency).
    system: Mutex<(Option<f64>, f64, String, i64)>,
}

unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

impl Inner {
    fn send(&self, job: impl FnOnce(&mut EngineState) + Send + 'static) {
        let _ = self.tx.lock().unwrap().send(Box::new(job));
    }

    fn retain(&self, slots: &[Arc<FrameSlot>]) {
        let mut rc = self.refcount.lock().unwrap();
        for s in slots {
            if let Some(r) = rc.get_mut(s.index) {
                *r += 1;
            }
        }
    }

    fn release(&self, slots: &[Arc<FrameSlot>]) {
        let mut rc = self.refcount.lock().unwrap();
        for s in slots {
            if let Some(r) = rc.get_mut(s.index) {
                *r = (*r - 1).max(0);
            }
        }
    }

    fn note_error(&self, s: impl Into<String>) {
        let s = s.into();
        eprintln!("engine notice: {s}");
        let (h, m, sec) = local_hms();
        let mut e = self.errors.lock().unwrap();
        e.push(format!("{h:02}:{m:02}:{sec:02}  {s}"));
        if e.len() > 30 {
            e.remove(0);
        }
    }

    fn provider(&self, kind: SourceKind) -> &dyn VideoInputProvider {
        match kind {
            SourceKind::CaptureCard => &*self.capture_card,
            SourceKind::RemotePlay => &*self.remote_play,
            SourceKind::File => &*self.file,
        }
    }

    /// Output rate actually achievable: each output picture is shown for a
    /// whole number of refreshes (40 fps needs 120 Hz; on 60 Hz it becomes 30).
    fn effective_output_fps(&self) -> f64 {
        let hz = self.present.lock().unwrap().display_hz;
        let target = self.settings.lock().unwrap().target_output_fps;
        if target <= 0.0 {
            return hz;
        }
        hz / (hz / target).round().max(1.0)
    }
}

fn local_hms() -> (i32, i32, i32) {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        (tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

/// Engine-thread state.
struct EngineState {
    inner: Arc<Inner>,
    next_id: u64,
    ingest_in_flight: u32,
    effective_quality: QualityMode,
    cadence: ContentCadence,
    arrivals: RateMeter,
    kept_rate: RateMeter,
    motion_gpu: RollingStats,
    motion_window: RollingStats,
    processing: RollingStats,
    transport: RollingStats,
    engine_drops: u64,
    low_confidence_pairs: u64,
    interpolating: bool,
    mode_candidate_since: Option<f64>,
    trace_tick: u64,
    ai_ratio: usize,
    ai_failed_key: Option<String>,
    ai_pairs: HashMap<u64, AiPair>,
    ai_gen_times: RollingStats,
    /// Quality ceiling lowered when the GPU cannot keep motion estimation in budget.
    gpu_quality_cap: QualityMode,
    motion_samples_since_build: u32,
    last_thermal: i64,
}

fn quality_rank(q: QualityMode) -> u8 {
    match q {
        QualityMode::Performance => 0,
        QualityMode::Balanced => 1,
        QualityMode::Quality => 2,
    }
}

impl EngineState {
    fn reset_pipeline(&mut self) {
        self.cadence.reset();
        self.inner.planner.lock().unwrap().reset();
        self.inner.kept.lock().unwrap().clear();
        let n = self.inner.present.lock().unwrap().interp.as_ref().map(|i| i.slots.len()).unwrap_or(0);
        *self.inner.refcount.lock().unwrap() = vec![0; n];
        self.ingest_in_flight = 0;
        self.ai_pairs.clear();
    }

    fn apply_thermal_policy(&mut self) {
        let settings = self.inner.settings.lock().unwrap().clone();
        let mut q = settings.quality;
        if quality_rank(self.gpu_quality_cap) < quality_rank(q) {
            q = self.gpu_quality_cap;
        }
        if settings.thermal_adaptation && self.inner.system.lock().unwrap().3 >= 2 {
            q = QualityMode::Performance;
        }
        // With Apple AI generating the pictures, motion only gates scene cuts
        // and serves as the fallback: the lightest mode is enough.
        if settings.generator == FrameGenerator::AppleAi {
            q = QualityMode::Performance;
        }
        let interp = self.inner.present.lock().unwrap().interp.clone();
        if q == self.effective_quality && interp.is_some() {
            return;
        }
        self.effective_quality = q;
        if let Some(i) = interp {
            self.rebuild_interpolator(i.geometry.width, i.geometry.height);
        }
    }

    fn rebuild_interpolator(&mut self, width: usize, height: usize) {
        // Build outside the present lock: the display keeps showing the old
        // pipeline meanwhile, and only the swap blocks a refresh.
        let inner = self.inner.clone();
        let same_size = inner
            .present
            .lock()
            .unwrap()
            .interp
            .as_ref()
            .is_some_and(|i| i.geometry.width == width && i.geometry.height == height);
        let mark = inner.settings.lock().unwrap().mark_generated_frames;
        let built = FrameInterpolator::new(inner.ctx.clone(), width, height, self.effective_quality, 10).and_then(|mut i| {
            i.mark_generated = mark;
            let outs = (0..3).map(|k| i.make_output_texture(&format!("output{k}"))).collect::<Result<Vec<_>, _>>()?;
            Ok((i, outs))
        });
        match built {
            Ok((i, outs)) => {
                let n = i.slots.len();
                {
                    let mut p = inner.present.lock().unwrap();
                    p.interp = Some(Arc::new(i));
                    p.outputs = outs;
                    // Quality change only: keep cadence and output phase; just drop
                    // pictures held in old slots.
                    inner.kept.lock().unwrap().clear();
                    *inner.refcount.lock().unwrap() = vec![0; n];
                }
                if same_size {
                    self.ingest_in_flight = 0;
                    self.ai_pairs.clear();
                } else {
                    self.reset_pipeline();
                }
                self.motion_samples_since_build = 0;
                self.motion_window.reset();
                eprintln!("[pixel] interpolator {width}x{height} {}", self.effective_quality.label());
                self.prewarm_metalfx(width, height);
            }
            Err(e) => {
                inner.present.lock().unwrap().interp = None;
                inner.note_error(format!("GPU pipeline: {e}"));
            }
        }
    }

    /// Creates the MetalFX interpolator off every hot thread, so its pipeline
    /// compile never stalls a refresh.
    fn prewarm_metalfx(&self, width: usize, height: usize) {
        if self.inner.settings.lock().unwrap().generator != FrameGenerator::MetalFx {
            return;
        }
        {
            let p = self.inner.present.lock().unwrap();
            let have = p.mfx.as_ref().is_some_and(|g| g.width == width && g.height == height);
            if have || p.mfx_failed == Some((width, height)) {
                return;
            }
        }
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            let t0 = host_now();
            match MetalFxFrameGenerator::new(&inner.ctx, width, height) {
                Ok(g) => {
                    inner.present.lock().unwrap().mfx = Some(g);
                    eprintln!("engine: MetalFX {width}x{height} ready in {:.0} ms (prewarmed)", (host_now() - t0) * 1000.0);
                }
                Err(e) => {
                    inner.present.lock().unwrap().mfx_failed = Some((width, height));
                    inner.mfx_state.lock().unwrap().1 = format!("MetalFX unavailable: {e}");
                }
            }
        });
    }

    /// A slot nobody can read: not in `kept` and not referenced by in-flight
    /// GPU work. Claimed under the kept lock, the same lock `render_output`
    /// holds while it picks and retains, so a picture is never overwritten
    /// while it is shown (that race produced torn-looking frames).
    fn claim_free_slot(&self, interp: &FrameInterpolator) -> Option<Arc<FrameSlot>> {
        let kept = self.inner.kept.lock().unwrap();
        let in_use: HashSet<usize> = kept.iter().map(|k| k.slot.index).collect();
        let mut rc = self.inner.refcount.lock().unwrap();
        let slot = interp.slots.iter().find(|s| rc.get(s.index) == Some(&0) && !in_use.contains(&s.index))?;
        rc[slot.index] += 1;
        Some(slot.clone())
    }

    fn ingest(&mut self, frame: VideoFrame) {
        let (w, h) = (frame.pixel_buffer.width(), frame.pixel_buffer.height());
        let current = self.inner.present.lock().unwrap().interp.clone();
        if current.as_ref().is_none_or(|i| i.geometry.width != w || i.geometry.height != h) {
            self.rebuild_interpolator(w, h);
        }
        let Some(interp) = self.inner.present.lock().unwrap().interp.clone() else { return };
        // Bounded queue: never let GPU work pile up behind the live source.
        if self.ingest_in_flight >= 2 {
            self.engine_drops += 1;
            return;
        }
        let Some(cb) = self.inner.ctx.processing_queue.commandBuffer() else { return };
        let Some(slot) = self.claim_free_slot(&interp) else {
            self.engine_drops += 1;
            return;
        };
        self.next_id += 1;
        let id = self.next_id;
        let reference = self.inner.kept.lock().unwrap().last().cloned();
        if let Err(e) = interp.encode_ingest(&cb, &frame.pixel_buffer, &slot, id) {
            self.inner.release(&[slot]);
            self.inner.note_error(format!("Ingest: {e}"));
            return;
        }
        if let Some(r) = &reference {
            interp.encode_difference(&cb, &slot, &r.slot);
            self.inner.retain(&[r.slot.clone()]); // `slot` was retained when claimed
        }
        let mut held = vec![slot.clone()];
        held.extend(reference.as_ref().map(|r| r.slot.clone()));
        self.ingest_in_flight += 1;
        let inner = self.inner.clone();
        let compared = reference.is_some();
        let frame = Mutex::new(Some(frame));
        on_completed(&cb, move |cb| {
            let failed = cb.error().map(|e| e.localizedDescription().to_string());
            let (held, slot, frame) = (held.clone(), slot.clone(), frame.lock().unwrap().take());
            inner.send(move |st| {
                st.ingest_in_flight = st.ingest_in_flight.saturating_sub(1);
                st.inner.release(&held);
                if let Some(e) = failed {
                    st.inner.note_error(format!("GPU ingest failed: {e}"));
                    return;
                }
                if let Some(f) = frame {
                    st.ingested(f, slot, id, compared);
                }
            });
        });
        cb.commit();
    }

    fn ingested(&mut self, frame: VideoFrame, slot: Arc<FrameSlot>, id: u64, compared: bool) {
        let Some(interp) = self.inner.present.lock().unwrap().interp.clone() else { return };
        if slot.frame_id() != id {
            return;
        }
        let ts = frame.info.timestamp;
        let decision = self.cadence.observe(ts.host_time, compared.then(|| slot.difference()));
        if !decision.keep {
            return; // repeat: slot is immediately reusable
        }
        self.kept_rate.tick(ts.arrival);
        self.transport.add((ts.arrival - decision.content_time) * 1000.0);
        self.inner.planner.lock().unwrap().record_transport(ts.arrival - decision.content_time);

        let (previous, before_previous) = {
            let mut kept = self.inner.kept.lock().unwrap();
            let previous = kept.last().cloned();
            let before = if kept.len() >= 2 { Some(kept[kept.len() - 2].clone()) } else { None };
            kept.push(KeptFrame { id, slot: slot.clone(), time: decision.content_time, arrival: ts.arrival, motion_ready: false });
            if kept.len() > 5 {
                let n = kept.len() - 5;
                kept.drain(..n);
            }
            (previous, before)
        };

        let settings = self.inner.settings.lock().unwrap().clone();
        let out_rate = self.inner.effective_output_fps();
        let content = if self.cadence.content_rate() > 0.0 {
            self.cadence.content_rate()
        } else {
            1.0 / (decision.content_time - previous.as_ref().map_or(0.0, |p| p.time)).max(0.001)
        };
        let wanted = should_interpolate(content, out_rate, settings.frame_generation);
        // Hysteresis: the measured content rate wobbles (HUD redraws, hitches);
        // switch modes only after the new answer has held for two seconds.
        let now = host_now();
        if wanted != self.interpolating {
            let since = *self.mode_candidate_since.get_or_insert(now);
            if now - since > 2.0 || settings.frame_generation != FrameGenerationMode::Auto {
                self.interpolating = wanted;
                self.mode_candidate_since = None;
            }
        } else {
            self.mode_candidate_since = None;
        }
        let interpolate = self.interpolating;
        let max_gap = {
            let mut p = self.inner.planner.lock().unwrap();
            p.config.interpolate = interpolate;
            p.config.max_pair_gap
        };
        let use_ai = settings.generator == FrameGenerator::AppleAi
            && interpolate
            && self.prepare_ai_generator(interp.geometry.width, interp.geometry.height);
        if use_ai {
            self.register_for_ai(slot.clone(), id);
        }
        // Never interpolate across more than one missing stream frame (loss,
        // damaged-picture hold): the motion between the survivors is too
        // large and partly invisible, which is where smeared pictures come from.
        let Some(a) = previous else { return };
        if !interpolate
            || decision.content_time - a.time >= max_gap
            || decision.reason == pixel_core::CadenceReason::StaticHold
            || frame.info.lost_before > 1
        {
            return;
        }
        let Some(cb) = self.inner.ctx.processing_queue.commandBuffer() else { return };
        if let Err(e) = interp.encode_motion(&cb, &a.slot, &slot, before_previous.as_ref().map(|b| &*b.slot)) {
            self.inner.note_error(format!("Motion: {e}"));
            return;
        }
        if use_ai {
            self.ai_pairs.insert(
                a.id,
                AiPair { b: id, arrival: ts.arrival, motion_done: false, motion_ok: false, ai_done: false, ai_ok: false },
            );
            if self.ai_pairs.len() > 8 {
                if let Some(oldest) = self.ai_pairs.keys().min().copied() {
                    self.ai_pairs.remove(&oldest);
                }
            }
        }
        self.inner.retain(&[a.slot.clone(), slot.clone()]);
        let inner = self.inner.clone();
        let arrival = ts.arrival;
        on_completed(&cb, move |_| {
            let (a, slot) = (a.clone(), slot.clone());
            inner.send(move |st| {
                st.inner.release(&[a.slot.clone(), slot]);
                if a.slot.frame_id() != a.id {
                    return;
                }
                let Some(stats) = a.slot.motion_stats() else { return };
                st.motion_gpu.add(stats.gpu_seconds * 1000.0);
                st.motion_window.add(stats.gpu_seconds * 1000.0);
                // GPU overload: if motion keeps exceeding ~60 % of the source
                // interval, frames arrive late. Step the quality down rather
                // than stutter (ignoring warm-up after a rebuild).
                st.motion_samples_since_build += 1;
                if st.motion_samples_since_build > 150
                    && st.motion_window.sample_count() >= 90
                    && st.motion_window.percentile(0.9) > 20.0
                    && st.effective_quality != QualityMode::Performance
                {
                    st.gpu_quality_cap =
                        if st.effective_quality == QualityMode::Quality { QualityMode::Balanced } else { QualityMode::Performance };
                    st.motion_window.reset();
                    st.inner.note_error(format!(
                        "GPU busy (motion > 20 ms): quality lowered to {} to keep frames on time",
                        st.gpu_quality_cap.label()
                    ));
                    st.apply_thermal_policy();
                }
                // Confidence gate: a pair whose motion is mostly unreliable would
                // produce a smeared picture; show the real ones instead.
                let unreliable = !stats.is_discontinuity() && stats.inconsistent_fraction > 0.5 && stats.mean_warp_error > 0.035;
                if unreliable {
                    st.low_confidence_pairs += 1;
                }
                let ok = !stats.is_discontinuity() && !unreliable;
                if let Some(p) = st.ai_pairs.get_mut(&a.id) {
                    p.motion_done = true;
                    p.motion_ok = ok;
                    st.finish_ai_pair(a.id);
                } else {
                    st.mark_ready(a.id, ok, arrival);
                }
            });
        });
        cb.commit();
    }

    /// The pair starting at `a` can be shown as generated pictures.
    fn mark_ready(&mut self, a: u64, ok: bool, arrival: f64) {
        let ready = host_now();
        self.processing.add((ready - arrival) * 1000.0);
        self.inner.planner.lock().unwrap().record_processing(ready - arrival);
        if let Some(k) = self.inner.kept.lock().unwrap().iter_mut().find(|k| k.id == a) {
            k.motion_ready = ok;
        }
    }

    // ---- Apple AI frame generation

    fn prepare_ai_generator(&mut self, width: usize, height: usize) -> bool {
        let content = if self.cadence.content_rate() > 0.0 { self.cadence.content_rate() } else { 30.0 };
        let ratio = ((self.inner.effective_output_fps() / content).round() as usize).clamp(2, 4);
        {
            let p = self.inner.present.lock().unwrap();
            if p.ai_gen.as_ref().is_some_and(|g| g.width == width && g.height == height) && self.ai_ratio == ratio {
                return true;
            }
        }
        let key = format!("{width}x{height}@{ratio}");
        if self.ai_failed_key.as_deref() == Some(&key) {
            return false;
        }
        match AiFrameGenerator::new(self.inner.ctx.clone(), width, height, AiFrameGenerator::phases_for(ratio)) {
            Ok(g) => {
                self.inner.present.lock().unwrap().ai_gen = Some(Arc::new(g));
                self.ai_ratio = ratio;
                self.ai_pairs.clear();
                eprintln!("[pixel] Apple AI frame generation {width}x{height}, {ratio}x");
                true
            }
            Err(e) => {
                self.inner.present.lock().unwrap().ai_gen = None;
                self.ai_ratio = 0;
                self.ai_failed_key = Some(key);
                self.inner.note_error(format!("Apple AI frame generation unavailable ({e}); using optical flow"));
                false
            }
        }
    }

    /// Converts a kept picture for the model; when done, starts generation for
    /// the pair that ends at it.
    fn register_for_ai(&mut self, slot: Arc<FrameSlot>, id: u64) {
        let Some(g) = self.inner.present.lock().unwrap().ai_gen.clone() else { return };
        let Some(cb) = self.inner.ctx.processing_queue.commandBuffer() else { return };
        if let Err(e) = g.encode_register(&cb, &slot.rgba, id) {
            self.inner.note_error(format!("Apple AI: {e}"));
            return;
        }
        self.inner.retain(&[slot.clone()]);
        let inner = self.inner.clone();
        on_completed(&cb, move |cb| {
            let failed = cb.error().is_some();
            let (g, slot) = (g.clone(), slot.clone());
            inner.send(move |st| {
                st.inner.release(&[slot]);
                let Some(a) = st.ai_pairs.iter().find(|(_, p)| p.b == id).map(|(k, _)| *k) else { return };
                let current = st.inner.present.lock().unwrap().ai_gen.as_ref().is_some_and(|c| Arc::ptr_eq(c, &g));
                if failed || !current || !g.has_picture(a) {
                    st.ai_finished(a, false, None);
                    return;
                }
                let inner = st.inner.clone();
                g.generate(a, id, move |result| {
                    inner.send(move |st| match result {
                        Ok(s) => st.ai_finished(a, true, Some(s)),
                        Err(e) => {
                            st.inner.note_error(format!("Apple AI frame generation: {e}"));
                            st.ai_finished(a, false, None);
                        }
                    });
                });
            });
        });
        cb.commit();
    }

    fn ai_finished(&mut self, a: u64, ok: bool, seconds: Option<f64>) {
        if let Some(s) = seconds {
            self.ai_gen_times.add(s * 1000.0);
        }
        if let Some(p) = self.ai_pairs.get_mut(&a) {
            p.ai_done = true;
            p.ai_ok = ok;
        }
        self.finish_ai_pair(a);
    }

    fn finish_ai_pair(&mut self, a: u64) {
        let Some(st) = self.ai_pairs.get(&a).copied() else { return };
        if !st.motion_done || !st.ai_done {
            return;
        }
        self.ai_pairs.remove(&a);
        if !st.ai_ok {
            self.inner.ai_counters.lock().unwrap().1 += 1;
        }
        self.mark_ready(a, st.motion_ok, st.arrival);
    }

    // ---- metrics

    fn publish_metrics(&mut self) {
        let inner = self.inner.clone();
        let (gpu_util, memory_mb, thermal, level) = self.inner.system.lock().unwrap().clone();
        if level != self.last_thermal {
            self.last_thermal = level;
            self.apply_thermal_policy();
        }
        let now = host_now();
        let ps = inner.planner.lock().unwrap().stats();
        let cs = self.cadence.stats();
        let kind = *inner.provider.lock().unwrap();
        let source = kind.map(|k| inner.provider(k).diagnostics()).unwrap_or_default();
        *inner.remote_play.audio().target_delay.lock().unwrap() = ps.latency.max(0.03);
        if ps.latency > 0.0 {
            inner.file.audio.set_target_delay(ps.latency);
        }
        let settings = inner.settings.lock().unwrap().clone();
        let (display_hz, has_ai_gen) = {
            let p = inner.present.lock().unwrap();
            (p.display_hz, p.ai_gen.is_some())
        };
        let mut m = inner.metrics.lock().unwrap().clone();
        m.source_kind = kind;
        m.transport_fps = self.arrivals.rate(now);
        m.content_fps = self.kept_rate.rate(now);
        m.output_fps = inner.presented.lock().unwrap().rate(now);
        m.generated_fps = inner.generated.lock().unwrap().rate(now);
        m.display_hz = display_hz;
        m.effective_output_fps = inner.effective_output_fps();
        m.interpolating = inner.planner.lock().unwrap().config.interpolate && m.generated_fps > 0.0;
        m.latency_ms = ps.latency * 1000.0;
        m.controls_linked = inner.remote_play.accepts_input();
        m.feedback = FEEDBACK_STATS.lock().unwrap().clone();
        m.controls_status = if inner.remote_play.controls_only() {
            match inner.remote_play.state() {
                ProviderState::Running => "Controls via Remote Play".into(),
                ProviderState::Connecting(w) => format!("Controls: connecting ({w})"),
                ProviderState::Failed(w) | ProviderState::Interrupted(w) => format!("Controls: {w}"),
                _ => "Controls: off".into(),
            }
        } else {
            String::new()
        };
        let p50 = |r: &RollingStats| if r.is_empty() { 0.0 } else { r.percentile(0.5) };
        m.transport_ms = p50(&self.transport);
        m.motion_gpu_ms = p50(&self.motion_gpu);
        m.synth_gpu_ms = p50(&inner.synth_gpu.lock().unwrap());
        m.processing_ms = p50(&self.processing);
        m.gpu_utilization = gpu_util;
        m.memory_mb = memory_mb;
        m.thermal = thermal;
        m.quality = self.effective_quality;
        m.repeats_removed = cs.repeats;
        m.hud_only_repeats = cs.partial_repeats;
        m.engine_drops = self.engine_drops;
        m.late_frames = ps.late;
        m.discontinuities = ps.discontinuities;
        m.real_presented = ps.real;
        m.generated_presented = ps.generated;
        m.source = source;
        {
            let sr = inner.sr_state.lock().unwrap();
            m.upscaler = if kind.is_none() { String::new() } else { sr.0.clone() };
            m.upscale_ms = p50(&sr.1);
        }
        let (mfx_gen, mfx_status) = inner.mfx_state.lock().unwrap().clone();
        m.metalfx_generated = mfx_gen;
        m.metalfx_status = if settings.generator == FrameGenerator::MetalFx { mfx_status.clone() } else { String::new() };
        m.generator = if settings.generator == FrameGenerator::AppleAi && has_ai_gen {
            FrameGenerator::AppleAi
        } else if settings.generator == FrameGenerator::MetalFx && mfx_status.is_empty() && mfx_gen > 0 {
            FrameGenerator::MetalFx
        } else {
            FrameGenerator::OpticalFlow
        };
        m.ai_gen_ms = p50(&self.ai_gen_times);
        let (ai_made, ai_fallback) = *inner.ai_counters.lock().unwrap();
        m.ai_generated = ai_made;
        m.ai_fallbacks = ai_fallback;
        m.errors = inner.errors.lock().unwrap().clone();
        m.status = self.status_text(&m, &settings, kind.is_some());
        *inner.metrics.lock().unwrap() = m.clone();
        self.trace_tick += 1;
        if self.trace_tick % 20 == 0 && kind.is_some() {
            // every 5 s, for field logs
            eprintln!(
                "engine: transport {:.1} content {:.1} out {:.1} gen {:.1} | real {} gen {} late {} cuts {} lowconf {} | repeats {} (hud {}) | latency {:.0} ms motion {:.1} ms synth {:.1} ms | mode {} | gen {} ai {:.1} ms (made {}, fallback {}) metalfx {} | upscale {} {:.1} ms",
                m.transport_fps, m.content_fps, m.output_fps, m.generated_fps, m.real_presented, m.generated_presented, m.late_frames,
                m.discontinuities, self.low_confidence_pairs, m.repeats_removed, m.hud_only_repeats, m.latency_ms, m.motion_gpu_ms,
                m.synth_gpu_ms, if self.interpolating { "interpolate" } else { "pass-through" },
                match m.generator { FrameGenerator::AppleAi => "apple-ai", FrameGenerator::MetalFx => "metalfx", _ => "flow" },
                m.ai_gen_ms, m.ai_generated, m.ai_fallbacks, m.metalfx_generated,
                if m.upscaler.is_empty() { "none" } else { &m.upscaler }, m.upscale_ms
            );
        }
        let cb = inner.on_metrics.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(&m);
        }
    }

    fn status_text(&self, m: &EngineMetrics, s: &EngineSettings, active: bool) -> String {
        if !active {
            return "Idle".into();
        }
        if m.provider_state != ProviderState::Running {
            return m.provider_state.label();
        }
        if m.transport_fps < 1.0 {
            return "Waiting for pictures".into();
        }
        let (c, o) = (m.content_fps.round() as i64, m.output_fps.round() as i64);
        if s.frame_generation == FrameGenerationMode::Off {
            return "Pass-through (frame generation off)".into();
        }
        if !self.inner.planner.lock().unwrap().config.interpolate {
            return format!("Pass-through: {c} fps source already matches {} Hz output", m.display_hz as i64);
        }
        let up = if m.upscaler.starts_with("AI") { format!(" · {}", m.upscaler) } else { String::new() };
        if m.interpolating {
            return match m.generator {
                FrameGenerator::AppleAi => format!("Generating frames: {c} → {o} fps (Apple AI){up}"),
                FrameGenerator::MetalFx => format!("Generating frames: {c} → {o} fps (MetalFX){up}"),
                FrameGenerator::OpticalFlow => format!("Generating frames: {c} → {o} fps ({}){up}", m.quality.label()),
            };
        }
        "Interpolation armed, waiting for motion".into()
    }
}

/// Provider sink: hops frames onto the engine thread.
struct Sink {
    inner: Weak<Inner>,
}

impl FrameSink for Sink {
    fn on_frame(&self, source: SourceKind, frame: VideoFrame) {
        let Some(inner) = self.inner.upgrade() else { return };
        inner.send(move |st| {
            if *st.inner.provider.lock().unwrap() != Some(source) {
                return;
            }
            st.arrivals.tick(frame.info.timestamp.arrival);
            st.ingest(frame);
        });
    }

    fn on_state(&self, source: SourceKind, state: ProviderState) {
        let Some(inner) = self.inner.upgrade() else { return };
        if *inner.provider.lock().unwrap() != Some(source) && state != ProviderState::Idle {
            return;
        }
        inner.metrics.lock().unwrap().provider_state = state.clone();
        match state {
            ProviderState::Failed(m) => inner.note_error(m),
            ProviderState::Interrupted(m) => {
                inner.note_error(m);
                inner.send(|st| {
                    st.cadence.reset();
                    st.inner.planner.lock().unwrap().reset();
                });
            }
            _ => {}
        }
    }

    fn on_format(&self, source: SourceKind, format: VideoFormat) {
        let Some(inner) = self.inner.upgrade() else { return };
        if *inner.provider.lock().unwrap() == Some(source) {
            inner.metrics.lock().unwrap().format = Some(format);
        }
    }
}

pub struct Engine {
    pub ctx: Arc<MetalContext>,
    pub capture_card: Arc<CaptureCardProvider>,
    pub remote_play: Arc<RemotePlayProvider>,
    pub file: Arc<FileVideoProvider>,
    inner: Arc<Inner>,
    _sink: Arc<Sink>,
}

impl Engine {
    pub fn new() -> Result<Arc<Self>, ProviderError> {
        let ctx = MetalContext::shared().map_err(|e| ProviderError(e.to_string()))?;
        let blit = make_blit_pipeline(&ctx).map_err(|e| ProviderError(e.to_string()))?;
        let (tx, rx) = channel::<Job>();
        let inner = Arc::new(Inner {
            ctx: ctx.clone(),
            capture_card: Arc::new(CaptureCardProvider::new()),
            remote_play: Arc::new(RemotePlayProvider::new()),
            file: Arc::new(FileVideoProvider::new()),
            tx: Mutex::new(tx),
            settings: Mutex::new(EngineSettings::default()),
            present: Mutex::new(Present {
                interp: None,
                outputs: vec![],
                output_index: 0,
                blit,
                display_hz: 60.0,
                refresh_intervals: RollingStats::new(240),
                ai_gen: None,
                mfx: None,
                mfx_failed: None,
                sr: None,
                sr_active: false,
                sr_failed: None,
                sr_late: RollingStats::new(300),
            }),
            kept: Mutex::new(vec![]),
            refcount: Mutex::new(vec![]),
            planner: Mutex::new(PresentationPlanner::new()),
            metrics: Mutex::new(EngineMetrics { thermal: "nominal".into(), status: "Idle".into(), ..Default::default() }),
            on_metrics: Mutex::new(None),
            presented: Mutex::new(RateMeter::new(1.0)),
            generated: Mutex::new(RateMeter::new(1.0)),
            synth_gpu: Mutex::new(RollingStats::new(60)),
            ai_counters: Mutex::new((0, 0)),
            mfx_state: Mutex::new((0, String::new())),
            sr_state: Mutex::new((String::new(), RollingStats::new(60))),
            sr_over_budget: AtomicBool::new(false),
            errors: Mutex::new(vec![]),
            provider: Mutex::new(None),
            controls_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            controls_thread: Mutex::new(None),
            system: Mutex::new((None, 0.0, monitor::thermal_label(), monitor::thermal_level())),
        });
        {
            let weak = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("pixel.monitor".into())
                .spawn(move || {
                    while let Some(inner) = weak.upgrade() {
                        let s = (monitor::gpu_utilization(), monitor::memory_footprint_mb(), monitor::thermal_label(), monitor::thermal_level());
                        *inner.system.lock().unwrap() = s;
                        drop(inner);
                        std::thread::sleep(Duration::from_millis(500));
                    }
                })
                .expect("monitor thread");
        }
        let sink = Arc::new(Sink { inner: Arc::downgrade(&inner) });
        let weak: Weak<dyn FrameSink> = Arc::downgrade(&(sink.clone() as Arc<dyn FrameSink>));
        inner.capture_card.set_sink(Some(weak.clone()));
        inner.remote_play.set_sink(Some(weak.clone()));
        inner.file.set_sink(Some(weak));
        let state = EngineState {
            inner: inner.clone(),
            next_id: 0,
            ingest_in_flight: 0,
            effective_quality: QualityMode::Balanced,
            cadence: ContentCadence::new(),
            arrivals: RateMeter::new(1.0),
            kept_rate: RateMeter::new(1.0),
            motion_gpu: RollingStats::new(60),
            motion_window: RollingStats::new(90),
            processing: RollingStats::new(60),
            transport: RollingStats::new(60),
            engine_drops: 0,
            low_confidence_pairs: 0,
            interpolating: false,
            mode_candidate_since: None,
            trace_tick: 0,
            ai_ratio: 0,
            ai_failed_key: None,
            ai_pairs: HashMap::new(),
            ai_gen_times: RollingStats::new(60),
            gpu_quality_cap: QualityMode::Quality,
            motion_samples_since_build: 0,
            last_thermal: monitor::thermal_level(),
        };
        std::thread::Builder::new().name("pixel.engine".into()).spawn(move || run_engine(state, rx)).expect("engine thread");
        Ok(Arc::new(Self {
            ctx,
            capture_card: inner.capture_card.clone(),
            remote_play: inner.remote_play.clone(),
            file: inner.file.clone(),
            inner,
            _sink: sink,
        }))
    }

    /// Runs `f` on the engine thread and waits for it. Never call from the
    /// display thread.
    fn sync<R: Send + 'static>(&self, f: impl FnOnce(&mut EngineState) -> R + Send + 'static) -> R {
        let (tx, rx) = channel();
        self.inner.send(move |st| {
            let _ = tx.send(f(st));
        });
        rx.recv().expect("engine thread")
    }

    pub fn settings(&self) -> EngineSettings {
        self.inner.settings.lock().unwrap().clone()
    }

    pub fn update_settings(&self, new: EngineSettings) {
        self.inner.send(move |st| {
            let old = std::mem::replace(&mut *st.inner.settings.lock().unwrap(), new.clone());
            *st.inner.capture_card.request.lock().unwrap() = new.capture_request;
            st.inner.remote_play.set_settings(new.remote_play.clone());
            st.cadence.dedup_enabled = new.remove_repeats;
            {
                let mut p = st.inner.planner.lock().unwrap();
                p.config.target_output_rate = new.target_output_fps;
                p.config.latency_mode = new.latency_mode;
            }
            if new.quality != old.quality || new.generator != old.generator {
                st.gpu_quality_cap = QualityMode::Quality;
                st.apply_thermal_policy();
            }
            if new.generator != old.generator {
                st.inner.present.lock().unwrap().ai_gen = None;
                st.ai_ratio = 0;
                st.ai_pairs.clear();
                {
                    let mut p = st.inner.present.lock().unwrap();
                    p.mfx = None;
                    p.mfx_failed = None;
                }
                st.inner.mfx_state.lock().unwrap().1.clear();
                let interp = st.inner.present.lock().unwrap().interp.clone();
                if let Some(i) = interp {
                    st.prewarm_metalfx(i.geometry.width, i.geometry.height);
                }
            }
            if new.upscaling == UpscalingMode::Ai && old.upscaling != UpscalingMode::Ai {
                st.inner.sr_over_budget.store(false, Ordering::Relaxed);
            }
            let interp = st.inner.present.lock().unwrap().interp.clone();
            if let Some(i) = interp {
                if i.mark_generated != new.mark_generated_frames {
                    st.rebuild_interpolator(i.geometry.width, i.geometry.height);
                }
            }
        });
    }

    pub fn provider(&self, kind: SourceKind) -> &dyn VideoInputProvider {
        self.inner.provider(kind)
    }

    pub fn active_source(&self) -> Option<SourceKind> {
        *self.inner.provider.lock().unwrap()
    }

    /// Starts a source. Blocks until it runs (call off the UI thread).
    pub fn start(&self, endpoint: &InputEndpoint) -> Result<(), ProviderError> {
        self.stop();
        let kind = endpoint.kind;
        self.inner.remote_play.set_controls_only(false);
        self.sync(move |st| {
            st.reset_pipeline();
            *st.inner.provider.lock().unwrap() = Some(kind);
        });
        self.inner.sr_over_budget.store(false, Ordering::Relaxed);
        if let Err(e) = self.inner.provider(kind).start(endpoint) {
            self.inner.note_error(e.0.clone());
            return Err(e);
        }
        if kind == SourceKind::CaptureCard {
            self.start_controls_link();
        }
        Ok(())
    }

    pub fn stop(&self) {
        self.inner.controls_cancel.lock().unwrap().store(true, Ordering::Relaxed);
        let kind = *self.inner.provider.lock().unwrap();
        if let Some(k) = kind {
            self.inner.provider(k).stop();
        }
        if self.inner.remote_play.controls_only() {
            self.inner.remote_play.stop();
            if let Some(t) = self.inner.controls_thread.lock().unwrap().take() {
                let _ = t.join();
            }
            self.inner.remote_play.set_controls_only(false);
        }
        self.sync(|st| {
            *st.inner.provider.lock().unwrap() = None;
            st.reset_pipeline();
        });
    }

    /// Capture card for picture and sound, Remote Play for input: opens a
    /// controls-only session to the first paired console, in the background
    /// so the capture picture shows at once.
    fn start_controls_link(&self) {
        let settings = self.settings();
        if !settings.remote_play.capture_controls || !pixel_input::remoteplay::backend_available() {
            return;
        }
        let Some(console) = keychain::all_consoles().into_iter().next() else { return };
        self.inner.remote_play.set_controls_only(true);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.inner.controls_cancel.lock().unwrap() = cancel.clone();
        let inner = self.inner.clone();
        let t = std::thread::spawn(move || {
            let endpoint = InputEndpoint {
                id: console.host_id.clone(),
                name: console.nickname.clone(),
                detail: String::new(),
                kind: SourceKind::RemotePlay,
            };
            match inner.remote_play.start(&endpoint) {
                Ok(()) if cancel.load(Ordering::Relaxed) => inner.remote_play.stop(), // stopped while connecting
                Ok(()) => {}
                Err(e) if !cancel.load(Ordering::Relaxed) => {
                    inner.note_error(format!("Controls link to {} failed: {}", console.nickname, e.0))
                }
                Err(_) => {}
            }
        });
        *self.inner.controls_thread.lock().unwrap() = Some(t);
    }

    pub fn metrics(&self) -> EngineMetrics {
        self.inner.metrics.lock().unwrap().clone()
    }

    pub fn set_on_metrics(&self, f: Option<Arc<dyn Fn(&EngineMetrics) + Send + Sync>>) {
        *self.inner.on_metrics.lock().unwrap() = f;
    }

    pub fn ai_upscaling_suspended(&self) -> bool {
        self.inner.sr_over_budget.load(Ordering::Relaxed)
    }

    /// Latency the audio path should match (A/V sync).
    pub fn presentation_latency(&self) -> f64 {
        self.inner.planner.lock().unwrap().stats().latency
    }

    pub fn source_diagnostics(&self) -> SourceDiagnostics {
        self.metrics().source
    }

    // ---- output (display thread)

    /// Newest kept picture (input preview).
    pub fn latest_input_texture(&self) -> Option<Retained<Texture>> {
        self.inner.kept.lock().unwrap().last().map(|k| k.slot.rgba.clone())
    }

    /// Plans one refresh. Returns the texture to show (None = keep the
    /// previous one) and encodes any synthesis into `cb`. Holds slot
    /// references until `cb` completes.
    pub fn render_output(&self, tick: f64, display_interval: f64, cb: &CommandBuffer) -> Option<Retained<Texture>> {
        let inner = &self.inner;
        let mut p = inner.present.lock().unwrap();
        let interp = p.interp.clone()?;
        // A missed refresh makes one interval twice as long; never let that
        // change the display rate (it would flip frame generation off).
        p.refresh_intervals.add(display_interval);
        let interval = p.refresh_intervals.percentile(0.1);
        p.display_hz = (1.0 / interval).round();
        // Plan and retain under the kept lock: a slot chosen here cannot be
        // claimed for a new picture until this command buffer completes.
        let (frames, decision, picked) = {
            let kept = inner.kept.lock().unwrap();
            let frames = kept.clone();
            let pf: Vec<PlannerFrame> = frames.iter().map(|k| PlannerFrame::new(k.id, k.time, k.motion_ready)).collect();
            let decision = inner.planner.lock().unwrap().plan(tick, interval, &pf, Some(host_now()));
            let picked: Vec<Arc<FrameSlot>> = match decision {
                PresentationDecision::Real { id } => frames.iter().filter(|k| k.id == id).map(|k| k.slot.clone()).collect(),
                PresentationDecision::Generated { a, b, .. } => {
                    frames.iter().filter(|k| k.id == a || k.id == b).map(|k| k.slot.clone()).collect()
                }
                _ => vec![],
            };
            inner.retain(&picked);
            (frames, decision, picked)
        };
        let i2 = inner.clone();
        on_completed(cb, move |_| i2.release(&picked));
        let settings = inner.settings.lock().unwrap().clone();
        match decision {
            PresentationDecision::Nothing | PresentationDecision::RepeatLast => None,
            PresentationDecision::Real { id } => {
                let f = frames.iter().find(|k| k.id == id)?;
                inner.presented.lock().unwrap().tick(tick);
                Some(f.slot.rgba.clone())
            }
            PresentationDecision::Generated { a, b, phase } => {
                let fa = frames.iter().find(|k| k.id == a)?;
                let fb = frames.iter().find(|k| k.id == b)?;
                p.output_index = (p.output_index + 1) % p.outputs.len().max(1);
                let out = p.outputs.get(p.output_index)?.clone();
                let ticked = |inner: &Inner| {
                    inner.presented.lock().unwrap().tick(tick);
                    inner.generated.lock().unwrap().tick(tick);
                };
                let shown = 'synth: {
                    if settings.generator == FrameGenerator::AppleAi {
                        if let Some(g) = p.ai_gen.clone() {
                            if g.encode_result(cb, a, phase, &out, settings.mark_generated_frames).unwrap_or(false) {
                                inner.ai_counters.lock().unwrap().0 += 1;
                                ticked(inner);
                                break 'synth Some(out.clone());
                            }
                        }
                    }
                    if settings.generator == FrameGenerator::MetalFx && (phase - 0.5).abs() < 0.05 {
                        let (w, h) = (interp.geometry.width, interp.geometry.height);
                        if Self::ensure_metalfx(inner, &mut p, w, h) {
                            let r = p.mfx.as_mut().unwrap().encode_midpoint(cb, &fa.slot, &fb.slot, fb.time - fa.time);
                            match r {
                                Ok((tex, true)) => {
                                    inner.mfx_state.lock().unwrap().0 += 1;
                                    let i3 = inner.clone();
                                    on_completed(cb, move |cb| {
                                        i3.synth_gpu.lock().unwrap().add((cb.GPUEndTime() - cb.GPUStartTime()) * 1000.0);
                                    });
                                    ticked(inner);
                                    break 'synth Some(tex);
                                }
                                Ok((_, false)) => {} // still building history: show optical flow this time
                                Err(e) => {
                                    inner.note_error(format!("MetalFX frame interpolation failed ({e}); using optical flow"));
                                    p.mfx_failed = Some((w, h));
                                    p.mfx = None;
                                    inner.mfx_state.lock().unwrap().1 = "MetalFX failed; using optical flow".into();
                                }
                            }
                        }
                    }
                    if let Err(e) = interp.encode_synthesis(cb, &fa.slot, &fb.slot, phase, &out) {
                        inner.note_error(format!("Synthesis: {e}"));
                        return Some(fa.slot.rgba.clone());
                    }
                    let i3 = inner.clone();
                    on_completed(cb, move |cb| {
                        i3.synth_gpu.lock().unwrap().add((cb.GPUEndTime() - cb.GPUStartTime()) * 1000.0);
                    });
                    ticked(inner);
                    Some(out.clone())
                };
                if settings.split_compare {
                    if let Some(t) = &shown {
                        if let Err(e) = pixel_gpu::readback::encode_split_compare(cb, &fa.slot.rgba, t, &out) {
                            inner.note_error(format!("Split compare: {e}"));
                            return shown;
                        }
                        return Some(out);
                    }
                }
                shown
            }
        }
    }

    /// MetalFX generator for the picture size (present lock held).
    fn ensure_metalfx(inner: &Inner, p: &mut Present, w: usize, h: usize) -> bool {
        if p.mfx.as_ref().is_some_and(|g| g.width == w && g.height == h) {
            return true;
        }
        if p.mfx_failed == Some((w, h)) {
            return false;
        }
        let t0 = Instant::now();
        match MetalFxFrameGenerator::new(&inner.ctx, w, h) {
            Ok(g) => {
                p.mfx = Some(g);
                inner.mfx_state.lock().unwrap().1.clear();
                eprintln!("[pixel] MetalFX frame interpolation {w}x{h} ready in {} ms", t0.elapsed().as_millis());
                true
            }
            Err(e) => {
                p.mfx_failed = Some((w, h));
                p.mfx = None;
                inner.mfx_state.lock().unwrap().1 = format!("MetalFX unavailable: {e}");
                inner.note_error(format!("MetalFX frame interpolation unavailable ({e}); using optical flow"));
                false
            }
        }
    }

    /// Draws `texture` into `target`, letterboxed.
    pub fn encode_blit(&self, cb: &CommandBuffer, texture: &Texture, target: &Texture) {
        let blit = self.inner.present.lock().unwrap().blit.clone();
        encode_letterbox_blit(cb, &blit, texture, target);
    }

    /// Output path (display thread): scales `texture` into `target`. When the
    /// display is notably larger than the picture and AI upscaling is on, the
    /// picture goes through 2x AI super resolution, pipelined `DEPTH`
    /// refreshes deep.
    pub fn encode_presentation(&self, cb: &CommandBuffer, texture: &Texture, target: &Texture) {
        let inner = &self.inner;
        let upscaling = inner.settings.lock().unwrap().upscaling;
        let over = inner.sr_over_budget.load(Ordering::Relaxed);
        // The model always doubles; below ~1.5x the 4K result is mostly thrown away.
        let wants_ai = upscaling == UpscalingMode::Ai
            && !over
            && target.width() as f64 >= texture.width() as f64 * 1.5
            && target.height() as f64 >= texture.height() as f64 * 1.5;
        let mut p = inner.present.lock().unwrap();
        let blit = p.blit.clone();
        if !wants_ai || !Self::ensure_sr(inner, &mut p, texture) {
            if p.sr_active {
                if let Some(up) = p.sr.as_mut() {
                    up.reset();
                }
            }
            p.sr_active = false;
            inner.sr_state.lock().unwrap().0 = if target.width() > texture.width() {
                if over { "Bilinear (AI too slow)".into() } else { "Bilinear".into() }
            } else {
                String::new()
            };
            drop(p);
            encode_letterbox_blit(cb, &blit, texture, target);
            return;
        }
        p.sr_active = true;
        let step = p.sr.as_mut().unwrap().encode(cb, texture);
        match step {
            Ok(step) => {
                let late = matches!(step, Step::Late(_));
                match step {
                    Step::Upscaled(t) | Step::Late(t) => encode_letterbox_blit(cb, &blit, &t, target),
                    Step::WarmingUp => encode_letterbox_blit(cb, &blit, texture, target),
                }
                // Keep up with the display or step back: if the model keeps missing
                // its deadline, pictures repeat (stutter). Bilinear for this session.
                p.sr_late.add(if late { 1.0 } else { 0.0 });
                if p.sr_late.sample_count() >= 300 && p.sr_late.mean() > 0.05 {
                    let share = p.sr_late.mean();
                    p.sr_late.reset();
                    inner.sr_over_budget.store(true, Ordering::Relaxed);
                    if let Some(up) = p.sr.as_mut() {
                        up.reset();
                    }
                    inner.note_error(format!("AI upscaling missed {:.0} % of refreshes on this Mac; switched to standard upscaling to avoid stutter (choose AI Super Resolution again in Settings to retry)", share * 100.0));
                }
                let up = p.sr.as_ref().unwrap();
                let model = up.model_ms.lock().unwrap().clone();
                let mut s = inner.sr_state.lock().unwrap();
                s.0 = format!("AI {}×{}", up.output_width, up.output_height);
                if !model.is_empty() {
                    s.1 = model;
                }
            }
            Err(e) => {
                inner.note_error(format!("AI upscaling failed ({e}); using bilinear"));
                p.sr_failed = Some((texture.width(), texture.height()));
                p.sr = None;
                p.sr_active = false;
                drop(p);
                encode_letterbox_blit(cb, &blit, texture, target);
            }
        }
    }

    fn ensure_sr(inner: &Inner, p: &mut Present, texture: &Texture) -> bool {
        let (w, h) = (texture.width(), texture.height());
        if p.sr.as_ref().is_some_and(|u| u.input_width == w && u.input_height == h) {
            return true;
        }
        if p.sr_failed == Some((w, h)) {
            return false;
        }
        match PipelinedUpscaler::new(inner.ctx.clone(), w, h, DEPTH) {
            Ok(up) => {
                eprintln!("[pixel] AI super resolution {w}x{h} -> {}x{}, {} deep", up.output_width, up.output_height, up.depth());
                p.sr = Some(up);
                p.sr_late.reset();
                true
            }
            Err(e) => {
                p.sr_failed = Some((w, h));
                p.sr = None;
                inner.note_error(format!("AI upscaling unavailable ({e}); using bilinear"));
                false
            }
        }
    }
}

fn run_engine(mut st: EngineState, rx: Receiver<Job>) {
    pixel_input::set_thread_qos(pixel_input::Qos::UserInteractive);
    let mut last = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(250).saturating_sub(last.elapsed())) {
            Ok(job) => job(&mut st),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if last.elapsed() >= Duration::from_millis(250) {
            last = Instant::now();
            st.publish_metrics();
        }
    }
}

#[allow(dead_code)]
fn _texture_trait(t: &Texture) -> usize {
    t.width()
}

#[allow(dead_code)]
fn _queue(q: &pixel_gpu::CommandQueue) {
    let _ = q.commandBuffer();
}

#[allow(dead_code)]
fn _cb(cb: &CommandBuffer) {
    cb.commit();
}
