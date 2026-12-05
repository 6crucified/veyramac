// SPDX-License-Identifier: GPL-3.0-only
//! Hardware H.264 / HEVC decode of Annex-B access units (Remote Play stream)
//! with VideoToolbox. Output pictures are NV12, IOSurface-backed and Metal
//! compatible, so they go straight into the GPU ingest pass with no copy.

use std::ffi::c_void;
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime, CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets,
};
use objc2_core_video::{
    CVImageBuffer, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionSession, VTSessionSetProperty,
    kVTDecompressionPropertyKey_RealTime, kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
};
use pixel_core::fourcc;
use pixel_gpu::pixbuf::PixelBuffer;

use crate::clock::host_now;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum VideoCodec {
    #[serde(rename = "H.264")]
    H264,
    #[default]
    #[serde(rename = "HEVC")]
    Hevc,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::Hevc => "HEVC",
        }
    }
}

/// (picture, submitted host time, decoded host time, user time, tag)
pub type DecoderOutput = dyn Fn(PixelBuffer, f64, f64, f64, i64) + Send + Sync;

struct Session {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
}
unsafe impl Send for Session {}

pub struct H26xDecoder {
    pub codec: VideoCodec,
    state: Mutex<(Option<Session>, Vec<Vec<u8>>)>,
    output: Arc<DecoderOutput>,
    errors: Arc<AtomicUsize>,
}

/// Splits an Annex-B byte stream into NAL units (without start codes).
pub fn nal_units(data: &[u8]) -> Vec<Range<usize>> {
    let mut units = Vec::new();
    let n = data.len();
    let (mut i, mut start): (usize, Option<usize>) = (0, None);
    while i + 2 < n {
        if data[i] == 0 && data[i + 1] == 0 && (data[i + 2] == 1 || (i + 3 < n && data[i + 2] == 0 && data[i + 3] == 1)) {
            let sc = if data[i + 2] == 1 { 3 } else { 4 };
            if let Some(s) = start {
                let mut end = i;
                while end > s && data[end - 1] == 0 {
                    end -= 1; // trailing zero bytes
                }
                units.push(s..end);
            }
            i += sc;
            start = Some(i);
            continue;
        }
        i += 1;
    }
    if let Some(s) = start {
        if s < n {
            units.push(s..n);
        }
    }
    units
}

/// True when the access unit starts a clean picture (H.264 IDR, HEVC IRAP).
pub fn is_keyframe(data: &[u8], codec: VideoCodec) -> bool {
    nal_units(data).into_iter().filter(|u| !u.is_empty()).any(|u| {
        let b = data[u.start];
        match codec {
            VideoCodec::H264 => b & 0x1F == 5,
            VideoCodec::Hevc => (16..=21).contains(&((b >> 1) & 0x3F)),
        }
    })
}

impl H26xDecoder {
    pub fn new(codec: VideoCodec, output: Arc<DecoderOutput>) -> Self {
        Self { codec, state: Mutex::new((None, Vec::new())), output, errors: Arc::new(AtomicUsize::new(0)) }
    }

    pub fn decode_errors(&self) -> usize {
        self.errors.load(Ordering::Relaxed)
    }

