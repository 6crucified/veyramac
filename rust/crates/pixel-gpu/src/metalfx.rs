// SPDX-License-Identifier: GPL-3.0-only
//! PixelFrameGen (experimental): Apple's MetalFX frame interpolator
//! (`MTLFXFrameInterpolator`, macOS 26+) driven from video instead of a game.
//!
//! MetalFX expects what a game renderer has: colour, depth, per-pixel motion
//! vectors and camera parameters. Video has only colour, so motion vectors come
//! from Pixel's DIS optical flow (B -> A, `motion_bwd` of the pair's first
//! slot) upsampled by `mfx_motion`, depth is a constant plane, and camera
//! parameters are plausible defaults. MetalFX has no phase input: it always
//! produces the midpoint, which is exactly 30 -> 60.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLLoadAction, MTLPixelFormat, MTLRenderPassDescriptor,
    MTLStoreAction, MTLTexture, MTLTextureUsage,
};
use objc2_metal_fx::{MTLFXFrameInterpolator, MTLFXFrameInterpolatorBase, MTLFXFrameInterpolatorDescriptor};

use crate::context::{CommandBuffer, EncoderExt, MetalContext, Pipeline, Texture};
use crate::interpolator::FrameSlot;
use crate::GpuError;

pub struct MetalFxFrameGenerator {
    pub width: usize,
    pub height: usize,
    fx: Retained<ProtocolObject<dyn MTLFXFrameInterpolator>>,
    p_motion: Retained<Pipeline>,
    prev_color: Retained<Texture>,
    cur_color: Retained<Texture>,
    motion: Retained<Texture>,
    depth: Retained<Texture>,
    outputs: Vec<Retained<Texture>>,
    output_index: usize,
    /// Pair whose midpoint the newest output holds (planner retries reuse it).
    cached: Option<(u64, u64, usize)>,
    /// Pair end shown last: when the next pair starts there, MetalFX keeps its history.
    last_pair_end: Option<u64>,
    depth_cleared: bool,
    /// Consecutive pairs encoded without a history reset. MetalFX returns a
    /// plain copy of the previous picture until it has two pairs of history.
    history: u32,
}

unsafe impl Send for MetalFxFrameGenerator {}

impl MetalFxFrameGenerator {
    pub const WARM_UP_PAIRS: u32 = 2;

    /// MetalFX frame interpolation on this GPU and OS, or why not.
    pub fn compatibility(ctx: &MetalContext) -> (bool, String) {
        let name = ctx.device_name();
        if unsafe { MTLFXFrameInterpolatorDescriptor::supportsDevice(&ctx.device) } {
            (true, format!("MetalFX frame interpolation supported on {name}"))
        } else {
            (false, format!("{name} does not support MetalFX frame interpolation"))
        }
    }

    pub fn new(ctx: &MetalContext, width: usize, height: usize) -> Result<Self, GpuError> {
        let (ok, reason) = Self::compatibility(ctx);
        if !ok {
            return Err(GpuError::UnsupportedFormat(reason));
        }
        let fx = unsafe {
            let d = MTLFXFrameInterpolatorDescriptor::new();
            d.setColorTextureFormat(MTLPixelFormat::RGBA8Unorm);
            d.setOutputTextureFormat(MTLPixelFormat::RGBA8Unorm);
            d.setDepthTextureFormat(MTLPixelFormat::Depth32Float);
            d.setMotionTextureFormat(MTLPixelFormat::RG16Float);
            d.setInputWidth(width);
            d.setInputHeight(height);
            d.setOutputWidth(width);
            d.setOutputHeight(height);
            d.newFrameInterpolatorWithDevice(&ctx.device)
        }
        .ok_or_else(|| GpuError::Resource(format!("MetalFX frame interpolator {width}x{height}")))?;
        let (cu, mu, du, ou) =
            unsafe { (fx.colorTextureUsage(), fx.motionTextureUsage(), fx.depthTextureUsage(), fx.outputTextureUsage()) };
        let mk = |f, label: &str, u: MTLTextureUsage| ctx.make_texture_usage(f, width, height, label, u);
        let s = Self {
            width,
            height,
            p_motion: ctx.pipeline("mfx_motion")?,
            prev_color: mk(MTLPixelFormat::RGBA8Unorm, "mfx.prev", cu | MTLTextureUsage::ShaderRead)?,
            cur_color: mk(MTLPixelFormat::RGBA8Unorm, "mfx.cur", cu | MTLTextureUsage::ShaderRead)?,
            motion: mk(MTLPixelFormat::RG16Float, "mfx.motion", mu | MTLTextureUsage::ShaderWrite)?,
            depth: mk(MTLPixelFormat::Depth32Float, "mfx.depth", du | MTLTextureUsage::RenderTarget)?,
            outputs: (0..3)
                .map(|i| {
                    mk(
                        MTLPixelFormat::RGBA8Unorm,
                        &format!("mfx.out{i}"),
                        ou | MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite | MTLTextureUsage::RenderTarget,
                    )
                })
                .collect::<Result<_, _>>()?,
            output_index: 0,
            cached: None,
            last_pair_end: None,
            depth_cleared: false,
            history: 0,
            fx,
        };
        unsafe {
            s.fx.setMotionVectorScaleX(1.0);
            s.fx.setMotionVectorScaleY(1.0);
            s.fx.setNearPlane(0.1);
            s.fx.setFarPlane(1000.0);
            s.fx.setFieldOfView(60.0);
            s.fx.setAspectRatio(width as f32 / height as f32);
            s.fx.setDepthReversed(true);
            s.fx.setJitterOffsetX(0.0);
            s.fx.setJitterOffsetY(0.0);
        }
        Ok(s)
    }

