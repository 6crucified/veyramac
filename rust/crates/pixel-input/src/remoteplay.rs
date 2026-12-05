// SPDX-License-Identifier: GPL-3.0-only
//! PlayStation 5 Remote Play input backend.
//!
//! Protocol, pairing and session: chiaki-ng (via chiaki-sys). Decoding:
//! VideoToolbox (H26xDecoder). Pairing uses the console's own Link Device PIN
//! and the user's PSN account id; nothing bypasses Sony's authentication.
//!
//! A Remote Play stream is not a capture feed: pictures arrive over Wi-Fi or
//! Ethernet with jitter and loss, already compressed. The stream's nominal
//! cadence is reconstructed from arrival times with a sliding-minimum de-jitter
//! clock (StreamClock), lost frames advance the clock, and network/decode
//! statistics are reported separately from interpolation.

use std::any::Any;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::Engine;
use chiaki_sys::*;
use pixel_core::{FrameInfo, FrameTimestamp, MediaTime, PixelLayout, RollingStats, StreamClock};
use serde::{Deserialize, Serialize};

use crate::audio::RemotePlayAudio;
use crate::clock::host_now;
use crate::decoder::{H26xDecoder, VideoCodec, is_keyframe};
use crate::discovery;
use crate::feedback::ControllerFeedback;
use crate::gamepad::{GamepadForwarder, PadButton, PadSnapshot};
use crate::keyboard::MappedPadState;
use crate::keychain::{self, PairedConsole};
use crate::network::{self, NetworkReport};
use crate::{
    FrameSink, InputEndpoint, PixelBuffer, ProviderCore, ProviderError, ProviderState, SourceDiagnostics, SourceKind,
    VideoFormat, VideoFrame, VideoInputProvider, perr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    #[serde(rename = "720")]
    P720,
    #[serde(rename = "1080")]
    P1080,
}

fn de_resolution<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Resolution, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(if v.as_i64() == Some(720) || v.as_str() == Some("720") { Resolution::P720 } else { Resolution::P1080 })
}

