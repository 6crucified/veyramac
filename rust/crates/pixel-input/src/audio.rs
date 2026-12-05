// SPDX-License-Identifier: GPL-3.0-only
//! Audio output on the host clock.
//!
//! * `FileAudioPlayer`: a second AVAssetReader (independent of the video
//!   reader, so neither stalls the other) decodes a file's audio to float PCM,
//!   streamed ~1 s ahead into an AVAudioPlayerNode. The first buffer of a run
//!   is scheduled at a host time on the clock the video pictures are released
//!   on, plus `target_delay` (the engine's presentation latency). When that
//!   latency moves by more than 30 ms the run is re-anchored.
//! * `RemotePlayAudio`: Opus packets -> AVAudioConverter -> AVAudioPlayerNode,
//!   held back by the same video latency.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, ClassType, Message};
use objc2_av_foundation::{
    AVAsset, AVAssetReader, AVAssetReaderAudioMixOutput, AVAssetReaderOutput, AVMediaTypeAudio,
};
use objc2_avf_audio::{
    AVAudioMixing, AVFormatIDKey, AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey,
    AVLinearPCMIsNonInterleaved, AVNumberOfChannelsKey, AVSampleRateKey,
    AVAudioCompressedBuffer, AVAudioConverter, AVAudioConverterInputStatus, AVAudioEngine, AVAudioFormat,
    AVAudioPCMBuffer, AVAudioPlayerNode, AVAudioPlayerNodeBufferOptions, AVAudioTime,
};
use objc2_core_audio_types::{AudioStreamPacketDescription, kAudioFormatLinearPCM, kAudioFormatOpus};
use objc2_core_media::{CMTime, CMTimeRange};

use crate::clock::{host_now, host_ticks_from_seconds};
use crate::util::{dict, num_bool, num_f64, num_u32};

/// AVAudioEngine objects are driven from one thread at a time here.
struct Out {
    engine: Retained<AVAudioEngine>,
    player: Retained<AVAudioPlayerNode>,
}
unsafe impl Send for Out {}
unsafe impl Sync for Out {}

impl Out {
    fn new(format: Option<&AVAudioFormat>) -> Self {
        let engine = unsafe { AVAudioEngine::new() };
        let player = unsafe { AVAudioPlayerNode::new() };
        unsafe {
            engine.attachNode(&player);
            if let Some(f) = format {
                engine.connect_to_format(&player, &engine.mainMixerNode(), Some(f));
            }
        }
        Self { engine, player }
    }

    fn ensure_running(&self) -> bool {
        unsafe {
            if !self.engine.isRunning() && self.engine.startAndReturnError().is_err() {
                return false;
            }
            if !self.player.isPlaying() {
                self.player.play();
            }
        }
        true
    }

    fn stop(&self) {
        unsafe {
            self.player.stop();
            self.engine.stop();
        }
    }
}

fn pcm_format(rate: f64, channels: u32) -> Retained<AVAudioFormat> {
    unsafe { AVAudioFormat::initStandardFormatWithSampleRate_channels(AVAudioFormat::alloc(), rate, channels) }
        .expect("audio format")
}

// ---- file audio

pub struct FileAudioPlayer {
    out: Out,
    format: Retained<AVAudioFormat>,
    generation: Arc<AtomicU64>,
    /// Seconds the audio is held back (set from the engine's video latency).
    delay: Arc<Mutex<f64>>,
}

unsafe impl Send for FileAudioPlayer {}
unsafe impl Sync for FileAudioPlayer {}

struct AssetRef(Retained<AVAsset>);
unsafe impl Send for AssetRef {}

impl Default for FileAudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl FileAudioPlayer {
    pub fn new() -> Self {
        let format = pcm_format(48_000.0, 2);
        Self { out: Out::new(Some(&format)), format, generation: Arc::new(AtomicU64::new(0)), delay: Arc::new(Mutex::new(0.07)) }
    }

