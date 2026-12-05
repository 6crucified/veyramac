// SPDX-License-Identifier: GPL-3.0-only
//! Apple Neural Engine video processing via VideoToolbox's VTFrameProcessor
//! (macOS 26+):
//!   * `AiSuperResolution`: 2x ML super resolution (VTLowLatencySuperResolutionScaler).
//!     The low-latency scaler takes at most 960 px per side at 2x, so a picture
//!     is cut into overlapping tiles; each tile is upscaled and only its inner
//!     part is kept, which hides tile seams.
//!   * `AiFrameGenerator`: ML frame interpolation (VTLowLatencyFrameInterpolation)
//!     between two real pictures at fixed phases.
//!
//! Both exchange pictures with the Metal pipeline through NV12 IOSurfaces.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::AnyThread;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFMutableDictionary, CFNumber, CFRetained, CFType};
use objc2_core_media::CMTime;
use objc2_core_video::{    CVAttachmentMode, CVBuffer, CVPixelBufferPool, kCVImageBufferColorPrimariesKey,
    kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunctionKey,
    kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPoolMinimumBufferCountKey,
    kCVReturnSuccess,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_metal::{MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLPixelFormat, MTLTexture, MTLTextureUsage};
use objc2_video_toolbox::{
    VTFrameProcessor, VTFrameProcessorFrame, VTFrameProcessorParameters, VTLowLatencyFrameInterpolationConfiguration,
    VTLowLatencyFrameInterpolationParameters, VTLowLatencySuperResolutionScalerConfiguration,
    VTLowLatencySuperResolutionScalerParameters,
};

use crate::context::{CommandBuffer, EncoderExt, MetalContext, Pipeline, Texture};
use crate::interpolator::on_completed;
use crate::pixbuf::PixelBuffer;
use crate::GpuError;

fn ns_err(e: &NSError) -> GpuError {
    GpuError::Resource(e.localizedDescription().to_string())
}

// ---- NV12 bridge

/// NV12 <-> RGBA conversions on IOSurface-backed pixel buffers.
struct Nv12Bridge {
    ctx: Arc<MetalContext>,
    p_to_nv12: Retained<Pipeline>,
    p_to_rgb: Retained<Pipeline>,
    p_merge_luma: Retained<Pipeline>,
}

impl Nv12Bridge {
    fn new(ctx: Arc<MetalContext>) -> Result<Self, GpuError> {
        Ok(Self {
            p_to_nv12: ctx.pipeline("rgb_to_nv12")?,
            p_to_rgb: ctx.pipeline("nv12_to_rgb")?,
            p_merge_luma: ctx.pipeline("sr_merge_luma")?,
            ctx,
        })
    }

    fn keep_alive<T: 'static>(cb: &CommandBuffer, value: T) {
        let slot = Mutex::new(Some(value));
        on_completed(cb, move |_| drop(slot.lock().unwrap().take()));
    }

    /// Super-resolution merge: model luma from `pb` (region at `from`, `size`)
    /// over a bilinear upscale of `original`, written to `out` at `to`.
    fn encode_merge_luma(
        &self,
        cb: &CommandBuffer,
        pb: &PixelBuffer,
        from: (usize, usize),
        original: &Texture,
        out: &Texture,
        to: (usize, usize),
        size: (usize, usize),
    ) -> Result<(), GpuError> {
        let y = self.ctx.texture_from(pb, 0, MTLPixelFormat::R8Unorm, false).ok_or(GpuError::Resource("NV12 read view".into()))?;
        let enc = cb.computeCommandEncoder().ok_or(GpuError::Resource("encoder".into()))?;
        enc.setLabel(Some(&NSString::from_str("sr-merge")));
        let a: [i32; 4] = [from.0 as i32, from.1 as i32, to.0 as i32, to.1 as i32];
        let b: [i32; 4] = [size.0 as i32, size.1 as i32, 0, 0];
        enc.tex(&y.texture, 0);
        enc.tex(original, 1);
        enc.tex(out, 2);
        enc.bytes(&a, 0);
        enc.bytes(&b, 1);
        enc.dispatch_2d(&self.p_merge_luma, size.0, size.1);
        enc.endEncoding();
        Self::keep_alive(cb, (y, pb.clone()));
        Ok(())
    }

    /// Tags a buffer as BT.709 video so VideoToolbox reads the colours right.
    fn tag_709(pb: &PixelBuffer) {
        unsafe {
            let m = CVAttachmentMode::ShouldPropagate;
            CVBuffer::set_attachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref(), m);
            CVBuffer::set_attachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref(), m);
            CVBuffer::set_attachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(), m);
        }
    }

    /// Writes `src` (from `origin`, clamped to its edges) into `pb`.
    fn encode_to_nv12(&self, cb: &CommandBuffer, src: &Texture, origin: (usize, usize), pb: &PixelBuffer) -> Result<(), GpuError> {
        let (Some(y), Some(c)) = (
            self.ctx.texture_from(pb, 0, MTLPixelFormat::R8Unorm, true),
            self.ctx.texture_from(pb, 1, MTLPixelFormat::RG8Unorm, true),
        ) else {
            return Err(GpuError::Resource("NV12 write view".into()));
        };
        let enc = cb.computeCommandEncoder().ok_or(GpuError::Resource("encoder".into()))?;
        enc.setLabel(Some(&NSString::from_str("rgb->nv12")));
        let r: [i32; 4] = [origin.0 as i32, origin.1 as i32, src.width() as i32, src.height() as i32];
        enc.tex(src, 0);
        enc.tex(&y.texture, 1);
        enc.tex(&c.texture, 2);
        enc.bytes(&r, 0);
        enc.dispatch_2d(&self.p_to_nv12, c.texture.width(), c.texture.height());
        enc.endEncoding();
        Self::keep_alive(cb, (y, c, pb.clone()));
        Ok(())
    }

    /// Copies `size` pixels from `pb` at `from` into `out` at `to`.
    fn encode_to_rgb(&self, cb: &CommandBuffer, pb: &PixelBuffer, out: &Texture, marker: bool) -> Result<(), GpuError> {
        let (Some(y), Some(c)) = (
            self.ctx.texture_from(pb, 0, MTLPixelFormat::R8Unorm, false),
            self.ctx.texture_from(pb, 1, MTLPixelFormat::RG8Unorm, false),
        ) else {
            return Err(GpuError::Resource("NV12 read view".into()));
        };
        let enc = cb.computeCommandEncoder().ok_or(GpuError::Resource("encoder".into()))?;
        enc.setLabel(Some(&NSString::from_str("nv12->rgb")));
        let (w, h) = (pb.width(), pb.height());
        let a: [i32; 4] = [0, 0, 0, 0];
        let b: [i32; 4] = [w as i32, h as i32, marker as i32, 0];
        enc.tex(&y.texture, 0);
        enc.tex(&c.texture, 1);
        enc.tex(out, 2);
        enc.bytes(&a, 0);
        enc.bytes(&b, 1);
        enc.dispatch_2d(&self.p_to_rgb, w, h);
        enc.endEncoding();
        Self::keep_alive(cb, (y, c, pb.clone()));
        Ok(())
    }
}