fn ser_resolution<S: serde::Serializer>(r: &Resolution, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_i64(if *r == Resolution::P720 { 720 } else { 1080 })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemotePlaySettings {
    #[serde(serialize_with = "ser_resolution", deserialize_with = "de_resolution")]
    pub resolution: Resolution,
    /// 30 is recommended with frame generation: every bit goes to real
    /// pictures (cleaner, fewer damaged frames) and Pixel generates 60.
    pub fps: u32,
    /// 0 = automatic: chosen from how the Mac reaches the console.
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub play_audio: bool,
    pub forward_gamepad: bool,
    /// DualSense mode: adaptive trigger effects and haptics on the local controller.
    pub controller_feedback: bool,
    /// With a capture card, also open a Remote Play link (controls only).
    pub capture_controls: bool,
}

impl Default for RemotePlaySettings {
    fn default() -> Self {
        Self {
            resolution: Resolution::P1080,
            fps: 30,
            bitrate_kbps: 0,
            codec: VideoCodec::Hevc,
            play_audio: true,
            forward_gamepad: true,
            controller_feedback: true,
            capture_controls: true,
        }
    }
}

impl RemotePlaySettings {
    pub fn size(&self) -> (u32, u32) {
        if self.resolution == Resolution::P1080 { (1920, 1080) } else { (1280, 720) }
    }
}

pub const UNAVAILABLE: &str = "Remote Play backend not built. Run scripts/build-chiaki.sh, then rebuild Pixel.";

pub fn backend_available() -> bool {
    chiaki_sys::available()
}

pub fn backend_version() -> String {
    chiaki_sys::backend_version()
}

/// PSN account id as base64 (8 bytes) or as a decimal number.
pub fn parse_account_id(s: &str) -> Option<[u8; 8]> {
    let t = s.trim();
    if let Ok(d) = base64::engine::general_purpose::STANDARD.decode(t) {
        if d.len() == 8 {
            return d.try_into().ok();
        }
    }
    t.parse::<u64>().ok().map(u64::to_le_bytes)
}

struct SessionPtr(*mut VRPSession);
unsafe impl Send for SessionPtr {}

#[derive(Default)]
struct ClockState {
    clock: Option<StreamClock>,
    frame_index: i64,
    sequence: u64,
    jitter: Option<RollingStats>,
    decode_ms: Option<RollingStats>,
    pending_lost: i64,
}

#[derive(Default)]
struct Corrupt {
    since: Option<f64>,
    last_idr: f64,
    holds: u64,
    reported: u64,
}

pub type LoginPinHandler = dyn Fn(bool) -> Option<String> + Send + Sync;

struct Rp {
    core: Arc<ProviderCore>,
    settings: Mutex<RemotePlaySettings>,
    controls_only: AtomicBool,
    session: Mutex<SessionPtr>,
    user_ptr: Mutex<Option<*const Rp>>,
    decoder: Mutex<Option<Arc<H26xDecoder>>>,
    feedback: Mutex<Option<Arc<ControllerFeedback>>>,
    gamepad: Mutex<Option<GamepadForwarder>>,
    audio: RemotePlayAudio,
    clock: Mutex<ClockState>,
    corrupt: Mutex<Corrupt>,
    console: Mutex<Option<PairedConsole>>,
    host: Mutex<String>,
    user_stopped: AtomicBool,
    reconnects: AtomicU32,
    stats_stop: Mutex<Option<Arc<AtomicBool>>>,
    network: Mutex<Option<NetworkReport>>,
    login_pin: Mutex<Option<Arc<LoginPinHandler>>>,
}

unsafe impl Send for Rp {}
unsafe impl Sync for Rp {}

pub struct RemotePlayProvider {
    rp: Arc<Rp>,
}

impl Default for RemotePlayProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl RemotePlayProvider {
    pub fn new() -> Self {
        Self {
            rp: Arc::new(Rp {
                core: Arc::new(ProviderCore::new(SourceKind::RemotePlay)),
                settings: Mutex::new(RemotePlaySettings::default()),
                controls_only: AtomicBool::new(false),
                session: Mutex::new(SessionPtr(std::ptr::null_mut())),
                user_ptr: Mutex::new(None),
                decoder: Mutex::new(None),
                feedback: Mutex::new(None),
                gamepad: Mutex::new(None),
                audio: RemotePlayAudio::new(),
                clock: Mutex::new(ClockState::default()),
                corrupt: Mutex::new(Corrupt::default()),
                console: Mutex::new(None),
                host: Mutex::new(String::new()),
                user_stopped: AtomicBool::new(false),
                reconnects: AtomicU32::new(0),
                stats_stop: Mutex::new(None),
                network: Mutex::new(None),
                login_pin: Mutex::new(None),
            }),
        }
    }

    pub fn settings(&self) -> RemotePlaySettings {
        self.rp.settings.lock().unwrap().clone()
    }

    pub fn set_settings(&self, s: RemotePlaySettings) {
        *self.rp.settings.lock().unwrap() = s;
    }

    /// Input link only (capture card mode): no video or audio, state not
    /// reported to the sink. Set before `start`.
    pub fn set_controls_only(&self, v: bool) {
        self.rp.controls_only.store(v, Ordering::Relaxed);
        self.rp.core.quiet.store(v, Ordering::Relaxed);
    }

    /// Called when the console asks for its login passcode; return None to cancel.
    pub fn set_login_pin_handler(&self, h: Option<Arc<LoginPinHandler>>) {
        *self.rp.login_pin.lock().unwrap() = h;
    }

    pub fn controls_only(&self) -> bool {
        self.rp.controls_only.load(Ordering::Relaxed)
    }

    pub fn audio(&self) -> &RemotePlayAudio {
        &self.rp.audio
    }

    pub fn network_report(&self) -> Option<NetworkReport> {
        self.rp.network.lock().unwrap().clone()
    }

    pub fn corrupt_holds(&self) -> u64 {
        self.rp.corrupt.lock().unwrap().holds
    }

    /// Pairs with a console. `pin` is the 8-digit Link Device code.
    pub fn pair(&self, host: &str, account_id: &str, pin: &str) -> Result<PairedConsole, ProviderError> {
        if !backend_available() {
            return Err(perr(UNAVAILABLE));
        }
        let digits: String = pin.chars().filter(char::is_ascii_digit).collect();
        let pin_value: u32 = match digits.parse() {
            Ok(v) if digits.len() == 8 => v,
            _ => return Err(perr("The PIN must be the 8 digits shown on the PS5")),
        };
        let account = parse_account_id(account_id).ok_or_else(|| perr("PSN account id must be base64 (8 bytes) or its decimal value"))?;
        let consoles = discovery::search(Some(host), 2.0);
        let host_id = consoles.first().map(|c| c.host_id.clone()).unwrap_or(host.into());
        let mut out = VRPCredentials::default();
        let mut err = [0 as c_char; 256];
        let mut cancel: c_int = 0;
        let h = CString::new(host).map_err(|_| perr("bad host"))?;
        let r = unsafe { vrp_register(h.as_ptr(), account.as_ptr(), pin_value, false, &mut out, err.as_mut_ptr(), err.len(), &mut cancel) };
        if r != 0 {
            return Err(perr(unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned()));
        }
        let nick = unsafe { CStr::from_ptr(out.nickname.as_ptr()) }.to_string_lossy().into_owned();
        let console = PairedConsole {
            host_id,
            nickname: if nick.is_empty() { consoles.first().map(|c| c.name.clone()).unwrap_or("PS5".into()) } else { nick },
            last_host: host.into(),
            regist_key: out.regist_key.iter().map(|b| *b as u8).collect(),
            morning: out.morning.to_vec(),
        };
        keychain::save_console(&console).map_err(perr)?;
        Ok(console)
    }

    pub fn request_keyframe(&self) {
        self.rp.request_keyframe();
    }

    /// Presses the PS button from the app (tap: control center; hold: home screen).
    pub fn press_ps_button(&self, hold: bool) {
        let inputs = match &*self.rp.gamepad.lock().unwrap() {
            Some(g) => g.inputs.clone(),
            None => return,
        };
        inputs.lock().unwrap().injected |= VRP_BTN_PS;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(if hold { 1200 } else { 120 }));
            inputs.lock().unwrap().injected &= !VRP_BTN_PS;
        });
    }

    /// On-screen controller: held buttons, OR'ed with any physical pad.
    pub fn set_virtual(&self, button: PadButton, pressed: bool) {
        let g = self.rp.gamepad.lock().unwrap();
        let Some(g) = g.as_ref() else { return };
        let mut i = g.inputs.lock().unwrap();
        match button {
            PadButton::L2 => i.virtual_axes.l2 = if pressed { 255 } else { 0 },
            PadButton::R2 => i.virtual_axes.r2 = if pressed { 255 } else { 0 },
            b => {
                if pressed {
                    i.injected |= b.bit()
                } else {
                    i.injected &= !b.bit()
                }
            }
        }
    }

    /// On-screen stick, -1...1 each axis (y up is negative, like the console).
    pub fn set_virtual_stick(&self, right: bool, x: f64, y: f64) {
        let g = self.rp.gamepad.lock().unwrap();
        let Some(g) = g.as_ref() else { return };
        let vx = (x * 32767.0).clamp(-32767.0, 32767.0) as i16;
        let vy = (y * 32767.0).clamp(-32767.0, 32767.0) as i16;
        let mut i = g.inputs.lock().unwrap();
        if right {
            (i.virtual_axes.rx, i.virtual_axes.ry) = (vx, vy);
        } else {
            (i.virtual_axes.lx, i.virtual_axes.ly) = (vx, vy);
        }
    }

    /// Keyboard and mouse mapped onto the controller.
    pub fn set_keyboard(&self, state: MappedPadState) {
        let g = self.rp.gamepad.lock().unwrap();
        if let Some(g) = g.as_ref() {
            g.inputs.lock().unwrap().keyboard = state;
            g.send_now();
        }
    }

    /// What the console is being sent right now (all inputs merged).
    pub fn live_pad(&self) -> Option<PadSnapshot> {
        self.rp.gamepad.lock().unwrap().as_ref().map(|g| PadSnapshot::from(*g.last_sent.lock().unwrap()))
    }

    /// True while a session can take input.
    pub fn accepts_input(&self) -> bool {
        self.rp.gamepad.lock().unwrap().is_some()
    }
}

