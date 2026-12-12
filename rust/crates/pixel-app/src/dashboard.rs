// SPDX-License-Identifier: GPL-3.0-only
//! Play pane: player with overlays, stats column, now-playing bar, frame-rate
//! graph, on-screen DualSense and keyboard.

use gpui::prelude::FluentBuilder;
use gpui::*;
use pixel_core::SourceKind;
use pixel_engine::present::ViewMode;
use pixel_engine::settings::{EngineMetrics, FrameGenerator};
use pixel_input::gamepad::{PadButton, PadMotion, PadSnapshot};
use pixel_input::keyboard::InputKey;
use pixel_input::network::Link;

use crate::model::{AppModel, FpsHistory};
use crate::theme::*;
use crate::views::{Cx, act};
use crate::{images, keyinput};

pub fn generator_label(m: &EngineMetrics) -> String {
    match m.generator {
        FrameGenerator::AppleAi => "Apple AI".into(),
        FrameGenerator::MetalFx => "MetalFX".into(),
        FrameGenerator::OpticalFlow => format!("Optical flow · {}", m.quality.label()),
    }
}

pub fn view(m: &mut AppModel, window: &mut Window, cx: &mut Cx) -> impl IntoElement {
    let live = m.is_running || m.is_busy;
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(14.))
        .p(px(18.))
        .child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(12.))
                        .when(live || m.manual_game.is_some(), |d| d.child(now_playing(m, cx)))
                        .child(player(m, false, window, cx)),
                )
                .child(stats_column(m, live, cx)),
        )
        .child(
            div()
                .flex()
                .min_w_0()
                .gap(px(14.))
                .child(div().flex_1().min_w(px(220.)).child(fps_meter(&m.fps, live)))
                .child(div().flex_shrink().min_w_0().overflow_hidden().child(controller_panel(m, cx))),
        )
}

/// The video, fitted to the picture's aspect ratio (no black bars inside the
/// frame). `theater`: full-window player, no frame.
pub fn player(m: &AppModel, theater: bool, _window: &mut Window, cx: &mut Cx) -> impl IntoElement {
    let live = m.is_running || m.is_busy;
    let met = &m.metrics;
    let out_screen = m.video.output_screen();
    let content: AnyElement = match (&m.engine, live, out_screen) {
        (Some(_), true, Some(screen)) => div()
            .size_full()
            .bg(black_a(1.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(div().text_size(px(26.)).text_color(text3()).child("▭"))
            .child(label(format!("Playing on {screen}")).text_color(text2()))
            .child(button("bring-back", "Bring back", Kind::Secondary, true, true, act(cx, |m, _, cx| m.close_output_window(cx))))
            .into_any_element(),
        (Some(engine), true, None) => m
            .video
            .slot(engine.clone(), ViewMode::Output, m.settings.vsync, m.settings.just_in_time_rendering, if theater { 0.0 } else { 14.0 })
            .into_any_element(),
        _ => empty_player(m, cx).into_any_element(),
    };
    let badge_text = if met.interpolating {
        format!("{} → {} fps", met.content_fps.round() as i64, met.output_fps.round() as i64)
    } else {
        format!("{} fps", fmt_fps(met.output_fps))
    };
    // Fit the picture's aspect ratio into the space measured last frame.
    let aspect = met.format.filter(|f| f.width > 0 && f.height > 0).map(|f| f.width as f32 / f.height as f32).unwrap_or(16. / 9.);
    let area = m.player_area.get();
    let (bw, bh) = if live && area.width > px(0.) && area.height > px(0.) {
        let (aw, ah) = (f32::from(area.width), f32::from(area.height));
        if aw / ah > aspect { (ah * aspect, ah) } else { (aw, aw / aspect) }
    } else {
        (f32::from(area.width), f32::from(area.height))
    };
    let measured = m.player_area.clone();
    div()
        .relative()
        .w_full()
        .when(theater, |d| d.h_full())
        .when(!theater, |d| d.flex_1())
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            canvas(
                move |b, window, _| {
                    if measured.get() != b.size {
                        measured.set(b.size);
                        window.refresh();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .relative()
                .flex_none()
                .when(bw > 0. && bh > 0., |d| d.w(px(bw.floor())).h(px(bh.floor())))
                .when(!(bw > 0. && bh > 0.), |d| d.size_full())
                .when(!theater, |d| d.rounded(px(RADIUS + 2.)).border_1().border_color(edge()))
                .overflow_hidden()
                .when(!live, |d| {
                    d.bg(linear_gradient(160., linear_color_stop(rgb(0x0c1612), 0.), linear_color_stop(rgb(0x050506), 0.7)))
                })
                .child(content)
                .when(live, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(if theater { 40. } else { 14. }))
                            .left(px(14.))
                            .flex()
                            .gap(px(6.))
                            .child(badge(badge_text, if met.interpolating { accent() } else { text2() }, true))
                            .when(met.interpolating, |d| d.child(badge(generator_label(met), text2(), false))),
                    )
                })
                .when(live && m.video.output_screen().is_none(), |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(12.))
                            .right(px(12.))
                            .child(
                                // Clicks here are for the app, not the game.
                                canvas(
                                    |b, _, _| b,
                                    |_, b, _, _| {
                                        let (x, y, w, h) = (f64::from(b.origin.x), f64::from(b.origin.y), f64::from(b.size.width), f64::from(b.size.height));
                                        crate::keyinput::VIDEO_HOLE.with(|r| r.set(Some((x - 6., y - 6., w + 12., h + 12.))));
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            )
                            .child(button(
                                "full",
                                if theater { "⤡" } else { "⤢" },
                                Kind::Secondary,
                                true,
                                true,
                                act(cx, |m, _, _| m.theater = !m.theater),
                            )),
                    )
                })
                .when(live && m.show_source_preview && m.engine.is_some(), |d| {
                    let engine = m.engine.clone().unwrap();
                    d.child(
                        div()
                            .absolute()
                            .bottom(px(14.))
                            .right(px(14.))
                            .w(px(200.))
                            .h(px(112.5))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(white_a(0.15))
                            .child(m.video.slot(engine, ViewMode::Input, true, false, 8.0))
                            .child(
                                div()
                                    .absolute()
                                    .top(px(6.))
                                    .left(px(6.))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(white_a(0.7))
                                    .child("SOURCE"),
                            ),
                    )
                }),
        )
}

