// SPDX-License-Identifier: GPL-3.0-only
//! HDMI capture cards (UVC / USB Video Class devices such as Elgato HD60 X,
//! AVerMedia Live Gamer, generic MS2130 dongles) through AVFoundation.
//!
//! HDCP: protected HDMI content is not decrypted. A PS5 must have
//! Settings > System > HDMI > "Enable HDCP" turned off for capture cards to
//! receive a picture; Pixel does nothing to bypass HDCP.

use std::any::Any;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession,
    AVCaptureDeviceFormat, AVCaptureDeviceInput, AVCaptureDevicePosition, AVCaptureDeviceTypeBuiltInWideAngleCamera,
    AVCaptureDeviceTypeContinuityCamera, AVCaptureDeviceTypeExternal, AVCaptureDeviceWasConnectedNotification,
    AVCaptureDeviceWasDisconnectedNotification, AVCaptureOutput, AVCaptureSession, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetDimensions};
use objc2_core_video::{kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey};
use objc2_foundation::{NSArray, NSNotification, NSNotificationCenter, NSString};
use pixel_core::{FrameInfo, FrameTimestamp, MediaTime, PixelLayout, fourcc};
use pixel_gpu::pixbuf::PixelBuffer;

use crate::clock::{host_now, host_seconds};
use crate::util::{dict, ns, num_bool, num_u32};
use crate::{
    FrameSink, InputEndpoint, ProviderCore, ProviderError, ProviderState, SourceDiagnostics, SourceKind, VideoFormat,
    VideoFrame, VideoInputProvider, perr,
};

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRequest {
    pub width: i32,
    pub height: i32,
    pub max_frame_rate: f64,
}

impl Default for CaptureRequest {
    fn default() -> Self {
        Self { width: 1920, height: 1080, max_frame_rate: 60.0 }
    }
}

const DENIED: &str = "Camera access denied. Allow Pixel in System Settings > Privacy & Security > Camera.";

/// Shared with the delegate (runs on the capture output queue).
struct Shared {
    core: Arc<ProviderCore>,
    session: Mutex<Option<Retained<AVCaptureSession>>>,
    sequence: AtomicU64,
    last_size: Mutex<(usize, usize)>,
}
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PixelCaptureDelegate"]
    #[ivars = Arc<Shared>]
    struct CaptureDelegate;

    unsafe impl NSObjectProtocol for CaptureDelegate {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for CaptureDelegate {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(&self, _o: &AVCaptureOutput, sb: &CMSampleBuffer, _c: &AVCaptureConnection) {
            self.ivars().frame(sb);
        }

        #[unsafe(method(captureOutput:didDropSampleBuffer:fromConnection:))]
        fn did_drop(&self, _o: &AVCaptureOutput, _sb: &CMSampleBuffer, _c: &AVCaptureConnection) {
            self.ivars().core.diag.lock().unwrap().frames_dropped_by_source += 1;
        }
    }
);

impl CaptureDelegate {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        unsafe { msg_send![super(this), init] }
    }
}

impl Shared {
    fn frame(&self, sb: &CMSampleBuffer) {
        let Some(img) = (unsafe { sb.image_buffer() }) else { return };
        let arrival = host_now();
        let pts = unsafe { sb.presentation_time_stamp() };
        let clock = self.session.lock().unwrap().as_ref().and_then(|s| unsafe { s.synchronizationClock() });
        let host = host_seconds(pts, clock.as_deref());
        let pb = PixelBuffer(img);
        let (w, h) = (pb.width(), pb.height());
        {
            let mut last = self.last_size.lock().unwrap();
            if *last != (w, h) {
                *last = (w, h);
                if let Some(mut f) = self.core.format() {
                    if f.width as usize != w || f.height as usize != h {
                        f.width = w as u32;
                        f.height = h as u32;
                        self.core.set_format(f);
                    }
                }
            }
        }
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        self.core.emit(VideoFrame {
            pixel_buffer: pb,
            info: FrameInfo {
                timestamp: FrameTimestamp {
                    presentation: MediaTime::new(pts.value, pts.timescale),
                    host_time: host.min(arrival),
                    arrival,
                },
                sequence: seq,
                lost_before: 0,
                source: SourceKind::CaptureCard,
            },
        });
    }
}

