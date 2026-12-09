// SPDX-License-Identifier: GPL-3.0-only
//! Test video / file input: decodes with AVAssetReader (VideoToolbox hardware
//! decode) and releases pictures in real time according to their timestamps,
//! so the engine sees a live-like source. Also hosts the synthetic test pattern.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use objc2::rc::Retained;
use objc2_av_foundation::{
    AVAsset, AVAssetReader, AVAssetReaderOutput, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetTrack,
    AVMediaTypeVideo, AVURLAsset,
};
use objc2_core_video::{kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey};
use objc2_foundation::{NSString, NSURL};
use pixel_core::{FrameInfo, FrameTimestamp, MediaTime, PixelLayout, SyntheticScene, fourcc};
use pixel_gpu::pixbuf::{PixelBuffer, PixelBufferPool, render_scene_into_pool};

use crate::audio::FileAudioPlayer;
use crate::clock::{cm_seconds, host_now};
use crate::util::{dict, empty_dict, ns, num_bool, num_u32};
use crate::{
    FrameSink, InputEndpoint, ProviderCore, ProviderError, ProviderState, SourceDiagnostics, SourceKind, VideoFormat,
    VideoFrame, VideoInputProvider, Worker, perr, sleep_until,
};

pub const TEST_PATTERN_ID: &str = "pixel:test-pattern";

/// Asset handles are used from one worker thread at a time.
struct AssetBox(Retained<AVAsset>, Retained<AVAssetTrack>);
unsafe impl Send for AssetBox {}

pub struct FileVideoProvider {
    core: Arc<ProviderCore>,
    worker: Worker,
    pub looping: AtomicBool,
    /// The file's audio, delayed by the engine's presentation latency.
    pub audio: Arc<FileAudioPlayer>,
    /// Synthetic scene: content rate and transport rate (60 with content 30 => repeats).
    pub pattern_rates: Mutex<(f64, f64)>,
}

impl Default for FileVideoProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FileVideoProvider {
    pub fn new() -> Self {
        Self {
            core: Arc::new(ProviderCore::new(SourceKind::File)),
            worker: Worker::default(),
            looping: AtomicBool::new(true),
            audio: Arc::new(FileAudioPlayer::new()),
            pattern_rates: Mutex::new((30.0, 60.0)),
        }
    }

    fn start_file(&self, path: &str) -> Result<(), ProviderError> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let asset: Retained<AVAsset> = unsafe { Retained::into_super(AVURLAsset::URLAssetWithURL_options(&url, None)) };
        let video = unsafe { AVMediaTypeVideo }.ok_or_else(|| perr("AVFoundation unavailable"))?;
        let track = unsafe { asset.tracksWithMediaType(video) }
            .firstObject()
            .ok_or_else(|| perr(format!("No video track in {}", path.rsplit('/').next().unwrap_or(path))))?;
        let size = unsafe { track.naturalSize() };
        let fps = unsafe { track.nominalFrameRate() } as f64;
        let fmt = VideoFormat {
            width: size.width as u32,
            height: size.height as u32,
            nominal_frame_rate: fps,
            layout: PixelLayout::Nv12VideoRange,
            is_hdr: false,
        };
        self.core.set_format(fmt);
        let (core, audio) = (self.core.clone(), self.audio.clone());
        let looping = self.looping.load(Ordering::Relaxed);
        let boxed = AssetBox(asset, track);
        self.worker.spawn("pixel.file", move |stop| play_loop(core, audio, boxed, fps, looping, stop));
        Ok(())
    }

    fn start_pattern(&self) {
        let fmt = VideoFormat {
            width: 1920,
            height: 1080,
            nominal_frame_rate: self.pattern_rates.lock().unwrap().1,
            layout: PixelLayout::Bgra8,
            is_hdr: false,
        };
        self.core.set_format(fmt);
        let core = self.core.clone();
        let (content_rate, transport) = *self.pattern_rates.lock().unwrap();
        self.worker.spawn("pixel.pattern", move |stop| {
            crate::set_thread_qos(crate::Qos::UserInitiated);
            let scene = SyntheticScene::new(1920, 1080, (24, -6), (-30, 12), 300, 7);
            let Ok(pool) = PixelBufferPool::new(1920, 1080, fourcc::BGRA, 6) else {
                core.set_state(ProviderState::Failed("pixel buffer pool".into()));
                return;
            };
            core.set_state(ProviderState::Running);
            let start = host_now() + 0.05;
            let mut n: i64 = 0;
            let mut seq = 0u64;
            let mut cached: Option<(i64, PixelBuffer)> = None;
            while !stop.load(Ordering::Relaxed) {
                let due = start + n as f64 / transport;
                sleep_until(due, &stop);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // Content advances at content_rate; the transport repeats pictures in between.
                let ci = (n as f64 * content_rate / transport).floor() as i64;
                let pb = match &cached {
                    Some((i, pb)) if *i == ci => pb.clone(),
                    _ => {
                        // Wrap the scene every 8 s so the object stays on screen.
                        let Ok(pb) = render_scene_into_pool(&scene, (ci % (content_rate as i64 * 8)) as f64, &pool) else {
                            n += 1;
                            continue;
                        };
                        cached = Some((ci, pb.clone()));
                        pb
                    }
                };
                seq += 1;
                let now = host_now();
                core.emit(VideoFrame {
                    pixel_buffer: pb,
                    info: FrameInfo {
                        timestamp: FrameTimestamp {
                            presentation: MediaTime::new(n, transport as i32),
                            host_time: due,
                            arrival: now.max(due),
                        },
                        sequence: seq,
                        lost_before: 0,
                        source: SourceKind::File,
                    },
                });
                n += 1;
            }
            core.set_state(ProviderState::Idle);
        });
    }
}

