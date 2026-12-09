// SPDX-License-Identifier: GPL-3.0-only
//! Gamepad forwarding (GameController -> DualSense layout) plus the on-screen
//! controller, mapped keyboard and UI-injected buttons, merged into one state
//! sent to the console.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use chiaki_sys::*;
use objc2::rc::Retained;
use objc2_game_controller::{
    GCController, GCControllerButtonInput, GCDevice, GCDualSenseGamepad, GCExtendedGamepad, GCSystemGestureState,
};

use crate::feedback::vibrating_triggers;
use crate::keyboard::MappedPadState;

/// DualSense buttons for the on-screen controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PadButton {
    Cross,
    Circle,
    Square,
    Triangle,
    Up,
    Down,
    Left,
    Right,
    L1,
    R1,
    L2,
    R2,
    L3,
    R3,
    Options,
    Create,
    Touchpad,
    Ps,
}

impl PadButton {
    pub fn bit(self) -> u32 {
        use PadButton::*;
        match self {
            Cross => VRP_BTN_CROSS,
            Circle => VRP_BTN_CIRCLE,
            Square => VRP_BTN_SQUARE,
            Triangle => VRP_BTN_TRIANGLE,
            Up => VRP_BTN_DPAD_UP,
            Down => VRP_BTN_DPAD_DOWN,
            Left => VRP_BTN_DPAD_LEFT,
            Right => VRP_BTN_DPAD_RIGHT,
            L1 => VRP_BTN_L1,
            R1 => VRP_BTN_R1,
            L3 => VRP_BTN_L3,
            R3 => VRP_BTN_R3,
            Options => VRP_BTN_OPTIONS,
            Create => VRP_BTN_CREATE,
            Touchpad => VRP_BTN_TOUCHPAD,
            Ps => VRP_BTN_PS,
            L2 | R2 => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VirtualAxes {
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub l2: u8,
    pub r2: u8,
}

/// Controller state in console units, for drawing the controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadSnapshot {
    pub buttons: u32,
    pub l2: u8,
    pub r2: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

impl From<VRPController> for PadSnapshot {
    fn from(c: VRPController) -> Self {
        Self { buttons: c.buttons, l2: c.l2, r2: c.r2, lx: c.left_x, ly: c.left_y, rx: c.right_x, ry: c.right_y }
    }
}

impl PadSnapshot {
    pub fn is_down(&self, b: PadButton) -> bool {
        match b {
            PadButton::L2 => self.l2 > 20,
            PadButton::R2 => self.r2 > 20,
            _ => self.buttons & b.bit() != 0,
        }
    }

    /// The controller connected to this Mac, read directly (no session needed).
    pub fn physical() -> Option<PadSnapshot> {
        let pad = current_pad()?;
        let mut s = PadSnapshot::default();
        let raw = read_buttons(&pad);
        s.buttons = raw;
        unsafe {
            s.l2 = (pad.leftTrigger().value() * 255.0).min(255.0) as u8;
            s.r2 = (pad.rightTrigger().value() * 255.0).min(255.0) as u8;
            let ax = |v: f32| (v * 32767.0).clamp(-32767.0, 32767.0) as i16;
            s.lx = ax(pad.leftThumbstick().xAxis().value());
            s.ly = ax(-pad.leftThumbstick().yAxis().value());
            s.rx = ax(pad.rightThumbstick().xAxis().value());
            s.ry = ax(-pad.rightThumbstick().yAxis().value());
        }
        Some(s)
    }
}

/// Gyroscope/accelerometer of the controller connected to this Mac.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadMotion {
    /// Gravity in g (x right, y up out of the face, z toward the player).
    pub gravity: (f64, f64, f64),
    /// Rotation rate, rad/s.
    pub rotation: (f64, f64, f64),
}

impl PadMotion {
    pub fn read() -> Option<PadMotion> {
        unsafe {
            let c = GCController::current()?;
            let m = c.motion()?;
            if m.sensorsRequireManualActivation() && !m.sensorsActive() {
                m.setSensorsActive(true);
            }
            let g = if m.hasGravityAndUserAcceleration() { m.gravity() } else { m.acceleration() };
            let r = if m.hasRotationRate() { m.rotationRate() } else { objc2_game_controller::GCRotationRate { x: 0.0, y: 0.0, z: 0.0 } };
            Some(PadMotion { gravity: (g.x, g.y, g.z), rotation: (r.x, r.y, r.z) })
        }
    }
}

fn current_pad() -> Option<Retained<GCExtendedGamepad>> {
    unsafe { GCController::current()?.extendedGamepad() }
}

pub fn controller_names() -> Vec<String> {
    unsafe { GCController::controllers() }
        .iter()
        .map(|c| unsafe { c.vendorName() }.map(|n| n.to_string()).unwrap_or("Controller".into()))
        .collect()
}

pub fn has_dualsense() -> bool {
    unsafe { GCController::controllers() }
        .iter()
        .any(|c| unsafe { c.extendedGamepad() }.is_some_and(|p| p.downcast_ref::<GCDualSenseGamepad>().is_some()))
}

fn pressed(b: Option<Retained<GCControllerButtonInput>>) -> bool {
    b.is_some_and(|b| unsafe { b.isPressed() })
}

fn read_buttons(pad: &GCExtendedGamepad) -> u32 {
    let mut s = 0u32;
    let mut bit = |on: bool, v: u32| {
        if on {
            s |= v;
        }
    };
    unsafe {
        bit(pad.buttonA().isPressed(), VRP_BTN_CROSS);
        bit(pad.buttonB().isPressed(), VRP_BTN_CIRCLE);
        bit(pad.buttonX().isPressed(), VRP_BTN_SQUARE);
        bit(pad.buttonY().isPressed(), VRP_BTN_TRIANGLE);
        let d = pad.dpad();
        bit(d.left().isPressed(), VRP_BTN_DPAD_LEFT);
        bit(d.right().isPressed(), VRP_BTN_DPAD_RIGHT);
        bit(d.up().isPressed(), VRP_BTN_DPAD_UP);
        bit(d.down().isPressed(), VRP_BTN_DPAD_DOWN);
        bit(pad.leftShoulder().isPressed(), VRP_BTN_L1);
        bit(pad.rightShoulder().isPressed(), VRP_BTN_R1);
        bit(pressed(pad.leftThumbstickButton()), VRP_BTN_L3);
        bit(pressed(pad.rightThumbstickButton()), VRP_BTN_R3);
        bit(pad.buttonMenu().isPressed(), VRP_BTN_OPTIONS);
        bit(pressed(pad.buttonOptions()), VRP_BTN_CREATE);
        bit(pressed(pad.buttonHome()), VRP_BTN_PS);
        if let Some(ds) = pad.downcast_ref::<GCDualSenseGamepad>() {
            bit(ds.touchpadButton().isPressed(), VRP_BTN_TOUCHPAD);
        }
    }
    s
}

/// macOS reserves the controller's Home/PS button for Launchpad or the game
/// overlay. While streaming, deliver those presses to Pixel instead.
pub fn claim_system_buttons(claim: bool) {
    let state = if claim { GCSystemGestureState::Disabled } else { GCSystemGestureState::Enabled };
    for c in unsafe { GCController::controllers() }.iter() {
        if let Some(p) = unsafe { c.extendedGamepad() } {
            unsafe {
                if let Some(h) = p.buttonHome() {
                    h.setPreferredSystemGestureState(state);
                }
                p.buttonMenu().setPreferredSystemGestureState(state);
                if let Some(o) = p.buttonOptions() {
                    o.setPreferredSystemGestureState(state);
                }
            }
        }
    }
}

pub struct Inputs {
    /// Buttons pressed from the app UI (PS button without a controller), OR'ed in.
    pub injected: u32,
    /// On-screen sticks and triggers; non-zero values override the physical pad.
    pub virtual_axes: VirtualAxes,
    /// Mapped keyboard/mouse input; like the on-screen controller, it wins over the physical pad.
    pub keyboard: MappedPadState,
    pub ignore_physical: bool,
}

/// Polls the controller at 1 kHz on its own thread and sends changes.
pub struct GamepadForwarder {
    pub inputs: Arc<Mutex<Inputs>>,
    pub last_sent: Arc<Mutex<VRPController>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl GamepadForwarder {
    pub fn new(send: impl Fn(VRPController) + Send + 'static) -> Self {
        unsafe { GCController::setShouldMonitorBackgroundEvents(true) };
        claim_system_buttons(true);
        let inputs = Arc::new(Mutex::new(Inputs {
            injected: 0,
            virtual_axes: VirtualAxes::default(),
            keyboard: MappedPadState::default(),
            ignore_physical: false,
        }));
        let last_sent = Arc::new(Mutex::new(VRPController::default()));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (i2, l2, w2, s2) = (inputs.clone(), last_sent.clone(), wake.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("pixel.gamepad".into())
            .spawn(move || {
                crate::set_thread_qos(crate::Qos::UserInteractive);
                let mut last = VRPController::default();
                let mut tick = 0u32;
                while !s2.load(Ordering::Relaxed) {
                    let s = poll(&i2.lock().unwrap());
                    if s != last {
                        last = s;
                        *l2.lock().unwrap() = s;
                        send(s);
                    }
                    tick = tick.wrapping_add(1);
                    if tick % 1000 == 0 {
                        claim_system_buttons(true); // controllers connected meanwhile
                    }
                    let (m, c) = &*w2;
                    let g = m.lock().unwrap();
                    let (mut g, _) = c.wait_timeout(g, Duration::from_millis(1)).unwrap();
                    *g = false;
                }
            })
            .ok();
        Self { inputs, last_sent, wake, stop, thread }
    }

    /// Forward the current state right away (keyboard events).
    pub fn send_now(&self) {
        let (m, c) = &*self.wake;
        *m.lock().unwrap() = true;
        c.notify_one();
    }
}

impl Drop for GamepadForwarder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.send_now();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // Give the Home button back.
        claim_system_buttons(false);
    }
}

fn poll(inp: &Inputs) -> VRPController {
    let mut s = VRPController::default();
    if !inp.ignore_physical {
        if let Some(pad) = current_pad() {
            s.buttons = read_buttons(&pad);
            // Deadzones: worn sticks and triggers report small values at rest,
            // and a DualSense's adaptive-trigger motor nudges the arm by itself.
            // While the console runs a vibration effect on a trigger, use 30 %.
            let (vl, vr) = vibrating_triggers();
            let trig = |v: f32, vib: bool| {
                let dz = if vib { 0.30 } else { 0.12 };
                if v < dz { 0 } else { ((v - dz) / (1.0 - dz) * 255.0).min(255.0) as u8 }
            };
            let stick = |x: f32, y: f32| -> (i16, i16) {
                let m = (x * x + y * y).sqrt();
                if m <= 0.08 {
                    return (0, 0);
                }
                let k = ((m - 0.08) / 0.92).min(1.0) / m; // radial deadzone, rescaled to full range
                (
                    (x * k * 32767.0).clamp(-32767.0, 32767.0) as i16,
                    (-y * k * 32767.0).clamp(-32767.0, 32767.0) as i16,
                )
            };
            unsafe {
                s.l2 = trig(pad.leftTrigger().value(), vl);
                s.r2 = trig(pad.rightTrigger().value(), vr);
                let (l, r) = (pad.leftThumbstick(), pad.rightThumbstick());
                (s.left_x, s.left_y) = stick(l.xAxis().value(), l.yAxis().value());
                (s.right_x, s.right_y) = stick(r.xAxis().value(), r.yAxis().value());
            }
        }
    }
    let (va, kb) = (inp.virtual_axes, inp.keyboard);
    s.buttons |= inp.injected | kb.buttons;
    s.l2 = s.l2.max(va.l2).max(kb.l2);
    s.r2 = s.r2.max(va.r2).max(kb.r2);
    if va.lx != 0 || va.ly != 0 {
        (s.left_x, s.left_y) = (va.lx, va.ly);
    }
    if va.rx != 0 || va.ry != 0 {
        (s.right_x, s.right_y) = (va.rx, va.ry);
    }
    if kb.lx != 0 || kb.ly != 0 {
        (s.left_x, s.left_y) = (kb.lx, kb.ly);
    }
    if kb.rx != 0 || kb.ry != 0 {
        (s.right_x, s.right_y) = (kb.rx, kb.ry);
    }
    s
}