struct Observers(Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>);
unsafe impl Send for Observers {}

pub struct CaptureCardProvider {
    shared: Arc<Shared>,
    pub request: Mutex<CaptureRequest>,
    device_id: Arc<Mutex<Option<String>>>,
    delegate: Mutex<Option<DelegateBox>>,
    observers: Mutex<Observers>,
    output_queue: dispatch2::DispatchRetained<DispatchQueue>,
}

#[allow(dead_code)] // keeps the delegate alive
struct DelegateBox(Retained<CaptureDelegate>);
unsafe impl Send for DelegateBox {}

unsafe impl Send for CaptureCardProvider {}
unsafe impl Sync for CaptureCardProvider {}

impl Default for CaptureCardProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn discovery() -> Retained<AVCaptureDeviceDiscoverySession> {
    unsafe {
        let types = NSArray::from_slice(&[
            AVCaptureDeviceTypeExternal,
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
            AVCaptureDeviceTypeContinuityCamera,
        ]);
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
            &types,
            AVMediaTypeVideo,
            AVCaptureDevicePosition::Unspecified,
        )
    }
}

fn dims(f: &AVCaptureDeviceFormat) -> (i32, i32) {
    let d = unsafe { CMVideoFormatDescriptionGetDimensions(&f.formatDescription()) };
    (d.width, d.height)
}

fn max_fps(f: &AVCaptureDeviceFormat, limit: f64) -> f64 {
    unsafe { f.videoSupportedFrameRateRanges() }
        .iter()
        .map(|r| unsafe { r.maxFrameRate() })
        .filter(|&r| r <= limit)
        .fold(0.0, f64::max)
}

fn is_external(d: &AVCaptureDevice) -> bool {
    unsafe { d.deviceType().isEqualToString(AVCaptureDeviceTypeExternal) }
}

/// Picks the format closest to the request (exact size, then highest fps <= max, then 420v).
fn best_format(device: &AVCaptureDevice, req: CaptureRequest) -> Option<(Retained<AVCaptureDeviceFormat>, f64)> {
    let mut best: Option<(Retained<AVCaptureDeviceFormat>, f64, i64)> = None;
    for f in unsafe { device.formats() }.iter() {
        let (w, h) = dims(&f);
        let sub = unsafe { objc2_core_media::CMFormatDescriptionGetMediaSubType(&f.formatDescription()) };
        let fps = max_fps(&f, req.max_frame_rate + 0.5);
        if fps <= 0.0 {
            continue;
        }
        let penalty = ((w - req.width).abs() + (h - req.height).abs()) as i64;
        let score = penalty * 1000 - (fps * 10.0) as i64 - if sub == fourcc::NV12_VIDEO { 1 } else { 0 };
        if best.as_ref().is_none_or(|b| score < b.2) {
            best = Some((f.clone(), fps, score));
        }
    }
    best.map(|b| (b.0, b.1))
}