fn play_loop(core: Arc<ProviderCore>, audio: Arc<FileAudioPlayer>, asset: AssetBox, fps: f64, looping: bool, stop: Arc<AtomicBool>) {
    let AssetBox(asset, track) = asset;
    crate::set_thread_qos(crate::Qos::UserInitiated);
    core.set_state(ProviderState::Running);
    let mut host_base = host_now() + 0.05;
    let mut first_pass = true;
    let mut seq = 0u64;
    loop {
        let r: Result<(), ProviderError> = (|| {
            let reader = unsafe { AVAssetReader::assetReaderWithAsset_error(&asset) }
                .map_err(|e| perr(e.localizedDescription().to_string()))?;
            let settings = dict(&[
                (ns(unsafe { kCVPixelBufferPixelFormatTypeKey }), num_u32(fourcc::NV12_VIDEO)),
                (ns(unsafe { kCVPixelBufferIOSurfacePropertiesKey }), empty_dict()),
                (ns(unsafe { kCVPixelBufferMetalCompatibilityKey }), num_bool(true)),
            ]);
            let out = unsafe { AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, Some(&settings)) };
            unsafe {
                out.setAlwaysCopiesSampleData(false);
                reader.addOutput(&out);
            }
            if !unsafe { reader.startReading() } {
                return Err(perr("cannot read file"));
            }
            let out: &AVAssetReaderOutput = &out;
            let mut first_pts: Option<f64> = None;
            let mut last_host = host_base;
            while !stop.load(Ordering::Relaxed) {
                let Some(sb) = (unsafe { out.copyNextSampleBuffer() }) else { break };
                let Some(img) = (unsafe { sb.image_buffer() }) else { continue };
                let pts_t = unsafe { sb.presentation_time_stamp() };
                let pts = cm_seconds(pts_t);
                let fp = *first_pts.get_or_insert_with(|| {
                    // Loop passes follow the previous pass's audio; the first one starts fresh.
                    audio.play(&asset, pts, host_base, first_pass);
                    first_pass = false;
                    pts
                });
                let due = host_base + (pts - fp);
                sleep_until(due, &stop);
                let now = host_now();
                if now - due > 0.25 {
                    // stalled (debugger, sleep): re-anchor
                    host_base += now - due;
                    audio.play(&asset, pts, host_base + (pts - fp), true);
                }
                seq += 1;
                last_host = due;
                core.emit(VideoFrame {
                    pixel_buffer: PixelBuffer(img),
                    info: FrameInfo {
                        timestamp: FrameTimestamp {
                            presentation: MediaTime::new(pts_t.value, pts_t.timescale),
                            host_time: due,
                            arrival: now.max(due),
                        },
                        sequence: seq,
                        lost_before: 0,
                        source: SourceKind::File,
                    },
                });
            }
            if unsafe { reader.status() } == AVAssetReaderStatus::Failed {
                return Err(perr("decode failed"));
            }
            unsafe { reader.cancelReading() };
            host_base = last_host + 1.0 / fps.max(1.0);
            Ok(())
        })();
        if let Err(e) = r {
            core.record_error(e.0.clone());
            core.set_state(ProviderState::Failed(e.0));
            return;
        }
        if !looping || stop.load(Ordering::Relaxed) {
            break;
        }
    }
    core.set_state(ProviderState::Idle);
}

impl VideoInputProvider for FileVideoProvider {
    fn kind(&self) -> SourceKind {
        SourceKind::File
    }
    fn state(&self) -> ProviderState {
        self.core.state()
    }
    fn format(&self) -> Option<VideoFormat> {
        self.core.format()
    }
    fn diagnostics(&self) -> SourceDiagnostics {
        self.core.diagnostics()
    }
    fn set_sink(&self, sink: Option<Weak<dyn FrameSink>>) {
        self.core.set_sink(sink)
    }
    fn endpoints(&self) -> Vec<InputEndpoint> {
        vec![InputEndpoint {
            id: TEST_PATTERN_ID.into(),
            name: "Synthetic test pattern".into(),
            detail: "1080p moving scene, 30 fps content in a 60 Hz transport (exercises repeat removal)".into(),
            kind: SourceKind::File,
        }]
    }
    fn start(&self, endpoint: &InputEndpoint) -> Result<(), ProviderError> {
        self.stop();
        self.core.set_state(ProviderState::Connecting(endpoint.name.clone()));
        if endpoint.id == TEST_PATTERN_ID {
            self.start_pattern();
            Ok(())
        } else {
            self.start_file(&endpoint.id)
        }
    }
    fn stop(&self) {
        self.worker.join();
        self.audio.stop();
        self.core.set_state(ProviderState::Idle);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
