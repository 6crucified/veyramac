// SPDX-License-Identifier: GPL-3.0-only
//! Video surfaces. The engine presents on its own CAMetalLayer views
//! (`PresentationView`, rendered on a display-link thread), which sit behind
//! gpui's view in the window; gpui draws the rest of the UI with a
//! transparent background where the video shows, so overlays (badges,
//! buttons) still draw on top of the picture.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gpui::*;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use pixel_engine::present::{PresentationView, ViewMode};
use pixel_engine::Engine;

struct Surface {
    view: PresentationView,
    placed: Cell<bool>,
}

#[derive(Default)]
struct Inner {
    output: Option<Surface>,
    input: Option<Surface>,
    attached_to: Option<usize>,
    /// Video rectangle in window coordinates (clicks for keyboard & mouse mapping).
    output_rect: Option<Bounds<Pixels>>,
    out_window: Option<(Retained<NSWindow>, PresentationView, String)>,
}

/// Owned by the app model; lives on the main thread.
#[derive(Clone, Default)]
pub struct VideoHost {
    inner: Rc<RefCell<Inner>>,
}

impl VideoHost {
    /// Call at the start of each frame: surfaces not placed this frame hide.
    pub fn begin_frame(&self, window: &mut Window) {
        {
            let i = self.inner.borrow();
            for s in [&i.output, &i.input].into_iter().flatten() {
                s.placed.set(false);
            }
        }
        let me = self.clone();
        window.on_next_frame(move |_, _| {
            let mut i = me.inner.borrow_mut();
            let out_hidden = i.output.as_ref().is_some_and(|s| !s.placed.get());
            for s in [&i.output, &i.input].into_iter().flatten() {
                if !s.placed.get() {
                    s.view.view.setHidden(true);
                }
            }
            if out_hidden {
                i.output_rect = None;
            }
        });
    }

    pub fn output_rect(&self) -> Option<Bounds<Pixels>> {
        self.inner.borrow().output_rect
    }

    /// An element the size of its parent that shows the engine's output
    /// (`ViewMode::Output`) or input preview there.
    pub fn slot(&self, engine: Arc<Engine>, mode: ViewMode, vsync: bool, just_in_time: bool, corner: f64) -> impl IntoElement {
        let me = self.clone();
        canvas(
            |bounds, _, _| bounds,
            move |_, bounds, window, _| {
                me.place(&engine, mode, bounds, window, vsync, just_in_time, corner);
            },
        )
        .size_full()
    }

