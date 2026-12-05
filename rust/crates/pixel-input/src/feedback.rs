// SPDX-License-Identifier: GPL-3.0-only
//! Console -> local controller feedback for Remote Play: adaptive triggers,
//! rumble and DualSense haptics.
//!
//! With DualSense mode on, the PS5 sends trigger effects as raw DualSense
//! effect bytes and haptics as a 3 kHz stereo PCM stream (one channel per
//! actuator). How it reaches the controller here:
//! - Adaptive triggers: GCDualSenseAdaptiveTrigger (USB and Bluetooth).
//! - Haptics, DualSense on USB: the controller is also a 4-channel audio
//!   device whose channels 3-4 drive the actuators, so the PCM is upsampled to
//!   48 kHz and played there (true HD haptics; same route as chiaki-ng).
//! - Otherwise: the PCM envelope and the console's rumble events drive
//!   CoreHaptics through GCController.haptics.
//! Effect byte layouts: Nielk1's DualSense trigger effect notes (as used by chiaki-ng).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chiaki_sys::*;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::AllocAnyThread;
use objc2_core_haptics::{
    CHHapticAdvancedPatternPlayer, CHHapticDynamicParameter, CHHapticDynamicParameterIDHapticIntensityControl,
    CHHapticEngine, CHHapticEvent, CHHapticEventParameter, CHHapticEventParameterIDHapticIntensity,
    CHHapticEventParameterIDHapticSharpness, CHHapticEventTypeHapticContinuous, CHHapticPattern,
    CHHapticPatternPlayer, CHHapticTimeImmediate,
};
use objc2_foundation::NSArray;
use objc2_game_controller::{
    GCController, GCDualSenseAdaptiveTrigger, GCDualSenseAdaptiveTriggerPositionalAmplitudes,
    GCDualSenseAdaptiveTriggerPositionalResistiveStrengths, GCDualSenseGamepad, GCHapticsLocality,
    GCHapticsLocalityDefault, GCHapticsLocalityLeftHandle, GCHapticsLocalityRightHandle,
};

use crate::clock::host_now;

// ---- trigger effects (pure, tested)

/// One adaptive trigger effect, decoded from the DualSense effect bytes.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerEffect {
    Off,
    /// Constant resistance from `start` (0-1).
    Feedback { start: f32, strength: f32 },
    /// Resistance per zone (10 zones, 0-1 each).
    ZonedFeedback(Vec<f32>),
    /// Resistance between `start` and `end`, then a release ("trigger break").
    Weapon { start: f32, end: f32, strength: f32 },
    /// Vibration from `start`; `frequency` normalised 0-1 (1 = 255 Hz).
    Vibration { start: f32, amplitude: f32, frequency: f32 },
    /// Vibration amplitude per zone.
    ZonedVibration(Vec<f32>, f32),
}

