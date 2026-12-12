// SPDX-License-Identifier: GPL-3.0-only
//! Root layout (sidebar, top bar, pane), sheets and the alert. Same layout
//! and look as the SwiftUI `ContentView`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use pixel_core::SourceKind;
use pixel_engine::DetectedGame;
use pixel_input::catalog::{CATALOG, normalize_name};

use crate::model::{AppModel, Pane, SignInKind, source_short};
use crate::theme::*;
use crate::{dashboard, games, images, native, onboarding, panes};

pub type Cx<'a> = Context<'a, AppModel>;

/// Click handler that updates the model.
pub fn act(cx: &Cx, f: impl Fn(&mut AppModel, &mut Window, &mut Context<AppModel>) + 'static) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let e = cx.entity().downgrade();
    move |_, w, cx| {
        let _ = e.update(cx, |m, cx| {
            f(m, w, cx);
            cx.notify();
        });
    }
}

/// Value handler (switches, segmented controls) that updates the model.
pub fn act_v<T: 'static>(cx: &Cx, f: impl Fn(&mut AppModel, T, &mut Context<AppModel>) + 'static) -> impl Fn(T, &mut Window, &mut App) + Clone + 'static {
    let e = cx.entity().downgrade();
    let f = std::rc::Rc::new(f);
    move |v, _, cx| {
        let f = f.clone();
        let _ = e.update(cx, move |m, cx| {
            f(m, v, cx);
            cx.notify();
        });
    }
}

pub fn root(m: &mut AppModel, window: &mut Window, cx: &mut Cx) -> AnyElement {
    m.video.begin_frame(window);
    // A sheet or alert covers the video: clicks are for it, not the game.
    let overlay = m.alert.is_some() || m.login_pin_request.is_some() || m.show_game_picker || m.show_psn_link || m.show_onboarding;
    crate::keyinput::VIDEO_RECT.with(|r| {
        r.set(m.video.output_rect().filter(|_| !overlay).map(|b| (f64::from(b.origin.x), f64::from(b.origin.y), f64::from(b.size.width), f64::from(b.size.height))))
    });
    sync_theater(m, window, cx);
    if m.theater {
        return div()
            .size_full()
            .bg(black_a(1.))
            .text_color(text())
            .font_family(".SystemUIFont")
            .child(dashboard::player(m, true, window, cx))
            .into_any_element();
    }
    let pane = match &m.startup_error {
        Some(err) => div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(div().text_size(px(28.)).text_color(warn()).child("⚠"))
            .child(title(18., "Metal unavailable"))
            .child(body(err.clone()))
            .into_any_element(),
        None => match m.pane {
            Pane::Dashboard => dashboard::view(m, window, cx).into_any_element(),
            Pane::Games => games::view(m, window, cx).into_any_element(),
            Pane::Settings => panes::settings(m, cx).into_any_element(),
            Pane::RemotePlay => panes::remote_play(m, cx).into_any_element(),
            Pane::Keyboard => panes::keyboard(m, cx).into_any_element(),
            Pane::Test => panes::benchmark(m, cx).into_any_element(),
            Pane::Diagnostics => panes::diagnostics(m, cx).into_any_element(),
        },
    };
    div()
        .size_full()
        .flex()
        .text_color(text())
        .font_family(".SystemUIFont")
        .on_drop(cx.listener(|m, paths: &ExternalPaths, _, cx| {
            if let Some(p) = paths.paths().first() {
                m.pane = Pane::Dashboard;
                m.play_file(&p.to_string_lossy(), cx);
            }
        }))
        .child(sidebar(m, cx))
        .child(vline())
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .h_full()
                .min_w_0()
                .child(top_bar(m, cx))
                .child(hline())
                .child(div().flex_1().min_h_0().child(pane)),
        )
        .when_some(m.alert.clone(), |d, a| d.child(alert(a, cx)))
        .when(m.login_pin_request.is_some(), |d| d.child(login_pin_sheet(m, cx)))
        .when(m.show_game_picker, |d| d.child(game_picker(m, cx)))
        .when(m.show_psn_link, |d| d.child(psn_link_sheet(m, cx)))
        .when(m.show_onboarding, |d| d.child(onboarding::view(m, cx)))
        .into_any_element()
}

