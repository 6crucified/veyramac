// SPDX-License-Identifier: GPL-3.0-only
//! Keyboard and mouse -> controller during Remote Play (mapping:
//! KeyboardMapping). Keys count while a Pixel window is focused and no text
//! field is being edited; mouse buttons count when clicked on the video. ⌘
//! shortcuts are left alone. Settings use the Swift app's defaults keys.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSCursor, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};
use pixel_engine::Engine;
use pixel_input::keyboard::{InputKey, KeyKind, KeyboardMapping, KeyboardPreset, MappedPadState, MouseLook, PadTarget, gta6};

use crate::native;

thread_local! {
    /// True while one of the app's text fields has focus (keys go to it).
    pub static EDITING_TEXT: Cell<bool> = const { Cell::new(false) };
    /// Video rectangle in window points, top-left origin (clicks on the video).
    pub static VIDEO_RECT: Cell<Option<(f64, f64, f64, f64)>> = const { Cell::new(None) };
    /// Controls drawn over the video (full-screen button): clicks there are
    /// the app's, not the game's. Same coordinates as `VIDEO_RECT`.
    pub static VIDEO_HOLE: Cell<Option<(f64, f64, f64, f64)>> = const { Cell::new(None) };
    /// Set when something visible changed (keys held), so the UI redraws.
    pub static DIRTY: Cell<bool> = const { Cell::new(false) };
}

pub struct KeyboardInput {
    /// Key codes physically held (virtual keyboard display).
    pub physical: HashSet<u16>,
    /// The keys in effect: the active preset with the user's changes to it.
    pub mapping: KeyboardMapping,
    pub preset: KeyboardPreset,
    edits: HashMap<String, BTreeMap<PadTarget, InputKey>>,
    /// Target waiting for a key press (Keyboard pane).
    pub capturing: Option<PadTarget>,
    /// Inputs held right now.
    pub held: HashSet<InputKey>,
    active: bool,
    engine: Option<Arc<Engine>>,
    pub mouse_sensitivity: f64,
    look: MouseLook,
    look_stick: (i16, i16),
    looking: bool,
    monitor: Option<Retained<AnyObject>>,
    timer: Option<Retained<AnyObject>>,
}

impl KeyboardInput {
    pub fn new(engine: Option<Arc<Engine>>) -> Self {
        let mut edits: HashMap<String, BTreeMap<PadTarget, InputKey>> = native::get_data("keyboard.edits")
            .and_then(|d| serde_json::from_slice::<HashMap<String, KeyboardMapping>>(&d).ok())
            .map(|m| m.into_iter().map(|(k, v)| (k, v.bindings)).collect())
            .unwrap_or_default();
        // Mapping saved by the first version (no presets then): keep only its on/off switch.
        if let Some(old) = native::get_data("keyboardMapping").and_then(|d| serde_json::from_slice::<KeyboardMapping>(&d).ok()) {
            native::set_bool("keyboard.enabled", old.enabled);
            native::remove("keyboardMapping");
        }
        edits.retain(|k, _| k == "gta6");
        let p = gta6();
        // Right click moved from L2 to mouse look: carry that over into saved edits.
        if let Some(e) = edits.get_mut("gta6") {
            if !e.contains_key(&PadTarget::MouseLook) && e.get(&PadTarget::L2) == Some(&InputKey::mouse_right()) {
                e.insert(PadTarget::L2, p.bindings[&PadTarget::L2].clone());
                e.insert(PadTarget::MouseLook, InputKey::mouse_right());
            }
        }
        let sens = native::get_f64("keyboard.mouseSensitivity").unwrap_or(1.0);
        let enabled = native::get_bool("keyboard.enabled").unwrap_or(true);
        let bindings = edits.get(p.id).cloned().unwrap_or(p.bindings.clone());
        Self {
            physical: HashSet::new(),
            mapping: KeyboardMapping { enabled, bindings },
            preset: p,
            edits,
            capturing: None,
            held: HashSet::new(),
            active: false,
            engine,
            mouse_sensitivity: sens,
            look: MouseLook::new(sens),
            look_stick: (0, 0),
            looking: false,
            monitor: None,
            timer: None,
        }
    }

    pub fn is_modified(&self) -> bool {
        self.edits.contains_key(self.preset.id)
    }

    /// Saves after an edit (per preset) and sends the new state.
    pub fn changed(&mut self) {
        if self.mapping.bindings == self.preset.bindings {
            self.edits.remove(self.preset.id);
        } else {
            self.edits.insert(self.preset.id.into(), self.mapping.bindings.clone());
        }
        native::set_bool("keyboard.enabled", self.mapping.enabled);
        let out: HashMap<&String, KeyboardMapping> =
            self.edits.iter().map(|(k, v)| (k, KeyboardMapping { enabled: true, bindings: v.clone() })).collect();
        if let Ok(d) = serde_json::to_vec(&out) {
            native::set_data("keyboard.edits", &d);
        }
        self.push();
    }

