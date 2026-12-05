// SPDX-License-Identifier: GPL-3.0-only
//! Output scaler: bilinear, bgra8 target (the drawable format), letterboxed.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLDevice, MTLLibrary, MTLLoadAction, MTLPixelFormat,
    MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLStoreAction, MTLTexture, MTLViewport,
};
use pixel_gpu::{CommandBuffer, GpuError, MetalContext, Texture};

pub type RenderPipeline = ProtocolObject<dyn MTLRenderPipelineState>;

pub fn make_blit_pipeline(ctx: &MetalContext) -> Result<Retained<RenderPipeline>, GpuError> {
    let d = MTLRenderPipelineDescriptor::new();
    d.setVertexFunction(ctx.library.newFunctionWithName(&NSString::from_str("blit_vertex")).as_deref());
    d.setFragmentFunction(ctx.library.newFunctionWithName(&NSString::from_str("blit_fragment")).as_deref());
    unsafe { d.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    ctx.device.newRenderPipelineStateWithDescriptor_error(&d).map_err(|e| GpuError::Compile(e.localizedDescription().to_string()))
}

/// Scales `texture` into `target` (any size), letterboxed. Used for the
/// display and by the performance test's 4K upscale.
pub fn encode_letterbox_blit(cb: &CommandBuffer, pipeline: &RenderPipeline, texture: &Texture, target: &Texture) {
    let rp = MTLRenderPassDescriptor::new();
    let a = unsafe { rp.colorAttachments().objectAtIndexedSubscript(0) };
    a.setTexture(Some(target));
    a.setLoadAction(MTLLoadAction::Clear);
    a.setClearColor(MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 });
    a.setStoreAction(MTLStoreAction::Store);
    let Some(enc) = cb.renderCommandEncoderWithDescriptor(&rp) else { return };
    let (dw, dh) = (target.width() as f64, target.height() as f64);
    let s = (dw / texture.width() as f64).min(dh / texture.height() as f64);
    let (w, h) = (texture.width() as f64 * s, texture.height() as f64 * s);
    enc.setViewport(MTLViewport { originX: (dw - w) / 2.0, originY: (dh - h) / 2.0, width: w, height: h, znear: 0.0, zfar: 1.0 });
    enc.setRenderPipelineState(pipeline);
    unsafe {
        enc.setFragmentTexture_atIndex(Some(texture), 0);
        enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
    }
    enc.endEncoding();
}