/// Pool of NV12 buffers matching a VideoToolbox processor's attributes, made
/// Metal-compatible.
struct Pool(CFRetained<CVPixelBufferPool>);
unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

impl Pool {
    fn new(attributes: &NSDictionary<NSString, AnyObject>) -> Result<Self, GpuError> {
        // NSDictionary is toll-free bridged to CFDictionary.
        let cf: &CFDictionary = unsafe { &*(attributes as *const NSDictionary<NSString, AnyObject> as *const CFDictionary) };
        let m: CFRetained<CFMutableDictionary> =
            unsafe { CFMutableDictionary::new_copy(None, 0, Some(cf)) }.ok_or(GpuError::Resource("NV12 attrs".into()))?;
        let empty: CFRetained<CFDictionary<CFType, CFType>> = CFDictionary::from_slices(&[], &[]);
        let set = |k: &CFType, v: &CFType| unsafe {
            CFMutableDictionary::set_value(Some(&m), k as *const CFType as *const c_void, v as *const CFType as *const c_void)
        };
        set(unsafe { kCVPixelBufferMetalCompatibilityKey }.as_ref(), CFBoolean::new(true).as_ref());
        let io_key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
        if !unsafe { CFDictionary::contains_ptr_key(&m, io_key as *const _ as *const c_void) } {
            set(io_key.as_ref(), empty.as_ref());
        }
        let two = CFNumber::new_i64(2);
        let pool_attrs: CFRetained<CFDictionary<CFType, CFType>> =
            CFDictionary::from_slices(&[unsafe { kCVPixelBufferPoolMinimumBufferCountKey }.as_ref()], &[two.as_ref()]);
        let mut out: *mut CVPixelBufferPool = std::ptr::null_mut();
        let r = unsafe { CVPixelBufferPool::create(None, Some(pool_attrs.as_opaque()), Some(&m), NonNull::from(&mut out)) };
        if r != kCVReturnSuccess || out.is_null() {
            return Err(GpuError::Resource("NV12 pool".into()));
        }
        Ok(Self(unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) }))
    }

    fn buffer(&self) -> Result<PixelBuffer, GpuError> {
        let mut out = std::ptr::null_mut();
        let r = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &self.0, NonNull::from(&mut out)) };
        if r != kCVReturnSuccess || out.is_null() {
            return Err(GpuError::Resource("NV12 buffer".into()));
        }
        let pb = PixelBuffer(unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) });
        Nv12Bridge::tag_709(&pb);
        Ok(pb)
    }
}