    pub fn reset_to_defaults(&mut self) {
        self.mapping.bindings = self.preset.bindings.clone();
        self.changed();
    }

    pub fn set_sensitivity(&mut self, v: f64) {
        self.mouse_sensitivity = v;
        self.look.sensitivity = v;
        native::set_f64("keyboard.mouseSensitivity", v);
    }

    /// True while a Remote Play session takes input.
    pub fn set_active(&mut self, on: bool) {
        if self.active == on {
            return;
        }
        self.active = on;
        if !on {
            self.release_all();
        }
        self.push();
    }

    fn push(&self) {
        let Some(e) = &self.engine else { return };
        if !self.active {
            e.remote_play.set_keyboard(MappedPadState::default());
            return;
        }
        let mut s = self.mapping.state(&self.held);
        if self.look_stick != (0, 0) {
            (s.rx, s.ry) = self.look_stick;
        }
        e.remote_play.set_keyboard(s);
    }

    fn set(&mut self, k: InputKey, down: bool, me: &Weak<RefCell<KeyboardInput>>) {
        let changed = if down { self.held.insert(k.clone()) } else { self.held.remove(&k) };
        if !changed {
            return;
        }
        if self.mapping.bindings.get(&PadTarget::MouseLook) == Some(&k) {
            if down { self.start_look(me) } else { self.stop_look() }
        }
        DIRTY.with(|d| d.set(true));
        self.push();
    }

    pub fn release_all(&mut self) {
        self.stop_look();
        if !self.held.is_empty() {
            self.held.clear();
            self.push();
        }
    }

    // ---- mouse look

    fn start_look(&mut self, me: &Weak<RefCell<KeyboardInput>>) {
        if self.looking {
            return;
        }
        self.looking = true;
        self.look.reset();
        // Pin the cursor: movement still reports deltas, the pointer can't hit
        // a screen edge or wander onto other windows.
        unsafe extern "C" {
            fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
        }
        unsafe { CGAssociateMouseAndMouseCursorPosition(0) };
        NSCursor::hide();
        let w = me.clone();
        let block = RcBlock::new(move |_t: NonNull<AnyObject>| {
            if let Some(k) = w.upgrade() {
                let mut k = k.borrow_mut();
                let s = k.look.tick(1.0 / 120.0);
                if s != k.look_stick {
                    k.look_stick = s;
                    k.push();
                }
            }
        });
        let timer: Retained<AnyObject> = unsafe {
            let cls = objc2::class!(NSTimer);
            objc2::msg_send![cls, scheduledTimerWithTimeInterval: 1.0f64 / 120.0, repeats: true, block: &*block]
        };
        self.timer = Some(timer);
    }

    fn stop_look(&mut self) {
        if !self.looking {
            return;
        }
        self.looking = false;
        if let Some(t) = self.timer.take() {
            let _: () = unsafe { objc2::msg_send![&*t, invalidate] };
        }
        unsafe extern "C" {
            fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
        }
        unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
        NSCursor::unhide();
        self.look.reset();
        if self.look_stick != (0, 0) {
            self.look_stick = (0, 0);
            self.push();
        }
    }

    // ---- events

    fn observe_physical(&mut self, e: &NSEvent) {
        let t = e.r#type();
        // keyCode raises an Objective-C exception on mouse events; AppKit
        // catches it and drops the event (no clicks, no window resizing).
        if !matches!(t, NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged) {
            return;
        }
        let code = e.keyCode();
        match t {
            NSEventType::KeyDown if !e.isARepeat() => {
                self.physical.insert(code);
            }
            NSEventType::KeyUp => {
                self.physical.remove(&code);
            }
            NSEventType::FlagsChanged => {
                // Device-dependent bits tell left and right modifiers apart (IOLLEvent.h).
                let raw = e.modifierFlags().0;
                let side: &[(u16, usize)] = &[(56, 0x2), (60, 0x4), (59, 0x1), (62, 0x2000), (58, 0x20), (61, 0x40), (55, 0x8), (54, 0x10)];
                let on = if let Some((_, bit)) = side.iter().find(|s| s.0 == code) {
                    raw & bit != 0
                } else if let Some(f) = modifier_flag(code) {
                    e.modifierFlags().contains(f)
                } else {
                    return;
                };
                if on {
                    self.physical.insert(code);
                } else {
                    self.physical.remove(&code);
                }
                // macOS drops key-up events of keys released while ⌘ is held.
                if (code == 55 || code == 54) && !e.modifierFlags().contains(NSEventModifierFlags::Command) {
                    self.physical.retain(|c| modifier_flag(*c).is_some());
                }
            }
            _ => return,
        }
        DIRTY.with(|d| d.set(true));
    }

