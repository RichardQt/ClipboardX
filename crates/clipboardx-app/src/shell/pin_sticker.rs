use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipboardx_model::{ClipItem, ClipKind, SmartSubtype};
#[cfg(target_os = "windows")]
use clipboardx_platform::begin_pin_sticker_drag;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, FocusHandle, Focusable, FontWeight, Image, ImageSource, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, SharedString, Window, div, img, px, size,
};
use rust_i18n::t;

use crate::history::preview::{PreparedPreview, compute_color_formats, tokens_to_highlights};
use crate::selectable_text::{TextSelectionState, selectable_text_element};
use crate::shell::WINDOW_SHADOW_MARGIN;
use crate::state::AppRuntime;
use crate::theme::{
    ThemePalette, contrasting_fg_for_hex, mono_font_family, parse_hex_str_hsla, ui_font_family,
    ui_weight_bold,
};

pub const PIN_CARD_RADIUS: f32 = 12.0;
pub const PIN_SCALE_MIN: f32 = 0.50;
pub const PIN_SCALE_MAX: f32 = 2.50;
pub const PIN_SCALE_STEP: f32 = 0.10;
pub const PIN_OPACITY_MIN: f32 = 0.30;
pub const PIN_OPACITY_MAX: f32 = 1.00;
pub const PIN_OPACITY_STEP: f32 = 0.10;

pub const PIN_IMG_BASE_MAX_W: f32 = 380.0;
pub const PIN_IMG_BASE_MAX_H: f32 = 320.0;
pub const PIN_IMG_BASE_MIN_SIDE: f32 = 120.0;

pub const PIN_NOTE_BASE_W: f32 = 316.0;
pub const PIN_COLOR_BASE_W: f32 = 308.0;
pub const PIN_COLOR_BASE_H: f32 = 124.0;

/// Computes the initial logical `(width, height)` for a pinned image sticker preserving aspect ratio.
pub fn compute_pin_image_base_size(orig_w: u32, orig_h: u32) -> (f32, f32) {
    let w = orig_w.max(1) as f32;
    let h = orig_h.max(1) as f32;
    let fit = (PIN_IMG_BASE_MAX_W / w)
        .min(PIN_IMG_BASE_MAX_H / h)
        .min(1.0);
    let fitted_w = (w * fit).round();
    let fitted_h = (h * fit).round();
    let min_dim = fitted_w.min(fitted_h).max(1.0);
    if min_dim < PIN_IMG_BASE_MIN_SIDE {
        let up = (PIN_IMG_BASE_MIN_SIDE / min_dim)
            .min(PIN_IMG_BASE_MAX_W / fitted_w.max(1.0))
            .min(PIN_IMG_BASE_MAX_H / fitted_h.max(1.0));
        (
            (fitted_w * up)
                .round()
                .clamp(PIN_IMG_BASE_MIN_SIDE, PIN_IMG_BASE_MAX_W),
            (fitted_h * up)
                .round()
                .clamp(PIN_IMG_BASE_MIN_SIDE, PIN_IMG_BASE_MAX_H),
        )
    } else {
        (fitted_w, fitted_h)
    }
}

/// Computes initial logical `(width, height)` for a pinned sticker window based on item kind.
pub fn compute_pin_base_size(
    item: &ClipItem,
    prepared: &PreparedPreview,
    image_dims: (u32, u32),
) -> (f32, f32) {
    match item.summary.kind {
        ClipKind::Image => compute_pin_image_base_size(image_dims.0, image_dims.1),
        ClipKind::Text | ClipKind::RichText if item.summary.subtype == SmartSubtype::Color => {
            (PIN_COLOR_BASE_W, PIN_COLOR_BASE_H)
        }
        ClipKind::Files => {
            let rows = prepared.file_entries.len().clamp(1, 6) as f32;
            (PIN_NOTE_BASE_W, (96.0 + rows * 26.0).clamp(136.0, 268.0))
        }
        ClipKind::Text | ClipKind::RichText => {
            let lines = match item.summary.subtype {
                SmartSubtype::Json | SmartSubtype::Code | SmartSubtype::Jwt => {
                    prepared.code_total_lines.clamp(4, 12) as f32
                }
                _ => (prepared.char_count / 26)
                    .max(prepared.line_count)
                    .clamp(3, 11) as f32,
            };
            (
                PIN_NOTE_BASE_W,
                (94.0 + lines * 18.0).round().clamp(148.0, 312.0),
            )
        }
    }
}