fn vt_frame(pb: &PixelBuffer, t: i64) -> Result<Retained<VTFrameProcessorFrame>, GpuError> {
    let time = unsafe { CMTime::new(t, 600) };
    unsafe { VTFrameProcessorFrame::initWithBuffer_presentationTimeStamp(VTFrameProcessorFrame::alloc(), pb, time) }
        .ok_or(GpuError::Resource("VTFrameProcessorFrame".into()))
}

/// A VTFrameProcessor with a running session. Sessions are used from one
/// owner at a time; the processor itself is thread-safe for `process`.
struct Processor(Retained<VTFrameProcessor>);
unsafe impl Send for Processor {}
unsafe impl Sync for Processor {}

impl Drop for Processor {
    // The last reference can go away inside one of the processor's own
    // completion handlers (a pipelined upscaler dropped while a model run is
    // in flight); endSession waits on the processor's queue, which would
    // deadlock there, so end the session from another thread.
    fn drop(&mut self) {
        let p = SendProc(self.0.clone());
        std::thread::spawn(move || {
            let p = p;
            unsafe { p.0.endSession() };
        });
    }
}

struct SendProc(Retained<VTFrameProcessor>);
unsafe impl Send for SendProc {}

impl Processor {
    fn start(cfg: &ProtocolObject<dyn objc2_video_toolbox::VTFrameProcessorConfiguration>) -> Result<Self, GpuError> {
        let p = unsafe { VTFrameProcessor::new() };
        unsafe { p.startSessionWithConfiguration_error(cfg) }.map_err(|e| ns_err(&e))?;
        Ok(Self(p))
    }

    fn process(
        &self,
        params: &ProtocolObject<dyn VTFrameProcessorParameters>,
        done: impl Fn(Option<GpuError>) + 'static,
    ) {
        let block = RcBlock::new(move |_: NonNull<ProtocolObject<dyn VTFrameProcessorParameters>>, err: *mut NSError| {
            done(unsafe { err.as_ref() }.map(ns_err))
        });
        unsafe { self.0.processWithParameters_completionHandler(params, &block) };
    }
}