fn empty_player(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let paired = m.paired.first().cloned();
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(22.))
        .p(px(30.))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(accent()).child("FRAME GENERATION"))
                .child(div().text_size(px(34.)).font_weight(FontWeight::BOLD).text_color(text()).child("30 fps in. 60 fps out."))
                .child(body("Drop a video here, or pick a source.")),
        )
        .child(
            div()
                .flex()
                .gap(px(10.))
                .child(button(
                    "e-open",
                    "▶  Open video",
                    Kind::Primary,
                    false,
                    true,
                    act(cx, |m, _, cx| {
                        m.open_file(true, cx);
                    }),
                ))
                .child(match paired {
                    Some(c) => button("e-rp", format!("◎  {}", c.nickname), Kind::Secondary, false, true, act(cx, move |m, _, cx| m.start_remote_play(c.clone(), cx))),
                    None => button("e-rp", "◎  Connect PS5", Kind::Secondary, false, true, act(cx, |m, _, _| m.show_onboarding = true)),
                })
                .child(button(
                    "e-cap",
                    "⎓  Capture card",
                    Kind::Secondary,
                    false,
                    true,
                    act(cx, |m, _, cx| {
                        m.source_kind = SourceKind::CaptureCard;
                        let engine = m.engine.clone();
                        m.bg(
                            cx,
                            move || engine.map(|e| pixel_input::VideoInputProvider::endpoints(e.provider(SourceKind::CaptureCard))).unwrap_or_default(),
                            |m, list, cx| {
                                m.selected_endpoint_id = list.first().map(|e| e.id.clone());
                                m.endpoints = list;
                                if m.selected_endpoint().is_some() { m.start(cx) } else { m.show_onboarding = true }
                            },
                        );
                    }),
                ))
                .child(button("e-demo", "Demo", Kind::Ghost, false, true, act(cx, |m, _, cx| m.start_test_pattern(cx)))),
        )
}