/// Keeps the window's full-screen state in step with the theater (full-screen
/// player). Leaving full screen another way (green button, ⌃⌘F) ends it.
fn sync_theater(m: &mut AppModel, window: &mut Window, cx: &mut Cx) {
    if m.theater && (!(m.is_running || m.is_busy) || m.video.output_screen().is_some()) {
        m.theater = false;
    }
    let fs = window.is_fullscreen();
    match (m.theater, m.theater_fs) {
        (true, None) => {
            // Already full screen: leave it so when the theater ends.
            m.theater_fs = Some((!fs, fs));
            if !fs {
                window.defer(cx, |w, _| w.toggle_fullscreen());
            }
        }
        (true, Some((ours, false))) if fs => m.theater_fs = Some((ours, true)),
        (true, Some((_, true))) if !fs => {
            m.theater = false;
            m.theater_fs = None;
        }
        (false, Some((ours, _))) => {
            m.theater_fs = None;
            if fs && ours {
                window.defer(cx, |w, _| w.toggle_fullscreen());
            }
        }
        _ => {}
    }
}

/// The window's title bar is transparent and gpui draws over it, so the
/// title-bar double-click (zoom or minimize, per System Settings) is ours.
fn titlebar_double_click(e: &ClickEvent, w: &mut Window, _: &mut App) {
    if e.click_count() == 2 {
        w.titlebar_double_click();
    }
}

// ---- sidebar

fn sidebar(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let status_color = if m.metrics.interpolating {
        accent()
    } else if m.is_running {
        warn()
    } else {
        text3()
    };
    div()
        .w(px(210.))
        .h_full()
        .flex()
        .flex_col()
        .bg(rail())
        .child(
            div()
                .id("sidebar-header")
                .on_click(titlebar_double_click)
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(18.))
                .pt(px(50.)) // clears the window buttons
                .pb(px(22.))
                .child(
                    div()
                        .size(px(22.))
                        .rounded(px(6.))
                        .bg(accent())
                        .shadow_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(8.)).rounded(px(2.)).bg(on_accent())),
                )
                .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).child("Pixel")),
        )
        .child(div().flex().flex_col().gap(px(2.)).px(px(10.)).children(Pane::ALL.iter().map(|p| {
            let on = m.pane == *p;
            let p = *p;
            div()
                .id(SharedString::from(format!("nav-{}", p.title())))
                .relative()
                .flex()
                .items_center()
                .gap(px(11.))
                .px(px(10.))
                .h(px(34.))
                .rounded(px(RADIUS_SMALL))
                .when(on, |d| {
                    d.bg(surface_hi()).child(div().absolute().left(px(-10.)).top(px(9.)).w(px(3.)).h(px(16.)).rounded_full().bg(accent()))
                })
                .when(!on, |d| d.hover(|s| s.bg(surface_bg())))
                .cursor_pointer()
                .child(div().w(px(18.)).flex().justify_center().text_size(px(13.)).text_color(if on { accent() } else { text3() }).child(p.icon()))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                        .text_color(if on { text() } else { text2() })
                        .child(p.title()),
                )
                .on_click(act(cx, move |m, _, _| m.pane = p))
        })))
        .child(div().flex_1())
        .when_some(
            match &m.update {
                crate::update::UpdateState::Available(r) => Some((format!("↓  Update to {}", r.version), true)),
                crate::update::UpdateState::Installing(v) => Some((format!("Installing {v}…"), false)),
                crate::update::UpdateState::Failed(_) => Some(("Update failed · details".to_string(), true)),
                _ => None,
            },
            |d, (label, enabled)| {
                let failed = matches!(m.update, crate::update::UpdateState::Failed(_));
                d.child(
                    div().px(px(10.)).pb(px(12.)).child(
                        button(
                            "sidebar-update",
                            label,
                            if failed { Kind::Secondary } else { Kind::Primary },
                            true,
                            enabled,
                            act(cx, move |m, _, cx| if failed { m.pane = Pane::Settings } else { m.install_update(cx) }),
                        )
                        .w_full(),
                    ),
                )
            },
        )
        .child(
            div()
                .mx(px(10.))
                .mb(px(10.))
                .py(px(6.))
                .flex()
                .flex_col()
                .rounded(px(RADIUS_SMALL + 2.))
                .bg(surface_bg())
                .border_1()
                .border_color(line())
                .child(sidebar_switch("sw-fg", "▤", "Frame generation", m.frame_gen_enabled, act_v(cx, |m, v, cx| m.set_frame_gen_enabled(v, cx))))
                .child(sidebar_switch("sw-up", "✦", "AI upscaling", m.upscaling_enabled, act_v(cx, |m, v, cx| m.set_upscaling_enabled(v, cx))))
                .child(sidebar_switch("sw-pv", "▣", "Source preview", m.show_source_preview, act_v(cx, |m, v, cx| m.set_source_preview(v, cx)))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(20.))
                .pt(px(6.))
                .pb(px(18.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .size(px(12.))
                                .rounded_full()
                                .bg(with_alpha(status_color, 0.22))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(div().size(px(6.)).rounded_full().bg(status_color)),
                        )
                        .child(
                            div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(text2()).child(if m.is_running {
                                if m.metrics.interpolating { "Generating" } else { "Running" }
                            } else {
                                "Idle"
                            }),
                        ),
                )
                .child(small(m.metrics.status.clone()).line_clamp(3)),
        )
}