// ---- super resolution

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    /// Part of the picture this tile is responsible for (x, y, w, h).
    pub content: (usize, usize, usize, usize),
    /// Where the (larger) tile starts in the picture.
    pub origin: (usize, usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TilePlan {
    pub tile_w: usize,
    pub tile_h: usize,
    pub tiles: Vec<Tile>,
}

/// 2x ML super resolution of an RGBA picture, tiled to fit the low-latency
/// scaler's size limit. One picture at a time per instance.
pub struct AiSuperResolution {
    pub input_width: usize,
    pub input_height: usize,
    pub plan: TilePlan,
    bridge: Nv12Bridge,
    /// One session per tile. The low-latency scaler keeps state between calls;
    /// feeding one session different regions in turn made it ~4x slower.
    processors: Vec<Arc<Processor>>,
    /// Private copy of the picture being upscaled (the caller's texture may be
    /// reused while the Neural Engine works; the merge needs its colours).
    colour: Retained<Texture>,
    sources: Vec<PixelBuffer>,
    results: Vec<PixelBuffer>,
    counter: i64,
}

unsafe impl Send for AiSuperResolution {}
unsafe impl Sync for AiSuperResolution {}

impl AiSuperResolution {
    pub const SCALE: usize = 2;
    /// Context pixels around each tile's content (input space).
    pub const MARGIN: usize = 32;

    /// Whether this Mac has the scaler at all.
    pub fn is_supported() -> bool {
        unsafe { VTLowLatencySuperResolutionScalerConfiguration::isSupported() }
    }

    fn scaler_accepts(w: usize, h: usize) -> bool {
        let f = unsafe { VTLowLatencySuperResolutionScalerConfiguration::supportedScaleFactorsForFrameWidth_frameHeight(w as isize, h as isize) };
        f.iter().any(|n| n.floatValue() == Self::SCALE as f32)
    }

    /// Smallest grid of equal tiles (content + margin) the scaler accepts at 2x.
    pub fn plan(width: usize, height: usize, accepts: impl Fn(usize, usize) -> bool) -> Option<TilePlan> {
        let even = |v: usize| (v + 1) & !1;
        let m = Self::MARGIN;
        let mut best = None;
        'outer: for count in 1..=64 {
            for cols in (1..=count).filter(|c| count % c == 0) {
                let rows = count / cols;
                let (cw, ch) = (even(width.div_ceil(cols)), even(height.div_ceil(rows)));
                let (tw, th) = (even(cw + 2 * m).min(width & !1), even(ch + 2 * m).min(height & !1));
                if accepts(tw, th) {
                    best = Some((cols, rows, tw, th));
                    break 'outer;
                }
            }
        }
        let (cols, rows, tw, th) = best?;
        let (cw, ch) = (even(width.div_ceil(cols)), even(height.div_ceil(rows)));
        let mut tiles = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                let (x, y) = (c * cw, r * ch);
                if x >= width || y >= height {
                    continue;
                }
                let (w, h) = (cw.min(width - x), ch.min(height - y));
                let ox = x.saturating_sub(m).min(width - tw);
                let oy = y.saturating_sub(m).min(height - th);
                tiles.push(Tile { content: (x, y, w, h), origin: (ox, oy) });
            }
        }
        Some(TilePlan { tile_w: tw, tile_h: th, tiles })
    }

    pub fn output_width(&self) -> usize {
        self.input_width * Self::SCALE
    }
    pub fn output_height(&self) -> usize {
        self.input_height * Self::SCALE
    }

    pub fn new(ctx: Arc<MetalContext>, width: usize, height: usize) -> Result<Self, GpuError> {
        if !Self::is_supported() {
            return Err(GpuError::UnsupportedFormat("AI super resolution is not available on this Mac".into()));
        }
        let plan = Self::plan(width, height, Self::scaler_accepts)
            .ok_or_else(|| GpuError::UnsupportedFormat(format!("AI super resolution: no tile size fits {width}x{height}")))?;
        let cfg = unsafe {
            VTLowLatencySuperResolutionScalerConfiguration::initWithFrameWidth_frameHeight_scaleFactor(
                VTLowLatencySuperResolutionScalerConfiguration::alloc(),
                plan.tile_w as isize,
                plan.tile_h as isize,
                Self::SCALE as f32,
            )
        };
        let cfg_proto = ProtocolObject::from_ref(&*cfg);
        let processors = plan.tiles.iter().map(|_| Processor::start(cfg_proto).map(Arc::new)).collect::<Result<Vec<_>, _>>()?;
        let src_pool = Pool::new(&*unsafe { cfg.sourcePixelBufferAttributes() })?;
        let dst_pool = Pool::new(&*unsafe { cfg.destinationPixelBufferAttributes() })?;
        Ok(Self {
            input_width: width,
            input_height: height,
            colour: ctx.make_texture_usage(MTLPixelFormat::RGBA8Unorm, width, height, "sr.colour", MTLTextureUsage::ShaderRead)?,
            sources: plan.tiles.iter().map(|_| src_pool.buffer()).collect::<Result<_, _>>()?,
            results: plan.tiles.iter().map(|_| dst_pool.buffer()).collect::<Result<_, _>>()?,
            bridge: Nv12Bridge::new(ctx)?,
            processors,
            plan,
            counter: 0,
        })
    }

    /// Step 1 (GPU): copy `source` (rgba8, input size) and cut it into tiles.
    /// `source` is free for reuse once `cb` completes.
    pub fn encode_split(&self, cb: &CommandBuffer, source: &Texture) -> Result<(), GpuError> {
        if source.width() != self.input_width || source.height() != self.input_height {
            return Err(GpuError::UnsupportedFormat(format!("super resolution input {}x{}", source.width(), source.height())));
        }
        let blit = cb.blitCommandEncoder().ok_or(GpuError::Resource("blit".into()))?;
        unsafe { blit.copyFromTexture_toTexture(source, &self.colour) };
        blit.endEncoding();
        for (i, t) in self.plan.tiles.iter().enumerate() {
            self.bridge.encode_to_nv12(cb, &self.colour, t.origin, &self.sources[i])?;
        }
        Ok(())
    }

    /// Step 2 (Neural Engine), non-blocking: upscale every tile and call
    /// `completion` (on a VideoToolbox queue) with the elapsed seconds once all
    /// are done. The split must have completed on the GPU; do not start another
    /// split or model run until `completion` has been called.
    pub fn start_model(&mut self, completion: impl FnOnce(Result<f64, GpuError>) + Send + 'static) {
        let t0 = Instant::now();
        self.counter += 1;
        let n = self.plan.tiles.len();
        let remaining = Arc::new(AtomicUsize::new(n));
        let failure: Arc<Mutex<Option<GpuError>>> = Arc::new(Mutex::new(None));
        let completion = Arc::new(Mutex::new(Some(completion)));
        let finish = {
            let (failure, completion) = (failure.clone(), completion.clone());
            move || {
                if let Some(c) = completion.lock().unwrap().take() {
                    match failure.lock().unwrap().take() {
                        Some(e) => c(Err(e)),
                        None => c(Ok(t0.elapsed().as_secs_f64())),
                    }
                }
            }
        };
        for i in 0..n {
            let params = match (vt_frame(&self.sources[i], self.counter), vt_frame(&self.results[i], self.counter)) {
                (Ok(s), Ok(d)) => unsafe {
                    VTLowLatencySuperResolutionScalerParameters::initWithSourceFrame_destinationFrame(
                        VTLowLatencySuperResolutionScalerParameters::alloc(),
                        &s,
                        &d,
                    )
                },
                (Err(e), _) | (_, Err(e)) => {
                    *failure.lock().unwrap() = Some(e);
                    if remaining.fetch_sub(n - i, Ordering::AcqRel) == n - i {
                        finish();
                    }
                    return;
                }
            };
            let (remaining, failure, finish) = (remaining.clone(), failure.clone(), finish.clone());
            self.processors[i].process(ProtocolObject::from_ref(&*params), move |err| {
                if let Some(e) = err {
                    *failure.lock().unwrap() = Some(e);
                }
                if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                    finish();
                }
            });
        }
    }

    /// Step 2, blocking. Returns elapsed seconds.
    pub fn run_model(&mut self) -> Result<f64, GpuError> {
        let pair = Arc::new((Mutex::new(None), Condvar::new()));
        let p2 = pair.clone();
        self.start_model(move |r| {
            *p2.0.lock().unwrap() = Some(r);
            p2.1.notify_all();
        });
        let mut g = pair.0.lock().unwrap();
        while g.is_none() {
            g = pair.1.wait(g).unwrap();
        }
        g.take().unwrap()
    }

    /// Step 3 (GPU): stitch the tiles' inner parts into `output` (output size,
    /// rgba8). Colours come from the split picture (bilinear), detail from the
    /// model's luma.
    pub fn encode_merge(&self, cb: &CommandBuffer, output: &Texture) -> Result<(), GpuError> {
        let s = Self::SCALE;
        for (i, t) in self.plan.tiles.iter().enumerate() {
            let (cx, cy, cw, ch) = t.content;
            self.bridge.encode_merge_luma(
                cb,
                &self.results[i],
                ((cx - t.origin.0) * s, (cy - t.origin.1) * s),
                &self.colour,
                output,
                (cx * s, cy * s),
                (cw * s, ch * s),
            )?;
        }
        Ok(())
    }

    pub fn make_output_texture(&self, ctx: &MetalContext, label: &str) -> Result<Retained<Texture>, GpuError> {
        ctx.make_texture(MTLPixelFormat::RGBA8Unorm, self.output_width(), self.output_height(), label)
    }

    /// Tests and offline use: split, run, merge; blocks.
    pub fn upscale_sync(&mut self, ctx: &MetalContext, source: &Texture, output: &Texture) -> Result<(), GpuError> {
        let cb1 = ctx.present_queue.commandBuffer().ok_or(GpuError::Resource("cb".into()))?;
        self.encode_split(&cb1, source)?;
        cb1.commit();
        cb1.waitUntilCompleted();
        self.run_model()?;
        let cb2 = ctx.present_queue.commandBuffer().ok_or(GpuError::Resource("cb".into()))?;
        self.encode_merge(&cb2, output)?;
        cb2.commit();
        cb2.waitUntilCompleted();
        match cb2.error() {
            Some(e) => Err(ns_err(&e)),
            None => Ok(()),
        }
    }
}

