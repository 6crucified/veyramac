// SPDX-License-Identifier: GPL-3.0-only
//! CAMetalLayer-backed view driven by a CADisplayLink on its own thread, so
//! output pacing never waits for UI/main-thread work.
//!
//! Just-in-time rendering: the display link fires right after a vsync, a
//! whole refresh before the picture it asks for is visible. Deciding that
//! early means every picture or motion field that becomes ready during that
//! refresh waits for the next one. The output view instead sleeps until
//! `render_budget` before the deadline, then plans and renders. The budget
//! adapts: it starts at a full refresh, learns how late presentation normally
//! lands, then shrinks slowly and backs off at once when a picture misses.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSView;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSRunLoop, NSRunLoopCommonModes};
use objc2_metal::{MTLCommandBuffer, MTLCommandQueue, MTLDrawable, MTLPixelFormat};
use objc2_quartz_core::{CADisplayLink, CAMetalDrawable, CAMetalLayer};
use pixel_core::RollingStats;
use pixel_input::clock::{host_now, host_ticks_from_seconds};

use crate::engine::Engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Output,
    Input,
}

/// Adapts how long before each vsync rendering starts (see the module docs).
pub struct FramePacer {
    st: Mutex<PacerState>,
    pub misses: AtomicU64,
    /// Renders skipped to drain a queued backlog.
    pub drained: AtomicU64,
}

struct PacerState {
    budget: f64,
    backlog_run: u32,
    drain_pending: bool,
    not_shown: u64,
    last_offset: f64,
    normal_offset: f64,
    render_times: RollingStats,
    offsets: RollingStats,
    calibrated: u32,
    dropped_run: u32,
    good: u32,
    hold_until: f64,
    current: f64,
    interval: f64,
}

impl Default for FramePacer {
    fn default() -> Self {
        Self {
            st: Mutex::new(PacerState {
                budget: 1.0 / 60.0,
                backlog_run: 0,
                drain_pending: false,
                not_shown: 0,
                last_offset: 0.0,
                normal_offset: 0.0,
                render_times: RollingStats::new(120),
                offsets: RollingStats::new(240),
                calibrated: 0,
                dropped_run: 0,
                good: 0,
                hold_until: 0.0,
                current: 1.0 / 60.0,
                interval: 1.0 / 60.0,
            }),
            misses: AtomicU64::new(0),
            drained: AtomicU64::new(0),
        }
    }
}

impl FramePacer {
    pub const MINIMUM: f64 = 0.003;

    pub fn budget_now(&self) -> f64 {
        self.st.lock().unwrap().budget
    }

    pub fn reset(&self) {
        let mut s = self.st.lock().unwrap();
        s.render_times.reset();
        s.offsets.reset();
        s.calibrated = 0;
        s.good = 0;
        s.hold_until = 0.0;
        s.dropped_run = 0;
        s.current = s.interval;
        s.budget = s.current;
    }

    pub fn budget(&self, i: f64) -> f64 {
        let mut s = self.st.lock().unwrap();
        if (i - s.interval).abs() > 0.0015 {
            // refresh rate changed: recalibrate
            s.interval = i;
            s.calibrated = 0;
            s.offsets.reset();
            s.good = 0;
            s.current = i;
        }
        s.current.min(i)
    }

    /// True once when pictures have kept landing a refresh or more late.
    pub fn take_drain_skip(&self) -> bool {
        let mut s = self.st.lock().unwrap();
        if !s.drain_pending {
            return false;
        }
        s.drain_pending = false;
        s.backlog_run = 0;
        self.drained.fetch_add(1, Ordering::Relaxed);
        true
    }

    pub fn rendered(&self, seconds: f64) {
        self.st.lock().unwrap().render_times.add(seconds);
    }

    pub fn presented(&self, presented: f64, target: f64, i: f64) {
        let mut s = self.st.lock().unwrap();
        let now = host_now();
        // Calibrate at full budget: where does a picture normally land?
        if s.calibrated < 90 {
            if presented > 0.0 {
                s.offsets.add(presented - target);
                s.calibrated += 1;
            }
            return;
        }
        let normal = if s.offsets.is_empty() { 0.0 } else { s.offsets.percentile(0.1) };
        s.normal_offset = normal;
        // Never shown: replaced in the same refresh (late) or the window is
        // hidden. A short run of drops is a miss, a long run a hidden window.
        if presented <= 0.0 {
            s.not_shown += 1;
            s.dropped_run += 1;
            return;
        }
        s.last_offset = presented - target;
        if presented - target > normal + i * 0.75 {
            s.backlog_run += 1;
        } else {
            s.backlog_run = 0;
        }
        if s.backlog_run >= 4 && !s.drain_pending {
            s.drain_pending = true;
        }
        let dropped = s.dropped_run > 0 && s.dropped_run < 10;
        s.dropped_run = 0;
        if dropped || presented - target > normal + i * 0.5 {
            self.misses.fetch_add(1, Ordering::Relaxed);
            s.current = (s.current + 0.002).min(i);
            s.hold_until = now + 10.0; // do not creep back to the edge for a while
            s.good = 0;
        } else {
            s.good += 1;
            let rt = if s.render_times.is_empty() { 0.004 } else { s.render_times.percentile(0.98) };
            let floor = Self::MINIMUM.max(rt + 0.0025);
            if s.good >= 30 && now > s.hold_until && s.current > floor {
                s.current = (s.current - 0.0005).max(floor);
                s.good = 0;
            }
            if s.current < floor {
                s.current = floor;
            }
        }
        s.budget = s.current;
    }