fn stats_column(m: &AppModel, live: bool, cx: &mut Cx) -> impl IntoElement {
    let met = &m.metrics;
    let stat_row = |l: &str, v: String, sub: String, tint: Rgba, last: bool| {
        div()
            .flex()
            .flex_col()
            .child(div().px(px(14.)).py(px(7.)).child(stat(l, v, Some(sub), tint, true)))
            .when(!last, |d| d.child(div().px(px(16.)).child(hline())))
    };
    div()
        .w(px(176.))
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .bg(surface_bg())
        .rounded(px(RADIUS))
        .border_1()
        .border_color(edge())
        .when(!live, |d| d.opacity(0.55))
        .child(stat_row("Source", fmt_fps(met.content_fps), "fps unique".into(), text(), false))
        .child(stat_row(
            "Output",
            fmt_fps(met.output_fps),
            format!("{} Hz display", met.display_hz as i64),
            if met.interpolating { accent() } else { text() },
            false,
        ))
        .child(stat_row("Generated", fmt_fps(met.generated_fps), if met.interpolating { generator_label(met) } else { "off".into() }, text(), false))
        .child(stat_row("Latency", fmt_ms(met.latency_ms, 0), "content → screen".into(), text(), false))
        .child(stat_row(
            "GPU",
            fmt_ms(met.synth_gpu_ms + met.motion_gpu_ms, 1),
            met.gpu_utilization.map(|u| format!("{} % load", u as i64)).unwrap_or("per frame pair".into()),
            text(),
            false,
        ))
        .child(stat_row(
            "Resolution",
            met.format.map(|f| format!("{}×{}", f.width, f.height)).unwrap_or("—".into()),
            if met.upscaler.is_empty() { "native".into() } else { met.upscaler.clone() },
            text(),
            true,
        ))
        .child(div().flex_1())
        .when(live && met.source_kind == Some(SourceKind::RemotePlay), |d| d.child(stream_health(m, cx)))
        .when(live && !met.metalfx_status.is_empty(), |d| d.child(div().p(px(12.)).child(note(met.metalfx_status.clone(), warn()))))
}

fn stream_health(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let met = &m.metrics;
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(14.))
        .py(px(10.))
        .text_size(px(11.5))
        .when_some(m.network.as_ref(), |d, n| d.child(div().text_color(text2()).child(if n.link == Link::Ethernet { "⎓ Ethernet" } else { "◠ Wi-Fi" })))
        .when_some(met.source.network_rtt_ms, |d, r| d.child(div().text_color(text3()).child(format!("{r:.0} ms ping"))))
        .child(if met.source.stream_damage > 0 {
            div().text_color(warn()).child(format!("⚠ {} damaged frames hidden", met.source.stream_damage))
        } else {
            div().text_color(accent()).child("✓ Clean stream")
        })
        .when(m.network.as_ref().is_some_and(|n| n.link == Link::WiFi && n.awdl_active) && !m.awdl_paused, |d| {
            d.child(button("fix-wifi", "Fix Wi-Fi stutter", Kind::Secondary, true, true, act(cx, |m, _, cx| m.optimize_wifi(cx))))
        })
}