fn sidebar_switch(id: &'static str, icon: &str, t: &str, on: bool, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .py(px(5.))
        .child(div().w(px(18.)).text_size(px(13.)).text_color(if on { accent() } else { text3() }).child(icon.to_string()))
        .child(div().flex_1().flex_basis(px(0.)).min_w_0().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(text2()).truncate().child(t.to_string()))
        .child(switch(id, on, f))
}

// ---- top bar (source + start)

fn top_bar(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let running = m.is_running;
    let current = m.selected_endpoint().map(|e| e.name);
    let names: Vec<String> = m.endpoints.iter().map(|e| e.name.clone()).collect();
    let ids: Vec<String> = m.endpoints.iter().map(|e| e.id.clone()).collect();
    let placeholder = if m.source_kind == SourceKind::File { "Open a video…" } else { "No inputs found" };
    let perf_running = matches!(m.perf, crate::model::PerfPhase::Running(_));
    div()
        .id("top-bar")
        .on_click(titlebar_double_click)
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(20.))
        .h(px(56.))
        .mt(px(6.))
        .child(segmented(
            "source",
            &m.source_kind,
            [SourceKind::File, SourceKind::RemotePlay, SourceKind::CaptureCard].into_iter().map(|k| (k, source_short(k))).collect(),
            !running,
            act_v(cx, |m, k, cx| m.set_source_kind(k, cx)),
        ))
        .child(select_endpoint(current, placeholder, names, ids, !running, cx))
        .when(m.source_kind == SourceKind::File, |d| {
            d.child(button("open-file", "Open…", Kind::Ghost, true, !running, act(cx, |m, _, cx| m.open_file(false, cx))))
        })
        .child(button("refresh", "↻", Kind::Ghost, true, !running, act(cx, |m, _, cx| m.refresh_endpoints(cx))))
        .child(div().flex_1())
        .when(running && m.metrics.controls_linked, |d| d.child(button("ps", "PS", Kind::Ghost, true, true, act(cx, |m, _, _| m.press_ps(false)))))
        .child(button(
            "start",
            div().min_w(px(72.)).flex().justify_center().gap(px(7.)).child(match (m.is_busy, running) {
                (true, true) => "Stopping…",
                (true, false) => "Starting…",
                (false, true) => "■  Stop",
                (false, false) => "▶  Start",
            }),
            if running { Kind::Secondary } else { Kind::Primary },
            false,
            !m.is_busy && !perf_running,
            act(cx, |m, _, cx| m.toggle_running(cx)),
        ))
}

