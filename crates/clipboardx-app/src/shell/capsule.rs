use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Background, BoxShadow, Hsla, Rgba, div, linear_color_stop, linear_gradient, point,
    px,
};

use crate::icons::{
    brand_capsule_mark, is_blind_dragging, reset_blind_drag_click_guard, was_blind_drag_consumed,
};
use crate::theme::{ThemePalette, lerp_hsla};

/// Logical dimensions for the vertical pill mini-capsule (`38x58`, `r = 19`).
pub const CAPSULE_IDLE_WIDTH: f32 = 38.0;
pub const CAPSULE_IDLE_HEIGHT: f32 = 58.0;
pub const CAPSULE_IDLE_RADIUS: f32 = CAPSULE_IDLE_WIDTH * 0.5;
const CAPSULE_RIM_INSET: f32 = 1.5;

/// Duration of the capture-confirmation pulse feedback after a new clip arrives.
pub const CAPSULE_PULSE_MS: f32 = 650.0;

/// Opaque, zero-border two-layer concentric tonal surface parameters for the mini-capsule shell.
pub struct CapsuleSurfaceStyle {
    pub rim_bg: Background,
    pub core_bg: Background,
    pub indicator_color: Hsla,
    pub indicator_width: f32,
    pub indicator_glow: Option<Hsla>,
    pub shadows: Vec<BoxShadow>,
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a.clamp(0.0, 1.0);
    c
}

fn pure_white(a: f32) -> Hsla {
    Rgba {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: a.clamp(0.0, 1.0),
    }
    .into()
}

fn pure_black(a: f32) -> Hsla {
    Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: a.clamp(0.0, 1.0),
    }
    .into()
}

fn vertical_gradient(top: Hsla, bottom: Hsla) -> Background {
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bottom, 1.0),
    )
}

fn drop_shadow(color: Hsla, offset_x: f32, offset_y: f32, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(offset_x), px(offset_y)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: false,
    }
}