    pub fn trace(&self) -> String {
        let s = self.st.lock().unwrap();
        format!(
            "present: just-in-time budget {:.1} ms, missed refreshes {} (not shown {}), offset {:.1} ms (normal {:.1}), backlog drained {}",
            s.budget * 1000.0,
            self.misses.load(Ordering::Relaxed),
            s.not_shown,
            s.last_offset * 1000.0,
            s.normal_offset * 1000.0,
            self.drained.load(Ordering::Relaxed)
        )
    }

    /// Precise sleep on the render thread (timer slack would eat the budget).
    pub fn sleep_until(t: f64) {
        let now = host_now();
        if t <= now + 0.0002 {
            return;
        }
        unsafe extern "C" {
            fn mach_wait_until(deadline: u64) -> i32;
            fn mach_absolute_time() -> u64;
        }
        unsafe { mach_wait_until(mach_absolute_time() + host_ticks_from_seconds(t - now)) };
    }
}

/// Everything the render thread needs.
pub struct RenderCtx {
    engine: Weak<Engine>,
    layer: Retained<CAMetalLayer>,
    mode: ViewMode,
    pub pacer: Arc<FramePacer>,
    pub vsync: AtomicBool,
    /// Render as late as possible before each refresh (output view only).
    pub just_in_time: AtomicBool,
    tick_count: AtomicU64,
    traced: AtomicU64,
}

unsafe impl Send for RenderCtx {}
unsafe impl Sync for RenderCtx {}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PixelDisplayLinkTarget"]
    #[ivars = Arc<RenderCtx>]
    struct LinkTarget;

    unsafe impl NSObjectProtocol for LinkTarget {}

    impl LinkTarget {
        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            self.ivars().tick(link);
        }
    }
);

impl LinkTarget {
    fn new(ctx: Arc<RenderCtx>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ctx);
        unsafe { msg_send![super(this), init] }
    }
}

impl RenderCtx {
    fn tick(&self, link: &CADisplayLink) {
        let (duration, target, ts) = unsafe { (link.duration(), link.targetTimestamp(), link.timestamp()) };
        // The display's refresh period (targetTimestamp - timestamp stretches to
        // two refreshes when this tick fired late).
        let interval = (if duration > 0.0 { duration } else { target - ts }).max(1.0 / 240.0);
        let paced = self.mode == ViewMode::Output && self.just_in_time.load(Ordering::Relaxed) && self.vsync.load(Ordering::Relaxed);
        if paced {
            FramePacer::sleep_until(target - self.pacer.budget(interval));
            if self.traced.fetch_add(1, Ordering::Relaxed) % 300 == 299 {
                eprintln!("{}", self.pacer.trace());
            }
            // Drain a drawable backlog: every hitch leaves one more picture
            // queued, and rendering one per refresh never shrinks the queue.
            if self.pacer.take_drain_skip() {
                return;
            }
        }
        let started = host_now();
        let Some(engine) = self.engine.upgrade() else { return };
        let Some(cb) = engine.ctx.present_queue.commandBuffer() else { return };
        let texture = match self.mode {
            ViewMode::Output => engine.render_output(target, interval, &cb),
            ViewMode::Input => {
                // input preview at half the refresh rate is plenty
                if self.tick_count.fetch_add(1, Ordering::Relaxed) % 2 == 1 { engine.latest_input_texture() } else { None }
            }
        };
        let Some(tex) = texture else {
            cb.commit();
            return;
        };
        let Some(drawable) = (unsafe { self.layer.nextDrawable() }) else {
            cb.commit();
            return;
        };
        let target_tex = unsafe { drawable.texture() };
        match self.mode {
            ViewMode::Output => engine.encode_presentation(&cb, &tex, &target_tex), // may run AI upscaling
            ViewMode::Input => engine.encode_blit(&cb, &tex, &target_tex),
        }
        if paced {
            let p = self.pacer.clone();
            pixel_gpu::on_completed(&cb, move |_| p.rendered(host_now() - started));
            let p = self.pacer.clone();
            let block = RcBlock::new(move |d: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                p.presented(unsafe { d.as_ref().presentedTime() }, target, interval);
            });
            unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&block)) };
        }
        let d: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        cb.presentDrawable(d);
        cb.commit();
    }
}