impl TriggerEffect {
    /// `kind` is the DualSense mode byte, `p` its (up to) 10 parameter bytes.
    pub fn new(kind: u8, p: &[u8]) -> Self {
        let mut b = [0u8; 10];
        for (d, s) in b.iter_mut().zip(p) {
            *d = *s;
        }
        let u16_ = |i: usize| b[i] as u16 | (b[i + 1] as u16) << 8;
        let u32_ = |i: usize| b[i] as u32 | (b[i + 1] as u32) << 8 | (b[i + 2] as u32) << 16 | (b[i + 3] as u32) << 24;
        let zones = |mask: u16| (0..10).filter(|i| mask & (1 << i) != 0).collect::<Vec<usize>>();
        let z = |i: usize| i as f32 / 9.0;
        let n = |v: u8| v as f32 / 255.0;
        match kind {
            0x01 => {
                if b[1] == 0 { Self::Off } else { Self::Feedback { start: n(b[0]), strength: n(b[1]) } }
            }
            0x02 => {
                let s = n(b[0]);
                let e = n(b[1]).max((s + 0.05).min(1.0));
                if b[2] == 0 { Self::Off } else { Self::Weapon { start: s, end: e, strength: n(b[2]) } }
            }
            0x06 => {
                if b[1] == 0 || b[0] == 0 {
                    Self::Off
                } else {
                    Self::Vibration { start: n(b[2]), amplitude: n(b[1]), frequency: n(b[0]) }
                }
            }
            0x21 => {
                let (mask, force) = (u16_(0), u32_(2));
                let mut v = vec![0.0; 10];
                for i in zones(mask) {
                    v[i] = (((force >> (3 * i as u32)) & 7) + 1) as f32 / 8.0;
                }
                if mask == 0 { Self::Off } else { Self::ZonedFeedback(v) }
            }
            0x22 | 0x25 => {
                let zs = zones(u16_(0));
                match (zs.first(), zs.last()) {
                    (Some(&s), Some(&e)) if e > s => {
                        Self::Weapon { start: z(s), end: z(e), strength: ((b[2] & 7) + 1) as f32 / 8.0 }
                    }
                    _ => Self::Off,
                }
            }
            0x26 => {
                let (mask, amp) = (u16_(0), u32_(2));
                let mut v = vec![0.0; 10];
                for i in zones(mask) {
                    v[i] = (((amp >> (3 * i as u32)) & 7) + 1) as f32 / 8.0;
                }
                if mask == 0 || b[8] == 0 { Self::Off } else { Self::ZonedVibration(v, n(b[8])) }
            }
            0x23 | 0x27 => {
                let zs = zones(u16_(0));
                match zs.first() {
                    Some(&s) if b[3] != 0 => {
                        let a = if kind == 0x27 { ((b[2] & 7).max((b[2] >> 3) & 7) + 1) as f32 / 8.0 } else { 0.6 };
                        Self::Vibration { start: z(s), amplitude: a, frequency: n(b[3]) }
                    }
                    _ => Self::Off,
                }
            }
            _ => Self::Off,
        }
    }

    /// Scales strength/amplitude (console "trigger effect intensity").
    pub fn scaled(&self, k: f32) -> Self {
        if k >= 0.999 {
            return self.clone();
        }
        if k <= 0.0 {
            return Self::Off;
        }
        match self {
            Self::Off => Self::Off,
            Self::Feedback { start, strength } => Self::Feedback { start: *start, strength: strength * k },
            Self::ZonedFeedback(v) => Self::ZonedFeedback(v.iter().map(|x| x * k).collect()),
            Self::Weapon { start, end, strength } => Self::Weapon { start: *start, end: *end, strength: strength * k },
            Self::Vibration { start, amplitude, frequency } => {
                Self::Vibration { start: *start, amplitude: amplitude * k, frequency: *frequency }
            }
            Self::ZonedVibration(v, f) => Self::ZonedVibration(v.iter().map(|x| x * k).collect(), *f),
        }
    }

    pub fn moves_arm(&self) -> bool {
        matches!(self, Self::Vibration { .. } | Self::ZonedVibration(..))
    }

    fn apply(&self, t: &GCDualSenseAdaptiveTrigger) {
        unsafe {
            match self {
                Self::Off => t.setModeOff(),
                Self::Feedback { start, strength } => t.setModeFeedbackWithStartPosition_resistiveStrength(*start, *strength),
                Self::ZonedFeedback(v) => {
                    let mut p = GCDualSenseAdaptiveTriggerPositionalResistiveStrengths { values: [0.0; 10] };
                    for (d, s) in p.values.iter_mut().zip(v) {
                        *d = *s;
                    }
                    t.setModeFeedbackWithResistiveStrengths(p)
                }
                Self::Weapon { start, end, strength } => {
                    t.setModeWeaponWithStartPosition_endPosition_resistiveStrength(*start, *end, *strength)
                }
                Self::Vibration { start, amplitude, frequency } => {
                    t.setModeVibrationWithStartPosition_amplitude_frequency(*start, *amplitude, *frequency)
                }
                Self::ZonedVibration(v, f) => {
                    let mut p = GCDualSenseAdaptiveTriggerPositionalAmplitudes { values: [0.0; 10] };
                    for (d, s) in p.values.iter_mut().zip(v) {
                        *d = *s;
                    }
                    t.setModeVibrationWithAmplitudes_frequency(p, *f)
                }
            }
        }
    }
}

/// Console intensity setting (chiaki's ChiakiDualSenseEffectIntensity) as a gain.
pub fn intensity_gain(raw: u8) -> f32 {
    match raw {
        0 => 0.0,
        3 => 0.35,
        2 => 0.65,
        _ => 1.0,
    }
}

