pub mod capsule;
pub mod hover_preview_popup;
pub mod pin_sticker;
pub mod tray_menu;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use clipboardx_model::{
    AppConfig, CapsuleExpandTrigger, ClipItemId, ClipKind, HotkeyEventKind, HotkeyTriggerMode,
    LayoutSpec, PlatformBridge, SmartSubtype, WindowBlurBehavior, WindowPopupPosition,
};
use clipboardx_platform::hotkey::TriggerOutcome;
use clipboardx_platform::{
    HoverPopupPlacement, TrayAction, WindowResizeEdge, apply_own_window_visual_bounds,
    bring_own_window_to_front, configure_custom_shadow_window, configure_transient_popup_window,
    cursor_monitor_work_area, cursor_screen_pos, cursor_screen_y, hide_own_window_keep_state,
    is_any_mouse_button_down, is_cursor_over_hover_preview, is_cursor_over_own_window,
    is_hotkey_any_key_held, is_hotkey_main_key_held, is_left_mouse_button_down,
    move_own_window_visual_to, own_window_monitor_work_area, own_window_visual_origin,
    own_window_visual_rect, position_hover_preview_popup, predict_clamped_visual_origin,
    remember_own_window_hwnd, reset_hover_preview_popup_hwnd, reset_own_window_hwnd,
    reset_transient_popup_hwnd, resize_own_window_clamped, set_own_window_topmost,
    snap_capsule_after_drag, trim_process_working_set,
};
#[cfg(target_os = "windows")]
use clipboardx_platform::{
    apply_pin_sticker_outer_bounds, begin_native_window_resize, begin_pin_sticker_drag,
    bind_newly_created_hover_preview_hwnd, bind_newly_created_own_window_hwnd,
    bind_newly_created_tray_popup_hwnd, hide_hover_preview_popup, is_cursor_over_tray_popup,
    is_own_process_foreground, is_tray_popup_foreground, monitor_work_area_for_point,
    primary_monitor_work_area, register_newly_created_pin_sticker_hwnd, show_hover_preview_popup,
    show_pin_sticker_window, snapshot_own_process_hwnds, unregister_pin_sticker_hwnd,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext, Bounds, Context, CursorStyle, DisplayId, Entity,
    Image, ImageFormat, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Render, ResizeEdge, Task, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, div, point, px, size,
};

use crate::history::preview::PreparedPreview;
use crate::history::{
    DrawerMorphState, HistoryPanel, HoverPreviewRequest, HoverPreviewTarget, PanelRequest,
    load_data_uri_image,
};
use crate::icons::{BlindDragTracker, brand_capsule_mark, is_blind_dragging};
use crate::settings::SettingsView;
use crate::shell::capsule::{
    CAPSULE_IDLE_HEIGHT, CAPSULE_IDLE_RADIUS, CAPSULE_IDLE_WIDTH, CAPSULE_PULSE_MS,
    capsule_surface_style, render_idle_mini_capsule,
};
use crate::shell::hover_preview_popup::{
    HOVER_CARD_GAP, HOVER_CARD_RADIUS, HOVER_POPUP_CANVAS_HEIGHT, HOVER_POPUP_CANVAS_WIDTH,
    HoverPreviewPopupView, HoverPreviewSpec, compute_spec_geometry_with_custom_height,
};
use crate::shell::pin_sticker::{
    PIN_CARD_RADIUS, PinStickerPayload, PinStickerView, compute_pin_base_size, next_cascade_offset,
    pin_window_total_size,
};
use crate::shell::tray_menu::{TRAY_MENU_HEIGHT, TRAY_MENU_WIDTH, TrayMenuView};
use crate::state::{AppRuntime, UiEvent};
use crate::theme::{
    MotionSpec, ThemePalette, ThemeSignature, ease_out_expo_cubic, lerp_f32, spring_overshoot,
    sync_component_theme,
};

const DOCK_MARGIN_LOGICAL: f32 = 12.0;
const CAPSULE_DOCK_MARGIN_LOGICAL: f32 = 10.0;
const CAPSULE_SNAP_THRESHOLD_LOGICAL: f32 = 42.0;
const CAPSULE_OVERHANG_ALLOWANCE_LOGICAL: f32 = 16.0;
const CAPSULE_LEAVE_COLLAPSE_MS: u64 = 180;
const HOVER_OPEN_DEBOUNCE_MS: u64 = 110;
const HOVER_SCRUB_COALESCE_MS: u64 = 20;
const HOVER_BRIDGE_GRACE_MS: u64 = 140;

/// Generous `52px` outer transparent margin around the visual rounded surface on Windows so
/// multi-layer diffused ambient shadows decay completely to `0.0` alpha well before reaching the
/// native HWND edge (preventing any square/rectangular shadow cutoff box), paired with
/// `WM_NCHITTEST -> HTTRANSPARENT` pass-through for all exterior pixels.
#[cfg(target_os = "windows")]
pub const WINDOW_SHADOW_MARGIN: f32 = 52.0;
#[cfg(not(target_os = "windows"))]
pub const WINDOW_SHADOW_MARGIN: f32 = 0.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatingStage {
    FullPanel,
    MiniCapsuleIdle,
}

/// Placement state of the `38x58` floating mini-capsule.
/// Magnetic edge snapping applies exclusively when dragging the mini-capsule; dragging the
/// expanded panel leaves it freely positioned in place without snapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapsulePlacement {
    /// Magnetically docked against the left or right monitor work-area edge.
    Docked { right: bool, center_y: Option<i32> },
    /// Freely floating inside the monitor work area away from snapped edges.
    Free { vis_x: i32, vis_y: i32 },
}

/// Deferred native HWND action executed atomically when a closing `ShellMorphAnim` reaches `1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum MorphCompletion {
    None,
    /// Shrinks the native HWND to `38x58` at `target_vis_origin` and plays the landing settle bounce.
    ShrinkToCapsuleIdle {
        target_vis_origin: Option<(i32, i32)>,
    },
    /// Switches `HistoryPanel` to slim mode (`if apply_slim`) and shrinks the native HWND to `328px`
    /// at `target_origin` after a zero-reflow `680 -> 328` GPU shell morph.
    ShrinkToSlimPanel {
        target_origin: Option<(i32, i32)>,
        target_height: f32,
        apply_slim: bool,
    },
}

/// Continuous `328 <-> 680` drawer progress interpolation (`0.0` = slim, `1.0` = dual).
#[derive(Debug, Clone, Copy, PartialEq)]
struct DrawerMorphSpec {
    from_t: f32,
    to_t: f32,
    slim_w: f32,
    dual_w: f32,
}

/// Unified zero-reflow pure-GPU morph transition (`x`, `y`, `width`, `height`, `radius`, `opacity`)
/// shared across all window transitions:
/// - Capsule (`38x58`) <-> Full slim (`328x420`) / dual-pane (`680x420`) panel (`220ms`)
/// - Slim <-> Dual-pane drawer toggle (`328x420 <-> 680x420`, `180ms`)
/// - Slim <-> Settings width transition (`328x420 <-> 680x420`, `180ms`)
///
/// Interpolating exact local `(from_x, from_y) -> (to_x, to_y)` offsets guarantees `0.0px` physical
/// screen-coordinate discontinuity whether the capsule or panel is docked at a screen edge, partially
/// clamped near a boundary, or floating freely in the middle of the desktop.
#[derive(Debug, Clone, Copy)]
struct ShellMorphAnim {
    from_x: f32,
    from_y: f32,
    from_w: f32,
    from_h: f32,
    from_r: f32,
    to_x: f32,
    to_y: f32,
    to_w: f32,
    to_h: f32,
    to_r: f32,
    inner_w: f32,
    inner_h: f32,
    fade_content: bool,
    drawer_morph: Option<DrawerMorphSpec>,
    glide_window: Option<((i32, i32), (i32, i32))>,
    completion: MorphCompletion,
    started_at: Option<Instant>,
    current_progress: f32,
    completion_dispatched: bool,
    duration_ms: f32,
}

impl ShellMorphAnim {
    fn is_ticking(&self) -> bool {
        self.started_at.is_some() && !self.completion_dispatched
    }

    fn raw_progress(&self, now: Instant) -> f32 {
        if self.completion_dispatched {
            return 1.0;
        }
        let Some(started_at) = self.started_at else {
            return 0.0;
        };
        (now.saturating_duration_since(started_at).as_secs_f32() * 1000.0 / self.duration_ms)
            .clamp(0.0, 1.0)
    }

    fn is_closing_to_idle(&self) -> bool {
        matches!(self.completion, MorphCompletion::ShrinkToCapsuleIdle { .. })
    }

    fn is_closing_to_slim(&self) -> bool {
        matches!(self.completion, MorphCompletion::ShrinkToSlimPanel { .. })
    }

    fn sample_at_progress(&self, p: f32) -> (f32, f32, f32, f32, f32, f32) {
        (
            lerp_f32(self.from_x, self.to_x, p),
            lerp_f32(self.from_y, self.to_y, p),
            lerp_f32(self.from_w, self.to_w, p),
            lerp_f32(self.from_h, self.to_h, p),
            lerp_f32(self.from_r, self.to_r, p),
            p,
        )
    }

    fn sample_current(&self) -> (f32, f32, f32, f32, f32, f32) {
        self.sample_at_progress(self.current_progress)
    }

    fn sample(&self, now: Instant) -> (f32, f32, f32, f32, f32, f32, bool) {
        let raw = self.raw_progress(now);
        let p = ease_out_expo_cubic(raw);
        let (x, y, w, h, r, p) = self.sample_at_progress(p);
        (x, y, w, h, r, p, raw >= 1.0)
    }

    fn drawer_state_at(&self, p: f32) -> Option<DrawerMorphState> {
        self.drawer_morph.map(|spec| DrawerMorphState {
            progress: lerp_f32(spec.from_t, spec.to_t, p).clamp(0.0, 1.0),
            slim_width: spec.slim_w,
            dual_width: spec.dual_w,
        })
    }
}

/// Input parameters for resolving main panel invocation coordinates across monitor layouts.
pub(crate) struct PopupPositionInput {
    pub mode: WindowPopupPosition,
    pub phys_w: i32,
    pub phys_h: i32,
    pub margin: i32,
    pub cursor_pos: Option<(i32, i32)>,
    pub cursor_work_area: Option<(i32, i32, i32, i32)>,
    pub remembered_origin: Option<(i32, i32)>,
    pub fallback_work_area: Option<(i32, i32, i32, i32)>,
}

/// Computes target physical visual `(x, y)` origin for invoking the main panel according to
/// the user's `WindowPopupPosition` setting (`AutoEdge` / `FollowCursor` / `RememberLast`),
/// always clamped strictly inside the active monitor work area.
pub(crate) fn compute_popup_visual_origin(input: PopupPositionInput) -> Option<(i32, i32)> {
    let PopupPositionInput {
        mode,
        phys_w,
        phys_h,
        margin,
        cursor_pos,
        cursor_work_area,
        remembered_origin,
        fallback_work_area,
    } = input;
    let work = cursor_work_area.or(fallback_work_area)?;
    let (wl, wt, wr, wb) = work;
    let min_x = wl + margin;
    let max_x = (wr - phys_w - margin).max(min_x);
    let min_y = wt + margin;
    let max_y = (wb - phys_h - margin).max(min_y);

    match mode {
        WindowPopupPosition::AutoEdge => {
            let x = max_x;
            let y = (wt + (wb - wt - phys_h) / 2).clamp(min_y, max_y);
            Some((x, y))
        }
        WindowPopupPosition::FollowCursor => {
            if let Some((cx, cy)) = cursor_pos {
                let offset = (margin.max(8) + 6).min(24);
                let x = (cx + offset).clamp(min_x, max_x);
                let y = (cy + offset).clamp(min_y, max_y);
                Some((x, y))
            } else {
                let x = (wl + (wr - wl - phys_w) / 2).clamp(min_x, max_x);
                let y = (wt + (wb - wt - phys_h) / 2).clamp(min_y, max_y);
                Some((x, y))
            }
        }
        WindowPopupPosition::RememberLast => {
            if let Some((rx, ry)) = remembered_origin {
                // Clamp gently against the fallback/current work area if known, preserving multi-monitor positions
                // when `rx, ry` already sit on another screen.
                if let Some((fwl, fwt, fwr, fwb)) = fallback_work_area
                    && rx >= fwl - phys_w / 2
                    && rx <= fwr
                    && ry >= fwt - phys_h / 2
                    && ry <= fwb
                {
                    let fmin_x = fwl + margin;
                    let fmax_x = (fwr - phys_w - margin).max(fmin_x);
                    let fmin_y = fwt + margin;
                    let fmax_y = (fwb - phys_h - margin).max(fmin_y);
                    Some((rx.clamp(fmin_x, fmax_x), ry.clamp(fmin_y, fmax_y)))
                } else {
                    Some((rx, ry))
                }
            } else {
                let x = (wl + (wr - wl - phys_w) / 2).clamp(min_x, max_x);
                let y = (wt + (wb - wt - phys_h) / 2).clamp(min_y, max_y);
                Some((x, y))
            }
        }
    }
}

/// Matches a physical monitor work area `(left, top, right, bottom)` against GPUI's reported
/// display `visible_bounds` to recover both the exact `DisplayId` and that monitor's DPI scale.
#[cfg(any(target_os = "windows", test))]
fn match_display_for_physical_work_area(
    displays: &[(DisplayId, Bounds<gpui_kit::Pixels>)],
    phys_work: (i32, i32, i32, i32),
) -> Option<(DisplayId, f32)> {
    let (wl, wt, wr, wb) = phys_work;
    let phys_w = (wr - wl) as f32;
    let phys_h = (wb - wt) as f32;
    if phys_w <= 0.0 || phys_h <= 0.0 {
        return None;
    }
    for &(id, vb) in displays {
        let log_w = f32::from(vb.size.width);
        let log_h = f32::from(vb.size.height);
        if log_w <= 0.0 || log_h <= 0.0 {
            continue;
        }
        let scale = phys_w / log_w;
        if !(0.5..=4.0).contains(&scale) {
            continue;
        }
        let left_err = (f32::from(vb.origin.x) * scale - wl as f32).abs();
        let top_err = (f32::from(vb.origin.y) * scale - wt as f32).abs();
        let height_err = (log_h * scale - phys_h).abs();
        if left_err <= 3.0 && top_err <= 3.0 && height_err <= 3.0 {
            return Some((id, scale));
        }
    }
    None
}

/// Converts a physical visual origin & size on a monitor with `scale` into exact GPUI outer
/// logical `WindowBounds` (including symmetric transparent shadow padding).
#[cfg(any(target_os = "windows", test))]
fn build_window_bounds_from_physical_visual(
    vis_x: i32,
    vis_y: i32,
    phys_w: i32,
    phys_h: i32,
    shadow_margin_logical: f32,
    scale: f32,
) -> WindowBounds {
    let safe_scale = scale.max(0.5);
    let shadow_pad = (shadow_margin_logical * safe_scale).round() as i32;
    let outer_x = vis_x - shadow_pad;
    let outer_y = vis_y - shadow_pad;
    let total_w = phys_w.max(24) + shadow_pad * 2;
    let total_h = phys_h.max(24) + shadow_pad * 2;
    WindowBounds::Windowed(Bounds::new(
        point(
            px(outer_x as f32 / safe_scale),
            px(outer_y as f32 / safe_scale),
        ),
        size(
            px(total_w as f32 / safe_scale),
            px(total_h as f32 / safe_scale),
        ),
    ))
}

/// Computes physical visual origin `(vis_x, vis_y)` and side (`on_left`) for the hover preview
/// canvas relative to `main_rect` inside `work_area` (matching `position_hover_preview_popup`
/// so multi-monitor negative-coordinate displays never flip sides on first open).
#[cfg(any(target_os = "windows", test))]
fn compute_hover_preview_physical_placement(
    main_rect: (i32, i32, i32, i32),
    work_area: (i32, i32, i32, i32),
    placement: HoverPopupPlacement,
) -> (i32, i32, bool) {
    let (main_l, main_t, main_r, main_b) = main_rect;
    let (wl, wt, wr, wb) = work_area;
    let canvas_w = placement.phys_canvas_w.max(24);
    let canvas_h = placement.phys_canvas_h.max(24);
    let card_w = placement.phys_card_w.clamp(24, canvas_w);
    let card_h = placement.phys_card_h.clamp(24, canvas_h);
    let gap = placement.gap_phys.max(0);

    let fits_left = main_l - gap - card_w >= wl + 4;
    let fits_right = main_r + gap + card_w <= wr - 4;
    let on_left = fits_left || !fits_right;
    let vis_x = if on_left {
        main_l - gap - canvas_w
    } else {
        main_r + gap
    };
    let anchor_y = placement.phys_row_center_y.clamp(main_t, main_b);
    let min_vis_y = wt + 6;
    let max_vis_y = (wb - 6 - card_h).max(min_vis_y);
    let vis_y = (anchor_y - card_h / 2).clamp(min_vis_y, max_vis_y);
    (vis_x, vis_y, on_left)
}

/// Computes physical visual origin `(vis_x, vis_y)` for the tray context menu beside `(anchor_x, anchor_y)`
/// clamped strictly inside `work_area`, matching `configure_transient_popup_window`.
#[cfg(any(target_os = "windows", test))]
fn compute_tray_menu_physical_origin(
    anchor_x: i32,
    anchor_y: i32,
    vis_w: i32,
    vis_h: i32,
    work_area: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (wl, wt, wr, wb) = work_area;
    let gap = 8;
    let preferred_y = if anchor_y - vis_h - gap >= wt {
        anchor_y - vis_h - gap
    } else {
        anchor_y + gap
    };
    let preferred_x = anchor_x - vis_w / 2;
    let min_x = wl + gap;
    let max_x = (wr - vis_w - gap).max(min_x);
    let min_y = wt + gap;
    let max_y = (wb - vis_h - gap).max(min_y);
    (
        preferred_x.clamp(min_x, max_x),
        preferred_y.clamp(min_y, max_y),
    )
}

struct InitialPanelPlacement {
    bounds: WindowBounds,
    display_id: Option<DisplayId>,
    #[cfg(target_os = "windows")]
    expected_scale: f32,
    #[cfg(target_os = "windows")]
    phys_visual_origin: Option<(i32, i32)>,
}

