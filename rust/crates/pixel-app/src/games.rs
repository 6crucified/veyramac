// SPDX-License-Identifier: GPL-3.0-only
//! Games tab: the linked account's own games (PSN), Enhanced titles first,
//! and every game's own page themed from its art.

use gpui::prelude::FluentBuilder;
use gpui::*;
use pixel_engine::games::{self, DetectedGame, GameProfile};
use pixel_engine::perf::metalfx_available;
use pixel_engine::settings::FrameGenerator;
use pixel_input::catalog::{CATALOG, GameEntry, normalize_name};
use pixel_input::psn::{OwnedGame, Platform};

use crate::model::{AppModel, GamePageData};
use crate::palette::ArtPalette;
use crate::theme::*;
use crate::views::{Cx, act, act_v};
use crate::images;

pub fn profile_of(g: &OwnedGame) -> Option<&'static GameProfile> {
    games::profile_by_title(Some(&g.title_id), Some(&g.name))
}

/// The Store entry for a game (Enhanced games are pinned), or one made from PSN data.
pub fn entry_of(g: &OwnedGame) -> GameEntry {
    if let Some(e) = profile_of(g).and_then(|p| CATALOG.entry_name(p.full_name)) {
        return e;
    }
    CATALOG.entry_title(&g.title_id).unwrap_or(GameEntry {
        id: g.title_id.clone(),
        name: g.name.clone(),
        title_id: Some(g.title_id.clone()),
        logo_url: None,
        cover_url: g.image_url.clone(),
        banner_url: None,
        kind: None,
    })
}

pub fn view(m: &mut AppModel, window: &mut Window, cx: &mut Cx) -> AnyElement {
    if let Some(g) = m.open_game.clone() {
        return page(m, &g, window, cx).into_any_element();
    }
    if m.psn_linked && !m.library_loaded {
        m.refresh_library(cx);
    }
    let q = normalize_name(&m.forms.games_search.read(cx).text).trim().to_string();
    let results: Vec<OwnedGame> = m
        .library
        .iter()
        .filter(|g| {
            (q.is_empty() || normalize_name(&g.name).contains(&q))
                && (!m.filter_enhanced || profile_of(g).is_some())
                && (!m.filter_installed || m.installed(&entry_of(g)).is_some())
        })
        .cloned()
        .collect();
    let owned_enhanced: Vec<&'static GameProfile> = games::ALL.iter().filter(|p| m.owned(p).is_some()).collect();
    let header = div()
        .flex()
        .items_end()
        .gap(px(14.))
        .child(
            div().flex().flex_col().gap(px(6.)).child(title(26., "Games")).child(small(if !m.psn_linked {
                "Your PlayStation games".to_string()
            } else if m.library_loaded {
                format!("{} games in your PlayStation library", m.library.len())
            } else {
                "Loading your PlayStation library…".into()
            })),
        )
        .child(div().flex_1())
        .when(m.psn_linked, |d| {
            d.child(button(
                "g-reload",
                "↻",
                Kind::Ghost,
                true,
                true,
                act(cx, |m, _, cx| {
                    m.refresh_library(cx);
                    m.refresh_installed(cx);
                }),
            ))
            .child(div().w(px(240.)).child(m.forms.games_search.clone()))
        });
    let mut content: Vec<AnyElement> = vec![header.into_any_element()];
    if !m.psn_linked {
        content.push(
            card()
                .flex()
                .items_center()
                .gap(px(16.))
                .child(div().text_size(px(26.)).text_color(text2()).child("☺"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .flex_1()
                        .child(label("Link your PlayStation account"))
                        .child(small("Pixel lists the games you own and have played, and shows which ones have an Enhanced profile.")),
                )
                .child(button("g-link", "Link PSN", Kind::Primary, true, true, act(cx, |m, _, _| m.show_psn_link = true)))
                .into_any_element(),
        );
    } else {
        if q.is_empty() && !owned_enhanced.is_empty() {
            content.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(caps("Enhanced"))
                            .child(small("Tuned profiles, applied automatically when Pixel sees the game")),
                    )
                    .child(div().flex().gap(px(14.)).children(owned_enhanced.iter().map(|p| enhanced_card(m, p, cx))))
                    .into_any_element(),
            );
        }
        let status: Option<AnyElement> = if let Some(err) = &m.library_error {
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(note(format!("Couldn't read your games from PSN: {err}"), warn()))
                    .child(button("g-retry", "Retry", Kind::Secondary, true, true, act(cx, |m, _, cx| m.refresh_library(cx))))
                    .into_any_element(),
            )
        } else if !m.library_loaded {
            Some(div().flex().justify_center().py(px(18.)).child(small("◌ Loading your games from PSN…")).into_any_element())
        } else if results.is_empty() {
            Some(
                small(if m.filter_installed && m.cloud_error.is_some() {
                    format!("Couldn't read your PS5 from PSN: {}", m.cloud_error.clone().unwrap_or_default())
                } else if m.filter_enhanced && m.filter_installed {
                    "None of your installed games has an Enhanced profile.".into()
                } else if m.filter_enhanced {
                    "None of your games has an Enhanced profile yet.".into()
                } else if m.filter_installed {
                    "None of your games is installed on your PS5.".into()
                } else if q.is_empty() {
                    "No games on this account yet.".into()
                } else {
                    "No game matches.".into()
                })
                .into_any_element(),
            )
        } else {
            None
        };
        let cards: Vec<AnyElement> = results.iter().map(|g| owned_card(m, g, cx).into_any_element()).collect();
        content.push(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(caps(if q.is_empty() { "Your games" } else { "Results" }))
                        .child(caps(&results.len().to_string()))
                        .child(div().flex_1())
                        .child(filter_chip("f-enh", "Enhanced", "✦", m.filter_enhanced, act_v(cx, |m, v, _| m.filter_enhanced = v)))
                        .child(filter_chip("f-inst", "Installed", "✓", m.filter_installed, act_v(cx, |m, v, _| m.filter_installed = v))),
                )
                .child(div().flex().flex_wrap().gap(px(14.)).children(cards))
                .children(status)
                .into_any_element(),
        );
    }
    div()
        .id("games")
        .size_full()
        .overflow_y_scroll()
        .child(div().flex().flex_col().gap(px(26.)).px(px(32.)).py(px(26.)).children(content))
        .into_any_element()
}

