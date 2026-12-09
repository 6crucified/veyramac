// SPDX-License-Identifier: GPL-3.0-only
//! Keyboard and mouse buttons mapped onto DualSense controls for Remote Play.
//! Pure data: the app captures the events, this turns the set of held inputs
//! into a controller state. JSON layout matches the Swift app's settings.

use std::collections::{BTreeMap, HashSet};

use chiaki_sys::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyKind {
    Key,
    MouseLeft,
    MouseRight,
}

/// A key or mouse button. Keys are macOS virtual key codes; `label` is display only.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InputKey {
    pub kind: KeyKind,
    #[serde(default)]
    pub code: u16,
    pub label: String,
}

impl InputKey {
    pub fn key(code: u16, label: &str) -> Self {
        Self { kind: KeyKind::Key, code, label: label.into() }
    }
    pub fn mouse_left() -> Self {
        Self { kind: KeyKind::MouseLeft, code: 0, label: "Left click".into() }
    }
    pub fn mouse_right() -> Self {
        Self { kind: KeyKind::MouseRight, code: 0, label: "Right click".into() }
    }
}

// Identity ignores the label (it depends on the keyboard layout at capture time).
impl PartialEq for InputKey {
    fn eq(&self, o: &Self) -> bool {
        self.kind == o.kind && self.code == o.code
    }
}
impl Eq for InputKey {}
impl std::hash::Hash for InputKey {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.kind.hash(h);
        self.code.hash(h);
    }
}

/// A controller input a key can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PadTarget {
    Cross,
    Circle,
    Square,
    Triangle,
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    L1,
    R1,
    L2,
    R2,
    L3,
    R3,
    LeftUp,
    LeftDown,
    LeftLeft,
    LeftRight,
    RightUp,
    RightDown,
    RightLeft,
    RightRight,
    /// Hold to steer the right stick (camera) with mouse movement.
    MouseLook,
    Options,
    Create,
    Touchpad,
    Ps,
}

impl PadTarget {
    pub const ALL: [PadTarget; 27] = [
        PadTarget::Cross,
        PadTarget::Circle,
        PadTarget::Square,
        PadTarget::Triangle,
        PadTarget::DpadUp,
        PadTarget::DpadDown,
        PadTarget::DpadLeft,
        PadTarget::DpadRight,
        PadTarget::L1,
        PadTarget::R1,
        PadTarget::L2,
        PadTarget::R2,
        PadTarget::L3,
        PadTarget::R3,
        PadTarget::LeftUp,
        PadTarget::LeftDown,
        PadTarget::LeftLeft,
        PadTarget::LeftRight,
        PadTarget::RightUp,
        PadTarget::RightDown,
        PadTarget::RightLeft,
        PadTarget::RightRight,
        PadTarget::MouseLook,
        PadTarget::Options,
        PadTarget::Create,
        PadTarget::Touchpad,
        PadTarget::Ps,
    ];

    pub fn title(self) -> &'static str {
        use PadTarget::*;
        match self {
            Cross => "Cross",
            Circle => "Circle",
            Square => "Square",
            Triangle => "Triangle",
            DpadUp => "D-pad up",
            DpadDown => "D-pad down",
            DpadLeft => "D-pad left",
            DpadRight => "D-pad right",
            L1 => "L1",
            R1 => "R1",
            L2 => "L2",
            R2 => "R2",
            L3 => "L3 (left stick press)",
            R3 => "R3 (right stick press)",
            LeftUp => "Left stick up",
            LeftDown => "Left stick down",
            LeftLeft => "Left stick left",
            LeftRight => "Left stick right",
            RightUp => "Right stick up",
            RightDown => "Right stick down",
            RightLeft => "Right stick left",
            RightRight => "Right stick right",
            MouseLook => "Camera: hold, move mouse",
            Options => "Options",
            Create => "Create",
            Touchpad => "Touchpad press",
            Ps => "PS button",
        }
    }

    pub fn bit(self) -> u32 {
        use PadTarget::*;
        match self {
            Cross => VRP_BTN_CROSS,
            Circle => VRP_BTN_CIRCLE,
            Square => VRP_BTN_SQUARE,
            Triangle => VRP_BTN_TRIANGLE,
            DpadUp => VRP_BTN_DPAD_UP,
            DpadDown => VRP_BTN_DPAD_DOWN,
            DpadLeft => VRP_BTN_DPAD_LEFT,
            DpadRight => VRP_BTN_DPAD_RIGHT,
            L1 => VRP_BTN_L1,
            R1 => VRP_BTN_R1,
            L3 => VRP_BTN_L3,
            R3 => VRP_BTN_R3,
            Options => VRP_BTN_OPTIONS,
            Create => VRP_BTN_CREATE,
            Touchpad => VRP_BTN_TOUCHPAD,
            Ps => VRP_BTN_PS,
            _ => 0,
        }
    }
}