    pub fn target_delay(&self) -> f64 {
        *self.delay.lock().unwrap()
    }

    pub fn set_target_delay(&self, d: f64) {
        *self.delay.lock().unwrap() = d;
    }

    pub fn set_volume(&self, v: f32) {
        unsafe { self.out.player.setVolume(v) };
    }

    /// Plays `asset`'s audio so that media time `anchor_pts` (seconds) is heard
    /// at host time `anchor_host` + `target_delay`. `flush` drops what is still
    /// queued (seek, re-anchor); without it the new run follows the old one.
    pub fn play(&self, asset: &AVAsset, anchor_pts: f64, anchor_host: f64, flush: bool) {
        let gen_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if flush {
            unsafe { self.out.player.stop() };
        }
        let asset = AssetRef(asset.retain());
        let me = SelfRef(self as *const FileAudioPlayer);
        std::thread::Builder::new()
            .name("pixel.file-audio".into())
            .spawn(move || {
                let me = me;
                let asset = asset;
                // SAFETY: the player outlives its threads: `stop()` bumps the
                // generation and every thread exits at its next check; the
                // provider owns the player for the app's lifetime.
                unsafe { &*me.0 }.run(&asset.0, anchor_pts, anchor_pts, anchor_host, gen_id);
            })
            .ok();
    }

    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.out.stop();
    }

    fn current(&self, g: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == g
    }

    fn run(&self, asset: &AVAsset, start: f64, anchor_pts: f64, anchor_host: f64, g: u64) {
        let Some(audio_type) = (unsafe { AVMediaTypeAudio }) else { return };
        let tracks = unsafe { asset.tracksWithMediaType(audio_type) };
        if tracks.count() == 0 {
            return;
        }
        let rate = unsafe { self.format.sampleRate() };
        let mut from = start;
        while self.current(g) {
            let Ok(reader) = (unsafe { AVAssetReader::assetReaderWithAsset_error(asset) }) else { return };
            unsafe {
                reader.setTimeRange(CMTimeRange {
                    start: CMTime::new((from * 48_000.0) as i64, 48_000),
                    duration: objc2_core_media::kCMTimePositiveInfinity,
                })
            };
            let settings = dict(&[
                (unsafe { AVFormatIDKey }.unwrap(), num_u32(kAudioFormatLinearPCM)),
                (unsafe { AVSampleRateKey }.unwrap(), num_f64(rate)),
                (unsafe { AVNumberOfChannelsKey }.unwrap(), num_u32(2)),
                (unsafe { AVLinearPCMBitDepthKey }.unwrap(), num_u32(32)),
                (unsafe { AVLinearPCMIsFloatKey }.unwrap(), num_bool(true)),
                (unsafe { AVLinearPCMIsNonInterleaved }.unwrap(), num_bool(true)),
                (unsafe { AVLinearPCMIsBigEndianKey }.unwrap(), num_bool(false)),
            ]);
            let out = unsafe { AVAssetReaderAudioMixOutput::assetReaderAudioMixOutputWithAudioTracks_audioSettings(&tracks, Some(&settings)) };
            unsafe { out.setAlwaysCopiesSampleData(false) };
            if !unsafe { reader.canAddOutput(&out) } {
                return;
            }
            unsafe { reader.addOutput(&out) };
            if !unsafe { reader.startReading() } || !self.out.ensure_running() {
                return;
            }
            let out: &AVAssetReaderOutput = &out;
            let delay = self.target_delay();
            let mut first = true;
            #[allow(unused_assignments)]
            let mut queued_until = anchor_host + delay;
            let mut reanchor: Option<f64> = None;
            while self.current(g) {
                let Some(sb) = (unsafe { out.copyNextSampleBuffer() }) else { break };
                let pts = crate::clock::cm_seconds(unsafe { sb.presentation_time_stamp() });
                let frames = unsafe { sb.num_samples() };
                if frames <= 0 {
                    continue;
                }
                let Some(buf) = (unsafe { AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), &self.format, frames as u32) })
                else {
                    continue;
                };
                unsafe { buf.setFrameLength(frames as u32) };
                let list = unsafe { buf.mutableAudioBufferList() };
                if unsafe { sb.copy_pcm_data_into_audio_buffer_list(0, frames as i32, list) } != 0 {
                    continue;
                }
                let due = anchor_host + delay + (pts - anchor_pts);
                unsafe {
                    if first {
                        if due < host_now() - 0.02 {
                            continue; // already late: skip to the present
                        }
                        let at = AVAudioTime::timeWithHostTime(host_ticks_from_seconds(due));
                        self.out.player.scheduleBuffer_atTime_options_completionHandler(
                            &buf,
                            Some(&at),
                            AVAudioPlayerNodeBufferOptions(0),
                            std::ptr::null_mut(),
                        );
                        first = false;
                    } else {
                        self.out.player.scheduleBuffer_completionHandler(&buf, std::ptr::null_mut());
                    }
                }
                queued_until = due + frames as f64 / rate;
                // Stay about one second ahead; check the video latency meanwhile.
                while self.current(g) && queued_until - host_now() > 1.0 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                if (self.target_delay() - delay).abs() > 0.03 {
                    // Re-anchor: resume at what is being heard now, with the new delay.
                    let heard = anchor_pts + (host_now() - anchor_host - delay);
                    reanchor = Some(heard.max(from));
                    break;
                }
            }
            unsafe { reader.cancelReading() };
            let Some(r) = reanchor.filter(|_| self.current(g)) else { return };
            unsafe { self.out.player.stop() };
            from = r;
        }
    }
}

