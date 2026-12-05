// SPDX-License-Identifier: GPL-3.0-only
//! First-run setup assistant: gets a user from "just installed" to "playing"
//! without visiting Settings or a terminal.

use gpui::prelude::FluentBuilder;
use gpui::*;
use pixel_core::SourceKind;
use pixel_input::file::TEST_PATTERN_ID;
use pixel_input::network::Link;
use pixel_input::remoteplay::backend_available;

use crate::model::{AppModel, ObPath, Pane, SignInKind};
use crate::theme::*;
use crate::views::{Cx, act};

const STEPS: [&str; 4] = ["Find your PS5", "Sign in", "Link", "Optimize"];

pub fn view(m: &mut AppModel, cx: &mut Cx) -> impl IntoElement {
    let busy = m.onboarding.busy;
    let content = match m.onboarding.path {
        ObPath::None => welcome(cx).into_any_element(),
        ObPath::RemotePlay => remote_play(m, cx).into_any_element(),
        ObPath::Capture => capture(m, cx).into_any_element(),
    };
    div()
        .id("onboarding")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(black_a(0.6))
        .occlude()
        .child(
            div()
                .w(px(640.))
                .h(px(540.))
                .flex()
                .flex_col()
                .bg(bg())
                .rounded(px(14.))
                .border_1()
                .border_color(line())
                .shadow_lg()
                .overflow_hidden()
                .child(div().id("ob-body").flex_1().min_h_0().overflow_y_scroll().p(px(28.)).child(content))
                .child(hline())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .p(px(14.))
                        .when(m.onboarding.path != ObPath::None, |d| {
                            d.child(button("ob-back", "Back", Kind::Secondary, false, !busy, act(cx, |m, _, _| back(m))))
                        })
                        .child(div().flex_1())
                        .child(button("ob-skip", "Skip setup", Kind::Ghost, false, true, act(cx, |m, _, _| m.finish_onboarding()))),
                ),
        )
}

fn back(m: &mut AppModel) {
    let o = &mut m.onboarding;
    o.message = None;
    if o.path == ObPath::RemotePlay && o.step > 0 && o.paired.is_none() {
        o.step -= 1;
    } else {
        o.path = ObPath::None;
        o.step = 0;
        o.paired = None;
    }
}

fn welcome(cx: &mut Cx) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(title(28., "Welcome to Pixel"))
        .child(body("Make your PS5 games play smoother: Pixel turns 30 fps gameplay into 60 fps by generating the frames in between, right on your Mac's GPU.").text_color(text2()))
        .child(label("What do you want to play?").text_color(text2()).pt(px(6.)))
        .child(choice("ob-rp", "◉", "PlayStation Remote Play", "Over your home network. No extra hardware. Easiest.", act(cx, |m, _, cx| {
            m.onboarding.path = ObPath::RemotePlay;
            m.onboarding.step = 0;
            m.onboarding.message = None;
            m.discover_consoles(cx);
        })))
        .child(choice("ob-cap", "⌁", "HDMI capture card", "Cleanest picture and lowest delay. Needs a USB capture card (Elgato, AVerMedia…).", act(cx, |m, _, cx| {
            m.onboarding.path = ObPath::Capture;
            m.set_source_kind(SourceKind::CaptureCard, cx);
        })))
        .child(choice("ob-file", "▤", "A video file", "Play a 30 fps recording at 60 fps. No console needed.", act(cx, |m, _, cx| {
            m.finish_onboarding();
            m.pane = Pane::Dashboard;
            m.open_file(cx);
            if m.selected_endpoint_id.as_deref() != Some(TEST_PATTERN_ID) && m.selected_endpoint().is_some_and(|e| e.kind == SourceKind::File) {
                m.start(cx);
            }
        })))
        .child(choice("ob-demo", "✦", "Just show me a demo", "Run a built-in moving scene to see frame generation work.", act(cx, |m, _, cx| {
            m.finish_onboarding();
            m.pane = Pane::Dashboard;
            m.start_test_pattern(cx);
        })))
}

fn choice(id: &str, icon: &str, t: &str, detail: &str, on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> impl IntoElement {
    div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap(px(14.))
        .p(px(14.))
        .rounded(px(RADIUS))
        .bg(surface_bg())
        .border_1()
        .border_color(line())
        .cursor_pointer()
        .hover(|s| s.bg(surface_hi()))
        .on_click(on)
        .child(div().w(px(36.)).flex().justify_center().text_size(px(22.)).text_color(accent()).child(icon.to_string()))
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(t.to_string()))
                .child(small(detail.to_string()).text_color(text2())),
        )
        .child(div().text_color(text3()).child("›"))
}

