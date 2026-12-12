// SPDX-License-Identifier: GPL-3.0-only
//! Settings, Remote Play, Keyboard, Benchmark and Diagnostics panes.

use gpui::prelude::FluentBuilder;
use gpui::*;
use pixel_core::{FrameGenerationMode, LatencyMode, PerformanceTarget, SourceKind};
use pixel_engine::perf::{APPLE_AI_LABEL, ai_upscaling_available, apple_ai_available, metalfx_available};
use pixel_engine::settings::{FrameGenerator, UpscalingMode};
use pixel_gpu::QualityMode;
use pixel_input::decoder::VideoCodec;
use pixel_input::feedback::ControllerFeedback;
use pixel_input::keyboard::{KeyKind, PadTarget};
use pixel_input::remoteplay::{Resolution, backend_available, backend_version};

use crate::dashboard::generator_label;
use crate::model::{AppModel, PerfPhase, SignInKind};
use crate::native;
use crate::preset::Preset;
use crate::update::{self, UpdateState};
use crate::theme::*;
use crate::views::{Cx, act, act_v, dropdown};

// ---- Settings

pub fn settings(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let s = m.settings.clone();
    let mut content: Vec<AnyElement> = vec![];
    if let Some(p) = m.now_playing.as_ref().and_then(|g| g.profile) {
        content.push(
            card()
                .p(px(14.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(enhanced_tag())
                .child(small(format!(
                    "{} profile is active: it sets generator, quality, latency and repeat removal while the game is on screen. Your choices below come back afterwards.",
                    p.full_name
                )).text_color(text2()))
                .into_any_element(),
        );
    }
    content.push(picture_section(&s, cx).into_any_element());
    if m.source_kind == SourceKind::CaptureCard {
        let res_opts = [(720, "1280×720"), (1080, "1920×1080"), (1440, "2560×1440"), (2160, "3840×2160")];
        let cur = res_opts.iter().find(|o| o.0 == s.capture_request.height).map(|o| o.1.to_string());
        content.push(
            section(
                "Capture card",
                None,
                vec![
                    row(
                        "Resolution",
                        None,
                        false,
                        dropdown("cap-res", cur, res_opts.iter().map(|o| o.1.to_string()).collect(), vec![], None, cx, move |m, i, cx| {
                            let h = res_opts[i].0;
                            m.set_settings(
                                |s| {
                                    s.capture_request.height = h;
                                    s.capture_request.width = match h {
                                        2160 => 3840,
                                        1440 => 2560,
                                        720 => 1280,
                                        _ => 1920,
                                    };
                                },
                                cx,
                            )
                        }),
                    ),
                    row(
                        "Max frame rate",
                        Some("PS5: turn off Settings › System › HDMI › Enable HDCP, or the card gets no picture.".into()),
                        true,
                        segmented(
                            "cap-fps",
                            &(s.capture_request.max_frame_rate as i64),
                            vec![(30, "30"), (60, "60"), (120, "120")],
                            true,
                            act_v(cx, |m, v: i64, cx| m.set_settings(|s| s.capture_request.max_frame_rate = v as f64, cx)),
                        ),
                    ),
                ],
            )
            .into_any_element(),
        );
    }
    let generator_note = match s.generator {
        FrameGenerator::OpticalFlow => "Pixel's DIS optical flow with occlusion-aware splatting, on the GPU.",
        FrameGenerator::MetalFx if metalfx_available() => {
            "Apple MetalFX, guided by Pixel's motion. Midpoints only (30 → 60); flow covers cuts and warm-up."
        }
        FrameGenerator::MetalFx => "Needs macOS 26 and a supported GPU.",
        FrameGenerator::AppleAi if apple_ai_available() => "Apple's ML interpolator on the Neural Engine. About 16 ms more lag.",
        FrameGenerator::AppleAi => "Needs macOS 26 on Apple silicon.",
    };
    let gen_opts = [(FrameGenerator::OpticalFlow, "Optical flow"), (FrameGenerator::MetalFx, "MetalFX"), (FrameGenerator::AppleAi, "Apple AI")];
    let mut disabled = vec![];
    if !metalfx_available() {
        disabled.push(1);
    }
    if !apple_ai_available() {
        disabled.push(2);
    }
    let fps_opts: Vec<(f64, String)> = std::iter::once((0.0, "Match display".to_string()))
        .chain([30.0, 40.0, 45.0, 50.0, 60.0, 90.0, 120.0].iter().map(|v| (*v, format!("{} fps", *v as i64))))
        .collect();
    let (t, e) = (s.target_output_fps, m.metrics.effective_output_fps);
    let mismatch = (t > 0.0 && e > 0.0 && (e - t).abs() > 0.5)
        .then(|| format!("This {} Hz display shows {} fps evenly.", m.metrics.display_hz as i64, e.round() as i64));
    let mut gen_rows = vec![
        row(
            "Mode",
            Some("Auto generates when the display is at least 1.45× the source rate.".into()),
            false,
            segmented(
                "fg-mode",
                &s.frame_generation,
                vec![(FrameGenerationMode::Auto, "Auto"), (FrameGenerationMode::On, "Always"), (FrameGenerationMode::Off, "Off")],
                true,
                act_v(cx, |m, v, cx| m.set_settings(|s| s.frame_generation = v, cx)),
            ),
        ),
        row(
            "Generator",
            Some(generator_note.into()),
            false,
            dropdown(
                "gen",
                gen_opts.iter().find(|o| o.0 == s.generator).map(|o| o.1.to_string()),
                gen_opts.iter().map(|o| o.1.to_string()).collect(),
                disabled,
                Some(150.),
                cx,
                move |m, i, cx| m.set_settings(|s| s.generator = gen_opts[i].0, cx),
            ),
        ),
    ];
    if s.generator != FrameGenerator::AppleAi {
        gen_rows.push(row(
            "Quality",
            (s.generator == FrameGenerator::MetalFx).then(|| "Quality of the motion MetalFX is guided by.".into()),
            false,
            segmented(
                "quality",
                &s.quality,
                QualityMode::ALL.iter().map(|q| (*q, q.label())).collect(),
                true,
                act_v(cx, |m, v, cx| m.set_settings(|s| s.quality = v, cx)),
            ),
        ));
    }
    let fo2 = fps_opts.clone();
    gen_rows.push(row_tinted(
        "Output frame rate",
        mismatch,
        warn(),
        false,
        dropdown(
            "out-fps",
            fps_opts.iter().find(|o| o.0 == s.target_output_fps).map(|o| o.1.clone()),
            fps_opts.iter().map(|o| o.1.clone()).collect(),
            vec![],
            Some(150.),
            cx,
            move |m, i, cx| {
                let v = fo2[i].0;
                m.set_settings(|s| s.target_output_fps = v, cx)
            },
        ),
    ));
    gen_rows.push(row(
        "Latency",
        Some("Lower waits less for late pictures; it backs off by itself if they keep arriving late.".into()),
        false,
        segmented(
            "latency",
            &s.latency_mode,
            vec![(LatencyMode::Lowest, "Lowest"), (LatencyMode::Balanced, "Balanced"), (LatencyMode::Smoothest, "Smoothest")],
            true,
            act_v(cx, |m, v, cx| m.set_settings(|s| s.latency_mode = v, cx)),
        ),
    ));
    gen_rows.push(toggle_row(
        "repeats",
        "Remove repeated pictures",
        Some("For 30 fps games inside a 60 Hz signal."),
        s.remove_repeats,
        false,
        act_v(cx, |m, v, cx| m.set_settings(|s| s.remove_repeats = v, cx)),
    ));
    gen_rows.push(toggle_row("thermal", "Lower quality when hot", None, s.thermal_adaptation, false, act_v(cx, |m, v, cx| m.set_settings(|s| s.thermal_adaptation = v, cx))));
    gen_rows.push(toggle_row(
        "mark",
        "Mark generated frames",
        Some("Magenta border, for comparing generators."),
        s.mark_generated_frames,
        false,
        act_v(cx, |m, v, cx| m.set_settings(|s| s.mark_generated_frames = v, cx)),
    ));
    gen_rows.push(toggle_row(
        "compare",
        "Split compare",
        Some("Left half: source picture as sent. Right half: with frame generation."),
        s.split_compare,
        true,
        act_v(cx, |m, v, cx| m.set_settings(|s| s.split_compare = v, cx)),
    ));

    let screens = native::screen_names();
    let up_opts: Vec<(UpscalingMode, &str)> =
        if ai_upscaling_available() { vec![(UpscalingMode::Ai, "AI"), (UpscalingMode::Standard, "Standard")] } else { vec![(UpscalingMode::Standard, "Standard")] };
    content.push(section("Display", None, vec![
                row(
                    "Output display",
                    Some("Full screen on another display. For this window, use the ⤢ button on the picture or ⌃⌘F.".into()),
                    true,
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(dropdown(
                            "screen",
                            screens.get(m.selected_screen).cloned(),
                            screens.clone(),
                            vec![],
                            Some(170.),
                            cx,
                            |m, i, _| m.selected_screen = i,
                        ))
                        .child(if m.video.output_screen().is_some() {
                            button("out-close", "Close", Kind::Secondary, true, true, act(cx, |m, _, cx| m.close_output_window(cx)))
                        } else {
                            button("out-full", "Full screen", Kind::Secondary, true, true, act(cx, |m, _, cx| m.open_output_window(cx)))
                        }),
                ),
    ]).into_any_element());
    content.push(section("Updates", None, vec![update_row(m, cx)]).into_any_element());
    let open = m.show_advanced;
    content.push(
        div()
            .id("adv-toggle")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .cursor_pointer()
            .on_click(act(cx, |m, _, _| m.show_advanced = !m.show_advanced))
            .child(div().text_size(px(11.)).text_color(text3()).child(if open { "▾" } else { "▸" }))
            .child(caps("Advanced"))
            .child(small("Every setting, for those who know what they're doing.").text_color(text3()))
            .into_any_element(),
    );
    if open {
        content.push(section("Frame generation", None, gen_rows).into_any_element());
        content.push(section("Display", None, vec![
                row(
                    "Upscaling",
                    Some(
                        if s.upscaling == UpscalingMode::Ai {
                            "Neural Engine super resolution when the screen is bigger than the picture. Adds ~33 ms lag."
                        } else {
                            "Bilinear. Lowest lag."
                        }
                        .into(),
                    ),
                    false,
                    segmented("upscaling", &s.upscaling, up_opts, true, act_v(cx, |m, v, cx| m.set_settings(|s| s.upscaling = v, cx))),
                ),
                toggle_row("vsync", "VSync", Some("Off tears the picture."), s.vsync, false, act_v(cx, |m, v, cx| m.set_settings(|s| s.vsync = v, cx))),
                toggle_row(
                    "jit",
                    "Just-in-time rendering",
                    Some("Up to one refresh less lag."),
                    s.just_in_time_rendering,
                    false,
                    act_v(cx, |m, v, cx| m.set_settings(|s| s.just_in_time_rendering = v, cx)),
                ),
                row("HDR", Some(format!("{}. Processing is SDR (Rec. 709): set the PS5 to HDR Off.", native::display_edr())), true, div()),
        ]).into_any_element());
    }
    page("settings", "Settings", None, 820., content)
}

/// Quality / Balanced / Performance cards. Changing anything under Advanced
/// shows "Custom" until a preset is picked again.
fn picture_section(s: &pixel_engine::settings::EngineSettings, cx: &mut Cx) -> Div {
    let current = Preset::of(s);
    let cards = Preset::ALL.into_iter().map(|p| {
        let on = current == Some(p);
        div()
            .id(SharedString::from(format!("preset-{}", p.title())))
            .flex_1()
            .flex_basis(px(0.))
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(14.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(if on { accent() } else { edge() })
            .bg(if on { with_alpha(accent(), 0.08) } else { surface_hi() })
            .cursor_pointer()
            .hover(|d| d.border_color(if on { accent() } else { line() }))
            .on_click(act(cx, move |m, _, cx| m.set_settings(|s| p.apply(s), cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(if on { accent() } else { text() }).child(p.title()))
                    .when(p == Preset::Balanced, |d| d.child(small("Recommended").text_color(text3()))),
            )
            .child(small(p.blurb()).text_color(text2()))
    });
    section(
        "Picture",
        current.is_none().then(|| small("Custom (changed under Advanced)").text_color(warn()).into_any_element()),
        vec![div().w_full().min_w_0().flex().gap(px(10.)).p(px(12.)).children(cards).into_any_element()],
    )
}

fn update_row(m: &AppModel, cx: &mut Cx) -> AnyElement {
    let current = update::current_version();
    let (note, control): (String, AnyElement) = match &m.update {
        UpdateState::Available(r) => (
            format!("Pixel {} is out (you have {current}).", r.version),
            button("upd-install", format!("Update to {}", r.version), Kind::Primary, true, true, act(cx, |m, _, cx| m.install_update(cx))).into_any_element(),
        ),
        UpdateState::Installing(v) => (format!("Downloading Pixel {v}… Pixel restarts when it's done."), div().into_any_element()),
        UpdateState::Checking => (format!("Version {current}. Checking GitHub…"), div().into_any_element()),
        UpdateState::UpToDate => (format!("Version {current}. You're up to date."), check_button(cx)),
        UpdateState::Failed(e) => (format!("Version {current}. {e}"), check_button(cx)),
        UpdateState::Idle => (
            if update::is_dev_build() {
                format!("Version {current} (development build: no automatic checks).")
            } else {
                format!("Version {current}. Checks github.com/{} for new releases.", update::REPO)
            },
            check_button(cx),
        ),
    };
    row("Pixel", Some(note), true, control)
}

fn check_button(cx: &mut Cx) -> AnyElement {
    button("upd-check", "Check now", Kind::Secondary, true, true, act(cx, |m, _, cx| m.check_for_updates(true, cx))).into_any_element()
}

// ---- Remote Play

pub fn remote_play(m: &mut AppModel, cx: &mut Cx) -> impl IntoElement {
    if m.consoles.is_empty() && !m.is_busy {
        // first visit: look for consoles
        static ONCE: std::sync::Once = std::sync::Once::new();
        let mut first = false;
        ONCE.call_once(|| first = true);
        if first {
            m.discover_consoles(cx);
        }
    }
    let (host, account, pin) = (
        m.forms.rp_host.read(cx).text.clone(),
        m.forms.rp_account.read(cx).text.clone(),
        m.forms.rp_pin.read(cx).text.clone(),
    );
    let mut missing = vec![];
    if !backend_available() {
        missing.push("Remote Play backend (scripts/build-chiaki.sh)");
    }
    if host.trim().is_empty() {
        missing.push("console IP");
    }
    if account.trim().is_empty() {
        missing.push("account ID");
    }
    if pin.chars().filter(char::is_ascii_digit).count() != 8 {
        missing.push("8-digit PIN");
    }
    let s = m.settings.remote_play.clone();
    let n = m.consoles.len();
    let mut found: Vec<AnyElement> = m
        .consoles
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let h = c.host.clone();
            row(
                c.name.clone(),
                Some(format!(
                    "{} · {} · {} · {:.0} ms{}",
                    c.host,
                    c.host_type,
                    if c.is_awake { "ready" } else { "standby" },
                    c.rtt_ms,
                    c.running_app_name.as_ref().map(|a| format!(" · playing {a}")).unwrap_or_default()
                )),
                i == n - 1,
                button(SharedString::from(format!("use-{i}")), "Use", Kind::Secondary, true, true, act(cx, move |m, _, cx| {
                    m.forms.rp_host.update(cx, |t, cx| t.set_text(&h, cx))
                })),
            )
        })
        .collect();
    if found.is_empty() {
        found.push(row("No consoles found yet", None, true, div()));
    }
    let np = m.paired.len();
    let mut paired: Vec<AnyElement> = m
        .paired
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let (c1, c2) = (c.clone(), c.clone());
            row(
                c.nickname.clone(),
                Some(c.last_host.clone()),
                i == np - 1,
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button(SharedString::from(format!("play-{i}")), "Play", Kind::Primary, true, true, act(cx, move |m, _, cx| {
                        m.pane = crate::model::Pane::Dashboard;
                        m.start_remote_play(c1.clone(), cx);
                    })))
                    .child(button(SharedString::from(format!("rm-{i}")), "Remove", Kind::Danger, true, true, act(cx, move |m, _, cx| m.unpair(&c2, cx)))),
            )
        })
        .collect();
    if paired.is_empty() {
        paired.push(row("None yet", None, true, div()));
    }
    let bitrates: Vec<(u32, String)> =
        std::iter::once((0, "Automatic".to_string())).chain([10000u32, 15000, 20000, 25000, 30000, 40000].iter().map(|b| (*b, format!("{} Mbit/s", b / 1000)))).collect();
    let b2 = bitrates.clone();
    let content = vec![
        section(
            "On this network",
            Some(button("search", "Search", Kind::Ghost, true, true, act(cx, |m, _, cx| m.discover_consoles(cx))).into_any_element()),
            found,
        )
        .into_any_element(),
        section(
            "Pair a PS5",
            None,
            vec![
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(16.))
                    .child(m.forms.rp_host.clone())
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().flex_1().flex().flex_col().child(m.forms.rp_account.clone()))
                            .child(button("signin", "Sign in…", Kind::Secondary, false, true, act(cx, |m, _, _| m.open_sign_in(SignInKind::AccountId)))),
                    )
                    .child(m.forms.rp_pin.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(button("pair", "Pair", Kind::Primary, false, missing.is_empty(), act(cx, move |m, _, cx| {
                                m.pair(host.clone(), account.clone(), pin.clone(), cx, |_, _, _| {})
                            })))
                            .child(match &m.pairing_status {
                                Some(s) => note(s.clone(), text2()),
                                None if !missing.is_empty() => note(format!("Needs {}", missing.join(", ")), text3()),
                                None => div(),
                            }),
                    )
                    .into_any_element(),
            ],
        )
        .into_any_element(),
        section("Paired", None, paired).into_any_element(),
        section(
            "Game detection",
            None,
            vec![row(
                if m.psn_linked { "PSN linked" } else { "PSN not linked" },
                Some("A PS5 doesn't say which game is running, so Pixel reads your PSN status (what friends see) while you stream or capture. Enhanced games then get their profile automatically.".into()),
                true,
                if m.psn_linked {
                    button("unlink", "Unlink", Kind::Danger, true, true, act(cx, |m, _, cx| m.unlink_psn(cx)))
                } else {
                    button("link", "Sign in…", Kind::Primary, true, true, act(cx, |m, _, _| m.show_psn_link = true))
                },
            )],
        )
        .into_any_element(),
        section(
            "Stream",
            None,
            vec![
                row(
                    "Resolution",
                    None,
                    false,
                    segmented(
                        "rp-res",
                        &s.resolution,
                        vec![(Resolution::P720, "720p"), (Resolution::P1080, "1080p")],
                        true,
                        act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.resolution = v, cx)),
                    ),
                ),
                row(
                    "Frame rate",
                    Some("30 recommended: Pixel generates 60.".into()),
                    false,
                    segmented("rp-fps", &s.fps, vec![(30u32, "30"), (60, "60")], true, act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.fps = v, cx))),
                ),
                row(
                    "Codec",
                    None,
                    false,
                    segmented(
                        "rp-codec",
                        &s.codec,
                        vec![(VideoCodec::H264, "H.264"), (VideoCodec::Hevc, "HEVC")],
                        true,
                        act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.codec = v, cx)),
                    ),
                ),
                row(
                    "Bitrate",
                    None,
                    false,
                    dropdown(
                        "rp-bitrate",
                        bitrates.iter().find(|b| b.0 == s.bitrate_kbps).map(|b| b.1.clone()),
                        bitrates.iter().map(|b| b.1.clone()).collect(),
                        vec![],
                        Some(140.),
                        cx,
                        move |m, i, cx| {
                            let v = b2[i].0;
                            m.set_settings(|s| s.remote_play.bitrate_kbps = v, cx)
                        },
                    ),
                ),
                toggle_row(
                    "awdl",
                    "Pause AirDrop & Handoff on Wi-Fi",
                    Some("Smoother stream; restored when Pixel quits."),
                    m.auto_optimize_wifi,
                    false,
                    act_v(cx, |m, v, cx| m.set_auto_optimize_wifi(v, cx)),
                ),
                toggle_row("audio", "Play audio", None, s.play_audio, false, act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.play_audio = v, cx))),
                toggle_row(
                    "pad",
                    "Forward game controller",
                    Some("DualSense, Xbox, MFi."),
                    s.forward_gamepad,
                    false,
                    act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.forward_gamepad = v, cx)),
                ),
                toggle_row(
                    "capctl",
                    "Controls with a capture card",
                    Some("When you play from a capture card, Pixel also links to your paired PS5 over Remote Play for controls only: keyboard & mouse, the on-screen controller and haptics. Picture and sound stay on the capture card."),
                    s.capture_controls,
                    false,
                    act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.capture_controls = v, cx)),
                ),
                toggle_row(
                    "haptics",
                    "Haptics & adaptive triggers",
                    Some("Plays the console's vibration and trigger effects on your controller. DualSense over USB gets full HD haptics; Bluetooth and other controllers get rumble. Applies from the next session."),
                    s.controller_feedback,
                    true,
                    act_v(cx, |m, v, cx| m.set_settings(|s| s.remote_play.controller_feedback = v, cx)),
                ),
            ],
        )
        .into_any_element(),
    ];
    page(
        "remote-play",
        "Remote Play",
        Some(if backend_available() {
            format!("Sony's own Link Device pairing, via {}.", backend_version())
        } else {
            "Backend not built. Run scripts/build-chiaki.sh.".into()
        }),
        820.,
        content,
    )
}