/// Resolves initial `WindowBounds` and target `DisplayId` before calling `cx.open_window`,
/// preventing the panel from ever appearing centered on the primary screen before relocation.
fn resolve_initial_panel_placement(
    cfg: &AppConfig,
    visual_w: f32,
    visual_h: f32,
    cx: &App,
) -> InitialPanelPlacement {
    let pad = WINDOW_SHADOW_MARGIN * 2.0;

    #[cfg(target_os = "windows")]
    {
        let cursor_pos = cursor_screen_pos();
        let cursor_work = cursor_monitor_work_area();
        let remembered_work = cfg
            .remembered_window_origin
            .and_then(|(x, y)| monitor_work_area_for_point(x, y));
        let primary_work = primary_monitor_work_area();
        let fallback_work = remembered_work.or(primary_work);

        let target_work = match cfg.popup_position {
            WindowPopupPosition::RememberLast if cfg.remembered_window_origin.is_some() => {
                remembered_work.or(primary_work).or(cursor_work)
            }
            _ => cursor_work.or(primary_work),
        };

        let displays: Vec<(DisplayId, Bounds<gpui_kit::Pixels>)> = cx
            .displays()
            .into_iter()
            .map(|d| (d.id(), d.visible_bounds()))
            .collect();
        let (display_id, expected_scale) = target_work
            .and_then(|work| match_display_for_physical_work_area(&displays, work))
            .map(|(id, scale)| (Some(id), scale))
            .unwrap_or((None, 1.0));

        let phys_w = (visual_w * expected_scale).round() as i32;
        let phys_h = (visual_h * expected_scale).round() as i32;
        let phys_margin = (DOCK_MARGIN_LOGICAL * expected_scale).round() as i32;
        let phys_visual_origin = compute_popup_visual_origin(PopupPositionInput {
            mode: cfg.popup_position,
            phys_w,
            phys_h,
            margin: phys_margin,
            cursor_pos,
            cursor_work_area: cursor_work,
            remembered_origin: cfg.remembered_window_origin,
            fallback_work_area: fallback_work,
        });

        let bounds = if let Some((px_x, px_y)) = phys_visual_origin {
            build_window_bounds_from_physical_visual(
                px_x,
                px_y,
                phys_w,
                phys_h,
                WINDOW_SHADOW_MARGIN,
                expected_scale,
            )
        } else {
            WindowBounds::centered(size(px(visual_w + pad), px(visual_h + pad)), cx)
        };

        InitialPanelPlacement {
            bounds,
            display_id,
            expected_scale,
            phys_visual_origin,
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(display) = cx.primary_display() {
            let vb = display.visible_bounds();
            let wl = f32::from(vb.origin.x).round() as i32;
            let wt = f32::from(vb.origin.y).round() as i32;
            let wr = (f32::from(vb.origin.x) + f32::from(vb.size.width)).round() as i32;
            let wb = (f32::from(vb.origin.y) + f32::from(vb.size.height)).round() as i32;
            let work = Some((wl, wt, wr, wb));
            if let Some((lx, ly)) = compute_popup_visual_origin(PopupPositionInput {
                mode: cfg.popup_position,
                phys_w: visual_w.round() as i32,
                phys_h: visual_h.round() as i32,
                margin: DOCK_MARGIN_LOGICAL.round() as i32,
                cursor_pos: None,
                cursor_work_area: work,
                remembered_origin: cfg.remembered_window_origin,
                fallback_work_area: work,
            }) {
                return InitialPanelPlacement {
                    bounds: WindowBounds::Windowed(Bounds::new(
                        point(
                            px(lx as f32 - WINDOW_SHADOW_MARGIN),
                            px(ly as f32 - WINDOW_SHADOW_MARGIN),
                        ),
                        size(px(visual_w + pad), px(visual_h + pad)),
                    )),
                    display_id: Some(display.id()),
                };
            }
        }
        InitialPanelPlacement {
            bounds: WindowBounds::centered(size(px(visual_w + pad), px(visual_h + pad)), cx),
            display_id: None,
        }
    }
}

/// Computes exact physical panel visual origin `(panel_x, panel_y)` when expanding from the
/// `38x58` mini-capsule `cap_rect = (l, t, r, b)` within `work_area = (wl, wt, wr, wb)`, ensuring
/// free mid-screen capsules stay completely enclosed inside the target panel so the initial morph
/// frame lands at the exact physical capsule pixel coordinates with zero jump.
fn compute_panel_bounds_from_capsule(
    cap_rect: (i32, i32, i32, i32),
    work_area: (i32, i32, i32, i32),
    placement: CapsulePlacement,
    saved_free_offset: Option<(i32, i32)>,
    phys_panel_w: i32,
    phys_panel_h: i32,
    phys_panel_margin: i32,
) -> (i32, i32, Option<(i32, i32)>) {
    let (wl, wt, wr, wb) = work_area;
    let (cap_l, cap_t, cap_r, cap_b) = cap_rect;
    let cap_cx = (cap_l + cap_r) / 2;
    let cap_cy = (cap_t + cap_b) / 2;
    let margin = phys_panel_margin.max(0);
    let min_x = wl + margin;
    let max_x = (wr - phys_panel_w - margin).max(min_x);
    let min_y = wt + margin;
    let max_y = (wb - phys_panel_h - margin).max(min_y);

    match placement {
        CapsulePlacement::Docked { right, center_y } => {
            let px_x = if right { max_x } else { min_x };
            let cy = center_y.unwrap_or(cap_cy);
            let px_y = (cy - phys_panel_h / 2).clamp(min_y, max_y);
            (px_x, px_y, None)
        }
        CapsulePlacement::Free { .. } => {
            let (raw_x, raw_y) = if let Some((ox, oy)) = saved_free_offset {
                (cap_l - ox, cap_t - oy)
            } else {
                (cap_cx - phys_panel_w / 2, cap_cy - phys_panel_h / 2)
            };
            let mut px_x = raw_x.clamp(min_x, max_x);
            let mut px_y = raw_y.clamp(min_y, max_y);

            let contain_min_x = cap_r - phys_panel_w;
            let contain_max_x = cap_l;
            if contain_min_x <= contain_max_x {
                px_x = px_x.clamp(contain_min_x, contain_max_x);
            }
            let contain_min_y = cap_b - phys_panel_h;
            let contain_max_y = cap_t;
            if contain_min_y <= contain_max_y {
                px_y = px_y.clamp(contain_min_y, contain_max_y);
            }

            px_x = px_x.clamp(wl, (wr - phys_panel_w).max(wl));
            px_y = px_y.clamp(wt, (wb - phys_panel_h).max(wt));
            (px_x, px_y, Some((cap_l - px_x, cap_t - px_y)))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CapsuleCollapsePlan {
    cap_x: i32,
    cap_y: i32,
    to_local_x: f32,
    to_local_y: f32,
    glide_window: Option<((i32, i32), (i32, i32))>,
    updated_placement: CapsulePlacement,
}

/// Computes the exact collapse trajectory from `panel_rect = (pl, pt, pr, pb)` into the `38x58`
/// mini-capsule: collapses purely in-place (`glide_window = None`) whenever the target capsule lies
/// inside the panel bounds, or glides the OS window smoothly (`SWP_NOSIZE`) when folding a distant
/// mid-screen panel into a docked edge capsule so the transition finishes with `0.0px` teleportation.
fn compute_capsule_collapse_plan(
    panel_rect: (i32, i32, i32, i32),
    work_area: (i32, i32, i32, i32),
    placement: CapsulePlacement,
    cap_metrics: (i32, i32, i32, i32),
    scale: f32,
) -> CapsuleCollapsePlan {
    let (phys_cap_w, phys_cap_h, phys_cap_margin, phys_overhang_allowance) = cap_metrics;
    let (wl, wt, wr, wb) = work_area;
    let (pl, pt, pr, pb) = panel_rect;
    let pw = (pr - pl).max(phys_cap_w);
    let ph = (pb - pt).max(phys_cap_h);
    let margin = phys_cap_margin.max(0);

    let (cap_x, cap_y, updated_placement) = match placement {
        CapsulePlacement::Docked { right, center_y } => {
            let min_x = wl + margin;
            let max_x = (wr - phys_cap_w - margin).max(min_x);
            let min_y = wt + margin;
            let max_y = (wb - phys_cap_h - margin).max(min_y);
            let cx = if right { max_x } else { min_x };
            let cy_mid = center_y.unwrap_or(wt + (wb - wt) / 2);
            let cy = (cy_mid - phys_cap_h / 2).clamp(min_y, max_y);
            (
                cx,
                cy,
                CapsulePlacement::Docked {
                    right,
                    center_y: Some(cy + phys_cap_h / 2),
                },
            )
        }
        CapsulePlacement::Free { vis_x, vis_y } => {
            let cx = vis_x.clamp(wl, (wr - phys_cap_w).max(wl));
            let cy = vis_y.clamp(wt, (wb - phys_cap_h).max(wt));
            (
                cx,
                cy,
                CapsulePlacement::Free {
                    vis_x: cx,
                    vis_y: cy,
                },
            )
        }
    };

    let allow = phys_overhang_allowance.max(0);
    let inside_x = cap_x >= pl - allow && cap_x + phys_cap_w <= pr + allow;
    let inside_y = cap_y >= pt - allow && cap_y + phys_cap_h <= pb + allow;
    let inv_scale = 1.0 / scale.max(0.5);

    if inside_x && inside_y {
        let to_local_x = (cap_x - pl) as f32 * inv_scale;
        let to_local_y = (cap_y - pt) as f32 * inv_scale;
        CapsuleCollapsePlan {
            cap_x,
            cap_y,
            to_local_x,
            to_local_y,
            glide_window: None,
            updated_placement,
        }
    } else {
        let local_px_x = (cap_x - pl).clamp(0, (pw - phys_cap_w).max(0));
        let local_px_y = (cap_y - pt).clamp(0, (ph - phys_cap_h).max(0));
        let end_win_x = cap_x - local_px_x;
        let end_win_y = cap_y - local_px_y;
        let to_local_x = local_px_x as f32 * inv_scale;
        let to_local_y = local_px_y as f32 * inv_scale;
        CapsuleCollapsePlan {
            cap_x,
            cap_y,
            to_local_x,
            to_local_y,
            glide_window: Some(((pl, pt), (end_win_x, end_win_y))),
            updated_placement,
        }
    }
}

/// Computes the exact target origin `(target_x, target_y)` and local morph offset `(to_x, to_y)`
/// when collapsing a `680px` dual-pane / settings panel down to a `328px` slim panel.
fn compute_slim_collapse_target(
    cur_origin: (i32, i32),
    settled_expand_origin: Option<(i32, i32)>,
    pre_expand_origin: Option<(i32, i32)>,
    work_area: Option<(i32, i32, i32, i32)>,
    panel_metrics: (i32, i32, i32, i32),
    scale: f32,
) -> (i32, i32, f32, f32) {
    let (phys_dual_w, phys_slim_w, phys_h, phys_margin) = panel_metrics;
    let (cur_x, cur_y) = cur_origin;
    let unmoved = settled_expand_origin
        .is_some_and(|(sx, sy)| (cur_x - sx).abs() <= 4 && (cur_y - sy).abs() <= 4);
    let (mut tx, mut ty) = match pre_expand_origin {
        Some((px_x, px_y)) if unmoved => (px_x, px_y),
        _ => {
            let near_right = work_area
                .is_some_and(|(_, _, wr, _)| wr - (cur_x + phys_dual_w) <= phys_margin + 8);
            if near_right {
                (cur_x + (phys_dual_w - phys_slim_w).max(0), cur_y)
            } else {
                (cur_x, cur_y)
            }
        }
    };

    if let Some((wl, wt, wr, wb)) = work_area {
        let margin = phys_margin.max(0);
        let min_x = wl + margin;
        let max_x = (wr - phys_slim_w - margin).max(min_x);
        let min_y = wt + margin;
        let max_y = (wb - phys_h - margin).max(min_y);
        tx = tx.clamp(min_x, max_x);
        ty = ty.clamp(min_y, max_y);
    }

    let max_span_x = (phys_dual_w - phys_slim_w).max(0);
    tx = tx.clamp(cur_x, cur_x + max_span_x);
    ty = ty.clamp(cur_y - 16, cur_y + 16);

    let inv_scale = 1.0 / scale.max(0.5);
    let to_local_x = (tx - cur_x) as f32 * inv_scale;
    let to_local_y = (ty - cur_y) as f32 * inv_scale;
    (tx, ty, to_local_x, to_local_y)
}

/// Global 280ms theme color cross-fade.
#[derive(Debug, Clone)]
struct ThemeTransition {
    from: ThemePalette,
    to: ThemePalette,
    started_at: Instant,
    duration_ms: f32,
}

enum ShellAction {
    Panel(PanelRequest),
    CapsuleExpandFull,
    CloseSettingsWindow,
}

fn sync_native_shadow_region_scaled(scale: f32, visual_radius: f32) {
    configure_custom_shadow_window(
        (WINDOW_SHADOW_MARGIN * scale).round() as i32,
        (visual_radius * scale).round() as i32,
    );
}

fn resize_visual_window(window: &mut Window, visual_w: f32, visual_h: f32) {
    let pad = WINDOW_SHADOW_MARGIN * 2.0;
    window.resize(size(px(visual_w + pad), px(visual_h + pad)));
}

/// Unified single floating window workspace hosting the 3 clean window forms:
/// 1. Pure-icon floating mini-capsule (`38x58`)
/// 2. Full slim single-column panel (`328x420`)
/// 3. Full dual-pane panel & Settings center (`680x420`)
///
/// All stage transitions share the unified zero-reflow VSync GPU morph architecture.
pub struct AppWorkspaceView {
    runtime: Rc<AppRuntime>,
    on_action: Rc<dyn Fn(ShellAction)>,
    stage: FloatingStage,
    capsule_expand_trigger: CapsuleExpandTrigger,
    window_pinned: bool,
    hover_expanded_panel: bool,
    capsule_placement: CapsulePlacement,
    free_capsule_panel_offset: Option<(i32, i32)>,
    history_snapshot_dirty: bool,
    pre_expand_origin: Option<(i32, i32)>,
    expanded_settled_origin: Option<(i32, i32)>,
    is_focused: bool,
    is_pointer_over: bool,
    hover_entered_at: Option<Instant>,
    hover_left_at: Option<Instant>,
    suppress_hover_until_leave: bool,
    history: Entity<HistoryPanel>,
    drag: BlindDragTracker,

    window_geom_task: Option<Task<()>>,
    resize_persist_task: Option<Task<()>>,
    programmatic_resize_until: Option<Instant>,
    pending_stage_transition: bool,
    frame_scheduled: bool,

    shell_morph: Option<ShellMorphAnim>,
    capsule_hover_pop_start: Option<Instant>,
    capsule_settle_bounce_start: Option<Instant>,
    capsule_pulse_start: Option<Instant>,

    active_theme_sig: ThemeSignature,
    active_ui_scale_percent: u16,
    rendered_palette: ThemePalette,
    theme_transition: Option<ThemeTransition>,
}

impl AppWorkspaceView {
    fn new(
        runtime: Rc<AppRuntime>,
        on_action: Rc<dyn Fn(ShellAction)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let active_theme_sig = ThemeSignature::from_config(&cfg, window.appearance());
        let rendered_palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&rendered_palette, Some(window), cx);

        let history_rt = Rc::clone(&runtime);
        let action_for_panel = Rc::clone(&on_action);
        let history = cx.new(|cx| {
            HistoryPanel::new(
                history_rt,
                Rc::new(move |req| action_for_panel(ShellAction::Panel(req))),
                window,
                cx,
            )
        });

        Self {
            runtime,
            on_action,
            stage: FloatingStage::FullPanel,
            capsule_expand_trigger: cfg.capsule_expand_trigger,
            window_pinned: false,
            hover_expanded_panel: false,
            capsule_placement: CapsulePlacement::Docked {
                right: true,
                center_y: None,
            },
            free_capsule_panel_offset: None,
            history_snapshot_dirty: false,
            pre_expand_origin: None,
            expanded_settled_origin: None,
            is_focused: true,
            is_pointer_over: false,
            hover_entered_at: None,
            hover_left_at: None,
            suppress_hover_until_leave: false,
            history,
            drag: BlindDragTracker::default(),
            window_geom_task: None,
            resize_persist_task: None,
            programmatic_resize_until: Some(Instant::now() + Duration::from_millis(400)),
            pending_stage_transition: false,
            frame_scheduled: false,
            shell_morph: None,
            capsule_hover_pop_start: None,
            capsule_settle_bounce_start: None,
            capsule_pulse_start: None,
            active_theme_sig,
            active_ui_scale_percent: cfg.normalized_ui_scale_percent(),
            rendered_palette,
            theme_transition: None,
        }
    }

    fn dual_width(&self) -> f32 {
        self.runtime.snapshot_config().effective_dual_width()
    }

    fn slim_width(&self) -> f32 {
        self.runtime.snapshot_config().effective_slim_width()
    }

    fn base_height(&self) -> f32 {
        self.runtime.snapshot_config().effective_window_height()
    }

    fn mark_programmatic_resize(&mut self, duration_ms: u64) {
        self.programmatic_resize_until =
            Some(Instant::now() + Duration::from_millis(duration_ms));
        self.resize_persist_task = None;
    }

    /// Captures and immediately saves any manual edge-drag resize on the main history panel
    /// before switching between slim/dual modes, opening settings, collapsing, or hiding.
    pub fn flush_custom_panel_size(&mut self, window: &Window, cx: &App) {
        if self.stage != FloatingStage::FullPanel
            || self.is_morphing_or_locked()
            || self
                .programmatic_resize_until
                .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        let pad = WINDOW_SHADOW_MARGIN * 2.0;
        let cur_w = (f32::from(window.viewport_size().width) - pad).round();
        let cur_h = (f32::from(window.viewport_size().height) - pad).round();
        let is_slim = self.history.read(cx).is_slim();
        let min_w = if is_slim {
            f32::from(AppConfig::PANEL_SLIM_WIDTH_MIN)
        } else {
            f32::from(AppConfig::PANEL_DUAL_WIDTH_MIN)
        };
        let min_h = f32::from(AppConfig::PANEL_HEIGHT_MIN);
        if cur_w < min_w || cur_h < min_h {
            return;
        }
        let expected_w = if is_slim {
            self.slim_width()
        } else {
            self.dual_width()
        };
        let expected_h = self.base_height();
        if (cur_w - expected_w).abs() >= 2.0 || (cur_h - expected_h).abs() >= 2.0 {
            self.resize_persist_task = None;
            self.runtime
                .save_panel_custom_geometry(is_slim, cur_w, cur_h);
        }
    }

    fn maybe_schedule_custom_panel_size_persist(
        &mut self,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.stage != FloatingStage::FullPanel
            || self.is_morphing_or_locked()
            || self
                .programmatic_resize_until
                .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        let pad = WINDOW_SHADOW_MARGIN * 2.0;
        let cur_w = (f32::from(window.viewport_size().width) - pad).round();
        let cur_h = (f32::from(window.viewport_size().height) - pad).round();
        let is_slim = self.history.read(cx).is_slim();
        let min_w = if is_slim {
            f32::from(AppConfig::PANEL_SLIM_WIDTH_MIN)
        } else {
            f32::from(AppConfig::PANEL_DUAL_WIDTH_MIN)
        };
        let min_h = f32::from(AppConfig::PANEL_HEIGHT_MIN);
        if cur_w < min_w || cur_h < min_h {
            return;
        }
        let expected_w = if is_slim {
            self.slim_width()
        } else {
            self.dual_width()
        };
        let expected_h = self.base_height();
        if (cur_w - expected_w).abs() < 2.0 && (cur_h - expected_h).abs() < 2.0 {
            return;
        }
        let rt = Rc::clone(&self.runtime);
        self.resize_persist_task = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(240))
                .await;
            rt.save_panel_custom_geometry(is_slim, cur_w, cur_h);
        }));
    }

    pub fn is_window_pinned(&self) -> bool {
        self.window_pinned
    }

    pub fn is_editing_inline_form(&self, cx: &App) -> bool {
        self.history.read(cx).is_editing_inline_form()
    }

    pub fn is_morphing_or_locked(&self) -> bool {
        self.shell_morph.is_some() || self.pending_stage_transition
    }

    pub fn toggle_window_pin(&mut self, cx: &mut Context<'_, Self>) -> bool {
        self.window_pinned = !self.window_pinned;
        let pinned = self.window_pinned;
        if pinned {
            self.hover_expanded_panel = false;
        } else if !self.is_pointer_over {
            self.hover_left_at = Some(Instant::now());
        }
        self.history
            .update(cx, |h, cx| h.set_window_pinned(pinned, cx));
        cx.notify();
        pinned
    }

    pub fn finish_blind_drag(&mut self, window: &Window, cx: &mut Context<'_, Self>) -> bool {
        let was_dragging = self.drag.on_mouse_up();
        if was_dragging {
            self.hover_entered_at = None;
            self.hover_left_at = None;
            let scale = window.scale_factor();
            if self.stage == FloatingStage::MiniCapsuleIdle {
                let phys_margin = (CAPSULE_DOCK_MARGIN_LOGICAL * scale).round() as i32;
                let auto_snap = self.runtime.snapshot_config().auto_edge_snap;
                let snap_phys = if auto_snap {
                    (CAPSULE_SNAP_THRESHOLD_LOGICAL * scale).round() as i32
                } else {
                    0
                };
                let cap_h_phys = (CAPSULE_IDLE_HEIGHT * scale).round() as i32;
                if let Some((sx, sy, docked_opt, needs_move)) =
                    snap_capsule_after_drag(phys_margin, snap_phys)
                {
                    if needs_move {
                        cx.spawn(async move |_, _| {
                            let _ = move_own_window_visual_to(sx, sy);
                        })
                        .detach();
                    }
                    self.free_capsule_panel_offset = None;
                    self.capsule_placement = match docked_opt {
                        Some(right) => CapsulePlacement::Docked {
                            right,
                            center_y: Some(sy + cap_h_phys / 2),
                        },
                        None => CapsulePlacement::Free {
                            vis_x: sx,
                            vis_y: sy,
                        },
                    };
                }
            } else if let Some((pl, pt, pr, pb)) = own_window_visual_rect() {
                // Persist last manually dragged panel position for `WindowPopupPosition::RememberLast`.
                self.runtime.update_config(|c| {
                    c.remembered_window_origin = Some((pl, pt));
                });
                // FullPanel drag release: keep the panel freely in place without magnetic edge
                // snapping, while updating the capsule placement so subsequent collapse stays natural.
                let pw = (pr - pl).max(1);
                let ph = (pb - pt).max(1);
                let cap_w = (CAPSULE_IDLE_WIDTH * scale).round() as i32;
                let cap_h = (CAPSULE_IDLE_HEIGHT * scale).round() as i32;
                match self.capsule_placement {
                    CapsulePlacement::Docked {
                        right: prev_right, ..
                    } => {
                        let right = own_window_monitor_work_area()
                            .map_or(prev_right, |(wl, _, wr, _)| (pl + pr) / 2 >= (wl + wr) / 2);
                        self.capsule_placement = CapsulePlacement::Docked {
                            right,
                            center_y: Some((pt + pb) / 2),
                        };
                    }
                    CapsulePlacement::Free { .. } => {
                        let (ox, oy) = self
                            .free_capsule_panel_offset
                            .unwrap_or(((pw - cap_w) / 2, (ph - cap_h) / 2));
                        let clamped_ox = ox.clamp(0, (pw - cap_w).max(0));
                        let clamped_oy = oy.clamp(0, (ph - cap_h).max(0));
                        self.free_capsule_panel_offset = Some((clamped_ox, clamped_oy));
                        self.capsule_placement = CapsulePlacement::Free {
                            vis_x: pl + clamped_ox,
                            vis_y: pt + clamped_oy,
                        };
                    }
                }
            }
        }
        was_dragging
    }

    fn has_active_animations(&self) -> bool {
        self.shell_morph.is_some_and(|m| m.is_ticking())
            || self.theme_transition.is_some()
            || self.capsule_hover_pop_start.is_some()
            || self.capsule_settle_bounce_start.is_some()
            || self.capsule_pulse_start.is_some()
    }

    /// Schedules a VSync-aligned `window.on_next_frame` callback to step active animations.
    /// Safe to invoke from any lifecycle phase (event handlers, async tasks, next-frame
    /// callbacks, or `Render::render`): `on_next_frame` schedules and wakes the platform frame
    /// source directly without touching `current_view()`.
    fn schedule_animation_frame(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        if self.frame_scheduled || !self.has_active_animations() {
            return;
        }
        self.frame_scheduled = true;
        let weak = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                ws.frame_scheduled = false;
                ws.step_animations(window, cx);
            });
        });
    }

    /// Advances all active VSync shell animations, propagates interpolated theme state
    /// safely outside `render`, and executes completion transitions atomically.
    fn step_animations(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let now = Instant::now();

        // 1. 280ms global theme palette cross-fade.
        if let Some(tr) = &self.theme_transition {
            let raw_t = (now.saturating_duration_since(tr.started_at).as_secs_f32() * 1000.0
                / tr.duration_ms)
                .clamp(0.0, 1.0);
            let eased = ease_out_expo_cubic(raw_t);
            let current = ThemePalette::lerp(&tr.from, &tr.to, eased);
            self.rendered_palette = current.clone();
            self.history
                .update(cx, |h, cx| h.set_animated_palette(current, cx));
            if raw_t >= 1.0 {
                self.theme_transition = None;
            }
        }

        // 2. Unified zero-reflow GPU shell morph.
        if let Some(mut morph) = self.shell_morph
            && morph.is_ticking()
        {
            let (_, _, _, _, _, p, done) = morph.sample(now);
            morph.current_progress = if done { 1.0 } else { p };
            if let Some(ds) = morph.drawer_state_at(morph.current_progress) {
                self.history
                    .update(cx, |h, cx| h.set_drawer_morph(Some(ds), cx));
            }
            if !done {
                self.shell_morph = Some(morph);
                if let Some(((sx, sy), (ex, ey))) = morph.glide_window {
                    let gx = (sx as f32 + (ex - sx) as f32 * p).round() as i32;
                    let gy = (sy as f32 + (ey - sy) as f32 * p).round() as i32;
                    cx.spawn(async move |_, _| {
                        let _ = move_own_window_visual_to(gx, gy);
                    })
                    .detach();
                }
            } else {
                match morph.completion {
                    MorphCompletion::None => {
                        self.shell_morph = None;
                        if morph.drawer_morph.is_some() {
                            self.history
                                .update(cx, |h, cx| h.set_drawer_morph(None, cx));
                        }
                    }
                    MorphCompletion::ShrinkToCapsuleIdle { target_vis_origin } => {
                        // Hold the collapsed `38x58` morph frame until the microtask commits
                        // `MiniCapsuleIdle` right before `SetWindowPos`, avoiding any opaque frame.
                        self.hover_expanded_panel = false;
                        self.is_focused = false;
                        self.capsule_hover_pop_start = None;
                        morph.completion_dispatched = true;
                        self.shell_morph = Some(morph);
                        let scale = window.scale_factor();
                        let win_handle = window.window_handle();
                        let phys_w = (CAPSULE_IDLE_WIDTH * scale).round() as i32;
                        let phys_h = (CAPSULE_IDLE_HEIGHT * scale).round() as i32;
                        self.window_geom_task = Some(cx.spawn(async move |this, cx| {
                            let _ = win_handle.update(cx, |_, _, cx| {
                                let _ = this.update(cx, |ws, cx| {
                                    ws.shell_morph = None;
                                    ws.stage = FloatingStage::MiniCapsuleIdle;
                                    ws.capsule_settle_bounce_start = Some(Instant::now());
                                    ws.history.update(cx, |h, cx| h.set_drawer_morph(None, cx));
                                    cx.notify();
                                });
                            });
                            sync_native_shadow_region_scaled(scale, CAPSULE_IDLE_RADIUS);
                            let placed = target_vis_origin.is_some_and(|(tx, ty)| {
                                apply_own_window_visual_bounds(tx, ty, phys_w, phys_h, Some(true))
                            });
                            if !placed {
                                let _ = win_handle.update(cx, |_, window, _| {
                                    resize_visual_window(
                                        window,
                                        CAPSULE_IDLE_WIDTH,
                                        CAPSULE_IDLE_HEIGHT,
                                    );
                                });
                            }
                            let cursor_still_on_capsule =
                                is_cursor_over_own_window().unwrap_or(false);
                            let _ = win_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |ws, cx| {
                                    ws.is_pointer_over = cursor_still_on_capsule;
                                    ws.suppress_hover_until_leave = cursor_still_on_capsule;
                                    if !cursor_still_on_capsule {
                                        ws.hover_entered_at = None;
                                    }
                                    ws.schedule_animation_frame(window, cx);
                                    cx.notify();
                                });
                                if !placed {
                                    window.refresh();
                                }
                            });
                        }));
                    }
                    MorphCompletion::ShrinkToSlimPanel {
                        target_origin,
                        target_height,
                        apply_slim,
                    } => {
                        // Keep the terminal `drawer_t = 0.0` slim morph frame pinned until the
                        // microtask commits `is_slim = true` immediately prior to vblank-aligned
                        // `SetWindowPos + RedrawWindow` so zero crushed dual-pane frames occur.
                        let slim_w = self.slim_width();
                        morph.completion_dispatched = true;
                        self.shell_morph = Some(morph);
                        let scale = window.scale_factor();
                        let win_handle = window.window_handle();
                        let phys_w = (slim_w * scale).round() as i32;
                        let phys_h = (target_height * scale).round() as i32;
                        let edge_margin_phys = (DOCK_MARGIN_LOGICAL * scale).round() as i32;
                        self.window_geom_task = Some(cx.spawn(async move |this, cx| {
                            let _ = win_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |ws, cx| {
                                    ws.shell_morph = None;
                                    ws.history.update(cx, |h, cx| {
                                        h.set_drawer_morph(None, cx);
                                        if apply_slim {
                                            h.apply_slim_mode(true, window, cx);
                                        }
                                    });
                                    cx.notify();
                                });
                            });
                            sync_native_shadow_region_scaled(scale, LayoutSpec::WINDOW_RADIUS);
                            let placed = if let Some((tx, ty)) = target_origin {
                                apply_own_window_visual_bounds(tx, ty, phys_w, phys_h, None)
                            } else {
                                resize_own_window_clamped(phys_w, phys_h, None, edge_margin_phys)
                                    .is_some()
                            };
                            if !placed {
                                let _ = win_handle.update(cx, |_, window, _| {
                                    resize_visual_window(window, slim_w, target_height);
                                });
                            }
                            let _ = win_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |ws, cx| {
                                    ws.schedule_animation_frame(window, cx);
                                    if !placed {
                                        cx.notify();
                                    }
                                });
                                if !placed {
                                    window.refresh();
                                }
                            });
                        }));
                    }
                }
            }
        }

        // 3. Capsule micro animations (hover spring, landing bounce, capture pulse).
        if let Some(s) = self.capsule_hover_pop_start
            && now.saturating_duration_since(s).as_secs_f32() * 1000.0
                >= MotionSpec::CAPSULE_HOVER_SPRING_MS
        {
            self.capsule_hover_pop_start = None;
        }
        if let Some(s) = self.capsule_settle_bounce_start
            && now.saturating_duration_since(s).as_secs_f32() * 1000.0
                >= MotionSpec::CAPSULE_SETTLE_TOTAL_MS
        {
            self.capsule_settle_bounce_start = None;
        }
        if let Some(s) = self.capsule_pulse_start
            && now.saturating_duration_since(s).as_secs_f32() * 1000.0 >= CAPSULE_PULSE_MS
        {
            self.capsule_pulse_start = None;
        }

        if self.has_active_animations() {
            self.schedule_animation_frame(window, cx);
        }
        cx.notify();
    }

    fn schedule_clamped_resize(
        &mut self,
        visual_w: f32,
        visual_h: f32,
        preferred_origin: Option<(i32, i32)>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        let scale = window.scale_factor();
        let win_handle = window.window_handle();
        let phys_w = (visual_w * scale).round() as i32;
        let phys_h = (visual_h * scale).round() as i32;
        let phys_margin = (DOCK_MARGIN_LOGICAL * scale).round() as i32;
        self.mark_programmatic_resize(360);
        self.pending_stage_transition = false;
        self.window_geom_task = Some(cx.spawn(async move |_, cx| {
            sync_native_shadow_region_scaled(scale, LayoutSpec::WINDOW_RADIUS);
            let settled = resize_own_window_clamped(phys_w, phys_h, preferred_origin, phys_margin);
            if settled.is_none() {
                let _ = win_handle.update(cx, |_, window, _| {
                    resize_visual_window(window, visual_w, visual_h);
                });
            }
        }));
    }

    /// Performs a zero-reflow pure-GPU `ShellMorphAnim` drawer toggle between `328px` slim and
    /// `680px` dual-pane modes (`180ms`), interpolating exact local `(from_x, from_y)` coordinates
    /// so partial boundary clamping never produces a 1-frame jump.
    pub fn toggle_compact_animated(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.stage != FloatingStage::FullPanel {
            return;
        }
        if self.shell_morph.is_some_and(|m| m.is_closing_to_idle()) {
            return;
        }
        self.flush_custom_panel_size(window, cx);
        self.mark_programmatic_resize(420);
        self.pending_stage_transition = false;

        let cur_h = self.current_visual_height(window);
        let dual_w = self.dual_width();
        let slim_w = self.slim_width();
        let cfg = self.runtime.snapshot_config();

        if let Some(m) = self.shell_morph
            && m.is_closing_to_slim()
        {
            self.window_geom_task = None;
            let (cx_loc, cy_loc, cw, ch, _, p) = m.sample_current();
            let cur_t = m.drawer_state_at(p).map_or(0.0, |d| d.progress);
            self.history.update(cx, |h, cx| {
                h.set_drawer_morph(
                    Some(DrawerMorphState {
                        progress: cur_t,
                        slim_width: slim_w,
                        dual_width: dual_w,
                    }),
                    cx,
                );
            });
            self.shell_morph = Some(ShellMorphAnim {
                from_x: cx_loc,
                from_y: cy_loc,
                from_w: cw,
                from_h: ch,
                from_r: LayoutSpec::WINDOW_RADIUS,
                to_x: 0.0,
                to_y: 0.0,
                to_w: dual_w,
                to_h: cur_h,
                to_r: LayoutSpec::WINDOW_RADIUS,
                inner_w: dual_w,
                inner_h: cur_h,
                fade_content: false,
                drawer_morph: Some(DrawerMorphSpec {
                    from_t: cur_t,
                    to_t: 1.0,
                    slim_w,
                    dual_w,
                }),
                glide_window: None,
                completion: MorphCompletion::None,
                started_at: Some(Instant::now()),
                current_progress: 0.0,
                completion_dispatched: false,
                duration_ms: MotionSpec::DRAWER_EXPAND_MS,
            });
            self.schedule_animation_frame(window, cx);
            cx.notify();
            return;
        }

        let active_drawer_sample = self
            .shell_morph
            .filter(|m| m.drawer_morph.is_some())
            .map(|m| {
                let (lx, ly, lw, lh, _, p) = m.sample_current();
                let dt = m.drawer_state_at(p).map_or(1.0, |d| d.progress);
                (lx, ly, lw, lh, dt)
            });

        self.shell_morph = None;
        self.window_geom_task = None;

        let target_slim = !self.history.read(cx).is_slim();
        let scale = window.scale_factor().max(0.5);
        let win_handle = window.window_handle();
        let edge_margin_phys = (DOCK_MARGIN_LOGICAL * scale).round() as i32;

        if !target_slim {
            // Slim -> Dual: pre-calculate clamped physical target origin `(sx, sy)` and
            // pre-commit `shell_morph` at `started_at: None` (`p = 0.0`, `drawer_t = 0.0`) before
            // `DwmFlush + SetWindowPos + RedrawWindow` so Frame 0 matches exact Slim pixels.
            let can_animate = cfg.smooth_collapse_animation && dual_w >= slim_w;
            let pre_origin = own_window_visual_origin();
            self.pre_expand_origin = pre_origin;
            self.expanded_settled_origin = None;
            let phys_w = (dual_w * scale).round() as i32;
            let phys_h = (cur_h * scale).round() as i32;
            let predicted =
                predict_clamped_visual_origin(phys_w, phys_h, pre_origin, edge_margin_phys);
            let (from_x, from_y) = match (pre_origin, predicted) {
                (Some((px_x, px_y)), Some((sx, sy))) => (
                    ((px_x - sx) as f32 / scale).clamp(0.0, (dual_w - slim_w).max(0.0)),
                    (px_y - sy) as f32 / scale,
                ),
                _ => (0.0, 0.0),
            };

            self.window_geom_task = Some(cx.spawn(async move |this, cx| {
                let _ = win_handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |ws, cx| {
                        ws.expanded_settled_origin = predicted;
                        if can_animate {
                            ws.history.update(cx, |h, cx| {
                                h.prepare_expand_to_dual(slim_w, dual_w, cx);
                            });
                            ws.shell_morph = Some(ShellMorphAnim {
                                from_x,
                                from_y,
                                from_w: slim_w,
                                from_h: cur_h,
                                from_r: LayoutSpec::WINDOW_RADIUS,
                                to_x: 0.0,
                                to_y: 0.0,
                                to_w: dual_w,
                                to_h: cur_h,
                                to_r: LayoutSpec::WINDOW_RADIUS,
                                inner_w: dual_w,
                                inner_h: cur_h,
                                fade_content: false,
                                drawer_morph: Some(DrawerMorphSpec {
                                    from_t: 0.0,
                                    to_t: 1.0,
                                    slim_w,
                                    dual_w,
                                }),
                                glide_window: None,
                                completion: MorphCompletion::None,
                                started_at: None,
                                current_progress: 0.0,
                                completion_dispatched: false,
                                duration_ms: MotionSpec::DRAWER_EXPAND_MS,
                            });
                        } else {
                            ws.shell_morph = None;
                            ws.history.update(cx, |h, cx| {
                                h.set_drawer_morph(None, cx);
                                h.apply_slim_mode(false, window, cx);
                            });
                        }
                        cx.notify();
                    });
                });

                sync_native_shadow_region_scaled(scale, LayoutSpec::WINDOW_RADIUS);
                let placed = if let Some((sx, sy)) = predicted {
                    apply_own_window_visual_bounds(sx, sy, phys_w, phys_h, None)
                } else {
                    resize_own_window_clamped(phys_w, phys_h, pre_origin, edge_margin_phys)
                        .is_some()
                };
                if !placed {
                    let _ = win_handle.update(cx, |_, window, _| {
                        resize_visual_window(window, dual_w, cur_h);
                    });
                }

                let _ = win_handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |ws, cx| {
                        if can_animate {
                            if let Some(morph) = ws.shell_morph.as_mut() {
                                morph.started_at = Some(Instant::now());
                            }
                            ws.history.update(cx, |h, cx| {
                                h.refresh_locale_placeholders(window, cx);
                            });
                        }
                        ws.schedule_animation_frame(window, cx);
                        if !placed {
                            cx.notify();
                        }
                    });
                    if !placed {
                        window.refresh();
                    }
                });
            }));
        } else {
            let can_animate = cfg.smooth_collapse_animation && slim_w <= dual_w;
            let phys_dual_w = (dual_w * scale).round() as i32;
            let phys_slim_w = (slim_w * scale).round() as i32;
            let phys_h = (cur_h * scale).round() as i32;
            let work_area = own_window_monitor_work_area();
            let (target_origin, to_x, to_y) = if let Some(cur_origin) = own_window_visual_origin() {
                let (tx, ty, lx, ly) = compute_slim_collapse_target(
                    cur_origin,
                    self.expanded_settled_origin,
                    self.pre_expand_origin,
                    work_area,
                    (phys_dual_w, phys_slim_w, phys_h, edge_margin_phys),
                    scale,
                );
                (Some((tx, ty)), lx, ly)
            } else {
                (None, 0.0, 0.0)
            };
            self.pre_expand_origin = None;
            self.expanded_settled_origin = None;

            if !can_animate {
                self.window_geom_task = Some(cx.spawn(async move |this, cx| {
                    let _ = win_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |ws, cx| {
                            ws.shell_morph = None;
                            ws.history.update(cx, |h, cx| {
                                h.set_drawer_morph(None, cx);
                                h.apply_slim_mode(true, window, cx);
                            });
                            cx.notify();
                        });
                    });
                    sync_native_shadow_region_scaled(scale, LayoutSpec::WINDOW_RADIUS);
                    let placed = if let Some((tx, ty)) = target_origin {
                        apply_own_window_visual_bounds(tx, ty, phys_slim_w, phys_h, None)
                    } else {
                        resize_own_window_clamped(phys_slim_w, phys_h, None, edge_margin_phys)
                            .is_some()
                    };
                    if !placed {
                        let _ = win_handle.update(cx, |_, window, _| {
                            resize_visual_window(window, slim_w, cur_h);
                        });
                    }
                    let _ = win_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |ws, cx| {
                            ws.frame_scheduled = false;
                            if !placed {
                                cx.notify();
                            }
                        });
                        if !placed {
                            window.refresh();
                        }
                    });
                }));
                return;
            }

            let (start_x, start_y, start_w, start_h, start_t) =
                active_drawer_sample.unwrap_or((0.0, 0.0, dual_w, cur_h, 1.0));
            self.history.update(cx, |h, cx| {
                h.prepare_collapse_to_slim(slim_w, dual_w, start_t, cx);
            });
            self.shell_morph = Some(ShellMorphAnim {
                from_x: start_x,
                from_y: start_y,
                from_w: start_w,
                from_h: start_h,
                from_r: LayoutSpec::WINDOW_RADIUS,
                to_x,
                to_y,
                to_w: slim_w,
                to_h: cur_h,
                to_r: LayoutSpec::WINDOW_RADIUS,
                inner_w: dual_w,
                inner_h: cur_h,
                fade_content: false,
                drawer_morph: Some(DrawerMorphSpec {
                    from_t: start_t,
                    to_t: 0.0,
                    slim_w,
                    dual_w,
                }),
                glide_window: None,
                completion: MorphCompletion::ShrinkToSlimPanel {
                    target_origin,
                    target_height: cur_h,
                    apply_slim: true,
                },
                started_at: Some(Instant::now()),
                current_progress: 0.0,
                completion_dispatched: false,
                duration_ms: MotionSpec::DRAWER_COLLAPSE_MS,
            });
            self.schedule_animation_frame(window, cx);
            cx.notify();
        }
    }

    /// Immediately applies the active theme palette without waiting for a hidden window's
    /// VSync frame callback (essential when theme changes occur inside the independent Settings
    /// window while the main panel is `SW_HIDE` or resting in `MiniCapsuleIdle`).
    pub fn apply_theme_immediately(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let cfg = self.runtime.snapshot_config();
        let next_sig = ThemeSignature::from_config(&cfg, window.appearance());
        let to = ThemePalette::resolve_for_config(&cfg, window.appearance());
        self.active_theme_sig = next_sig;
        self.rendered_palette = to.clone();
        self.theme_transition = None;
        self.frame_scheduled = false;
        sync_component_theme(&to, Some(window), cx);
        self.history
            .update(cx, |h, cx| h.set_animated_palette(to, cx));
        cx.notify();
    }

    /// Triggers a `280ms` VSync-driven global `ThemePalette::lerp` cross-fade.
    fn sync_theme_transition(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let cfg = self.runtime.snapshot_config();
        let next_sig = ThemeSignature::from_config(&cfg, window.appearance());
        if next_sig == self.active_theme_sig {
            return;
        }
        self.active_theme_sig = next_sig;
        let from = self.rendered_palette.clone();
        let to = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&to, Some(window), cx);

        self.theme_transition = Some(ThemeTransition {
            from,
            to,
            started_at: Instant::now(),
            duration_ms: MotionSpec::THEME_CROSSFADE_MS,
        });
        self.schedule_animation_frame(window, cx);
        cx.notify();
    }

    fn current_visual_height(&self, window: &Window) -> f32 {
        let raw_h = (f32::from(window.viewport_size().height) - WINDOW_SHADOW_MARGIN * 2.0).round();
        if raw_h >= f32::from(AppConfig::PANEL_HEIGHT_MIN) {
            raw_h.clamp(
                f32::from(AppConfig::PANEL_HEIGHT_MIN),
                f32::from(AppConfig::PANEL_HEIGHT_MAX),
            )
        } else {
            self.base_height()
        }
    }

    /// Smoothly morphs the active floating panel (`328x420` slim or `680x420` dual) directly
    /// into the `38x58` vertical oval mini-capsule (`220ms` zero-reflow GPU morph + landing bounce),
    /// converging to the exact physical capsule coordinates without any end-of-animation jump.
    pub fn enter_mini_capsule_idle(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.stage == FloatingStage::MiniCapsuleIdle {
            return;
        }
        if self.shell_morph.is_some_and(|m| m.is_closing_to_idle()) {
            return;
        }
        self.flush_custom_panel_size(window, cx);
        self.mark_programmatic_resize(480);
        self.is_focused = false;
        self.hover_entered_at = None;
        self.hover_left_at = None;
        self.suppress_hover_until_leave = self.is_pointer_over;
        self.capsule_hover_pop_start = None;
        self.mark_programmatic_resize(360);
        self.pending_stage_transition = false;
        self.window_geom_task = None;
        self.history
            .update(cx, |h, cx| h.set_drawer_morph(None, cx));
        if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
            sm.mark_hidden();
        }

        let now = Instant::now();
        let scale = window.scale_factor().max(0.5);
        let cur_h = self.current_visual_height(window);
        let cur_w = if !self.history.read(cx).is_slim() {
            self.dual_width()
        } else {
            self.slim_width()
        };
        let (from_x, from_y, from_w, from_h, from_r) = if let Some(m) = self.shell_morph {
            let (cx_loc, cy_loc, cw, ch, cr, _) = m.sample_current();
            (cx_loc, cy_loc, cw, ch, cr)
        } else {
            (0.0, 0.0, cur_w, cur_h, LayoutSpec::WINDOW_RADIUS)
        };

        let phys_cap_w = (CAPSULE_IDLE_WIDTH * scale).round() as i32;
        let phys_cap_h = (CAPSULE_IDLE_HEIGHT * scale).round() as i32;
        let phys_cap_margin = (CAPSULE_DOCK_MARGIN_LOGICAL * scale).round() as i32;
        let phys_overhang = (CAPSULE_OVERHANG_ALLOWANCE_LOGICAL * scale).round() as i32;

        let (target_vis_origin, to_x, to_y, glide_window) = if let (Some(panel_rect), Some(work)) =
            (own_window_visual_rect(), own_window_monitor_work_area())
        {
            let plan = compute_capsule_collapse_plan(
                panel_rect,
                work,
                self.capsule_placement,
                (phys_cap_w, phys_cap_h, phys_cap_margin, phys_overhang),
                scale,
            );
            self.capsule_placement = plan.updated_placement;
            (
                Some((plan.cap_x, plan.cap_y)),
                plan.to_local_x,
                plan.to_local_y,
                plan.glide_window,
            )
        } else {
            (
                None,
                cur_w - CAPSULE_IDLE_WIDTH,
                (cur_h - CAPSULE_IDLE_HEIGHT) * 0.5,
                None,
            )
        };

        let animate = self.runtime.snapshot_config().smooth_collapse_animation;
        if !animate {
            let win_handle = window.window_handle();
            self.hover_expanded_panel = false;
            self.is_focused = false;
            self.shell_morph = None;
            self.stage = FloatingStage::MiniCapsuleIdle;
            self.window_geom_task = Some(cx.spawn(async move |this, cx| {
                sync_native_shadow_region_scaled(scale, CAPSULE_IDLE_RADIUS);
                let placed = target_vis_origin.is_some_and(|(tx, ty)| {
                    apply_own_window_visual_bounds(tx, ty, phys_cap_w, phys_cap_h, Some(true))
                });
                if !placed {
                    let _ = win_handle.update(cx, |_, window, _| {
                        resize_visual_window(window, CAPSULE_IDLE_WIDTH, CAPSULE_IDLE_HEIGHT);
                    });
                }
                let cursor_still_on_capsule = is_cursor_over_own_window().unwrap_or(false);
                let _ = win_handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |ws, cx| {
                        ws.is_pointer_over = cursor_still_on_capsule;
                        ws.suppress_hover_until_leave = cursor_still_on_capsule;
                        if !cursor_still_on_capsule {
                            ws.hover_entered_at = None;
                        }
                        ws.frame_scheduled = false;
                        cx.notify();
                    });
                    window.refresh();
                });
            }));
            cx.notify();
            return;
        }

        self.shell_morph = Some(ShellMorphAnim {
            from_x,
            from_y,
            from_w,
            from_h,
            from_r,
            to_x,
            to_y,
            to_w: CAPSULE_IDLE_WIDTH,
            to_h: CAPSULE_IDLE_HEIGHT,
            to_r: CAPSULE_IDLE_RADIUS,
            inner_w: cur_w,
            inner_h: cur_h,
            fade_content: true,
            drawer_morph: None,
            glide_window,
            completion: MorphCompletion::ShrinkToCapsuleIdle { target_vis_origin },
            started_at: Some(now),
            current_progress: 0.0,
            completion_dispatched: false,
            duration_ms: MotionSpec::CAPSULE_COLLAPSE_MS,
        });
        self.schedule_animation_frame(window, cx);
        cx.notify();
    }

    /// Returns `true` when resting peacefully in mini-capsule standby with no active animations.
    pub fn is_quiet_capsule_idle(&self) -> bool {
        self.stage == FloatingStage::MiniCapsuleIdle
            && !self.is_pointer_over
            && self.shell_morph.is_none()
            && self.capsule_hover_pop_start.is_none()
            && self.capsule_pulse_start.is_none()
    }

    /// Returns `true` while hover-open or hover-leave timers need 16ms poll cadence.
    pub fn needs_fast_hover_poll(&self) -> bool {
        (self.stage == FloatingStage::FullPanel && self.hover_expanded_panel)
            || (self.stage == FloatingStage::MiniCapsuleIdle
                && self.is_pointer_over
                && self.hover_entered_at.is_some())
    }

    /// Drops transient preview caches and lazy views held while resting in capsule/tray standby.
    pub fn reclaim_idle_caches(&mut self, cx: &mut Context<'_, Self>) -> Option<Arc<Image>> {
        self.history.update(cx, |h, _| h.reclaim_idle_caches())
    }

    /// Expands cleanly from the `38x58` mini-capsule directly into the full slim (`328x420`)
    /// or dual-pane (`680x420`) floating panel using exact local `(from_x, from_y) -> (0, 0)`
    /// coordinates pre-committed prior to `SetWindowPos`, eliminating any first-frame flash.
    pub fn restore_full_panel(
        &mut self,
        allow_expand: bool,
        from_hover: bool,
        anchor_at_capsule: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let now = Instant::now();
        if !from_hover {
            self.is_focused = true;
            self.hover_expanded_panel = false;
        }
        self.hover_entered_at = None;
        self.hover_left_at = None;
        self.capsule_hover_pop_start = None;
        self.capsule_settle_bounce_start = None;

        // If currently morphing back down to the mini-capsule (including while waiting for the
        // completion microtask), cancel any pending shrink and reverse seamlessly in place.
        if allow_expand
            && self.stage == FloatingStage::FullPanel
            && let Some(m) = self.shell_morph
            && m.is_closing_to_idle()
        {
            self.window_geom_task = None;
            self.mark_programmatic_resize(360);
            self.pending_stage_transition = false;
            self.suppress_hover_until_leave = false;
            let (cx_loc, cy_loc, cw, ch, cr, _) = m.sample_current();
            let target_w = if !self.history.read(cx).is_slim() {
                self.dual_width()
            } else {
                self.slim_width()
            };
            let target_h = self.base_height();
            if from_hover {
                self.hover_expanded_panel = true;
            }
            self.history
                .update(cx, |h, cx| h.set_drawer_morph(None, cx));
            self.shell_morph = Some(ShellMorphAnim {
                from_x: cx_loc,
                from_y: cy_loc,
                from_w: cw,
                from_h: ch,
                from_r: cr,
                to_x: 0.0,
                to_y: 0.0,
                to_w: target_w,
                to_h: target_h,
                to_r: LayoutSpec::WINDOW_RADIUS,
                inner_w: target_w,
                inner_h: target_h,
                fade_content: true,
                drawer_morph: None,
                glide_window: None,
                completion: MorphCompletion::None,
                started_at: Some(now),
                current_progress: 0.0,
                completion_dispatched: false,
                duration_ms: MotionSpec::FULL_EXPAND_MS,
            });
            self.schedule_animation_frame(window, cx);
            cx.notify();
            return;
        }

        let was_standby = self.stage != FloatingStage::FullPanel;
        if !was_standby || !allow_expand || (self.pending_stage_transition && from_hover) {
            cx.notify();
            return;
        }

        self.shell_morph = None;
        self.mark_programmatic_resize(480);
        self.pending_stage_transition = true;
        self.hover_expanded_panel = from_hover;

        let (start_w, start_h, start_r) =
            (CAPSULE_IDLE_WIDTH, CAPSULE_IDLE_HEIGHT, CAPSULE_IDLE_RADIUS);

        let target_w = if !self.history.read(cx).is_slim() {
            self.dual_width()
        } else {
            self.slim_width()
        };
        let target_h = self.base_height();
        let scale = window.scale_factor().max(0.5);
        let win_handle = window.window_handle();
        let phys_w = (target_w * scale).round() as i32;
        let phys_h = (target_h * scale).round() as i32;
        let phys_margin = (DOCK_MARGIN_LOGICAL * scale).round() as i32;

        let cfg = self.runtime.snapshot_config();
        let teleport_to_popup_pos =
            !anchor_at_capsule && !from_hover && cfg.popup_position != WindowPopupPosition::AutoEdge;
        let animate_expand = cfg.smooth_collapse_animation && !teleport_to_popup_pos;
        let (target_panel_origin, from_x, from_y) = if teleport_to_popup_pos
            && let Some((px_x, px_y)) = compute_popup_visual_origin(PopupPositionInput {
                mode: cfg.popup_position,
                phys_w,
                phys_h,
                margin: phys_margin,
                cursor_pos: cursor_screen_pos(),
                cursor_work_area: cursor_monitor_work_area(),
                remembered_origin: cfg.remembered_window_origin,
                fallback_work_area: own_window_monitor_work_area(),
            }) {
            (Some((px_x, px_y)), 0.0, 0.0)
        } else if let (Some(cap_rect), Some(work)) =
            (own_window_visual_rect(), own_window_monitor_work_area())
        {
            let (px_x, px_y, new_free_offset) = compute_panel_bounds_from_capsule(
                cap_rect,
                work,
                self.capsule_placement,
                self.free_capsule_panel_offset,
                phys_w,
                phys_h,
                phys_margin,
            );
            if new_free_offset.is_some() {
                self.free_capsule_panel_offset = new_free_offset;
            }
            let lx = (cap_rect.0 - px_x) as f32 / scale;
            let ly = (cap_rect.1 - px_y) as f32 / scale;
            (Some((px_x, px_y)), lx, ly)
        } else {
            (None, 0.0, 0.0)
        };

        self.window_geom_task = Some(cx.spawn(async move |this, cx| {
            // Step 1: Pre-commit FullPanel stage and exact `(from_x, from_y)` morph into memory
            // before calling `SetWindowPos`, so the first painted frame at the new window size
            // matches the capsule's exact screen coordinates with 0.0px shift.
            let _ = win_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |ws, cx| {
                    ws.pending_stage_transition = false;
                    ws.frame_scheduled = false;
                    ws.stage = FloatingStage::FullPanel;
                    let dirty = ws.history_snapshot_dirty;
                    ws.history_snapshot_dirty = false;
                    ws.history.update(cx, |h, cx| {
                        h.set_drawer_morph(None, cx);
                        h.prepare_for_invocation(dirty, window, cx);
                    });
                    if animate_expand {
                        ws.shell_morph = Some(ShellMorphAnim {
                            from_x,
                            from_y,
                            from_w: start_w,
                            from_h: start_h,
                            from_r: start_r,
                            to_x: 0.0,
                            to_y: 0.0,
                            to_w: target_w,
                            to_h: target_h,
                            to_r: LayoutSpec::WINDOW_RADIUS,
                            inner_w: target_w,
                            inner_h: target_h,
                            fade_content: true,
                            drawer_morph: None,
                            glide_window: None,
                            completion: MorphCompletion::None,
                            started_at: None,
                            current_progress: 0.0,
                            completion_dispatched: false,
                            duration_ms: MotionSpec::FULL_EXPAND_MS,
                        });
                    } else {
                        ws.shell_morph = None;
                    }
                    cx.notify();
                });
            });

            // Step 2: Atomically relocate and resize the native HWND in one `SetWindowPos` call
            // outside GPUI's `App` borrow (no synchronous `RDW_UPDATENOW` re-entrancy).
            sync_native_shadow_region_scaled(scale, LayoutSpec::WINDOW_RADIUS);
            let placed = if let Some((px_x, px_y)) = target_panel_origin {
                apply_own_window_visual_bounds(px_x, px_y, phys_w, phys_h, None)
            } else {
                resize_own_window_clamped(phys_w, phys_h, None, phys_margin).is_some()
            };
            if !placed {
                let _ = win_handle.update(cx, |_, window, _| {
                    resize_visual_window(window, target_w, target_h);
                });
            }

            // Step 3: Reset animation start timestamp to post-resize `now`, activate focus (when
            // non-hover), and immediately schedule VSync frames.
            let _ = win_handle.update(cx, |_, window, cx| {
                #[cfg(not(target_os = "windows"))]
                if !from_hover {
                    window.activate_window();
                }
                let _ = this.update(cx, |ws, cx| {
                    if let Some(morph) = ws.shell_morph.as_mut() {
                        morph.started_at = Some(Instant::now());
                    }
                    ws.history.update(cx, |h, cx| {
                        h.arm_pointer_hover_guard();
                        if !from_hover && !h.has_hotkey_repeat_guard() {
                            h.focus_search(window, cx);
                        }
                    });
                    ws.schedule_animation_frame(window, cx);
                    cx.notify();
                });
                if !placed {
                    window.refresh();
                }
            });
            #[cfg(target_os = "windows")]
            if !from_hover {
                bring_own_window_to_front(cfg.blur_behavior != WindowBlurBehavior::AutoHide);
            }
        }));
    }

    pub fn tick_capsule_hover(
        &mut self,
        now: Instant,
        effective_over: Option<bool>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if is_blind_dragging() {
            return false;
        }
        let mut left_window = false;
        if let Some(over) = effective_over
            && self.is_pointer_over != over
        {
            self.is_pointer_over = over;
            if over {
                if !self.suppress_hover_until_leave {
                    self.hover_entered_at = Some(now);
                    self.hover_left_at = None;
                    if self.stage == FloatingStage::MiniCapsuleIdle
                        && !self.pending_stage_transition
                    {
                        self.capsule_hover_pop_start = Some(now);
                        self.capsule_settle_bounce_start = None;
                        self.schedule_animation_frame(window, cx);
                    } else if self.stage == FloatingStage::FullPanel
                        && self.capsule_expand_trigger == CapsuleExpandTrigger::Hover
                        && self.shell_morph.is_some_and(|m| m.is_closing_to_idle())
                    {
                        self.restore_full_panel(true, true, true, window, cx);
                    }
                }
            } else {
                left_window = true;
                self.suppress_hover_until_leave = false;
                self.hover_left_at = Some(now);
                self.hover_entered_at = None;
                if self.stage == FloatingStage::MiniCapsuleIdle {
                    self.capsule_hover_pop_start = None;
                }
            }
            cx.notify();
        }

        if self.pending_stage_transition {
            return left_window;
        }

        match self.stage {
            FloatingStage::MiniCapsuleIdle => {
                if self.capsule_expand_trigger == CapsuleExpandTrigger::Hover
                    && self.is_pointer_over
                    && !self.suppress_hover_until_leave
                    && let Some(entered) = self.hover_entered_at
                    && now.duration_since(entered)
                        >= Duration::from_millis(MotionSpec::CAPSULE_HOVER_OPEN_MS)
                {
                    self.restore_full_panel(true, true, true, window, cx);
                }
            }
            FloatingStage::FullPanel => {
                let already_closing = self.shell_morph.is_some_and(|m| m.is_closing_to_idle());
                let editing = self.history.read(cx).is_editing_inline();
                if self.hover_expanded_panel
                    && !self.window_pinned
                    && !self.is_focused
                    && !editing
                    && !already_closing
                    && !self.is_pointer_over
                    && let Some(left) = self.hover_left_at
                    && now.duration_since(left) >= Duration::from_millis(CAPSULE_LEAVE_COLLAPSE_MS)
                {
                    self.enter_mini_capsule_idle(window, cx);
                }
            }
        }
        left_window
    }

    pub fn refresh_events(
        &mut self,
        history_changed: bool,
        config_changed: bool,
        update_changed: bool,
        main_hidden: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if config_changed {
            let cfg = self.runtime.snapshot_config();
            self.capsule_expand_trigger = cfg.capsule_expand_trigger;
            if main_hidden || self.stage == FloatingStage::MiniCapsuleIdle {
                self.apply_theme_immediately(window, cx);
            } else {
                self.sync_theme_transition(window, cx);
            }
            let next_scale_pct = cfg.normalized_ui_scale_percent();
            if next_scale_pct != self.active_ui_scale_percent {
                self.active_ui_scale_percent = next_scale_pct;
                if self.stage == FloatingStage::FullPanel {
                    let target_w = if !self.history.read(cx).is_slim() {
                        self.dual_width()
                    } else {
                        self.slim_width()
                    };
                    let target_h = self.base_height();
                    self.schedule_clamped_resize(target_w, target_h, None, window, cx);
                }
            }
            self.history.update(cx, |view, cx| {
                view.refresh_locale_placeholders(window, cx);
                view.refresh_items(cx);
            });
        }

        if history_changed {
            if self.stage == FloatingStage::MiniCapsuleIdle {
                self.history_snapshot_dirty = true;
                self.capsule_pulse_start = Some(Instant::now());
                self.schedule_animation_frame(window, cx);
            } else {
                self.history_snapshot_dirty = false;
                self.history.update(cx, |view, cx| {
                    view.refresh_items(cx);
                });
            }
        } else if update_changed {
            self.history.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }
}