fn step_header(step: usize) -> impl IntoElement {
    let mut d = div().flex().items_center().gap(px(8.)).pb(px(18.));
    for (i, t) in STEPS.iter().enumerate() {
        let mark = if i < step { "✓".to_string() } else { (i + 1).to_string() };
        d = d.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .size(px(18.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .when(i <= step, |d| d.bg(accent()).text_color(on_accent()))
                        .when(i > step, |d| d.border_1().border_color(text3()).text_color(text3()))
                        .child(mark),
                )
                .child(small(t.to_string()).text_color(if i == step { text() } else { text3() })),
        );
        if i < STEPS.len() - 1 {
            d = d.child(div().flex_1().h(px(1.)).bg(line()));
        }
    }
    d
}

fn remote_play(m: &mut AppModel, cx: &mut Cx) -> impl IntoElement {
    let step = m.onboarding.step;
    let mut d = div().flex().flex_col().gap(px(14.)).child(step_header(step));
    if !backend_available() {
        d = d.child(note("⚠ This build has no Remote Play backend. Run scripts/build-chiaki.sh and rebuild.", warn()));
    } else {
        d = d.child(match step {
            0 => find_step(m, cx).into_any_element(),
            1 => sign_in_step(m, cx).into_any_element(),
            2 => pin_step(m, cx).into_any_element(),
            _ => network_step(m, cx).into_any_element(),
        });
    }
    d.when_some(m.onboarding.message.clone(), |d, msg| d.child(small(msg).text_color(warn())))
}

fn find_step(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let host = m.forms.ob_host.read(cx).text.trim().to_string();
    let mut d = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(body("Turn on your PS5 and make sure it's on the same network as this Mac. On the PS5, enable Settings › System › Remote Play › Enable Remote Play.").text_color(text2()));
    if m.consoles.is_empty() {
        d = d.child(div().flex().items_center().gap(px(10.)).py(px(6.)).child(spinner()).child(body("Looking for consoles…")));
    }
    for (i, c) in m.consoles.iter().enumerate() {
        let linked = m.paired.iter().find(|p| p.host_id == c.host_id).cloned();
        let c2 = c.clone();
        d = d.child(
            div()
                .id(SharedString::from(format!("ob-console-{i}")))
                .flex()
                .items_center()
                .gap(px(12.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(surface_bg())
                .border_1()
                .border_color(line())
                .cursor_pointer()
                .hover(|s| s.bg(surface_hi()))
                .child(div().text_size(px(18.)).child("◉"))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(c.name.clone()))
                        .child(small(format!("{} · {}", c.host, if c.is_awake { "on" } else { "rest mode" })).text_color(text2())),
                )
                .child(label(if linked.is_some() { "Already linked" } else { "Select" }).text_color(accent()))
                .on_click(act(cx, move |m, _, cx| {
                    let h = c2.host.clone();
                    m.forms.ob_host.update(cx, |t, cx| t.set_text(&h, cx));
                    m.onboarding.console_name = c2.name.clone();
                    m.onboarding.message = None;
                    match &linked {
                        Some(p) => {
                            m.onboarding.paired = Some(p.clone());
                            m.onboarding.step = 3;
                            m.check_network(h, cx);
                        }
                        None => m.onboarding.step = 1,
                    }
                })),
        );
    }
    d.child(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(button("ob-search", "Search again", Kind::Secondary, true, true, act(cx, |m, _, cx| m.discover_consoles(cx))))
            .child(div().flex_1())
            .child(div().w(px(240.)).child(m.forms.ob_host.clone()))
            .child(button("ob-use", "Use", Kind::Secondary, true, !host.is_empty(), act(cx, move |m, _, _| {
                m.onboarding.console_name = host.clone();
                m.onboarding.step = 1;
            }))),
    )
}

fn sign_in_step(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let account = m.forms.ob_account.read(cx).text.trim().to_string();
    let know = m.onboarding.know_id;
    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            body(format!(
                "Sign in with the PlayStation account you play with on {}. Pixel only reads your account number to link with the console. Your password goes to Sony, never to Pixel.",
                m.onboarding.console_name
            ))
            .text_color(text2()),
        )
        .child(div().flex().child(button("ob-signin", "Sign in with PlayStation", Kind::Primary, false, true, act(cx, |m, _, _| {
            m.onboarding.message = None;
            m.open_sign_in(SignInKind::AccountId);
        }))))
        .child(
            div()
                .id("ob-know")
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .child(small(if know { "▾" } else { "▸" }).text_color(text2()))
                .child(small("I know my account ID").text_color(text2()))
                .on_click(act(cx, |m, _, _| m.onboarding.know_id = !m.onboarding.know_id)),
        )
        .when(know, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().flex().flex_col().child(m.forms.ob_account.clone()))
                    .child(button("ob-cont", "Continue", Kind::Secondary, true, !account.is_empty(), act(cx, |m, _, _| m.onboarding.step = 2))),
            )
        })
}