// ---- Keyboard

pub fn keyboard(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let live = m.is_running && m.metrics.controls_linked;
    let kb = m.keyboard.clone();
    let (enabled, modified, preset_name, sens) = {
        let k = kb.borrow();
        (k.mapping.enabled, k.is_modified(), k.preset.name, k.mouse_sensitivity)
    };
    let kb1 = kb.clone();
    let kb2 = kb.clone();
    let kb3 = kb.clone();
    let kb4 = kb.clone();
    let groups: [(&str, &[PadTarget]); 6] = [
        ("Face buttons", &[PadTarget::Cross, PadTarget::Circle, PadTarget::Square, PadTarget::Triangle]),
        ("Shoulders & triggers", &[PadTarget::L1, PadTarget::R1, PadTarget::L2, PadTarget::R2]),
        ("Left stick", &[PadTarget::LeftUp, PadTarget::LeftDown, PadTarget::LeftLeft, PadTarget::LeftRight, PadTarget::L3]),
        ("Right stick", &[PadTarget::MouseLook, PadTarget::RightUp, PadTarget::RightDown, PadTarget::RightLeft, PadTarget::RightRight, PadTarget::R3]),
        ("D-pad", &[PadTarget::DpadUp, PadTarget::DpadDown, PadTarget::DpadLeft, PadTarget::DpadRight]),
        ("System", &[PadTarget::Options, PadTarget::Create, PadTarget::Touchpad, PadTarget::Ps]),
    ];
    let group = |g: (&str, &[PadTarget]), cx: &Cx| {
        let k = kb.borrow();
        let n = g.1.len();
        section(
            g.0,
            None,
            g.1.iter()
                .enumerate()
                .map(|(i, t)| {
                    let key = k.mapping.bindings.get(t).cloned();
                    let waiting = k.capturing == Some(*t);
                    let down = key.as_ref().is_some_and(|x| k.held.contains(x));
                    let t = *t;
                    let (kb_a, kb_b) = (kb.clone(), kb.clone());
                    let name = if waiting {
                        "Press a key…".to_string()
                    } else {
                        key.as_ref().map(|x| format!("{}{}", if x.kind != KeyKind::Key { "🖱 " } else { "" }, crate::keyinput::display_name(x))).unwrap_or("—".into())
                    };
                    row(
                        t.title(),
                        k.preset.actions.get(&t).map(|s| s.to_string()),
                        i == n - 1,
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(SharedString::from(format!("cap-{t:?}")))
                                    .min_w(px(96.))
                                    .px(px(10.))
                                    .py(px(5.))
                                    .rounded(px(6.))
                                    .flex()
                                    .justify_center()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if waiting || down { on_accent() } else if key.is_none() { text3() } else { text() })
                                    .bg(if waiting || down { accent() } else { surface_hi() })
                                    .border_1()
                                    .border_color(line())
                                    .cursor_pointer()
                                    .child(name)
                                    .on_click(act(cx, move |_, _, _| {
                                        let mut k = kb_a.borrow_mut();
                                        k.capturing = if waiting { None } else { Some(t) };
                                    })),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("x-{t:?}")))
                                    .size(px(18.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(9.))
                                    .text_color(text3())
                                    .when(key.is_none(), |d| d.opacity(0.))
                                    .when(key.is_some(), |d| {
                                        d.cursor_pointer().child("✕").on_click(act(cx, move |_, _, _| {
                                            let mut k = kb_b.borrow_mut();
                                            k.mapping.bindings.remove(&t);
                                            k.changed();
                                        }))
                                    }),
                            ),
                    )
                })
                .collect(),
        )
    };
    let sens_opts: Vec<f64> = (1..=32).map(|i| i as f64 * 0.25).collect();
    let content = vec![
        section(
            "Keyboard & mouse",
            None,
            vec![
                row(
                    "Preset",
                    Some(if modified { "Your changes are saved with this preset." } else { "More game presets are coming." }.into()),
                    false,
                    label(format!("{preset_name}{}", if modified { " (your changes)" } else { "" })).text_color(text2()),
                ),
                toggle_row(
                    "kb-on",
                    "Use keyboard & mouse as controller",
                    Some(if live {
                        if enabled { "Active. Clicks count on the video only; ⌘ shortcuts still work." } else { "Off." }
                    } else {
                        "Takes effect while Remote Play is running."
                    }),
                    enabled,
                    false,
                    act_v(cx, move |_, v, _| {
                        let mut k = kb1.borrow_mut();
                        k.mapping.enabled = v;
                        k.changed();
                    }),
                ),
                row(
                    "Mouse look sensitivity",
                    Some("How little mouse movement it takes to turn the camera at full speed. The top turn speed is set by the game's own camera sensitivity.".into()),
                    false,
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(button("sens-minus", "−", Kind::Secondary, true, sens > 0.25, act(cx, move |_, _, _| {
                            let mut k = kb2.borrow_mut();
                            let v = (k.mouse_sensitivity - 0.25).max(0.25);
                            k.set_sensitivity(v);
                        })))
                        .child(dropdown(
                            "sens",
                            Some(format!("{sens:.2}×")),
                            sens_opts.iter().map(|v| format!("{v:.2}×")).collect(),
                            vec![],
                            Some(90.),
                            cx,
                            {
                                let kb = kb3.clone();
                                move |_, i, _| kb.borrow_mut().set_sensitivity(sens_opts[i])
                            },
                        ))
                        .child(button("sens-plus", "+", Kind::Secondary, true, sens < 8.0, act(cx, move |_, _, _| {
                            let mut k = kb4.borrow_mut();
                            let v = (k.mouse_sensitivity + 0.25).min(8.0);
                            k.set_sensitivity(v);
                        }))),
                ),
                row(
                    "Assign",
                    Some("Click a key box, then press a key or click a mouse button. Esc cancels. Changes are kept for this preset.".into()),
                    true,
                    button("kb-reset", "Reset to preset", Kind::Secondary, true, modified, {
                        let kb = kb.clone();
                        act(cx, move |_, _, _| kb.borrow_mut().reset_to_defaults())
                    }),
                ),
            ],
        )
        .into_any_element(),
        div()
            .flex()
            .gap(px(20.))
            .when(!enabled, |d| d.opacity(0.5))
            .child(div().flex_1().flex_basis(px(0.)).min_w_0().flex().flex_col().gap(px(24.)).children(groups[..3].iter().map(|g| group(*g, cx))))
            .child(div().flex_1().flex_basis(px(0.)).min_w_0().flex().flex_col().gap(px(24.)).children(groups[3..].iter().map(|g| group(*g, cx))))
            .into_any_element(),
    ];
    page(
        "keyboard",
        "Keyboard",
        Some("Play with keyboard and mouse: each key or click presses a controller button during Remote Play. Works alongside a real controller.".into()),
        980.,
        content,
    )
}