impl Render for AppWorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let now = Instant::now();
        if !self.has_active_animations() {
            let cfg = self.runtime.snapshot_config();
            let resolved = ThemeSignature::from_config(&cfg, window.appearance());
            if resolved != self.active_theme_sig && self.theme_transition.is_none() {
                self.sync_theme_transition(window, cx);
            }
        }

        self.schedule_animation_frame(window, cx);
        self.maybe_schedule_custom_panel_size_persist(window, cx);

        let palette = self.rendered_palette.clone();
        let is_capsule_mode = self.stage == FloatingStage::MiniCapsuleIdle;

        let morph_sample = self.shell_morph.map(|m| (m, m.sample_current()));

        let capsule_scale = if self.stage == FloatingStage::MiniCapsuleIdle {
            if let Some(pop_start) = self.capsule_hover_pop_start {
                let t = (now.saturating_duration_since(pop_start).as_secs_f32() * 1000.0
                    / MotionSpec::CAPSULE_HOVER_SPRING_MS)
                    .clamp(0.0, 1.0);
                1.0 + (MotionSpec::CAPSULE_HOVER_ICON_SCALE - 1.0) * spring_overshoot(t)
            } else if let Some(bounce_start) = self.capsule_settle_bounce_start {
                let ms = now.saturating_duration_since(bounce_start).as_secs_f32() * 1000.0;
                if ms < MotionSpec::CAPSULE_SETTLE_DOWN_MS {
                    let p = ease_out_expo_cubic(
                        (ms / MotionSpec::CAPSULE_SETTLE_DOWN_MS).clamp(0.0, 1.0),
                    );
                    lerp_f32(1.0, MotionSpec::CAPSULE_SETTLE_MIN_SCALE, p)
                } else {
                    let p = ease_out_expo_cubic(
                        ((ms - MotionSpec::CAPSULE_SETTLE_DOWN_MS)
                            / MotionSpec::CAPSULE_SETTLE_UP_MS)
                            .clamp(0.0, 1.0),
                    );
                    lerp_f32(MotionSpec::CAPSULE_SETTLE_MIN_SCALE, 1.0, p)
                }
            } else {
                1.0
            }
        } else {
            1.0
        };

        let (morph_content_opacity, morph_capsule_mark_opacity) = match morph_sample {
            Some((m, (_, _, _, _, _, p))) if m.fade_content => {
                if m.is_closing_to_idle() {
                    (
                        (1.0 - p * 2.2).clamp(0.0, 1.0),
                        ((p - 0.55) / 0.45).clamp(0.0, 1.0),
                    )
                } else {
                    (
                        ((p - 0.20) / 0.80).clamp(0.0, 1.0),
                        (1.0 - p * 3.5).clamp(0.0, 1.0),
                    )
                }
            }
            _ => (1.0, 0.0),
        };

        let capsule_pulse_strength = if self.stage == FloatingStage::MiniCapsuleIdle {
            self.capsule_pulse_start.map_or(0.0, |start| {
                let t = (now.saturating_duration_since(start).as_secs_f32() * 1000.0
                    / CAPSULE_PULSE_MS)
                    .clamp(0.0, 1.0);
                if t < 0.25 {
                    t / 0.25
                } else {
                    1.0 - (t - 0.25) / 0.75
                }
            })
        } else {
            0.0
        };

        let capsule_style = if is_capsule_mode {
            Some(capsule_surface_style(
                &palette,
                self.is_pointer_over,
                is_blind_dragging(),
                capsule_pulse_strength,
            ))
        } else {
            None
        };

        let body: AnyElement = match self.stage {
            FloatingStage::MiniCapsuleIdle => {
                let act = Rc::clone(&self.on_action);
                if let Some(style) = capsule_style.as_ref() {
                    render_idle_mini_capsule(
                        capsule_scale,
                        1.0,
                        style,
                        &palette,
                        Rc::new(move || act(ShellAction::CapsuleExpandFull)),
                    )
                } else {
                    div().into_any_element()
                }
            }
            FloatingStage::FullPanel => {
                let base_content = self.history.clone().into_any_element();
                if let Some((m, _)) = morph_sample {
                    if m.drawer_morph.is_some() {
                        base_content
                    } else {
                        div()
                            .relative()
                            .size_full()
                            .child(
                                div()
                                    .w(px(m.inner_w))
                                    .h(px(m.inner_h))
                                    .flex_shrink_0()
                                    .opacity(morph_content_opacity)
                                    .child(base_content),
                            )
                            .when(morph_capsule_mark_opacity > 0.02, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .opacity(morph_capsule_mark_opacity)
                                        .child(brand_capsule_mark(24.0, palette.is_dark)),
                                )
                            })
                            .into_any_element()
                    }
                } else {
                    base_content
                }
            }
        };

        let shell_radius = if let Some((_, (_, _, _, _, r, _))) = morph_sample {
            r
        } else {
            match self.stage {
                FloatingStage::MiniCapsuleIdle => CAPSULE_IDLE_RADIUS,
                FloatingStage::FullPanel => LayoutSpec::WINDOW_RADIUS,
            }
        };

        let shell_shadows = capsule_style
            .as_ref()
            .map_or_else(|| palette.window_shadows(), |style| style.shadows.clone());

        let is_full_panel_shell = capsule_style.is_none();
        let inner_radius = if is_full_panel_shell {
            (shell_radius - 1.0).max(0.0)
        } else {
            shell_radius
        };

        let mut shell_el = div()
            .id("clipboardx-window-shell")
            .font_family(crate::theme::ui_font_family())
            .rounded(px(shell_radius))
            .bg(if let Some(style) = capsule_style {
                style.rim_bg
            } else {
                palette.surface_rim_bg()
            })
            .when(is_full_panel_shell, |el| el.p(px(1.0)))
            .shadow(shell_shadows)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, _| {
                    this.drag.on_mouse_down(ev.position);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev, window, cx| {
                if let Some((nx, ny)) = this.drag.on_mouse_move(ev, window) {
                    cx.spawn(async move |_, _| {
                        let _ = move_own_window_visual_to(nx, ny);
                    })
                    .detach();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.finish_blind_drag(window, cx);
                }),
            )
            .child(
                div()
                    .size_full()
                    .rounded(px(inner_radius))
                    .when(is_full_panel_shell, |el| el.bg(palette.bg_window))
                    .overflow_hidden()
                    .child(body),
            )
            .when(!is_capsule_mode && morph_sample.is_none(), |el| {
                el.children(window_resize_handles())
            });

        // Direct native WM_MOUSEMOVE / toolkit hover listener: wakes capsule expansion with 0ms
        // latency instead of waiting for the 60ms background poll (and remains 100% immune to
        // Windows UIPI `GetCursorPos` restrictions when an elevated app holds foreground focus).
        shell_el = shell_el.on_hover(cx.listener(|this, hovered: &bool, window, cx| {
            let now = Instant::now();
            if *hovered {
                if this.stage == FloatingStage::MiniCapsuleIdle {
                    this.is_pointer_over = true;
                    if !this.suppress_hover_until_leave
                        && !this.pending_stage_transition
                        && !is_blind_dragging()
                    {
                        this.hover_entered_at = Some(now);
                        this.hover_left_at = None;
                        this.capsule_hover_pop_start = Some(now);
                        this.capsule_settle_bounce_start = None;
                        this.schedule_animation_frame(window, cx);
                        if this.capsule_expand_trigger == CapsuleExpandTrigger::Hover {
                            this.restore_full_panel(true, true, true, window, cx);
                        }
                        cx.notify();
                    }
                } else {
                    if !this.is_pointer_over {
                        this.is_pointer_over = true;
                        this.hover_entered_at = Some(now);
                        this.hover_left_at = None;
                        cx.notify();
                    }
                    if this.capsule_expand_trigger == CapsuleExpandTrigger::Hover
                        && this.shell_morph.is_some_and(|m| m.is_closing_to_idle())
                    {
                        this.restore_full_panel(true, true, true, window, cx);
                    }
                }
            } else if this.stage == FloatingStage::MiniCapsuleIdle {
                this.is_pointer_over = false;
                this.suppress_hover_until_leave = false;
                this.hover_left_at = Some(now);
                this.hover_entered_at = None;
                this.capsule_hover_pop_start = None;
                cx.notify();
            } else {
                #[cfg(not(target_os = "windows"))]
                if this.is_pointer_over {
                    this.is_pointer_over = false;
                    this.suppress_hover_until_leave = false;
                    this.hover_left_at = Some(now);
                    this.hover_entered_at = None;
                    cx.notify();
                }
            }
        }));

        if let Some((_, (mx, my, mw, mh, _, _))) = morph_sample {
            shell_el = shell_el
                .absolute()
                .left(px(WINDOW_SHADOW_MARGIN + mx))
                .top(px(WINDOW_SHADOW_MARGIN + my))
                .w(px(mw))
                .h(px(mh));
        } else {
            shell_el = shell_el.relative().size_full();
        }

        div()
            .id("clipboardx-shadow-host")
            .relative()
            .size_full()
            .p(px(WINDOW_SHADOW_MARGIN))
            .bg(gpui_kit::transparent_black())
            .on_mouse_move(cx.listener(|this, ev, window, cx| {
                if let Some((nx, ny)) = this.drag.on_mouse_move(ev, window) {
                    cx.spawn(async move |_, _| {
                        let _ = move_own_window_visual_to(nx, ny);
                    })
                    .detach();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.finish_blind_drag(window, cx);
                }),
            )
            .child(shell_el)
    }
}

