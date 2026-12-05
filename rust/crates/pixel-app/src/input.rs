// SPDX-License-Identifier: GPL-3.0-only
//! Single-line text field (gpui has no built-in one): typing, backspace,
//! ⌘V paste, ⌘A + delete clears, Return submits. Optional secure display and
//! digits-only filter.

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::*;

pub struct TextInput {
    pub text: String,
    placeholder: SharedString,
    focus: FocusHandle,
    secure: bool,
    digits_max: Option<usize>,
    selected_all: bool,
    font_size: f32,
    on_submit: Option<Box<dyn Fn(&str, &mut Window, &mut App)>>,
}

impl TextInput {
    pub fn new(cx: &mut Context<Self>, placeholder: &str) -> Self {
        Self {
            text: String::new(),
            placeholder: placeholder.to_string().into(),
            focus: cx.focus_handle(),
            secure: false,
            digits_max: None,
            selected_all: false,
            font_size: 13.0,
            on_submit: None,
        }
    }

    pub fn secure(mut self) -> Self {
        self.secure = true;
        self
    }

    pub fn digits(mut self, max: usize) -> Self {
        self.digits_max = Some(max);
        self
    }

    pub fn font_size(mut self, s: f32) -> Self {
        self.font_size = s;
        self
    }

    pub fn on_submit(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_submit = Some(Box::new(f));
        self
    }

    pub fn set_text(&mut self, t: &str, cx: &mut Context<Self>) {
        self.text = t.to_string();
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    fn insert(&mut self, s: &str) {
        if self.selected_all {
            self.text.clear();
            self.selected_all = false;
        }
        for ch in s.chars().filter(|c| !c.is_control()) {
            if let Some(max) = self.digits_max {
                if !ch.is_ascii_digit() || self.text.len() >= max {
                    continue;
                }
            }
            self.text.push(ch);
        }
    }

    fn key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let cmd = k.modifiers.platform;
        match k.key.as_str() {
            "backspace" => {
                if self.selected_all || cmd {
                    self.text.clear();
                } else {
                    self.text.pop();
                }
                self.selected_all = false;
            }
            "enter" => {
                if let Some(f) = &self.on_submit {
                    f(&self.text.clone(), window, cx);
                }
            }
            "escape" => window.blur(),
            "a" if cmd => self.selected_all = !self.text.is_empty(),
            "v" if cmd => {
                if let Some(t) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    self.insert(t.trim());
                }
            }
            "c" if cmd && !self.secure => cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone())),
            _ if cmd || k.modifiers.control => return,
            _ => {
                if let Some(ch) = &k.key_char {
                    self.insert(ch);
                } else {
                    return;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        if focused {
            crate::keyinput::EDITING_TEXT.with(|t| t.set(true));
        }
        let shown = if self.secure { "•".repeat(self.text.chars().count()) } else { self.text.clone() };
        let empty = self.text.is_empty();
        div()
            .id("text-input")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_click(cx.listener(|this, _, window, _| window.focus(&this.focus)))
            .flex()
            .items_center()
            .w_full()
            .px(px(11.))
            .py(px(8.))
            .rounded(px(RADIUS_SMALL))
            .bg(black_a(0.35))
            .border_1()
            .border_color(if focused { accent_a(0.5) } else { line() })
            .text_size(px(self.font_size))
            .cursor_text()
            .child(
                div()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .when(self.selected_all && focused, |d| d.bg(accent_a(0.25)))
                    .text_color(if empty { text3() } else { text() })
                    .child(if empty { self.placeholder.to_string() } else { shown }),
            )
            .when(focused, |d| d.child(div().w(px(1.5)).h(px(self.font_size + 3.)).bg(accent())))
    }
}