/// Mean absolute level of each channel of int16 stereo PCM, 0-1.
pub fn haptic_envelope(pcm: &[i16]) -> (f32, f32) {
    let frames = pcm.len() / 2;
    if frames == 0 {
        return (0.0, 0.0);
    }
    let (mut l, mut r) = (0f32, 0f32);
    for i in 0..frames {
        l += (pcm[2 * i] as f32).abs();
        r += (pcm[2 * i + 1] as f32).abs();
    }
    (l / frames as f32 / 32768.0, r / frames as f32 / 32768.0)
}

// ---- stats & shared state

/// What the console has sent this session, for Diagnostics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedbackStats {
    pub dualsense_mode: bool,
    pub rumble_events: u64,
    pub trigger_events: u64,
    pub haptics_packets: u64,
    pub haptic_intensity: u8,
    pub trigger_intensity: u8,
    pub hd_route: bool,
    pub motor_controllers: usize,
    pub dualsenses: usize,
    pub last_triggers: String,
}

pub static FEEDBACK_STATS: LazyLock<Mutex<FeedbackStats>> = LazyLock::new(Default::default);
static VIBRATING: Mutex<(bool, bool)> = Mutex::new((false, false));

/// Triggers whose motor is currently shaking the arm (vibration effects): the
/// forwarder needs a bigger dead zone there, or the console reads L2/R2 presses.
pub fn vibrating_triggers() -> (bool, bool) {
    *VIBRATING.lock().unwrap()
}

fn dualsenses() -> Vec<Retained<GCDualSenseGamepad>> {
    unsafe { GCController::controllers() }
        .iter()
        .filter_map(|c| unsafe { c.extendedGamepad() }.and_then(|p| p.downcast::<GCDualSenseGamepad>().ok()))
        .collect()
}

fn on_main(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(f);
}

fn apply_triggers_main(l: TriggerEffect, r: TriggerEffect) {
    on_main(move || {
        for ds in dualsenses() {
            unsafe {
                l.apply(&ds.leftTrigger());
                r.apply(&ds.rightTrigger());
            }
        }
    });
}

// ---- feedback router

enum Msg {
    Rumble(f32, f32),
    Triggers(u8, Vec<u8>, u8, Vec<u8>),
    Haptics(Vec<i16>),
    HapticGain(f32),
    TriggerGain(f32),
    Tick,
    Reset(Sender<()>),
    Quit,
}

pub struct ControllerFeedback {
    tx: Sender<Msg>,
    alive: Arc<AtomicBool>,
}

impl Default for ControllerFeedback {
    fn default() -> Self {
        Self::new()
    }
}