impl CaptureCardProvider {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                core: Arc::new(ProviderCore::new(SourceKind::CaptureCard)),
                session: Mutex::new(None),
                sequence: AtomicU64::new(0),
                last_size: Mutex::new((0, 0)),
            }),
            request: Mutex::new(CaptureRequest::default()),
            device_id: Arc::new(Mutex::new(None)),
            delegate: Mutex::new(None),
            observers: Mutex::new(Observers(vec![])),
            output_queue: DispatchQueue::new("pixel.capture.output", DispatchQueueAttr::SERIAL),
        }
    }

    fn authorize() -> Result<(), ProviderError> {
        let video = unsafe { AVMediaTypeVideo }.ok_or_else(|| perr("AVFoundation unavailable"))?;
        match unsafe { AVCaptureDevice::authorizationStatusForMediaType(video) } {
            AVAuthorizationStatus::Authorized => Ok(()),
            AVAuthorizationStatus::NotDetermined => {
                let (tx, rx) = std::sync::mpsc::channel();
                let block = RcBlock::new(move |ok: objc2::runtime::Bool| {
                    let _ = tx.send(ok.as_bool());
                });
                unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &block) };
                if rx.recv().unwrap_or(false) { Ok(()) } else { Err(perr(DENIED)) }
            }
            _ => Err(perr(DENIED)),
        }
    }

    fn configure_and_run(&self) -> Result<(), ProviderError> {
        let id = self.device_id.lock().unwrap().clone().ok_or_else(|| perr("Capture device not found"))?;
        let device = unsafe { AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(&id)) }
            .ok_or_else(|| perr("Capture device not found"))?;
        let name = unsafe { device.localizedName() }.to_string();
        unsafe {
            let session = AVCaptureSession::new();
            session.beginConfiguration();
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|e| perr(e.localizedDescription().to_string()))?;
            if !session.canAddInput(&input) {
                return Err(perr(format!("Cannot use {name} as input")));
            }
            session.addInput(&input);
            let output = AVCaptureVideoDataOutput::new();
            let available: Vec<u32> = output.availableVideoCVPixelFormatTypes().iter().map(|n| n.unsignedIntValue()).collect();
            let pixel = PixelLayout::INGEST_FORMATS.iter().copied().find(|f| available.contains(f)).unwrap_or(fourcc::BGRA);
            let settings = dict(&[
                (ns(kCVPixelBufferPixelFormatTypeKey), num_u32(pixel)),
                (ns(kCVPixelBufferMetalCompatibilityKey), num_bool(true)),
            ]);
            output.setVideoSettings(Some(&settings));
            output.setAlwaysDiscardsLateVideoFrames(true); // never queue stale pictures
            let delegate = CaptureDelegate::new(self.shared.clone());
            output.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*delegate)), Some(&self.output_queue));
            *self.delegate.lock().unwrap() = Some(DelegateBox(delegate));
            if !session.canAddOutput(&output) {
                return Err(perr("Cannot add video output"));
            }
            session.addOutput(&output);
            session.commitConfiguration();

            let req = *self.request.lock().unwrap();
            let mut fps = 30.0;
            if let Some((fmt, rate)) = best_format(&device, req) {
                device.lockForConfiguration().map_err(|e| perr(e.localizedDescription().to_string()))?;
                device.setActiveFormat(&fmt);
                let d = CMTime::new(1000, (rate * 1000.0) as i32);
                device.setActiveVideoMinFrameDuration(d);
                device.setActiveVideoMaxFrameDuration(d);
                device.unlockForConfiguration();
                fps = rate;
            }
            let (w, h) = dims(&device.activeFormat());
            let fmt = VideoFormat {
                width: w as u32,
                height: h as u32,
                nominal_frame_rate: fps,
                layout: PixelLayout::from_pixel_format(pixel),
                is_hdr: false,
            };
            self.shared.core.set_format(fmt);
            session.startRunning();
            *self.shared.session.lock().unwrap() = Some(session);
            eprintln!("[pixel] capture started: {name} {fmt}");
        }
        self.shared.core.set_state(ProviderState::Running);
        Ok(())
    }

    fn install_observers(&self) {
        let center = unsafe { NSNotificationCenter::defaultCenter() };
        let mut obs = Vec::new();
        let device_of = |n: NonNull<NSNotification>| -> Option<String> {
            let obj = unsafe { n.as_ref().object() }?;
            let d = obj.downcast_ref::<AVCaptureDevice>()?;
            Some(unsafe { d.uniqueID() }.to_string())
        };
        // Disconnected: wait for it to return.
        {
            let (shared, id) = (self.shared.clone(), self.device_id.clone());
            let block = RcBlock::new(move |n: NonNull<NSNotification>| {
                if device_of(n) != *id.lock().unwrap() {
                    return;
                }
                shared.core.record_error("Device disconnected");
                shared.core.set_state(ProviderState::Interrupted("device disconnected — waiting for it to return".into()));
                if let Some(s) = shared.session.lock().unwrap().take() {
                    unsafe { s.stopRunning() };
                }
            });
            obs.push(unsafe {
                center.addObserverForName_object_queue_usingBlock(Some(AVCaptureDeviceWasDisconnectedNotification), None, None, &block)
            });
        }
        // Reconnected: start again.
        {
            let me = SendPtr(self as *const CaptureCardProvider);
            let id = self.device_id.clone();
            let block = RcBlock::new(move |n: NonNull<NSNotification>| {
                if device_of(n) != *id.lock().unwrap() {
                    return;
                }
                let me = &me;
                // SAFETY: observers are removed in `stop()` before the provider goes away.
                let p = unsafe { &*me.0 };
                if let Err(e) = p.configure_and_run() {
                    p.shared.core.record_error(format!("Reconnect failed: {}", e.0));
                    p.shared.core.set_state(ProviderState::Failed(e.0));
                }
            });
            obs.push(unsafe {
                center.addObserverForName_object_queue_usingBlock(Some(AVCaptureDeviceWasConnectedNotification), None, None, &block)
            });
        }
        self.observers.lock().unwrap().0 = obs;
    }
}