// ---- Benchmark

pub fn benchmark(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let target = PerformanceTarget::default();
    let running = matches!(m.perf, PerfPhase::Running(_));
    let done = matches!(m.perf, PerfPhase::Done(_));
    let ai = m.settings.upscaling == UpscalingMode::Ai && ai_upscaling_available();
    let intro = card()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(body(format!(
            "The test runs Pixel's full pipeline exactly as it streams, for about 35 seconds: 1080p 30 fps video in, a generated picture between every pair, and every output picture upscaled to {}×{} with {}. It tries each quality mode{}, then keeps streaming for 20 s to catch slowdowns as the Mac heats up. It counts every picture that would miss its refresh. Your fans may spin up.",
            target.output_width,
            target.output_height,
            if ai { "AI Super Resolution" } else { "bilinear scaling" },
            if apple_ai_available() { " and Apple AI frame generation" } else { "" }
        )))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(if running {
                    button("cancel", "✕  Cancel", Kind::Secondary, false, true, act(cx, |m, _, _| m.cancel_perf_test()))
                } else {
                    button("run", if done { "◔  Run Again" } else { "◔  Run Test" }, Kind::Primary, false, !m.is_running && !m.is_busy, act(cx, |m, _, cx| m.start_perf_test(cx)))
                })
                .when(m.is_running && !running, |d| d.child(small("Stop the stream first, so it does not share the GPU with the test."))),
        );
    let mut content: Vec<AnyElement> = vec![intro.into_any_element()];
    match &m.perf {
        PerfPhase::Idle => {}
        PerfPhase::Running(p) => {
            content.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(body(p.phase.clone()))
                    .child(div().w_full().h(px(6.)).rounded_full().bg(surface_hi()).child(div().h_full().w(relative(p.fraction as f32)).rounded_full().bg(accent())))
                    .child(small(if p.current_pair_ms > 0.0 {
                        format!("{:.0} % · busiest stage at {:.0} % of its deadline", p.fraction * 100.0, p.current_pair_ms / target.pair_budget_ms() * 100.0)
                    } else {
                        format!("{:.0} %", p.fraction * 100.0)
                    }))
                    .into_any_element(),
            );
        }
        PerfPhase::Failed(e) => content.push(note(format!("⚠ The test could not run: {e}"), danger()).into_any_element()),
        PerfPhase::Done(r) => content.push(result(m, r, cx).into_any_element()),
    }
    page("bench", "Benchmark", Some("Can this Mac boost to 60 fps and upscale to 4K?".into()), 820., content)
}