impl ControllerFeedback {
    pub fn new() -> Self {
        {
            let mut s = FEEDBACK_STATS.lock().unwrap();
            *s = FeedbackStats { dualsense_mode: true, dualsenses: dualsenses().len(), haptic_intensity: 1, trigger_intensity: 1, ..Default::default() };
        }
        let (tx, rx) = channel();
        let alive = Arc::new(AtomicBool::new(true));
        let (t2, a2) = (tx.clone(), alive.clone());
        // Haptics PCM stops arriving when nothing plays: let the motors settle.
        std::thread::spawn(move || {
            while a2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(30));
                let _ = t2.send(Msg::Tick);
            }
        });
        std::thread::Builder::new().name("pixel.feedback".into()).spawn(move || {
            crate::set_thread_qos(crate::Qos::UserInteractive);
            Router::default().run(rx)
        }).ok();
        Self { tx, alive }
    }

    /// Called on chiaki threads.
    pub fn handle(&self, kind: i32, data: &[u8]) {
        {
            let mut s = FEEDBACK_STATS.lock().unwrap();
            match kind {
                VRP_FEEDBACK_RUMBLE => s.rumble_events += 1,
                VRP_FEEDBACK_TRIGGERS => {
                    s.trigger_events += 1;
                    if data.len() >= 2 {
                        s.last_triggers = format!("L 0x{:02X} · R 0x{:02X}", data[0], data[1]);
                    }
                }
                VRP_FEEDBACK_HAPTICS => s.haptics_packets += 1,
                VRP_FEEDBACK_HAPTIC_INTENSITY if !data.is_empty() => s.haptic_intensity = data[0],
                VRP_FEEDBACK_TRIGGER_INTENSITY if !data.is_empty() => s.trigger_intensity = data[0],
                _ => {}
            }
        }
        let msg = match kind {
            VRP_FEEDBACK_RUMBLE if data.len() >= 2 => Msg::Rumble(data[0] as f32 / 255.0, data[1] as f32 / 255.0),
            VRP_FEEDBACK_TRIGGERS if data.len() >= 22 => {
                Msg::Triggers(data[0], data[2..12].to_vec(), data[1], data[12..22].to_vec())
            }
            VRP_FEEDBACK_HAPTICS if data.len() >= 4 && data.len() % 4 == 0 => {
                Msg::Haptics(data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
            }
            VRP_FEEDBACK_HAPTIC_INTENSITY if !data.is_empty() => Msg::HapticGain(intensity_gain(data[0])),
            VRP_FEEDBACK_TRIGGER_INTENSITY if !data.is_empty() => Msg::TriggerGain(intensity_gain(data[0])),
            _ => return,
        };
        let _ = self.tx.send(msg);
    }

    /// Triggers off, motors stopped. Call when the session ends.
    pub fn reset(&self) {
        let (tx, rx) = channel();
        if self.tx.send(Msg::Reset(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
        on_main(|| {
            for ds in dualsenses() {
                unsafe {
                    ds.leftTrigger().setModeOff();
                    ds.rightTrigger().setModeOff();
                }
            }
        });
    }

    /// Local check of the Mac -> controller half: a short rumble on every
    /// controller with haptics and trigger effects for a few seconds.
    pub fn test() {
        std::thread::spawn(|| {
            let motors: Vec<RumbleMotors> = unsafe { GCController::controllers() }.iter().filter_map(|c| RumbleMotors::new(&c)).collect();
            let mut motors = motors;
            for m in &mut motors {
                m.set(1.0, 1.0);
            }
            std::thread::sleep(Duration::from_millis(500));
            for m in &mut motors {
                m.set(0.0, 0.0);
                m.stop();
            }
        });
        apply_triggers_main(
            TriggerEffect::Weapon { start: 0.2, end: 0.6, strength: 1.0 },
            TriggerEffect::Vibration { start: 0.1, amplitude: 1.0, frequency: 0.15 },
        );
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(4));
            apply_triggers_main(TriggerEffect::Off, TriggerEffect::Off);
        });
    }
}

impl Drop for ControllerFeedback {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Quit);
    }
}

#[derive(Default)]
struct Router {
    haptic_gain: f32,
    trigger_gain: f32,
    last_triggers: Option<(u8, Vec<u8>, u8, Vec<u8>)>,
    rumble: HashMap<usize, RumbleMotors>,
    hd: Option<HdHaptics>,
    hd_checked: bool,
    rumble_level: (f32, f32),
    pcm_level: (f32, f32),
    last_pcm: f64,
    controllers: usize,
}

impl Router {
    fn run(mut self, rx: Receiver<Msg>) {
        self.haptic_gain = 1.0;
        self.trigger_gain = 1.0;
        while let Ok(m) = rx.recv() {
            match m {
                Msg::Rumble(l, r) => {
                    self.rumble_level = (l, r);
                    self.update_motors();
                }
                Msg::Triggers(a, b, c, d) => self.apply_triggers((a, b, c, d)),
                Msg::Haptics(pcm) => self.haptics(&pcm),
                Msg::HapticGain(g) => {
                    self.haptic_gain = g;
                    if let Some(hd) = &self.hd {
                        hd.ring.lock().unwrap().gain = g;
                    }
                    self.update_motors();
                }
                Msg::TriggerGain(g) => {
                    self.trigger_gain = g;
                    if let Some(t) = self.last_triggers.clone() {
                        self.apply_triggers(t);
                    }
                }
                Msg::Tick => {
                    let n = unsafe { GCController::controllers() }.count();
                    if n != self.controllers {
                        // connected/disconnected: rebuild motors, re-apply triggers
                        self.controllers = n;
                        self.rumble.clear();
                        self.hd_checked = false;
                        if let Some(t) = self.last_triggers.clone() {
                            self.apply_triggers(t);
                        }
                    }
                    if self.pcm_level != (0.0, 0.0) && host_now() - self.last_pcm > 0.06 {
                        self.pcm_level = (0.0, 0.0);
                        self.update_motors();
                    }
                }
                Msg::Reset(done) => {
                    self.last_triggers = None;
                    *VIBRATING.lock().unwrap() = (false, false);
                    self.rumble_level = (0.0, 0.0);
                    self.pcm_level = (0.0, 0.0);
                    for m in self.rumble.values_mut() {
                        m.stop();
                    }
                    self.rumble.clear();
                    self.hd = None;
                    self.hd_checked = false;
                    let _ = done.send(());
                }
                Msg::Quit => break,
            }
        }
        for m in self.rumble.values_mut() {
            m.stop();
        }
    }

