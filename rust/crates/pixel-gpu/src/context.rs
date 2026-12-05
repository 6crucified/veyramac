// SPDX-License-Identifier: GPL-3.0-only
//! Device, queues, compiled pipelines and the CoreVideo texture cache.

use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFType};
use objc2_core_video::{
    CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture, CVPixelBuffer, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane, CVPixelBufferIsPlanar,
    kCVMetalTextureUsage, kCVReturnSuccess,
};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLCommandQueue, MTLCompileOptions, MTLComputeCommandEncoder, MTLComputePipelineState, MTLCreateSystemDefaultDevice,
    MTLDevice, MTLLanguageVersion, MTLLibrary, MTLMathMode, MTLPixelFormat, MTLResource, MTLSize, MTLStorageMode,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use crate::GpuError;

pub type Device = ProtocolObject<dyn MTLDevice>;
pub type Texture = ProtocolObject<dyn MTLTexture>;
pub type Buffer = ProtocolObject<dyn objc2_metal::MTLBuffer>;
pub type CommandQueue = ProtocolObject<dyn MTLCommandQueue>;
pub type CommandBuffer = ProtocolObject<dyn objc2_metal::MTLCommandBuffer>;
pub type ComputeEncoder = ProtocolObject<dyn MTLComputeCommandEncoder>;
pub type Pipeline = ProtocolObject<dyn MTLComputePipelineState>;

/// Metal shading source, compiled at runtime (no offline `metal` compiler
/// with the Command Line Tools).
pub const SHADER_SOURCE: &str = include_str!("../shaders/pixel.metal");

pub struct MetalContext {
    pub device: Retained<Device>,
    /// Ingest + motion estimation.
    pub processing_queue: Retained<CommandQueue>,
    /// Synthesis + presentation (kept separate so a long motion pass never delays a vsync).
    pub present_queue: Retained<CommandQueue>,
    pub library: Retained<ProtocolObject<dyn MTLLibrary>>,
    pub texture_cache: CFRetained<CVMetalTextureCache>,
    pipelines: Mutex<HashMap<String, Retained<Pipeline>>>,
}

// Metal devices, queues, libraries, pipelines and the texture cache are
// thread-safe (Apple documents them as such); the Swift original is
// `@unchecked Sendable` for the same reason.
unsafe impl Send for MetalContext {}
unsafe impl Sync for MetalContext {}

/// A CoreVideo-backed texture: the Metal view plus the CV object that keeps
/// the IOSurface mapping alive.
pub struct CvTexture {
    pub texture: Retained<Texture>,
    pub cv: CFRetained<CVMetalTexture>,
}

unsafe impl Send for CvTexture {}

impl MetalContext {
    /// Process-wide context (created once, like `MetalContext.shared`).
    pub fn shared() -> Result<Arc<MetalContext>, GpuError> {
        static SHARED: OnceLock<Result<Arc<MetalContext>, GpuError>> = OnceLock::new();
        SHARED.get_or_init(|| MetalContext::new().map(Arc::new)).clone()
    }