fn select_endpoint(current: Option<String>, placeholder: &str, names: Vec<String>, ids: Vec<String>, enabled: bool, cx: &Cx) -> impl IntoElement {
    let e = cx.entity().downgrade();
    let has = current.is_some();
    let sel = current.as_ref().and_then(|c| names.iter().position(|n| n == c));
    div()
        .id("endpoint")
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(11.))
        .py(px(6.))
        .w(px(240.))
        .rounded(px(RADIUS_SMALL))
        .bg(surface_hi())
        .border_1()
        .border_color(line())
        .child(
            div()
                .flex_1()
                .truncate()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if has { text() } else { text2() })
                .child(current.unwrap_or(placeholder.to_string())),
        )
        .child(div().text_size(px(9.)).text_color(text3()).child("▾"))
        .when(!enabled, |d| d.opacity(0.5))
        .when(enabled, |d| {
            d.cursor_pointer().hover(|s| s.bg(surface_hi2())).on_click(move |_, _, cx| {
                let (e, ids) = (e.clone(), ids.clone());
                menu_then(cx, names.clone(), sel, vec![], move |i, cx| {
                    let id = ids[i].clone();
                    let _ = e.update(cx, |m, cx| {
                        m.selected_endpoint_id = Some(id);
                        cx.notify();
                    });
                });
            })
        })
}

/// Native menus (and modal panels) run a nested event loop. Started inside a
/// gpui handler, gpui is still borrowed and the first gpui task that wakes in
/// that loop aborts the app (already borrowed). Open them from a task instead.
pub fn menu_then(cx: &mut App, options: Vec<String>, sel: Option<usize>, disabled: Vec<usize>, then: impl FnOnce(usize, &mut App) + 'static) {
    cx.spawn(async move |cx| {
        if let Some(i) = native::pop_menu(&options, sel, &disabled) {
            let _ = cx.update(|cx| then(i, cx));
        }
    })
    .detach();
}

/// Generic native drop-down bound to the model.
pub fn dropdown(
    id: &str,
    current: Option<String>,
    options: Vec<String>,
    disabled: Vec<usize>,
    width: Option<f32>,
    cx: &Cx,
    pick: impl Fn(&mut AppModel, usize, &mut Context<AppModel>) + 'static,
) -> impl IntoElement {
    let e = cx.entity().downgrade();
    let sel = current.as_ref().and_then(|c| options.iter().position(|o| o == c));
    let pick = std::rc::Rc::new(pick);
    div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(11.))
        .py(px(6.))
        .when_some(width, |d, w| d.w(px(w)))
        .rounded(px(RADIUS_SMALL))
        .bg(surface_hi())
        .border_1()
        .border_color(line())
        .child(div().flex_1().truncate().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).child(current.unwrap_or("—".into())))
        .child(div().text_size(px(9.)).text_color(text3()).child("▾"))
        .cursor_pointer()
        .hover(|s| s.bg(surface_hi2()))
        .on_click(move |_, _, cx| {
            let (e, pick) = (e.clone(), pick.clone());
            menu_then(cx, options.clone(), sel, disabled.clone(), move |i, cx| {
                let _ = e.update(cx, move |m, cx| {
                    pick(m, i, cx);
                    cx.notify();
                });
            });
        })
}

// ---- overlays