/// Steps the sticker zoom scale smoothly within `[PIN_SCALE_MIN, PIN_SCALE_MAX]`.
pub fn step_pin_scale(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_SCALE_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_SCALE_MIN, PIN_SCALE_MAX)
}

/// Steps the sticker opacity smoothly within `[PIN_OPACITY_MIN, PIN_OPACITY_MAX]`.
pub fn step_pin_opacity(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_OPACITY_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
}

/// Computes a staggered `(dx, dy)` pixel offset so multiple simultaneous stickers never stack identically.
pub fn next_cascade_offset(seq: u64) -> (f32, f32) {
    let slot = (seq % 6) as f32;
    (slot * 28.0, slot * 28.0)
}

/// Payload snapshot pinned onto the desktop in an independent always-on-top borderless window.
#[derive(Clone)]
pub struct PinStickerPayload {
    pub sticker_id: u64,
    pub item: Rc<ClipItem>,
    pub prepared: Rc<PreparedPreview>,
    pub image: Option<Arc<Image>>,
    pub base_w: f32,
    pub base_h: f32,
}

type CloseStickerCallback = Rc<dyn Fn(u64, &mut App)>;

/// Independent borderless always-on-top sticker window ("Pin to Screen").
/// Supports image pins (minimal chrome with hover capsule toolbar), text/code notes,
/// and color swatch stickers with drag-anywhere movement, wheel zoom, Ctrl+wheel opacity,
/// one-click copy/OCR, and double-click / Esc dismissal.
pub struct PinStickerView {
    runtime: Rc<AppRuntime>,
    payload: PinStickerPayload,
    on_close: CloseStickerCallback,
    focus_handle: FocusHandle,
    palette: ThemePalette,
    scale: f32,
    opacity: f32,
    hovered: bool,
    copied_feedback: Option<(String, Instant)>,
    native_hwnd: isize,
    drag_press_pos: Option<Point<Pixels>>,
    text_selection: Rc<RefCell<TextSelectionState>>,
}