fn window_resize_handles() -> Vec<AnyElement> {
    const EDGE: f32 = 4.0;
    const CORNER: f32 = 10.0;

    vec![
        resize_handle(
            "resize-n",
            WindowResizeEdge::Top,
            ResizeEdge::Top,
            CursorStyle::ResizeUpDown,
            |d| d.top_0().left(px(CORNER)).right(px(CORNER)).h(px(EDGE)),
        ),
        resize_handle(
            "resize-s",
            WindowResizeEdge::Bottom,
            ResizeEdge::Bottom,
            CursorStyle::ResizeUpDown,
            |d| d.bottom_0().left(px(CORNER)).right(px(CORNER)).h(px(EDGE)),
        ),
        resize_handle(
            "resize-w",
            WindowResizeEdge::Left,
            ResizeEdge::Left,
            CursorStyle::ResizeLeftRight,
            |d| d.left_0().top(px(CORNER)).bottom(px(CORNER)).w(px(EDGE)),
        ),
        resize_handle(
            "resize-e",
            WindowResizeEdge::Right,
            ResizeEdge::Right,
            CursorStyle::ResizeLeftRight,
            |d| d.right_0().top(px(CORNER)).bottom(px(CORNER)).w(px(EDGE)),
        ),
        resize_handle(
            "resize-nw",
            WindowResizeEdge::TopLeft,
            ResizeEdge::TopLeft,
            CursorStyle::ResizeUpLeftDownRight,
            |d| d.top_0().left_0().size(px(CORNER)),
        ),
        resize_handle(
            "resize-ne",
            WindowResizeEdge::TopRight,
            ResizeEdge::TopRight,
            CursorStyle::ResizeUpRightDownLeft,
            |d| d.top_0().right_0().size(px(CORNER)),
        ),
        resize_handle(
            "resize-sw",
            WindowResizeEdge::BottomLeft,
            ResizeEdge::BottomLeft,
            CursorStyle::ResizeUpRightDownLeft,
            |d| d.bottom_0().left_0().size(px(CORNER)),
        ),
        resize_handle(
            "resize-se",
            WindowResizeEdge::BottomRight,
            ResizeEdge::BottomRight,
            CursorStyle::ResizeUpLeftDownRight,
            |d| d.bottom_0().right_0().size(px(CORNER)),
        ),
    ]
}

fn resize_handle(
    id: &'static str,
    native_edge: WindowResizeEdge,
    gpui_edge: ResizeEdge,
    cursor: CursorStyle,
    position: impl FnOnce(gpui_kit::Stateful<gpui_kit::Div>) -> gpui_kit::Stateful<gpui_kit::Div>,
) -> AnyElement {
    position(div().id(id).absolute().cursor(cursor))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            #[cfg(target_os = "windows")]
            {
                let _ = (window, gpui_edge);
                begin_native_window_resize(native_edge);
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = native_edge;
                window.start_window_resize(gpui_edge);
            }
        })
        .into_any_element()
}

type SettingsCloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Independent borderless `680x420` Settings Center host window so opening/closing Settings
/// from Slim (`328x420`) or right-edge docked mode NEVER resizes or flashes the main panel.
struct SettingsHostView {
    runtime: Rc<AppRuntime>,
    settings: Entity<SettingsView>,
    palette: ThemePalette,
    active_ui_scale_percent: u16,
    #[cfg(target_os = "windows")]
    native_hwnd: isize,
    drag_press_pos: Option<Point<Pixels>>,
}

impl SettingsHostView {
    fn new(
        runtime: Rc<AppRuntime>,
        on_close: SettingsCloseCallback,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&palette, Some(window), cx);
        let rt_inner = Rc::clone(&runtime);
        let settings = cx.new(|cx| SettingsView::new(rt_inner, on_close, window, cx));
        Self {
            runtime,
            settings,
            palette,
            active_ui_scale_percent: cfg.normalized_ui_scale_percent(),
            #[cfg(target_os = "windows")]
            native_hwnd: 0,
            drag_press_pos: None,
        }
    }

    #[cfg(target_os = "windows")]
    fn set_native_hwnd(&mut self, raw_hwnd: isize) {
        self.native_hwnd = raw_hwnd;
    }

    fn focus_settings(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.settings
            .update(cx, |s, cx| s.focus_self(window, cx));
    }

    fn sync_updates(
        &mut self,
        config_changed: bool,
        update_changed: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if config_changed {
            let cfg = self.runtime.snapshot_config();
            let next_palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
            sync_component_theme(&next_palette, Some(window), cx);
            self.palette = next_palette.clone();
            self.settings.update(cx, |s, cx| {
                s.set_animated_palette(next_palette, cx);
                s.refresh_locale_placeholders(window, cx);
            });
            let next_scale = cfg.normalized_ui_scale_percent();
            if next_scale != self.active_ui_scale_percent {
                self.active_ui_scale_percent = next_scale;
                resize_visual_window(window, cfg.scaled_dual_width(), cfg.scaled_window_height());
            }
            cx.notify();
        } else if update_changed {
            self.settings.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }
}

impl Render for SettingsHostView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        div()
            .id("clipboardx-settings-window-host")
            .size_full()
            .p(px(WINDOW_SHADOW_MARGIN))
            .bg(gpui_kit::transparent_black())
            .child(
                div()
                    .id("clipboardx-settings-window-shell")
                    .size_full()
                    .font_family(crate::theme::ui_font_family())
                    .rounded(px(LayoutSpec::WINDOW_RADIUS))
                    .p(px(1.0))
                    .bg(palette.surface_rim_bg())
                    .shadow(palette.window_shadows())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, _| {
                            this.drag_press_pos = Some(ev.position);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, _| {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.drag_press_pos = None;
                            return;
                        }
                        let Some(start) = this.drag_press_pos else {
                            return;
                        };
                        let dx = f32::from(ev.position.x - start.x);
                        let dy = f32::from(ev.position.y - start.y);
                        if dx * dx + dy * dy < 9.0 {
                            return;
                        }
                        this.drag_press_pos = None;
                        #[cfg(target_os = "windows")]
                        {
                            let _ = window;
                            begin_pin_sticker_drag(this.native_hwnd);
                        }
                        #[cfg(not(target_os = "windows"))]
                        {
                            window.start_window_move();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _ev: &MouseUpEvent, _, _| {
                            this.drag_press_pos = None;
                        }),
                    )
                    .child(
                        div()
                            .size_full()
                            .rounded(px(LayoutSpec::WINDOW_RADIUS - 1.0))
                            .bg(palette.bg_window)
                            .overflow_hidden()
                            .child(self.settings.clone()),
                    ),
            )
    }
}

struct SettingsWindowState {
    handle: AnyWindowHandle,
    host: Entity<SettingsHostView>,
    native_hwnd: isize,
    restore_main_panel_on_close: bool,
}

struct TrayMenuState {
    handle: AnyWindowHandle,
    opened_at: Instant,
    #[cfg(target_os = "windows")]
    saw_foreground: bool,
    armed_outside_click: bool,
}

/// Coordinates the single resident borderless floating window, custom shadow passthrough,
/// docked oval capsule hover/expand lifecycle, non-activating
/// reusable smart hover preview popup, custom GPUI tray context menu, dual-mode hotkeys, and live UI sync.
pub struct ShellController {
    runtime: Rc<AppRuntime>,
    active_window: Option<(AnyWindowHandle, Entity<AppWorkspaceView>)>,
    settings_window: Option<SettingsWindowState>,
    tray_menu_window: Option<TrayMenuState>,
    hover_preview_window: Option<(AnyWindowHandle, Entity<HoverPreviewPopupView>)>,
    hover_preview_visible: bool,
    hover_preview_active_target: Option<HoverPreviewTarget>,
    hover_preview_last_req: Option<HoverPreviewRequest>,
    hover_preview_last_shown_at: Option<Instant>,
    hover_preview_pending: Option<(HoverPreviewRequest, Instant)>,
    hover_preview_leave_at: Option<Instant>,
    hover_preview_keyboard_pinned: bool,
    #[cfg(target_os = "windows")]
    hover_geom_task: Option<Task<()>>,
    action_rx: mpsc::Receiver<ShellAction>,
    action_tx: mpsc::Sender<ShellAction>,
    tray_menu_rx: mpsc::Receiver<TrayAction>,
    tray_menu_tx: mpsc::Sender<TrayAction>,
    pin_stickers: Vec<(u64, AnyWindowHandle, Entity<PinStickerView>, isize)>,
    pin_sticker_seq: u64,
    pin_close_rx: mpsc::Receiver<u64>,
    pin_close_tx: mpsc::Sender<u64>,
    wake_drain: Rc<dyn Fn()>,
    last_window_focused: bool,
    awaiting_initial_focus: bool,
    panel_opened_at: Option<Instant>,
    blur_started_at: Option<Instant>,
    suppress_focus_expand_until: Option<Instant>,
    suppress_blur_until: Option<Instant>,
    quiet_idle_since: Option<Instant>,
    idle_reclaimed: bool,
    startup_trim_at: Option<Instant>,
}