pub fn modal(id: &str, width: f32, content: impl IntoElement) -> impl IntoElement {
    modal_with(id, width, None::<fn(&MouseDownEvent, &mut Window, &mut App)>, content)
}

/// Sheet that closes when the user clicks outside it (and on Esc, see `Dismiss`).
pub fn dismissable(id: &str, width: f32, on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static, content: impl IntoElement) -> impl IntoElement {
    modal_with(id, width, Some(on_dismiss), content)
}

fn modal_with(id: &str, width: f32, on_dismiss: Option<impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>, content: impl IntoElement) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("modal-{id}")))
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(black_a(0.55))
        .occlude()
        .child(
            div()
                .id(SharedString::from(format!("sheet-{id}")))
                .w(px(width))
                .max_h(px(720.))
                .bg(bg())
                .rounded(px(16.))
                .border_1()
                .border_color(edge())
                .shadow_2xl()
                .when_some(on_dismiss, |d, f| d.on_mouse_down_out(f))
                .child(content),
        )
}

/// Closes the topmost sheet (Esc, or a click outside it). Onboarding stays: it
/// has its own buttons and a first launch shouldn't vanish on a stray click.
pub fn dismiss_top(m: &mut AppModel) -> bool {
    if m.alert.is_some() {
        m.alert = None;
    } else if m.login_pin_request.is_some() {
        m.answer_login_pin(None);
    } else if m.show_game_picker {
        m.show_game_picker = false;
    } else if m.show_psn_link {
        m.show_psn_link = false;
    } else {
        return false;
    }
    true
}

fn dismiss_handler(cx: &Cx) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let e = cx.entity().downgrade();
    move |_, _, cx| {
        let _ = e.update(cx, |m, cx| {
            if dismiss_top(m) {
                cx.notify();
            }
        });
    }
}

fn alert(text_: String, cx: &mut Cx) -> impl IntoElement {
    dismissable(
        "alert",
        420.,
        dismiss_handler(cx),
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(24.))
            .child(title(16., "Pixel"))
            .child(body(text_))
            .child(div().flex().justify_end().child(button("alert-ok", "OK", Kind::Primary, false, true, act(cx, |m, _, _| m.alert = None)))),
    )
}

fn login_pin_sheet(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let incorrect = m.login_pin_request.as_ref().is_some_and(|r| r.0);
    let f = m.forms.login_pin.clone();
    let f2 = f.clone();
    modal(
        "pin",
        360.,
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(24.))
            .child(title(18., "Console passcode"))
            .child(body(if incorrect { "That passcode was wrong. Try again." } else { "Your PS5 user has a login passcode." }))
            .child(f.clone())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(button("pin-cancel", "Cancel", Kind::Ghost, false, true, act(cx, |m, _, _| m.answer_login_pin(None))))
                    .child(button(
                        "pin-ok",
                        "Continue",
                        Kind::Primary,
                        false,
                        !f.read(cx).text.is_empty(),
                        act(cx, move |m, _, cx| {
                            let pin = f2.read(cx).text.clone();
                            f2.update(cx, |t, cx| t.set_text("", cx));
                            m.answer_login_pin(Some(pin));
                        }),
                    )),
            ),
    )
}

