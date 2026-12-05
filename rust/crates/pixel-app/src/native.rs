// SPDX-License-Identifier: GPL-3.0-only
//! Small AppKit helpers: native pop-up menus (the app's drop-downs, like the
//! SwiftUI app's NSMenu), open panels, alerts, user defaults, the window's
//! NSView and screens.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSAlert, NSEvent, NSMenu, NSMenuItem, NSOpenPanel, NSScreen, NSView, NSWindow};
use objc2_foundation::{NSArray, NSString, NSURL, NSUserDefaults};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PixelMenuTarget"]
    #[ivars = Cell<isize>]
    struct MenuTarget;

    unsafe impl NSObjectProtocol for MenuTarget {}

    impl MenuTarget {
        #[unsafe(method(pick:))]
        fn pick(&self, item: &NSMenuItem) {
            self.ivars().set(item.tag());
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::new(-1));
        unsafe { msg_send![super(this), init] }
    }
}

/// Pops a native menu at the mouse and returns the chosen index (blocks
/// while the menu is open, like any AppKit menu).
pub fn pop_menu(options: &[String], selected: Option<usize>, disabled: &[usize]) -> Option<usize> {
    let mtm = MainThreadMarker::new()?;
    if options.is_empty() {
        return None;
    }
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let target = MenuTarget::new(mtm);
    for (i, o) in options.iter().enumerate() {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(o), Some(sel!(pick:)), &NSString::new())
        };
        item.setTag(i as isize);
        unsafe { item.setTarget(Some(&target)) };
        item.setState(if Some(i) == selected { 1 } else { 0 });
        item.setEnabled(!disabled.contains(&i));
        menu.addItem(&item);
    }
    let p = NSEvent::mouseLocation();
    let at = objc2_core_foundation::CGPoint::new(p.x - 20.0, p.y - 14.0);
    menu.popUpMenuPositioningItem_atLocation_inView(None, at, None);
    let t = target.ivars().get();
    (t >= 0).then_some(t as usize)
}

/// Video file picker; returns the path.
pub fn open_video_panel() -> Option<String> {
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setAllowsMultipleSelection(false);
    panel.setCanChooseDirectories(false);
    let types: Vec<Retained<NSString>> = ["mov", "mp4", "m4v", "mkv"].iter().map(|s| NSString::from_str(s)).collect();
    #[allow(deprecated)]
    panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&types)));
    if panel.runModal() != 1 {
        return None;
    }
    panel.URL().and_then(|u: Retained<NSURL>| u.path()).map(|p| p.to_string())
}

pub fn alert(message: &str) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let a = NSAlert::new(mtm);
    a.setMessageText(&NSString::from_str("Pixel"));
    a.setInformativeText(&NSString::from_str(message));
    a.runModal();
}

pub fn open_url(url: &str) {
    let _ = std::process::Command::new("/usr/bin/open").arg(url).status();
}

// ---- user defaults (same domain and keys as the Swift app: app.pixel.mac)

pub fn defaults() -> Retained<NSUserDefaults> {
    NSUserDefaults::standardUserDefaults()
}

pub fn get_bool(key: &str) -> Option<bool> {
    let d = defaults();
    let k = NSString::from_str(key);
    d.objectForKey(&k).map(|_| d.boolForKey(&k))
}

pub fn set_bool(key: &str, v: bool) {
    defaults().setBool_forKey(v, &NSString::from_str(key));
}

pub fn get_f64(key: &str) -> Option<f64> {
    let d = defaults();
    let k = NSString::from_str(key);
    d.objectForKey(&k).map(|_| d.doubleForKey(&k))
}

pub fn set_f64(key: &str, v: f64) {
    defaults().setDouble_forKey(v, &NSString::from_str(key));
}

/// Data values (JSON written by Codable in the Swift app).
pub fn get_data(key: &str) -> Option<Vec<u8>> {
    defaults().dataForKey(&NSString::from_str(key)).map(|d| d.to_vec())
}

pub fn set_data(key: &str, v: &[u8]) {
    let data = objc2_foundation::NSData::with_bytes(v);
    unsafe { defaults().setObject_forKey(Some(&data), &NSString::from_str(key)) };
}

pub fn remove(key: &str) {
    defaults().removeObjectForKey(&NSString::from_str(key));
}

pub fn get_strings(key: &str) -> Vec<String> {
    defaults()
        .stringArrayForKey(&NSString::from_str(key))
        .map(|a| a.iter().map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

pub fn set_strings(key: &str, v: &[String]) {
    let items: Vec<Retained<NSString>> = v.iter().map(|s| NSString::from_str(s)).collect();
    let arr = NSArray::from_retained_slice(&items);
    unsafe { defaults().setObject_forKey(Some(&arr), &NSString::from_str(key)) };
}

// ---- windows

/// gpui's NSView for a window.
pub fn window_view(window: &gpui::Window) -> Option<Retained<NSView>> {
    let h = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(a) = h.as_raw() else { return None };
    let ptr = a.ns_view.as_ptr() as *mut NSView;
    unsafe { Retained::retain(ptr) }
}

pub fn ns_window(window: &gpui::Window) -> Option<Retained<NSWindow>> {
    window_view(window)?.window()
}

pub fn screen_names() -> Vec<String> {
    let Some(mtm) = MainThreadMarker::new() else { return vec![] };
    NSScreen::screens(mtm).iter().map(|s| s.localizedName().to_string()).collect()
}

/// "EDR capable (2.0× headroom)" / "SDR display".
pub fn display_edr() -> String {
    let Some(mtm) = MainThreadMarker::new() else { return "SDR display".into() };
    let edr = NSScreen::mainScreen(mtm).map(|s| s.maximumPotentialExtendedDynamicRangeColorComponentValue()).unwrap_or(1.0);
    if edr > 1.0 { format!("EDR capable ({edr:.1}× headroom)") } else { "SDR display".into() }
}

#[allow(dead_code)]
fn _any(_: &AnyObject) {}