fn now_playing(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let eff = m.effective_settings();
    let enhanced = m.now_playing.as_ref().is_some_and(|g| g.is_enhanced());
    let left: AnyElement = match &m.now_playing {
        Some(g) => {
            let art: AnyElement = match g.entry.as_ref().and_then(|e| e.logo_url.clone()) {
                // Explicit size on the image too: with only `size_full` a tall
                // logo (GTA VI) drew at its own size over the video.
                Some(logo) => div()
                    .flex_shrink_0()
                    .w(px(160.))
                    .h(px(40.))
                    .overflow_hidden()
                    .child(images::sized(Some(&logo), true, 160., 40.))
                    .into_any_element(),
                None => div()
                    .w(px(30.))
                    .h(px(40.))
                    .rounded(px(5.))
                    .overflow_hidden()
                    .child(images::art(g.entry.as_ref().and_then(|e| e.cover_url.as_deref()), false))
                    .into_any_element(),
            };
            let sub = match g.profile {
                Some(p) => format!(
                    "{} · {} motion, {}",
                    g.source.label(),
                    p.tuning.quality.label(),
                    if eff.generator == FrameGenerator::MetalFx { "MetalFX" } else { "optical flow" }
                ),
                None => g.source.label().into(),
            };
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .child(art)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().flex().items_center().gap(px(8.)).child(label(g.name.clone())).when(g.is_enhanced(), |d| d.child(enhanced_tag())))
                        .child(small(sub)),
                )
                .into_any_element()
        }
        None => div()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(div().text_size(px(20.)).text_color(text3()).child("?"))
            .child(
                div().flex().flex_col().gap(px(3.)).child(label("Unknown game").text_color(text2())).child(small(if m.psn_linked {
                    "Your PSN status shows no game yet. Pick it to apply its profile."
                } else if m.metrics.source_kind == Some(SourceKind::File) {
                    "Not recognised from the file name. Pick it to apply its profile."
                } else {
                    "Link PSN so Pixel sees what you play, or pick the game."
                })),
            )
            .into_any_element(),
    };
    div()
        .flex()
        .items_center()
        .gap(px(14.))
        .px(px(14.))
        .py(px(10.))
        .min_h(px(60.))
        .bg(surface_bg())
        .rounded(px(RADIUS))
        .border_1()
        .border_color(if enhanced { accent_a(0.35) } else { line() })
        .child(left)
        .child(div().flex_1())
        .when(m.now_playing.is_none() && !m.psn_linked && m.metrics.source_kind != Some(SourceKind::File), |d| {
            d.child(button("np-link", "Link PSN to detect", Kind::Primary, true, true, act(cx, |m, _, _| m.show_psn_link = true)))
        })
        .when(m.manual_game.is_some(), |d| d.child(button("np-auto", "Auto-detect", Kind::Ghost, true, true, act(cx, |m, _, cx| m.set_manual_game(None, cx)))))
        .child(button(
            "np-pick",
            if m.now_playing.is_none() { "Choose game" } else { "Change" },
            Kind::Secondary,
            true,
            true,
            act(cx, |m, _, _| m.show_game_picker = true),
        ))
}

// ---- frame-rate graph

fn source_color() -> Rgba {
    rgb(0xff6bb8)
}

pub fn fps_meter(h: &FpsHistory, live: bool) -> impl IntoElement {
    let reading = |l: &str, v: Option<f64>, tint: Rgba| {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().size(px(7.)).rounded_full().bg(tint))
            .child(caps(l))
            .child(number(18., if live { v.map(|v| format!("{v:.1}")).unwrap_or("—".into()) } else { "—".into() }, tint))
            .child(small("fps"))
    };
    let (src, out): (Vec<f64>, Vec<f64>) = (h.source.iter().copied().collect(), h.output.iter().copied().collect());
    div()
        .size_full()
        .min_h(px(150.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .px(px(16.))
        .py(px(12.))
        .bg(surface_bg())
        .rounded(px(RADIUS))
        .border_1()
        .border_color(edge())
        .when(!live, |d| d.opacity(0.55))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(18.))
                .child(reading("Source", src.last().copied(), source_color()))
                .child(reading("Pixel", out.last().copied(), accent()))
                .child(div().flex_1())
                .child(small("30 s")),
        )
        .child(
            div().flex_1().w_full().border_b_1().border_color(line()).child(
                canvas(
                    |_, _, _| (),
                    move |b, _, window, _| {
                        let top = src.iter().chain(&out).copied().fold(70.0f64, |a, v| a.max(v * 1.1));
                        let (x0, y0, w, hgt) = (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
                        let y = |v: f64| y0 + hgt - (v.min(top) / top) as f32 * hgt;
                        for g in [30.0, 60.0] {
                            if g < top {
                                let mut x = x0;
                                while x < x0 + w {
                                    window.paint_quad(fill(Bounds::new(point(px(x), px(y(g))), size(px(3.), px(1.))), line()));
                                    x += 7.0;
                                }
                            }
                        }
                        let step = w / (FpsHistory::CAPACITY - 1) as f32;
                        for (vals, color) in [(&src, source_color()), (&out, accent())] {
                            if vals.len() < 2 {
                                continue;
                            }
                            let start = x0 + w - (vals.len() - 1) as f32 * step;
                            let mut pb = PathBuilder::stroke(px(1.8));
                            for (i, v) in vals.iter().enumerate() {
                                let p = point(px(start + i as f32 * step), px(y(*v)));
                                if i == 0 { pb.move_to(p) } else { pb.line_to(p) }
                            }
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, color);
                            }
                        }
                    },
                )
                .size_full(),
            ),
        )
}

// ---- on-screen controller + keyboard