    /// false swallows the event.
    fn handle(&mut self, e: &NSEvent, me: &Weak<RefCell<KeyboardInput>>) -> bool {
        self.observe_physical(e);
        if let Some(target) = self.capturing {
            return self.capture(e, target);
        }
        if !self.active || !self.mapping.enabled {
            return true;
        }
        let editing = EDITING_TEXT.with(|t| t.get());
        match e.r#type() {
            NSEventType::MouseMoved | NSEventType::LeftMouseDragged | NSEventType::RightMouseDragged => {
                if self.looking {
                    self.look.add(e.deltaX(), e.deltaY());
                }
                true
            }
            NSEventType::KeyUp => {
                // A held key is always let go, whatever modifiers or focus say now.
                let k = key(e);
                if self.held.contains(&k) {
                    self.set(k, false, me);
                    return false;
                }
                true
            }
            NSEventType::KeyDown => {
                if e.modifierFlags().contains(NSEventModifierFlags::Command) || editing {
                    return true;
                }
                let k = key(e);
                if !self.mapping.is_bound(&k) {
                    return true;
                }
                if !e.isARepeat() {
                    self.set(k, true, me);
                }
                false // no beep, no shortcut
            }
            NSEventType::FlagsChanged => {
                let code = e.keyCode();
                // macOS never sends key-up for keys released while ⌘ is down.
                if (code == 55 || code == 54) && !e.modifierFlags().contains(NSEventModifierFlags::Command) {
                    let held: Vec<_> = self.held.iter().filter(|k| k.kind == KeyKind::Key && modifier_flag(k.code).is_none()).cloned().collect();
                    for k in held {
                        self.set(k, false, me);
                    }
                }
                let k = key(e);
                if let (true, Some(f)) = (self.mapping.is_bound(&k), modifier_flag(code)) {
                    self.set(k, e.modifierFlags().contains(f), me);
                }
                true
            }
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown => {
                let k = if e.r#type() == NSEventType::LeftMouseDown { InputKey::mouse_left() } else { InputKey::mouse_right() };
                if !self.mapping.is_bound(&k) || !on_video(e) {
                    return true;
                }
                self.set(k, true, me);
                false
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp => {
                let k = if e.r#type() == NSEventType::LeftMouseUp { InputKey::mouse_left() } else { InputKey::mouse_right() };
                if !self.held.contains(&k) {
                    return true;
                }
                self.set(k, false, me);
                false
            }
            _ => true,
        }
    }

    fn capture(&mut self, e: &NSEvent, target: PadTarget) -> bool {
        match e.r#type() {
            NSEventType::KeyDown => {
                if e.keyCode() == 53 {
                    self.capturing = None; // Esc cancels
                    DIRTY.with(|d| d.set(true));
                    return false;
                }
                if e.isARepeat() {
                    return false;
                }
                self.mapping.bind(target, key(e));
            }
            NSEventType::FlagsChanged => {
                // Assign a modifier on press, not release.
                match modifier_flag(e.keyCode()) {
                    Some(f) if e.modifierFlags().contains(f) => self.mapping.bind(target, key(e)),
                    _ => return false,
                }
            }
            NSEventType::LeftMouseDown => self.mapping.bind(target, InputKey::mouse_left()),
            NSEventType::RightMouseDown => self.mapping.bind(target, InputKey::mouse_right()),
            _ => return false,
        }
        self.capturing = None;
        self.changed();
        DIRTY.with(|d| d.set(true));
        false
    }
}

/// Installs the app-wide local event monitor (main thread).
pub fn install_monitor(k: &Rc<RefCell<KeyboardInput>>) {
    let weak = Rc::downgrade(k);
    let block = RcBlock::new(move |e: NonNull<NSEvent>| -> *mut NSEvent {
        let ev = unsafe { e.as_ref() };
        let keep = match weak.upgrade() {
            Some(k) => match k.try_borrow_mut() {
                Ok(mut k) => k.handle(ev, &weak),
                Err(_) => true,
            },
            None => true,
        };
        if keep { e.as_ptr() } else { std::ptr::null_mut() }
    });
    let mask = NSEventMask::KeyDown
        | NSEventMask::KeyUp
        | NSEventMask::FlagsChanged
        | NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseUp
        | NSEventMask::RightMouseDown
        | NSEventMask::RightMouseUp
        | NSEventMask::MouseMoved
        | NSEventMask::LeftMouseDragged
        | NSEventMask::RightMouseDragged;
    let m = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
    k.borrow_mut().monitor = m;
}

fn key(e: &NSEvent) -> InputKey {
    InputKey::key(e.keyCode(), &label(e))
}

