// SPDX-License-Identifier: GPL-3.0-only
//! Pixel's own look: one dark palette, one accent, a handful of controls.
//! Same palette, sizes and shapes as the SwiftUI app's `Theme.swift`.

use gpui::prelude::FluentBuilder;
use gpui::*;

// ---- palette

pub fn bg() -> Rgba {
    rgb(0x0d0e11)
}
pub fn rail() -> Rgba {
    rgb(0x08090b)
}
pub fn surface_bg() -> Rgba {
    rgba(0xffffff0a)
}
pub fn surface_hi() -> Rgba {
    rgba(0xffffff13)
}
pub fn surface_hi2() -> Rgba {
    rgba(0xffffff1f)
}
pub fn line() -> Rgba {
    rgba(0xffffff14)
}
/// Slightly stronger hairline for the outer edge of cards.
pub fn edge() -> Rgba {
    rgba(0xffffff1a)
}
pub fn text() -> Rgba {
    rgba(0xffffffeb)
}
pub fn text2() -> Rgba {
    rgba(0xffffff8c)
}
pub fn text3() -> Rgba {
    rgba(0xffffff52)
}
pub fn accent() -> Rgba {
    rgb(0x78ffb8)
}
pub fn accent_a(a: f32) -> Rgba {
    let mut c = accent();
    c.a = a;
    c
}
pub fn on_accent() -> Rgba {
    rgb(0x08170f)
}
pub fn warn() -> Rgba {
    rgb(0xffbd5c)
}
pub fn danger() -> Rgba {
    rgb(0xff6b6b)
}
pub fn black_a(a: f32) -> Rgba {
    Rgba { r: 0.0, g: 0.0, b: 0.0, a }
}
pub fn white_a(a: f32) -> Rgba {
    Rgba { r: 1.0, g: 1.0, b: 1.0, a }
}
pub fn with_alpha(c: Rgba, a: f32) -> Rgba {
    Rgba { a, ..c }
}

pub const RADIUS: f32 = 14.0;
pub const RADIUS_SMALL: f32 = 8.0;
pub const MONO: &str = "Menlo";

// ---- type

pub fn title(size: f32, s: impl Into<SharedString>) -> Div {
    div().text_size(px(size)).font_weight(FontWeight::SEMIBOLD).text_color(text()).child(s.into())
}
pub fn body(s: impl Into<SharedString>) -> Div {
    div().text_size(px(13.)).text_color(text2()).child(s.into())
}
pub fn label(s: impl Into<SharedString>) -> Div {
    div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(text()).child(s.into())
}
pub fn small(s: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).text_color(text3()).child(s.into())
}
pub fn caps(s: &str) -> Div {
    div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(text3()).child(s.to_uppercase())
}
pub fn number(size: f32, s: impl Into<SharedString>, color: Rgba) -> Div {
    div().text_size(px(size)).font_weight(FontWeight::MEDIUM).font_family(MONO).text_color(color).child(s.into())
}

/// Hairline separator.
pub fn hline() -> Div {
    div().h(px(1.)).w_full().bg(line())
}
pub fn vline() -> Div {
    div().w(px(1.)).h_full().bg(line())
}

// ---- containers

pub fn card() -> Div {
    div().p(px(18.)).w_full().bg(surface_bg()).rounded(px(RADIUS)).border_1().border_color(edge()).shadow_sm()
}

/// Titled group of rows separated by hairlines.
pub fn section(title: &str, trailing: Option<AnyElement>, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .child(div().flex().items_center().min_h(px(22.)).px(px(4.)).child(caps(title)).child(div().flex_1()).children(trailing))
        .child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .py(px(2.))
                .bg(surface_bg())
                .rounded(px(RADIUS))
                .border_1()
                .border_color(edge())
                .shadow_sm()
                .children(rows),
        )
}