/// Computes opaque concentric rim + core tonal gradients, bottom status indicator styling,
/// and non-inset drop shadows strictly from the active `ThemePalette`.
pub fn capsule_surface_style(
    palette: &ThemePalette,
    hovered: bool,
    dragging: bool,
    pulse_strength: f32,
) -> CapsuleSurfaceStyle {
    let pulse = pulse_strength.clamp(0.0, 1.0);
    let is_pulsing = !dragging && !hovered && pulse > 0.01;

    let (rim_bg, core_bg, shadows) = if palette.is_dark {
        let idle_rim_top = lerp_hsla(palette.bg_hover, pure_white(1.0), 0.22);
        let idle_rim_bottom = lerp_hsla(palette.bg_surface, palette.bg_window, 0.45);
        let idle_core_top = lerp_hsla(palette.bg_elevated, palette.bg_surface, 0.30);
        let idle_core_bottom = lerp_hsla(palette.bg_surface, palette.bg_window, 0.55);

        let idle_shadows = || {
            vec![
                drop_shadow(pure_black(0.42), 0.0, 1.0, 3.0, 0.0),
                drop_shadow(pure_black(0.32), 0.0, 4.0, 10.0, -1.0),
                drop_shadow(pure_black(0.26), 0.0, 10.0, 22.0, -3.0),
            ]
        };

        if dragging {
            (
                vertical_gradient(
                    lerp_hsla(palette.bg_hover, pure_white(1.0), 0.30),
                    palette.bg_surface,
                ),
                vertical_gradient(palette.bg_elevated, palette.bg_surface),
                vec![
                    drop_shadow(pure_black(0.36), 0.0, 2.0, 4.0, 0.0),
                    drop_shadow(pure_black(0.46), 0.0, 12.0, 24.0, -2.0),
                ],
            )
        } else if hovered {
            (
                vertical_gradient(
                    lerp_hsla(palette.accent_blue, pure_white(1.0), 0.24),
                    lerp_hsla(palette.bg_selected, palette.accent_blue, 0.35),
                ),
                vertical_gradient(
                    lerp_hsla(palette.bg_elevated, palette.accent_blue, 0.14),
                    lerp_hsla(palette.bg_surface, palette.bg_selected, 0.35),
                ),
                vec![
                    drop_shadow(with_alpha(palette.accent_blue, 0.28), 0.0, 0.0, 12.0, 0.0),
                    drop_shadow(pure_black(0.42), 0.0, 1.5, 3.0, 0.0),
                    drop_shadow(pure_black(0.36), 0.0, 8.0, 18.0, -2.0),
                ],
            )
        } else if is_pulsing {
            let mut shadows = vec![drop_shadow(
                with_alpha(palette.accent_blue, 0.32 * pulse),
                0.0,
                0.0,
                14.0,
                0.0,
            )];
            shadows.extend(idle_shadows());
            (
                vertical_gradient(
                    lerp_hsla(idle_rim_top, palette.accent_blue, 0.75 * pulse),
                    lerp_hsla(idle_rim_bottom, palette.accent_green, 0.45 * pulse),
                ),
                vertical_gradient(
                    lerp_hsla(idle_core_top, palette.accent_blue_soft, 0.55 * pulse),
                    idle_core_bottom,
                ),
                shadows,
            )
        } else {
            (
                vertical_gradient(idle_rim_top, idle_rim_bottom),
                vertical_gradient(idle_core_top, idle_core_bottom),
                idle_shadows(),
            )
        }
    } else {
        let ink = palette.text_primary;
        let idle_rim_top = pure_white(1.0);
        let idle_rim_bottom = lerp_hsla(palette.bg_elevated, palette.text_muted, 0.16);
        let idle_core_top = pure_white(1.0);
        let idle_core_bottom = lerp_hsla(palette.bg_window, palette.bg_elevated, 0.45);

        let idle_shadows = || {
            vec![
                drop_shadow(with_alpha(ink, 0.14), 0.0, 0.5, 2.0, 0.0),
                drop_shadow(with_alpha(ink, 0.10), 0.0, 4.0, 10.0, -1.0),
                drop_shadow(with_alpha(ink, 0.08), 0.0, 10.0, 22.0, -3.0),
            ]
        };

        if dragging {
            (
                vertical_gradient(
                    pure_white(1.0),
                    lerp_hsla(palette.bg_elevated, palette.text_muted, 0.22),
                ),
                vertical_gradient(pure_white(1.0), palette.bg_elevated),
                vec![
                    drop_shadow(with_alpha(ink, 0.14), 0.0, 2.0, 4.0, 0.0),
                    drop_shadow(with_alpha(ink, 0.16), 0.0, 12.0, 24.0, -2.0),
                ],
            )
        } else if hovered {
            (
                vertical_gradient(
                    lerp_hsla(pure_white(1.0), palette.accent_blue_soft, 0.55),
                    lerp_hsla(palette.accent_blue_soft, palette.accent_blue, 0.32),
                ),
                vertical_gradient(
                    pure_white(1.0),
                    lerp_hsla(palette.bg_window, palette.accent_blue_soft, 0.55),
                ),
                vec![
                    drop_shadow(with_alpha(palette.accent_blue, 0.20), 0.0, 0.0, 12.0, 0.0),
                    drop_shadow(with_alpha(ink, 0.14), 0.0, 1.0, 2.5, 0.0),
                    drop_shadow(with_alpha(ink, 0.12), 0.0, 8.0, 18.0, -2.0),
                ],
            )
        } else if is_pulsing {
            let mut shadows = vec![drop_shadow(
                with_alpha(palette.accent_blue, 0.24 * pulse),
                0.0,
                0.0,
                14.0,
                0.0,
            )];
            shadows.extend(idle_shadows());
            (
                vertical_gradient(
                    lerp_hsla(idle_rim_top, palette.accent_blue_soft, 0.70 * pulse),
                    lerp_hsla(idle_rim_bottom, palette.accent_blue, 0.55 * pulse),
                ),
                vertical_gradient(
                    idle_core_top,
                    lerp_hsla(idle_core_bottom, palette.accent_blue_soft, 0.70 * pulse),
                ),
                shadows,
            )
        } else {
            (
                vertical_gradient(idle_rim_top, idle_rim_bottom),
                vertical_gradient(idle_core_top, idle_core_bottom),
                idle_shadows(),
            )
        }
    };

    let (indicator_width, indicator_color, indicator_glow) = if dragging {
        (12.0, with_alpha(palette.text_secondary, 0.72), None)
    } else if hovered {
        (
            13.0,
            with_alpha(palette.accent_blue, 0.92),
            Some(with_alpha(
                palette.accent_blue,
                if palette.is_dark { 0.45 } else { 0.30 },
            )),
        )
    } else if pulse > 0.02 {
        (
            10.0 + 4.0 * pulse,
            lerp_hsla(palette.accent_blue, palette.accent_green, 0.55 * pulse),
            Some(with_alpha(palette.accent_blue, 0.50 * pulse)),
        )
    } else {
        (
            10.0,
            with_alpha(
                palette.text_muted,
                if palette.is_dark { 0.36 } else { 0.30 },
            ),
            None,
        )
    };

    CapsuleSurfaceStyle {
        rim_bg,
        core_bg,
        indicator_color,
        indicator_width,
        indicator_glow,
        shadows,
    }
}