    fn apply_triggers(&mut self, t: (u8, Vec<u8>, u8, Vec<u8>)) {
        let l = TriggerEffect::new(t.0, &t.1).scaled(self.trigger_gain);
        let r = TriggerEffect::new(t.2, &t.3).scaled(self.trigger_gain);
        *VIBRATING.lock().unwrap() = (l.moves_arm(), r.moves_arm());
        self.last_triggers = Some(t);
        apply_triggers_main(l, r);
    }

    fn haptics(&mut self, pcm: &[i16]) {
        if !self.hd_checked {
            self.hd_checked = true;
            self.hd = HdHaptics::open();
            if let Some(hd) = &self.hd {
                hd.ring.lock().unwrap().gain = self.haptic_gain;
                eprintln!("[pixel] DualSense HD haptics: USB audio route");
            }
            FEEDBACK_STATS.lock().unwrap().hd_route = self.hd.is_some();
        }
        if let Some(hd) = &self.hd {
            hd.push(pcm);
            return;
        }
        self.last_pcm = host_now();
        let (l, r) = haptic_envelope(pcm);
        // Haptic PCM is quiet compared with rumble; x3 brings typical effects to a felt level.
        self.pcm_level = ((l * 3.0).min(1.0), (r * 3.0).min(1.0));
        self.update_motors();
    }

    fn update_motors(&mut self) {
        let l = self.rumble_level.0.max(self.pcm_level.0) * self.haptic_gain;
        let r = self.rumble_level.1.max(self.pcm_level.1) * self.haptic_gain;
        for c in unsafe { GCController::controllers() }.iter() {
            if unsafe { c.haptics() }.is_none() {
                continue;
            }
            let id = Retained::as_ptr(&c) as usize;
            if !self.rumble.contains_key(&id) {
                if let Some(m) = RumbleMotors::new(&c) {
                    self.rumble.insert(id, m);
                }
            }
            if let Some(m) = self.rumble.get_mut(&id) {
                m.set(l, r);
            }
        }
        FEEDBACK_STATS.lock().unwrap().motor_controllers = self.rumble.len();
    }
}

// ---- CoreHaptics motors

struct Motor {
    engine: Retained<CHHapticEngine>,
    player: Retained<ProtocolObject<dyn CHHapticAdvancedPatternPlayer>>,
    level: f32,
}

/// Two continuous haptic players (left handle: low/heavy, right handle:
/// high/light) whose intensity follows the console. One engine when the
/// controller has no per-handle localities.
struct RumbleMotors {
    left: Option<Motor>,
    right: Option<Motor>,
}
unsafe impl Send for RumbleMotors {}