    #[allow(clippy::too_many_arguments)]
    fn place(&self, engine: &Arc<Engine>, mode: ViewMode, b: Bounds<Pixels>, window: &mut Window, vsync: bool, jit: bool, corner: f64) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some(gview) = crate::native::window_view(window) else { return };
        let Some(sup) = (unsafe { gview.superview() }) else { return };
        let mut i = self.inner.borrow_mut();
        let key = Retained::as_ptr(&gview) as usize;
        if i.attached_to != Some(key) {
            // New window: drop surfaces attached elsewhere.
            i.output = None;
            i.input = None;
            i.attached_to = Some(key);
        }
        let slot = if mode == ViewMode::Output { &mut i.output } else { &mut i.input };
        let s = slot.get_or_insert_with(|| {
            let v = PresentationView::new(mtm, engine, mode);
            if let Some(l) = v.view.layer() {
                l.setMasksToBounds(true);
            }
            // Below gpui's view; the input preview above the output.
            sup.addSubview_positioned_relativeTo(&v.view, NSWindowOrderingMode::Below, Some(&gview));
            Surface { view: v, placed: Cell::new(false) }
        });
        s.placed.set(true);
        s.view.set_vsync(vsync);
        s.view.set_just_in_time(jit);
        if let Some(l) = s.view.view.layer() {
            l.setCornerRadius(corner);
        }
        let gframe = gview.frame();
        let (x, y, w, h) = (f64::from(b.origin.x), f64::from(b.origin.y), f64::from(b.size.width), f64::from(b.size.height));
        let scale = f64::from(window.scale_factor());
        // gpui is top-left; AppKit bottom-left within the superview.
        s.view.set_frame(gframe.origin.x + x, gframe.origin.y + gframe.size.height - y - h, w, h, scale);
        s.view.view.setHidden(false);
        if std::env::var_os("PIXEL_DEBUG_VIEWS").is_some() {
            let f = s.view.view.frame();
            eprintln!("video: {mode:?} frame ({:.0},{:.0} {:.0}x{:.0}) super {} subviews {} gframe {:?}", f.origin.x, f.origin.y, f.size.width, f.size.height, sup.class().name().to_str().unwrap_or("?"), sup.subviews().len(), gframe);
        }
        if mode == ViewMode::Output {
            i.output_rect = Some(b);
        }
        if mode == ViewMode::Input {
            // keep the preview above the output
            if let Some(o) = i.output.as_ref() {
                if let Some(inp) = i.input.as_ref() {
                    sup.addSubview_positioned_relativeTo(&inp.view.view, NSWindowOrderingMode::Above, Some(&o.view.view));
                }
            }
        }
    }

    // ---- full-screen output window

    pub fn output_screen(&self) -> Option<String> {
        self.inner.borrow().out_window.as_ref().map(|w| w.2.clone())
    }

    pub fn open_output_window(&self, engine: &Arc<Engine>, screen: usize, vsync: bool, jit: bool) {
        self.close_output_window();
        let Some(mtm) = MainThreadMarker::new() else { return };
        let screens = NSScreen::screens(mtm);
        let Some(scr) = screens.iter().nth(screen).or_else(|| NSScreen::mainScreen(mtm)) else { return };
        let frame = scr.frame();
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer_screen(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
                Some(&scr),
            )
        };
        unsafe { w.setReleasedWhenClosed(false) };
        // A borderless window can't use AppKit full screen (toggleFullScreen
        // did nothing): cover the whole screen, above the menu bar and Dock.
        w.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
        w.setLevel(objc2_app_kit::NSMainMenuWindowLevel + 1);
        w.setBackgroundColor(Some(&NSColor::blackColor()));
        let v = PresentationView::new(mtm, engine, ViewMode::Output);
        v.set_vsync(vsync);
        v.set_just_in_time(jit);
        let scale = scr.backingScaleFactor();
        v.set_frame(0.0, 0.0, frame.size.width, frame.size.height, scale);
        v.view.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable);
        w.setContentView(Some(&v.view));
        w.setFrame_display(frame, true);
        w.orderFrontRegardless();
        let name = scr.localizedName().to_string();
        self.inner.borrow_mut().out_window = Some((w, v, name));
    }

    pub fn close_output_window(&self) {
        if let Some((w, v, _)) = self.inner.borrow_mut().out_window.take() {
            w.close();
            drop(v);
        }
    }

    /// Keeps the output window's drawable at its size (resizes, full screen).
    pub fn sync_output_window(&self) {
        let i = self.inner.borrow();
        if let Some((w, v, _)) = &i.out_window {
            let f = w.contentLayoutRect();
            v.set_frame(0.0, 0.0, f.size.width, f.size.height, w.backingScaleFactor());
            if !w.isVisible() {
                drop(i);
                self.inner.borrow_mut().out_window = None;
            }
        }
    }
}

/// Makes the gpui window's backing transparent so video views behind it show,
/// with the app background painted by the window itself.
pub fn prepare_window(window: &Window) {
    if let Some(w) = crate::native::ns_window(window) {
        w.setOpaque(false);
        w.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.043, 0.043, 0.051, 1.0)));
        w.setMovableByWindowBackground(false);
        // Launched from the background (updater relaunch, `open` from a
        // script) the app may not be allowed to activate, and the window then
        // opened behind other apps or on another Space: nothing showed.
        // Bring it to the active Space and in front regardless.
        // (Only while ordering front: it would keep the window out of full screen.)
        let behavior = w.collectionBehavior();
        w.setCollectionBehavior(behavior | NSWindowCollectionBehavior::MoveToActiveSpace);
        w.orderFrontRegardless();
        w.makeKeyWindow();
        w.setCollectionBehavior(behavior);
    }
}

#[allow(dead_code)]
fn _types(_: &NSView, _: CGRect, _: CGPoint, _: CGSize) {}