fn tile(t: &str, v: String, s: String) -> impl IntoElement {
    card().p(px(14.)).w_auto().flex_1().min_w(px(150.)).child(stat(t, v, Some(s), text(), false))
}

fn result(m: &AppModel, r: &pixel_engine::perf::Report, cx: &mut Cx) -> impl IntoElement {
    let v = &r.verdict;
    let target = r.target;
    let color = if v.possible { accent() } else { danger() };
    let mut out = div().flex().flex_col().gap(px(16.));
    out = out.child(
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .p(px(18.))
            .rounded(px(RADIUS))
            .bg(with_alpha(color, 0.08))
            .border_1()
            .border_color(with_alpha(color, 0.25))
            .child(div().text_size(px(48.)).text_color(color).child(if v.possible { "✓" } else { "✕" }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().text_size(px(40.)).font_weight(FontWeight::BOLD).text_color(color).child(if v.possible { "Yes" } else { "No" }))
                    .child(label(if v.possible {
                        format!(
                            "This Mac can boost to {} fps and upscale to 4K{}.",
                            target.output_fps as i64,
                            v.recommended_quality
                                .as_ref()
                                .map(|q| if q == APPLE_AI_LABEL { " with Apple AI frame generation".to_string() } else { format!(" in {q} mode") })
                                .unwrap_or_default()
                        )
                    } else {
                        format!("This Mac cannot reliably boost to {} fps while upscaling to 4K.", target.output_fps as i64)
                    }))
                    .child(small(format!("Upscaling: {}", r.upscaler))),
            ),
    );
    for reason in &v.reasons {
        out = out.child(body(format!("ⓘ  {reason}")));
    }
    if let Some(s) = &r.standard_upscaling {
        let fits = r.standard_upscaling_fits();
        out = out.child(note(
            if fits {
                format!("✓ With standard (bilinear) 4K upscaling instead of AI it fits: {} mode, busiest stage at {:.0} % of its deadline.", s.quality, s.pair_ms_p95 / target.pair_budget_ms() * 100.0)
            } else {
                format!("✕ Standard (bilinear) 4K upscaling does not fit either ({} mode, busiest stage at {:.0} % of its deadline).", s.quality, s.pair_ms_p95 / target.pair_budget_ms() * 100.0)
            },
            if fits { accent() } else { text2() },
        ));
        if let (true, Some(q)) = (fits, QualityMode::ALL.iter().find(|q| q.label() == s.quality).copied()) {
            out = out.child(button("use-std", format!("Use standard upscaling in {} mode", q.label()), Kind::Secondary, false, true, act(cx, move |m, _, cx| {
                m.set_settings(
                    |s| {
                        s.upscaling = UpscalingMode::Standard;
                        s.quality = q;
                        s.generator = FrameGenerator::OpticalFlow;
                    },
                    cx,
                )
            })));
        }
    }
    if !r.has_4k_display() {
        out = out.child(note(
            format!(
                "▭ No 4K display is connected{}. Connect one to see 4K output.",
                r.largest_display.map(|(w, h)| format!(" (largest: {w}×{h})")).unwrap_or_default()
            ),
            warn(),
        ));
    }
    let best = r.sweep.iter().find(|m| Some(&m.quality) == v.recommended_quality.as_ref().or(r.sustained.as_ref().map(|s| &s.quality)));
    out = out.child(
        div()
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .child(tile("Busiest stage", format!("{:.0} %", v.budget_share.min(9.99) * 100.0), "of its deadline (worst case)".into()))
            .when_some(best, |d, b| {
                d.child(tile("Generation", fmt_ms(b.generation_ms_p95, 1), format!("of {:.1} ms per source frame", target.pair_budget_ms())))
                    .child(tile("4K upscale", fmt_ms(b.present_ms_p95, 1), format!("of {:.1} ms deadline", target.upscale_budget_ms())))
            })
            .when_some(r.sustained.as_ref(), |d, s| {
                d.child(tile("Missed frames", format!("{:.1} %", s.missed_fraction * 100.0), format!("over {} s ({})", s.seconds as i64, s.quality))).child(tile(
                    "Heat slowdown",
                    if s.slowdown() > 1.005 { format!("+{:.0} %", (s.slowdown() - 1.0) * 100.0) } else { "none".into() },
                    format!("thermal {}", r.peak_thermal),
                ))
            })
            .child(tile("GPU", r.gpu_name.replace("Apple ", ""), format!("{:.0} s test", r.seconds))),
    );
    let mut rows: Vec<AnyElement> = vec![div()
        .flex()
        .px(px(16.))
        .py(px(10.))
        .border_b_1()
        .border_color(line())
        .children(["Mode", "Generation p95", "4K upscale p95", "Missed", "Fits"].iter().map(|h| div().flex_1().child(caps(h))))
        .into_any_element()];
    let n = r.sweep.len();
    for (i, q) in r.sweep.iter().enumerate() {
        let fits = q.fits(&target, v.slowdown);
        rows.push(
            div()
                .flex()
                .items_center()
                .px(px(16.))
                .py(px(9.))
                .when(i + 1 < n, |d| d.border_b_1().border_color(line()))
                .text_size(px(13.))
                .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(q.quality.clone()))
                .child(div().flex_1().font_family(MONO).child(format!("{} / {:.1}", fmt_ms(q.generation_ms_p95, 1), target.pair_budget_ms())))
                .child(div().flex_1().font_family(MONO).child(format!("{} / {:.1}", fmt_ms(q.present_ms_p95, 1), target.upscale_budget_ms())))
                .child(div().flex_1().font_family(MONO).child(format!("{:.1} %", q.missed_fraction * 100.0)))
                .child(div().flex_1().text_color(if fits { accent() } else { danger() }).child(if fits { "✓" } else { "✕" }))
                .into_any_element(),
        );
    }
    out = out.child(section("Frame generation modes", None, rows));
    if v.recommended_quality.as_deref() == Some(APPLE_AI_LABEL) && m.settings.generator != FrameGenerator::AppleAi {
        out = out.child(button("use-ai", "Use Apple AI frame generation", Kind::Primary, false, true, act(cx, |m, _, cx| m.set_settings(|s| s.generator = FrameGenerator::AppleAi, cx))));
    } else if let Some(q) = v.recommended_quality.as_ref().and_then(|q| QualityMode::ALL.iter().find(|x| x.label() == q).copied()) {
        if m.settings.quality != q || m.settings.generator != FrameGenerator::OpticalFlow {
            out = out.child(button("use-q", format!("Use {} Mode", q.label()), Kind::Primary, false, true, act(cx, move |m, _, cx| {
                m.set_settings(
                    |s| {
                        s.quality = q;
                        s.generator = FrameGenerator::OpticalFlow;
                    },
                    cx,
                )
            })));
        }
    }
    if r.upscale_is_ai && m.settings.upscaling != UpscalingMode::Ai {
        out = out.child(button("use-sr", "Turn on AI Super Resolution", Kind::Secondary, false, true, act(cx, |m, _, cx| m.set_settings(|s| s.upscaling = UpscalingMode::Ai, cx))));
    }
    out.child(small(format!(
        "A Yes means both stages stay under {} % of their deadline at the 95th percentile (the same limit the engine uses while streaming) and at most {} % of frames miss. Generation and upscaling run at the same time, paced like a real stream.",
        (target.max_budget_share * 100.0) as i64,
        (target.max_missed_fraction * 100.0) as i64
    )))
}