/// Controller state produced by mapped keys (console units: sticks
/// -32767...32767 with y down positive, triggers 0-255).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappedPadState {
    pub buttons: u32,
    pub l2: u8,
    pub r2: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeyboardMapping {
    pub enabled: bool,
    /// One input per controller target.
    pub bindings: BTreeMap<PadTarget, InputKey>,
}

// Stored by raw value so targets added later don't break old data.
impl<'de> Deserialize<'de> for KeyboardMapping {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            enabled: Option<bool>,
            #[serde(default)]
            bindings: BTreeMap<String, InputKey>,
        }
        let r = Raw::deserialize(d)?;
        let bindings = r
            .bindings
            .into_iter()
            .filter_map(|(k, v)| serde_json::from_value::<PadTarget>(serde_json::Value::String(k)).ok().map(|t| (t, v)))
            .collect();
        Ok(Self { enabled: r.enabled.unwrap_or(true), bindings })
    }
}

impl Default for KeyboardMapping {
    fn default() -> Self {
        Self { enabled: true, bindings: gta6().bindings }
    }
}

impl KeyboardMapping {
    /// Assigns `key` to `target`, removing it from any other target.
    pub fn bind(&mut self, target: PadTarget, key: InputKey) {
        self.bindings.retain(|t, k| *k != key || *t == target);
        self.bindings.insert(target, key);
    }

    pub fn is_bound(&self, key: &InputKey) -> bool {
        self.bindings.values().any(|k| k == key)
    }

    /// Controller state for the inputs currently held.
    pub fn state(&self, held: &HashSet<InputKey>) -> MappedPadState {
        let mut s = MappedPadState::default();
        if !self.enabled {
            return s;
        }
        let on = |t: PadTarget| self.bindings.get(&t).is_some_and(|k| held.contains(k));
        for t in PadTarget::ALL {
            if t.bit() != 0 && on(t) {
                s.buttons |= t.bit();
            }
        }
        if on(PadTarget::L2) {
            s.l2 = 255;
        }
        if on(PadTarget::R2) {
            s.r2 = 255;
        }
        let stick = |up, down, left, right| -> (i16, i16) {
            let (mut x, mut y) = (0.0f64, 0.0f64);
            if on(left) {
                x -= 1.0;
            }
            if on(right) {
                x += 1.0;
            }
            if on(up) {
                y -= 1.0;
            }
            if on(down) {
                y += 1.0;
            }
            let m = (x * x + y * y).sqrt();
            if m == 0.0 {
                return (0, 0);
            }
            // diagonals keep full deflection
            ((x / m * 32767.0).round() as i16, (y / m * 32767.0).round() as i16)
        };
        use PadTarget::*;
        (s.lx, s.ly) = stick(LeftUp, LeftDown, LeftLeft, LeftRight);
        (s.rx, s.ry) = stick(RightUp, RightDown, RightLeft, RightRight);
        s
    }
}

/// A built-in key layout, optionally tied to a game (`game_key`).
#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub game_key: Option<&'static str>,
    pub bindings: BTreeMap<PadTarget, InputKey>,
    /// What each control does in the game, shown beside the key.
    pub actions: BTreeMap<PadTarget, &'static str>,
}