fn controller_panel(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let active = m.is_running && m.metrics.controls_linked;
    let live = m.engine.as_ref().and_then(|e| e.remote_play.live_pad()).or_else(PadSnapshot::physical);
    div()
        .flex()
        .items_center()
        .gap(px(20.))
        .px(px(18.))
        .py(px(12.))
        .bg(surface_bg())
        .rounded(px(RADIUS))
        .border_1()
        .border_color(edge())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().flex().items_center().gap(px(14.)).child(dualsense(live, active, cx)).child(gyro(PadMotion::read())))
                .when(!active, |d| {
                    d.child(small(if m.metrics.controls_status.is_empty() {
                        "Start Remote Play, or a capture card with a paired PS5, to send input".to_string()
                    } else {
                        m.metrics.controls_status.clone()
                    }))
                }),
        )
        .child(div().w(px(1.)).h(px(130.)).bg(line()))
        .child(virtual_keyboard(m))
}

fn dualsense(live: Option<PadSnapshot>, interactive: bool, cx: &mut Cx) -> impl IntoElement {
    let down = |b: PadButton| live.is_some_and(|l| l.is_down(b));
    let at = |x: f32, y: f32, w: f32, h: f32| div().absolute().left(px(x - w / 2.)).top(px(y - h / 2.)).w(px(w)).h(px(h));
    let press = |id: &str, b: PadButton, el: Div, cx: &Cx| {
        let e = cx.entity().downgrade();
        let e2 = e.clone();
        let e3 = e.clone();
        el.id(SharedString::from(id.to_string()))
            .when(interactive, |d| d.cursor_pointer())
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                if interactive {
                    let _ = e.update(cx, |m, _| m.engine.as_ref().map(|en| en.remote_play.set_virtual(b, true)));
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                let _ = e2.update(cx, |m, _| m.engine.as_ref().map(|en| en.remote_play.set_virtual(b, false)));
            })
            // Released after sliding off the button: on_mouse_up never fires
            // there, and the button stayed held (L2 braking on its own).
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                let _ = e3.update(cx, |m, _| m.engine.as_ref().map(|en| en.remote_play.set_virtual(b, false)));
            })
    };
    let lit = |on: bool, base: Rgba| if on { accent() } else { base };
    let face = |id: &str, b: PadButton, sym: &str, x: f32, y: f32, cx: &Cx| {
        let on = down(b);
        press(
            id,
            b,
            at(x, y, 19., 19.)
                .rounded_full()
                .bg(lit(on, white_a(0.16)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(9.))
                .font_weight(FontWeight::BOLD)
                .text_color(if on { on_accent() } else { text2() })
                .child(sym.to_string()),
            cx,
        )
    };
    let dpad = |id: &str, b: PadButton, sym: &str, x: f32, y: f32, cx: &Cx| {
        let on = down(b);
        press(
            id,
            b,
            at(x, y, 17., 17.)
                .rounded(px(4.))
                .bg(lit(on, white_a(0.16)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(7.))
                .text_color(if on { on_accent() } else { text3() })
                .child(sym.to_string()),
            cx,
        )
    };
    let bumper = |id: &str, b: PadButton, l: &str, x: f32, cx: &Cx| {
        let on = down(b);
        press(
            id,
            b,
            at(x + 29., 33., 58., 12.)
                .rounded(px(5.))
                .bg(lit(on, rgb(0x3d3d3d)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(8.))
                .font_weight(FontWeight::BOLD)
                .text_color(if on { on_accent() } else { text3() })
                .child(l.to_string()),
            cx,
        )
    };
    let trigger = |id: &str, b: PadButton, l: &str, v: u8, x: f32, cx: &Cx| {
        let level = v as f32 / 255.0;
        press(
            id,
            b,
            at(x + 29., 12., 58., 16.)
                .rounded(px(6.))
                .overflow_hidden()
                .bg(rgb(0x333333))
                .child(div().absolute().left_0().top_0().h_full().w(px(58. * level)).bg(accent_a(if down(b) { 1.0 } else { 0.55 })))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(9.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if level > 0.5 { on_accent() } else { text2() })
                        .child(l.to_string()),
                ),
            cx,
        )
    };
    let stick = |right: bool, x: f32, y: f32| {
        let (sx, sy) = live.map(|l| if right { (l.rx, l.ry) } else { (l.lx, l.ly) }).unwrap_or((0, 0));
        let clicked = down(if right { PadButton::R3 } else { PadButton::L3 });
        let (ox, oy) = (sx as f32 / 32767.0 * 9.0, sy as f32 / 32767.0 * 9.0);
        at(x, y, 46., 46.).rounded_full().bg(black_a(0.55)).child(
            div()
                .absolute()
                .left(px(12. + ox))
                .top(px(12. + oy))
                .size(px(22.))
                .rounded_full()
                .bg(if clicked { accent() } else { rgb(0x4d4d4d) })
                .border_1()
                .border_color(white_a(0.12)),
        )
    };
    let small_key = |id: &str, b: PadButton, x: f32, cx: &Cx| press(id, b, at(x, 52., 7., 15.).rounded_full().bg(lit(down(b), white_a(0.22))), cx);
    let shell = rgb(0x404040);
    div()
        .relative()
        .w(px(330.))
        .h(px(206.))
        // shell
        .child(at(165., 92., 292., 104.).rounded(px(34.)).bg(shell))
        .child(at(62., 140., 66., 126.).rounded(px(33.)).bg(shell))
        .child(at(268., 140., 66., 126.).rounded(px(33.)).bg(shell))
        .child(at(165., 134., 150., 58.).rounded(px(26.)).bg(rgb(0x1c1c1c)))
        .child(trigger("l2", PadButton::L2, "L2", live.map(|l| l.l2).unwrap_or(0), 34., cx))
        .child(trigger("r2", PadButton::R2, "R2", live.map(|l| l.r2).unwrap_or(0), 238., cx))
        .child(bumper("l1", PadButton::L1, "L1", 34., cx))
        .child(bumper("r1", PadButton::R1, "R1", 238., cx))
        .child(press(
            "touchpad",
            PadButton::Touchpad,
            at(165., 70., 110., 50.).rounded(px(9.)).bg(lit(down(PadButton::Touchpad), white_a(0.10))).border_1().border_color(white_a(0.10)),
            cx,
        ))
        .child(at(108., 70., 3., 40.).rounded_full().bg(if live.is_none() { white_a(0.08) } else { accent_a(0.55) }))
        .child(at(222., 70., 3., 40.).rounded_full().bg(if live.is_none() { white_a(0.08) } else { accent_a(0.55) }))
        .child(small_key("create", PadButton::Create, 98., cx))
        .child(small_key("options", PadButton::Options, 232., cx))
        .child(dpad("up", PadButton::Up, "▲", 66., 66., cx))
        .child(dpad("down", PadButton::Down, "▼", 66., 102., cx))
        .child(dpad("left", PadButton::Left, "◀", 48., 84., cx))
        .child(dpad("right", PadButton::Right, "▶", 84., 84., cx))
        .child(face("tri", PadButton::Triangle, "△", 264., 64., cx))
        .child(face("cross", PadButton::Cross, "✕", 264., 104., cx))
        .child(face("square", PadButton::Square, "□", 244., 84., cx))
        .child(face("circle", PadButton::Circle, "○", 284., 84., cx))
        .child(stick(false, 122., 132.))
        .child(stick(true, 208., 132.))
        .child(press(
            "psb",
            PadButton::Ps,
            at(165., 134., 20., 20.)
                .rounded_full()
                .bg(lit(down(PadButton::Ps), white_a(0.14)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(7.))
                .font_weight(FontWeight::BOLD)
                .text_color(if down(PadButton::Ps) { on_accent() } else { text2() })
                .child("PS"),
            cx,
        ))
        .child(at(165., 154., 16., 5.).rounded_full().bg(white_a(0.12)))
}

/// Tilt (a bubble level) and rotation speed of the controller connected to this Mac.
fn gyro(motion: Option<PadMotion>) -> impl IntoElement {
    div()
        .w(px(84.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .child(caps("Gyro"))
        .child(
            div()
                .relative()
                .size(px(72.))
                .rounded_full()
                .border_1()
                .border_color(line())
                .child(div().absolute().inset(px(18.)).rounded_full().border_1().border_color(line()))
                .child(div().absolute().left(px(35.5)).top_0().w(px(1.)).h_full().bg(line()))
                .child(div().absolute().top(px(35.5)).left_0().h(px(1.)).w_full().bg(line()))
                .when_some(motion, |d, m| {
                    let (gx, gy, gz) = m.gravity;
                    let n = (gx * gx + gy * gy + gz * gz).sqrt().max(0.001);
                    let (tx, ty) = ((gx / n).clamp(-1.0, 1.0) as f32, (-gz / n).clamp(-1.0, 1.0) as f32);
                    d.child(div().absolute().left(px(30. + tx * 30.)).top(px(30. + ty * 30.)).size(px(12.)).rounded_full().bg(accent()))
                }),
        )
        .child(match motion {
            Some(m) => {
                let rate = |a: &str, v: f64| div().text_size(px(9.5)).font_family(MONO).text_color(text3()).child(format!("{a} {:+5.0}°/s", v.to_degrees()));
                div().flex().flex_col().gap(px(1.)).child(rate("P", m.rotation.0)).child(rate("Y", m.rotation.1)).child(rate("R", m.rotation.2))
            }
            None => small("No controller"),
        })
}

/// On-screen Mac keyboard: keys light up while held; mapped keys outlined.
fn virtual_keyboard(m: &AppModel) -> impl IntoElement {
    let kb = m.keyboard.borrow();
    let iso = keyinput::is_iso();
    let k = |c: u16, w: f32, l: Option<&str>| (c, w, l.map(String::from));
    let numbers = [18u16, 19, 20, 21, 23, 22, 26, 28, 25, 29, 27, 24];
    let l1 = [12u16, 13, 14, 15, 17, 16, 32, 34, 31, 35, 33, 30];
    let l2 = [0u16, 1, 2, 3, 5, 4, 38, 40, 37, 41, 39];
    let l3 = [6u16, 7, 8, 9, 11, 45, 46, 43, 47, 44];
    let mut rows: Vec<Vec<(u16, f32, Option<String>)>> = vec![];
    let first = if iso { 10 } else { 50 };
    rows.push(std::iter::once(k(first, 1., None)).chain(numbers.iter().map(|c| k(*c, 1., None))).chain([k(51, 1.5, Some("⌫"))]).collect());
    rows.push(
        std::iter::once(k(48, 1.5, Some("⇥")))
            .chain(l1.iter().map(|c| k(*c, 1., None)))
            .chain([if iso { k(36, 1., Some("⏎")) } else { k(42, 1., None) }])
            .collect(),
    );
    rows.push(
        std::iter::once(k(57, 1.75, Some("⇪")))
            .chain(l2.iter().map(|c| k(*c, 1., None)))
            .chain(if iso { vec![k(42, 1., None), k(36, 0.75, Some(" "))] } else { vec![k(36, 1.75, Some("⏎"))] })
            .collect(),
    );
    rows.push(
        (if iso { vec![k(56, 1.25, Some("⇧")), k(50, 1., None)] } else { vec![k(56, 2.25, Some("⇧"))] })
            .into_iter()
            .chain(l3.iter().map(|c| k(*c, 1., None)))
            .chain([k(60, 2.25, Some("⇧"))])
            .collect(),
    );
    rows.push(vec![
        k(63, 1., Some("fn")),
        k(59, 1., Some("⌃")),
        k(58, 1., Some("⌥")),
        k(55, 1.25, Some("⌘")),
        k(49, 5., Some("")),
        k(54, 1.25, Some("⌘")),
        k(61, 1., Some("⌥")),
        k(123, 1., Some("←")),
        k(126, 1., Some("↑↓")),
        k(124, 1., Some("→")),
    ]);
    let (gap, width) = (3.0f32, 430.0f32);
    let unit = (width - gap * 14.) / 14.5 + gap;
    div().w(px(width)).flex().flex_col().gap(px(gap)).children(rows.into_iter().map(|row| {
        div().flex().gap(px(gap)).children(row.into_iter().map(|(code, w, l)| {
            let down = kb.physical.contains(&code) || (code == 126 && kb.physical.contains(&125));
            let mapped = kb.mapping.is_bound(&InputKey::key(code, ""));
            let label = l.clone().unwrap_or_else(|| keyinput::character(code).unwrap_or_default());
            div()
                .w(px((w * unit - gap).max(0.)))
                .h(px(22.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(if l.is_some() || label.chars().count() > 1 { 8.5 } else { 10. }))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if down { on_accent() } else if mapped { text() } else { text3() })
                .bg(if down { accent() } else if mapped { surface_hi2() } else { surface_hi() })
                .border_1()
                .border_color(if mapped && !down { accent_a(0.35) } else { line() })
                .child(label)
        }))
    }))
}
