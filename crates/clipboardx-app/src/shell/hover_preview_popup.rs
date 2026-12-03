use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipboardx_core::service::format_bytes;
use clipboardx_model::{AppConfig, ClipItem, ClipKind, SmartSubtype, VaultEntry};
use clipboardx_platform::{
    open_external_url, reveal_file_in_os, set_hover_preview_resize_dragging,
    update_hover_preview_card_height,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, CursorStyle, FontWeight, Image, ImageSource, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Render, SharedString, Task, Window, div, img, px,
};
use rust_i18n::t;

use crate::history::preview::{
    PreparedPreview, compute_color_formats, format_relative_time, format_unix_timestamp,
    parse_url_parts, tokens_to_highlights,
};
use crate::selectable_text::{
    SelectionChangeCallback, TextSelectionState, selectable_text_element,
};
use crate::shell::WINDOW_SHADOW_MARGIN;
use crate::state::AppRuntime;
use crate::theme::{
    MotionSpec, ThemePalette, ThemeSignature, contrasting_fg_for_hex, ease_out_expo_cubic,
    lerp_f32, mono_font_family, parse_hex_str_hsla, ui_font_family, ui_weight_bold,
};

/// Fixed outer visual canvas size of the pooled hover preview window (`340 × 560`).
/// Keeping the host canvas constant at the max resizable height (`560px`) avoids DXGI
/// `ResizeBuffers` swapchain churn during hover scrubbing and bottom-handle height resizing,
/// while exterior areas remain transparent and pass through OS hit-tests.
pub const HOVER_POPUP_CANVAS_WIDTH: f32 = 340.0;
pub const HOVER_POPUP_CANVAS_HEIGHT: f32 = AppConfig::HOVER_PREVIEW_HEIGHT_MAX as f32;
pub const HOVER_RESIZE_MIN_HEIGHT: f32 = AppConfig::HOVER_PREVIEW_HEIGHT_MIN as f32;
pub const HOVER_RESIZE_MAX_HEIGHT: f32 = AppConfig::HOVER_PREVIEW_HEIGHT_MAX as f32;

/// Pure-image full-bleed preview bounds when no OCR strip is attached.
pub const HOVER_IMG_MAX_WIDTH: f32 = 260.0;
pub const HOVER_IMG_MAX_HEIGHT: f32 = 180.0;
pub const HOVER_IMG_MIN_SIDE: f32 = 36.0;

pub const HOVER_CARD_RADIUS: f32 = 12.0;
pub const HOVER_CARD_GAP: f32 = 8.0;

/// Exact logical dimensions of the active rounded preview card inside the `340 × 268` canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverCardGeometry {
    pub card_w: f32,
    pub card_h: f32,
}

/// Computes aspect-preserving dimensions for full-bleed image-only hover preview cards.
pub fn compute_hover_image_geometry(orig_w: u32, orig_h: u32) -> HoverCardGeometry {
    let w = orig_w.max(1) as f32;
    let h = orig_h.max(1) as f32;
    let scale = (HOVER_IMG_MAX_WIDTH / w).min(HOVER_IMG_MAX_HEIGHT / h);
    let fitted_w = (w * scale)
        .round()
        .clamp(HOVER_IMG_MIN_SIDE, HOVER_IMG_MAX_WIDTH);
    let fitted_h = (h * scale)
        .round()
        .clamp(HOVER_IMG_MIN_SIDE, HOVER_IMG_MAX_HEIGHT);
    HoverCardGeometry {
        card_w: fitted_w,
        card_h: fitted_h,
    }
}

/// Computes the adaptive card dimensions for any clipboard item or unlocked vault entry.
pub fn compute_spec_geometry(content: &HoverPreviewContent) -> HoverCardGeometry {
    match content {
        HoverPreviewContent::Clip {
            item,
            prepared,
            image,
            image_orig_dims,
        } => match item.summary.kind {
            ClipKind::Image => {
                if item.summary.ocr_text.trim().is_empty() {
                    let (w, h) = *image_orig_dims;
                    compute_hover_image_geometry(w, h)
                } else {
                    HoverCardGeometry {
                        card_w: 308.0,
                        card_h: 240.0,
                    }
                }
            }
            ClipKind::Files => {
                let rows = prepared.file_entries.len().clamp(1, 5) as f32;
                let h = (60.0 + rows * 31.0).clamp(104.0, 240.0);
                HoverCardGeometry {
                    card_w: 320.0,
                    card_h: h,
                }
            }
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Color => HoverCardGeometry {
                    card_w: 296.0,
                    card_h: 186.0,
                },
                SmartSubtype::Url => {
                    let param_rows = prepared
                        .url_parts
                        .as_ref()
                        .map_or(0, |p| p.params.len())
                        .min(4) as f32;
                    let h = if param_rows == 0.0 {
                        136.0
                    } else {
                        (144.0 + param_rows * 26.0).clamp(172.0, 252.0)
                    };
                    HoverCardGeometry {
                        card_w: 320.0,
                        card_h: h,
                    }
                }
                SmartSubtype::Jwt => HoverCardGeometry {
                    card_w: 332.0,
                    card_h: 236.0,
                },
                SmartSubtype::Timestamp => HoverCardGeometry {
                    card_w: 308.0,
                    card_h: 176.0,
                },
                SmartSubtype::Base64 => {
                    if image.is_some() {
                        HoverCardGeometry {
                            card_w: 280.0,
                            card_h: 204.0,
                        }
                    } else {
                        HoverCardGeometry {
                            card_w: 320.0,
                            card_h: 196.0,
                        }
                    }
                }
                SmartSubtype::Json | SmartSubtype::Code => {
                    let lines = prepared.code_total_lines.clamp(3, 11) as f32;
                    let h = (70.0 + lines * 16.5).round().clamp(120.0, 262.0);
                    HoverCardGeometry {
                        card_w: 340.0,
                        card_h: h,
                    }
                }
                SmartSubtype::Plain => {
                    let est_wrapped = (prepared.char_count / 28).max(prepared.line_count);
                    let lines = est_wrapped.clamp(2, 10) as f32;
                    let rtf_extra = if item.summary.kind == ClipKind::RichText {
                        6.0
                    } else {
                        0.0
                    };
                    let h = (66.0 + lines * 18.0 + rtf_extra)
                        .round()
                        .clamp(104.0, 252.0);
                    HoverCardGeometry {
                        card_w: 320.0,
                        card_h: h,
                    }
                }
            },
        },
        HoverPreviewContent::Vault(entry) => {
            let has_note = !entry.note.trim().is_empty();
            HoverCardGeometry {
                card_w: 296.0,
                card_h: if has_note { 178.0 } else { 148.0 },
            }
        }
    }
}