impl ShellController {
    /// Launches the background OS event pump and displays the initial popup window
    /// (or parks silently in capsule/tray standby when `--minimized` is passed at OS login).
    pub fn start(runtime: Rc<AppRuntime>, start_minimized: bool, cx: &mut App) {
        let (action_tx, action_rx) = mpsc::channel();
        let (tray_menu_tx, tray_menu_rx) = mpsc::channel();
        let (pin_close_tx, pin_close_rx) = mpsc::channel();
        let controller = Rc::new(RefCell::new(Self {
            runtime,
            active_window: None,
            settings_window: None,
            tray_menu_window: None,
            hover_preview_window: None,
            hover_preview_visible: false,
            hover_preview_active_target: None,
            hover_preview_last_req: None,
            hover_preview_last_shown_at: None,
            hover_preview_pending: None,
            hover_preview_leave_at: None,
            hover_preview_keyboard_pinned: false,
            #[cfg(target_os = "windows")]
            hover_geom_task: None,
            action_rx,
            action_tx,
            tray_menu_rx,
            tray_menu_tx,
            pin_stickers: Vec::new(),
            pin_sticker_seq: 0,
            pin_close_rx,
            pin_close_tx,
            wake_drain: Rc::new(|| {}),
            last_window_focused: false,
            awaiting_initial_focus: false,
            panel_opened_at: None,
            blur_started_at: None,
            suppress_focus_expand_until: None,
            suppress_blur_until: Some(Instant::now() + Duration::from_millis(400)),
            quiet_idle_since: None,
            idle_reclaimed: false,
            startup_trim_at: Some(Instant::now() + Duration::from_millis(450)),
        }));

        // Zero-latency microtask dispatcher: wakes immediately on UI hover/tab/click actions
        // without waiting for the background OS polling loop or risking RefCell re-entrancy.
        let async_app = cx.to_async();
        let wake_ctrl = Rc::clone(&controller);
        let wake_pending = Rc::new(Cell::new(false));
        let wake_drain: Rc<dyn Fn()> = Rc::new(move || {
            if wake_pending.replace(true) {
                return;
            }
            let ctrl = Rc::clone(&wake_ctrl);
            let flag = Rc::clone(&wake_pending);
            async_app
                .spawn(async move |cx| {
                    flag.set(false);
                    cx.update(|cx| {
                        ctrl.borrow_mut().drain_pending_actions(cx);
                    });
                })
                .detach();
        });
        controller.borrow_mut().wake_drain = wake_drain;

        if start_minimized {
            let blur_mode = controller.borrow().runtime.snapshot_config().blur_behavior;
            if blur_mode == WindowBlurBehavior::DockRightCapsule {
                controller.borrow_mut().show_panel(cx);
                let standby_ctrl = Rc::clone(&controller);
                cx.spawn(async move |cx| {
                    cx.update(|cx| {
                        let mut ctrl = standby_ctrl.borrow_mut();
                        ctrl.last_window_focused = false;
                        ctrl.awaiting_initial_focus = false;
                        ctrl.panel_opened_at = None;
                        ctrl.suppress_focus_expand_until =
                            Some(Instant::now() + Duration::from_millis(800));
                        ctrl.enter_standby_for_config(cx);
                    });
                })
                .detach();
            }
        } else {
            controller.borrow_mut().show_panel(cx);
        }

        let pump_ctrl = Rc::clone(&controller);
        cx.spawn(async move |cx| {
            loop {
                let interval = cx.update(|cx| pump_ctrl.borrow().recommended_poll_interval(cx));
                cx.background_executor().timer(interval).await;

                cx.update(|cx| {
                    pump_ctrl.borrow_mut().tick(cx);
                });
            }
        })
        .detach();
    }

    fn is_quiet_standby(&self, cx: &App) -> bool {
        if self.tray_menu_window.is_some()
            || self.settings_window.is_some()
            || self.hover_preview_visible
            || self.hover_preview_pending.is_some()
            || is_blind_dragging()
        {
            return false;
        }
        let needs_hotkey_poll = self
            .runtime
            .trigger_sm
            .lock()
            .map(|sm| sm.needs_modifier_polling())
            .unwrap_or(false);
        if needs_hotkey_poll {
            return false;
        }
        match &self.active_window {
            None => true,
            Some((_, view)) => view.read(cx).is_quiet_capsule_idle(),
        }
    }

    fn recommended_poll_interval(&self, cx: &App) -> Duration {
        let fast_hover_poll = self
            .active_window
            .as_ref()
            .is_some_and(|(_, view)| view.read(cx).needs_fast_hover_poll());
        if self.tray_menu_window.is_some()
            || self.hover_preview_pending.is_some()
            || self.hover_preview_leave_at.is_some()
            || is_blind_dragging()
            || fast_hover_poll
        {
            Duration::from_millis(16)
        } else if self.is_quiet_standby(cx) {
            if self.active_window.is_some()
                && self.runtime.snapshot_config().capsule_expand_trigger
                    == CapsuleExpandTrigger::Hover
            {
                Duration::from_millis(24)
            } else {
                Duration::from_millis(60)
            }
        } else {
            Duration::from_millis(32)
        }
    }

    fn close_tray_menu(&mut self, cx: &mut App) {
        if let Some(state) = self.tray_menu_window.take() {
            let _ = state.handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
        reset_transient_popup_hwnd();
    }

    fn is_pointer_over_hover_preview(&self, cx: &App) -> bool {
        if !self.hover_preview_visible {
            return false;
        }
        if self
            .hover_preview_window
            .as_ref()
            .is_some_and(|(_, view)| view.read(cx).is_interacting())
        {
            return true;
        }
        if let Some(over) = is_cursor_over_hover_preview() {
            return over;
        }
        self.hover_preview_window
            .as_ref()
            .is_some_and(|(_, view)| view.read(cx).is_pointer_inside())
    }

    /// Hides the hover preview popup without destroying its OS window or GPU swapchain
    /// on Windows so hovering the next item displays instantaneously (< 1ms).
    fn close_hover_preview(&mut self, cx: &mut App) {
        self.hover_preview_active_target = None;
        self.hover_preview_last_req = None;
        self.hover_preview_pending = None;
        self.hover_preview_leave_at = None;
        self.hover_preview_keyboard_pinned = false;
        if let Some((handle, view)) = &self.hover_preview_window {
            let view = view.clone();
            let _ = handle.update(cx, |_, _, cx| {
                view.update(cx, |v, _| v.clear_pointer_inside());
            });
        }
        if !self.hover_preview_visible {
            return;
        }
        self.hover_preview_visible = false;
        #[cfg(target_os = "windows")]
        {
            self.hover_geom_task = Some(cx.spawn(async move |_| {
                hide_hover_preview_popup();
            }));
        }
        #[cfg(not(target_os = "windows"))]
        {
            if let Some((handle, _)) = self.hover_preview_window.take() {
                let _ = handle.update(cx, |_, window, _| {
                    window.remove_window();
                });
            }
            reset_hover_preview_popup_hwnd();
        }
    }

    /// Permanently tears down the cached hover preview popup window on application quit or standby.
    fn destroy_hover_preview(&mut self, cx: &mut App) {
        self.hover_preview_active_target = None;
        self.hover_preview_last_req = None;
        self.hover_preview_pending = None;
        self.hover_preview_leave_at = None;
        self.hover_preview_keyboard_pinned = false;
        self.hover_preview_visible = false;
        #[cfg(target_os = "windows")]
        {
            self.hover_geom_task = None;
        }
        if let Some((handle, _)) = self.hover_preview_window.take() {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
        reset_hover_preview_popup_hwnd();
    }

    fn request_hover_preview(&mut self, req_opt: Option<HoverPreviewRequest>, cx: &mut App) {
        match req_opt {
            Some(req) => {
                self.hover_preview_leave_at = None;
                self.hover_preview_keyboard_pinned = req.immediate;
                if self.hover_preview_visible
                    && self.hover_preview_active_target == Some(req.target)
                    && self.hover_preview_last_req.is_some_and(|prev| {
                        (prev.row_visual_center_y - req.row_visual_center_y).abs() < 1.0
                    })
                {
                    return;
                }
                if req.immediate {
                    self.hover_preview_pending = None;
                    self.show_hover_preview_now(req, cx);
                } else if self.hover_preview_visible {
                    let now = Instant::now();
                    let cooled_down = self.hover_preview_last_shown_at.is_none_or(|last| {
                        now.saturating_duration_since(last)
                            >= Duration::from_millis(HOVER_SCRUB_COALESCE_MS)
                    });
                    if cooled_down {
                        self.hover_preview_pending = None;
                        self.show_hover_preview_now(req, cx);
                    } else {
                        self.hover_preview_pending = Some((req, now));
                    }
                } else {
                    self.hover_preview_pending = Some((req, Instant::now()));
                }
            }
            None => {
                self.hover_preview_pending = None;
                if self.hover_preview_visible && !self.is_pointer_over_hover_preview(cx) {
                    self.hover_preview_keyboard_pinned = false;
                    self.hover_preview_leave_at = Some(Instant::now());
                }
            }
        }
    }

    fn poll_hover_preview_lifecycle(&mut self, now: Instant, cx: &mut App) {
        if is_blind_dragging() {
            self.close_hover_preview(cx);
            return;
        }
        let pending_delay_ms = if self.hover_preview_visible {
            HOVER_SCRUB_COALESCE_MS
        } else {
            HOVER_OPEN_DEBOUNCE_MS
        };
        if let Some((req, queued_at)) = self.hover_preview_pending
            && now.saturating_duration_since(queued_at) >= Duration::from_millis(pending_delay_ms)
        {
            self.hover_preview_pending = None;
            self.show_hover_preview_now(req, cx);
            return;
        }
        if !self.hover_preview_visible {
            return;
        }
        let over_preview = self.is_pointer_over_hover_preview(cx);
        if over_preview {
            self.hover_preview_leave_at = None;
            self.hover_preview_keyboard_pinned = false;
            return;
        }
        let action = next_hover_bridge_action(
            self.hover_preview_leave_at,
            self.hover_preview_keyboard_pinned,
            over_preview,
            is_cursor_over_own_window().unwrap_or(true),
            now,
        );
        match action {
            HoverBridgeAction::KeepOpen => {}
            HoverBridgeAction::ArmGraceTimer(at) => {
                self.hover_preview_leave_at = Some(at);
            }
            HoverBridgeAction::CloseNow => {
                self.close_hover_preview(cx);
            }
        }
    }

    fn show_hover_preview_now(&mut self, req: HoverPreviewRequest, cx: &mut App) {
        if self.tray_menu_window.is_some() || self.settings_window.is_some() {
            return;
        }
        let Some((main_handle, ws_entity)) = self.active_window.as_ref().cloned() else {
            self.close_hover_preview(cx);
            return;
        };

        let mut scale = 1.0_f32;
        let mut main_bounds_opt: Option<Bounds<gpui_kit::Pixels>> = None;
        let mut content_opt = None;
        let mut blocked = false;
        let ok = main_handle
            .update(cx, |_, win, cx| {
                scale = win.scale_factor();
                main_bounds_opt = Some(win.bounds());
                ws_entity.update(cx, |ws, cx| {
                    if ws.is_morphing_or_locked()
                        || ws.stage != FloatingStage::FullPanel
                        || !ws.history.read(cx).is_slim()
                    {
                        blocked = true;
                        return;
                    }
                    content_opt = ws
                        .history
                        .update(cx, |h, _| h.resolve_hover_preview_content(req.target));
                });
            })
            .is_ok();
        if !ok || blocked {
            self.close_hover_preview(cx);
            return;
        }
        let Some(content) = content_opt else {
            self.close_hover_preview(cx);
            return;
        };

        let custom_hover_h = self.runtime.snapshot_config().effective_hover_preview_height();
        let geom = compute_spec_geometry_with_custom_height(&content, custom_hover_h);
        let row_center_y = if let Some((_, main_t, _, main_b)) = own_window_visual_rect() {
            let computed = main_t + (req.row_visual_center_y * scale).round() as i32;
            computed.clamp(main_t + 20, (main_b - 20).max(main_t + 20))
        } else {
            cursor_screen_y().unwrap_or(300)
        };

        let placement = HoverPopupPlacement {
            phys_canvas_w: (HOVER_POPUP_CANVAS_WIDTH * scale).round() as i32,
            phys_canvas_h: (HOVER_POPUP_CANVAS_HEIGHT * scale).round() as i32,
            phys_card_w: (geom.card_w * scale).round() as i32,
            phys_card_h: (geom.card_h * scale).round() as i32,
            phys_card_radius: (HOVER_CARD_RADIUS * scale).round() as i32,
            phys_shadow_margin: (WINDOW_SHADOW_MARGIN * scale).round() as i32,
            phys_row_center_y: row_center_y,
            gap_phys: (HOVER_CARD_GAP * scale).round() as i32,
        };

        let pad = WINDOW_SHADOW_MARGIN * 2.0;
        let total_w = HOVER_POPUP_CANVAS_WIDTH + pad;
        let total_h = HOVER_POPUP_CANVAS_HEIGHT + pad;

        if let Some((handle, view)) = &self.hover_preview_window {
            let reuse_handle = *handle;
            let view = view.clone();
            let animate_entrance = !self.hover_preview_visible;
            #[cfg(target_os = "windows")]
            let predicted_on_left = if let Some(main_rect) = own_window_visual_rect() {
                let work_area = own_window_monitor_work_area()
                    .or_else(primary_monitor_work_area)
                    .unwrap_or((0, 0, 1920, 1080));
                compute_hover_preview_physical_placement(main_rect, work_area, placement).2
            } else {
                true
            };
            #[cfg(not(target_os = "windows"))]
            let predicted_on_left = true;
            let spec = HoverPreviewSpec {
                content: content.clone(),
                geometry: geom,
                opened_on_left: predicted_on_left,
            };
            #[cfg(not(target_os = "windows"))]
            let non_win_bounds = main_bounds_opt.map(|mb| {
                compute_logical_popup_bounds(
                    mb,
                    req.row_visual_center_y,
                    geom.card_w,
                    total_w,
                    total_h,
                )
            });
            let ok = reuse_handle
                .update(cx, |_, win, cx| {
                    #[cfg(not(target_os = "windows"))]
                    if let Some((b, left_side)) = non_win_bounds {
                        view.update(cx, |v, cx| {
                            let mut adjusted = spec.clone();
                            adjusted.opened_on_left = left_side;
                            v.update_spec(adjusted, animate_entrance, win, cx);
                        });
                        let _ = b;
                        return;
                    }
                    view.update(cx, |v, cx| v.update_spec(spec, animate_entrance, win, cx));
                })
                .is_ok();
            if ok {
                #[cfg(target_os = "windows")]
                {
                    let pos_view = view;
                    self.hover_geom_task = Some(cx.spawn(async move |cx| {
                        let actual_on_left = position_hover_preview_popup(placement);
                        let _ = reuse_handle.update(cx, |_, window, cx| {
                            pos_view.update(cx, |v, cx| v.set_opened_on_left(actual_on_left, cx));
                            window.refresh();
                        });
                        show_hover_preview_popup();
                    }));
                }
                self.hover_preview_visible = true;
                self.hover_preview_active_target = Some(req.target);
                self.hover_preview_last_req = Some(req);
                self.hover_preview_last_shown_at = Some(Instant::now());
                return;
            }
            self.hover_preview_window = None;
            self.hover_preview_visible = false;
            reset_hover_preview_popup_hwnd();
        }

        #[cfg(target_os = "windows")]
        let (bounds, display_id, initial_on_left) =
            if let Some(main_rect) = own_window_visual_rect() {
                let work_area = own_window_monitor_work_area()
                    .or_else(primary_monitor_work_area)
                    .unwrap_or((0, 0, 1920, 1080));
                let displays: Vec<(DisplayId, Bounds<gpui_kit::Pixels>)> = cx
                    .displays()
                    .into_iter()
                    .map(|d| (d.id(), d.visible_bounds()))
                    .collect();
                let matched_display = match_display_for_physical_work_area(&displays, work_area)
                    .map(|(id, _)| id);
                let (vis_x, vis_y, on_left) =
                    compute_hover_preview_physical_placement(main_rect, work_area, placement);
                (
                    build_window_bounds_from_physical_visual(
                        vis_x,
                        vis_y,
                        placement.phys_canvas_w,
                        placement.phys_canvas_h,
                        WINDOW_SHADOW_MARGIN,
                        scale,
                    ),
                    matched_display,
                    on_left,
                )
            } else {
                (
                    WindowBounds::centered(size(px(total_w), px(total_h)), cx),
                    None,
                    true,
                )
            };

        #[cfg(not(target_os = "windows"))]
        let (bounds, display_id, initial_on_left) = if let Some(mb) = main_bounds_opt {
            let (b, on_left) = compute_logical_popup_bounds(
                mb,
                req.row_visual_center_y,
                geom.card_w,
                total_w,
                total_h,
            );
            (WindowBounds::Windowed(b), None, on_left)
        } else {
            (
                WindowBounds::centered(size(px(total_w), px(total_h)), cx),
                None,
                true,
            )
        };

        #[cfg(target_os = "windows")]
        let (show_immediately, before_hwnds) = {
            reset_hover_preview_popup_hwnd();
            (false, snapshot_own_process_hwnds())
        };
        #[cfg(not(target_os = "windows"))]
        let show_immediately = true;

        let options = WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar: None,
            focus: false,
            show: show_immediately,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            inactive_frame_interval: None,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };

        let runtime = Rc::clone(&self.runtime);
        let mut built_view: Option<Entity<HoverPreviewPopupView>> = None;
        let initial_spec = HoverPreviewSpec {
            content,
            geometry: geom,
            opened_on_left: initial_on_left,
        };
        let opened = cx.open_window(options, |window, cx| {
            #[cfg(target_os = "windows")]
            {
                let _ = bind_newly_created_hover_preview_hwnd(&before_hwnds);
            }
            let view = cx.new(|cx| HoverPreviewPopupView::new(runtime, initial_spec, window, cx));
            built_view = Some(view.clone());
            cx.new(|cx| {
                gpui_kit::base::Root::new(view, window, cx).bg(gpui_kit::transparent_black())
            })
        });

        if let (Ok(handle), Some(view)) = (opened, built_view) {
            let any_handle: AnyWindowHandle = handle.into();
            #[cfg(target_os = "windows")]
            {
                let reveal_handle = any_handle;
                let reveal_view = view.clone();
                self.hover_geom_task = Some(cx.spawn(async move |cx| {
                    let alive = reveal_handle.update(cx, |_, _, _| {}).is_ok();
                    if !alive {
                        return;
                    }
                    let on_left = position_hover_preview_popup(placement);
                    let alive = reveal_handle
                        .update(cx, |_, window, cx| {
                            if on_left != initial_on_left {
                                reveal_view.update(cx, |v, cx| v.set_opened_on_left(on_left, cx));
                            }
                            window.refresh();
                        })
                        .is_ok();
                    if alive {
                        show_hover_preview_popup();
                    }
                }));
            }
            self.hover_preview_window = Some((any_handle, view));
            self.hover_preview_visible = true;
            self.hover_preview_active_target = Some(req.target);
            self.hover_preview_last_req = Some(req);
            self.hover_preview_last_shown_at = Some(Instant::now());
        }
    }

    fn open_tray_menu(&mut self, anchor_x: i32, anchor_y: i32, cx: &mut App) {
        self.close_hover_preview(cx);
        self.close_tray_menu(cx);

        let pad = WINDOW_SHADOW_MARGIN * 2.0;

        #[cfg(target_os = "windows")]
        let (bounds, display_id, expected_scale) = {
            let work = monitor_work_area_for_point(anchor_x, anchor_y)
                .or_else(primary_monitor_work_area);
            let displays: Vec<(DisplayId, Bounds<gpui_kit::Pixels>)> = cx
                .displays()
                .into_iter()
                .map(|d| (d.id(), d.visible_bounds()))
                .collect();
            let (disp_id, scale) = work
                .and_then(|w| match_display_for_physical_work_area(&displays, w))
                .map(|(id, s)| (Some(id), s))
                .unwrap_or((None, 1.0));
            let phys_w = (TRAY_MENU_WIDTH * scale).round() as i32;
            let phys_h = (TRAY_MENU_HEIGHT * scale).round() as i32;
            let wb = if let Some(w) = work {
                let (vis_x, vis_y) =
                    compute_tray_menu_physical_origin(anchor_x, anchor_y, phys_w, phys_h, w);
                build_window_bounds_from_physical_visual(
                    vis_x,
                    vis_y,
                    phys_w,
                    phys_h,
                    WINDOW_SHADOW_MARGIN,
                    scale,
                )
            } else {
                WindowBounds::centered(
                    size(px(TRAY_MENU_WIDTH + pad), px(TRAY_MENU_HEIGHT + pad)),
                    cx,
                )
            };
            (wb, disp_id, scale)
        };

        #[cfg(not(target_os = "windows"))]
        let (bounds, display_id) = (
            WindowBounds::centered(
                size(px(TRAY_MENU_WIDTH + pad), px(TRAY_MENU_HEIGHT + pad)),
                cx,
            ),
            None,
        );

        #[cfg(target_os = "windows")]
        let (show_immediately, before_hwnds) = {
            reset_transient_popup_hwnd();
            (false, snapshot_own_process_hwnds())
        };
        #[cfg(not(target_os = "windows"))]
        let show_immediately = true;

        let options = WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar: None,
            focus: show_immediately,
            show: show_immediately,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };

        let runtime = Rc::clone(&self.runtime);
        let tx = self.tray_menu_tx.clone();
        let wake_tray = Rc::clone(&self.wake_drain);
        let opened = cx.open_window(options, |window, cx| {
            #[cfg(target_os = "windows")]
            {
                let scale = expected_scale.max(0.5);
                let phys_margin = (WINDOW_SHADOW_MARGIN * scale).round() as i32;
                let phys_radius = (12.0 * scale).round() as i32;
                let _ = bind_newly_created_tray_popup_hwnd(&before_hwnds, phys_margin, phys_radius);
            }

            let view = cx.new(|cx| {
                TrayMenuView::new(
                    runtime,
                    Rc::new(move |act| {
                        let _ = tx.send(act);
                        wake_tray();
                    }),
                    window,
                    cx,
                )
            });
            cx.new(|cx| {
                gpui_kit::base::Root::new(view, window, cx).bg(gpui_kit::transparent_black())
            })
        });

        match opened {
            Ok(handle) => {
                let any_handle: AnyWindowHandle = handle.into();
                #[cfg(target_os = "windows")]
                {
                    let reveal_handle = any_handle;
                    cx.spawn(async move |cx| {
                        let mut scale = expected_scale.max(0.5);
                        let alive = reveal_handle
                            .update(cx, |_, window, _| {
                                scale = window.scale_factor().max(0.5);
                            })
                            .is_ok();
                        if !alive {
                            return;
                        }
                        let phys_w = (TRAY_MENU_WIDTH * scale).round() as i32;
                        let phys_h = (TRAY_MENU_HEIGHT * scale).round() as i32;
                        let phys_margin = (WINDOW_SHADOW_MARGIN * scale).round() as i32;
                        configure_transient_popup_window(
                            anchor_x,
                            anchor_y,
                            phys_w,
                            phys_h,
                            phys_margin,
                        );
                        let _ = reveal_handle.update(cx, |_, window, _| {
                            window.refresh();
                        });
                    })
                    .detach();
                }
                self.tray_menu_window = Some(TrayMenuState {
                    handle: any_handle,
                    opened_at: Instant::now(),
                    #[cfg(target_os = "windows")]
                    saw_foreground: false,
                    armed_outside_click: !is_any_mouse_button_down(),
                });
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to open custom tray context menu");
            }
        }
    }

