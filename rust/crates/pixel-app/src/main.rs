// SPDX-License-Identifier: GPL-3.0-only
//! Pixel for macOS: native Apple Silicon port of Veyra (GPL-3.0). The app
//! window is gpui; video is presented by the engine's own Metal layers,
//! placed under gpui's view.

mod dashboard;
mod games;
mod images;
mod input;
mod keyinput;
mod model;
mod native;
mod onboarding;
mod palette;
mod panes;
mod preset;
mod theme;
mod update;
mod video;
mod views;
mod web;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::*;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAppearance, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy};

use model::AppModel;

impl Render for AppModel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        keyinput::EDITING_TEXT.with(|t| t.set(false));
        views::root(self, window, cx)
    }
}

actions!(
    pixel,
    [
        Quit,
        Hide,
        HideOthers,
        SetupAssistant,
        OpenSettings,
        CheckForUpdates,
        OpenVideoFile,
        StartStop,
        PsButton,
        PsButtonHold,
        Autopilot,
        TestPattern,
        OutputOnDisplay,
        FullScreenPlayer,
        CloseOutputWindow,
        Minimize,
        Zoom,
        Dismiss,
    ]
);

static IMAGE_ARRIVED: AtomicBool = AtomicBool::new(false);

/// Opened from Finder / `open`, stderr goes nowhere; keep the engine's trace
/// lines in ~/Library/Logs/Pixel/pixel.log instead.
fn redirect_stderr() {
    if unsafe { libc::isatty(2) } != 0 || std::env::var_os("PIXEL_KEEP_STDERR").is_some() {
        return;
    }
    let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Logs/Pixel");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("pixel.log");
    if std::fs::metadata(&path).map(|m| m.len() > 20 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::os::fd::IntoRawFd;
        let fd = f.into_raw_fd();
        unsafe {
            libc::dup2(fd, 2);
            libc::close(fd);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        eprintln!("---- Pixel launched (unix {now})");
    }
}

/// The app was called Veyra (bundle ID `app.veyra.mac`) before. Copy its
/// settings once so the rename doesn't reset onboarding and preferences.
fn migrate_defaults_from_veyra() {
    use objc2_foundation::NSString;
    let d = native::defaults();
    if native::get_bool("migratedFromVeyra") == Some(true) {
        return;
    }
    if let Some(old) = d.persistentDomainForName(&NSString::from_str("app.veyra.mac")) {
        for k in old.allKeys().iter() {
            if d.objectForKey(&k).is_none() {
                if let Some(v) = old.objectForKey(&k) {
                    unsafe { d.setObject_forKey(Some(&v), &k) };
                }
            }
        }
    }
    native::set_bool("migratedFromVeyra", true);
}

fn main() {
    redirect_stderr();
    migrate_defaults_from_veyra();
    *images::ON_READY.lock().unwrap() = Some(Box::new(|| IMAGE_ARRIVED.store(true, Ordering::Relaxed)));

    Application::new().run(|cx: &mut App| {
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
            if let Some(a) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
                app.setAppearance(Some(&a));
            }
        }
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
            KeyBinding::new("cmd-o", OpenVideoFile, None),
            KeyBinding::new("cmd-enter", StartStop, None),
            KeyBinding::new("shift-cmd-p", PsButton, None),
            KeyBinding::new("alt-shift-cmd-p", PsButtonHold, None),
            KeyBinding::new("shift-cmd-t", TestPattern, None),
            KeyBinding::new("ctrl-cmd-f", FullScreenPlayer, None),
            KeyBinding::new("escape", Dismiss, None),
        ]);
        cx.set_menus(vec![
            Menu {
                name: update::app_name().into(),
                items: vec![
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::action("Check for Updates…", CheckForUpdates),
                    MenuItem::action("Setup Assistant…", SetupAssistant),
                    MenuItem::separator(),
                    MenuItem::action(format!("Hide {}", update::app_name()), Hide),
                    MenuItem::action("Hide Others", HideOthers),
                    MenuItem::separator(),
                    MenuItem::action(format!("Quit {}", update::app_name()), Quit),
                ],
            },
            Menu { name: "File".into(), items: vec![MenuItem::action("Open Video File…", OpenVideoFile)] },
            Menu {
                name: "Stream".into(),
                items: vec![
                    MenuItem::action("Start / Stop", StartStop),
                    MenuItem::action("PS Button", PsButton),
                    MenuItem::action("PS Button (Hold — Home Screen)", PsButtonHold),
                    MenuItem::action("Free-roam Autopilot (3 min, test)", Autopilot),
                    MenuItem::separator(),
                    MenuItem::action("Start Test Pattern", TestPattern),
                    MenuItem::action("Full Screen Player", FullScreenPlayer),
                    MenuItem::action("Open Output on Display", OutputOnDisplay),
                    MenuItem::action("Close Output Window", CloseOutputWindow),
                ],
            },
            Menu { name: "Window".into(), items: vec![MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)] },
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1320.), px(860.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some(update::app_name().into()), appears_transparent: true, traffic_light_position: Some(point(px(18.), px(18.))) }),
            window_background: WindowBackgroundAppearance::Transparent,
            window_min_size: Some(size(px(1080.), px(700.))),
            app_id: Some("app.pixel.mac".into()),
            ..Default::default()
        };
        let window = cx
            .open_window(options, |window, cx| {
                video::prepare_window(window);
                cx.new(|cx| {
                    // Keys released while another app has focus never send key-up
                    // here; let go of everything when the window stops being active.
                    cx.observe_window_activation(window, |m: &mut AppModel, window, cx| {
                        if !window.is_window_active() {
                            m.keyboard.borrow_mut().release_all();
                        } else {
                            m.check_for_updates_if_stale(cx);
                        }
                    })
                    .detach();
                    AppModel::new(cx)
                })
            })
            .expect("open window");
        let model = window.update(cx, |_, _, cx| cx.entity()).expect("model");
        keyinput::install_monitor(&model.read(cx).keyboard);

        // Actions that change the model.
        macro_rules! model_action {
            ($a:ty, |$m:ident, $cx:ident| $body:expr) => {{
                let e = model.downgrade();
                cx.on_action(move |_: &$a, app| {
                    let _ = e.update(app, |$m, $cx| {
                        $body;
                        $cx.notify();
                    });
                });
            }};
        }
        model_action!(SetupAssistant, |m, _cx| m.show_onboarding = true);
        model_action!(OpenSettings, |m, _cx| m.pane = model::Pane::Settings);
        model_action!(CheckForUpdates, |m, cx| {
            m.pane = model::Pane::Settings;
            m.check_for_updates(true, cx);
        });
        model_action!(OpenVideoFile, |m, cx| {
            m.pane = model::Pane::Dashboard;
            m.open_file(false, cx)
        });
        model_action!(StartStop, |m, cx| m.toggle_running(cx));
        model_action!(PsButton, |m, _cx| m.press_ps(false));
        model_action!(PsButtonHold, |m, _cx| m.press_ps(true));
        model_action!(Autopilot, |m, cx| if m.autopilot_running { m.autopilot_running = false } else { m.run_autopilot(180.0, cx) });
        model_action!(TestPattern, |m, cx| {
            m.pane = model::Pane::Dashboard;
            m.start_test_pattern(cx)
        });
        model_action!(OutputOnDisplay, |m, cx| m.open_output_window(cx));
        model_action!(FullScreenPlayer, |m, _cx| m.theater = !m.theater && (m.is_running || m.is_busy));
        model_action!(Dismiss, |m, _cx| views::dismiss_top(m));
        model_action!(CloseOutputWindow, |m, cx| m.close_output_window(cx));
        let w = window;
        cx.on_action(move |_: &Minimize, app| {
            let _ = w.update(app, |_, window, _| window.minimize_window());
        });
        cx.on_action(move |_: &Zoom, app| {
            let _ = w.update(app, |_, window, _| window.zoom_window());
        });

        // Redraw at up to 30 Hz when key/controller state or artwork changed.
        let e = model.downgrade();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(33)).await;
                let dirty = keyinput::DIRTY.with(|d| d.replace(false)) | IMAGE_ARRIVED.swap(false, Ordering::Relaxed);
                if dirty && e.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
}