/// Returns `true` when this hover preview card renders a structured card with a resizable
/// bottom drag handle (everything except pure full-bleed image-only cards).
pub fn is_hover_content_resizable(content: &HoverPreviewContent) -> bool {
    !matches!(
        content,
        HoverPreviewContent::Clip { item, .. }
            if item.summary.kind == ClipKind::Image && item.summary.ocr_text.trim().is_empty()
    )
}

/// Computes hover card dimensions applying the user's persisted custom height (`160..=560px`)
/// to structured preview cards while keeping pure image cards strictly aspect-preserving.
pub fn compute_spec_geometry_with_custom_height(
    content: &HoverPreviewContent,
    custom_height: Option<f32>,
) -> HoverCardGeometry {
    let mut geom = compute_spec_geometry(content);
    if is_hover_content_resizable(content)
        && let Some(h) = custom_height
    {
        geom.card_h = h.round().clamp(HOVER_RESIZE_MIN_HEIGHT, HOVER_RESIZE_MAX_HEIGHT);
    }
    geom
}

/// Content variant displayed inside the smart dual-state hover preview popup.
#[derive(Clone)]
pub enum HoverPreviewContent {
    Clip {
        item: Rc<ClipItem>,
        prepared: Rc<PreparedPreview>,
        image: Option<Arc<Image>>,
        image_orig_dims: (u32, u32),
    },
    Vault(Rc<VaultEntry>),
}

/// Complete render specification passed to `HoverPreviewPopupView`.
#[derive(Clone)]
pub struct HoverPreviewSpec {
    pub content: HoverPreviewContent,
    pub geometry: HoverCardGeometry,
    pub opened_on_left: bool,
}

/// Borderless, non-activating (`WS_EX_NOACTIVATE` + `MA_NOACTIVATE`) smart hover preview window:
/// - Zero focus steal when glancing or scrubbing rows via mouse / `Up` / `Down` keys;
/// - Supports moving the pointer across the `8px` bridge into the card to scroll long text/code
///   and one-click copy formatted snippets, color codes, URL params, timestamps, or OCR text.
pub struct HoverPreviewPopupView {
    runtime: Rc<AppRuntime>,
    spec: HoverPreviewSpec,
    cached_theme_sig: ThemeSignature,
    cached_palette: ThemePalette,
    entrance_started_at: Option<Instant>,
    pointer_inside: bool,
    resizing_height: Option<(f32, f32)>,
    last_resize_handle_click_at: Option<Instant>,
    text_selection: Rc<RefCell<TextSelectionState>>,
    copied_feedback: Option<(SharedString, Instant)>,
    feedback_clear_task: Option<Task<()>>,
}