fn game_picker(m: &mut AppModel, cx: &mut Cx) -> impl IntoElement {
    let q = normalize_name(&m.forms.picker_search.read(cx).text).trim().to_string();
    let results: Vec<_> = if q.is_empty() {
        vec![]
    } else {
        m.catalog.iter().filter(|e| normalize_name(&e.name).contains(&q)).take(60).cloned().collect()
    };
    if !q.is_empty() && results.len() < 20 && !m.catalog_loading {
        // Searching as more of the Store loads.
        m.load_more_games(cx);
    }
    let row = |id: String, name: String, image: Option<String>, enhanced: bool, g: DetectedGame, cx: &Cx| {
        div()
            .id(SharedString::from(id))
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(8.))
            .rounded(px(8.))
            .bg(surface_bg())
            .hover(|s| s.bg(surface_hi()))
            .cursor_pointer()
            .child(div().w(px(30.)).h(px(40.)).rounded(px(5.)).overflow_hidden().child(images::art(image.as_deref(), false)))
            .child(div().flex_1().text_size(px(13.)).child(name))
            .when(enhanced, |d| d.child(enhanced_tag()))
            .on_click(act(cx, move |m, _, cx| {
                m.set_manual_game(Some(g.clone()), cx);
                m.show_game_picker = false;
            }))
    };
    let mut rows: Vec<AnyElement> = vec![];
    if q.is_empty() {
        for p in pixel_engine::games::ALL.iter() {
            let e = CATALOG.entry_name(p.full_name);
            rows.push(row(format!("pick-{}", p.key), p.full_name.into(), e.and_then(|e| e.cover_url), true, DetectedGame::manual_profile(p), cx).into_any_element());
        }
    }
    for e in results {
        let enhanced = pixel_engine::games::profile_by_title(e.title_id.as_deref(), Some(&e.name)).is_some();
        rows.push(row(format!("pick-{}", e.id), e.name.clone(), e.cover_url.clone(), enhanced, DetectedGame::manual_entry(e), cx).into_any_element());
    }
    let status = if q.is_empty() {
        None
    } else if CATALOG.reached_end() {
        Some("That's every PS5 game on the Store.".to_string())
    } else if m.catalog_status.starts_with("PlayStation Store unavailable") {
        Some(m.catalog_status.clone())
    } else {
        Some("Searching as more of the Store loads…".to_string())
    };
    dismissable(
        "picker",
        460.,
        dismiss_handler(cx),
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(22.))
            .h(px(520.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(title(18., "What are you playing?"))
                    .child(div().flex_1())
                    .child(button("picker-close", "Close  esc", Kind::Ghost, true, true, act(cx, |m, _, _| m.show_game_picker = false))),
            )
            .child(m.forms.picker_search.clone())
            .child(
                div()
                    .id("picker-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(rows)
                    .when_some(status, |d, s| d.child(div().py(px(18.)).flex().justify_center().child(small(s)))),
            ),
    )
}

fn psn_link_sheet(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let f = m.forms.npsso.clone();
    let f2 = f.clone();
    let can = f.read(cx).text.len() >= 20 && !m.sign_in_working;
    dismissable(
        "psn",
        560.,
        dismiss_handler(cx),
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(24.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(title(18., "Link your PlayStation account"))
                    .child(div().flex_1())
                    .child(button("psn-close", "Cancel", Kind::Ghost, true, true, act(cx, |m, _, _| m.show_psn_link = false))),
            )
            .child(body("Pixel keeps a sign-in token in your Keychain and only reads what your account is playing and owns."))
            .child(button(
                "psn-web",
                "Sign in with PlayStation…",
                Kind::Primary,
                false,
                !m.sign_in_working,
                act(cx, |m, _, _| m.open_sign_in(SignInKind::Presence)),
            ))
            .child(hline())
            .child(small(
                "Page won't load? Sign in at playstation.com in your browser, then open ca.account.sony.com/api/v1/ssocookie there and paste the npsso value here:",
            ))
            .child(f.clone())
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("psn-browser", "Open in browser", Kind::Secondary, true, true, |_, _, _| {
                        native::open_url(pixel_input::psn::SSO_COOKIE_URL)
                    }))
                    .child(button(
                        "psn-use",
                        if m.sign_in_working { "Linking…" } else { "Use" },
                        Kind::Primary,
                        true,
                        can,
                        act(cx, move |m, _, cx| {
                            let t = f2.read(cx).text.clone();
                            m.link_psn(t, cx);
                        }),
                    )),
            )
            .when_some(m.sign_in_status.clone(), |d, s| d.child(note(s, warn()))),
    )
}