// ---- frame generation

struct GenState {
    /// Newest last.
    pictures: Vec<(u64, PixelBuffer)>,
    results: Vec<(u64, Vec<(f64, PixelBuffer)>)>,
}

/// Apple's ML frame interpolation between consecutive kept pictures.
/// Pictures are registered by id (converted to NV12 once); `generate` makes
/// the in-between pictures for a pair at the configured phases.
pub struct AiFrameGenerator {
    pub width: usize,
    pub height: usize,
    /// Interpolation phases, e.g. [0.5] for 30 -> 60, [0.25, 0.5, 0.75] for 30 -> 120.
    pub phases: Vec<f64>,
    bridge: Nv12Bridge,
    processor: Arc<Processor>,
    src_pool: Pool,
    dst_pool: Pool,
    state: Arc<Mutex<GenState>>,
}

unsafe impl Send for AiFrameGenerator {}
unsafe impl Sync for AiFrameGenerator {}

impl AiFrameGenerator {
    pub fn is_supported() -> bool {
        unsafe { VTLowLatencyFrameInterpolationConfiguration::isSupported() }
    }

    /// Phases for an integer output/content ratio (2 -> [0.5], 4 -> [0.25, 0.5, 0.75]).
    pub fn phases_for(ratio: usize) -> Vec<f64> {
        let n = ratio.clamp(2, 4);
        (1..n).map(|k| k as f64 / n as f64).collect()
    }