impl RumbleMotors {
    fn new(c: &GCController) -> Option<Self> {
        let h = unsafe { c.haptics() }?;
        let locs = unsafe { h.supportedLocalities() };
        let has = |l: &GCHapticsLocality| locs.iter().any(|x| x.isEqualToString(l));
        let split = unsafe { has(GCHapticsLocalityLeftHandle) && has(GCHapticsLocalityRightHandle) };
        let motor = |loc: &GCHapticsLocality, sharp: f32| -> Option<Motor> {
            unsafe {
                let engine: Option<Retained<CHHapticEngine>> = objc2::msg_send![&*h, createEngineWithLocality: loc];
                let engine = engine?;
                engine.setPlaysHapticsOnly(true);
                engine.setAutoShutdownEnabled(false);
                engine.startAndReturnError().ok()?;
                let p1 = CHHapticEventParameter::initWithParameterID_value(
                    CHHapticEventParameter::alloc(),
                    CHHapticEventParameterIDHapticIntensity,
                    1.0,
                );
                let p2 = CHHapticEventParameter::initWithParameterID_value(
                    CHHapticEventParameter::alloc(),
                    CHHapticEventParameterIDHapticSharpness,
                    sharp,
                );
                let event = CHHapticEvent::initWithEventType_parameters_relativeTime_duration(
                    CHHapticEvent::alloc(),
                    CHHapticEventTypeHapticContinuous,
                    &NSArray::from_retained_slice(&[p1, p2]),
                    0.0,
                    30.0,
                );
                let pattern = CHHapticPattern::initWithEvents_parameters_error(
                    CHHapticPattern::alloc(),
                    &NSArray::from_retained_slice(&[event]),
                    &NSArray::new(),
                )
                .ok()?;
                let player = engine.createAdvancedPlayerWithPattern_error(&pattern).ok()?;
                player.setLoopEnabled(true);
                let zero = CHHapticDynamicParameter::initWithParameterID_value_relativeTime(
                    CHHapticDynamicParameter::alloc(),
                    CHHapticDynamicParameterIDHapticIntensityControl,
                    0.0,
                    0.0,
                );
                let _ = player.sendParameters_atTime_error(&NSArray::from_retained_slice(&[zero]), CHHapticTimeImmediate);
                player.startAtTime_error(CHHapticTimeImmediate).ok()?;
                Some(Motor { engine, player, level: -1.0 })
            }
        };
        let left = motor(unsafe { if split { GCHapticsLocalityLeftHandle } else { GCHapticsLocalityDefault } }, 0.15);
        let right = if split { motor(unsafe { GCHapticsLocalityRightHandle }, 0.85) } else { None };
        if left.is_none() && right.is_none() {
            return None;
        }
        Some(Self { left, right })
    }

    fn set(&mut self, l: f32, r: f32) {
        if self.right.is_none() {
            Self::update(&mut self.left, l.max(r));
        } else {
            Self::update(&mut self.left, l);
            Self::update(&mut self.right, r);
        }
    }

    fn update(m: &mut Option<Motor>, v: f32) {
        let Some(m) = m.as_mut() else { return };
        if (m.level - v).abs() <= 0.015 {
            return;
        }
        m.level = v;
        unsafe {
            let p = CHHapticDynamicParameter::initWithParameterID_value_relativeTime(
                CHHapticDynamicParameter::alloc(),
                CHHapticDynamicParameterIDHapticIntensityControl,
                v,
                0.0,
            );
            let _ = m.player.sendParameters_atTime_error(&NSArray::from_retained_slice(&[p]), CHHapticTimeImmediate);
        }
    }

    fn stop(&mut self) {
        for m in [self.left.take(), self.right.take()].into_iter().flatten() {
            unsafe {
                let _ = m.player.stopAtTime_error(CHHapticTimeImmediate);
                m.engine.stopWithCompletionHandler(std::ptr::null_mut());
            }
        }
    }
}

// ---- DualSense HD haptics over USB audio (raw CoreAudio / AudioToolbox)

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 1],
}

type RenderProc = unsafe extern "C" fn(*mut c_void, *mut u32, *const c_void, u32, u32, *mut AudioBufferList) -> i32;

#[repr(C)]
struct AURenderCallbackStruct {
    proc_: RenderProc,
    ref_con: *mut c_void,
}

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type AudioUnit = *mut c_void;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioComponentFindNext(c: *mut c_void, d: *const AudioComponentDescription) -> *mut c_void;
    fn AudioComponentInstanceNew(c: *mut c_void, out: *mut AudioUnit) -> i32;
    fn AudioComponentInstanceDispose(u: AudioUnit) -> i32;
    fn AudioUnitSetProperty(u: AudioUnit, id: u32, scope: u32, element: u32, data: *const c_void, size: u32) -> i32;
    fn AudioUnitInitialize(u: AudioUnit) -> i32;
    fn AudioUnitUninitialize(u: AudioUnit) -> i32;
    fn AudioOutputUnitStart(u: AudioUnit) -> i32;
    fn AudioOutputUnitStop(u: AudioUnit) -> i32;
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(id: u32, a: *const AudioObjectPropertyAddress, qs: u32, q: *const c_void, size: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(id: u32, a: *const AudioObjectPropertyAddress, qs: u32, q: *const c_void, size: *mut u32, out: *mut c_void) -> i32;
}