fn play_on_ps5(m: &AppModel, e: &GameEntry, cx: &Cx) -> Stateful<Div> {
    let starting = m.launching_game.as_deref() == Some(e.name.as_str());
    let e2 = e.clone();
    button(
        SharedString::from(format!("play-{}", e.id)),
        if starting { "◌  Starting…" } else { "▶  Play on PS5" },
        Kind::Primary,
        true,
        m.launching_game.is_none(),
        act(cx, move |m, _, cx| m.launch_on_ps5(e2.clone(), cx)),
    )
}

fn enhanced_card(m: &AppModel, p: &'static GameProfile, cx: &Cx) -> impl IntoElement {
    let entry = CATALOG.entry_name(p.full_name);
    let art = entry.as_ref().and_then(|e| e.banner_url.clone().or(e.cover_url.clone()));
    div()
        .id(SharedString::from(format!("enh-{}", p.key)))
        .flex_1()
        .flex()
        .flex_col()
        .bg(surface_bg())
        .rounded(px(RADIUS))
        .border_1()
        .border_color(line())
        .overflow_hidden()
        .hover(|s| s.border_color(accent_a(0.5)))
        .cursor_pointer()
        .child(
            div()
                .relative()
                .h(px(150.))
                .w_full()
                .overflow_hidden()
                .child(images::art(art.as_deref(), false))
                .child(div().absolute().inset_0().bg(linear_gradient(180., linear_color_stop(black_a(0.), 0.), linear_color_stop(black_a(0.85), 1.))))
                .child(div().absolute().left(px(14.)).bottom(px(14.)).w(px(170.)).h(px(52.)).child(match entry.as_ref().and_then(|e| e.logo_url.clone()) {
                    Some(l) => images::art(Some(&l), true),
                    None => title(17., p.full_name).into_any_element(),
                }))
                .child(div().absolute().top(px(10.)).right(px(10.)).child(enhanced_tag())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(14.))
                .child(label(p.full_name))
                .child(small(p.summary).line_clamp(3))
                .when_some(entry.clone().filter(|e| m.installed(e).is_some()), |d, e| d.child(div().pt(px(4.)).child(play_on_ps5(m, &e, cx)))),
        )
        .on_click(act(cx, move |m, _, cx| {
            if let Some(g) = m.owned(p) {
                m.load_game_page(&g, cx);
                m.open_game = Some(g);
            }
        }))
}