impl Focusable for PinStickerView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PinStickerView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        payload: PinStickerPayload,
        on_close: CloseStickerCallback,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        let initial_opacity = (f32::from(cfg.pin_default_opacity_percent.clamp(30, 100)) / 100.0)
            .clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        Self {
            runtime,
            payload,
            on_close,
            focus_handle,
            palette,
            scale: 1.0,
            opacity: initial_opacity,
            hovered: false,
            copied_feedback: None,
            native_hwnd: 0,
            drag_press_pos: None,
            text_selection: Rc::new(RefCell::new(TextSelectionState::default())),
        }
    }

    pub fn set_native_hwnd(&mut self, raw_hwnd: isize) {
        self.native_hwnd = raw_hwnd;
    }

    pub fn sync_theme(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let cfg = self.runtime.snapshot_config();
        self.palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        cx.notify();
    }

    fn visual_size(&self) -> (f32, f32) {
        (
            (self.payload.base_w * self.scale).round().max(110.0),
            (self.payload.base_h * self.scale).round().max(80.0),
        )
    }

    fn apply_window_size(&self, window: &mut Window) {
        let (w, h) = self.visual_size();
        let pad = WINDOW_SHADOW_MARGIN * 2.0;
        window.resize(size(px(w + pad), px(h + pad)));
    }

    fn close_self(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let sid = self.payload.sticker_id;
        let on_close = Rc::clone(&self.on_close);
        window.remove_window();
        cx.defer(move |cx| {
            on_close(sid, cx);
        });
    }

    fn set_copied_toast(&mut self, msg: String, cx: &mut Context<'_, Self>) {
        let now = Instant::now();
        self.copied_feedback = Some((msg, now));
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, ts)| *ts == now)
                {
                    this.copied_feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_primary_content(&mut self, cx: &mut Context<'_, Self>) {
        let id = self.payload.item.summary.id;
        if self.runtime.execute_paste(id, false, true).is_ok() {
            self.set_copied_toast(t!("pin.copied").to_string(), cx);
        }
    }

    fn copy_plain_snippet(&mut self, text: String, cx: &mut Context<'_, Self>) {
        if self.runtime.copy_text_silently(text) {
            self.set_copied_toast(t!("pin.copied").to_string(), cx);
        }
    }

    fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => {
                self.close_self(window, cx);
                cx.stop_propagation();
            }
            "c" if ev.keystroke.modifiers.secondary(cx) => {
                let selected = self.text_selection.borrow().selected_text();
                if let Some(selected) = selected {
                    self.copy_plain_snippet(selected, cx);
                } else {
                    self.copy_primary_content(cx);
                }
                cx.stop_propagation();
            }
            "0" if ev.keystroke.modifiers.secondary(cx) => {
                self.scale = 1.0;
                self.opacity = 1.0;
                self.apply_window_size(window);
                cx.notify();
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn handle_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 36.0,
        };
        if dy.abs() < 0.01 {
            return;
        }
        let step_dir = if dy > 0.0 { 1.0 } else { -1.0 };
        let ctrl_or_cmd = ev.modifiers.control || ev.modifiers.platform;
        if ctrl_or_cmd {
            let next = step_pin_opacity(self.opacity, step_dir);
            if (next - self.opacity).abs() > 0.001 {
                self.opacity = next;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // Plain wheel zooms image & color stickers directly; for text/code notes, Shift+wheel zooms
        // so normal scrolling works naturally on long text.
        let is_zoomable_directly = self.payload.item.summary.kind == ClipKind::Image
            || self.payload.item.summary.subtype == SmartSubtype::Color;
        if is_zoomable_directly || ev.modifiers.shift {
            let next = step_pin_scale(self.scale, step_dir);
            if (next - self.scale).abs() > 0.001 {
                self.scale = next;
                self.apply_window_size(window);
                cx.notify();
            }
            cx.stop_propagation();
        }
    }

    fn handle_card_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if ev.click_count >= 2 && self.runtime.snapshot_config().pin_double_click_close {
            self.drag_press_pos = None;
            self.close_self(window, cx);
            cx.stop_propagation();
            return;
        }
        self.drag_press_pos = Some(ev.position);
    }

    fn handle_card_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) {
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag_press_pos = None;
            return;
        }
        let Some(start) = self.drag_press_pos else {
            return;
        };
        let dx = f32::from(ev.position.x - start.x);
        let dy = f32::from(ev.position.y - start.y);
        if dx * dx + dy * dy < 9.0 {
            return;
        }
        self.drag_press_pos = None;
        #[cfg(target_os = "windows")]
        {
            let _ = window;
            begin_pin_sticker_drag(self.native_hwnd);
        }
        #[cfg(not(target_os = "windows"))]
        {
            window.start_window_move();
        }
    }

    fn handle_card_mouse_up(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) {
        self.drag_press_pos = None;
    }

    fn render_image_sticker(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let scale_pct = (self.scale * 100.0).round() as u32;
        let opacity_pct = (self.opacity * 100.0).round() as u32;
        let ocr_text = self.payload.item.summary.ocr_text.trim().to_owned();
        let has_ocr = !ocr_text.is_empty();
        let item_id = self.payload.item.summary.id;
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());

        let mut root = div()
            .id("pin-image-body")
            .relative()
            .size_full()
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_surface)
            .flex()
            .items_center()
            .justify_center()
            .child(if let Some(image) = &self.payload.image {
                img(ImageSource::Image(Arc::clone(image)))
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                div()
                    .text_size(px(11.0))
                    .text_color(palette.text_muted)
                    .child(t!("preview.image_loading").to_string())
                    .into_any_element()
            });

        if self.hovered || toast.is_some() {
            let mut bar = div()
                .id("pin-image-hover-bar")
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .bg(palette.bg_elevated)
                .shadow(palette.window_shadows())
                .flex()
                .items_center()
                .gap(px(5.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                });

            if let Some(msg) = toast {
                bar = bar.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(palette.accent_green_soft)
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(ui_weight_bold())
                        .text_color(palette.accent_green)
                        .child(msg),
                );
            } else {
                bar = bar
                    .child(pin_stat_chip(
                        format!("{scale_pct}%"),
                        palette.text_secondary,
                        true,
                        palette,
                    ))
                    .child(pin_stat_chip(
                        format!("{} {opacity_pct}%", t!("pin.opacity_short")),
                        palette.text_muted,
                        false,
                        palette,
                    ))
                    .child(pin_action_chip(
                        "pin-act-reset",
                        "1:1",
                        palette.text_primary,
                        true,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.scale = 1.0;
                            this.opacity = 1.0;
                            this.apply_window_size(win);
                            cx.notify();
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-ocr",
                        "OCR",
                        palette.accent_purple,
                        true,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if has_ocr {
                                this.copy_plain_snippet(ocr_text.clone(), cx);
                            } else {
                                this.runtime.trigger_ocr_now(item_id);
                                this.set_copied_toast(t!("pin.ocr_triggered").to_string(), cx);
                            }
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-copy",
                        &t!("pin.copy"),
                        palette.accent_blue,
                        false,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.copy_primary_content(cx);
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-close",
                        "×",
                        palette.accent_red,
                        false,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.close_self(win, cx);
                        }),
                    ));
            }

            root = root.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(bar),
            );
        }

        root.into_any_element()
    }

    fn render_color_sticker(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let hex_raw = if self.payload.prepared.color_hex.is_empty() {
            self.payload.item.summary.preview_text.trim().to_owned()
        } else {
            self.payload.prepared.color_hex.clone()
        };
        let fmt = self
            .payload
            .prepared
            .color_formats
            .clone()
            .unwrap_or_else(|| compute_color_formats(&hex_raw));
        let swatch_bg = parse_hex_str_hsla(&fmt.hex).unwrap_or(palette.accent_blue);
        let swatch_fg = contrasting_fg_for_hex(&fmt.hex);
        let swatch_w = (96.0 * self.scale).round().clamp(68.0, 180.0);
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());

        let hex_val = fmt.hex.clone();
        let rgb_val = fmt.rgb.clone();
        let oklch_val = fmt.oklch.clone();

        div()
            .id("pin-color-body")
            .size_full()
            .rounded(px(PIN_CARD_RADIUS - 1.0))
            .bg(palette.bg_surface)
            .p(px(12.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .w(px(swatch_w))
                    .h_full()
                    .flex_shrink_0()
                    .rounded(px(9.0))
                    .bg(swatch_bg)
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(9.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(swatch_fg)
                            .child(format!("WCAG {:.1}", fmt.vs_white.max(fmt.vs_black))),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px((12.0 * self.scale.clamp(0.85, 1.35)).round()))
                            .font_weight(FontWeight::BOLD)
                            .text_color(swatch_fg)
                            .truncate()
                            .child(fmt.hex.clone()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(if toast.is_some() {
                                        palette.accent_green
                                    } else {
                                        palette.text_primary
                                    })
                                    .truncate()
                                    .child(
                                        toast.unwrap_or_else(|| t!("pin.color_title").to_string()),
                                    ),
                            )
                            .child(
                                div()
                                    .id("pin-color-close")
                                    .cursor_pointer()
                                    .size(px(19.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| {
                                        s.bg(palette.accent_red_soft())
                                            .text_color(palette.accent_red)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .text_color(palette.text_muted)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.close_self(win, cx);
                                    }))
                                    .child("×"),
                            ),
                    )
                    .child(color_copy_row(
                        "pin-c-hex",
                        "HEX",
                        &fmt.hex,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.copy_plain_snippet(hex_val.clone(), cx);
                        }),
                    ))
                    .child(color_copy_row(
                        "pin-c-rgb",
                        "RGB",
                        &fmt.rgb,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.copy_plain_snippet(rgb_val.clone(), cx);
                        }),
                    ))
                    .child(color_copy_row(
                        "pin-c-oklch",
                        "OKLCH",
                        &fmt.oklch,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.copy_plain_snippet(oklch_val.clone(), cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_note_sticker(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let summary = &self.payload.item.summary;
        let is_code = matches!(
            summary.subtype,
            SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt | SmartSubtype::Url
        );
        let title = if !summary.alias.trim().is_empty() {
            summary.alias.trim().to_owned()
        } else if let Some(app) = &summary.source_app_name {
            format!("{app} · {}", t!("pin.note_tag"))
        } else {
            t!("pin.note_title").to_string()
        };
        let font_px = (11.0 * self.scale.clamp(0.75, 1.80)).round();
        let line_px = (font_px * 1.48).round();
        let scale_pct = (self.scale * 100.0).round() as u32;
        let opacity_pct = (self.opacity * 100.0).round() as u32;
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());

        let weak_sel = cx.weak_entity();
        let on_sel_change: crate::selectable_text::SelectionChangeCallback =
            Rc::new(move |_win, cx| {
                let _ = weak_sel.update(cx, |_, cx| cx.notify());
            });
        let selected_text = self.text_selection.borrow().selected_text();

        let body_el: AnyElement = if summary.kind == ClipKind::Files {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(self.payload.prepared.file_entries.iter().take(12).map(
                    |(path, exists)| {
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.bg_surface)
                            .font_family(mono_font_family())
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(if *exists {
                                palette.text_primary
                            } else {
                                palette.text_muted
                            })
                            .truncate()
                            .child(path.clone())
                    },
                ))
                .into_any_element()
        } else if is_code && !self.payload.prepared.code_visible.is_empty() {
            let hl = tokens_to_highlights(&self.payload.prepared.code_tokens, palette);
            div()
                .font_family(mono_font_family())
                .text_size(px(font_px))
                .line_height(px(line_px))
                .text_color(palette.text_primary)
                .child(selectable_text_element(
                    "pin-sel-code",
                    self.payload.prepared.code_visible.clone(),
                    hl,
                    Rc::clone(&self.text_selection),
                    palette.is_dark,
                    on_sel_change,
                ))
                .into_any_element()
        } else {
            let text = if self.payload.item.full_text.is_empty() {
                summary.preview_text.clone()
            } else {
                self.payload
                    .item
                    .full_text
                    .chars()
                    .take(4000)
                    .collect::<String>()
            };
            div()
                .text_size(px(font_px))
                .line_height(px(line_px))
                .text_color(palette.text_primary)
                .child(selectable_text_element(
                    "pin-sel-plain",
                    text,
                    Vec::new(),
                    Rc::clone(&self.text_selection),
                    palette.is_dark,
                    on_sel_change,
                ))
                .into_any_element()
        };

        div()
            .id("pin-note-body")
            .size_full()
            .rounded(px(PIN_CARD_RADIUS - 1.0))
            .bg(palette.bg_surface)
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .size(px(7.0))
                                    .flex_shrink_0()
                                    .rounded(px(999.0))
                                    .bg(palette.accent_blue),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(if toast.is_some() {
                                        palette.accent_green
                                    } else {
                                        palette.text_primary
                                    })
                                    .truncate()
                                    .child(toast.unwrap_or(title)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .when_some(selected_text, |el, sel_str| {
                                el.child(
                                    div()
                                        .id("pin-note-copy-sel")
                                        .cursor_pointer()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(5.5))
                                        .bg(palette.accent_blue)
                                        .hover(|s| s.bg(palette.accent_blue_hover()))
                                        .text_size(px(9.5))
                                        .line_height(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent_on_primary)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_plain_snippet(sel_str.clone(), cx);
                                        }))
                                        .child(t!("preview.copy_selection").to_string()),
                                )
                            })
                            .child(
                                div()
                                    .id("pin-note-copy")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.5))
                                    .bg(palette.accent_blue_soft)
                                    .hover(|s| s.bg(palette.accent_blue_soft_hover()))
                                    .text_size(px(9.5))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_blue)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_primary_content(cx);
                                    }))
                                    .child(t!("pin.copy").to_string()),
                            )
                            .child(
                                div()
                                    .id("pin-note-close")
                                    .cursor_pointer()
                                    .size(px(19.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| {
                                        s.bg(palette.accent_red_soft())
                                            .text_color(palette.accent_red)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .text_color(palette.text_muted)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.close_self(win, cx);
                                    }))
                                    .child("×"),
                            ),
                    ),
            )
            .child(
                div()
                    .id("pin-note-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(if is_code {
                        palette.bg_code
                    } else {
                        palette.bg_window
                    })
                    .p(px(9.0))
                    .overflow_y_scroll()
                    .child(body_el),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(9.0))
                            .line_height(px(12.0))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(t!("pin.note_hint").to_string()),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(9.0))
                            .line_height(px(12.0))
                            .text_color(palette.text_secondary)
                            .child(format!("{scale_pct}% · {opacity_pct}%")),
                    ),
            )
            .into_any_element()
    }
}

