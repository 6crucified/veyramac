// SPDX-License-Identifier: GPL-3.0-only
//! GPU frame interpolation: ingest -> pyramid -> bidirectional DIS motion ->
//! occlusion-aware synthesis at an arbitrary phase t in (0, 1).

use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBarrierScope, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLComputeCommandEncoder,
    MTLDispatchType, MTLPixelFormat, MTLResourceOptions, MTLTexture, MTLTextureUsage,
};
use objc2_foundation::NSString;
use pixel_core::{PictureDifference, fourcc};

use crate::context::{Buffer, CommandBuffer, EncoderExt, MetalContext, Pipeline, Texture};
use crate::pixbuf::PixelBuffer;
use crate::GpuError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum QualityMode {
    Performance,
    #[default]
    Balanced,
    Quality,
}

impl QualityMode {
    pub const ALL: [QualityMode; 3] = [QualityMode::Performance, QualityMode::Balanced, QualityMode::Quality];

    pub fn label(self) -> &'static str {
        match self {
            QualityMode::Performance => "Performance",
            QualityMode::Balanced => "Balanced",
            QualityMode::Quality => "Quality",
        }
    }
    /// Pyramid level holding the final motion field (level 0 = half resolution).
    pub fn fine_level(self) -> usize {
        if self == QualityMode::Performance { 1 } else { 0 }
    }
    pub fn iterations(self) -> u32 {
        match self {
            QualityMode::Performance => 6,
            QualityMode::Balanced => 8,
            QualityMode::Quality => 12,
        }
    }
    pub fn stride(self) -> usize {
        if self == QualityMode::Quality { 3 } else { 4 }
    }
    pub fn median(self) -> bool {
        self != QualityMode::Performance
    }
}

/// Quality summary of one motion field, read back after the GPU finishes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionStats {
    /// Fraction of pixels failing the forward-backward check.
    pub inconsistent_fraction: f64,
    /// Mean |B(x + f) - A(x)| in 0...1 luma.
    pub mean_warp_error: f64,
    pub gpu_seconds: f64,
}