fn owned_card(m: &AppModel, g: &OwnedGame, cx: &Cx) -> impl IntoElement {
    let entry = entry_of(g);
    let profile = profile_of(g);
    let installed = m.installed(&entry).is_some();
    let g2 = g.clone();
    div()
        .w(px(150.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .id(SharedString::from(format!("game-{}", g.title_id)))
                .relative()
                .size(px(150.))
                .rounded(px(10.))
                .overflow_hidden()
                .border_1()
                .border_color(line())
                .hover(|s| s.border_color(accent_a(0.5)))
                .cursor_pointer()
                .child(images::art(g.image_url.as_deref().or(entry.cover_url.as_deref()), false))
                .when(profile.is_some(), |d| d.child(div().absolute().top(px(8.)).right(px(8.)).child(enhanced_tag())))
                .child(
                    div()
                        .absolute()
                        .top(px(8.))
                        .left(px(8.))
                        .flex()
                        .gap(px(5.))
                        .when(installed, |d| d.child(div().text_size(px(13.)).text_color(text()).child("✓")))
                        .when(g.platform == Platform::Ps4, |d| d.child(dark_badge("PS4"))),
                )
                .on_click(act(cx, move |m, _, cx| {
                    m.load_game_page(&g2, cx);
                    m.open_game = Some(g2.clone());
                })),
        )
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text2())
                .line_clamp(2)
                .child(profile.map(|p| p.full_name.to_string()).unwrap_or(g.name.clone())),
        )
}

// ---- game page

fn year_of(t: f64) -> i64 {
    1970 + (t / 31_556_952.0).floor() as i64
}

fn date_of(t: f64) -> String {
    let days = (t / 86400.0).floor() as i64;
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {d}, {y}", M[(mo - 1) as usize])
}

fn relative(t: f64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let s = now - t;
    let (n, unit) = if s < 3600.0 {
        ((s / 60.0).max(1.0), "minute")
    } else if s < 86400.0 {
        (s / 3600.0, "hour")
    } else if s < 86400.0 * 30.0 {
        (s / 86400.0, "day")
    } else if s < 86400.0 * 365.0 {
        (s / 86400.0 / 30.0, "month")
    } else {
        (s / 86400.0 / 365.0, "year")
    };
    let n = n.floor() as i64;
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn hours(t: f64) -> String {
    let (h, mn) = ((t as i64) / 3600, (t as i64) % 3600 / 60);
    if h > 0 { format!("{h} h {mn} min") } else { format!("{mn} min") }
}

fn trophy_color(k: &str) -> Rgba {
    match k {
        "platinum" => rgb(0xc7d9f2),
        "gold" => rgb(0xf2c44d),
        "silver" => rgb(0xbfc4cc),
        _ => rgb(0xcc8554),
    }
}

fn generator_name(g: FrameGenerator) -> &'static str {
    match g {
        FrameGenerator::OpticalFlow => "Pixel optical flow",
        FrameGenerator::AppleAi => "Apple AI",
        FrameGenerator::MetalFx if metalfx_available() => "MetalFX",
        FrameGenerator::MetalFx => "Optical flow",
    }
}

fn page_section(t: &str, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(div().px(px(4.)).child(caps(t)))
        .child(div().flex().flex_col().bg(black_a(0.22)).rounded(px(RADIUS)).children(rows))
}

fn value(s: impl Into<SharedString>) -> Div {
    div().text_size(px(13.)).text_color(text2()).child(s.into())
}