struct SelfRef(*const FileAudioPlayer);
unsafe impl Send for SelfRef {}

// ---- Remote Play audio

struct OpusState {
    converter: Retained<AVAudioConverter>,
    opus: Retained<AVAudioFormat>,
    pcm: Retained<AVAudioFormat>,
    frame_size: u32,
    scheduled: i64,
}

pub struct RemotePlayAudio {
    out: Mutex<Option<Out>>,
    state: Mutex<Option<OpusState>>,
    /// Desired audio delay (seconds), set from the engine's video latency.
    pub target_delay: Mutex<f64>,
    pub dropped_packets: AtomicU64,
    volume: Mutex<f32>,
}

unsafe impl Send for RemotePlayAudio {}
unsafe impl Sync for RemotePlayAudio {}

impl Default for RemotePlayAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl RemotePlayAudio {
    pub fn new() -> Self {
        Self {
            out: Mutex::new(None),
            state: Mutex::new(None),
            target_delay: Mutex::new(0.08),
            dropped_packets: AtomicU64::new(0),
            volume: Mutex::new(1.0),
        }
    }

    pub fn set_volume(&self, v: f32) {
        *self.volume.lock().unwrap() = v;
        if let Some(o) = &*self.out.lock().unwrap() {
            unsafe { o.player.setVolume(v) };
        }
    }

    pub fn configure(&self, channels: u32, rate: f64, frame_size: u32) {
        self.stop();
        let settings = dict(&[
            (unsafe { AVFormatIDKey }.unwrap(), num_u32(kAudioFormatOpus)),
            (unsafe { AVSampleRateKey }.unwrap(), num_f64(rate)),
            (unsafe { AVNumberOfChannelsKey }.unwrap(), num_u32(channels)),
        ]);
        let Some(opus) = (unsafe { AVAudioFormat::initWithSettings(AVAudioFormat::alloc(), &settings) }) else {
            eprintln!("[pixel] Opus decoder unavailable");
            return;
        };
        let pcm = pcm_format(rate, channels);
        let Some(converter) = (unsafe { AVAudioConverter::initFromFormat_toFormat(AVAudioConverter::alloc(), &opus, &pcm) }) else {
            eprintln!("[pixel] Opus decoder unavailable");
            return;
        };
        let out = Out::new(Some(&pcm));
        unsafe { out.player.setVolume(*self.volume.lock().unwrap()) };
        if !out.ensure_running() {
            eprintln!("[pixel] audio engine failed to start");
            return;
        }
        *self.out.lock().unwrap() = Some(out);
        *self.state.lock().unwrap() = Some(OpusState { converter, opus, pcm, frame_size: frame_size.max(120), scheduled: 0 });
    }