/// GTA VI (PS5 default control scheme), ported to PC-style keys: WASD to move,
/// hold right click and move the mouse to look, left click shoots/accelerates,
/// E aims/brakes. Keys are positions, so an AZERTY keyboard gets ZQSD.
pub fn gta6() -> KeyboardPreset {
    use PadTarget::*;
    let k = InputKey::key;
    let bindings = BTreeMap::from([
        (LeftUp, k(13, "W")),
        (LeftLeft, k(0, "A")),
        (LeftDown, k(1, "S")),
        (LeftRight, k(2, "D")),
        (RightUp, k(126, "↑")),
        (RightLeft, k(123, "←")),
        (RightDown, k(125, "↓")),
        (RightRight, k(124, "→")),
        (Cross, k(49, "Space")),
        (Circle, k(8, "C")),
        (Square, k(15, "R")),
        (Triangle, k(3, "F")),
        (L1, k(48, "Tab")),
        (R1, k(12, "Q")),
        (L2, k(14, "E")),
        (R2, InputKey::mouse_left()),
        (MouseLook, InputKey::mouse_right()),
        (L3, k(56, "Shift")),
        (R3, k(9, "V")),
        (DpadUp, k(17, "T")),
        (DpadLeft, k(7, "X")),
        (DpadDown, k(6, "Z")),
        (DpadRight, k(5, "G")),
        (Options, k(53, "Esc")),
        (Touchpad, k(46, "M")),
    ]);
    let actions = BTreeMap::from([
        (LeftUp, "Move · steer"),
        (LeftDown, "Move · steer"),
        (LeftLeft, "Move · steer"),
        (LeftRight, "Move · steer"),
        (RightUp, "Camera"),
        (RightDown, "Camera"),
        (RightLeft, "Camera"),
        (RightRight, "Camera"),
        (MouseLook, "Look around"),
        (Cross, "Jump / climb · Handbrake · Open parachute"),
        (Circle, "Crouch · Headlights · Bunny hop"),
        (Square, "Melee · Roll left (aircraft)"),
        (Triangle, "Interact · Enter / exit vehicle · Quick weapon swap"),
        (L1, "Holster weapon"),
        (R1, "Take cover · Shoot from vehicle · Dive"),
        (L2, "Aim · Brake / reverse"),
        (R2, "Shoot · Accelerate"),
        (L3, "Sprint · Horn / nitro · Landing gear"),
        (R3, "Look behind · Throw trajectory"),
        (DpadUp, "Phone · Zoom in"),
        (DpadLeft, "Radio · Swap shoulder · Left indicator"),
        (DpadDown, "Objective / mini-map · Zoom out"),
        (DpadRight, "Drop explosives · Right indicator"),
        (Options, "Pause"),
        (Touchpad, "Map"),
    ]);
    KeyboardPreset { id: "gta6", name: "Grand Theft Auto VI", game_key: Some("gta6"), bindings, actions }
}

pub fn presets() -> Vec<KeyboardPreset> {
    vec![gta6()]
}

pub fn preset_for_game(key: Option<&str>) -> Option<KeyboardPreset> {
    key.and_then(|k| presets().into_iter().find(|p| p.game_key == Some(k)))
}

/// Turns mouse movement into right-stick deflection while the look key is
/// held. Mouse speed maps to stick deflection, lifted past the deadzone games
/// put around the stick centre, lightly smoothed.
#[derive(Clone, Debug)]
pub struct MouseLook {
    /// 1 = full deflection at 1000 px/s of mouse movement.
    pub sensitivity: f64,
    pub deadzone: f64,
    dx: f64,
    dy: f64,
    out: (f64, f64),
}

impl MouseLook {
    pub fn new(sensitivity: f64) -> Self {
        Self { sensitivity, deadzone: 0.15, dx: 0.0, dy: 0.0, out: (0.0, 0.0) }
    }

    /// Mouse deltas in points (y down positive, like the stick).
    pub fn add(&mut self, dx: f64, dy: f64) {
        self.dx += dx;
        self.dy += dy;
    }

    /// Stick for the last `dt` seconds of movement; call at a steady rate.
    pub fn tick(&mut self, dt: f64) -> (i16, i16) {
        let full = 1000.0 / self.sensitivity.max(0.05);
        let dz = self.deadzone;
        let shape = |d: f64| {
            let v = d / dt / full;
            if v.abs() <= 0.002 {
                return 0.0;
            }
            let m = (dz + (1.0 - dz) * v.abs()).min(1.0);
            if v < 0.0 { -m } else { m }
        };
        let (tx, ty) = (shape(self.dx), shape(self.dy));
        self.dx = 0.0;
        self.dy = 0.0;
        self.out = (self.out.0 * 0.35 + tx * 0.65, self.out.1 * 0.35 + ty * 0.65);
        if self.out.0.abs() < 0.01 {
            self.out.0 = 0.0;
        }
        if self.out.1.abs() < 0.01 {
            self.out.1 = 0.0;
        }
        ((self.out.0 * 32767.0).round() as i16, (self.out.1 * 32767.0).round() as i16)
    }

    pub fn reset(&mut self) {
        self.dx = 0.0;
        self.dy = 0.0;
        self.out = (0.0, 0.0);
    }
}