struct SendPtr(*const CaptureCardProvider);
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}

impl VideoInputProvider for CaptureCardProvider {
    fn kind(&self) -> SourceKind {
        SourceKind::CaptureCard
    }
    fn state(&self) -> ProviderState {
        self.shared.core.state()
    }
    fn format(&self) -> Option<VideoFormat> {
        self.shared.core.format()
    }
    fn diagnostics(&self) -> SourceDiagnostics {
        self.shared.core.diagnostics()
    }
    fn set_sink(&self, sink: Option<Weak<dyn FrameSink>>) {
        self.shared.core.set_sink(sink)
    }
    fn endpoints(&self) -> Vec<InputEndpoint> {
        let mut devices: Vec<Retained<AVCaptureDevice>> = unsafe { discovery().devices() }.iter().collect();
        devices.sort_by_key(|d| !is_external(d));
        devices
            .iter()
            .map(|d| unsafe {
                let top = d
                    .formats()
                    .iter()
                    .map(|f| {
                        let (w, h) = dims(&f);
                        (w, h, max_fps(&f, f64::MAX))
                    })
                    .max_by(|a, b| (a.0 * a.1, a.2).partial_cmp(&(b.0 * b.1, b.2)).unwrap());
                let best = top.map(|t| format!("{}x{}@{}", t.0, t.1, t.2.round() as i64)).unwrap_or_default();
                let kind = if is_external(d) { "External (USB/UVC)" } else { "Built-in camera" };
                InputEndpoint {
                    id: d.uniqueID().to_string(),
                    name: d.localizedName().to_string(),
                    detail: format!("{kind} · {} · up to {best}", d.manufacturer()),
                    kind: SourceKind::CaptureCard,
                }
            })
            .collect()
    }
    fn start(&self, endpoint: &InputEndpoint) -> Result<(), ProviderError> {
        self.stop();
        Self::authorize()?;
        self.shared.core.set_state(ProviderState::Connecting(endpoint.name.clone()));
        *self.device_id.lock().unwrap() = Some(endpoint.id.clone());
        self.install_observers();
        self.configure_and_run()
    }
    fn stop(&self) {
        if let Some(s) = self.shared.session.lock().unwrap().take() {
            unsafe { s.stopRunning() };
        }
        let center = unsafe { NSNotificationCenter::defaultCenter() };
        for o in self.observers.lock().unwrap().0.drain(..) {
            unsafe { center.removeObserver(o.as_ref()) };
        }
        *self.delegate.lock().unwrap() = None;
        self.shared.core.set_state(ProviderState::Idle);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