/// True when the click landed on the video (player or output window).
fn on_video(e: &NSEvent) -> bool {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return false };
    let Some(w) = e.window(mtm) else { return false };
    if w.contentView().is_some_and(|v| v.class().name().to_str().unwrap_or("") == "NSView" && w.styleMask().0 == 0) {
        return true; // full-screen output window (borderless, plain layer view)
    }
    let Some(view) = w.contentView() else { return false };
    let h = view.frame().size.height;
    let p = e.locationInWindow();
    let (x, y) = (p.x, h - p.y);
    let inside = |(rx, ry, rw, rh): (f64, f64, f64, f64)| x >= rx && x <= rx + rw && y >= ry && y <= ry + rh;
    VIDEO_RECT.with(|r| r.get()).is_some_and(inside) && !VIDEO_HOLE.with(|r| r.get()).is_some_and(inside)
}

pub fn modifier_flag(code: u16) -> Option<NSEventModifierFlags> {
    Some(match code {
        55 | 54 => NSEventModifierFlags::Command,
        56 | 60 => NSEventModifierFlags::Shift,
        59 | 62 => NSEventModifierFlags::Control,
        58 | 61 => NSEventModifierFlags::Option,
        57 => NSEventModifierFlags::CapsLock,
        63 => NSEventModifierFlags::Function,
        _ => return None,
    })
}

fn names(code: u16) -> Option<&'static str> {
    Some(match code {
        36 => "Return",
        48 => "Tab",
        49 => "Space",
        51 => "Delete",
        53 => "Esc",
        117 => "⌦",
        56 => "Shift",
        60 => "Right Shift",
        59 => "Control",
        62 => "Right Control",
        58 => "Option",
        61 => "Right Option",
        57 => "Caps Lock",
        63 => "fn",
        123 => "←",
        124 => "→",
        125 => "↓",
        126 => "↑",
        115 => "Home",
        119 => "End",
        116 => "Page Up",
        121 => "Page Down",
        76 => "Enter",
        122 => "F1",
        120 => "F2",
        99 => "F3",
        118 => "F4",
        96 => "F5",
        97 => "F6",
        98 => "F7",
        100 => "F8",
        101 => "F9",
        109 => "F10",
        103 => "F11",
        111 => "F12",
        _ => return None,
    })
}

fn label(e: &NSEvent) -> String {
    if let Some(n) = names(e.keyCode()) {
        return n.into();
    }
    if matches!(e.r#type(), NSEventType::KeyDown | NSEventType::KeyUp) {
        if let Some(c) = e.charactersIgnoringModifiers() {
            let s = c.to_string();
            if !s.is_empty() && s.chars().all(|ch| !ch.is_control()) {
                return s.to_uppercase();
            }
        }
    }
    format!("Key {}", e.keyCode())
}

// ---- keyboard layout (characters per key for the current input source)

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(src: *mut c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn LMGetKbdType() -> u8;
    fn KBGetLayoutType(kbd: i16) -> u32;
    fn UCKeyTranslate(
        layout: *const c_void,
        code: u16,
        action: u16,
        modifiers: u32,
        kbd_type: u32,
        options: u32,
        dead: *mut u32,
        max: usize,
        len: *mut usize,
        chars: *mut u16,
    ) -> i32;
    fn CFDataGetBytePtr(d: *const c_void) -> *const u8;
    fn CFRelease(o: *const c_void);
}

/// The character a key types with no modifiers in the current layout.
pub fn character(code: u16) -> Option<String> {
    unsafe {
        let src = TISCopyCurrentKeyboardLayoutInputSource();
        if src.is_null() {
            return None;
        }
        let data = TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData);
        let r = if data.is_null() {
            None
        } else {
            let layout = CFDataGetBytePtr(data) as *const c_void;
            let mut dead = 0u32;
            let mut chars = [0u16; 4];
            let mut n = 0usize;
            // kUCKeyActionDisplay = 3, kUCKeyTranslateNoDeadKeysBit = 0
            let err = UCKeyTranslate(layout, code, 3, 0, LMGetKbdType() as u32, 1, &mut dead, 4, &mut n, chars.as_mut_ptr());
            if err == 0 && n > 0 {
                let s = String::from_utf16_lossy(&chars[..n]).trim().to_string();
                (!s.is_empty() && s.chars().all(|c| !c.is_control() && (c as u32) < 0xF700)).then(|| s.to_uppercase())
            } else {
                None
            }
        };
        CFRelease(src);
        r
    }
}

pub fn is_iso() -> bool {
    // kKeyboardISO = 1
    unsafe { KBGetLayoutType(LMGetKbdType() as i16) == 1 }
}

/// Name to show for a bound input: the current layout's character for
/// printing keys (Z on AZERTY for the W position), else the stored label.
pub fn display_name(k: &InputKey) -> String {
    if k.kind != KeyKind::Key || k.label.chars().count() != 1 {
        return k.label.clone();
    }
    character(k.code).unwrap_or(k.label.clone())
}