    /// One Opus packet (called on chiaki's thread).
    pub fn push(&self, packet: &[u8]) {
        let mut st = self.state.lock().unwrap();
        let Some(s) = st.as_mut() else { return };
        let out_guard = self.out.lock().unwrap();
        let Some(out) = out_guard.as_ref() else { return };
        unsafe {
            let comp = AVAudioCompressedBuffer::initWithFormat_packetCapacity_maximumPacketSize(
                AVAudioCompressedBuffer::alloc(),
                &s.opus,
                1,
                packet.len().max(1) as isize,
            );
            std::ptr::copy_nonoverlapping(packet.as_ptr(), comp.data().as_ptr() as *mut u8, packet.len());
            comp.setByteLength(packet.len() as u32);
            comp.setPacketCount(1);
            if let Some(d) = NonNull::new(comp.packetDescriptions()) {
                *d.as_ptr() = AudioStreamPacketDescription {
                    mStartOffset: 0,
                    mVariableFramesInPacket: 0,
                    mDataByteSize: packet.len() as u32,
                };
            }
            let Some(pcm_buf) = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), &s.pcm, s.frame_size * 2) else {
                return;
            };
            let fed = std::cell::Cell::new(false);
            let comp_obj: Retained<AnyObject> = Retained::into_super(Retained::into_super(Retained::into_super(comp)));
            let block = RcBlock::new(move |_n: u32, status: NonNull<AVAudioConverterInputStatus>| -> *mut objc2_avf_audio::AVAudioBuffer {
                if fed.get() {
                    *status.as_ptr() = AVAudioConverterInputStatus::NoDataNow;
                    return std::ptr::null_mut();
                }
                fed.set(true);
                *status.as_ptr() = AVAudioConverterInputStatus::HaveData;
                Retained::as_ptr(&comp_obj) as *mut objc2_avf_audio::AVAudioBuffer
            });
            let mut err: Option<Retained<objc2_foundation::NSError>> = None;
            s.converter.convertToBuffer_error_withInputFromBlock(&pcm_buf, Some(&mut err), RcBlock::as_ptr(&block));
            if err.is_some() || pcm_buf.frameLength() == 0 {
                return;
            }
            // Keep the queued duration near target_delay: pad with silence when
            // short (also at start), drop when far ahead.
            let rate = s.pcm.sampleRate();
            let played = out
                .player
                .lastRenderTime()
                .and_then(|t| out.player.playerTimeForNodeTime(&t))
                .map(|t| t.sampleTime())
                .unwrap_or(0);
            let queued = (s.scheduled - played) as f64 / rate;
            let target = *self.target_delay.lock().unwrap();
            if queued > target + 0.06 {
                self.dropped_packets.fetch_add(1, Ordering::Relaxed);
                return;
            }
            if queued < target - 0.02 {
                let n = ((target - queued) * rate) as u32;
                if let Some(silence) = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), &s.pcm, n) {
                    silence.setFrameLength(n);
                    out.player.scheduleBuffer_completionHandler(&silence, std::ptr::null_mut());
                    s.scheduled += n as i64;
                }
            }
            out.player.scheduleBuffer_completionHandler(&pcm_buf, std::ptr::null_mut());
            s.scheduled += pcm_buf.frameLength() as i64;
        }
    }

    pub fn stop(&self) {
        *self.state.lock().unwrap() = None;
        if let Some(o) = self.out.lock().unwrap().take() {
            o.stop();
        }
    }
}

#[allow(dead_code)]
fn _assert_class() {
    let _ = AVAudioEngine::class();
}