/// Renders the `38x58` concentric two-layer mini-capsule with layered ClipboardX brand mark,
/// bottom status/grip indicator pill, hover spring scaling, and blind-drag click guard.
pub fn render_idle_mini_capsule(
    icon_scale: f32,
    icon_opacity: f32,
    style: &CapsuleSurfaceStyle,
    palette: &ThemePalette,
    on_expand: Rc<dyn Fn()>,
) -> AnyElement {
    let icon_sz = (23.0 * icon_scale).clamp(18.0, 27.0);
    let inner_radius = CAPSULE_IDLE_RADIUS - CAPSULE_RIM_INSET;

    let mut indicator = div()
        .w(px(style.indicator_width))
        .h(px(3.0))
        .rounded(px(999.0))
        .bg(style.indicator_color);
    if let Some(glow) = style.indicator_glow {
        indicator = indicator.shadow(vec![drop_shadow(glow, 0.0, 0.0, 5.0, 0.0)]);
    }

    div()
        .id("mini-capsule-idle")
        .cursor_pointer()
        .size_full()
        .p(px(CAPSULE_RIM_INSET))
        .rounded(px(CAPSULE_IDLE_RADIUS))
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_mouse_up(gpui_kit::MouseButton::Left, move |_, _, _| {
            if !is_blind_dragging() && !was_blind_drag_consumed() {
                on_expand();
            }
        })
        .child(
            div()
                .size_full()
                .rounded(px(inner_radius))
                .bg(style.core_bg)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .pt(px(2.0))
                .child(
                    div()
                        .opacity(icon_opacity.clamp(0.0, 1.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(brand_capsule_mark(icon_sz, palette.is_dark)),
                )
                .child(indicator),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use clipboardx_model::ThemeId;

    use super::*;

    #[test]
    fn capsule_surface_styles_are_valid_and_non_inset_across_all_themes_and_states() {
        let states = [
            (false, false, 0.0),
            (true, false, 0.0),
            (false, true, 0.0),
            (false, false, 0.75),
        ];

        for theme_id in ThemeId::ALL {
            let palette = ThemePalette::from_theme_id(*theme_id);
            for &(hovered, dragging, pulse) in &states {
                let style = capsule_surface_style(&palette, hovered, dragging, pulse);
                assert!(
                    !style.shadows.is_empty(),
                    "expected drop shadows for {theme_id:?}"
                );
                assert!(
                    style.shadows.iter().all(|s| !s.inset),
                    "capsule shadows must be strictly non-inset for {theme_id:?}"
                );
                assert!(
                    style.indicator_width >= 10.0 && style.indicator_width <= 14.0,
                    "unexpected indicator width {} for {theme_id:?}",
                    style.indicator_width
                );
            }
        }
    }
}