/// One settings line: title (+ optional note) on the left, control on the right.
pub fn row(title: impl Into<SharedString>, note: Option<String>, last: bool, control: impl IntoElement) -> AnyElement {
    row_tinted(title, note, text3(), last, control)
}

pub fn row_tinted(title: impl Into<SharedString>, note: Option<String>, note_color: Rgba, last: bool, control: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .px(px(16.))
                .py(px(11.))
                .min_h(px(50.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .flex_1()
                        .min_w_0()
                        .flex_basis(px(0.))
                        .child(label(title))
                        .when_some(note, |d, n| d.child(div().text_size(px(11.5)).text_color(note_color).child(n))),
                )
                .child(div().flex_none().child(control)),
        )
        .when(!last, |d| d.child(div().pl(px(16.)).child(hline())))
        .into_any_element()
}

/// Read-only key/value line (diagnostics).
pub fn key_value(key: impl Into<SharedString>, value: impl Into<SharedString>, last: bool) -> AnyElement {
    row(key, None, last, div().text_size(px(12.5)).font_family(MONO).text_color(text2()).child(value.into()))
}

pub fn stat(l: &str, value: impl Into<SharedString>, sub: Option<String>, tint: Rgba, compact: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(if compact { 2. } else { 6. }))
        .w_full()
        .child(caps(l))
        .child(number(if compact { 16. } else { 22. }, value, tint).truncate())
        .when_some(sub, |d, s| d.child(small(s).truncate()))
}

pub fn badge(t: impl Into<SharedString>, tint: Rgba, dot: bool) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(9.))
        .py(px(4.))
        .rounded_full()
        .bg(black_a(0.6))
        .border_1()
        .border_color(edge())
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .font_family(MONO)
        .text_color(tint)
        .when(dot, |d| d.child(div().size(px(6.)).rounded_full().bg(tint)))
        .child(t.into())
}

pub fn note(t: impl Into<SharedString>, tint: Rgba) -> Div {
    div().text_size(px(11.5)).text_color(tint).child(t.into())
}

pub fn enhanced_tag() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .py(px(3.))
        .rounded_full()
        .bg(accent())
        .text_color(on_accent())
        .text_size(px(9.))
        .font_weight(FontWeight::BOLD)
        .child("✦ ENHANCED")
}

pub fn dark_badge(t: impl Into<SharedString>) -> Div {
    div()
        .px(px(7.))
        .py(px(3.))
        .rounded_full()
        .bg(black_a(0.6))
        .text_size(px(9.))
        .font_weight(FontWeight::BOLD)
        .text_color(text())
        .child(t.into())
}

// ---- buttons

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// A styled button. `on` runs on click; disabled buttons are dimmed and inert.
pub fn button(
    id: impl Into<ElementId>,
    content: impl IntoElement,
    kind: Kind,
    compact: bool,
    enabled: bool,
    on: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (fg, bgc, hover_bg) = match kind {
        Kind::Primary => (on_accent(), accent(), rgb(0x9affca)),
        Kind::Secondary => (text(), surface_hi(), surface_hi2()),
        Kind::Ghost => (text2(), Rgba { r: 0., g: 0., b: 0., a: 0. }, surface_bg()),
        Kind::Danger => (danger(), with_alpha(danger(), 0.1), with_alpha(danger(), 0.18)),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(7.))
        .h(px(if compact { 28. } else { 34. }))
        .px(px(if compact { 11. } else { 16. }))
        .rounded(px(RADIUS_SMALL))
        .whitespace_nowrap()
        .text_size(px(if compact { 12. } else { 13. }))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .bg(bgc)
        .when(kind == Kind::Secondary, |d| d.border_1().border_color(edge()))
        .when(kind == Kind::Primary, |d| d.shadow_sm())
        .child(content)
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| if kind == Kind::Ghost { s.bg(hover_bg).text_color(text()) } else { s.bg(hover_bg) })
                .active(|s| s.opacity(0.7))
                .on_click(on)
        })
        .when(!enabled, |d| d.opacity(0.35))
}