// ---- Diagnostics

pub fn diagnostics(m: &AppModel, cx: &mut Cx) -> impl IntoElement {
    let met = &m.metrics;
    let group = |t: &str, rows: Vec<(&str, String)>| {
        let n = rows.len();
        section(t, None, rows.into_iter().enumerate().map(|(i, (k, v))| key_value(k.to_string(), v, i == n - 1)).collect()).into_any_element()
    };
    let mut content = vec![
        group(
            "Pipeline",
            vec![
                ("Source", met.source_kind.map(|k| k.label().to_string()).unwrap_or("—".into())),
                ("State", met.provider_state.label()),
                ("Format", met.format.map(|f| f.to_string()).unwrap_or("—".into())),
                ("Transport / source / output fps", format!("{} / {} / {}", fmt_fps(met.transport_fps), fmt_fps(met.content_fps), fmt_fps(met.output_fps))),
                ("Shown real / generated", format!("{} / {}", met.real_presented, met.generated_presented)),
                (
                    "Generator",
                    format!("{}{}", generator_label(met), if met.generator == FrameGenerator::MetalFx { format!(" · {} made", met.metalfx_generated) } else { String::new() }),
                ),
                (
                    "Upscaling",
                    if met.upscaler.is_empty() {
                        "—".into()
                    } else {
                        format!("{}{}", met.upscaler, if met.upscale_ms > 0.0 { format!(" · {:.1} ms", met.upscale_ms) } else { String::new() })
                    },
                ),
            ],
        ),
        group(
            "Latency",
            vec![
                ("Capture / network / decode", fmt_ms(met.transport_ms, 1)),
                ("Arrival → motion ready", fmt_ms(met.processing_ms, 1)),
                ("Motion GPU", fmt_ms(met.motion_gpu_ms, 2)),
                ("Synthesis GPU", fmt_ms(met.synth_gpu_ms, 2)),
                ("Content → display", fmt_ms(met.latency_ms, 1)),
            ],
        ),
        group(
            "Drops",
            vec![
                ("Repeats removed (HUD-only)", format!("{} ({})", met.repeats_removed, met.hud_only_repeats)),
                ("Dropped by source", met.source.frames_dropped_by_source.to_string()),
                ("Dropped by engine", met.engine_drops.to_string()),
                ("Late", met.late_frames.to_string()),
                ("Scene cuts / gaps", met.discontinuities.to_string()),
            ],
        ),
    ];
    if met.source_kind == Some(SourceKind::RemotePlay) {
        let s = &met.source;
        content.push(group(
            "Network",
            vec![
                ("Round trip", s.network_rtt_ms.map(|v| format!("{v:.1} ms")).unwrap_or("—".into())),
                ("Packet loss", s.packet_loss_percent.map(|v| format!("{v:.2} %")).unwrap_or("—".into())),
                ("Jitter (p95–p5)", s.jitter_ms.map(|v| format!("{v:.1} ms")).unwrap_or("—".into())),
                ("Bitrate", s.bitrate_mbps.map(|v| format!("{v:.1} Mbit/s")).unwrap_or("—".into())),
                ("Decode", s.decode_latency_ms.map(|v| format!("{v:.2} ms")).unwrap_or("—".into())),
                ("Codec", s.codec.clone().unwrap_or("—".into())),
            ],
        ));
    }
    let f = &met.feedback;
    let intensity = |v: u8| match v {
        0 => "off",
        2 => "medium",
        3 => "weak",
        _ => "strong",
    };
    content.push(
        section(
            "Controller feedback",
            None,
            vec![
                key_value("DualSense mode (console sends triggers & haptics)", if f.dualsense_mode { "on" } else { "off" }, false),
                key_value("DualSense connected to this Mac", f.dualsenses.to_string(), false),
                key_value("Rumble events / trigger effects / haptic packets", format!("{} / {} / {}", f.rumble_events, f.trigger_events, f.haptics_packets), false),
                key_value("Last trigger effect", if f.last_triggers.is_empty() { "—".into() } else { f.last_triggers.clone() }, false),
                key_value("Console intensity (haptics / triggers)", format!("{} / {}", intensity(f.haptic_intensity), intensity(f.trigger_intensity)), false),
                key_value(
                    "Haptics route",
                    if f.hd_route {
                        "USB audio (HD haptics)".to_string()
                    } else if f.motor_controllers > 0 {
                        format!("Rumble motors ({} controller)", f.motor_controllers)
                    } else {
                        "—".into()
                    },
                    false,
                ),
                row(
                    "Test on this Mac",
                    Some("Short rumble, then trigger resistance (L2) and vibration (R2) for 4 s. No console involved.".into()),
                    true,
                    button("test-vib", "Test vibration", Kind::Secondary, true, true, |_, _, _| ControllerFeedback::test()),
                ),
            ],
        )
        .into_any_element(),
    );
    content.push(group(
        "System",
        vec![
            ("Memory", format!("{:.0} MB", met.memory_mb)),
            ("GPU load", met.gpu_utilization.map(|u| format!("{} %", u as i64)).unwrap_or("n/a".into())),
            ("Thermal", met.thermal.clone()),
            ("Effective quality", met.quality.label().into()),
        ],
    ));
    let errs: Vec<String> = met.errors.iter().chain(&met.source.errors).cloned().collect();
    let mut err_rows: Vec<AnyElement> =
        errs.iter().rev().map(|e| div().px(px(16.)).py(px(8.)).text_size(px(11.5)).font_family(MONO).text_color(text2()).child(e.clone()).into_any_element()).collect();
    if err_rows.is_empty() {
        err_rows.push(row("None", None, true, div()));
    }
    content.push(section("Errors", None, err_rows).into_any_element());
    let _ = cx;
    page("diag", "Diagnostics", None, 820., content)
}
