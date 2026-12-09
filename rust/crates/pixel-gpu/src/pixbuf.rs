// SPDX-License-Identifier: GPL-3.0-only
//! IOSurface-backed CVPixelBuffer helpers (creation, CPU access).

use std::ptr::NonNull;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFType};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVReturnSuccess,
};
use pixel_core::{SyntheticScene, fourcc};

use crate::GpuError;

/// Owned pixel buffer. CoreVideo buffers are safe to hand between threads.
#[derive(Clone)]
pub struct PixelBuffer(pub CFRetained<CVPixelBuffer>);

unsafe impl Send for PixelBuffer {}
unsafe impl Sync for PixelBuffer {}

impl std::ops::Deref for PixelBuffer {
    type Target = CVPixelBuffer;
    fn deref(&self) -> &CVPixelBuffer {
        &self.0
    }
}

impl PixelBuffer {
    /// New IOSurface-backed, Metal-compatible buffer.
    pub fn new(width: usize, height: usize, format: u32) -> Result<Self, GpuError> {
        let empty: CFRetained<CFDictionary<CFType, CFType>> = CFDictionary::from_slices(&[], &[]);
        let keys: [&CFType; 2] =
            [unsafe { kCVPixelBufferIOSurfacePropertiesKey }.as_ref(), unsafe { kCVPixelBufferMetalCompatibilityKey }.as_ref()];
        let values: [&CFType; 2] = [empty.as_ref(), CFBoolean::new(true).as_ref()];
        let attrs: CFRetained<CFDictionary<CFType, CFType>> = CFDictionary::from_slices(&keys, &values);
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        let r = unsafe { CVPixelBufferCreate(None, width, height, format, Some(attrs.as_opaque()), NonNull::from(&mut out)) };
        if r != kCVReturnSuccess || out.is_null() {
            return Err(GpuError::Resource(format!("CVPixelBufferCreate {r}")));
        }
        Ok(Self(unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) }))
    }

    pub fn width(&self) -> usize {
        CVPixelBufferGetWidth(self)
    }
    pub fn height(&self) -> usize {
        CVPixelBufferGetHeight(self)
    }
    pub fn format(&self) -> u32 {
        CVPixelBufferGetPixelFormatType(self)
    }

    /// Runs `f` with the CPU mapping locked. `f` gets (plane base pointers, bytes per row).
    pub fn with_locked<R>(&self, read_only: bool, f: impl FnOnce(&[(*mut u8, usize)]) -> R) -> R {
        let flags = if read_only { CVPixelBufferLockFlags::ReadOnly } else { CVPixelBufferLockFlags(0) };
        unsafe { CVPixelBufferLockBaseAddress(self, flags) };
        let planes: Vec<(*mut u8, usize)> = if self.format() == fourcc::NV12_VIDEO || self.format() == fourcc::NV12_FULL {
            (0..2)
                .map(|p| (CVPixelBufferGetBaseAddressOfPlane(self, p) as *mut u8, CVPixelBufferGetBytesPerRowOfPlane(self, p)))
                .collect()
        } else {
            vec![(CVPixelBufferGetBaseAddress(self) as *mut u8, CVPixelBufferGetBytesPerRow(self))]
        };
        let r = f(&planes);
        unsafe { CVPixelBufferUnlockBaseAddress(self, flags) };
        r
    }

    /// Tightly packed BGRA bytes of a BGRA buffer.
    pub fn bgra_bytes(&self) -> Vec<u8> {
        let (w, h) = (self.width(), self.height());
        self.with_locked(true, |planes| {
            let (base, row) = planes[0];
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                let src = unsafe { std::slice::from_raw_parts(base.add(y * row), w * 4) };
                out[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
            }
            out
        })
    }
}

/// Renders the synthetic scene at frame time `t` into a new BGRA pixel buffer.
pub fn render_scene(scene: &SyntheticScene, t: f64) -> Result<PixelBuffer, GpuError> {
    let pb = PixelBuffer::new(scene.width, scene.height, fourcc::BGRA)?;
    pb.with_locked(false, |planes| {
        let (base, row) = planes[0];
        let words = unsafe { std::slice::from_raw_parts_mut(base as *mut u32, row / 4 * scene.height) };
        scene.render_into(t, words, row / 4);
    });
    Ok(pb)
}