    /// Encodes the midpoint between `a` and `b` (whose `a.motion_bwd` must be
    /// ready). Returns the output texture and whether MetalFX is warm: while it
    /// builds history after a reset the texture is only a copy of `a`, and the
    /// caller should show its own synthesis (it must still call this).
    pub fn encode_midpoint(
        &mut self,
        cb: &CommandBuffer,
        a: &FrameSlot,
        b: &FrameSlot,
        delta_time: f64,
    ) -> Result<(Retained<Texture>, bool), GpuError> {
        let (aid, bid) = (a.frame_id(), b.frame_id());
        if let Some((ca, cbid, idx)) = self.cached {
            if ca == aid && cbid == bid {
                return Ok((self.outputs[idx].clone(), self.history > Self::WARM_UP_PAIRS));
            }
        }
        if a.rgba.width() != self.width || a.rgba.height() != self.height {
            return Err(GpuError::UnsupportedFormat(format!(
                "MetalFX generator is {}x{}, picture {}x{}",
                self.width,
                self.height,
                a.rgba.width(),
                a.rgba.height()
            )));
        }
        if !self.depth_cleared {
            // Constant depth: video carries no depth; a flat plane keeps MetalFX on pure 2D motion.
            let rp = MTLRenderPassDescriptor::new();
            let da = rp.depthAttachment();
            da.setTexture(Some(&self.depth));
            da.setLoadAction(MTLLoadAction::Clear);
            da.setClearDepth(0.5);
            da.setStoreAction(MTLStoreAction::Store);
            if let Some(enc) = cb.renderCommandEncoderWithDescriptor(&rp) {
                enc.endEncoding();
            }
            self.depth_cleared = true;
        }
        let blit = cb.blitCommandEncoder().ok_or(GpuError::Resource("blit encoder".into()))?;
        blit.setLabel(Some(&NSString::from_str("mfx.copy")));
        unsafe {
            blit.copyFromTexture_toTexture(&a.rgba, &self.prev_color);
            blit.copyFromTexture_toTexture(&b.rgba, &self.cur_color);
        }
        blit.endEncoding();
        let enc = cb.computeCommandEncoder().ok_or(GpuError::Resource("encoder".into()))?;
        enc.setLabel(Some(&NSString::from_str("mfx.motion")));
        enc.tex(&a.motion_bwd, 0);
        enc.tex(&self.motion, 1);
        enc.dispatch_2d(&self.p_motion, self.width, self.height);
        enc.endEncoding();

        self.output_index = (self.output_index + 1) % self.outputs.len();
        let out = self.outputs[self.output_index].clone();
        let reset = self.last_pair_end != Some(aid);
        self.history = if reset { 1 } else { self.history + 1 };
        unsafe {
            self.fx.setColorTexture(Some(&self.cur_color));
            self.fx.setPrevColorTexture(Some(&self.prev_color));
            self.fx.setMotionTexture(Some(&self.motion));
            self.fx.setDepthTexture(Some(&self.depth));
            self.fx.setOutputTexture(Some(&out));
            self.fx.setDeltaTime(delta_time.max(0.001) as f32);
            self.fx.setShouldResetHistory(reset);
            self.fx.encodeToCommandBuffer(cb);
        }
        self.last_pair_end = Some(bid);
        self.cached = Some((aid, bid, self.output_index));
        Ok((out, self.history > Self::WARM_UP_PAIRS))
    }

    /// Forget history (seek, scene cut, new stream).
    pub fn reset(&mut self) {
        self.cached = None;
        self.last_pair_end = None;
        self.history = 0;
    }
}