    pub fn new() -> Result<Self, GpuError> {
        let device = MTLCreateSystemDefaultDevice().ok_or(GpuError::NoDevice)?;
        let pq = device.newCommandQueueWithMaxCommandBufferCount(16).ok_or(GpuError::Resource("command queue".into()))?;
        let rq = device.newCommandQueueWithMaxCommandBufferCount(16).ok_or(GpuError::Resource("command queue".into()))?;
        pq.setLabel(Some(&NSString::from_str("pixel.processing")));
        rq.setLabel(Some(&NSString::from_str("pixel.present")));
        let opts = MTLCompileOptions::new();
        opts.setMathMode(MTLMathMode::Fast);
        opts.setLanguageVersion(MTLLanguageVersion::Version3_1);
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER_SOURCE), Some(&opts))
            .map_err(|e| GpuError::Compile(e.localizedDescription().to_string()))?;
        let mut cache: *mut CVMetalTextureCache = std::ptr::null_mut();
        let r = unsafe { CVMetalTextureCache::create(None, None, &device, None, NonNull::from(&mut cache)) };
        if r != kCVReturnSuccess || cache.is_null() {
            return Err(GpuError::Resource("CVMetalTextureCache".into()));
        }
        let texture_cache = unsafe { CFRetained::from_raw(NonNull::new_unchecked(cache)) };
        Ok(Self {
            device,
            processing_queue: pq,
            present_queue: rq,
            library,
            texture_cache,
            pipelines: Mutex::new(HashMap::new()),
        })
    }

    pub fn device_name(&self) -> String {
        self.device.name().to_string()
    }

    pub fn pipeline(&self, name: &str) -> Result<Retained<Pipeline>, GpuError> {
        let mut map = self.pipelines.lock().unwrap();
        if let Some(p) = map.get(name) {
            return Ok(p.clone());
        }
        let f = self
            .library
            .newFunctionWithName(&NSString::from_str(name))
            .ok_or_else(|| GpuError::Compile(format!("missing function {name}")))?;
        let p = self
            .device
            .newComputePipelineStateWithFunction_error(&f)
            .map_err(|e| GpuError::Compile(format!("{name}: {}", e.localizedDescription())))?;
        map.insert(name.into(), p.clone());
        Ok(p)
    }

    pub fn make_texture(&self, format: MTLPixelFormat, w: usize, h: usize, label: &str) -> Result<Retained<Texture>, GpuError> {
        self.make_texture_usage(format, w, h, label, MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite)
    }

    pub fn make_texture_usage(
        &self,
        format: MTLPixelFormat,
        w: usize,
        h: usize,
        label: &str,
        usage: MTLTextureUsage,
    ) -> Result<Retained<Texture>, GpuError> {
        let d = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(format, w.max(1), h.max(1), false)
        };
        d.setUsage(usage);
        d.setStorageMode(MTLStorageMode::Private);
        let t = self.device.newTextureWithDescriptor(&d).ok_or_else(|| GpuError::Resource(label.into()))?;
        t.setLabel(Some(&NSString::from_str(label)));
        Ok(t)
    }

    pub fn make_buffer(&self, len: usize, options: objc2_metal::MTLResourceOptions, label: &str) -> Result<Retained<Buffer>, GpuError> {
        self.device.newBufferWithLength_options(len.max(16), options).ok_or_else(|| GpuError::Resource(label.into()))
    }

    /// Zero-copy Metal view of one plane of an IOSurface-backed pixel buffer.
    pub fn texture_from(&self, pb: &CVPixelBuffer, plane: usize, format: MTLPixelFormat, writable: bool) -> Option<CvTexture> {
        let planar = CVPixelBufferIsPlanar(pb);
        let w = if planar { CVPixelBufferGetWidthOfPlane(pb, plane) } else { CVPixelBufferGetWidth(pb) };
        let h = if planar { CVPixelBufferGetHeightOfPlane(pb, plane) } else { CVPixelBufferGetHeight(pb) };
        let usage = if writable {
            MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite
        } else {
            MTLTextureUsage::ShaderRead
        };
        let usage_num = CFNumber::new_i64(usage.0 as i64);
        let attrs: CFRetained<CFDictionary<CFType, CFType>> =
            CFDictionary::from_slices(&[unsafe { kCVMetalTextureUsage }.as_ref()], &[usage_num.as_ref()]);
        let mut out: *mut CVMetalTexture = std::ptr::null_mut();
        let r = unsafe {
            CVMetalTextureCache::create_texture_from_image(
                None,
                &self.texture_cache,
                pb,
                Some(attrs.as_opaque()),
                format,
                w,
                h,
                plane,
                NonNull::from(&mut out),
            )
        };
        if r != kCVReturnSuccess || out.is_null() {
            return None;
        }
        let cv = unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) };
        let texture = CVMetalTextureGetTexture(&cv)?;
        Some(CvTexture { texture, cv })
    }

    pub fn flush_texture_cache(&self) {
        self.texture_cache.flush(0);
    }
}

/// Encoder conveniences matching the Swift `dispatch2D` / `dispatch1D`.
pub trait EncoderExt {
    fn dispatch_2d(&self, p: &Pipeline, w: usize, h: usize);
    fn dispatch_1d(&self, p: &Pipeline, n: usize, group: usize);
    fn tex(&self, t: &Texture, index: usize);
    fn buf(&self, b: &Buffer, index: usize);
    fn bytes<T: Copy>(&self, value: &T, index: usize);
}

impl EncoderExt for ComputeEncoder {
    fn dispatch_2d(&self, p: &Pipeline, w: usize, h: usize) {
        self.setComputePipelineState(p);
        let tw = p.threadExecutionWidth();
        let th = (p.maxTotalThreadsPerThreadgroup() / tw / 2).max(1);
        self.dispatchThreads_threadsPerThreadgroup(
            MTLSize { width: w, height: h, depth: 1 },
            MTLSize { width: tw, height: th.min(8), depth: 1 },
        );
    }

    fn dispatch_1d(&self, p: &Pipeline, n: usize, group: usize) {
        self.setComputePipelineState(p);
        self.dispatchThreads_threadsPerThreadgroup(
            MTLSize { width: n, height: 1, depth: 1 },
            MTLSize { width: group.min(p.maxTotalThreadsPerThreadgroup()), height: 1, depth: 1 },
        );
    }

    fn tex(&self, t: &Texture, index: usize) {
        unsafe { self.setTexture_atIndex(Some(t), index) }
    }

    fn buf(&self, b: &Buffer, index: usize) {
        unsafe { self.setBuffer_offset_atIndex(Some(b), 0, index) }
    }

    fn bytes<T: Copy>(&self, value: &T, index: usize) {
        unsafe { self.setBytes_length_atIndex(NonNull::from(value).cast(), size_of::<T>(), index) }
    }
}