impl HoverPreviewPopupView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        spec: HoverPreviewSpec,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let theme_sig = ThemeSignature::from_config(&cfg, window.appearance());
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        cx.notify();
        Self {
            runtime,
            spec,
            cached_theme_sig: theme_sig,
            cached_palette: palette,
            entrance_started_at: Some(Instant::now()),
            pointer_inside: false,
            resizing_height: None,
            last_resize_handle_click_at: None,
            text_selection: Rc::new(RefCell::new(TextSelectionState::default())),
            copied_feedback: None,
            feedback_clear_task: None,
        }
    }

    pub fn update_spec(
        &mut self,
        spec: HoverPreviewSpec,
        animate_entrance: bool,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        let cfg = self.runtime.snapshot_config();
        let next_sig = ThemeSignature::from_config(&cfg, window.appearance());
        if next_sig != self.cached_theme_sig {
            self.cached_theme_sig = next_sig;
            self.cached_palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        }
        self.spec = spec;
        self.resizing_height = None;
        set_hover_preview_resize_dragging(false);
        self.text_selection.borrow_mut().clear();
        self.copied_feedback = None;
        self.feedback_clear_task = None;
        if animate_entrance {
            self.entrance_started_at = Some(Instant::now());
        } else {
            self.entrance_started_at = None;
        }
        cx.notify();
    }

    #[cfg(target_os = "windows")]
    pub fn set_opened_on_left(&mut self, on_left: bool, cx: &mut Context<'_, Self>) {
        if self.spec.opened_on_left != on_left {
            self.spec.opened_on_left = on_left;
            cx.notify();
        }
    }

    pub fn is_pointer_inside(&self) -> bool {
        self.pointer_inside || self.is_interacting()
    }

    pub fn is_interacting(&self) -> bool {
        self.resizing_height.is_some() || self.text_selection.borrow().is_dragging()
    }

    pub fn copy_active_selection(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some(selected) = self.text_selection.borrow().selected_text() else {
            return false;
        };
        self.copy_text_with_feedback("hov-copy-selection", selected, cx);
        true
    }

    pub fn clear_pointer_inside(&mut self) {
        self.pointer_inside = false;
        self.resizing_height = None;
        self.text_selection.borrow_mut().finish_drag();
        set_hover_preview_resize_dragging(false);
    }

    fn selection_change_cb(&self, cx: &Context<'_, Self>) -> SelectionChangeCallback {
        let weak = cx.weak_entity();
        Rc::new(move |_win, cx| {
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
    }

    fn copy_text_with_feedback(
        &mut self,
        key: impl Into<SharedString>,
        text: String,
        cx: &mut Context<'_, Self>,
    ) {
        let _ = self.runtime.copy_text_silently(text);
        let key_shared: SharedString = key.into();
        self.copied_feedback = Some((key_shared, Instant::now()));
        cx.notify();

        self.feedback_clear_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1550))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(1500))
                {
                    view.copied_feedback = None;
                    cx.notify();
                }
            });
        }));
    }

    fn active_copied_key(&mut self) -> Option<SharedString> {
        if let Some((key, at)) = &self.copied_feedback {
            if at.elapsed() < Duration::from_millis(1500) {
                return Some(key.clone());
            }
            self.copied_feedback = None;
        }
        None
    }

    fn render_card_interior(
        &mut self,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        match &self.spec.content.clone() {
            HoverPreviewContent::Clip {
                item,
                prepared,
                image,
                image_orig_dims,
            } => {
                // Full-bleed borderless image card when there is no OCR text.
                if item.summary.kind == ClipKind::Image && item.summary.ocr_text.trim().is_empty() {
                    if let Some(decoded) = image {
                        return img(ImageSource::Image(Arc::clone(decoded)))
                            .size_full()
                            .rounded(px(HOVER_CARD_RADIUS))
                            .object_fit(ObjectFit::Cover)
                            .into_any_element();
                    }
                    let (w, h) = *image_orig_dims;
                    return div()
                        .size_full()
                        .rounded(px(HOVER_CARD_RADIUS))
                        .bg(palette.bg_surface)
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child(format!("PNG {w} × {h}"))
                        .into_any_element();
                }

                self.render_structured_clip_card(
                    item,
                    prepared,
                    image.clone(),
                    *image_orig_dims,
                    copied_key,
                    palette,
                    cx,
                )
            }
            HoverPreviewContent::Vault(entry) => {
                self.render_vault_hover_card(entry, copied_key, palette, cx)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_structured_clip_card(
        &mut self,
        item: &ClipItem,
        prep: &PreparedPreview,
        image: Option<Arc<Image>>,
        image_orig_dims: (u32, u32),
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let summary = &item.summary;
        let source = summary.source_app_name.as_deref().unwrap_or("System");
        let alias_trimmed = summary.alias.trim();
        let has_alias = !alias_trimmed.is_empty();
        let time_str = format_relative_time(summary.updated_at_ms);

        let (kind_label, dot_color) = match summary.kind {
            ClipKind::Image => (t!("filter.image").to_string(), palette.accent_purple),
            ClipKind::Files => (t!("filter.files").to_string(), palette.text_secondary),
            ClipKind::Text | ClipKind::RichText => match summary.subtype {
                SmartSubtype::Color => (t!("filter.color").to_string(), palette.accent_blue),
                SmartSubtype::Url => ("URL".to_owned(), palette.accent_blue),
                SmartSubtype::Jwt => ("JWT".to_owned(), palette.accent_amber),
                SmartSubtype::Json => ("JSON".to_owned(), palette.accent_green),
                SmartSubtype::Code => (
                    summary
                        .detected_lang
                        .as_deref()
                        .unwrap_or("CODE")
                        .to_uppercase(),
                    palette.accent_purple,
                ),
                SmartSubtype::Timestamp => ("TIMESTAMP".to_owned(), palette.accent_amber),
                SmartSubtype::Base64 => ("BASE64".to_owned(), palette.accent_purple),
                SmartSubtype::Plain => {
                    if summary.kind == ClipKind::RichText {
                        ("RTF".to_owned(), palette.accent_blue)
                    } else {
                        (t!("filter.text").to_string(), palette.accent_blue)
                    }
                }
            },
        };

        let metric = match summary.kind {
            ClipKind::Image => {
                let (w, h) = image_orig_dims;
                if w > 0 && h > 0 {
                    format!("{w}×{h}")
                } else {
                    format_bytes(summary.byte_size)
                }
            }
            ClipKind::Files => format!("{} 项", prep.file_entries.len()),
            ClipKind::Text | ClipKind::RichText => match summary.subtype {
                SmartSubtype::Color => String::new(),
                SmartSubtype::Json | SmartSubtype::Code => {
                    format!("{} 行 · {} ch", prep.code_total_lines, prep.char_count)
                }
                _ => format!("{} 行 · {} ch", prep.line_count, prep.char_count),
            },
        };

        let selected_text = self.text_selection.borrow().selected_text();
        let sel_copied = copied_key == Some("hov-copy-selection");
        let selection_chip: Option<AnyElement> = if selected_text.is_some() || sel_copied {
            let payload = selected_text.unwrap_or_default();
            Some(
                div()
                    .id("hov-copy-selection")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(6.5))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(if sel_copied {
                        palette.accent_green_soft
                    } else {
                        palette.accent_blue_soft
                    })
                    .hover(|s| {
                        if sel_copied {
                            s
                        } else {
                            s.bg(palette.accent_blue_soft_hover())
                        }
                    })
                    .text_size(px(9.5))
                    .line_height(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if sel_copied {
                        palette.accent_green
                    } else {
                        palette.accent_blue
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if !payload.is_empty() {
                            this.copy_text_with_feedback(
                                "hov-copy-selection",
                                payload.clone(),
                                cx,
                            );
                        }
                    }))
                    .child(if sel_copied {
                        format!("{} ✓", t!("preview.copied"))
                    } else {
                        t!("preview.copy_selection").to_string()
                    })
                    .into_any_element(),
            )
        } else {
            None
        };
        let header_action = self.render_header_chip(item, prep, copied_key, palette, cx);
        let body =
            self.render_clip_body(item, prep, image, image_orig_dims, copied_key, palette, cx);

        div()
            .size_full()
            .rounded(px(HOVER_CARD_RADIUS))
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .pt(px(10.0))
            .px(px(11.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(7.0))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(6.5))
                                    .rounded(px(999.0))
                                    .flex_shrink_0()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(14.0))
                                    .font_weight(if has_alias {
                                        ui_weight_bold()
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(if has_alias {
                                        alias_trimmed.to_owned()
                                    } else {
                                        kind_label
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(if metric.is_empty() {
                                        format!("· {source} · {time_str}")
                                    } else {
                                        format!("· {source} · {metric}")
                                    }),
                            ),
                    )
                    .when_some(selection_chip, |el, chip| el.child(chip))
                    .when_some(header_action, |el, chip| el.child(chip)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(body),
            )
            .into_any_element()
    }

    fn render_header_chip(
        &self,
        item: &ClipItem,
        prep: &PreparedPreview,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        match item.summary.kind {
            ClipKind::Image => {
                let ocr = item.summary.ocr_text.trim().to_owned();
                if ocr.is_empty() {
                    return None;
                }
                Some(self.copy_micro_chip(
                    "hov-copy-ocr",
                    &t!("preview.ocr_copy"),
                    ocr,
                    copied_key,
                    palette,
                    cx,
                ))
            }
            ClipKind::Files => None,
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Json | SmartSubtype::Code => {
                    let label = if item.summary.subtype == SmartSubtype::Json {
                        t!("preview.copy_formatted").to_string()
                    } else {
                        t!("preview.copy").to_string()
                    };
                    Some(self.copy_micro_chip(
                        "hov-copy-code",
                        &label,
                        prep.code_formatted.clone(),
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Url => {
                    let raw_url = item.full_text.trim().to_owned();
                    let clean_chip = self.copy_micro_chip(
                        "hov-copy-clean-url",
                        &t!("url.copy_clean"),
                        prep.url_clean.clone(),
                        copied_key,
                        palette,
                        cx,
                    );
                    Some(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(clean_chip)
                            .child(
                                div()
                                    .id("hov-open-url")
                                    .cursor_pointer()
                                    .px(px(6.5))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(palette.accent_blue_soft)
                                    .hover(|s| s.bg(palette.accent_blue_soft_hover()))
                                    .text_size(px(9.5))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_blue)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = open_external_url(&raw_url);
                                    })
                                    .child(t!("url.open_browser").to_string()),
                            )
                            .into_any_element(),
                    )
                }
                SmartSubtype::Jwt => {
                    let payload = prep
                        .jwt_parts
                        .as_ref()
                        .map(|p| p.payload.clone())
                        .unwrap_or_default();
                    Some(self.copy_micro_chip(
                        "hov-copy-jwt",
                        &t!("preview.copy_json"),
                        payload,
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Base64 => {
                    let decoded = prep.base64_decoded_full.clone()?;
                    Some(self.copy_micro_chip(
                        "hov-copy-b64",
                        &t!("preview.copy_decoded"),
                        decoded,
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Plain => {
                    let label = if item.summary.kind == ClipKind::RichText {
                        t!("footer.paste_plain").to_string()
                    } else {
                        t!("preview.copy").to_string()
                    };
                    Some(self.copy_micro_chip(
                        "hov-copy-plain",
                        &label,
                        item.full_text.clone(),
                        copied_key,
                        palette,
                        cx,
                    ))
                }
                SmartSubtype::Color | SmartSubtype::Timestamp => None,
            },
        }
    }

    fn copy_micro_chip(
        &self,
        id: &'static str,
        label: &str,
        payload: String,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_copied = copied_key == Some(id);
        div()
            .id(id)
            .cursor_pointer()
            .flex_shrink_0()
            .px(px(6.5))
            .py(px(2.0))
            .rounded(px(5.0))
            .bg(if is_copied {
                palette.accent_green_soft
            } else {
                palette.bg_elevated
            })
            .hover(|s| if is_copied { s } else { s.bg(palette.bg_hover) })
            .text_size(px(9.5))
            .line_height(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if is_copied {
                palette.accent_green
            } else {
                palette.text_secondary
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.copy_text_with_feedback(id, payload.clone(), cx);
            }))
            .child(if is_copied {
                format!("{} ✓", t!("preview.copied"))
            } else {
                label.to_owned()
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_clip_body(
        &self,
        item: &ClipItem,
        prep: &PreparedPreview,
        image: Option<Arc<Image>>,
        image_orig_dims: (u32, u32),
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        match item.summary.kind {
            ClipKind::Image => {
                let (w, h) = image_orig_dims;
                let ocr_text = item.summary.ocr_text.trim().to_owned();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .p(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(if let Some(decoded) = image {
                                img(ImageSource::Image(decoded))
                                    .max_w_full()
                                    .max_h(px(116.0))
                                    .rounded(px(6.0))
                                    .object_fit(ObjectFit::Contain)
                                    .into_any_element()
                            } else {
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child(format!("PNG {w} × {h}"))
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .id("hover-img-ocr-scroll")
                            .w_full()
                            .flex_1()
                            .min_h(px(64.0))
                            .rounded(px(7.0))
                            .bg(palette.bg_code)
                            .px(px(8.0))
                            .py(px(6.0))
                            .overflow_y_scroll()
                            .text_size(px(10.5))
                            .line_height(px(15.0))
                            .text_color(palette.text_primary)
                            .child(selectable_text_element(
                                "hover-sel-ocr",
                                ocr_text,
                                Vec::new(),
                                Rc::clone(&self.text_selection),
                                palette.is_dark,
                                self.selection_change_cb(cx),
                            )),
                    )
                    .into_any_element()
            }
            ClipKind::Files => {
                let mut list = div()
                    .id("hover-files-scroll")
                    .size_full()
                    .rounded(px(8.0))
                    .bg(palette.bg_code)
                    .p(px(6.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for (idx, (path, exists)) in prep.file_entries.iter().enumerate() {
                    let exists = *exists;
                    let row_id = SharedString::from(format!("hov-file-{idx}"));
                    let row_id_click = row_id.clone();
                    let is_copied = copied_key == Some(row_id.as_ref());
                    let path_copy = path.clone();
                    let path_reveal = path.clone();
                    list = list.child(
                        div()
                            .id(row_id)
                            .cursor_pointer()
                            .w_full()
                            .flex_shrink_0()
                            .rounded(px(6.0))
                            .bg(if is_copied {
                                palette.accent_green_soft
                            } else {
                                palette.bg_elevated
                            })
                            .hover(|s| if is_copied { s } else { s.bg(palette.bg_hover) })
                            .px(px(7.0))
                            .py(px(4.5))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.copy_text_with_feedback(
                                    row_id_click.clone(),
                                    path_copy.clone(),
                                    cx,
                                );
                            }))
                            .child(div().size(px(5.5)).rounded(px(999.0)).flex_shrink_0().bg(
                                if exists {
                                    palette.accent_green
                                } else {
                                    palette.text_muted
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .text_color(if exists {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .truncate()
                                    .child(path.clone()),
                            )
                            .when(is_copied, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent_green)
                                        .child("✓"),
                                )
                            })
                            .when(exists && !is_copied, |el| {
                                el.child(
                                    div()
                                        .id(SharedString::from(format!("hov-reveal-{idx}")))
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .px(px(5.5))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(palette.bg_surface)
                                        .hover(|s| {
                                            s.bg(palette.accent_blue_soft)
                                                .text_color(palette.accent_blue)
                                        })
                                        .text_size(px(9.0))
                                        .line_height(px(12.0))
                                        .text_color(palette.text_secondary)
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = reveal_file_in_os(&path_reveal);
                                        })
                                        .child(t!("preview.reveal_file").to_string()),
                                )
                            }),
                    );
                }
                list.into_any_element()
            }
            ClipKind::Text | ClipKind::RichText => match item.summary.subtype {
                SmartSubtype::Color => {
                    let hex_str = &prep.color_hex;
                    let swatch_bg = parse_hex_str_hsla(hex_str).unwrap_or(palette.accent_blue);
                    let swatch_fg = contrasting_fg_for_hex(hex_str);
                    let info = prep
                        .color_formats
                        .clone()
                        .unwrap_or_else(|| compute_color_formats(hex_str));
                    let best_ratio = info.vs_white.max(info.vs_black);
                    let wcag = format!("WCAG {:.1}:1", best_ratio);

                    let rows = [
                        ("HEX", info.hex.clone()),
                        ("RGB", info.rgb),
                        ("HSL", info.hsl),
                        ("OKLCH", info.oklch),
                    ];
                    let mut list = div().w_full().flex().flex_col().gap(px(2.5));
                    for (idx, (k, v)) in rows.into_iter().enumerate() {
                        let key_id = SharedString::from(format!("hov-clr-{idx}"));
                        let key_click = key_id.clone();
                        let is_copied = copied_key == Some(key_id.as_ref());
                        let v_copy = v.clone();
                        list = list.child(
                            div()
                                .id(key_id)
                                .cursor_pointer()
                                .w_full()
                                .h(px(22.0))
                                .rounded(px(5.5))
                                .bg(if is_copied {
                                    palette.accent_green_soft
                                } else {
                                    palette.bg_code
                                })
                                .hover(|s| {
                                    if is_copied {
                                        s
                                    } else {
                                        s.bg(palette.bg_elevated)
                                    }
                                })
                                .px(px(8.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        key_click.clone(),
                                        v_copy.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .w(px(36.0))
                                        .flex_shrink_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_muted)
                                        .child(k),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(v),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .text_color(if is_copied {
                                            palette.accent_green
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(if is_copied {
                                            format!("{} ✓", t!("preview.copied"))
                                        } else {
                                            t!("preview.copy").to_string()
                                        }),
                                ),
                        );
                    }

                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w_full()
                                .h(px(46.0))
                                .flex_shrink_0()
                                .rounded(px(8.0))
                                .bg(swatch_bg)
                                .px(px(10.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(swatch_fg)
                                        .child(info.hex),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(gpui_kit::hsla(
                                            swatch_fg.h,
                                            swatch_fg.s,
                                            swatch_fg.l,
                                            0.2,
                                        ))
                                        .font_family(mono_font_family())
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(swatch_fg)
                                        .child(wcag),
                                ),
                        )
                        .child(list)
                        .into_any_element()
                }
                SmartSubtype::Url => {
                    let raw_url = item.full_text.trim();
                    let parsed = prep
                        .url_parts
                        .clone()
                        .unwrap_or_else(|| parse_url_parts(raw_url));
                    let mut param_rows = div().w_full().flex().flex_col().gap(px(3.5));
                    for (idx, (k, v)) in parsed.params.iter().enumerate() {
                        let key_id = SharedString::from(format!("hov-url-p-{idx}"));
                        let key_click = key_id.clone();
                        let is_copied = copied_key == Some(key_id.as_ref());
                        let v_copy = v.clone();
                        let is_tracking = k.starts_with("utm_")
                            || matches!(
                                k.to_ascii_lowercase().as_str(),
                                "fbclid" | "gclid" | "spm" | "ref" | "igshid"
                            );
                        param_rows = param_rows.child(
                            div()
                                .id(key_id)
                                .cursor_pointer()
                                .w_full()
                                .flex_shrink_0()
                                .rounded(px(6.0))
                                .bg(if is_copied {
                                    palette.accent_green_soft
                                } else {
                                    palette.bg_elevated
                                })
                                .hover(|s| if is_copied { s } else { s.bg(palette.bg_hover) })
                                .px(px(8.0))
                                .py(px(4.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        key_click.clone(),
                                        v_copy.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(if is_tracking {
                                            palette.accent_amber
                                        } else {
                                            palette.accent_blue
                                        })
                                        .child(k.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.0))
                                        .text_color(if is_copied {
                                            palette.accent_green
                                        } else {
                                            palette.text_primary
                                        })
                                        .truncate()
                                        .text_right()
                                        .child(if is_copied {
                                            format!("{} ✓", t!("preview.copied"))
                                        } else {
                                            v.clone()
                                        }),
                                ),
                        );
                    }

                    div()
                        .id("hover-url-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w_full()
                                .flex_shrink_0()
                                .rounded(px(8.0))
                                .bg(palette.bg_code)
                                .px(px(9.0))
                                .py(px(7.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(palette.accent_blue_soft)
                                                .font_family(mono_font_family())
                                                .text_size(px(8.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(palette.accent_blue)
                                                .child(parsed.scheme.to_uppercase()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono_font_family())
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(parsed.host),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .line_height(px(15.0))
                                        .text_color(palette.text_secondary)
                                        .child(selectable_text_element(
                                            "hover-sel-url",
                                            prep.url_truncated.clone(),
                                            Vec::new(),
                                            Rc::clone(&self.text_selection),
                                            palette.is_dark,
                                            self.selection_change_cb(cx),
                                        )),
                                ),
                        )
                        .when(!parsed.params.is_empty(), |el| el.child(param_rows))
                        .into_any_element()
                }
                SmartSubtype::Jwt => {
                    let Some(decoded) = prep.jwt_parts.as_ref() else {
                        return div().into_any_element();
                    };
                    let payload_vis = prep.jwt_payload_vis.clone();
                    let payload_hl = tokens_to_highlights(&prep.jwt_payload_tokens, palette);
                    let status_text = match decoded.is_expired {
                        Some(false) => ("● 有效", palette.accent_green),
                        Some(true) => ("● 已过期", palette.accent_red),
                        None => ("Claims", palette.text_muted),
                    };

                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w_full()
                                .flex_shrink_0()
                                .rounded(px(6.5))
                                .bg(palette.bg_code)
                                .px(px(8.0))
                                .py(px(4.5))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.0))
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(format!(
                                            "{} · {}",
                                            decoded.alg, prep.jwt_header_compact
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_text.1)
                                        .child(status_text.0),
                                ),
                        )
                        .child(
                            div()
                                .id("hover-jwt-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .rounded(px(8.0))
                                .bg(palette.bg_code)
                                .px(px(9.0))
                                .py(px(7.0))
                                .overflow_y_scroll()
                                .font_family(mono_font_family())
                                .text_size(px(10.5))
                                .line_height(px(15.0))
                                .text_color(palette.text_primary)
                                .child(selectable_text_element(
                                    "hover-sel-jwt",
                                    payload_vis,
                                    payload_hl,
                                    Rc::clone(&self.text_selection),
                                    palette.is_dark,
                                    self.selection_change_cb(cx),
                                )),
                        )
                        .into_any_element()
                }
                SmartSubtype::Timestamp => {
                    let info = prep
                        .timestamp_formats
                        .clone()
                        .unwrap_or_else(|| format_unix_timestamp(item.full_text.trim()));
                    let rows = [
                        (t!("preview.local_time").to_string(), info.iso_local),
                        ("UTC".to_owned(), info.iso_utc),
                        ("Sec".to_owned(), info.seconds),
                        ("Ms".to_owned(), info.millis),
                    ];
                    let mut list = div().size_full().flex().flex_col().gap(px(4.0));
                    for (idx, (k, v)) in rows.into_iter().enumerate() {
                        let key_id = SharedString::from(format!("hov-ts-{idx}"));
                        let key_click = key_id.clone();
                        let is_copied = copied_key == Some(key_id.as_ref());
                        let v_copy = v.clone();
                        list = list.child(
                            div()
                                .id(key_id)
                                .cursor_pointer()
                                .w_full()
                                .h(px(29.0))
                                .rounded(px(6.5))
                                .bg(if is_copied {
                                    palette.accent_green_soft
                                } else {
                                    palette.bg_code
                                })
                                .hover(|s| {
                                    if is_copied {
                                        s
                                    } else {
                                        s.bg(palette.bg_elevated)
                                    }
                                })
                                .px(px(9.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text_with_feedback(
                                        key_click.clone(),
                                        v_copy.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_muted)
                                        .child(k),
                                )
                                .child(
                                    div()
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .text_color(if is_copied {
                                            palette.accent_green
                                        } else {
                                            palette.text_primary
                                        })
                                        .child(if is_copied {
                                            format!("{} ✓", t!("preview.copied"))
                                        } else {
                                            v
                                        }),
                                ),
                        );
                    }
                    list.into_any_element()
                }
                SmartSubtype::Base64 => {
                    if let Some(decoded_img) = image {
                        return div()
                            .size_full()
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .p(px(8.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                img(ImageSource::Image(decoded_img))
                                    .max_w_full()
                                    .max_h(px(148.0))
                                    .rounded(px(6.0))
                                    .object_fit(ObjectFit::Contain),
                            )
                            .into_any_element();
                    }
                    div()
                        .id("hover-b64-scroll")
                        .size_full()
                        .rounded(px(8.0))
                        .bg(palette.bg_code)
                        .px(px(9.0))
                        .py(px(7.0))
                        .overflow_y_scroll()
                        .font_family(mono_font_family())
                        .text_size(px(10.5))
                        .line_height(px(15.0))
                        .text_color(palette.text_primary)
                        .child(selectable_text_element(
                            "hover-sel-b64",
                            prep.base64_decoded_truncated.clone(),
                            Vec::new(),
                            Rc::clone(&self.text_selection),
                            palette.is_dark,
                            self.selection_change_cb(cx),
                        ))
                        .into_any_element()
                }
                SmartSubtype::Json | SmartSubtype::Code => {
                    let visible = prep.code_visible.clone();
                    let line_numbers = prep.code_line_numbers.clone();
                    let gutter_w = prep.code_gutter_width;
                    let highlights = tokens_to_highlights(&prep.code_tokens, palette);

                    div()
                        .id("hover-code-scroll")
                        .size_full()
                        .rounded(px(8.0))
                        .bg(palette.bg_code)
                        .px(px(9.0))
                        .py(px(8.0))
                        .overflow_y_scroll()
                        .flex()
                        .items_start()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(gutter_w))
                                .flex_shrink_0()
                                .font_family(mono_font_family())
                                .text_size(px(9.5))
                                .line_height(px(15.5))
                                .text_color(palette.text_muted)
                                .text_right()
                                .child(line_numbers),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono_font_family())
                                .text_size(px(10.5))
                                .line_height(px(15.5))
                                .text_color(palette.text_primary)
                                .child(selectable_text_element(
                                    "hover-sel-code",
                                    visible,
                                    highlights,
                                    Rc::clone(&self.text_selection),
                                    palette.is_dark,
                                    self.selection_change_cb(cx),
                                )),
                        )
                        .into_any_element()
                }
                SmartSubtype::Plain => div()
                    .id("hover-plain-scroll")
                    .size_full()
                    .rounded(px(8.0))
                    .bg(palette.bg_code)
                    .px(px(10.0))
                    .py(px(8.0))
                    .overflow_y_scroll()
                    .text_size(px(11.5))
                    .line_height(px(17.5))
                    .text_color(palette.text_primary)
                    .child(selectable_text_element(
                        "hover-sel-plain",
                        prep.plain_truncated.clone(),
                        Vec::new(),
                        Rc::clone(&self.text_selection),
                        palette.is_dark,
                        self.selection_change_cb(cx),
                    ))
                    .into_any_element(),
            },
        }
    }

    fn render_vault_hover_card(
        &self,
        entry: &VaultEntry,
        copied_key: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let user_copy_chip = self.copy_micro_chip(
            "hov-vault-user",
            &t!("preview.copy"),
            entry.username.clone(),
            copied_key,
            palette,
            cx,
        );
        let note_trimmed = entry.note.trim();
        let seq_text = if entry.auto_submit {
            "User → Tab → Pass → Enter"
        } else {
            "User → Tab → Pass"
        };

        div()
            .size_full()
            .rounded(px(HOVER_CARD_RADIUS))
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .pt(px(10.0))
            .px(px(11.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.5))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded(px(999.0))
                                    .flex_shrink_0()
                                    .bg(palette.accent_amber),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(entry.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .bg(palette.accent_amber_soft)
                            .font_family(mono_font_family())
                            .text_size(px(9.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.accent_amber)
                            .child("VAULT"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(7.5))
                    .bg(palette.bg_code)
                    .px(px(9.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .text_color(palette.text_primary)
                            .truncate()
                            .child(entry.username.clone()),
                    )
                    .child(user_copy_chip),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(7.5))
                    .bg(palette.bg_code)
                    .px(px(9.0))
                    .py(px(5.5))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child("••••••••••••"),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(9.5))
                            .text_color(palette.accent_blue)
                            .child(seq_text),
                    ),
            )
            .when(!note_trimmed.is_empty(), |el| {
                el.child(
                    div()
                        .w_full()
                        .px(px(2.0))
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(note_trimmed.to_owned()),
                )
            })
            .into_any_element()
    }
}

impl Render for HoverPreviewPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.cached_palette.clone();
        let geom = self.spec.geometry;
        let copied_key = self.active_copied_key();

        let p = if let Some(started_at) = self.entrance_started_at {
            let raw = (started_at.elapsed().as_secs_f32() * 1000.0
                / MotionSpec::IMAGE_HOVER_ENTER_MS)
                .clamp(0.0, 1.0);
            if raw < 1.0 {
                window.request_animation_frame();
                ease_out_expo_cubic(raw)
            } else {
                self.entrance_started_at = None;
                1.0
            }
        } else {
            1.0
        };

        let on_left = self.spec.opened_on_left;
        let slide_from = if on_left {
            MotionSpec::IMAGE_HOVER_SLIDE_X
        } else {
            -MotionSpec::IMAGE_HOVER_SLIDE_X
        };
        let slide_x = lerp_f32(slide_from, 0.0, p);
        let cur_opacity = lerp_f32(0.72, 1.0, p);
        let resizable = is_hover_content_resizable(&self.spec.content);
        let is_resizing = self.resizing_height.is_some();
        let interior = self.render_card_interior(copied_key.as_deref(), &palette, cx);

        div()
            .id("hover-preview-host")
            .size_full()
            .p(px(WINDOW_SHADOW_MARGIN))
            .bg(gpui_kit::transparent_black())
            .flex()
            .items_start()
            .when(on_left, |d| d.justify_end())
            .when(!on_left, |d| d.justify_start())
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if let Some((start_y, start_h)) = this.resizing_height {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.resizing_height = None;
                        set_hover_preview_resize_dragging(false);
                        this.runtime
                            .save_hover_preview_custom_height(Some(this.spec.geometry.card_h));
                        cx.notify();
                        return;
                    }
                    let dy = f32::from(ev.position.y) - start_y;
                    let next_h = (start_h + dy)
                        .round()
                        .clamp(HOVER_RESIZE_MIN_HEIGHT, HOVER_RESIZE_MAX_HEIGHT);
                    if (next_h - this.spec.geometry.card_h).abs() >= 1.0 {
                        this.spec.geometry.card_h = next_h;
                        let phys_h = (next_h * window.scale_factor()).round() as i32;
                        update_hover_preview_card_height(phys_h);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _window, cx| {
                    if this.resizing_height.take().is_some() {
                        set_hover_preview_resize_dragging(false);
                        this.runtime
                            .save_hover_preview_custom_height(Some(this.spec.geometry.card_h));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _window, cx| {
                    if this.resizing_height.take().is_some() {
                        set_hover_preview_resize_dragging(false);
                        this.runtime
                            .save_hover_preview_custom_height(Some(this.spec.geometry.card_h));
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .id("hover-preview-card")
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        if this.pointer_inside != *hovered {
                            this.pointer_inside = *hovered;
                            cx.notify();
                        }
                    }))
                    .relative()
                    .left(px(slide_x))
                    .w(px(geom.card_w))
                    .h(px(geom.card_h))
                    .opacity(cur_opacity)
                    .rounded(px(HOVER_CARD_RADIUS))
                    .bg(palette.bg_surface)
                    .shadow(palette.window_shadows())
                    .child(
                        div()
                            .size_full()
                            .rounded(px(HOVER_CARD_RADIUS))
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .overflow_hidden()
                                    .child(interior),
                            )
                            .when(resizable, |el| {
                                el.child(
                                    div()
                                        .id("hover-preview-resize-handle")
                                        .w_full()
                                        .h(px(10.0))
                                        .flex_shrink_0()
                                        .cursor(CursorStyle::ResizeUpDown)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(if is_resizing {
                                            palette.accent_blue_soft
                                        } else {
                                            gpui_kit::transparent_black()
                                        })
                                        .hover(|s| {
                                            s.bg(if is_resizing {
                                                palette.accent_blue_soft_hover()
                                            } else {
                                                palette.bg_hover
                                            })
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                |this, ev: &MouseDownEvent, window, cx| {
                                                    cx.stop_propagation();
                                                    let now = Instant::now();
                                                    let is_double_click = ev.click_count >= 2
                                                        || this.last_resize_handle_click_at.is_some_and(
                                                            |prev| {
                                                                now.duration_since(prev)
                                                                    <= Duration::from_millis(360)
                                                            },
                                                        );
                                                    if is_double_click {
                                                        this.last_resize_handle_click_at = None;
                                                        this.resizing_height = None;
                                                        set_hover_preview_resize_dragging(false);
                                                        this.runtime
                                                            .save_hover_preview_custom_height(None);
                                                        let adaptive = compute_spec_geometry(
                                                            &this.spec.content,
                                                        );
                                                        this.spec.geometry.card_h = adaptive.card_h;
                                                        let phys_h = (adaptive.card_h
                                                            * window.scale_factor())
                                                        .round()
                                                            as i32;
                                                        update_hover_preview_card_height(phys_h);
                                                        cx.notify();
                                                    } else {
                                                        this.last_resize_handle_click_at =
                                                            Some(now);
                                                        this.resizing_height = Some((
                                                            f32::from(ev.position.y),
                                                            this.spec.geometry.card_h,
                                                        ));
                                                        set_hover_preview_resize_dragging(true);
                                                        cx.notify();
                                                    }
                                                },
                                            ),
                                        )
                                        .child(
                                            div()
                                                .w(px(34.0))
                                                .h(px(3.0))
                                                .rounded(px(999.0))
                                                .bg(if is_resizing {
                                                    palette.accent_blue
                                                } else {
                                                    palette.text_muted.opacity(0.45)
                                                }),
                                        ),
                                )
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipboardx_model::{ClipItemId, ClipSummary};

    fn dummy_clip_item(kind: ClipKind, subtype: SmartSubtype, text: &str) -> ClipItem {
        ClipItem {
            summary: ClipSummary {
                id: ClipItemId(1),
                kind,
                subtype,
                content_hash: "h".to_owned(),
                preview_text: text.lines().next().unwrap_or("").to_owned(),
                alias: String::new(),
                ocr_text: String::new(),
                source_app_name: Some("Code".to_owned()),
                byte_size: text.len() as u64,
                is_pinned: false,
                group_id: None,
                created_at_ms: 0,
                updated_at_ms: 0,
                meta_json: "{}".to_owned(),
                use_count: 1,
                thumb_ref: None,
                detected_lang: Some("rust".to_owned()),
                match_snippet: None,
            },
            full_text: text.to_owned(),
            payload_inline: None,
            blob_ref: None,
        }
    }

    #[test]
    fn computes_immersive_aspect_preserving_image_dimensions() {
        let g16_9 = compute_hover_image_geometry(1920, 1080);
        assert_eq!(g16_9.card_w, 260.0);
        assert_eq!(g16_9.card_h, 146.0);

        let g1_1 = compute_hover_image_geometry(1024, 1024);
        assert_eq!(g1_1.card_w, 180.0);
        assert_eq!(g1_1.card_h, 180.0);

        let g9_16 = compute_hover_image_geometry(1080, 1920);
        assert_eq!(g9_16.card_w, 101.0);
        assert_eq!(g9_16.card_h, 180.0);

        let g32_9 = compute_hover_image_geometry(3840, 1080);
        assert_eq!(g32_9.card_w, 260.0);
        assert_eq!(g32_9.card_h, 73.0);
    }

    #[test]
    fn computes_bounded_adaptive_geometry_for_all_content_kinds() {
        let short_txt = dummy_clip_item(ClipKind::Text, SmartSubtype::Plain, "hello");
        let prep_short = PreparedPreview::from_item(&short_txt);
        let g_short = compute_spec_geometry(&HoverPreviewContent::Clip {
            item: Rc::new(short_txt),
            prepared: Rc::new(prep_short),
            image: None,
            image_orig_dims: (0, 0),
        });
        assert_eq!(g_short.card_w, 320.0);
        assert!(g_short.card_h >= 104.0 && g_short.card_h <= HOVER_POPUP_CANVAS_HEIGHT);

        let long_code = dummy_clip_item(
            ClipKind::Text,
            SmartSubtype::Code,
            &(0..50)
                .map(|i| format!("let line_{i} = {i};"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let prep_code = PreparedPreview::from_item(&long_code);
        let g_code = compute_spec_geometry(&HoverPreviewContent::Clip {
            item: Rc::new(long_code),
            prepared: Rc::new(prep_code),
            image: None,
            image_orig_dims: (0, 0),
        });
        assert_eq!(g_code.card_w, 340.0);
        assert!(g_code.card_h <= HOVER_POPUP_CANVAS_HEIGHT);
    }
}