/// A native view showing the engine's output (or input preview). Create and
/// position it on the main thread; it renders on its own thread.
pub struct PresentationView {
    pub view: Retained<NSView>,
    pub ctx: Arc<RenderCtx>,
    target: Retained<LinkTarget>,
    link: Mutex<Option<Retained<CADisplayLink>>>,
    stop: Arc<AtomicBool>,
}

unsafe impl Send for PresentationView {}
unsafe impl Sync for PresentationView {}

struct LinkBox(Retained<CADisplayLink>);
unsafe impl Send for LinkBox {}

impl PresentationView {
    pub fn new(mtm: MainThreadMarker, engine: &Arc<Engine>, mode: ViewMode) -> Self {
        let layer = CAMetalLayer::new();
        unsafe {
            layer.setDevice(Some(&engine.ctx.device));
            layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            layer.setFramebufferOnly(true);
            layer.setMaximumDrawableCount(3);
            layer.setAllowsNextDrawableTimeout(true);
            layer.setDisplaySyncEnabled(true);
            // eligible for direct scan-out in full screen (skips compositing)
            layer.setOpaque(true);
            let black = objc2_core_graphics::CGColor::new_generic_gray(0.0, 1.0);
            layer.setBackgroundColor(Some(&black));
        }
        let view = NSView::initWithFrame(NSView::alloc(mtm), CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(16.0, 16.0)));
        view.setWantsLayer(true);
        view.setLayer(Some(&layer));
        let ctx = Arc::new(RenderCtx {
            engine: Arc::downgrade(engine),
            layer,
            mode,
            pacer: Arc::new(FramePacer::default()),
            vsync: AtomicBool::new(true),
            just_in_time: AtomicBool::new(true),
            tick_count: AtomicU64::new(0),
            traced: AtomicU64::new(0),
        });
        let target = LinkTarget::new(ctx.clone());
        let me = Self { view, ctx, target, link: Mutex::new(None), stop: Arc::new(AtomicBool::new(false)) };
        me.start_link();
        me
    }

    fn start_link(&self) {
        self.ctx.pacer.reset();
        let link = unsafe { self.view.displayLinkWithTarget_selector(&self.target, sel!(tick:)) };
        *self.link.lock().unwrap() = Some(link.clone());
        let stop = self.stop.clone();
        let boxed = LinkBox(link);
        let name = if self.ctx.mode == ViewMode::Output { "pixel.present.output" } else { "pixel.present.input" };
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let boxed = boxed;
                pixel_input::set_thread_qos(pixel_input::Qos::UserInteractive);
                let rl = NSRunLoop::currentRunLoop();
                unsafe {
                    boxed.0.addToRunLoop_forMode(&rl, NSRunLoopCommonModes);
                    while !stop.load(Ordering::Relaxed) {
                        rl.runMode_beforeDate(NSDefaultRunLoopMode, &NSDate::dateWithTimeIntervalSinceNow(0.25));
                    }
                    boxed.0.invalidate();
                }
            })
            .ok();
    }

    /// Positions the view (points, in its superview's coordinates) and sizes
    /// the drawable for `scale` (backing scale factor). Main thread.
    pub fn set_frame(&self, x: f64, y: f64, w: f64, h: f64, scale: f64) {
        self.view.setFrame(CGRect::new(CGPoint::new(x, y), CGSize::new(w.max(1.0), h.max(1.0))));
        unsafe {
            self.ctx.layer.setContentsScale(scale);
            self.ctx.layer.setDrawableSize(CGSize::new((w * scale).max(1.0), (h * scale).max(1.0)));
        }
    }

    pub fn set_vsync(&self, on: bool) {
        self.ctx.vsync.store(on, Ordering::Relaxed);
        unsafe { self.ctx.layer.setDisplaySyncEnabled(on) };
    }

    pub fn set_just_in_time(&self, on: bool) {
        self.ctx.just_in_time.store(on, Ordering::Relaxed);
    }

    /// Seconds before the vsync at which rendering currently starts.
    pub fn render_budget(&self) -> f64 {
        self.ctx.pacer.budget_now()
    }
}

impl Drop for PresentationView {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.view.removeFromSuperview();
    }
}

#[allow(dead_code)]
fn _main_only(_: &dyn MainThreadOnly) {}