    pub fn invalidate(&self) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.0.take() {
            unsafe {
                s.session.wait_for_asynchronous_frames();
                s.session.invalidate();
            }
        }
    }

    fn nal_type(&self, b: u8) -> u8 {
        match self.codec {
            VideoCodec::H264 => b & 0x1F,
            VideoCodec::Hevc => (b >> 1) & 0x3F,
        }
    }

    fn is_parameter_set(&self, t: u8) -> bool {
        match self.codec {
            VideoCodec::H264 => t == 7 || t == 8,
            VideoCodec::Hevc => (32..=34).contains(&t),
        }
    }

    /// Decodes one access unit. `user_time` and `tag` are echoed to the output.
    pub fn decode(&self, bytes: &[u8], user_time: f64, tag: i64) -> bool {
        let mut params: Vec<Vec<u8>> = Vec::new();
        let mut avcc: Vec<u8> = Vec::with_capacity(bytes.len() + 16);
        for u in nal_units(bytes).into_iter().filter(|u| !u.is_empty()) {
            if self.is_parameter_set(self.nal_type(bytes[u.start])) {
                params.push(bytes[u].to_vec());
            } else {
                avcc.extend_from_slice(&(u.len() as u32).to_be_bytes());
                avcc.extend_from_slice(&bytes[u]);
            }
        }
        let mut st = self.state.lock().unwrap();
        if !params.is_empty() && params != st.1 {
            st.1 = params.clone();
            if let Some(s) = st.0.take() {
                unsafe {
                    s.session.wait_for_asynchronous_frames();
                    s.session.invalidate();
                }
            }
            match self.rebuild(&st.1) {
                Some(s) => st.0 = Some(s),
                None => {
                    self.errors.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
            }
        }
        let Some(sess) = st.0.as_ref() else { return !params.is_empty() };
        if avcc.is_empty() {
            return !params.is_empty();
        }
        unsafe {
            let len = avcc.len();
            let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
            if CMBlockBuffer::create_with_memory_block(
                None,
                std::ptr::null_mut(),
                len,
                None,
                std::ptr::null(),
                0,
                len,
                0,
                NonNull::from(&mut block),
            ) != 0
                || block.is_null()
            {
                return false;
            }
            let block = CFRetained::from_raw(NonNull::new_unchecked(block));
            CMBlockBuffer::replace_data_bytes(NonNull::new_unchecked(avcc.as_mut_ptr() as *mut c_void), &block, 0, len);
            let mut sample: *mut CMSampleBuffer = std::ptr::null_mut();
            let size = len;
            if CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&sess.format),
                1,
                0,
                std::ptr::null(),
                1,
                &size,
                NonNull::from(&mut sample),
            ) != 0
                || sample.is_null()
            {
                return false;
            }
            let sample = CFRetained::from_raw(NonNull::new_unchecked(sample));
            let submitted = host_now();
            let (output, errors) = (self.output.clone(), self.errors.clone());
            let handler = RcBlock::new(
                move |status: i32, _f: VTDecodeInfoFlags, image: *mut CVImageBuffer, _pts: CMTime, _dur: CMTime| {
                    if status != 0 || image.is_null() {
                        let n = errors.fetch_add(1, Ordering::Relaxed) + 1;
                        if n <= 5 {
                            eprintln!("[pixel] decode error {status}");
                        }
                        return;
                    }
                    let pb = PixelBuffer(CFRetained::retain(NonNull::new_unchecked(image)));
                    output(pb, submitted, host_now(), user_time, tag);
                },
            );
            let mut info = VTDecodeInfoFlags(0);
            let st = sess.session.decode_frame_with_output_handler(
                &sample,
                VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression,
                &mut info,
                RcBlock::as_ptr(&handler),
            );
            if st != 0 {
                self.errors.fetch_add(1, Ordering::Relaxed);
            }
            st == 0
        }
    }

    fn rebuild(&self, sets: &[Vec<u8>]) -> Option<Session> {
        let ptrs: Vec<NonNull<u8>> = sets.iter().map(|d| NonNull::new(d.as_ptr() as *mut u8).unwrap()).collect();
        let sizes: Vec<usize> = sets.iter().map(Vec::len).collect();
        let mut desc: *const CMFormatDescription = std::ptr::null();
        let st = unsafe {
            let p = NonNull::new(ptrs.as_ptr() as *mut NonNull<u8>).unwrap();
            let s = NonNull::new(sizes.as_ptr() as *mut usize).unwrap();
            match self.codec {
                VideoCodec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(None, ptrs.len(), p, s, 4, NonNull::from(&mut desc)),
                VideoCodec::Hevc => {
                    CMVideoFormatDescriptionCreateFromHEVCParameterSets(None, ptrs.len(), p, s, 4, None, NonNull::from(&mut desc))
                }
            }
        };
        if st != 0 || desc.is_null() {
            eprintln!("[pixel] {} format description failed: {st}, {} parameter sets", self.codec.label(), sets.len());
            return None;
        }
        let format = unsafe { CFRetained::from_raw(NonNull::new_unchecked(desc as *mut CMFormatDescription)) };
        let empty: CFRetained<CFDictionary<CFType, CFType>> = CFDictionary::from_slices(&[], &[]);
        let nv12 = CFNumber::new_i64(fourcc::NV12_VIDEO as i64);
        let attrs: CFRetained<CFDictionary<CFType, CFType>> = unsafe {
            CFDictionary::from_slices(
                &[
                    kCVPixelBufferPixelFormatTypeKey.as_ref(),
                    kCVPixelBufferIOSurfacePropertiesKey.as_ref(),
                    kCVPixelBufferMetalCompatibilityKey.as_ref(),
                ],
                &[nv12.as_ref(), empty.as_ref(), CFBoolean::new(true).as_ref()],
            )
        };
        let spec: CFRetained<CFDictionary<CFType, CFType>> = unsafe {
            CFDictionary::from_slices(
                &[kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder.as_ref()],
                &[CFBoolean::new(true).as_ref()],
            )
        };
        let mut s: *mut VTDecompressionSession = std::ptr::null_mut();
        let r = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                Some(spec.as_opaque()),
                Some(attrs.as_opaque()),
                std::ptr::null(),
                NonNull::from(&mut s),
            )
        };
        if r != 0 || s.is_null() {
            eprintln!("[pixel] decoder create failed: {r}");
            return None;
        }
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(s)) };
        unsafe {
            VTSessionSetProperty(session.as_ref(), kVTDecompressionPropertyKey_RealTime, Some(CFBoolean::new(true).as_ref()));
        }
        eprintln!("[pixel] {} decoder ready ({} parameter sets)", self.codec.label(), sets.len());
        Some(Session { session, format })
    }
}

impl Drop for H26xDecoder {
    fn drop(&mut self) {
        self.invalidate();
    }
}