impl Rp {
    fn request_keyframe(&self) {
        let s = self.session.lock().unwrap();
        if !s.0.is_null() {
            unsafe { vrp_session_request_idr(s.0) };
        }
    }

    fn set_state(&self, s: ProviderState) {
        self.core.set_state(s);
    }

    fn reset_clock(&self) {
        let fps = self.settings.lock().unwrap().fps.max(1);
        *self.clock.lock().unwrap() = ClockState {
            clock: Some(StreamClock::new(1.0 / fps as f64)),
            jitter: Some(RollingStats::new(120)),
            decode_ms: Some(RollingStats::new(120)),
            ..Default::default()
        };
    }

    fn open_session(self: &Arc<Self>) -> Result<(), ProviderError> {
        let Some(console) = self.console.lock().unwrap().clone() else { return Ok(()) };
        let settings = self.settings.lock().unwrap().clone();
        let (w, h) = settings.size();
        let controls_only = self.controls_only.load(Ordering::Relaxed);
        self.reset_clock();
        if !controls_only {
            let weak = Arc::downgrade(self);
            let decoder = H26xDecoder::new(
                settings.codec,
                Arc::new(move |pb, submitted, decoded, user_time, tag| {
                    let Some(rp) = weak.upgrade() else { return };
                    // Picture decoded from a damaged reference: hold the last good one.
                    // It still occupied a slot in the stream, which the clock must count.
                    if user_time < 0.0 {
                        rp.clock.lock().unwrap().pending_lost += 1;
                        return;
                    }
                    rp.decoded(pb, submitted, decoded, if tag >= 0 { Some(tag as u16) } else { None });
                }),
            );
            *self.decoder.lock().unwrap() = Some(Arc::new(decoder));
            self.core.set_format(VideoFormat {
                width: w,
                height: h,
                nominal_frame_rate: settings.fps as f64,
                layout: PixelLayout::Nv12VideoRange,
                is_hdr: false,
            });
            self.core.diag.lock().unwrap().codec = Some(settings.codec.label().into());
        }
        let host = self.host.lock().unwrap().clone();
        let net = network::report(&host);
        let bitrate = if settings.bitrate_kbps > 0 { settings.bitrate_kbps } else { net.recommended_bitrate_kbps() };
        eprintln!("[pixel] Remote Play {}, bitrate {bitrate} kbps", net.summary());
        *self.network.lock().unwrap() = Some(net);
        let dualsense = settings.controller_feedback && settings.forward_gamepad;
        *self.feedback.lock().unwrap() = if dualsense { Some(Arc::new(ControllerFeedback::new())) } else { None };
        let creds = console.bridge_credentials();
        let mut err = [0 as c_char; 256];
        let user = Arc::into_raw(self.clone());
        let host_c = CString::new(host).unwrap_or_default();
        let s = unsafe {
            vrp_session_start(
                host_c.as_ptr(),
                &creds,
                w as c_uint,
                h as c_uint,
                settings.fps,
                bitrate,
                if settings.codec == VideoCodec::Hevc { VRP_CODEC_H265 } else { VRP_CODEC_H264 },
                Some(rp_video),
                Some(rp_event),
                Some(rp_audio_header),
                Some(rp_audio_frame),
                dualsense,
                controls_only,
                Some(rp_feedback),
                user as *mut c_void,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if s.is_null() {
            unsafe { drop(Arc::from_raw(user)) };
            *self.feedback.lock().unwrap() = None;
            return Err(perr(format!("Session start failed: {}", unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy())));
        }
        self.session.lock().unwrap().0 = s;
        *self.user_ptr.lock().unwrap() = Some(user);
        self.start_stats();
        // The forwarder also carries UI button presses, so it runs even when
        // controller forwarding is off (then it ignores physical controllers).
        let weak = Arc::downgrade(self);
        let g = GamepadForwarder::new(move |st| {
            if let Some(rp) = weak.upgrade() {
                let s = rp.session.lock().unwrap();
                if !s.0.is_null() {
                    unsafe { vrp_session_set_controller(s.0, &st) };
                }
            }
        });
        g.inputs.lock().unwrap().ignore_physical = !settings.forward_gamepad;
        *self.gamepad.lock().unwrap() = Some(g);
        Ok(())
    }

    fn close_session(&self) {
        if let Some(s) = self.stats_stop.lock().unwrap().take() {
            s.store(true, Ordering::Relaxed);
        }
        *self.gamepad.lock().unwrap() = None;
        let s = std::mem::replace(&mut self.session.lock().unwrap().0, std::ptr::null_mut());
        if !s.is_null() {
            unsafe { vrp_session_stop(s) }; // joins: no callbacks after this
        }
        if let Some(u) = self.user_ptr.lock().unwrap().take() {
            unsafe { drop(Arc::from_raw(u)) };
        }
        if let Some(f) = self.feedback.lock().unwrap().take() {
            f.reset();
        }
        if let Some(d) = self.decoder.lock().unwrap().take() {
            d.invalidate();
        }
        self.audio.stop();
    }

    // ---- callbacks (chiaki threads)

    fn on_video(&self, bytes: &[u8], lost: i32, recovered: bool, index: u16) -> bool {
        if self.controls_only.load(Ordering::Relaxed) {
            return true;
        }
        let now = host_now();
        if lost > 0 {
            self.clock.lock().unwrap().pending_lost += lost as i64;
            self.core.diag.lock().unwrap().frames_dropped_by_source += lost as u64;
        }
        let codec = self.settings.lock().unwrap().codec;
        let hide = {
            let mut c = self.corrupt.lock().unwrap();
            if is_keyframe(bytes, codec) {
                c.since = None;
            } else if lost > 0 || recovered {
                // Following P-frames show smeared blocks until the next keyframe:
                // hold the last good picture (decoding continues to keep state).
                if c.since.is_none() {
                    c.since = Some(now);
                    c.holds += 1;
                }
                if now - c.last_idr > 0.25 {
                    c.last_idr = now;
                    drop(c);
                    self.request_keyframe();
                    c = self.corrupt.lock().unwrap();
                }
            }
            // Give up holding after 0.7 s (some streams refresh without IDR frames).
            if c.since.is_some_and(|s| now - s > 0.7) {
                c.since = None;
            }
            c.since.is_some()
        };
        let dec = self.decoder.lock().unwrap().clone();
        dec.map(|d| d.decode(bytes, if hide { -now } else { now }, index as i64)).unwrap_or(false)
    }

    fn on_event(self: &Arc<Self>, kind: c_int, code: c_int, message: String) {
        match kind {
            VRP_EVENT_CONNECTED => {
                self.reconnects.store(0, Ordering::Relaxed);
                self.set_state(ProviderState::Running);
                eprintln!("[pixel] Remote Play connected");
            }
            VRP_EVENT_QUIT => {
                self.core.record_error(format!("Session ended: {message}"));
                if self.user_stopped.load(Ordering::Relaxed) {
                    return;
                }
                let me = self.clone();
                std::thread::spawn(move || me.handle_disconnect(message));
            }
            VRP_EVENT_LOGIN_PIN_REQUEST => {
                let incorrect = code != 0;
                let Some(h) = self.login_pin.lock().unwrap().clone() else { return };
                let me = self.clone();
                std::thread::spawn(move || {
                    if let Some(pin) = h(incorrect) {
                        let s = me.session.lock().unwrap();
                        if let (false, Ok(p)) = (s.0.is_null(), CString::new(pin)) {
                            unsafe { vrp_session_set_login_pin(s.0, p.as_ptr()) };
                        }
                    }
                });
            }
            VRP_EVENT_FEC_FAILURE => self.core.record_error("Unrecoverable packet loss (keyframe requested)"),
            _ => {}
        }
    }

    fn handle_disconnect(self: &Arc<Self>, reason: String) {
        self.close_session();
        let n = self.reconnects.fetch_add(1, Ordering::Relaxed) + 1;
        if n > 5 {
            self.set_state(ProviderState::Failed(format!("Connection lost: {reason}")));
            return;
        }
        let delay = 2f64.powi(n as i32 - 1).min(8.0);
        self.set_state(ProviderState::Interrupted(format!("connection lost ({reason}) — retrying in {} s", delay as i64)));
        std::thread::sleep(Duration::from_secs_f64(delay));
        if self.user_stopped.load(Ordering::Relaxed) {
            return;
        }
        if let Err(e) = self.open_session() {
            self.handle_disconnect(e.0);
        }
    }

    fn on_audio_header(&self, channels: u32, rate: u32, frame_size: u32) {
        if !self.settings.lock().unwrap().play_audio || self.controls_only.load(Ordering::Relaxed) {
            return;
        }
        self.audio.configure(channels, rate as f64, frame_size);
    }

    fn on_audio_frame(&self, bytes: &[u8]) {
        if !self.settings.lock().unwrap().play_audio || self.controls_only.load(Ordering::Relaxed) {
            return;
        }
        self.audio.push(bytes);
    }

    fn on_feedback(&self, kind: c_int, data: &[u8]) {
        let f = self.feedback.lock().unwrap().clone();
        if let Some(f) = f {
            f.handle(kind, data);
        }
    }

    // ---- decode output and de-jitter clock

    fn decoded(&self, pb: PixelBuffer, submitted: f64, decoded: f64, console_index: Option<u16>) {
        let fps = self.settings.lock().unwrap().fps.max(1);
        let (host_time, frame_index, seq, missing) = {
            let mut c = self.clock.lock().unwrap();
            let lost = std::mem::take(&mut c.pending_lost);
            let sample = c.clock.get_or_insert_with(|| StreamClock::new(1.0 / fps as f64)).next(decoded, console_index, lost);
            c.frame_index = if sample.restarted { 0 } else { c.frame_index + 1 + sample.missing };
            if let Some(j) = c.jitter.as_mut() {
                j.add((decoded - sample.host_time) * 1000.0);
            }
            if let Some(d) = c.decode_ms.as_mut() {
                d.add((decoded - submitted) * 1000.0);
            }
            c.sequence += 1;
            (sample.host_time, c.frame_index, c.sequence, sample.missing)
        };
        if seq == 1 {
            eprintln!("[pixel] first Remote Play picture decoded");
            if self.core.state() != ProviderState::Running {
                self.set_state(ProviderState::Running);
            }
        }
        self.core.emit(VideoFrame {
            pixel_buffer: pb,
            info: FrameInfo {
                timestamp: FrameTimestamp { presentation: MediaTime::new(frame_index, fps as i32), host_time, arrival: decoded },
                sequence: seq,
                lost_before: missing.max(0) as u32,
                source: SourceKind::RemotePlay,
            },
        });
    }

    fn start_stats(self: &Arc<Self>) {
        let stop = Arc::new(AtomicBool::new(false));
        *self.stats_stop.lock().unwrap() = Some(stop.clone());
        let weak = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("pixel.rp-stats".into())
            .spawn(move || {
                let mut tick = 0u64;
                let mut last = (0u64, 0u64);
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let Some(rp) = weak.upgrade() else { return };
                    let mut st = VRPStats::default();
                    {
                        let s = rp.session.lock().unwrap();
                        if s.0.is_null() {
                            return;
                        }
                        unsafe { vrp_session_stats(s.0, &mut st) };
                    }
                    let (d_rx, d_lost) = (st.packets_received.wrapping_sub(last.0), st.packets_lost.wrapping_sub(last.1));
                    last = (st.packets_received, st.packets_lost);
                    let loss = if d_rx + d_lost > 0 { d_lost as f64 / (d_rx + d_lost) as f64 * 100.0 } else { 0.0 };
                    let (jit, dec) = {
                        let c = rp.clock.lock().unwrap();
                        let jit = c.jitter.as_ref().filter(|j| !j.is_empty()).map(|j| j.percentile(0.95) - j.percentile(0.05));
                        let dec = c.decode_ms.as_ref().filter(|d| !d.is_empty()).map(|d| d.mean());
                        (jit, dec)
                    };
                    {
                        let mut d = rp.core.diag.lock().unwrap();
                        d.packet_loss_percent = Some(loss);
                        d.bitrate_mbps = (st.measured_bitrate_mbps > 0.0).then_some(st.measured_bitrate_mbps);
                        d.jitter_ms = jit;
                        d.decode_latency_ms = dec;
                    }
                    tick += 1;
                    let (holds, reported) = {
                        let c = rp.corrupt.lock().unwrap();
                        (c.holds, c.reported)
                    };
                    if holds > reported {
                        rp.corrupt.lock().unwrap().reported = holds;
                        rp.core.diag.lock().unwrap().stream_damage = holds;
                        rp.core.record_error(format!(
                            "Stream damaged in transit {holds}× — held the last good picture until a keyframe. Ethernet or a lower bitrate reduces this."
                        ));
                    }
                    let decoded = rp.core.diagnostics().frames_received;
                    let errs = rp.decoder.lock().unwrap().as_ref().map(|d| d.decode_errors()).unwrap_or(0);
                    if tick <= 30 || tick % 60 == 0 {
                        eprintln!(
                            "stream t+{tick}s: packets rx {} lost {}, video samples {}, decoded {decoded}, decode errors {errs}",
                            st.packets_received, st.packets_lost, st.video_samples
                        );
                    }
                    if (tick == 10 || tick == 30) && !rp.controls_only.load(Ordering::Relaxed) {
                        if st.video_samples == 0 {
                            rp.core.record_error(format!("Connected but no video after {tick} s (packets rx {}). UDP stream ports 9296/9297 blocked, or the console refused the video profile.", st.packets_received));
                        } else if decoded == 0 {
                            rp.core.record_error(format!("Receiving video ({} samples) but VideoToolbox decoded nothing ({errs} errors). Try codec H.264 in Remote Play settings.", st.video_samples));
                        }
                    }
                    if tick % 2 == 0 {
                        let host = rp.host.lock().unwrap().clone();
                        if let Some(c) = discovery::search(Some(&host), 0.5).into_iter().next() {
                            let mut d = rp.core.diag.lock().unwrap();
                            d.network_rtt_ms = Some(c.rtt_ms);
                            d.running_app_name = c.running_app_name;
                            d.running_app_title_id = c.running_app_title_id;
                        }
                    }
                }
            })
            .ok();
    }
}

// ---- C callback trampolines

unsafe fn rp_ref<'a>(user: *mut c_void) -> Option<&'a Rp> {
    (!user.is_null()).then(|| unsafe { &*(user as *const Rp) })
}

unsafe fn rp_arc(user: *mut c_void) -> Option<Arc<Rp>> {
    if user.is_null() {
        return None;
    }
    // The session holds one strong count (user_ptr); borrow another.
    unsafe {
        Arc::increment_strong_count(user as *const Rp);
        Some(Arc::from_raw(user as *const Rp))
    }
}

unsafe extern "C" fn rp_video(buf: *const u8, size: usize, lost: i32, recovered: bool, index: u16, user: *mut c_void) -> bool {
    match (unsafe { rp_ref(user) }, buf.is_null()) {
        (Some(rp), false) => rp.on_video(unsafe { std::slice::from_raw_parts(buf, size) }, lost, recovered, index),
        _ => true,
    }
}

unsafe extern "C" fn rp_event(kind: c_int, code: c_int, msg: *const c_char, user: *mut c_void) {
    if let Some(rp) = unsafe { rp_arc(user) } {
        let m = if msg.is_null() { String::new() } else { unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
        rp.on_event(kind, code, m);
    }
}

unsafe extern "C" fn rp_audio_header(ch: c_uint, rate: c_uint, fs: c_uint, user: *mut c_void) {
    if let Some(rp) = unsafe { rp_ref(user) } {
        rp.on_audio_header(ch, rate, fs);
    }
}

unsafe extern "C" fn rp_audio_frame(buf: *const u8, size: usize, user: *mut c_void) {
    if let (Some(rp), false) = (unsafe { rp_ref(user) }, buf.is_null()) {
        rp.on_audio_frame(unsafe { std::slice::from_raw_parts(buf, size) });
    }
}

unsafe extern "C" fn rp_feedback(kind: c_int, data: *const u8, size: usize, user: *mut c_void) {
    if let (Some(rp), false) = (unsafe { rp_ref(user) }, data.is_null()) {
        rp.on_feedback(kind, unsafe { std::slice::from_raw_parts(data, size) });
    }
}

impl VideoInputProvider for RemotePlayProvider {
    fn kind(&self) -> SourceKind {
        SourceKind::RemotePlay
    }
    fn state(&self) -> ProviderState {
        self.rp.core.state()
    }
    fn format(&self) -> Option<VideoFormat> {
        self.rp.core.format()
    }
    fn diagnostics(&self) -> SourceDiagnostics {
        self.rp.core.diagnostics()
    }
    fn set_sink(&self, sink: Option<Weak<dyn FrameSink>>) {
        self.rp.core.set_sink(sink)
    }

    fn endpoints(&self) -> Vec<InputEndpoint> {
        let paired = keychain::all_consoles();
        let found = discovery::search(None, 1.0);
        let mut out: Vec<InputEndpoint> = paired
            .iter()
            .map(|p| {
                let live = found.iter().find(|c| c.host_id == p.host_id);
                let status = live.map(|c| if c.is_awake { "ready" } else { "standby" }).unwrap_or("not found on LAN");
                InputEndpoint {
                    id: p.host_id.clone(),
                    name: p.nickname.clone(),
                    detail: format!("{} · paired · {status}", live.map(|c| c.host.clone()).unwrap_or(p.last_host.clone())),
                    kind: SourceKind::RemotePlay,
                }
            })
            .collect();
        for c in found.iter().filter(|c| !paired.iter().any(|p| p.host_id == c.host_id)) {
            out.push(InputEndpoint {
                id: format!("unpaired:{}", c.host_id),
                name: c.name.clone(),
                detail: format!("{} · {} · not paired — pair first", c.host, c.host_type),
                kind: SourceKind::RemotePlay,
            });
        }
        out
    }

    fn start(&self, endpoint: &InputEndpoint) -> Result<(), ProviderError> {
        self.stop();
        if !backend_available() {
            return Err(perr(UNAVAILABLE));
        }
        let console = keychain::all_consoles()
            .into_iter()
            .find(|c| c.host_id == endpoint.id)
            .ok_or_else(|| perr(format!("{} is not paired. Pair it in Settings > Remote Play first.", endpoint.name)))?;
        let rp = &self.rp;
        *rp.console.lock().unwrap() = Some(console.clone());
        rp.user_stopped.store(false, Ordering::Relaxed);
        rp.reconnects.store(0, Ordering::Relaxed);
        rp.set_state(ProviderState::Connecting(console.nickname.clone()));

        // Locate the console (DHCP may have moved it) and wake it from rest mode.
        let live = discovery::search(Some(&console.last_host), 1.0)
            .into_iter()
            .next()
            .or_else(|| discovery::search(None, 1.5).into_iter().find(|c| c.host_id == console.host_id))
            .ok_or_else(|| perr(format!("{} not found on the local network", console.nickname)))?;
        *rp.host.lock().unwrap() = live.host.clone();
        if !live.is_awake {
            rp.set_state(ProviderState::Connecting(format!("waking {}", console.nickname)));
            let creds = console.bridge_credentials();
            let h = CString::new(live.host.clone()).unwrap_or_default();
            unsafe { vrp_wakeup(h.as_ptr(), &creds) };
            let mut awake = false;
            for _ in 0..30 {
                std::thread::sleep(Duration::from_secs(1));
                if rp.user_stopped.load(Ordering::Relaxed) {
                    return Err(perr("cancelled"));
                }
                if discovery::search(Some(&live.host), 0.5).first().is_some_and(|c| c.is_awake) {
                    awake = true;
                    break;
                }
            }
            if !awake {
                return Err(perr(format!("{} did not wake up", console.nickname)));
            }
        }
        if live.host != console.last_host {
            let mut updated = console.clone();
            updated.last_host = live.host.clone();
            let _ = keychain::save_console(&updated);
        }
        rp.open_session()
    }

    fn stop(&self) {
        self.rp.user_stopped.store(true, Ordering::Relaxed);
        self.rp.close_session();
        self.rp.set_state(ProviderState::Idle);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