const fn fcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

/// 48 kHz stereo haptic samples waiting for the device. Small on purpose:
/// late haptics feel wrong, so the oldest are dropped past 40 ms.
#[derive(Default)]
pub struct HapticRing {
    pub gain: f32,
    buf: Vec<f32>,
    head: usize,
    last: (f32, f32),
    primed: bool,
}

impl HapticRing {
    pub fn new() -> Self {
        Self { gain: 1.0, ..Default::default() }
    }

    const MAX_FRAMES: usize = 1920; // 40 ms
    const PRIME_FRAMES: usize = 720; // 15 ms before (re)starting after an underrun

    pub fn frames(&self) -> usize {
        (self.buf.len() - self.head) / 2
    }

    pub fn push(&mut self, pcm: &[i16], n: usize) {
        if self.head > 0 && self.head * 2 > self.buf.len() {
            self.buf.drain(..self.head);
            self.head = 0;
        }
        for i in 0..pcm.len() / 2 {
            let (l, r) = (pcm[2 * i] as f32 / 32768.0, pcm[2 * i + 1] as f32 / 32768.0);
            for k in 1..=n {
                let t = k as f32 / n as f32;
                self.buf.push(self.last.0 + (l - self.last.0) * t);
                self.buf.push(self.last.1 + (r - self.last.1) * t);
            }
            self.last = (l, r);
        }
        let f = self.frames();
        if f > Self::MAX_FRAMES {
            self.head += (f - Self::MAX_FRAMES) * 2;
        }
    }

    /// Fills `out` (4 channels interleaved: speakers silent, actuators 3-4).
    pub fn pull(&mut self, out: &mut [f32]) {
        if !self.primed && self.frames() >= Self::PRIME_FRAMES {
            self.primed = true;
        }
        for frame in out.chunks_exact_mut(4) {
            let (mut l, mut r) = (0.0, 0.0);
            if self.primed && self.frames() > 0 {
                l = self.buf[self.head] * self.gain;
                r = self.buf[self.head + 1] * self.gain;
                self.head += 2;
            } else {
                self.primed = false;
            }
            frame[0] = 0.0;
            frame[1] = 0.0;
            frame[2] = l.clamp(-1.0, 1.0);
            frame[3] = r.clamp(-1.0, 1.0);
        }
    }
}

struct HdHaptics {
    unit: AudioUnit,
    ring: Arc<Mutex<HapticRing>>,
    _ref: Box<Arc<Mutex<HapticRing>>>,
}
unsafe impl Send for HdHaptics {}