fn page(m: &mut AppModel, g: &OwnedGame, _window: &mut Window, cx: &mut Cx) -> impl IntoElement {
    m.load_game_page(g, cx);
    let entry = entry_of(g);
    let profile = profile_of(g);
    let data: GamePageData = m.game_pages.get(&g.title_id).cloned().unwrap_or_default();
    let d = data.details.clone();
    let hero_art = d.as_ref().and_then(|d| d.hero_url()).or(entry.banner_url.clone()).or(entry.cover_url.clone()).or(g.image_url.clone());
    let palette = m.page_palette(&g.title_id, hero_art.as_deref());
    let installed = m.installed(&entry);
    let now = m.now_playing.as_ref();
    let is_now = now.and_then(|n| n.entry.as_ref()).and_then(|e| e.title_id.clone()) == entry.title_id
        || (profile.is_some() && now.and_then(|n| n.profile).map(|p| p.key) == profile.map(|p| p.key));
    let name = profile.map(|p| p.full_name.to_string()).or(d.as_ref().and_then(|d| d.name.clone())).unwrap_or(g.name.clone());
    let meta: Vec<String> = [
        d.as_ref().and_then(|d| d.publisher.clone()),
        d.as_ref().and_then(|d| d.release_date).map(|t| year_of(t).to_string()),
        d.as_ref().filter(|d| !d.genres.is_empty()).map(|d| d.genres.iter().take(3).cloned().collect::<Vec<_>>().join(", ")),
        d.as_ref().and_then(|d| d.rating.clone()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let set_now = {
        let e2 = entry.clone();
        act(cx, move |m, _, cx| {
            let g = match profile {
                Some(p) => DetectedGame::manual_profile(p),
                None => DetectedGame::manual_entry(e2.clone()),
            };
            m.set_manual_game(Some(g), cx);
        })
    };
    let hero = div()
        .relative()
        .w_full()
        .h(px(560.))
        .child(div().absolute().inset_0().overflow_hidden().child(images::art(hero_art.as_deref(), false)))
        .child(div().absolute().inset_0().bg(linear_gradient(90., linear_color_stop(black_a(0.65), 0.), linear_color_stop(black_a(0.), 0.75))))
        // eased fade into the themed page
        .child(div().absolute().left_0().right_0().bottom_0().h(px(300.)).bg(linear_gradient(180., linear_color_stop(with_alpha(bg(), 0.), 0.), linear_color_stop(bg(), 1.))))
        .child(div().absolute().top(px(18.)).left(px(24.)).child(button(
            "back",
            "‹  Games",
            Kind::Ghost,
            true,
            true,
            act(cx, |m, _, _| m.open_game = None),
        )))
        .child(
            div()
                .absolute()
                .top(px(22.))
                .right(px(24.))
                .flex()
                .gap(px(6.))
                .child(dark_badge(g.platform.label()))
                .when(installed.is_some(), |d| d.child(dark_badge("INSTALLED")))
                .when(profile.is_some(), |d| d.child(enhanced_tag())),
        )
        .child(
            div()
                .absolute()
                .left(px(32.))
                .bottom(px(30.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(match d.as_ref().and_then(|d| d.logo_url()).or(entry.logo_url.clone()) {
                    Some(logo) => div().w(px(340.)).h(px(120.)).child(images::art(Some(&logo), true)),
                    None => title(34., name.clone()).line_clamp(2),
                })
                .when_some(d.as_ref().and_then(|d| d.short_description.clone()), |el, line| {
                    el.child(div().max_w(px(560.)).text_size(px(14.)).text_color(white_a(0.78)).line_clamp(3).child(line))
                })
                .child(div().text_size(px(11.5)).text_color(white_a(0.6)).child(meta.join("  ·  ")))
                .child(
                    div()
                        .flex()
                        .gap(px(10.))
                        .pt(px(2.))
                        .when(installed.is_some(), |el| el.child(play_on_ps5(m, &entry, cx)))
                        .child(if is_now {
                            div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(accent()).child("✓ Now playing").into_any_element()
                        } else {
                            button("set-now", "Set as now playing", Kind::Secondary, true, true, set_now).into_any_element()
                        }),
                ),
        );

    // left column
    let mut left: Vec<AnyElement> = vec![];
    match d.as_ref().and_then(|d| d.description.clone()) {
        Some(text_) => {
            let long = text_.len() > 400;
            let more = m.more_text;
            left.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(div().px(px(4.)).child(caps("About")))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .p(px(18.))
                            .bg(black_a(0.22))
                            .rounded(px(RADIUS))
                            .child(body(text_).when(!more, |d| d.line_clamp(6)))
                            .when(long, |d| {
                                d.child(button("more", if more { "Less" } else { "More" }, Kind::Ghost, true, true, act(cx, |m, _, _| m.more_text = !m.more_text)))
                            }),
                    )
                    .into_any_element(),
            );
        }
        None if !data.details_failed => left.push(small("◌ Loading details from PlayStation…").into_any_element()),
        None => {}
    }
    if let Some(shots) = d.as_ref().map(|d| d.screenshots.clone()).filter(|s| !s.is_empty()) {
        left.push(
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(div().px(px(4.)).child(caps("Screenshots")))
                .child(
                    div()
                        .id("shots")
                        .overflow_x_scroll()
                        .flex()
                        .gap(px(12.))
                        .children(shots.iter().map(|u| div().flex_none().w(px(300.)).h(px(169.)).rounded(px(8.)).overflow_hidden().child(images::art(Some(u), false)))),
                )
                .into_any_element(),
        );
    }
    let dd = d.clone().unwrap_or_default();
    let mut store: Vec<AnyElement> = vec![];
    if let Some(stars) = dd.stars {
        let full = (0..5).map(|i| if i as f64 + 0.75 <= stars { "★" } else if i as f64 + 0.25 <= stars { "⯪" } else { "☆" }).collect::<String>();
        store.push(row(
            "Player rating",
            None,
            false,
            div()
                .flex()
                .gap(px(6.))
                .child(div().text_size(px(11.)).text_color(rgb(0xffcc59)).child(full))
                .child(value(format!("{stars:.2}")))
                .when_some(dd.ratings_count, |d, n| d.child(small(format!("({n})")))),
        ));
    }
    store.push(row("Publisher", None, false, value(dd.publisher.clone().unwrap_or("—".into()))));
    store.push(row("Release date", None, false, value(dd.release_date.map(date_of).unwrap_or("—".into()))));
    let genres: Vec<String> = dd.genres.iter().chain(&dd.sub_genres).cloned().collect();
    store.push(row("Genres", None, false, value(if genres.is_empty() { "—".into() } else { genres.join(", ") })));
    if let Some(ed) = &dd.edition {
        store.push(row("Store edition", None, false, value([Some(ed.clone()), dd.price.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · "))));
    }
    if dd.video_count > 0 {
        store.push(row("Trailers", None, false, value(format!("{} on the PlayStation Store", dd.video_count))));
    }
    store.push(row(
        "Age rating",
        (!dd.rating_descriptors.is_empty()).then(|| dd.rating_descriptors.join(", ")),
        false,
        value(dd.rating.clone().or(dd.minimum_age.map(|a| format!("{a}+"))).unwrap_or("—".into())),
    ));
    if !dd.features.is_empty() {
        store.push(row("Features", None, false, value(dd.features.join(" · "))));
    }
    store.push(row("Title ID", None, true, value(g.title_id.clone())));
    left.push(page_section("PlayStation Store", store).into_any_element());
    if !dd.accessibility.is_empty() {
        left.push(page_section("Accessibility", vec![div().p(px(14.)).child(body(dd.accessibility.join(" · "))).into_any_element()]).into_any_element());
    }

    // right column
    let copy = page_section(
        "Your copy",
        [
            Some(row(
                "In your library",
                (!g.purchased).then(|| "Known from play history (disc or PS Plus).".into()),
                false,
                value(if g.via_subscription { "PS Plus" } else if g.purchased { "Purchased" } else { "Played" }),
            )),
            g.purchase_date.map(|t| row(if g.via_subscription { "Claimed" } else { "Purchased on" }, None, false, value(date_of(t)))),
            Some(row("On your PS5", None, false, value(installed.as_ref().map(|i| format!("Installed on {}", i.0.name)).unwrap_or("Not installed".into())))),
            Some(row("First played", None, false, value(g.first_played.map(date_of).unwrap_or("Never".into())))),
            Some(row("Last played", None, false, value(g.last_played.map(relative).unwrap_or("Never".into())))),
            Some(row("Play time", None, false, value(g.play_time.map(hours).unwrap_or("—".into())))),
            Some(row("Sessions", None, true, value(g.play_count.map(|c| c.to_string()).unwrap_or("—".into())))),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );
    let trophies: AnyElement = match &data.trophies {
        Some(t) => {
            let (p1, p2) = palette.map(|p| (p.primary, p.secondary)).unwrap_or((accent(), accent()));
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(14.))
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(8.))
                        .child(number(24., format!("{}%", t.progress), text()))
                        .child(small(format!("{} of {} trophies", t.earned_total(), t.defined_total()))),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(surface_hi())
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .h_full()
                                .w(relative_w(t.progress as f32 / 100.0))
                                .min_w(px(6.))
                                .rounded_full()
                                .bg(linear_gradient(90., linear_color_stop(p1, 0.), linear_color_stop(p2, 1.))),
                        ),
                )
                .child(div().flex().gap(px(14.)).children(["platinum", "gold", "silver", "bronze"].iter().filter(|k| t.defined.get(**k).copied().unwrap_or(0) > 0).map(|k| {
                    div()
                        .flex()
                        .gap(px(5.))
                        .child(div().text_size(px(11.)).text_color(trophy_color(k)).child("🏆"))
                        .child(small(format!("{}/{}", t.earned.get(*k).copied().unwrap_or(0), t.defined.get(*k).copied().unwrap_or(0))))
                })))
                .when_some(t.last_updated, |d, u| d.child(small(format!("Last trophy {}", relative(u)))))
                .children(t.rarest.iter().take(3).map(|r| {
                    div()
                        .flex()
                        .gap(px(10.))
                        .child(div().size(px(36.)).rounded(px(6.)).overflow_hidden().when(!r.earned, |d| d.opacity(0.4)).child(images::art(r.icon_url.as_deref(), false)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(5.))
                                        .child(div().text_size(px(9.)).text_color(trophy_color(&r.grade)).child("🏆"))
                                        .child(label(r.name.clone()).truncate()),
                                )
                                .when_some(r.detail.clone(), |d, x| d.child(small(x).line_clamp(2)))
                                .child(small(
                                    [Some(if r.earned { "Rarest earned".to_string() } else { "Not earned yet".into() }), r.earned_rate.map(|e| format!("{e:.1} % of players"))]
                                        .into_iter()
                                        .flatten()
                                        .collect::<Vec<_>>()
                                        .join(" · "),
                                )),
                        )
                }))
                .into_any_element()
        }
        None => div()
            .p(px(14.))
            .child(small(if data.trophies_loaded {
                if g.last_played.is_none() { "No trophies yet: not played on this account." } else { "No trophy data for this game." }
            } else {
                "Loading…"
            }))
            .into_any_element(),
    };
    let pixel_section = match profile {
        Some(p) => page_section(
            "Enhanced profile",
            vec![
                div().p(px(14.)).child(body(p.summary)).into_any_element(),
                row(
                    "Frame generator",
                    (p.tuning.generator == FrameGenerator::MetalFx && !metalfx_available())
                        .then(|| "MetalFX needs macOS 26 on this Mac; optical flow is used instead.".into()),
                    false,
                    value(generator_name(p.tuning.generator)),
                ),
                row("Motion quality", None, false, value(p.tuning.quality.label())),
                row("Latency", None, false, value(p.tuning.latency.label())),
                row("Frame generation", Some("Off in Settings still wins.".into()), false, value(p.tuning.frame_generation.label())),
                row("Remove repeated pictures", None, true, value(if p.tuning.remove_repeats { "On" } else { "Off" })),
            ],
        ),
        None => {
            let s = &m.settings;
            page_section(
                "In Pixel",
                vec![
                    div().p(px(14.)).child(body("No Enhanced profile for this game yet. Pixel uses your own settings.")).into_any_element(),
                    row("Frame generator", None, false, value(generator_name(s.generator))),
                    row("Motion quality", None, false, value(s.quality.label())),
                    row("Latency", None, false, value(s.latency_mode.label())),
                    row("Frame generation", None, true, value(s.frame_generation.label())),
                ],
            )
        }
    };
    div()
        .id(SharedString::from(format!("page-{}", g.title_id)))
        .size_full()
        .overflow_y_scroll()
        .relative()
        .child(theme_background(palette))
        .child(
            div().relative().flex().flex_col().child(hero).child(
                div()
                    .flex()
                    .gap(px(22.))
                    .px(px(32.))
                    .pt(px(8.))
                    .pb(px(32.))
                    .child(div().flex_1().flex().flex_col().gap(px(22.)).children(left))
                    .child(div().w(px(380.)).flex().flex_col().gap(px(22.)).child(copy).child(page_section("Trophies", vec![trophies])).child(pixel_section)),
            ),
        )
}

fn relative_w(f: f32) -> DefiniteLength {
    DefiniteLength::Fraction(f.clamp(0.0, 1.0))
}

/// Soft light in the artwork's colours over the page, fading into the app
/// background. Only wide, smooth gradients.
fn theme_background(p: Option<ArtPalette>) -> impl IntoElement {
    let Some(p) = p else { return div().absolute().inset_0() };
    div()
        .absolute()
        .inset_0()
        .child(div().absolute().inset_0().bg(linear_gradient(180., linear_color_stop(with_alpha(p.primary, 0.42), 0.), linear_color_stop(with_alpha(p.secondary, 0.0), 1.))))
        .child(div().absolute().inset_0().bg(linear_gradient(225., linear_color_stop(with_alpha(p.secondary, 0.30), 0.), linear_color_stop(with_alpha(p.secondary, 0.), 0.6))))
        .child(div().absolute().inset_0().bg(linear_gradient(45., linear_color_stop(with_alpha(p.primary, 0.24), 0.), linear_color_stop(with_alpha(p.primary, 0.), 0.6))))
}