fn pin_step(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let pin = m.forms.ob_pin.read(cx).text.clone();
    let busy = m.onboarding.busy;
    let ok = pin.len() == 8 && !busy;
    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(body("On your PS5, open Settings › System › Remote Play › Link Device. Type the 8-digit number it shows."))
        .child(div().w(px(260.)).child(m.forms.ob_pin.clone()))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(button("ob-link", div().min_w(px(100.)).flex().justify_center().child("Link"), Kind::Primary, false, ok, act(cx, move |m, _, cx| {
                    let host = m.forms.ob_host.read(cx).text.trim().to_string();
                    let account = m.forms.ob_account.read(cx).text.trim().to_string();
                    m.onboarding.busy = true;
                    m.onboarding.message = None;
                    let h2 = host.clone();
                    m.pair(host, account, pin.clone(), cx, move |m, c, cx| {
                        m.onboarding.busy = false;
                        match c {
                            Some(c) => {
                                m.onboarding.paired = Some(c);
                                m.onboarding.step = 3;
                                m.check_network(h2, cx);
                            }
                            None => {
                                m.onboarding.message = Some(format!(
                                    "{} The PIN changes every few minutes; get a fresh one if needed.",
                                    m.pairing_status.clone().unwrap_or("Linking failed.".into())
                                ))
                            }
                        }
                    });
                })))
                .when(busy, |d| d.child(spinner())),
        )
}

fn network_step(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let name = m.onboarding.paired.as_ref().map(|p| p.nickname.clone()).unwrap_or(m.onboarding.console_name.clone());
    let mut d = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(accent()).child(format!("✓  Linked with {name}")));
    match &m.network {
        Some(n) => {
            d = d
                .child(body(format!("{}  {}", if n.link == Link::Ethernet { "⌁" } else { "◠" }, n.summary())))
                .child(small(format!(
                    "Pixel streams at 30 fps and generates 60, at {} Mbit/s for this connection. You can change this later in Remote Play settings.",
                    n.recommended_bitrate_kbps() / 1000
                )).text_color(text2()));
            if n.link == Link::WiFi && n.awdl_active && !m.awdl_paused {
                d = d.child(
                    card()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child("Smoother Wi-Fi streaming"))
                        .child(small("AirDrop and Handoff briefly borrow your Wi-Fi radio about once a second, which makes streamed video stutter. Pixel can pause them while it's open; they come back when you quit Pixel. macOS asks for your password once.").text_color(text2()))
                        .child(div().flex().child(button("ob-awdl", "Pause AirDrop & Handoff while Pixel is open", Kind::Secondary, true, true, act(cx, |m, _, cx| m.optimize_wifi(cx))))),
                );
            } else if m.awdl_paused {
                d = d.child(body("✓  AirDrop & Handoff paused while Pixel is open").text_color(accent()));
            }
        }
        None => d = d.child(div().flex().items_center().gap(px(10.)).child(spinner()).child(body("Checking your connection…"))),
    }
    d.child(div().pt(px(10.)).flex().child(button("ob-play", "▶  Start playing", Kind::Primary, false, true, act(cx, |m, _, cx| {
        m.finish_onboarding();
        m.pane = Pane::Dashboard;
        if let Some(c) = m.onboarding.paired.clone() {
            m.start_remote_play(c, cx);
        }
    }))))
}

fn capture(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let check = |s: &str| div().flex().gap(px(8.)).child(div().text_color(accent()).child("✓")).child(body(s.to_string()));
    let cards: Vec<_> = m.endpoints.iter().filter(|e| e.kind == SourceKind::CaptureCard).cloned().collect();
    let mut d = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(title(22., "HDMI capture card"))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(check("PS5 → HDMI out → capture card → USB-C → this Mac"))
                .child(check("On the PS5: Settings › System › HDMI › Enable HDCP: Off (otherwise the picture is black)"))
                .child(check("On the PS5: Settings › Screen and Video › HDR: Off, resolution 1080p")),
        )
        .child(div().pt(px(6.)).text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child("Your capture card"));
    if cards.is_empty() {
        d = d.child(body("No capture device found. Plug it in. It appears here automatically.").text_color(text2()));
    }
    for (i, e) in cards.into_iter().enumerate() {
        let id = e.id.clone();
        d = d.child(
            div()
                .id(SharedString::from(format!("ob-card-{i}")))
                .flex()
                .items_center()
                .gap(px(12.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(surface_bg())
                .border_1()
                .border_color(line())
                .cursor_pointer()
                .hover(|s| s.bg(surface_hi()))
                .child(div().child(if e.detail.contains("External") { "⌁" } else { "◎" }))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(e.name.clone()))
                        .child(small(e.detail.clone()).text_color(text2())),
                )
                .child(label("Start").text_color(accent()))
                .on_click(act(cx, move |m, _, cx| {
                    m.selected_endpoint_id = Some(id.clone());
                    m.finish_onboarding();
                    m.pane = Pane::Dashboard;
                    m.start(cx);
                })),
        );
    }
    d
}