unsafe extern "C" fn hd_render(
    ref_con: *mut c_void,
    _flags: *mut u32,
    _ts: *const c_void,
    _bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> i32 {
    unsafe {
        if data.is_null() || (*data).count == 0 {
            return 0;
        }
        let ring = &*(ref_con as *const Arc<Mutex<HapticRing>>);
        let p = (*data).buffers[0].data as *mut f32;
        if !p.is_null() {
            let out = std::slice::from_raw_parts_mut(p, frames as usize * 4);
            if let Ok(mut r) = ring.try_lock() {
                r.pull(out);
            } else {
                out.fill(0.0);
            }
        }
    }
    0
}

impl HdHaptics {
    const RATE: f64 = 48000.0;
    const UPSAMPLE: usize = 16; // 3 kHz -> 48 kHz

    /// The first output device named DualSense with at least 4 channels (USB only).
    fn find_device() -> Option<u32> {
        unsafe {
            let addr = AudioObjectPropertyAddress { selector: fcc(b"dev#"), scope: fcc(b"glob"), element: 0 };
            let mut size = 0u32;
            if AudioObjectGetPropertyDataSize(1, &addr, 0, std::ptr::null(), &mut size) != 0 {
                return None;
            }
            let mut ids = vec![0u32; size as usize / 4];
            if AudioObjectGetPropertyData(1, &addr, 0, std::ptr::null(), &mut size, ids.as_mut_ptr() as *mut c_void) != 0 {
                return None;
            }
            for id in ids {
                let na = AudioObjectPropertyAddress { selector: fcc(b"lnam"), scope: fcc(b"glob"), element: 0 };
                let mut name: *const objc2_core_foundation::CFString = std::ptr::null();
                let mut ns = std::mem::size_of::<*const c_void>() as u32;
                if AudioObjectGetPropertyData(id, &na, 0, std::ptr::null(), &mut ns, &mut name as *mut _ as *mut c_void) != 0
                    || name.is_null()
                {
                    continue;
                }
                let n = objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new_unchecked(name as *mut objc2_core_foundation::CFString));
                if n.to_string().to_lowercase().contains("dualsense") && Self::output_channels(id) >= 4 {
                    return Some(id);
                }
            }
        }
        None
    }

    fn output_channels(id: u32) -> u32 {
        unsafe {
            let addr = AudioObjectPropertyAddress { selector: fcc(b"slay"), scope: fcc(b"outp"), element: 0 };
            let mut size = 0u32;
            if AudioObjectGetPropertyDataSize(id, &addr, 0, std::ptr::null(), &mut size) != 0 || size == 0 {
                return 0;
            }
            let mut raw = vec![0u64; size as usize / 8 + 1];
            if AudioObjectGetPropertyData(id, &addr, 0, std::ptr::null(), &mut size, raw.as_mut_ptr() as *mut c_void) != 0 {
                return 0;
            }
            let p = raw.as_ptr() as *const u8;
            let count = *(p as *const u32);
            // AudioBuffer entries start at offset 8 (u32 count + padding), 16 bytes each.
            (0..count as usize).map(|i| *(p.add(8 + i * 16) as *const u32)).sum()
        }
    }

    fn open() -> Option<HdHaptics> {
        let dev = Self::find_device()?;
        unsafe {
            let desc = AudioComponentDescription {
                component_type: fcc(b"auou"),
                component_sub_type: fcc(b"ahal"),
                component_manufacturer: fcc(b"appl"),
                ..Default::default()
            };
            let comp = AudioComponentFindNext(std::ptr::null_mut(), &desc);
            if comp.is_null() {
                return None;
            }
            let mut u: AudioUnit = std::ptr::null_mut();
            if AudioComponentInstanceNew(comp, &mut u) != 0 || u.is_null() {
                return None;
            }
            let ring = Arc::new(Mutex::new(HapticRing::new()));
            let boxed = Box::new(ring.clone());
            let fmt = AudioStreamBasicDescription {
                sample_rate: Self::RATE,
                format_id: fcc(b"lpcm"),
                format_flags: 1 | 8, // float | packed
                bytes_per_packet: 16,
                frames_per_packet: 1,
                bytes_per_frame: 16,
                channels_per_frame: 4,
                bits_per_channel: 32,
                reserved: 0,
            };
            let cb = AURenderCallbackStruct { proc_: hd_render, ref_con: &*boxed as *const Arc<Mutex<HapticRing>> as *mut c_void };
            // kAudioOutputUnitProperty_CurrentDevice 2000, StreamFormat 8, SetRenderCallback 23
            let ok = AudioUnitSetProperty(u, 2000, 0, 0, &dev as *const u32 as *const c_void, 4) == 0
                && AudioUnitSetProperty(u, 8, 1, 0, &fmt as *const _ as *const c_void, std::mem::size_of_val(&fmt) as u32) == 0
                && AudioUnitSetProperty(u, 23, 1, 0, &cb as *const _ as *const c_void, std::mem::size_of_val(&cb) as u32) == 0
                && AudioUnitInitialize(u) == 0
                && AudioOutputUnitStart(u) == 0;
            if !ok {
                AudioComponentInstanceDispose(u);
                return None;
            }
            Some(HdHaptics { unit: u, ring, _ref: boxed })
        }
    }

    fn push(&self, pcm: &[i16]) {
        self.ring.lock().unwrap().push(pcm, Self::UPSAMPLE);
    }
}

impl Drop for HdHaptics {
    fn drop(&mut self) {
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
        }
    }
}

#[allow(dead_code)]
fn _player_trait(_: &dyn CHHapticPatternPlayer) {}