    fn open_pin_sticker(&mut self, item_id: ClipItemId, cx: &mut App) {
        self.close_hover_preview(cx);
        let Ok(item) = self.runtime.service.get_item(item_id) else {
            return;
        };
        let prepared = PreparedPreview::from_item(&item);

        let (image, image_dims) = if item.summary.kind == ClipKind::Image {
            let dims = (prepared.image_dims.0 as u32, prepared.image_dims.1 as u32);
            let full_img = item
                .blob_ref
                .as_deref()
                .and_then(|hash| self.runtime.service.store().blobs().get_bytes(hash).ok())
                .map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
            if let Some(img) = full_img {
                (Some(img), dims)
            } else if let Some(thumb) = self.runtime.get_or_load_image_thumb(item_id) {
                (Some(thumb.image), (thumb.orig_w, thumb.orig_h))
            } else {
                (None, dims)
            }
        } else if item.summary.subtype == SmartSubtype::Base64 {
            (load_data_uri_image(item.full_text.trim()), (0, 0))
        } else {
            (None, (0, 0))
        };

        let (base_w, base_h) = compute_pin_base_size(&item, &prepared, image_dims);
        #[cfg(not(target_os = "windows"))]
        let (total_w, total_h) = pin_window_total_size(base_w, base_h);

        let sticker_id = self.pin_sticker_seq;
        self.pin_sticker_seq = self.pin_sticker_seq.wrapping_add(1);
        let (dx, dy) = next_cascade_offset(sticker_id);

        #[cfg(target_os = "windows")]
        let (cascaded_bounds, display_id, target_phys_outer) = {
            let work = cursor_monitor_work_area()
                .or_else(own_window_monitor_work_area)
                .or_else(primary_monitor_work_area);
            let displays: Vec<(DisplayId, Bounds<gpui_kit::Pixels>)> = cx
                .displays()
                .into_iter()
                .map(|d| (d.id(), d.visible_bounds()))
                .collect();
            let (disp_id, scale) = work
                .and_then(|w| match_display_for_physical_work_area(&displays, w))
                .map(|(id, s)| (Some(id), s))
                .unwrap_or((None, 1.0));
            let phys_w = (base_w * scale).round() as i32;
            let phys_h = (base_h * scale).round() as i32;
            let shadow_pad = (WINDOW_SHADOW_MARGIN * scale).round() as i32;
            let phys_dx = (dx * scale).round() as i32;
            let phys_dy = (dy * scale).round() as i32;
            if let Some((wl, wt, wr, wb)) = work {
                let min_x = wl + 12;
                let max_x = (wr - phys_w - 12).max(min_x);
                let min_y = wt + 12;
                let max_y = (wb - phys_h - 12).max(min_y);
                let vis_x = (wl + (wr - wl - phys_w) / 2 + phys_dx).clamp(min_x, max_x);
                let vis_y = (wt + (wb - wt - phys_h) / 2 + phys_dy).clamp(min_y, max_y);
                let outer_x = vis_x - shadow_pad;
                let outer_y = vis_y - shadow_pad;
                let total_phys_w = phys_w + shadow_pad * 2;
                let total_phys_h = phys_h + shadow_pad * 2;
                let wb_val = build_window_bounds_from_physical_visual(
                    vis_x,
                    vis_y,
                    phys_w,
                    phys_h,
                    WINDOW_SHADOW_MARGIN,
                    scale,
                );
                (
                    wb_val,
                    disp_id,
                    Some((outer_x, outer_y, total_phys_w, total_phys_h, scale)),
                )
            } else {
                let (total_w, total_h) = pin_window_total_size(base_w, base_h);
                let base_bounds = WindowBounds::centered(size(total_w, total_h), cx);
                let cb = match base_bounds {
                    WindowBounds::Windowed(b) => WindowBounds::Windowed(Bounds::new(
                        point(b.origin.x + px(dx), b.origin.y + px(dy)),
                        b.size,
                    )),
                    other => other,
                };
                (cb, disp_id, None)
            }
        };

        #[cfg(not(target_os = "windows"))]
        let (cascaded_bounds, display_id) = {
            let base_bounds = WindowBounds::centered(size(total_w, total_h), cx);
            let cb = match base_bounds {
                WindowBounds::Windowed(b) => WindowBounds::Windowed(Bounds::new(
                    point(b.origin.x + px(dx), b.origin.y + px(dy)),
                    b.size,
                )),
                other => other,
            };
            (cb, None)
        };

        #[cfg(target_os = "windows")]
        let (show_immediately, before_hwnds) = (false, snapshot_own_process_hwnds());
        #[cfg(not(target_os = "windows"))]
        let show_immediately = true;

        let options = WindowOptions {
            window_bounds: Some(cascaded_bounds),
            display_id,
            titlebar: None,
            focus: show_immediately,
            show: show_immediately,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };

        let payload = PinStickerPayload {
            sticker_id,
            item: Rc::new(item),
            prepared: Rc::new(prepared),
            image,
            base_w,
            base_h,
        };

        let runtime = Rc::clone(&self.runtime);
        let close_tx = self.pin_close_tx.clone();
        let wake = Rc::clone(&self.wake_drain);
        let mut built_view: Option<Entity<PinStickerView>> = None;
        let mut native_hwnd: isize = 0;

        let opened = cx.open_window(options, |window, cx| {
            #[cfg(target_os = "windows")]
            {
                let scale = target_phys_outer
                    .map(|(_, _, _, _, s)| s)
                    .unwrap_or_else(|| window.scale_factor())
                    .max(0.5);
                let phys_margin = (WINDOW_SHADOW_MARGIN * scale).round() as i32;
                let phys_radius = (PIN_CARD_RADIUS * scale).round() as i32;
                if let Some(raw) =
                    register_newly_created_pin_sticker_hwnd(&before_hwnds, phys_margin, phys_radius)
                {
                    native_hwnd = raw;
                }
            }
            let on_close = Rc::new(move |sid: u64, _cx: &mut App| {
                let _ = close_tx.send(sid);
                wake();
            });
            let view = cx.new(|cx| {
                let mut v = PinStickerView::new(runtime, payload, on_close, window, cx);
                v.set_native_hwnd(native_hwnd);
                v
            });
            built_view = Some(view.clone());
            cx.new(|cx| {
                gpui_kit::base::Root::new(view, window, cx).bg(gpui_kit::transparent_black())
            })
        });

        match (opened, built_view) {
            (Ok(handle), Some(view)) => {
                let any_handle: AnyWindowHandle = handle.into();
                #[cfg(target_os = "windows")]
                {
                    let reveal_handle = any_handle;
                    let raw_hwnd = native_hwnd;
                    cx.spawn(async move |cx| {
                        let alive = reveal_handle.update(cx, |_, _, _| {}).is_ok();
                        if !alive {
                            return;
                        }
                        // Position and size the sticker while still hidden so DirectX resizes
                        // its swapchain to exact target bounds before the first visible frame.
                        if raw_hwnd != 0
                            && let Some((ox, oy, tw, th, _)) = target_phys_outer
                        {
                            let _ = apply_pin_sticker_outer_bounds(raw_hwnd, ox, oy, tw, th);
                        }
                        let _ = reveal_handle.update(cx, |_, window, _| {
                            window.refresh();
                        });
                        if raw_hwnd != 0 {
                            show_pin_sticker_window(raw_hwnd);
                        }
                    })
                    .detach();
                }
                self.pin_stickers
                    .push((sticker_id, any_handle, view, native_hwnd));
                if self.runtime.snapshot_config().pin_hide_panel_after_pin {
                    self.handle_after_paste(cx);
                }
            }
            (Err(err), _) => {
                tracing::warn!(error = %err, "failed to open pinned desktop sticker window");
            }
            (Ok(_), None) => {}
        }
    }