impl MotionStats {
    /// Scene cut / failed estimate: interpolating would produce a cross-fade, not motion.
    /// Keyed on photometric failure: flat regions make the forward-backward check
    /// fail for most pixels while the warp still matches.
    pub fn is_discontinuity(&self) -> bool {
        self.mean_warp_error > 0.08 || (self.inconsistent_fraction > 0.6 && self.mean_warp_error > 0.03)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SlotMeta {
    pub frame_id: u64,
    pub motion_to: Option<u64>,
    pub motion_stats: Option<MotionStats>,
}

/// One picture in GPU memory with everything derived from it.
pub struct FrameSlot {
    pub index: usize,
    /// Full resolution, rgba8.
    pub rgba: Retained<Texture>,
    /// r16F luma, level 0 = half resolution.
    pub pyramid: Vec<Retained<Texture>>,
    /// This -> next kept picture (rgba32F: xy, consistency, photometric).
    pub motion_fwd: Retained<Texture>,
    /// Next -> this.
    pub motion_bwd: Retained<Texture>,
    /// Per-slot readback buffers (never shared between in-flight passes).
    diff_buffer: Retained<Buffer>,
    stats_buffer: Retained<Buffer>,
    meta: Mutex<SlotMeta>,
}

unsafe impl Send for FrameSlot {}
unsafe impl Sync for FrameSlot {}

fn words(b: &Buffer) -> *mut u32 {
    b.contents().as_ptr() as *mut u32
}

impl FrameSlot {
    pub fn meta(&self) -> SlotMeta {
        *self.meta.lock().unwrap()
    }
    pub fn frame_id(&self) -> u64 {
        self.meta().frame_id
    }
    pub fn motion_stats(&self) -> Option<MotionStats> {
        self.meta().motion_stats
    }

    /// Picture difference written by `encode_difference(a: self, ..)`; valid after completion.
    pub fn difference(&self) -> PictureDifference {
        let p = words(&self.diff_buffer);
        let (s0, s1, s2) = unsafe { (*p, *p.add(1), *p.add(2)) };
        let n = (s2 as f64).max(1.0);
        PictureDifference { mean_abs_diff: s0 as f64 / 4096.0 / n, changed_fraction: s1 as f64 / n }
    }
}

#[derive(Clone, Debug)]
pub struct InterpolatorGeometry {
    pub width: usize,
    pub height: usize,
    pub quality: QualityMode,
    pub level_sizes: Vec<(usize, usize)>,
}

impl PartialEq for InterpolatorGeometry {
    fn eq(&self, o: &Self) -> bool {
        self.width == o.width && self.height == o.height && self.quality == o.quality
    }
}

impl InterpolatorGeometry {
    pub fn new(width: usize, height: usize, quality: QualityMode) -> Self {
        let mut sizes = Vec::new();
        let (mut w, mut h) = (width.div_ceil(2), height.div_ceil(2));
        while sizes.len() < 7 && w >= 16 && h >= 16 {
            sizes.push((w, h));
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        Self { width, height, quality, level_sizes: sizes }
    }
    pub fn flow_level(&self) -> usize {
        self.quality.fine_level()
    }
    pub fn flow_size(&self) -> (usize, usize) {
        self.level_sizes[self.flow_level()]
    }
    /// Coarsest level used by the motion search (width >= 48 px).
    pub fn coarsest_level(&self) -> usize {
        self.level_sizes.iter().rposition(|s| s.0 >= 48 && s.1 >= 24).unwrap_or(0)
    }
}

/// Adds a completion handler to `cb`.
pub fn on_completed(cb: &CommandBuffer, f: impl Fn(&CommandBuffer) + 'static) {
    let block = RcBlock::new(move |cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| f(unsafe { cb.as_ref() }));
    unsafe { cb.addCompletedHandler(RcBlock::as_ptr(&block)) };
}

/// Concurrent compute encoder: dispatches without a `barrier` between them may
/// overlap on the GPU. Motion and synthesis work on two independent sides
/// (A→B and B→A), so each stage dispatches both sides, then one barrier.
fn concurrent_encoder(cb: &CommandBuffer) -> Result<Retained<ProtocolObject<dyn MTLComputeCommandEncoder>>, GpuError> {
    cb.computeCommandEncoderWithDispatchType(MTLDispatchType::Concurrent).ok_or(GpuError::Resource("encoder".into()))
}

/// Everything dispatched so far finishes (and its writes are visible) before
/// anything dispatched after.
fn barrier(enc: &ProtocolObject<dyn MTLComputeCommandEncoder>) {
    enc.memoryBarrierWithScope(MTLBarrierScope::Textures | MTLBarrierScope::Buffers);
}

fn label(enc: &ProtocolObject<dyn objc2_metal::MTLComputeCommandEncoder>, s: &str) {
    enc.setLabel(Some(&NSString::from_str(s)));
}

fn commit_wait(cb: &CommandBuffer) -> Result<(), GpuError> {
    cb.commit();
    cb.waitUntilCompleted();
    match cb.error() {
        Some(e) => Err(GpuError::CommandBuffer(e.localizedDescription().to_string())),
        None => Ok(()),
    }
}

pub struct FrameInterpolator {
    pub ctx: Arc<MetalContext>,
    pub geometry: InterpolatorGeometry,
    pub slots: Vec<Arc<FrameSlot>>,
    /// Paint a magenta border on generated pictures (diagnostics).
    pub mark_generated: bool,
    motion: MotionEstimator,
    synth: Synthesizer,
    p_ingest_nv12: Retained<Pipeline>,
    p_ingest_bgra: Retained<Pipeline>,
    p_downsample: Retained<Pipeline>,
    p_diff: Retained<Pipeline>,
}

unsafe impl Send for FrameInterpolator {}
unsafe impl Sync for FrameInterpolator {}

impl FrameInterpolator {
    pub fn new(ctx: Arc<MetalContext>, width: usize, height: usize, quality: QualityMode, slot_count: usize) -> Result<Self, GpuError> {
        if width < 64 || height < 64 {
            return Err(GpuError::UnsupportedFormat(format!("frame too small: {width}x{height}")));
        }
        let geo = InterpolatorGeometry::new(width, height, quality);
        let (fw, fh) = geo.flow_size();
        let mut slots = Vec::with_capacity(slot_count);
        for i in 0..slot_count {
            let rgba = ctx.make_texture(MTLPixelFormat::RGBA8Unorm, width, height, &format!("slot{i}.rgba"))?;
            let pyramid = geo
                .level_sizes
                .iter()
                .enumerate()
                .map(|(l, s)| ctx.make_texture(MTLPixelFormat::R16Float, s.0, s.1, &format!("slot{i}.pyr{l}")))
                .collect::<Result<Vec<_>, _>>()?;
            slots.push(Arc::new(FrameSlot {
                index: i,
                rgba,
                pyramid,
                motion_fwd: ctx.make_texture(MTLPixelFormat::RGBA32Float, fw, fh, &format!("slot{i}.fwd"))?,
                motion_bwd: ctx.make_texture(MTLPixelFormat::RGBA32Float, fw, fh, &format!("slot{i}.bwd"))?,
                diff_buffer: ctx.make_buffer(16, MTLResourceOptions::StorageModeShared, "diff")?,
                stats_buffer: ctx.make_buffer(16, MTLResourceOptions::StorageModeShared, "stats")?,
                meta: Mutex::new(SlotMeta::default()),
            }));
        }
        Ok(Self {
            motion: MotionEstimator::new(&ctx, &geo)?,
            synth: Synthesizer::new(&ctx, &geo)?,
            p_ingest_nv12: ctx.pipeline("ingest_nv12")?,
            p_ingest_bgra: ctx.pipeline("ingest_bgra")?,
            p_downsample: ctx.pipeline("downsample")?,
            p_diff: ctx.pipeline("picture_diff")?,
            geometry: geo,
            slots,
            mark_generated: false,
            ctx,
        })
    }

    // ---- ingest

    /// Converts a source picture into `slot` (RGBA + luma pyramid). The source
    /// buffer is retained only until the command buffer completes.
    pub fn encode_ingest(&self, cb: &CommandBuffer, pb: &PixelBuffer, slot: &FrameSlot, frame_id: u64) -> Result<(), GpuError> {
        let (w, h) = (pb.width(), pb.height());
        if w != self.geometry.width || h != self.geometry.height {
            return Err(GpuError::UnsupportedFormat(format!(
                "frame {w}x{h} does not match pipeline {}x{}",
                self.geometry.width, self.geometry.height
            )));
        }
        let fmt = pb.format();
        let (hw, hh) = self.geometry.level_sizes[0];
        let mut params: [u32; 8] = [w as u32, h as u32, hw as u32, hh as u32, 0, 0, 0, 0];
        let enc = cb.computeCommandEncoder().ok_or(GpuError::Resource("encoder".into()))?;
        label(&enc, "ingest");
        let keep;
        match fmt {
            fourcc::NV12_VIDEO | fourcc::NV12_FULL => {
                let (Some(y), Some(c)) = (
                    self.ctx.texture_from(pb, 0, MTLPixelFormat::R8Unorm, false),
                    self.ctx.texture_from(pb, 1, MTLPixelFormat::RG8Unorm, false),
                ) else {
                    enc.endEncoding();
                    return Err(GpuError::UnsupportedFormat("NV12 not IOSurface backed".into()));
                };
                params[4] = if fmt == fourcc::NV12_VIDEO { 1 } else { 2 };
                enc.tex(&y.texture, 0);
                enc.tex(&c.texture, 1);
                enc.tex(&slot.rgba, 2);
                enc.tex(&slot.pyramid[0], 3);
                enc.bytes(&params, 0);
                enc.dispatch_2d(&self.p_ingest_nv12, hw, hh);
                keep = vec![y, c];
            }
            fourcc::BGRA => {
                let Some(t) = self.ctx.texture_from(pb, 0, MTLPixelFormat::BGRA8Unorm, false) else {
                    enc.endEncoding();
                    return Err(GpuError::UnsupportedFormat("BGRA not IOSurface backed".into()));
                };
                enc.tex(&t.texture, 0);
                enc.tex(&slot.rgba, 2);
                enc.tex(&slot.pyramid[0], 3);
                enc.bytes(&params, 0);
                enc.dispatch_2d(&self.p_ingest_bgra, hw, hh);
                keep = vec![t];
            }
            _ => {
                enc.endEncoding();
                return Err(GpuError::UnsupportedFormat(format!("0x{fmt:08x}")));
            }
        }
        for l in 1..slot.pyramid.len() {
            enc.tex(&slot.pyramid[l - 1], 0);
            enc.tex(&slot.pyramid[l], 1);
            enc.dispatch_2d(&self.p_downsample, slot.pyramid[l].width(), slot.pyramid[l].height());
        }
        enc.endEncoding();
        *slot.meta.lock().unwrap() = SlotMeta { frame_id, motion_to: None, motion_stats: None };
        let keep = Mutex::new(Some((keep, pb.clone())));
        on_completed(cb, move |_| drop(keep.lock().unwrap().take()));
        Ok(())
    }

    // ---- repeated-picture test

    /// Compares picture `a` with the reference `b` on a coarse pyramid level.
    /// The result lands in `a.difference()` once the command buffer completes.
    pub fn encode_difference(&self, cb: &CommandBuffer, a: &FrameSlot, b: &FrameSlot) {
        let level = 2.min(a.pyramid.len() - 1);
        let p = words(&a.diff_buffer);
        unsafe {
            *p = 0;
            *p.add(1) = 0;
            *p.add(2) = 0;
        }
        let Some(enc) = cb.computeCommandEncoder() else { return };
        label(&enc, "picture-diff");
        let noise: f32 = 2.5 / 255.0;
        enc.tex(&a.pyramid[level], 0);
        enc.tex(&b.pyramid[level], 1);
        enc.buf(&a.diff_buffer, 0);
        enc.bytes(&noise, 1);
        enc.dispatch_2d(&self.p_diff, a.pyramid[level].width(), a.pyramid[level].height());
        enc.endEncoding();
    }

    // ---- motion + synthesis

    /// Estimates motion a -> b (both directions) into `a`'s motion textures.
    /// `previous` (the slot before `a`, whose motion points at `a`) seeds the
    /// search with a temporal predictor.
    pub fn encode_motion(&self, cb: &CommandBuffer, a: &Arc<FrameSlot>, b: &FrameSlot, previous: Option<&FrameSlot>) -> Result<(), GpuError> {
        let a_id = a.frame_id();
        let temporal = previous.filter(|p| p.meta().motion_to == Some(a_id)).map(|p| &*p.motion_fwd);
        self.motion.encode(cb, a, b, temporal)?;
        let b_id = b.frame_id();
        {
            let mut m = a.meta.lock().unwrap();
            m.motion_to = Some(b_id);
            m.motion_stats = None;
        }
        let start = Instant::now();
        let slot = a.clone();
        on_completed(cb, move |cb| {
            let (s, e) = (cb.GPUStartTime(), cb.GPUEndTime());
            let gpu = if e > s { e - s } else { start.elapsed().as_secs_f64() };
            let mut st = MotionEstimator::read_stats(&slot.stats_buffer);
            st.gpu_seconds = gpu;
            slot.meta.lock().unwrap().motion_stats = Some(st);
        });
        Ok(())
    }

    /// Generates the picture at phase t between a and b into `output`
    /// (rgba8, full resolution). Requires `encode_motion(a, b)` first.
    pub fn encode_synthesis(&self, cb: &CommandBuffer, a: &FrameSlot, b: &FrameSlot, phase: f64, output: &Texture) -> Result<(), GpuError> {
        self.synth.encode(cb, a, b, phase as f32, output, self.mark_generated)
    }

    pub fn make_output_texture(&self, label: &str) -> Result<Retained<Texture>, GpuError> {
        self.ctx.make_texture_usage(
            MTLPixelFormat::RGBA8Unorm,
            self.geometry.width,
            self.geometry.height,
            label,
            MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite | MTLTextureUsage::RenderTarget,
        )
    }

    // ---- synchronous helpers (tests, benchmark, offline processing)

    pub fn ingest_sync(&self, pb: &PixelBuffer, slot: usize, frame_id: u64) -> Result<Arc<FrameSlot>, GpuError> {
        let cb = self.ctx.processing_queue.commandBuffer().ok_or(GpuError::Resource("cb".into()))?;
        self.encode_ingest(&cb, pb, &self.slots[slot], frame_id)?;
        commit_wait(&cb)?;
        Ok(self.slots[slot].clone())
    }

    pub fn motion_sync(&self, a: &Arc<FrameSlot>, b: &FrameSlot, previous: Option<&FrameSlot>) -> Result<MotionStats, GpuError> {
        let cb = self.ctx.processing_queue.commandBuffer().ok_or(GpuError::Resource("cb".into()))?;
        self.encode_motion(&cb, a, b, previous)?;
        commit_wait(&cb)?;
        // Completion handlers run on a Metal thread and may still be pending.
        for _ in 0..1000 {
            if let Some(s) = a.motion_stats() {
                return Ok(s);
            }
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
        Ok(MotionStats { inconsistent_fraction: 1.0, mean_warp_error: 1.0, gpu_seconds: 0.0 })
    }

    /// Returns GPU seconds spent.
    pub fn synthesize_sync(&self, a: &FrameSlot, b: &FrameSlot, phase: f64, output: &Texture) -> Result<f64, GpuError> {
        let cb = self.ctx.present_queue.commandBuffer().ok_or(GpuError::Resource("cb".into()))?;
        self.encode_synthesis(&cb, a, b, phase, output)?;
        commit_wait(&cb)?;
        Ok(cb.GPUEndTime() - cb.GPUStartTime())
    }

    pub fn difference_sync(&self, a: &FrameSlot, b: &FrameSlot) -> Result<PictureDifference, GpuError> {
        let cb = self.ctx.processing_queue.commandBuffer().ok_or(GpuError::Resource("cb".into()))?;
        self.encode_difference(&cb, a, b);
        commit_wait(&cb)?;
        Ok(a.difference())
    }
}

// ---- Motion estimation

#[repr(C)]
#[derive(Clone, Copy)]
struct PatchParams {
    w: u32,
    h: u32,
    patches_x: u32,
    patches_y: u32,
    stride: u32,
    iterations: u32,
    has_init: u32,
    has_temporal: u32,
    temporal_coord_scale: [f32; 2],
    temporal_value_scale: [f32; 2],
    search_radius: i32,
    temporal_sign: f32,
    pad0: u32,
    pad1: u32,
}

struct MotionEstimator {
    geo: InterpolatorGeometry,
    p_patch: Retained<Pipeline>,
    p_densify: Retained<Pipeline>,
    p_upsample: Retained<Pipeline>,
    p_median: Retained<Pipeline>,
    p_finalize: Retained<Pipeline>,
    /// [direction][level]
    dense: [Vec<Retained<Texture>>; 2],
    init_flow: [Vec<Retained<Texture>>; 2],
    patch_buf: [Retained<Buffer>; 2],
    median_tmp: [Retained<Texture>; 2],
    zero: Retained<Texture>,
}

fn patch_grid(w: usize, h: usize, stride: usize) -> (usize, usize) {
    let f = |n: usize| ((n as isize - 8 + stride as isize - 1).div_euclid(stride as isize) + 1).max(1) as usize;
    (f(w), f(h))
}

impl MotionEstimator {
    fn new(ctx: &MetalContext, geo: &InterpolatorGeometry) -> Result<Self, GpuError> {
        let levels = |name: &str, d: usize| {
            geo.level_sizes
                .iter()
                .enumerate()
                .map(|(l, s)| ctx.make_texture(MTLPixelFormat::RG32Float, s.0, s.1, &format!("{name}{d}.{l}")))
                .collect::<Result<Vec<_>, _>>()
        };
        let (w, h) = geo.level_sizes[geo.flow_level()];
        let n = patch_grid(w, h, geo.quality.stride());
        let patches = || ctx.make_buffer(n.0 * n.1 * 16, MTLResourceOptions::StorageModePrivate, "patches");
        let (fw, fh) = geo.flow_size();
        Ok(Self {
            geo: geo.clone(),
            p_patch: ctx.pipeline("dis_patch")?,
            p_densify: ctx.pipeline("dis_densify")?,
            p_upsample: ctx.pipeline("flow_upsample")?,
            p_median: ctx.pipeline("flow_median")?,
            p_finalize: ctx.pipeline("flow_finalize")?,
            dense: [levels("dense", 0)?, levels("dense", 1)?],
            init_flow: [levels("init", 0)?, levels("init", 1)?],
            patch_buf: [patches()?, patches()?],
            median_tmp: [
                ctx.make_texture(MTLPixelFormat::RG32Float, fw, fh, "median0")?,
                ctx.make_texture(MTLPixelFormat::RG32Float, fw, fh, "median1")?,
            ],
            zero: ctx.make_texture(MTLPixelFormat::RG32Float, 1, 1, "zero")?,
        })
    }

    fn encode(&self, cb: &CommandBuffer, a: &FrameSlot, b: &FrameSlot, temporal: Option<&Texture>) -> Result<(), GpuError> {
        let enc = concurrent_encoder(cb)?;
        label(&enc, "motion");
        let geo = &self.geo;
        let fine = geo.flow_level();
        let coarse = geo.coarsest_level().max(fine);
        let pstride = geo.quality.stride();
        let (mw, mh) = (a.motion_fwd.width() as f32, a.motion_fwd.height() as f32);
        let sides = [(a, b), (b, a)];
        // Coarse to fine; both directions of a stage run side by side (they
        // touch disjoint textures and buffers), then one barrier.
        for level in (fine..=coarse).rev() {
            let (w, h) = geo.level_sizes[level];
            let has_init = level < coarse;
            if has_init {
                for dir in 0..2 {
                    enc.tex(&self.dense[dir][level + 1], 0);
                    enc.tex(&self.init_flow[dir][level], 1);
                    enc.dispatch_2d(&self.p_upsample, w, h);
                }
                barrier(&enc);
            }
            let grid = patch_grid(w, h, pstride);
            for (dir, (src, dst)) in sides.iter().enumerate() {
                let p = PatchParams {
                    w: w as u32,
                    h: h as u32,
                    patches_x: grid.0 as u32,
                    patches_y: grid.1 as u32,
                    stride: pstride as u32,
                    iterations: geo.quality.iterations(),
                    has_init: has_init as u32,
                    has_temporal: temporal.is_some() as u32,
                    temporal_coord_scale: [mw / w as f32, mh / h as f32],
                    temporal_value_scale: [w as f32 / mw, h as f32 / mh],
                    search_radius: if level == coarse { 3 } else { 0 },
                    temporal_sign: if dir == 0 { 1.0 } else { -1.0 },
                    pad0: 0,
                    pad1: 0,
                };
                enc.tex(&src.pyramid[level], 0);
                enc.tex(&dst.pyramid[level], 1);
                enc.tex(if has_init { &self.init_flow[dir][level] } else { &self.zero }, 2);
                enc.tex(temporal.unwrap_or(&self.zero), 3);
                enc.buf(&self.patch_buf[dir], 0);
                enc.bytes(&p, 1);
                enc.dispatch_1d(&self.p_patch, grid.0 * grid.1 * 32, 256);
            }
            barrier(&enc);
            for (dir, (src, dst)) in sides.iter().enumerate() {
                let p = PatchParams {
                    w: w as u32,
                    h: h as u32,
                    patches_x: grid.0 as u32,
                    patches_y: grid.1 as u32,
                    stride: pstride as u32,
                    iterations: 0,
                    has_init: 0,
                    has_temporal: 0,
                    temporal_coord_scale: [0.0; 2],
                    temporal_value_scale: [0.0; 2],
                    search_radius: 0,
                    temporal_sign: 0.0,
                    pad0: 0,
                    pad1: 0,
                };
                enc.tex(&src.pyramid[level], 0);
                enc.tex(&dst.pyramid[level], 1);
                enc.tex(&self.dense[dir][level], 2);
                enc.buf(&self.patch_buf[dir], 0);
                enc.bytes(&p, 1);
                enc.dispatch_2d(&self.p_densify, w, h);
            }
            barrier(&enc);
        }
        let (mut f_ab, mut f_ba) = (&self.dense[0][fine], &self.dense[1][fine]);
        if geo.quality.median() {
            let (fw, fh) = geo.flow_size();
            for dir in 0..2 {
                enc.tex(&self.dense[dir][fine], 0);
                enc.tex(&self.median_tmp[dir], 1);
                enc.dispatch_2d(&self.p_median, fw, fh);
            }
            barrier(&enc);
            f_ab = &self.median_tmp[0];
            f_ba = &self.median_tmp[1];
        }
        let s = words(&a.stats_buffer);
        unsafe {
            *s = 0;
            *s.add(1) = 0;
            *s.add(2) = 0;
        }
        let inconsistent_px: f32 = 1.5;
        enc.tex(f_ab, 0);
        enc.tex(f_ba, 1);
        enc.tex(&a.pyramid[fine], 2);
        enc.tex(&b.pyramid[fine], 3);
        enc.tex(&a.motion_fwd, 4);
        enc.tex(&a.motion_bwd, 5);
        enc.buf(&a.stats_buffer, 0);
        enc.bytes(&inconsistent_px, 1);
        enc.dispatch_2d(&self.p_finalize, a.motion_fwd.width(), a.motion_fwd.height());
        enc.endEncoding();
        Ok(())
    }

    fn read_stats(buf: &Buffer) -> MotionStats {
        let s = words(buf);
        let (s0, s1, s2) = unsafe { (*s, *s.add(1), *s.add(2)) };
        let n = (s2 as f64).max(1.0);
        MotionStats { inconsistent_fraction: s0 as f64 / n, mean_warp_error: s1 as f64 / 4096.0 / n, gpu_seconds: 0.0 }
    }
}

// ---- Synthesis

#[repr(C)]
#[derive(Clone, Copy)]
struct SynthParams {
    fw: u32,
    fh: u32,
    index_bits: u32,
    pad0: u32,
    t: f32,
    cons_sigma: f32,
    scale: f32,
    overlay: u32,
}

struct Synthesizer {
    geo: InterpolatorGeometry,
    p_clear: Retained<Pipeline>,
    p_splat: Retained<Pipeline>,
    p_resolve: Retained<Pipeline>,
    p_fill: Retained<Pipeline>,
    p_composite: Retained<Pipeline>,
    claims: [Retained<Buffer>; 2],
    /// Resolved A, B.
    mid: [Retained<Texture>; 2],
    /// Hole-filled A, B.
    filled: [Retained<Texture>; 2],
    index_bits: u32,
}

impl Synthesizer {
    fn new(ctx: &MetalContext, geo: &InterpolatorGeometry) -> Result<Self, GpuError> {
        let (fw, fh) = geo.flow_size();
        let n = fw * fh;
        let claims = || ctx.make_buffer(n * 4, MTLResourceOptions::StorageModePrivate, "claims");
        let t = |name: &str| ctx.make_texture(MTLPixelFormat::RGBA16Float, fw, fh, name);
        Ok(Self {
            geo: geo.clone(),
            p_clear: ctx.pipeline("claims_clear")?,
            p_splat: ctx.pipeline("splat")?,
            p_resolve: ctx.pipeline("resolve")?,
            p_fill: ctx.pipeline("fill_holes")?,
            p_composite: ctx.pipeline("composite")?,
            claims: [claims()?, claims()?],
            mid: [t("mid0")?, t("mid1")?],
            filled: [t("filled0")?, t("filled1")?],
            index_bits: ((n as f64 + 2.0).log2().ceil() as u32).max(16),
        })
    }

    fn encode(&self, cb: &CommandBuffer, a: &FrameSlot, b: &FrameSlot, t: f32, output: &Texture, overlay: bool) -> Result<(), GpuError> {
        let enc = concurrent_encoder(cb)?;
        label(&enc, "synthesis");
        let (fw, fh) = self.geo.flow_size();
        let n = (fw * fh) as u32;
        let scale = self.geo.width as f32 / fw as f32;
        let params = |side: usize| SynthParams {
            fw: fw as u32,
            fh: fh as u32,
            index_bits: self.index_bits,
            pad0: 0,
            t: if side == 0 { t } else { 1.0 - t },
            cons_sigma: 1.0,
            scale,
            overlay: overlay as u32,
        };
        let flows = [&a.motion_fwd, &a.motion_bwd];
        let fl = self.geo.flow_level();
        let lum = [&a.pyramid[fl], &b.pyramid[fl]];
        // Each stage runs for both sides at once, then one barrier.
        for side in 0..2 {
            enc.buf(&self.claims[side], 0);
            enc.bytes(&n, 1);
            enc.dispatch_1d(&self.p_clear, n as usize, 256);
        }
        barrier(&enc);
        for side in 0..2 {
            enc.tex(flows[side], 0);
            enc.buf(&self.claims[side], 0);
            enc.bytes(&params(side), 1);
            enc.dispatch_2d(&self.p_splat, fw, fh);
        }
        barrier(&enc);
        for side in 0..2 {
            enc.buf(&self.claims[side], 0);
            enc.tex(flows[side], 0);
            enc.tex(&self.mid[side], 1);
            enc.bytes(&params(side), 1);
            enc.dispatch_2d(&self.p_resolve, fw, fh);
        }
        barrier(&enc);
        for side in 0..2 {
            enc.tex(&self.mid[side], 0);
            enc.tex(&self.mid[1 - side], 1);
            enc.tex(lum[side], 2);
            enc.tex(lum[1 - side], 3);
            enc.tex(&self.filled[side], 4);
            enc.bytes(&params(side), 1);
            enc.dispatch_2d(&self.p_fill, fw, fh);
        }
        barrier(&enc);
        enc.tex(&a.rgba, 0);
        enc.tex(&b.rgba, 1);
        enc.tex(&self.filled[0], 2);
        enc.tex(&self.filled[1], 3);
        enc.tex(output, 4);
        enc.bytes(&params(0), 1);
        enc.dispatch_2d(&self.p_composite, output.width(), output.height());
        enc.endEncoding();
        Ok(())
    }
}