    pub fn new(ctx: Arc<MetalContext>, width: usize, height: usize, phases: Vec<f64>) -> Result<Self, GpuError> {
        if !Self::is_supported() {
            return Err(GpuError::UnsupportedFormat("Apple AI frame generation is not available on this Mac".into()));
        }
        let unsupported = || GpuError::UnsupportedFormat(format!("Apple AI frame generation does not support {width}x{height}"));
        if phases.is_empty() {
            return Err(unsupported());
        }
        let cfg = unsafe {
            VTLowLatencyFrameInterpolationConfiguration::initWithFrameWidth_frameHeight_numberOfInterpolatedFrames(
                VTLowLatencyFrameInterpolationConfiguration::alloc(),
                width as isize,
                height as isize,
                phases.len() as isize,
            )
        }
        .ok_or_else(unsupported)?;
        let processor = Arc::new(Processor::start(ProtocolObject::from_ref(&*cfg))?);
        Ok(Self {
            width,
            height,
            phases,
            bridge: Nv12Bridge::new(ctx)?,
            processor,
            src_pool: Pool::new(&*unsafe { cfg.sourcePixelBufferAttributes() })?,
            dst_pool: Pool::new(&*unsafe { cfg.destinationPixelBufferAttributes() })?,
            state: Arc::new(Mutex::new(GenState { pictures: Vec::new(), results: Vec::new() })),
        })
    }