    fn sync_pin_stickers_theme(&mut self, cx: &mut App) {
        self.pin_stickers.retain(|(_, handle, view, raw_hwnd)| {
            let view = view.clone();
            let ok = handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| v.sync_theme(window, cx));
                })
                .is_ok();
            #[cfg(target_os = "windows")]
            if !ok && *raw_hwnd != 0 {
                unregister_pin_sticker_hwnd(*raw_hwnd);
            }
            #[cfg(not(target_os = "windows"))]
            let _ = raw_hwnd;
            ok
        });
    }

    fn close_all_pin_stickers(&mut self, cx: &mut App) {
        for (_, handle, _, raw_hwnd) in self.pin_stickers.drain(..) {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            #[cfg(target_os = "windows")]
            if raw_hwnd != 0 {
                unregister_pin_sticker_hwnd(raw_hwnd);
            }
            #[cfg(not(target_os = "windows"))]
            let _ = raw_hwnd;
        }
    }

    fn ensure_window(&mut self, anchor_at_capsule: bool, cx: &mut App) {
        self.quiet_idle_since = None;
        self.idle_reclaimed = false;
        self.close_hover_preview(cx);
        self.close_tray_menu(cx);
        self.suppress_blur_until = Some(Instant::now() + Duration::from_millis(380));
        self.blur_started_at = None;

        let cfg = self.runtime.snapshot_config();

        if let Some((handle, view)) = &self.active_window {
            let view = view.clone();
            let mut is_pinned = false;
            let mut was_capsule_standby = false;
            let mut window_scale = 1.0_f32;
            let res = handle.update(cx, |_, window, cx| {
                window_scale = window.scale_factor().max(0.5);
                view.update(cx, |ws, cx| {
                    is_pinned = ws.is_window_pinned();
                    was_capsule_standby = ws.stage != FloatingStage::FullPanel;
                    ws.restore_full_panel(true, false, anchor_at_capsule, window, cx);
                    if !was_capsule_standby {
                        let dirty = ws.history_snapshot_dirty;
                        ws.history_snapshot_dirty = false;
                        ws.history.update(cx, |h, cx| {
                            h.prepare_for_invocation(dirty, window, cx);
                            if !h.has_hotkey_repeat_guard() {
                                h.focus_search(window, cx);
                            }
                        });
                    }
                });
                remember_own_window_hwnd();
                #[cfg(not(target_os = "windows"))]
                if !was_capsule_standby {
                    window.activate_window();
                }
            });
            if res.is_ok() {
                let keep_topmost = is_pinned || cfg.blur_behavior != WindowBlurBehavior::AutoHide;
                if !was_capsule_standby {
                    cx.spawn(async move |_| {
                        sync_native_shadow_region_scaled(window_scale, LayoutSpec::WINDOW_RADIUS);
                        bring_own_window_to_front(keep_topmost);
                    })
                    .detach();
                } else {
                    cx.spawn(async move |_| {
                        set_own_window_topmost(keep_topmost);
                    })
                    .detach();
                }
                #[cfg(target_os = "windows")]
                let focused_now = is_own_process_foreground();
                #[cfg(not(target_os = "windows"))]
                let focused_now = true;
                self.last_window_focused = focused_now;
                self.awaiting_initial_focus = !focused_now;
                self.panel_opened_at = Some(Instant::now());
                if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                    sm.mark_shown();
                }
                return;
            }
            self.active_window = None;
            reset_own_window_hwnd();
            if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                sm.mark_hidden();
            }
        }

        self.runtime.remember_foreground_window();

        let visual_w = if !cfg.is_compact_mode {
            cfg.effective_dual_width()
        } else {
            cfg.effective_slim_width()
        };
        let visual_h = cfg.effective_window_height();
        let pad = WINDOW_SHADOW_MARGIN * 2.0;

        let initial_placement = resolve_initial_panel_placement(&cfg, visual_w, visual_h, cx);
        #[cfg(target_os = "windows")]
        let (show_immediately, before_hwnds) = {
            reset_own_window_hwnd();
            (false, snapshot_own_process_hwnds())
        };
        #[cfg(not(target_os = "windows"))]
        let show_immediately = true;

        let options = WindowOptions {
            window_bounds: Some(initial_placement.bounds),
            display_id: initial_placement.display_id,
            titlebar: None,
            focus: show_immediately,
            show: show_immediately,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: true,
            is_minimizable: false,
            // Disable GPUI's default inactive/low-power/thermal frame-rate throttles so animations
            // and synchronous post-resize repaints never defer frames during drawer/capsule morphs.
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            window_min_size: Some(size(
                px(CAPSULE_IDLE_WIDTH + pad),
                px(CAPSULE_IDLE_HEIGHT + pad),
            )),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };

        let runtime = Rc::clone(&self.runtime);
        let tx = self.action_tx.clone();
        let wake_actions = Rc::clone(&self.wake_drain);
        let mut built_view: Option<Entity<AppWorkspaceView>> = None;
        let opened = cx.open_window(options, |window, cx| {
            #[cfg(target_os = "windows")]
            {
                if !bind_newly_created_own_window_hwnd(&before_hwnds) {
                    remember_own_window_hwnd();
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                remember_own_window_hwnd();
                sync_native_shadow_region_scaled(window.scale_factor(), LayoutSpec::WINDOW_RADIUS);
            }
            let rt = Rc::clone(&runtime);
            let act_tx = tx.clone();
            let wake = Rc::clone(&wake_actions);
            let view = cx.new(|cx| {
                AppWorkspaceView::new(
                    rt,
                    Rc::new(move |act| {
                        let _ = act_tx.send(act);
                        wake();
                    }),
                    window,
                    cx,
                )
            });
            built_view = Some(view.clone());
            cx.new(|cx| {
                gpui_kit::base::Root::new(view, window, cx).bg(gpui_kit::transparent_black())
            })
        });

        match (opened, built_view) {
            (Ok(handle), Some(view)) => {
                let any_handle: AnyWindowHandle = handle.into();
                let keep_topmost = cfg.blur_behavior != WindowBlurBehavior::AutoHide;
                #[cfg(target_os = "windows")]
                {
                    let reveal_handle = any_handle;
                    let reveal_view = view.clone();
                    let popup_mode = cfg.popup_position;
                    let remembered_origin = cfg.remembered_window_origin;
                    let initial_origin = initial_placement.phys_visual_origin;
                    let initial_scale = initial_placement.expected_scale;
                    cx.spawn(async move |cx| {
                        let mut still_full_panel = false;
                        let alive = reveal_handle
                            .update(cx, |_, _, cx| {
                                still_full_panel =
                                    reveal_view.read(cx).stage == FloatingStage::FullPanel;
                            })
                            .is_ok();
                        if !alive {
                            return;
                        }

                        // Position & size the window while it is still hidden (no SWP_SHOWWINDOW)
                        // so DWM never flashes a centered frame or unstyled border before reveal.
                        let mut scale = initial_scale.max(0.5);
                        sync_native_shadow_region_scaled(scale, LayoutSpec::WINDOW_RADIUS);
                        if let Some((px_x, px_y)) = initial_origin {
                            let phys_w = (visual_w * scale).round() as i32;
                            let phys_h = (visual_h * scale).round() as i32;
                            apply_own_window_visual_bounds(
                                px_x,
                                px_y,
                                phys_w,
                                phys_h,
                                Some(keep_topmost),
                            );
                        }

                        let mut actual_scale = scale;
                        let alive = reveal_handle
                            .update(cx, |_, window, cx| {
                                actual_scale = window.scale_factor().max(0.5);
                                still_full_panel =
                                    reveal_view.read(cx).stage == FloatingStage::FullPanel;
                            })
                            .is_ok();
                        if !alive {
                            return;
                        }

                        if (actual_scale - scale).abs() > 0.01 {
                            sync_native_shadow_region_scaled(
                                actual_scale,
                                LayoutSpec::WINDOW_RADIUS,
                            );
                        }

                        if initial_origin.is_none() || (actual_scale - scale).abs() > 0.01 {
                            scale = actual_scale;
                            let phys_w = (visual_w * scale).round() as i32;
                            let phys_h = (visual_h * scale).round() as i32;
                            let phys_margin = (DOCK_MARGIN_LOGICAL * scale).round() as i32;
                            if let Some((px_x, px_y)) =
                                compute_popup_visual_origin(PopupPositionInput {
                                    mode: popup_mode,
                                    phys_w,
                                    phys_h,
                                    margin: phys_margin,
                                    cursor_pos: cursor_screen_pos(),
                                    cursor_work_area: cursor_monitor_work_area(),
                                    remembered_origin,
                                    fallback_work_area: remembered_origin
                                        .and_then(|(x, y)| monitor_work_area_for_point(x, y))
                                        .or_else(own_window_monitor_work_area)
                                        .or_else(primary_monitor_work_area),
                                })
                            {
                                apply_own_window_visual_bounds(
                                    px_x,
                                    px_y,
                                    phys_w,
                                    phys_h,
                                    Some(keep_topmost),
                                );
                            }
                        }

                        if still_full_panel {
                            let _ = reveal_handle.update(cx, |_, window, cx| {
                                reveal_view.update(cx, |ws, cx| {
                                    ws.history.update(cx, |h, _| h.arm_pointer_hover_guard());
                                });
                                window.refresh();
                            });
                            bring_own_window_to_front(keep_topmost);
                        }
                    })
                    .detach();
                }
                #[cfg(not(target_os = "windows"))]
                {
                    bring_own_window_to_front(keep_topmost);
                }
                #[cfg(target_os = "windows")]
                let focused_now = false;
                #[cfg(not(target_os = "windows"))]
                let focused_now = true;
                self.active_window = Some((any_handle, view));
                self.last_window_focused = focused_now;
                self.awaiting_initial_focus = !focused_now;
                self.panel_opened_at = Some(Instant::now());
                if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                    sm.mark_shown();
                }
            }
            (Err(err), _) => {
                tracing::error!(error = %err, "failed to open ClipboardX floating panel");
            }
            (Ok(_), None) => {
                tracing::error!("floating panel opened without constructing workspace view");
            }
        }
    }

    fn show_panel(&mut self, cx: &mut App) {
        self.show_panel_with_anchor(false, cx);
    }

    fn show_panel_with_anchor(&mut self, anchor_at_capsule: bool, cx: &mut App) {
        if let Some(settings) = &self.settings_window {
            if settings.restore_main_panel_on_close && self.active_window.is_some() {
                self.close_settings_window(true, cx);
                return;
            }
            self.close_settings_window(false, cx);
        }
        self.ensure_window(anchor_at_capsule, cx);
    }

    fn open_settings_window(&mut self, cx: &mut App) {
        self.close_hover_preview(cx);
        self.close_tray_menu(cx);

        if let Some(existing) = &self.settings_window {
            let handle = existing.handle;
            let host = existing.host.clone();
            let raw_hwnd = existing.native_hwnd;
            let ok = handle
                .update(cx, |_, window, cx| {
                    host.update(cx, |h, cx| h.focus_settings(window, cx));
                    #[cfg(not(target_os = "windows"))]
                    window.activate_window();
                })
                .is_ok();
            if ok {
                #[cfg(target_os = "windows")]
                cx.spawn(async move |_| {
                    show_pin_sticker_window(raw_hwnd);
                })
                .detach();
                #[cfg(not(target_os = "windows"))]
                let _ = raw_hwnd;
                return;
            }
            #[cfg(target_os = "windows")]
            if raw_hwnd != 0 {
                unregister_pin_sticker_hwnd(raw_hwnd);
            }
            self.settings_window = None;
        }

        let cfg = self.runtime.snapshot_config();
        let visual_w = cfg.scaled_dual_width();
        let visual_h = cfg.scaled_window_height();
        let pad = WINDOW_SHADOW_MARGIN * 2.0;
        let restore_main_panel_on_close = self
            .active_window
            .as_ref()
            .is_some_and(|(_, view)| view.read(cx).stage == FloatingStage::FullPanel);

        // Flush any recent manual resize on the main panel before hiding it behind Settings.
        if restore_main_panel_on_close
            && let Some((handle, view)) = &self.active_window
        {
            let view = view.clone();
            let _ = handle.update(cx, |_, window, cx| {
                view.update(cx, |ws, cx| {
                    ws.hover_expanded_panel = false;
                    ws.flush_custom_panel_size(window, cx);
                });
            });
        }

        let main_scale = self
            .active_window
            .as_ref()
            .and_then(|(h, _)| h.update(cx, |_, win, _| win.scale_factor()).ok())
            .unwrap_or(1.0)
            .max(0.5);

        #[cfg(target_os = "windows")]
        let (bounds, display_id, target_outer_phys) = {
            let work = if restore_main_panel_on_close {
                own_window_monitor_work_area()
                    .or_else(cursor_monitor_work_area)
                    .or_else(primary_monitor_work_area)
            } else {
                cursor_monitor_work_area()
                    .or_else(own_window_monitor_work_area)
                    .or_else(primary_monitor_work_area)
            };
            let displays: Vec<(DisplayId, Bounds<Pixels>)> = cx
                .displays()
                .into_iter()
                .map(|d| (d.id(), d.visible_bounds()))
                .collect();
            if let Some(work_area) = work {
                let (wl, wt, wr, wb) = work_area;
                let matched_display =
                    match_display_for_physical_work_area(&displays, work_area).map(|(id, _)| id);
                let phys_w = (visual_w * main_scale).round() as i32;
                let phys_h = (visual_h * main_scale).round() as i32;
                let margin = (DOCK_MARGIN_LOGICAL * main_scale).round() as i32;
                let min_x = wl + margin;
                let max_x = (wr - phys_w - margin).max(min_x);
                let min_y = wt + margin;
                let max_y = (wb - phys_h - margin).max(min_y);
                let (vis_x, vis_y) = if restore_main_panel_on_close
                    && let Some((ml, mt, mr, _mb)) = own_window_visual_rect()
                {
                    let pref_x = if ml + phys_w > wr - margin {
                        mr - phys_w
                    } else {
                        ml
                    };
                    (pref_x.clamp(min_x, max_x), mt.clamp(min_y, max_y))
                } else {
                    (
                        (wl + (wr - wl - phys_w) / 2).clamp(min_x, max_x),
                        (wt + (wb - wt - phys_h) / 2).clamp(min_y, max_y),
                    )
                };
                let shadow_pad = (WINDOW_SHADOW_MARGIN * main_scale).round() as i32;
                (
                    build_window_bounds_from_physical_visual(
                        vis_x,
                        vis_y,
                        phys_w,
                        phys_h,
                        WINDOW_SHADOW_MARGIN,
                        main_scale,
                    ),
                    matched_display,
                    Some((
                        vis_x - shadow_pad,
                        vis_y - shadow_pad,
                        phys_w + shadow_pad * 2,
                        phys_h + shadow_pad * 2,
                    )),
                )
            } else {
                (
                    WindowBounds::centered(size(px(visual_w + pad), px(visual_h + pad)), cx),
                    None,
                    None,
                )
            }
        };

        #[cfg(not(target_os = "windows"))]
        let (bounds, display_id) = (
            WindowBounds::centered(size(px(visual_w + pad), px(visual_h + pad)), cx),
            None,
        );

        #[cfg(target_os = "windows")]
        let (show_immediately, before_hwnds) = (false, snapshot_own_process_hwnds());
        #[cfg(not(target_os = "windows"))]
        let show_immediately = true;

        let options = WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar: None,
            focus: show_immediately,
            show: show_immediately,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            inactive_frame_interval: None,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };

        let runtime = Rc::clone(&self.runtime);
        let close_tx = self.action_tx.clone();
        let wake_close = Rc::clone(&self.wake_drain);
        let mut built_host: Option<Entity<SettingsHostView>> = None;
        let mut raw_hwnd: isize = 0;

        let opened = cx.open_window(options, |window, cx| {
            #[cfg(target_os = "windows")]
            {
                let scale = window.scale_factor().max(0.5);
                let shadow_pad = (WINDOW_SHADOW_MARGIN * scale).round() as i32;
                let corner_radius = (LayoutSpec::WINDOW_RADIUS * scale).round() as i32;
                raw_hwnd = register_newly_created_pin_sticker_hwnd(
                    &before_hwnds,
                    shadow_pad,
                    corner_radius,
                )
                .unwrap_or(0);
            }
            let on_close: SettingsCloseCallback = Rc::new(move |_, _| {
                let _ = close_tx.send(ShellAction::CloseSettingsWindow);
                wake_close();
            });
            let host = cx.new(|cx| {
                let mut view = SettingsHostView::new(runtime, on_close, window, cx);
                #[cfg(target_os = "windows")]
                view.set_native_hwnd(raw_hwnd);
                view
            });
            built_host = Some(host.clone());
            cx.new(|cx| {
                gpui_kit::base::Root::new(host, window, cx).bg(gpui_kit::transparent_black())
            })
        });

        if let (Ok(handle), Some(host)) = (opened, built_host) {
            let any_handle: AnyWindowHandle = handle.into();
            self.settings_window = Some(SettingsWindowState {
                handle: any_handle,
                host: host.clone(),
                native_hwnd: raw_hwnd,
                restore_main_panel_on_close,
            });
            #[cfg(target_os = "windows")]
            {
                let reveal_handle = any_handle;
                let reveal_host = host;
                let hide_main = restore_main_panel_on_close;
                cx.spawn(async move |cx| {
                    let mut actual_scale = main_scale;
                    let alive = reveal_handle
                        .update(cx, |_, window, cx| {
                            actual_scale = window.scale_factor().max(0.5);
                            reveal_host.update(cx, |h, cx| h.focus_settings(window, cx));
                            window.refresh();
                        })
                        .is_ok();
                    if !alive {
                        return;
                    }
                    if raw_hwnd != 0 {
                        if let Some((ox, oy, tw, th)) = target_outer_phys {
                            let (ax, ay, aw, ah) = if (actual_scale - main_scale).abs() > 0.01 {
                                let sp = (WINDOW_SHADOW_MARGIN * actual_scale).round() as i32;
                                let pw = (visual_w * actual_scale).round() as i32;
                                let ph = (visual_h * actual_scale).round() as i32;
                                (ox, oy, pw + sp * 2, ph + sp * 2)
                            } else {
                                (ox, oy, tw, th)
                            };
                            let _ = apply_pin_sticker_outer_bounds(raw_hwnd, ax, ay, aw, ah);
                        }
                        show_pin_sticker_window(raw_hwnd);
                    }
                    let _ = reveal_handle.update(cx, |_, window, _| {
                        window.refresh();
                    });
                    // Hide the main panel AFTER Settings is visible so the user never sees a
                    // desktop flash and the main panel's 328px/680px swapchain stays intact.
                    if hide_main {
                        hide_own_window_keep_state();
                    }
                })
                .detach();
            }
        }
    }

    fn close_settings_window(&mut self, restore_main_if_requested: bool, cx: &mut App) {
        let Some(state) = self.settings_window.take() else {
            return;
        };

        // Step 1: Synchronize theme/config & search focus on the hidden main panel FIRST while
        // still inside `cx`, so its very first visible frame matches any theme/scale/locale
        // edits made in Settings with zero lag.
        let mut reveal_main: Option<(AnyWindowHandle, bool)> = None;
        if restore_main_if_requested
            && state.restore_main_panel_on_close
            && let Some((main_handle, main_view)) = self.active_window.as_ref().cloned()
        {
            let cfg = self.runtime.snapshot_config();
            let mut is_pinned = false;
            let ok = main_handle
                .update(cx, |_, window, cx| {
                    main_view.update(cx, |ws, cx| {
                        is_pinned = ws.is_window_pinned();
                        ws.capsule_expand_trigger = cfg.capsule_expand_trigger;
                        ws.hover_expanded_panel = false;
                        ws.is_focused = true;
                        ws.stage = FloatingStage::FullPanel;
                        ws.apply_theme_immediately(window, cx);
                        if ws.history_snapshot_dirty {
                            ws.history_snapshot_dirty = false;
                            ws.history.update(cx, |h, cx| h.refresh_items(cx));
                        }
                        ws.history.update(cx, |h, cx| {
                            h.arm_pointer_hover_guard();
                            h.focus_search(window, cx);
                        });
                        cx.notify();
                    });
                    window.refresh();
                })
                .is_ok();
            if ok {
                let keep_topmost = is_pinned || cfg.blur_behavior != WindowBlurBehavior::AutoHide;
                reveal_main = Some((main_handle, keep_topmost));
                self.last_window_focused = true;
                self.awaiting_initial_focus = false;
                self.blur_started_at = None;
                self.panel_opened_at = Some(Instant::now());
                self.suppress_blur_until = Some(Instant::now() + Duration::from_millis(450));
                if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                    sm.mark_shown();
                }
            }
        }

        // Step 2: Execute Win32 show/foreground + Settings removal AFTER GPUI releases the
        // current `App` borrow so `WM_ACTIVATE` / `WM_PAINT` never trigger `RefCell` re-entrancy.
        let settings_handle = state.handle;
        let settings_hwnd = state.native_hwnd;
        cx.spawn(async move |cx| {
            if let Some((main_handle, keep_topmost)) = reveal_main {
                bring_own_window_to_front(keep_topmost);
                let _ = main_handle.update(cx, |_, window, _| {
                    #[cfg(not(target_os = "windows"))]
                    window.activate_window();
                    window.refresh();
                });
            }
            #[cfg(target_os = "windows")]
            if settings_hwnd != 0 {
                unregister_pin_sticker_hwnd(settings_hwnd);
            }
            #[cfg(not(target_os = "windows"))]
            let _ = settings_hwnd;
            let _ = settings_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        })
        .detach();
    }

    fn hide_panel(&mut self, cx: &mut App) {
        self.destroy_hover_preview(cx);
        if let Some((handle, view)) = self.active_window.take() {
            let _ = handle.update(cx, |_, window, cx| {
                view.update(cx, |ws, cx| ws.flush_custom_panel_size(window, cx));
                window.remove_window();
            });
        }
        reset_own_window_hwnd();
        self.last_window_focused = false;
        self.awaiting_initial_focus = false;
        self.panel_opened_at = None;
        self.blur_started_at = None;
        if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
            sm.mark_hidden();
        }
        self.quiet_idle_since = None;
        self.idle_reclaimed = false;
    }

    fn enter_standby_for_config(&mut self, cx: &mut App) {
        self.destroy_hover_preview(cx);
        self.last_window_focused = false;
        self.awaiting_initial_focus = false;
        self.panel_opened_at = None;
        self.blur_started_at = None;
        if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
            sm.mark_hidden();
        }
        let cfg = self.runtime.snapshot_config();
        match cfg.blur_behavior {
            WindowBlurBehavior::DockRightCapsule => {
                if let Some((handle, view)) = &self.active_window {
                    let view = view.clone();
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |ws, cx| ws.enter_mini_capsule_idle(window, cx));
                    });
                }
                self.quiet_idle_since = None;
                self.idle_reclaimed = false;
            }
            WindowBlurBehavior::AutoHide => {
                self.hide_panel(cx);
            }
        }
    }

    /// Reclaims transient preview caches, decoded thumbnail textures, SQLite page buffers,
    /// and idle OS working-set pages once the window settles into capsule or tray standby.
    fn perform_idle_memory_reclaim(&mut self, cx: &mut App) {
        let can_reclaim = match &self.active_window {
            None => true,
            Some((_, view)) => view.read(cx).is_quiet_capsule_idle(),
        };
        if !can_reclaim {
            return;
        }
        self.destroy_hover_preview(cx);

        let mut images = self.runtime.drain_image_cache();
        if let Some((handle, view)) = &self.active_window {
            let view = view.clone();
            let _ = handle.update(cx, |_, _, cx| {
                if let Some(extra) = view.update(cx, |ws, cx| ws.reclaim_idle_caches(cx)) {
                    images.push(extra);
                }
            });
        }
        drop(images);

        self.runtime.reclaim_storage_memory();
        trim_process_working_set();
    }

    fn handle_after_paste(&mut self, cx: &mut App) {
        self.close_hover_preview(cx);
        let is_pinned = self
            .active_window
            .as_ref()
            .is_some_and(|(_, view)| view.read(cx).is_window_pinned());
        if is_pinned {
            return;
        }
        let cfg = self.runtime.snapshot_config();
        if cfg.blur_behavior == WindowBlurBehavior::AutoHide {
            self.hide_panel(cx);
            return;
        }
        self.suppress_focus_expand_until = Some(Instant::now() + Duration::from_millis(420));
        self.last_window_focused = false;
        self.blur_started_at = None;
        self.enter_standby_for_config(cx);
    }

    fn handle_tray_action(&mut self, action: TrayAction, cx: &mut App) {
        match action {
            TrayAction::ShowOrHide => {
                self.close_tray_menu(cx);
                let is_full_visible_and_active = self.settings_window.is_none()
                    && (self.last_window_focused || self.awaiting_initial_focus)
                    && self.active_window.as_ref().is_some_and(|(_, view)| {
                        view.read(cx).stage == FloatingStage::FullPanel
                    });
                if is_full_visible_and_active {
                    let blur_mode = self.runtime.snapshot_config().blur_behavior;
                    if blur_mode == WindowBlurBehavior::AutoHide {
                        self.hide_panel(cx);
                    } else {
                        self.last_window_focused = false;
                        self.blur_started_at = None;
                        self.suppress_focus_expand_until =
                            Some(Instant::now() + Duration::from_millis(360));
                        self.enter_standby_for_config(cx);
                    }
                } else {
                    self.show_panel(cx);
                }
            }
            TrayAction::OpenMenu { x, y } => {
                self.open_tray_menu(x, y, cx);
            }
            TrayAction::TogglePause => {
                self.close_tray_menu(cx);
                let _ = self.runtime.toggle_pause();
                self.runtime.notify_ui(UiEvent::HistoryUpdated);
            }
            TrayAction::OpenSettings => {
                self.open_settings_window(cx);
            }
            TrayAction::Quit => {
                self.close_settings_window(false, cx);
                self.close_all_pin_stickers(cx);
                self.destroy_hover_preview(cx);
                self.close_tray_menu(cx);
                cx.quit();
            }
        }
    }

    fn poll_tray_menu_focus(&mut self, cx: &mut App) {
        let Some(state) = self.tray_menu_window.as_mut() else {
            return;
        };

        let any_btn_down = is_any_mouse_button_down();
        if !any_btn_down {
            state.armed_outside_click = true;
        }

        #[cfg(target_os = "windows")]
        {
            if state.armed_outside_click
                && any_btn_down
                && is_cursor_over_tray_popup() == Some(false)
            {
                self.close_tray_menu(cx);
                return;
            }
            let fg_now = is_tray_popup_foreground();
            if fg_now {
                state.saw_foreground = true;
            } else if state.saw_foreground {
                self.close_tray_menu(cx);
                return;
            }
        }

        if state.opened_at.elapsed() < Duration::from_millis(220) {
            return;
        }

        let handle = state.handle;
        let mut still_active = false;
        let ok = handle
            .update(cx, |_, window, _| {
                still_active = window.is_window_active();
            })
            .is_ok();
        if !ok {
            self.tray_menu_window = None;
            reset_transient_popup_hwnd();
            return;
        }

        #[cfg(target_os = "windows")]
        let should_close = {
            let saw_fg = self
                .tray_menu_window
                .as_ref()
                .is_some_and(|s| s.saw_foreground);
            if saw_fg {
                !still_active || !is_tray_popup_foreground()
            } else {
                // If Windows ForegroundLock blocked initial focus steal from taskbar, keep the
                // menu open until the user clicks outside, selects an item, presses Esc, or opens
                // the main panel (already handled by `armed_outside_click` above).
                false
            }
        };
        #[cfg(not(target_os = "windows"))]
        let should_close = !still_active;

        if should_close {
            self.close_tray_menu(cx);
        }
    }

    fn poll_focus_and_docking(&mut self, cx: &mut App) {
        if self.tray_menu_window.is_some() {
            return;
        }
        if let Some(settings) = &self.settings_window {
            let alive = settings.handle.update(cx, |_, _, _| {}).is_ok();
            if alive {
                return;
            }
            self.close_settings_window(true, cx);
        }
        if is_blind_dragging() {
            if !is_left_mouse_button_down()
                && let Some((handle, view)) = self.active_window.as_ref().cloned()
            {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |ws, cx| {
                        ws.finish_blind_drag(window, cx);
                        cx.notify();
                    });
                });
            } else {
                return;
            }
        }

        #[cfg(target_os = "windows")]
        let os_fg = is_own_process_foreground();
        #[cfg(not(target_os = "windows"))]
        let os_fg = false;

        if !os_fg {
            self.runtime.remember_foreground_window();
        }

        let Some((handle, view)) = self.active_window.as_ref().cloned() else {
            return;
        };

        let now = Instant::now();
        let cfg = self.runtime.snapshot_config();

        let (
            ws_stage,
            ws_pointer_over,
            ws_hover_entered,
            ws_hover_left,
            ws_hover_expanded,
            window_pinned,
            editing_form,
        ) = {
            let ws = view.read(cx);
            (
                ws.stage,
                ws.is_pointer_over,
                ws.hover_entered_at,
                ws.hover_left_at,
                ws.hover_expanded_panel,
                ws.is_window_pinned(),
                ws.is_editing_inline_form(cx),
            )
        };

        let in_capsule = ws_stage == FloatingStage::MiniCapsuleIdle;
        let over_preview = self.is_pointer_over_hover_preview(cx);
        let cursor_over_opt =
            is_cursor_over_own_window().map(|over_main| over_main || over_preview);
        let hover_state_changed = cursor_over_opt.is_some_and(|over| over != ws_pointer_over);
        let capsule_timer_pending = (in_capsule && ws_pointer_over && ws_hover_entered.is_some())
            || (ws_stage == FloatingStage::FullPanel
                && ws_hover_expanded
                && !window_pinned
                && !ws_pointer_over
                && ws_hover_left.is_some());

        let mut left_window = false;
        #[cfg(target_os = "windows")]
        let now_focused = {
            if os_fg {
                remember_own_window_hwnd();
            }
            if hover_state_changed || capsule_timer_pending {
                let ok = handle
                    .update(cx, |_, window, cx| {
                        view.update(cx, |ws, cx| {
                            left_window = ws.tick_capsule_hover(now, cursor_over_opt, window, cx);
                        });
                    })
                    .is_ok();
                if !ok {
                    self.active_window = None;
                    reset_own_window_hwnd();
                    if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                        sm.mark_hidden();
                    }
                    self.close_hover_preview(cx);
                    return;
                }
            }
            os_fg
        };

        #[cfg(not(target_os = "windows"))]
        let now_focused = {
            let mut active = false;
            let ok = handle
                .update(cx, |_, window, cx| {
                    active = window.is_window_active();
                    if hover_state_changed || capsule_timer_pending {
                        view.update(cx, |ws, cx| {
                            left_window = ws.tick_capsule_hover(now, cursor_over_opt, window, cx);
                        });
                    }
                })
                .is_ok();
            if !ok {
                self.active_window = None;
                reset_own_window_hwnd();
                if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                    sm.mark_hidden();
                }
                self.close_hover_preview(cx);
                return;
            }
            active
        };

        if left_window && self.hover_preview_visible && !over_preview {
            self.hover_preview_keyboard_pinned = false;
            self.hover_preview_leave_at.get_or_insert(now);
        }

        if now_focused {
            self.blur_started_at = None;
            self.awaiting_initial_focus = false;
            if !self.last_window_focused {
                self.last_window_focused = true;
                let allow_expand = !in_capsule
                    && self
                        .suppress_focus_expand_until
                        .is_none_or(|until| now >= until);
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |ws, cx| {
                        ws.restore_full_panel(allow_expand, false, true, window, cx);
                    });
                });
            }
        } else {
            if window_pinned || editing_form {
                self.blur_started_at = None;
                self.last_window_focused = false;
                return;
            }
            if self.suppress_blur_until.is_some_and(|until| now < until) {
                return;
            }
            if self.last_window_focused {
                let blur_since = *self.blur_started_at.get_or_insert(now);
                if now.duration_since(blur_since) < Duration::from_millis(120) {
                    return;
                }
                self.last_window_focused = false;
                self.awaiting_initial_focus = false;
                if cfg.blur_behavior == WindowBlurBehavior::AutoHide {
                    self.hide_panel(cx);
                } else if !in_capsule {
                    self.enter_standby_for_config(cx);
                }
            } else if self.awaiting_initial_focus && !in_capsule {
                // When launched or woken while an elevated terminal/IDE holds Windows foreground
                // lock, keep the panel visibly open instead of auto-collapsing after 500ms; only
                // dismiss if the user deliberately clicks outside the panel after a brief grace window.
                let grace_elapsed = self
                    .panel_opened_at
                    .is_none_or(|opened| now.duration_since(opened) >= Duration::from_millis(600));
                let clicked_outside =
                    cursor_over_opt == Some(false) && !over_preview && is_any_mouse_button_down();
                if grace_elapsed && clicked_outside {
                    self.awaiting_initial_focus = false;
                    self.panel_opened_at = None;
                    if cfg.blur_behavior == WindowBlurBehavior::AutoHide {
                        self.hide_panel(cx);
                    } else {
                        self.enter_standby_for_config(cx);
                    }
                }
            }
        }
    }

    fn drain_pending_actions(&mut self, cx: &mut App) {
        while let Ok(closed_sid) = self.pin_close_rx.try_recv() {
            self.pin_stickers.retain(|(sid, _, _, raw_hwnd)| {
                let keep = *sid != closed_sid;
                #[cfg(target_os = "windows")]
                if !keep && *raw_hwnd != 0 {
                    unregister_pin_sticker_hwnd(*raw_hwnd);
                }
                #[cfg(not(target_os = "windows"))]
                let _ = raw_hwnd;
                keep
            });
        }

        while let Ok(act) = self.tray_menu_rx.try_recv() {
            self.handle_tray_action(act, cx);
        }

        while let Ok(act) = self.action_rx.try_recv() {
            match act {
                ShellAction::Panel(PanelRequest::HideWindow) => {
                    self.close_hover_preview(cx);
                    if let Some((handle, view)) = &self.active_window {
                        let view = view.clone();
                        let _ = handle.update(cx, |_, _, cx| {
                            view.update(cx, |ws, cx| {
                                if ws.is_window_pinned() {
                                    ws.toggle_window_pin(cx);
                                }
                            });
                        });
                    }
                    let blur_mode = self.runtime.snapshot_config().blur_behavior;
                    if blur_mode == WindowBlurBehavior::DockRightCapsule {
                        let prev_token = self
                            .runtime
                            .last_foreground
                            .lock()
                            .ok()
                            .and_then(|guard| *guard);
                        if let Some(target) = prev_token {
                            let _ = self.runtime.platform.restore_foreground_window(target);
                        }
                        self.last_window_focused = false;
                        self.blur_started_at = None;
                        self.suppress_focus_expand_until =
                            Some(Instant::now() + Duration::from_millis(520));
                        self.enter_standby_for_config(cx);
                    } else {
                        self.hide_panel(cx);
                    }
                }
                ShellAction::Panel(PanelRequest::AfterPaste) => self.handle_after_paste(cx),
                ShellAction::Panel(PanelRequest::OpenSettings) => self.open_settings_window(cx),
                ShellAction::CloseSettingsWindow => self.close_settings_window(true, cx),
                ShellAction::Panel(PanelRequest::ToggleCompact) => {
                    self.close_hover_preview(cx);
                    if let Some((handle, view)) = &self.active_window {
                        let view = view.clone();
                        let _ = handle.update(cx, |_, window, cx| {
                            view.update(cx, |ws, cx| ws.toggle_compact_animated(window, cx));
                        });
                    }
                }
                ShellAction::Panel(PanelRequest::ToggleWindowPin) => {
                    if let Some((handle, view)) = &self.active_window {
                        let view = view.clone();
                        let mut pinned = false;
                        let _ = handle.update(cx, |_, _, cx| {
                            view.update(cx, |ws, cx| {
                                pinned = ws.toggle_window_pin(cx);
                            });
                        });
                        let cfg = self.runtime.snapshot_config();
                        let topmost = pinned || cfg.blur_behavior != WindowBlurBehavior::AutoHide;
                        cx.spawn(async move |_| {
                            set_own_window_topmost(topmost);
                        })
                        .detach();
                    }
                }
                ShellAction::Panel(PanelRequest::HoverPreview(req)) => {
                    self.request_hover_preview(req, cx);
                }
                ShellAction::Panel(PanelRequest::CopyHoverPreviewSelection) => {
                    if self.hover_preview_visible
                        && let Some((handle, view)) = &self.hover_preview_window
                    {
                        let view = view.clone();
                        let _ = handle.update(cx, |_, _, cx| {
                            view.update(cx, |v, cx| {
                                let _ = v.copy_active_selection(cx);
                            });
                        });
                    }
                }
                ShellAction::Panel(PanelRequest::PinToScreen(item_id)) => {
                    self.open_pin_sticker(item_id, cx);
                }
                ShellAction::CapsuleExpandFull => {
                    self.close_hover_preview(cx);
                    self.show_panel_with_anchor(true, cx);
                }
            }
        }
    }

    /// Returns `true` only when the main floating panel currently exists and is actively shown
    /// in `FullPanel` stage (not hidden behind Settings, not collapsed to mini-capsule, and not
    /// closing/waiting to shrink).
    fn is_panel_actually_shown(&self, cx: &App) -> bool {
        if self.settings_window.is_some() {
            return false;
        }
        let Some((_, view)) = &self.active_window else {
            return false;
        };
        let ws = view.read(cx);
        ws.stage == FloatingStage::FullPanel
            && !ws.shell_morph.is_some_and(|m| m.is_closing_to_idle())
    }

    fn tick(&mut self, cx: &mut App) {
        self.poll_tray_menu_focus(cx);
        self.drain_pending_actions(cx);
        self.poll_hover_preview_lifecycle(Instant::now(), cx);

        self.poll_focus_and_docking(cx);

        // Keep `HotkeyTriggerStateMachine` synchronized with the true visual panel state before
        // processing hotkeys so a collapsed/closed panel can never swallow the next press as `Hide`.
        if !self.is_panel_actually_shown(cx)
            && let Ok(mut sm) = self.runtime.trigger_sm.lock()
            && sm.is_visible()
        {
            sm.mark_hidden();
        }

        let cfg = self.runtime.snapshot_config();
        let (hk_event, toggle_outcome) = self.runtime.handle_hotkey_tick();
        let mut just_shown_this_tick = false;

        if let Some(ev) = hk_event {
            match ev {
                HotkeyEventKind::TogglePanelPressed => match toggle_outcome {
                    TriggerOutcome::Show => {
                        just_shown_this_tick = true;
                        self.show_panel(cx);
                        if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                            if cfg.hotkey_trigger_mode == HotkeyTriggerMode::SmartHybrid
                                && !is_hotkey_any_key_held(&cfg.toggle_hotkey)
                            {
                                sm.clear_hold_session();
                            } else {
                                sm.refresh_hold_timer(Instant::now());
                            }
                        }
                        if is_hotkey_main_key_held(&cfg.toggle_hotkey)
                            && let Some((handle, view)) = self.active_window.as_ref().cloned()
                        {
                            let hk = cfg.toggle_hotkey.clone();
                            let _ = handle.update(cx, |_, window, cx| {
                                view.update(cx, |ws, cx| {
                                    ws.history.update(cx, |h, cx| {
                                        h.arm_hotkey_repeat_guard(&hk, window, cx);
                                    });
                                });
                            });
                        }
                    }
                    TriggerOutcome::Hide => {
                        if cfg.blur_behavior == WindowBlurBehavior::AutoHide {
                            self.hide_panel(cx);
                        } else {
                            self.last_window_focused = false;
                            self.blur_started_at = None;
                            self.suppress_focus_expand_until =
                                Some(Instant::now() + Duration::from_millis(360));
                            self.enter_standby_for_config(cx);
                        }
                    }
                    TriggerOutcome::None => {}
                },
                HotkeyEventKind::ToggleCompactPressed => {
                    if self.settings_window.is_none() {
                        self.close_hover_preview(cx);
                        if let Some((handle, view)) = &self.active_window {
                            let view = view.clone();
                            let _ = handle.update(cx, |_, window, cx| {
                                view.update(cx, |ws, cx| ws.toggle_compact_animated(window, cx));
                            });
                        }
                    }
                }
                HotkeyEventKind::TogglePausePressed => {
                    let _ = self.runtime.toggle_pause();
                    self.runtime.notify_ui(UiEvent::HistoryUpdated);
                }
            }
        }

        let needs_poll = self
            .runtime
            .trigger_sm
            .lock()
            .map(|sm| sm.needs_modifier_polling())
            .unwrap_or(false);
        if !just_shown_this_tick && needs_poll {
            let held = is_hotkey_any_key_held(&cfg.toggle_hotkey);
            let outcome = self
                .runtime
                .trigger_sm
                .lock()
                .map(|mut sm| {
                    sm.on_modifier_tick(
                        cfg.hotkey_trigger_mode,
                        held,
                        cfg.hold_threshold_ms,
                        Instant::now(),
                    )
                })
                .unwrap_or(TriggerOutcome::None);
            if outcome == TriggerOutcome::Hide {
                if cfg.blur_behavior == WindowBlurBehavior::AutoHide {
                    self.hide_panel(cx);
                } else {
                    self.last_window_focused = false;
                    self.blur_started_at = None;
                    self.suppress_focus_expand_until =
                        Some(Instant::now() + Duration::from_millis(360));
                    self.enter_standby_for_config(cx);
                }
            }
        }

        // Release the hotkey search-input focus guard as soon as the physical trigger key lifts,
        // restoring seamless type-to-search without any leaked auto-repeat characters.
        if !is_hotkey_main_key_held(&cfg.toggle_hotkey)
            && let Some((handle, view)) = self.active_window.as_ref().cloned()
        {
            let armed = view.read(cx).history.read(cx).has_hotkey_repeat_guard();
            if armed {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |ws, cx| {
                        ws.history.update(cx, |h, cx| {
                            h.release_hotkey_repeat_guard(window, cx);
                        });
                    });
                });
            }
        }

        if let Some(action) = self.runtime.poll_tray_action() {
            self.handle_tray_action(action, cx);
        }

        let updates = self.runtime.drain_ui_events();
        if !updates.is_empty() {
            if updates.contains(&UiEvent::ActivateExistingInstance) {
                self.show_panel(cx);
            }
            let config_changed = updates.contains(&UiEvent::ConfigUpdated);
            let history_changed = updates.contains(&UiEvent::HistoryUpdated);
            let update_changed = updates.contains(&UiEvent::UpdateStateChanged);
            if config_changed {
                let is_pinned = self
                    .active_window
                    .as_ref()
                    .is_some_and(|(_, view)| view.read(cx).is_window_pinned());
                let topmost = is_pinned || cfg.blur_behavior != WindowBlurBehavior::AutoHide;
                cx.spawn(async move |_| {
                    set_own_window_topmost(topmost);
                })
                .detach();
                self.sync_pin_stickers_theme(cx);
            }
            if (config_changed || update_changed)
                && let Some(settings) = &self.settings_window
            {
                let handle = settings.handle;
                let host = settings.host.clone();
                let alive = handle
                    .update(cx, |_, window, cx| {
                        host.update(cx, |h, cx| {
                            h.sync_updates(config_changed, update_changed, window, cx);
                        });
                    })
                    .is_ok();
                if !alive {
                    self.close_settings_window(true, cx);
                }
            }
            let main_hidden = self.settings_window.is_some();
            if let Some((handle, view)) = &self.active_window {
                let view = view.clone();
                let res = handle.update(cx, |_, window, cx| {
                    view.update(cx, |ws, cx| {
                        ws.refresh_events(
                            history_changed,
                            config_changed,
                            update_changed,
                            main_hidden,
                            window,
                            cx,
                        )
                    });
                });
                if res.is_err() {
                    self.active_window = None;
                    reset_own_window_hwnd();
                    if let Ok(mut sm) = self.runtime.trigger_sm.lock() {
                        sm.mark_hidden();
                    }
                }
            }
            if history_changed {
                self.quiet_idle_since = None;
                self.idle_reclaimed = false;
                if self.hover_preview_visible
                    && let Some(req) = self.hover_preview_last_req
                {
                    self.show_hover_preview_now(req, cx);
                }
            }
        }

        let now = Instant::now();
        if let Some(trim_due) = self.startup_trim_at
            && now >= trim_due
        {
            self.startup_trim_at = None;
            self.runtime.reclaim_storage_memory();
            trim_process_working_set();
        }

        // Unified state-machine idle memory reclamation: catches EVERY return to quiet capsule
        // or tray standby (blur, hover-collapse, Esc, after-paste, or background copy pulse).
        if self.is_quiet_standby(cx) {
            if !self.idle_reclaimed {
                let since = *self.quiet_idle_since.get_or_insert(now);
                if now.duration_since(since) >= Duration::from_millis(600) {
                    self.idle_reclaimed = true;
                    self.perform_idle_memory_reclaim(cx);
                }
            }
        } else {
            self.quiet_idle_since = None;
            self.idle_reclaimed = false;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverBridgeAction {
    KeepOpen,
    ArmGraceTimer(Instant),
    CloseNow,
}

/// Evaluates the 140ms cross-gap bridge state machine between the slim list and the external
/// hover preview card so moving across the `8px` gap keeps the popup alive, while leaving both
/// windows dismisses it cleanly.
fn next_hover_bridge_action(
    leave_at: Option<Instant>,
    keyboard_pinned: bool,
    over_preview: bool,
    over_main_window: bool,
    now: Instant,
) -> HoverBridgeAction {
    if over_preview || keyboard_pinned {
        return HoverBridgeAction::KeepOpen;
    }
    if let Some(left) = leave_at {
        if now.saturating_duration_since(left) >= Duration::from_millis(HOVER_BRIDGE_GRACE_MS) {
            HoverBridgeAction::CloseNow
        } else {
            HoverBridgeAction::KeepOpen
        }
    } else if !over_main_window {
        HoverBridgeAction::ArmGraceTimer(now)
    } else {
        HoverBridgeAction::KeepOpen
    }
}

/// Computes logical popup bounds beside the main window on non-Windows platforms.
#[cfg(not(target_os = "windows"))]
fn compute_logical_popup_bounds(
    main_bounds: Bounds<gpui_kit::Pixels>,
    row_visual_center_y: f32,
    card_w: f32,
    total_w: f32,
    total_h: f32,
) -> (Bounds<gpui_kit::Pixels>, bool) {
    let main_vis_x = f32::from(main_bounds.origin.x) + WINDOW_SHADOW_MARGIN;
    let main_vis_y = f32::from(main_bounds.origin.y) + WINDOW_SHADOW_MARGIN;
    let main_vis_r =
        f32::from(main_bounds.origin.x + main_bounds.size.width) - WINDOW_SHADOW_MARGIN;
    let fits_left = main_vis_x - HOVER_CARD_GAP - card_w >= 4.0;
    let (vis_x, on_left) = if fits_left {
        (main_vis_x - HOVER_CARD_GAP - HOVER_POPUP_CANVAS_WIDTH, true)
    } else {
        (main_vis_r + HOVER_CARD_GAP, false)
    };
    let anchor_y = main_vis_y + row_visual_center_y;
    let vis_y = (anchor_y - HOVER_POPUP_CANVAS_HEIGHT * 0.5).max(4.0);
    (
        Bounds::new(
            point(
                px(vis_x - WINDOW_SHADOW_MARGIN),
                px(vis_y - WINDOW_SHADOW_MARGIN),
            ),
            size(px(total_w), px(total_h)),
        ),
        on_left,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_bridge_keeps_popup_alive_across_gap_and_closes_after_grace() {
        let t0 = Instant::now();
        // Pointer leaves row: grace timer armed at t0 -> stays open at +80ms across the 8px gap
        assert_eq!(
            next_hover_bridge_action(
                Some(t0),
                false,
                false,
                false,
                t0 + Duration::from_millis(80)
            ),
            HoverBridgeAction::KeepOpen
        );
        // Pointer enters preview card -> stays open indefinitely
        assert_eq!(
            next_hover_bridge_action(
                Some(t0),
                false,
                true,
                false,
                t0 + Duration::from_millis(500)
            ),
            HoverBridgeAction::KeepOpen
        );
        // Grace timer expires without entering preview card -> closes
        assert_eq!(
            next_hover_bridge_action(
                Some(t0),
                false,
                false,
                false,
                t0 + Duration::from_millis(HOVER_BRIDGE_GRACE_MS + 5)
            ),
            HoverBridgeAction::CloseNow
        );
        // Keyboard-pinned preview stays open even when mouse rests outside both windows
        assert_eq!(
            next_hover_bridge_action(None, true, false, false, t0 + Duration::from_secs(5)),
            HoverBridgeAction::KeepOpen
        );
        // Leaving preview directly into desktop arms the grace timer
        let t_leave = t0 + Duration::from_secs(2);
        assert_eq!(
            next_hover_bridge_action(None, false, false, false, t_leave),
            HoverBridgeAction::ArmGraceTimer(t_leave)
        );
    }

    #[test]
    fn shell_morph_interpolates_offsets_dimensions_and_radius_smoothly() {
        let start = Instant::now();
        let morph = ShellMorphAnim {
            from_x: 145.0,
            from_y: 181.0,
            from_w: CAPSULE_IDLE_WIDTH,
            from_h: CAPSULE_IDLE_HEIGHT,
            from_r: CAPSULE_IDLE_RADIUS,
            to_x: 0.0,
            to_y: 0.0,
            to_w: LayoutSpec::WINDOW_SLIM_WIDTH,
            to_h: LayoutSpec::WINDOW_HEIGHT,
            to_r: LayoutSpec::WINDOW_RADIUS,
            inner_w: LayoutSpec::WINDOW_SLIM_WIDTH,
            inner_h: LayoutSpec::WINDOW_HEIGHT,
            fade_content: true,
            drawer_morph: None,
            glide_window: None,
            completion: MorphCompletion::None,
            started_at: Some(start),
            current_progress: 0.0,
            completion_dispatched: false,
            duration_ms: MotionSpec::FULL_EXPAND_MS,
        };

        let (x0, y0, w0, h0, r0, p0, done0) = morph.sample(start);
        assert_eq!(
            (x0, y0, w0, h0, r0, p0, done0),
            (145.0, 181.0, 38.0, 58.0, 19.0, 0.0, false)
        );

        let (xm, ym, wm, hm, rm, pm, donem) = morph.sample(start + Duration::from_millis(90));
        assert!(xm > 0.0 && xm < 145.0);
        assert!(ym > 0.0 && ym < 181.0);
        assert!(wm > CAPSULE_IDLE_WIDTH && wm < LayoutSpec::WINDOW_SLIM_WIDTH);
        assert!(hm > CAPSULE_IDLE_HEIGHT && hm < LayoutSpec::WINDOW_HEIGHT);
        assert!(rm < CAPSULE_IDLE_RADIUS && rm > LayoutSpec::WINDOW_RADIUS);
        assert!(pm > 0.85 && pm < 1.0);
        assert!(!donem);

        let (x1, y1, w1, h1, r1, p1, done1) = morph.sample(start + Duration::from_millis(240));
        assert_eq!(
            (x1, y1, w1, h1, r1, p1, done1),
            (
                0.0,
                0.0,
                LayoutSpec::WINDOW_SLIM_WIDTH,
                LayoutSpec::WINDOW_HEIGHT,
                LayoutSpec::WINDOW_RADIUS,
                1.0,
                true
            )
        );
    }

    #[test]
    fn shell_morph_anchors_frame_zero_before_start_and_freezes_terminal_state_on_completion() {
        let mut morph = ShellMorphAnim {
            from_x: 352.0,
            from_y: 0.0,
            from_w: LayoutSpec::WINDOW_SLIM_WIDTH,
            from_h: LayoutSpec::WINDOW_HEIGHT,
            from_r: LayoutSpec::WINDOW_RADIUS,
            to_x: 0.0,
            to_y: 0.0,
            to_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            to_h: LayoutSpec::WINDOW_HEIGHT,
            to_r: LayoutSpec::WINDOW_RADIUS,
            inner_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            inner_h: LayoutSpec::WINDOW_HEIGHT,
            fade_content: false,
            drawer_morph: Some(DrawerMorphSpec {
                from_t: 0.0,
                to_t: 1.0,
                slim_w: LayoutSpec::WINDOW_SLIM_WIDTH,
                dual_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            }),
            glide_window: None,
            completion: MorphCompletion::None,
            started_at: None,
            current_progress: 0.0,
            completion_dispatched: false,
            duration_ms: MotionSpec::DRAWER_EXPAND_MS,
        };

        assert!(!morph.is_ticking());
        assert_eq!(
            morph.sample_current(),
            (
                352.0,
                0.0,
                LayoutSpec::WINDOW_SLIM_WIDTH,
                LayoutSpec::WINDOW_HEIGHT,
                LayoutSpec::WINDOW_RADIUS,
                0.0
            )
        );
        assert_eq!(
            morph.sample(Instant::now() + Duration::from_secs(5)),
            (
                352.0,
                0.0,
                LayoutSpec::WINDOW_SLIM_WIDTH,
                LayoutSpec::WINDOW_HEIGHT,
                LayoutSpec::WINDOW_RADIUS,
                0.0,
                false
            )
        );
        assert_eq!(morph.drawer_state_at(0.0).map(|d| d.progress), Some(0.0));

        // Terminal collapse hold: `completion_dispatched` pins p = 1.0 (slim) without ticking.
        morph.drawer_morph = Some(DrawerMorphSpec {
            from_t: 1.0,
            to_t: 0.0,
            slim_w: LayoutSpec::WINDOW_SLIM_WIDTH,
            dual_w: LayoutSpec::WINDOW_DUAL_WIDTH,
        });
        morph.from_x = 0.0;
        morph.to_x = 352.0;
        morph.from_w = LayoutSpec::WINDOW_DUAL_WIDTH;
        morph.to_w = LayoutSpec::WINDOW_SLIM_WIDTH;
        morph.started_at = Some(Instant::now());
        morph.current_progress = 1.0;
        morph.completion_dispatched = true;

        assert!(!morph.is_ticking());
        assert_eq!(
            morph.sample_current(),
            (
                352.0,
                0.0,
                LayoutSpec::WINDOW_SLIM_WIDTH,
                LayoutSpec::WINDOW_HEIGHT,
                LayoutSpec::WINDOW_RADIUS,
                1.0
            )
        );
        assert_eq!(morph.drawer_state_at(1.0).map(|d| d.progress), Some(0.0));
    }

    #[test]
    fn drawer_morph_endpoints_preserve_exact_slim_and_dual_progress() {
        let start = Instant::now();
        let expand = ShellMorphAnim {
            from_x: 352.0,
            from_y: 0.0,
            from_w: LayoutSpec::WINDOW_SLIM_WIDTH,
            from_h: LayoutSpec::WINDOW_HEIGHT,
            from_r: LayoutSpec::WINDOW_RADIUS,
            to_x: 0.0,
            to_y: 0.0,
            to_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            to_h: LayoutSpec::WINDOW_HEIGHT,
            to_r: LayoutSpec::WINDOW_RADIUS,
            inner_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            inner_h: LayoutSpec::WINDOW_HEIGHT,
            fade_content: false,
            drawer_morph: Some(DrawerMorphSpec {
                from_t: 0.0,
                to_t: 1.0,
                slim_w: LayoutSpec::WINDOW_SLIM_WIDTH,
                dual_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            }),
            glide_window: None,
            completion: MorphCompletion::None,
            started_at: Some(start),
            current_progress: 0.0,
            completion_dispatched: false,
            duration_ms: MotionSpec::DRAWER_EXPAND_MS,
        };

        let (_, _, w_mid, _, _, p_mid, done_mid) = expand.sample(start + Duration::from_millis(45));
        assert!(!done_mid);
        let d_mid = expand.drawer_state_at(p_mid).map_or(-1.0, |d| d.progress);
        assert!(d_mid > 0.0 && d_mid < 1.0);
        assert!(w_mid > LayoutSpec::WINDOW_SLIM_WIDTH && w_mid < LayoutSpec::WINDOW_DUAL_WIDTH);

        // Mid-animation reversal from `(w_mid, d_mid)` back to slim starts cleanly at `(w_mid, d_mid)`
        // and arrives at `(WINDOW_SLIM_WIDTH, 0.0)`.
        let reverse = ShellMorphAnim {
            from_x: lerp_f32(352.0, 0.0, p_mid),
            from_y: 0.0,
            from_w: w_mid,
            from_h: LayoutSpec::WINDOW_HEIGHT,
            from_r: LayoutSpec::WINDOW_RADIUS,
            to_x: 352.0,
            to_y: 0.0,
            to_w: LayoutSpec::WINDOW_SLIM_WIDTH,
            to_h: LayoutSpec::WINDOW_HEIGHT,
            to_r: LayoutSpec::WINDOW_RADIUS,
            inner_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            inner_h: LayoutSpec::WINDOW_HEIGHT,
            fade_content: false,
            drawer_morph: Some(DrawerMorphSpec {
                from_t: d_mid,
                to_t: 0.0,
                slim_w: LayoutSpec::WINDOW_SLIM_WIDTH,
                dual_w: LayoutSpec::WINDOW_DUAL_WIDTH,
            }),
            glide_window: None,
            completion: MorphCompletion::ShrinkToSlimPanel {
                target_origin: Some((1580, 310)),
                target_height: LayoutSpec::WINDOW_HEIGHT,
                apply_slim: true,
            },
            started_at: Some(start),
            current_progress: 0.0,
            completion_dispatched: false,
            duration_ms: MotionSpec::DRAWER_COLLAPSE_MS,
        };

        let (_, _, rev_w0, _, _, rev_p0) = reverse.sample_current();
        assert!((rev_w0 - w_mid).abs() < 0.001);
        assert_eq!(rev_p0, 0.0);
        assert_eq!(
            reverse.drawer_state_at(0.0).map(|d| d.progress),
            Some(d_mid)
        );
        let (_, _, rev_w1, _, _, rev_p1, rev_done) =
            reverse.sample(start + Duration::from_millis(200));
        assert!(rev_done);
        assert_eq!(rev_w1, LayoutSpec::WINDOW_SLIM_WIDTH);
        assert_eq!(rev_p1, 1.0);
        assert_eq!(reverse.drawer_state_at(1.0).map(|d| d.progress), Some(0.0));
    }

    #[test]
    fn free_mid_screen_capsule_expand_and_collapse_preserve_exact_pixel_continuity() {
        let work = (0, 0, 1920, 1040);
        // Free capsule parked near top-right (62px from right edge, outside snap threshold)
        let cap_rect = (1820, 60, 1858, 118);
        let placement = CapsulePlacement::Free {
            vis_x: 1820,
            vis_y: 60,
        };
        let (px_x, px_y, offset) =
            compute_panel_bounds_from_capsule(cap_rect, work, placement, None, 680, 420, 12);
        // Dual panel is clamped inside work area at (1228, 12), completely enclosing (1820..1858, 60..118)
        assert_eq!((px_x, px_y), (1228, 12));
        assert_eq!(offset, Some((592, 48)));
        // Initial expand frame renders at px_x + 592 == 1820, px_y + 48 == 60 (0px jump)
        assert_eq!(px_x + 592, cap_rect.0);
        assert_eq!(px_y + 48, cap_rect.1);

        // Collapsing back from (1228, 12, 1908, 432) converges purely in-place with no window glide
        let plan = compute_capsule_collapse_plan(
            (1228, 12, 1908, 432),
            work,
            placement,
            (38, 58, 10, 16),
            1.0,
        );
        assert_eq!((plan.cap_x, plan.cap_y), (1820, 60));
        assert_eq!((plan.to_local_x, plan.to_local_y), (592.0, 48.0));
        assert!(plan.glide_window.is_none());
    }

    #[test]
    fn distant_panel_glides_smoothly_into_docked_capsule_with_zero_end_jump() {
        let work = (0, 0, 1920, 1040);
        let centered_panel = (796, 310, 1124, 730);
        let placement = CapsulePlacement::Docked {
            right: true,
            center_y: None,
        };
        let plan =
            compute_capsule_collapse_plan(centered_panel, work, placement, (38, 58, 10, 16), 1.0);
        assert_eq!(plan.cap_x, 1920 - 38 - 10);
        assert!(plan.glide_window.is_some());
        if let Some(((sx, sy), (ex, ey))) = plan.glide_window {
            assert_eq!((sx, sy), (796, 310));
            // At p = 1.0, glided window origin + local shell offset matches exact capsule coordinates
            assert_eq!(ex + plan.to_local_x.round() as i32, plan.cap_x);
            assert_eq!(ey + plan.to_local_y.round() as i32, plan.cap_y);
        }
    }

    #[test]
    fn popup_position_supports_auto_edge_follow_cursor_and_remember_last() {
        let work = Some((0, 0, 1920, 1040));
        // AutoEdge docks cleanly against right edge, vertically centered.
        let edge = compute_popup_visual_origin(PopupPositionInput {
            mode: WindowPopupPosition::AutoEdge,
            phys_w: 680,
            phys_h: 420,
            margin: 12,
            cursor_pos: Some((400, 300)),
            cursor_work_area: work,
            remembered_origin: None,
            fallback_work_area: work,
        });
        assert_eq!(edge, Some((1920 - 680 - 12, (1040 - 420) / 2)));

        // FollowCursor tracks cursor and clamps cleanly when near bottom-right corner.
        let cur_mid = compute_popup_visual_origin(PopupPositionInput {
            mode: WindowPopupPosition::FollowCursor,
            phys_w: 680,
            phys_h: 420,
            margin: 12,
            cursor_pos: Some((300, 200)),
            cursor_work_area: work,
            remembered_origin: None,
            fallback_work_area: work,
        });
        assert_eq!(cur_mid, Some((318, 218)));
        let cur_corner = compute_popup_visual_origin(PopupPositionInput {
            mode: WindowPopupPosition::FollowCursor,
            phys_w: 680,
            phys_h: 420,
            margin: 12,
            cursor_pos: Some((1890, 1020)),
            cursor_work_area: work,
            remembered_origin: None,
            fallback_work_area: work,
        });
        assert_eq!(cur_corner, Some((1920 - 680 - 12, 1040 - 420 - 12)));

        // RememberLast restores previously dragged position safely.
        let remembered = compute_popup_visual_origin(PopupPositionInput {
            mode: WindowPopupPosition::RememberLast,
            phys_w: 680,
            phys_h: 420,
            margin: 12,
            cursor_pos: Some((100, 100)),
            cursor_work_area: work,
            remembered_origin: Some((520, 260)),
            fallback_work_area: work,
        });
        assert_eq!(remembered, Some((520, 260)));
    }

    #[test]
    fn partially_clamped_slim_to_dual_collapse_restores_exact_pre_expand_origin() {
        let work = Some((0, 0, 1920, 1040));
        // Slim panel at x=1400 expanded to Dual 680 -> clamped to sx=1228 (shifted left by 172px)
        let (tx, ty, lx, ly) = compute_slim_collapse_target(
            (1228, 280),
            Some((1228, 280)),
            Some((1400, 280)),
            work,
            (680, 328, 420, 12),
            1.0,
        );
        assert_eq!((tx, ty), (1400, 280));
        assert_eq!((lx, ly), (172.0, 0.0));
    }

    #[test]
    fn initial_panel_bounds_match_mixed_dpi_and_negative_monitor_coordinates() {
        let primary_id = DisplayId::new(1);
        let left_hidpi_id = DisplayId::new(2);
        // Primary 1920x1040 @ 100% (1.0x), Secondary left monitor [-2880..0, 0..1560] @ 150% (1.5x)
        let displays = vec![
            (
                primary_id,
                Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1040.0))),
            ),
            (
                left_hidpi_id,
                Bounds::new(point(px(-1920.0), px(0.0)), size(px(1920.0), px(1040.0))),
            ),
        ];

        let matched_primary =
            match_display_for_physical_work_area(&displays, (0, 0, 1920, 1040));
        assert_eq!(matched_primary, Some((primary_id, 1.0)));

        let matched_left =
            match_display_for_physical_work_area(&displays, (-2880, 0, 0, 1560));
        assert_eq!(matched_left, Some((left_hidpi_id, 1.5)));

        // AutoEdge on the 150% left monitor converts back to exact physical outer coordinates
        let scale = 1.5_f32;
        let phys_w = (680.0 * scale).round() as i32; // 1020
        let phys_h = (420.0 * scale).round() as i32; // 630
        let phys_margin = (DOCK_MARGIN_LOGICAL * scale).round() as i32; // 18
        let vis = compute_popup_visual_origin(PopupPositionInput {
            mode: WindowPopupPosition::AutoEdge,
            phys_w,
            phys_h,
            margin: phys_margin,
            cursor_pos: Some((-500, 400)),
            cursor_work_area: Some((-2880, 0, 0, 1560)),
            remembered_origin: None,
            fallback_work_area: Some((0, 0, 1920, 1040)),
        });
        assert_eq!(vis, Some((-1038, 465)));

        if let Some((vx, vy)) = vis {
            let wb =
                build_window_bounds_from_physical_visual(vx, vy, phys_w, phys_h, 52.0, scale);
            let b = wb.get_bounds();
            let shadow_pad = (52.0 * scale).round() as i32; // 78
            assert_eq!((f32::from(b.origin.x) * scale).round() as i32, vx - shadow_pad);
            assert_eq!((f32::from(b.origin.y) * scale).round() as i32, vy - shadow_pad);
            assert_eq!(
                (f32::from(b.size.width) * scale).round() as i32,
                phys_w + shadow_pad * 2
            );
            assert_eq!(
                (f32::from(b.size.height) * scale).round() as i32,
                phys_h + shadow_pad * 2
            );
        }
    }

    #[test]
    fn hover_preview_and_tray_menu_compute_exact_bounds_on_negative_left_monitor() {
        let left_work = (-1920, 0, 0, 1040);
        let main_rect = (-700, 200, -20, 620);
        let placement = HoverPopupPlacement {
            phys_canvas_w: 360,
            phys_canvas_h: 340,
            phys_card_w: 320,
            phys_card_h: 220,
            phys_card_radius: 10,
            phys_shadow_margin: 52,
            phys_row_center_y: 320,
            gap_phys: 8,
        };
        let (vis_x, _vis_y, on_left) =
            compute_hover_preview_physical_placement(main_rect, left_work, placement);
        // On a negative-coordinate left monitor, main_l (-700) - 8 - 320 = -1028 >= -1916 -> fits left!
        assert!(on_left);
        assert_eq!(vis_x, -700 - 8 - 360);

        // Near left edge of left monitor -> flips cleanly to the right side of the panel.
        let left_edge_main = (-1908, 200, -1228, 620);
        let (vis_x_r, _, on_left_r) =
            compute_hover_preview_physical_placement(left_edge_main, left_work, placement);
        assert!(!on_left_r);
        assert_eq!(vis_x_r, -1228 + 8);

        // Tray menu near bottom-right of left monitor opens upward and clamps inside work area.
        let (tx, ty) = compute_tray_menu_physical_origin(-40, 1030, 200, 178, left_work);
        assert_eq!(tx, -208);
        assert_eq!(ty, 1030 - 178 - 8);
    }

    #[test]
    fn capsule_hover_timings_are_snappy_and_preserve_preview_bridge() {
        assert_eq!(MotionSpec::CAPSULE_HOVER_OPEN_MS, 0);
        let leave_ms = std::hint::black_box(CAPSULE_LEAVE_COLLAPSE_MS);
        let grace_ms = std::hint::black_box(HOVER_BRIDGE_GRACE_MS);
        assert!(leave_ms > grace_ms);
        assert!(leave_ms <= 200);
    }
}