/// BGRA -> NV12 BT.709 video range on the CPU (2x2 averaged chroma).
pub fn bgra_to_nv12(src: &PixelBuffer) -> Result<PixelBuffer, GpuError> {
    let (w, h) = (src.width(), src.height());
    let bgra = src.bgra_bytes();
    let dst = PixelBuffer::new(w, h, fourcc::NV12_VIDEO)?;
    let rgb = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        (bgra[i + 2] as f64 / 255.0, bgra[i + 1] as f64 / 255.0, bgra[i] as f64 / 255.0)
    };
    let (kr, kb) = (0.2126, 0.0722);
    let kg = 1.0 - kr - kb;
    dst.with_locked(false, |planes| {
        let (yb, yr) = planes[0];
        let (cb, cr) = planes[1];
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = rgb(x, y);
                let l = kr * r + kg * g + kb * b;
                unsafe { *yb.add(y * yr + x) = (16.0 + 219.0 * l).round().clamp(0.0, 255.0) as u8 };
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let (mut u, mut v) = (0.0, 0.0);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (r, g, b) = rgb(2 * x + dx, 2 * y + dy);
                    let l = kr * r + kg * g + kb * b;
                    u += (b - l) / (2.0 * (1.0 - kb)) / 4.0;
                    v += (r - l) / (2.0 * (1.0 - kr)) / 4.0;
                }
                unsafe {
                    *cb.add(y * cr + 2 * x) = (128.0 + 224.0 * u).round().clamp(0.0, 255.0) as u8;
                    *cb.add(y * cr + 2 * x + 1) = (128.0 + 224.0 * v).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    });
    Ok(dst)
}

/// CoreVideo pixel buffer pool (IOSurface-backed, Metal-compatible buffers).
pub struct PixelBufferPool(CFRetained<objc2_core_video::CVPixelBufferPool>);

unsafe impl Send for PixelBufferPool {}
unsafe impl Sync for PixelBufferPool {}

impl PixelBufferPool {
    pub fn new(width: usize, height: usize, format: u32, minimum: i64) -> Result<Self, GpuError> {
        use objc2_core_foundation::CFNumber;
        use objc2_core_video::{
            CVPixelBufferPool, kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferPoolMinimumBufferCountKey, kCVPixelBufferWidthKey,
        };
        let empty: CFRetained<CFDictionary<CFType, CFType>> = CFDictionary::from_slices(&[], &[]);
        let (w, h, f) = (CFNumber::new_i64(width as i64), CFNumber::new_i64(height as i64), CFNumber::new_i64(format as i64));
        let keys: [&CFType; 5] = unsafe {
            [
                kCVPixelBufferPixelFormatTypeKey.as_ref(),
                kCVPixelBufferWidthKey.as_ref(),
                kCVPixelBufferHeightKey.as_ref(),
                kCVPixelBufferIOSurfacePropertiesKey.as_ref(),
                kCVPixelBufferMetalCompatibilityKey.as_ref(),
            ]
        };
        let values: [&CFType; 5] = [f.as_ref(), w.as_ref(), h.as_ref(), empty.as_ref(), CFBoolean::new(true).as_ref()];
        let attrs: CFRetained<CFDictionary<CFType, CFType>> = CFDictionary::from_slices(&keys, &values);
        let n = CFNumber::new_i64(minimum);
        let pool_attrs: CFRetained<CFDictionary<CFType, CFType>> =
            CFDictionary::from_slices(&[unsafe { kCVPixelBufferPoolMinimumBufferCountKey }.as_ref()], &[n.as_ref()]);
        let mut out: *mut CVPixelBufferPool = std::ptr::null_mut();
        let r = unsafe {
            CVPixelBufferPool::create(None, Some(pool_attrs.as_opaque()), Some(attrs.as_opaque()), NonNull::from(&mut out))
        };
        if r != kCVReturnSuccess || out.is_null() {
            return Err(GpuError::Resource(format!("pixel buffer pool {r}")));
        }
        Ok(Self(unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) }))
    }

    pub fn buffer(&self) -> Result<PixelBuffer, GpuError> {
        let mut out = std::ptr::null_mut();
        let r = unsafe { objc2_core_video::CVPixelBufferPool::create_pixel_buffer(None, &self.0, NonNull::from(&mut out)) };
        if r != kCVReturnSuccess || out.is_null() {
            return Err(GpuError::Resource(format!("pool buffer {r}")));
        }
        Ok(PixelBuffer(unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) }))
    }
}

/// Renders the synthetic scene into a buffer from `pool`.
pub fn render_scene_into_pool(scene: &SyntheticScene, t: f64, pool: &PixelBufferPool) -> Result<PixelBuffer, GpuError> {
    let pb = pool.buffer()?;
    pb.with_locked(false, |planes| {
        let (base, row) = planes[0];
        let words = unsafe { std::slice::from_raw_parts_mut(base as *mut u32, row / 4 * scene.height) };
        scene.render_into(t, words, row / 4);
    });
    Ok(pb)
}