    /// Converts a kept picture for the model; usable by `generate` once `cb` completes.
    pub fn encode_register(&self, cb: &CommandBuffer, picture: &Texture, id: u64) -> Result<(), GpuError> {
        let pb = self.src_pool.buffer()?;
        self.bridge.encode_to_nv12(cb, picture, (0, 0), &pb)?;
        let mut s = self.state.lock().unwrap();
        s.pictures.push((id, pb));
        if s.pictures.len() > 3 {
            let extra = s.pictures.len() - 3;
            s.pictures.drain(..extra);
        }
        Ok(())
    }

    pub fn has_picture(&self, id: u64) -> bool {
        self.state.lock().unwrap().pictures.iter().any(|p| p.0 == id)
    }

    /// Interpolates between registered pictures `a` and `b` (both converted).
    /// `completion` runs on a VideoToolbox queue with the elapsed seconds.
    pub fn generate(&self, a: u64, b: u64, completion: impl FnOnce(Result<f64, GpuError>) + Send + 'static) {
        let (pa, pb) = {
            let s = self.state.lock().unwrap();
            let find = |id| s.pictures.iter().find(|p| p.0 == id).map(|p| p.1.clone());
            (find(a), find(b))
        };
        let (Some(pa), Some(pb)) = (pa, pb) else {
            return completion(Err(GpuError::Resource("picture not registered".into())));
        };
        let run = || -> Result<(Vec<PixelBuffer>, Retained<VTLowLatencyFrameInterpolationParameters>), GpuError> {
            let outs = self.phases.iter().map(|_| self.dst_pool.buffer()).collect::<Result<Vec<_>, _>>()?;
            let base = a as i64 * 600;
            let dst = self
                .phases
                .iter()
                .zip(&outs)
                .map(|(ph, pb)| vt_frame(pb, base + (ph * 600.0) as i64))
                .collect::<Result<Vec<_>, _>>()?;
            let phases: Vec<Retained<NSNumber>> = self.phases.iter().map(|p| NSNumber::new_f32(*p as f32)).collect();
            let params = unsafe {
                VTLowLatencyFrameInterpolationParameters::initWithSourceFrame_previousFrame_interpolationPhase_destinationFrames(
                    VTLowLatencyFrameInterpolationParameters::alloc(),
                    &*vt_frame(&pb, base + 600)?,
                    &*vt_frame(&pa, base)?,
                    &NSArray::from_retained_slice(&phases),
                    &NSArray::from_retained_slice(&dst),
                )
            }
            .ok_or(GpuError::Resource("interpolation parameters".into()))?;
            Ok((outs, params))
        };
        let (outs, params) = match run() {
            Ok(v) => v,
            Err(e) => return completion(Err(e)),
        };
        let t0 = Instant::now();
        let state = self.state.clone();
        let phases = self.phases.clone();
        let completion = Mutex::new(Some(completion));
        let outs = Mutex::new(Some(outs));
        self.processor.process(ProtocolObject::from_ref(&*params), move |err| {
            let Some(c) = completion.lock().unwrap().take() else { return };
            if let Some(e) = err {
                return c(Err(e));
            }
            let frames: Vec<(f64, PixelBuffer)> = phases.iter().copied().zip(outs.lock().unwrap().take().unwrap()).collect();
            {
                let mut s = state.lock().unwrap();
                s.results.push((a, frames));
                if s.results.len() > 6 {
                    let extra = s.results.len() - 6;
                    s.results.drain(..extra);
                }
            }
            c(Ok(t0.elapsed().as_secs_f64()))
        });
    }

    pub fn has_result(&self, pair_start: u64) -> bool {
        self.state.lock().unwrap().results.iter().any(|r| r.0 == pair_start)
    }

    /// Writes the generated picture nearest to `phase` for the pair starting at
    /// `a` into `output` (rgba8). False if the pair has no result.
    pub fn encode_result(&self, cb: &CommandBuffer, pair_start: u64, phase: f64, output: &Texture, marker: bool) -> Result<bool, GpuError> {
        let best = {
            let s = self.state.lock().unwrap();
            s.results.iter().rev().find(|r| r.0 == pair_start).and_then(|r| {
                r.1.iter().min_by(|x, y| (x.0 - phase).abs().total_cmp(&(y.0 - phase).abs())).map(|f| f.1.clone())
            })
        };
        let Some(pb) = best else { return Ok(false) };
        self.bridge.encode_to_rgb(cb, &pb, output, marker)?;
        Ok(true)
    }
}