impl Render for PinStickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let (w, h) = self.visual_size();

        let card: AnyElement = match self.payload.item.summary.kind {
            ClipKind::Image => self.render_image_sticker(&palette, cx),
            ClipKind::Text | ClipKind::RichText
                if self.payload.item.summary.subtype == SmartSubtype::Color =>
            {
                self.render_color_sticker(&palette, cx)
            }
            _ => self.render_note_sticker(&palette, cx),
        };

        let is_image = self.payload.item.summary.kind == ClipKind::Image;

        div()
            .id(SharedString::from(format!(
                "pin-sticker-host-{}",
                self.payload.sticker_id
            )))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .p(px(WINDOW_SHADOW_MARGIN))
            .bg(gpui_kit::transparent_black())
            .font_family(ui_font_family())
            .child(
                div()
                    .id("pin-sticker-shell")
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(PIN_CARD_RADIUS))
                    .when(!is_image, |el| el.p(px(1.0)).bg(palette.surface_rim_bg()))
                    .shadow(palette.window_shadows())
                    .opacity(self.opacity)
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if this.hovered != *hovered {
                            this.hovered = *hovered;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_card_mouse_down))
                    .on_mouse_move(cx.listener(Self::handle_card_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_card_mouse_up))
                    .on_scroll(cx.listener(Self::handle_scroll_wheel))
                    .child(
                        div()
                            .size_full()
                            .rounded(px(if is_image {
                                PIN_CARD_RADIUS
                            } else {
                                PIN_CARD_RADIUS - 1.0
                            }))
                            .overflow_hidden()
                            .child(card),
                    ),
            )
    }
}