// ---- selection controls

/// Pill segmented control for 2-4 options.
pub fn segmented<T: Clone + PartialEq + 'static>(
    id: &str,
    selection: &T,
    options: Vec<(T, &str)>,
    enabled: bool,
    on: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    div()
        .flex()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(8.))
        .bg(black_a(0.35))
        .border_1()
        .border_color(line())
        .when(!enabled, |d| d.opacity(0.5))
        .children(options.into_iter().enumerate().map(|(i, (v, l))| {
            let selected = v == *selection;
            let on = on.clone();
            div()
                .id(SharedString::from(format!("{id}-{i}")))
                .px(px(11.))
                .py(px(5.))
                .rounded(px(6.))
                .whitespace_nowrap()
                .text_size(px(12.))
                .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(if selected { text() } else { text2() })
                .when(selected, |d| d.bg(surface_hi2()).shadow_sm())
                .child(l.to_string())
                .when(enabled && !selected, |d| d.hover(|s| s.bg(surface_bg()).text_color(text())))
                .when(enabled, |d| d.cursor_pointer().on_click(move |_, w, cx| on(v.clone(), w, cx)))
        }))
}

pub fn switch(id: impl Into<ElementId>, on: bool, toggle: impl Fn(bool, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .w(px(36.))
        .h(px(21.))
        .rounded_full()
        .flex()
        .items_center()
        .px(px(3.))
        .bg(if on { accent() } else { surface_hi2() })
        .border_1()
        .border_color(if on { accent() } else { edge() })
        .when(on, |d| d.justify_end())
        .child(div().size(px(15.)).rounded_full().bg(if on { on_accent() } else { white_a(0.85) }).shadow_sm())
        .hover(move |s| if on { s.bg(rgb(0x9affca)) } else { s.bg(white_a(0.2)) })
        .cursor_pointer()
        .on_click(move |_, w, cx| toggle(!on, w, cx))
}

/// Settings row with a switch.
pub fn toggle_row(
    id: &str,
    title: &str,
    note_text: Option<&str>,
    on: bool,
    last: bool,
    toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    row(title.to_string(), note_text.map(String::from), last, switch(SharedString::from(id.to_string()), on, toggle))
}

pub fn filter_chip(id: &str, title: &str, icon: &str, on: bool, toggle: impl Fn(bool, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(11.))
        .py(px(5.))
        .rounded_full()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if on { on_accent() } else { text2() })
        .bg(if on { accent() } else { surface_hi() })
        .when(!on, |d| d.border_1().border_color(line()))
        .child(if on { "✓".to_string() } else { icon.to_string() })
        .child(title.to_string())
        .cursor_pointer()
        .on_click(move |_, w, cx| toggle(!on, w, cx))
}

/// Page scaffold: big title, optional subtitle, scrolling content.
pub fn page(id: &str, title_text: &str, subtitle: Option<String>, max_width: f32, content: Vec<AnyElement>) -> Stateful<Div> {
    div().id(SharedString::from(id.to_string())).size_full().flex().flex_col().items_center().overflow_y_scroll().child(
        div()
            .flex()
            .flex_col()
            .gap(px(28.))
            .px(px(36.))
            .pt(px(30.))
            .pb(px(48.))
            .w_full()
            .max_w(px(max_width))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_size(px(28.)).font_weight(FontWeight::BOLD).text_color(text()).child(title_text.to_string()))
                    .when_some(subtitle, |d, s| d.child(body(s).max_w(px(640.)))),
            )
            .children(content),
    )
}

pub fn spinner() -> Div {
    div().text_size(px(12.)).text_color(text3()).child("◌")
}

pub fn fmt_fps(v: f64) -> String {
    if v > 0.0 { format!("{v:.1}") } else { "—".into() }
}

pub fn fmt_ms(v: f64, d: usize) -> String {
    if v > 0.0 { format!("{v:.d$} ms") } else { "—".into() }
}
