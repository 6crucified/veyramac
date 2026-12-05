// SPDX-License-Identifier: GPL-3.0-only
//! GPU -> CPU copies for tests, benchmarks and offline export. Never used on
//! the live path.

use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLOrigin, MTLPixelFormat,
    MTLResourceOptions, MTLSize, MTLTexture,
};

use crate::{GpuError, MetalContext, Texture};

impl MetalContext {
    /// Raw bytes of a 2D texture (any format), tightly packed rows.
    pub fn readback(&self, tex: &Texture, bytes_per_pixel: usize) -> Result<Vec<u8>, GpuError> {
        let (w, h) = (tex.width(), tex.height());
        let row = w * bytes_per_pixel;
        let len = row * h;
        let buf = self.make_buffer(len, MTLResourceOptions::StorageModeShared, "readback")?;
        let cb = self.processing_queue.commandBuffer().ok_or(GpuError::Resource("readback cb".into()))?;
        let blit = cb.blitCommandEncoder().ok_or(GpuError::Resource("blit".into()))?;
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                tex,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize { width: w, height: h, depth: 1 },
                &buf,
                0,
                row,
                len,
            )
        };
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
        let p = buf.contents().as_ptr() as *const u8;
        Ok(unsafe { std::slice::from_raw_parts(p, len) }.to_vec())
    }

    /// rgba8 texture -> BGRA bytes (matches CVPixelBuffer BGRA layout).
    pub fn readback_bgra(&self, tex: &Texture) -> Result<Vec<u8>, GpuError> {
        let mut b = self.readback(tex, 4)?;
        for px in b.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Ok(b)
    }

    /// rgba32Float / rg32Float texture -> float components.
    pub fn readback_floats(&self, tex: &Texture) -> Result<Vec<f32>, GpuError> {
        let comps = match tex.pixelFormat() {
            MTLPixelFormat::RGBA32Float => 4,
            MTLPixelFormat::RG32Float => 2,
            _ => 1,
        };
        let bytes = self.readback(tex, comps * 4)?;
        Ok(bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    }
}