fn pin_stat_chip(
    label: String,
    color: gpui_kit::Hsla,
    mono: bool,
    palette: &ThemePalette,
) -> AnyElement {
    let mut el = div()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .bg(palette.bg_surface)
        .text_size(px(9.5))
        .line_height(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color);
    if mono {
        el = el.font_family(mono_font_family());
    }
    el.child(label).into_any_element()
}

fn pin_action_chip(
    id: &'static str,
    label: &str,
    color: gpui_kit::Hsla,
    mono: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut el = div()
        .id(id)
        .cursor_pointer()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .bg(palette.bg_surface)
        .hover(|s| s.bg(palette.bg_hover))
        .text_size(px(9.5))
        .line_height(px(12.0))
        .font_weight(FontWeight::BOLD)
        .text_color(color)
        .on_click(on_click);
    if mono {
        el = el.font_family(mono_font_family());
    }
    el.child(label.to_owned()).into_any_element()
}

fn color_copy_row(
    id: &'static str,
    tag: &'static str,
    value: &str,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .bg(palette.bg_window)
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(on_click)
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(9.0))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_muted)
                .child(tag),
        )
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .truncate()
                .child(value.to_owned()),
        )
        .into_any_element()
}

/// Computes window total bounds `(total_w, total_h)` including outer transparent shadow margin.
pub fn pin_window_total_size(base_w: f32, base_h: f32) -> (Pixels, Pixels) {
    let pad = WINDOW_SHADOW_MARGIN * 2.0;
    (px(base_w + pad), px(base_h + pad))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_image_base_size_preserves_aspect_ratio_and_bounds() {
        // Large 16:9 screenshot scales down within 380x320.
        let (w, h) = compute_pin_image_base_size(1920, 1080);
        assert_eq!(w, 380.0);
        assert!((h - 214.0).abs() <= 1.0);

        // Tall portrait image caps by height 320.
        let (pw, ph) = compute_pin_image_base_size(600, 1200);
        assert_eq!(ph, 320.0);
        assert_eq!(pw, 160.0);

        // Tiny icon upscales cleanly to at least 120px minimum side.
        let (tw, th) = compute_pin_image_base_size(40, 40);
        assert_eq!((tw, th), (120.0, 120.0));
    }

    #[test]
    fn pin_scale_and_opacity_step_and_clamp_strictly() {
        assert_eq!(step_pin_scale(1.0, 1.0), 1.1);
        assert_eq!(step_pin_scale(1.0, -1.0), 0.9);
        assert_eq!(step_pin_scale(PIN_SCALE_MAX, 5.0), PIN_SCALE_MAX);
        assert_eq!(step_pin_scale(PIN_SCALE_MIN, -5.0), PIN_SCALE_MIN);

        assert_eq!(step_pin_opacity(1.0, -1.0), 0.9);
        assert_eq!(step_pin_opacity(PIN_OPACITY_MIN, -3.0), PIN_OPACITY_MIN);
        assert_eq!(step_pin_opacity(PIN_OPACITY_MAX, 3.0), PIN_OPACITY_MAX);
    }

    #[test]
    fn cascade_offsets_stagger_multiple_stickers() {
        assert_eq!(next_cascade_offset(0), (0.0, 0.0));
        assert_eq!(next_cascade_offset(1), (28.0, 28.0));
        assert_eq!(next_cascade_offset(6), (0.0, 0.0));
    }
}
