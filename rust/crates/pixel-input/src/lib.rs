// SPDX-License-Identifier: GPL-3.0-only
#![allow(deprecated, unused_unsafe)]
//! Input backends: synthetic test pattern and video files, HDMI capture
//! cards, PlayStation Remote Play (chiaki-ng), and the PSN web services the
//! app uses (presence, library, Store details, console commands).
//!
//! Rust port of the Swift `PixelInput` target. Providers are thread-based:
//! `start` blocks until the source runs (call it off the UI thread), frames
//! arrive on provider-owned threads through a [`FrameSink`].

pub mod audio;
pub mod capture;
pub mod catalog;
pub mod clock;
pub mod decoder;
pub mod discovery;
pub mod feedback;
pub mod file;
pub mod gamepad;
pub mod keyboard;
pub mod keychain;
pub mod network;
pub mod psn;
pub mod remoteplay;
pub(crate) mod util;

use std::any::Any;
use std::sync::{Arc, Mutex, Weak};

pub use clock::host_now;
pub use pixel_core::{
    FrameInfo, InputEndpoint, ProviderError, ProviderState, SourceDiagnostics, SourceKind, VideoFormat,
};
pub use pixel_gpu::pixbuf::PixelBuffer;

/// One decoded picture from any backend (IOSurface-backed, Metal compatible).
#[derive(Clone)]
pub struct VideoFrame {
    pub pixel_buffer: PixelBuffer,
    pub info: FrameInfo,
}

/// Receives frames on a provider-owned thread. Must return fast.
pub trait FrameSink: Send + Sync {
    fn on_frame(&self, source: SourceKind, frame: VideoFrame);
    fn on_state(&self, source: SourceKind, state: ProviderState);
    fn on_format(&self, source: SourceKind, format: VideoFormat);
}

/// Common contract of every input backend.
pub trait VideoInputProvider: Send + Sync {
    fn kind(&self) -> SourceKind;
    fn state(&self) -> ProviderState;
    fn format(&self) -> Option<VideoFormat>;
    fn diagnostics(&self) -> SourceDiagnostics;
    fn set_sink(&self, sink: Option<Weak<dyn FrameSink>>);
    /// Endpoints this backend can open right now (may block briefly: discovery).
    fn endpoints(&self) -> Vec<InputEndpoint>;
    /// Blocks until the source is running or failed to start.
    fn start(&self, endpoint: &InputEndpoint) -> Result<(), ProviderError>;
    fn stop(&self);
    fn as_any(&self) -> &dyn Any;
}

/// State, format, diagnostics and sink shared by every provider.
pub struct ProviderCore {
    pub kind: SourceKind,
    state: Mutex<ProviderState>,
    format: Mutex<Option<VideoFormat>>,
    pub diag: Mutex<SourceDiagnostics>,
    sink: Mutex<Option<Weak<dyn FrameSink>>>,
    /// Do not forward state changes to the sink (Remote Play controls link).
    pub quiet: std::sync::atomic::AtomicBool,
}

impl ProviderCore {
    pub fn new(kind: SourceKind) -> Self {
        Self {
            kind,
            state: Mutex::new(ProviderState::Idle),
            format: Mutex::new(None),
            diag: Mutex::new(SourceDiagnostics::default()),
            sink: Mutex::new(None),
            quiet: Default::default(),
        }
    }

    pub fn sink(&self) -> Option<Arc<dyn FrameSink>> {
        self.sink.lock().unwrap().as_ref().and_then(Weak::upgrade)
    }

    pub fn set_sink(&self, s: Option<Weak<dyn FrameSink>>) {
        *self.sink.lock().unwrap() = s;
    }

    pub fn state(&self) -> ProviderState {
        self.state.lock().unwrap().clone()
    }

    pub fn set_state(&self, s: ProviderState) {
        *self.state.lock().unwrap() = s.clone();
        if self.quiet.load(std::sync::atomic::Ordering::Relaxed) {
            eprintln!("[pixel] {:?} link: {}", self.kind, s.label());
            return;
        }
        if let Some(k) = self.sink() {
            k.on_state(self.kind, s);
        }
    }

    pub fn format(&self) -> Option<VideoFormat> {
        *self.format.lock().unwrap()
    }

    pub fn set_format(&self, f: VideoFormat) {
        *self.format.lock().unwrap() = Some(f);
        if let Some(k) = self.sink() {
            k.on_format(self.kind, f);
        }
    }

    pub fn emit(&self, frame: VideoFrame) {
        self.diag.lock().unwrap().frames_received += 1;
        if let Some(k) = self.sink() {
            k.on_frame(self.kind, frame);
        }
    }

    pub fn diagnostics(&self) -> SourceDiagnostics {
        self.diag.lock().unwrap().clone()
    }

    pub fn record_error(&self, e: impl Into<String>) {
        self.diag.lock().unwrap().record_error(e);
    }
}

/// Stop flag + join handle for a provider's worker thread.
#[derive(Default)]
pub struct Worker {
    stop: Mutex<Arc<std::sync::atomic::AtomicBool>>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Worker {
    pub fn spawn(&self, name: &str, f: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) + Send + 'static) {
        self.join();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *self.stop.lock().unwrap() = stop.clone();
        let h = std::thread::Builder::new().name(name.into()).spawn(move || f(stop)).expect("thread");
        *self.handle.lock().unwrap() = Some(h);
    }

    pub fn join(&self) {
        self.stop.lock().unwrap().store(true, std::sync::atomic::Ordering::SeqCst);
        let h = self.handle.lock().unwrap().take();
        if let Some(h) = h {
            if h.thread().id() != std::thread::current().id() {
                let _ = h.join();
            }
        }
    }
}

/// Sleeps until host time `t`, waking early when `stop` is set.
/// Coarse sleeps until 2 ms before `t`, then a precise Mach wait (plain
/// sleeps are coalesced by the kernel and overshoot by several ms, which
/// showed up as transport delay and planner latency).
pub fn sleep_until(t: f64, stop: &std::sync::atomic::AtomicBool) {
    unsafe extern "C" {
        fn mach_wait_until(deadline: u64) -> i32;
    }
    loop {
        let d = t - host_now();
        if d <= 0.0 || stop.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if d <= 0.002 {
            unsafe { mach_wait_until(clock::host_ticks_from_seconds(t)) };
            return;
        }
        std::thread::sleep(std::time::Duration::from_secs_f64((d - 0.002).min(0.05)));
    }
}

pub(crate) fn perr(s: impl Into<String>) -> ProviderError {
    ProviderError(s.into())
}

/// Thread quality of service (Apple's scheduler: performance cores and
/// prompt wake-ups for interactive work, like Swift's `.userInteractive`).
#[derive(Clone, Copy, Debug)]
pub enum Qos {
    UserInteractive = 0x21,
    UserInitiated = 0x19,
}

/// Sets the calling thread's QoS class.
pub fn set_thread_qos(q: Qos) {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    unsafe { pthread_set_qos_class_self_np(q as u32, 0) };
}
