use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use clipboardx_platform::{
    begin_native_window_drag, cursor_screen_pos, own_window_visual_origin,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AssetSource, ElementId, Hsla, Image, ImageFormat, ImageSource, IntoElement,
    MouseButton, MouseMoveEvent, ObjectFit, Pixels, Point, Result, SharedString, Styled, Window,
    div, img, px, svg,
};

static BLIND_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static BLIND_DRAG_CONSUMED: AtomicBool = AtomicBool::new(false);
static BLIND_DRAG_SHIELDED: AtomicBool = AtomicBool::new(false);

/// Built-in vector icons embedded into the application binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppIcon {
    Search,
    CollapseSidebar,
    ExpandSidebar,
    Pause,
    Settings,
    Close,
    ArrowLeft,
    Shield,
    Priv,
    Plus,
    Key,
    Bolt,
    Eye,
    Download,
    Upload,
    CheckUpdate,
    NewVer,
    External,
    Code,
    Link,
    Text,
    File,
    Copy,
    Clipboard,
}

impl AppIcon {
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Search => "icons/search.svg",
            Self::CollapseSidebar => "icons/collapse_sidebar.svg",
            Self::ExpandSidebar => "icons/expand_sidebar.svg",
            Self::Pause => "icons/pause.svg",
            Self::Settings => "icons/settings.svg",
            Self::Close => "icons/close.svg",
            Self::ArrowLeft => "icons/arrow_left.svg",
            Self::Shield => "icons/shield.svg",
            Self::Priv => "icons/priv.svg",
            Self::Plus => "icons/plus.svg",
            Self::Key => "icons/key.svg",
            Self::Bolt => "icons/bolt.svg",
            Self::Eye => "icons/eye.svg",
            Self::Download => "icons/download.svg",
            Self::Upload => "icons/upload.svg",
            Self::CheckUpdate => "icons/check_update.svg",
            Self::NewVer => "icons/new_ver.svg",
            Self::External => "icons/external.svg",
            Self::Code => "icons/code.svg",
            Self::Link => "icons/link.svg",
            Self::Text => "icons/text.svg",
            Self::File => "icons/file.svg",
            Self::Copy => "icons/copy.svg",
            Self::Clipboard => "icons/clipboard.svg",
        }
    }
}

const APP_SVG_ASSETS: &[(&str, &[u8])] = &[
    (
        AppIcon::Search.asset_path(),
        include_bytes!("../../../assets/icons/search.svg"),
    ),
    (
        AppIcon::CollapseSidebar.asset_path(),
        include_bytes!("../../../assets/icons/collapse_sidebar.svg"),
    ),
    (
        AppIcon::ExpandSidebar.asset_path(),
        include_bytes!("../../../assets/icons/expand_sidebar.svg"),
    ),
    (
        AppIcon::Pause.asset_path(),
        include_bytes!("../../../assets/icons/pause.svg"),
    ),
    (
        AppIcon::Settings.asset_path(),
        include_bytes!("../../../assets/icons/settings.svg"),
    ),
    (
        AppIcon::Close.asset_path(),
        include_bytes!("../../../assets/icons/close.svg"),
    ),
    (
        AppIcon::ArrowLeft.asset_path(),
        include_bytes!("../../../assets/icons/arrow_left.svg"),
    ),
    (
        AppIcon::Shield.asset_path(),
        include_bytes!("../../../assets/icons/shield.svg"),
    ),
    (
        AppIcon::Priv.asset_path(),
        include_bytes!("../../../assets/icons/priv.svg"),
    ),
    (
        AppIcon::Plus.asset_path(),
        include_bytes!("../../../assets/icons/plus.svg"),
    ),
    (
        AppIcon::Key.asset_path(),
        include_bytes!("../../../assets/icons/key.svg"),
    ),
    (
        AppIcon::Bolt.asset_path(),
        include_bytes!("../../../assets/icons/bolt.svg"),
    ),
    (
        AppIcon::Eye.asset_path(),
        include_bytes!("../../../assets/icons/eye.svg"),
    ),
    (
        AppIcon::Download.asset_path(),
        include_bytes!("../../../assets/icons/download.svg"),
    ),
    (
        AppIcon::Upload.asset_path(),
        include_bytes!("../../../assets/icons/upload.svg"),
    ),
    (
        AppIcon::CheckUpdate.asset_path(),
        include_bytes!("../../../assets/icons/check_update.svg"),
    ),
    (
        AppIcon::NewVer.asset_path(),
        include_bytes!("../../../assets/icons/new_ver.svg"),
    ),
    (
        AppIcon::External.asset_path(),
        include_bytes!("../../../assets/icons/external.svg"),
    ),
    (
        AppIcon::Code.asset_path(),
        include_bytes!("../../../assets/icons/code.svg"),
    ),
    (
        AppIcon::Link.asset_path(),
        include_bytes!("../../../assets/icons/link.svg"),
    ),
    (
        AppIcon::Text.asset_path(),
        include_bytes!("../../../assets/icons/text.svg"),
    ),
    (
        AppIcon::File.asset_path(),
        include_bytes!("../../../assets/icons/file.svg"),
    ),
    (
        AppIcon::Copy.asset_path(),
        include_bytes!("../../../assets/icons/copy.svg"),
    ),
    (
        AppIcon::Clipboard.asset_path(),
        include_bytes!("../../../assets/icons/clipboard.svg"),
    ),
];

const BRAND_APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/brand/app_icon_256.png");
const BRAND_CAPSULE_LIGHT_PNG: &[u8] =
    include_bytes!("../../../assets/brand/capsule_mark_light_128.png");
const BRAND_CAPSULE_NIGHT_PNG: &[u8] =
    include_bytes!("../../../assets/brand/capsule_mark_night_128.png");

fn brand_app_icon_image() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            BRAND_APP_ICON_PNG.to_vec(),
        ))
    }))
}

fn brand_capsule_mark_image(is_dark: bool) -> Arc<Image> {
    static LIGHT_ICON: OnceLock<Arc<Image>> = OnceLock::new();
    static NIGHT_ICON: OnceLock<Arc<Image>> = OnceLock::new();
    if is_dark {
        Arc::clone(NIGHT_ICON.get_or_init(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                BRAND_CAPSULE_NIGHT_PNG.to_vec(),
            ))
        }))
    } else {
        Arc::clone(LIGHT_ICON.get_or_init(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                BRAND_CAPSULE_LIGHT_PNG.to_vec(),
            ))
        }))
    }
}

/// Unified asset source serving bundled application SVG icons first,
/// falling back to `gpui_kit::assets::AllAssets` for supplementary controls.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = APP_SVG_ASSETS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit::assets::AllAssets.list(path)?;
        for (p, _) in APP_SVG_ASSETS {
            if p.starts_with(path) {
                items.push((*p).into());
            }
        }
        Ok(items)
    }
}

/// Renders a bundled vector SVG icon tinted with `color`.
pub fn app_icon(icon: AppIcon, size_px: f32, color: Hsla) -> AnyElement {
    svg()
        .path(icon.asset_path())
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(color)
        .into_any_element()
}

/// Renders the frameless glass-embedded ClipboardX sapphire-X mark inside the floating capsule.
pub fn brand_capsule_mark(size_px: f32, is_dark: bool) -> AnyElement {
    img(ImageSource::Image(brand_capsule_mark_image(is_dark)))
        .size(px(size_px))
        .object_fit(ObjectFit::Contain)
        .flex_shrink_0()
        .into_any_element()
}

/// Renders the full-color ClipboardX squircle application icon derived from `assets/brand/app_icon.svg`.
pub fn brand_app_icon(size_px: f32) -> AnyElement {
    img(ImageSource::Image(brand_app_icon_image()))
        .size(px(size_px))
        .object_fit(ObjectFit::Contain)
        .flex_shrink_0()
        .into_any_element()
}

/// Renders a supplementary built-in kit icon for auxiliary controls.
pub fn kit_icon(name: IconName, size_px: f32, color: Hsla) -> AnyElement {
    Icon::new(name)
        .with_size(px(size_px))
        .text_color(color)
        .into_any_element()
}

/// Wraps an interactive text input container so mouse-drag text selection never triggers window dragging.
pub fn input_shield(id: impl Into<ElementId>, inner: AnyElement) -> AnyElement {
    div()
        .id(id)
        .w_full()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            BLIND_DRAG_SHIELDED.store(true, Ordering::Release);
            BLIND_DRAG_ACTIVE.store(false, Ordering::Release);
            BLIND_DRAG_CONSUMED.store(false, Ordering::Release);
            cx.stop_propagation();
        })
        .child(inner)
        .into_any_element()
}

/// Returns whether a blind window drag is currently in progress.
pub fn is_blind_dragging() -> bool {
    BLIND_DRAG_ACTIVE.load(Ordering::Acquire)
}

/// Returns `true` if the latest pointer press-move-release cycle was consumed by a blind
/// window drag (`>= 4px` movement), preventing accidental item activation or button clicks.
pub fn was_blind_drag_consumed() -> bool {
    BLIND_DRAG_CONSUMED.load(Ordering::Acquire)
}

/// Resets blind-drag consumption flags on a fresh left-button press inside an interactive row or pill.
pub fn reset_blind_drag_click_guard() {
    BLIND_DRAG_SHIELDED.store(false, Ordering::Release);
    BLIND_DRAG_CONSUMED.store(false, Ordering::Release);
}

/// Tracks pointer press + 4px threshold across the entire borderless window (including list items,
/// preview cards, quick-paste cards, and the mini-capsule) so users can blind-drag anywhere
/// outside text inputs while preserving crisp `< 4px` click-release activation.
#[derive(Default)]
pub struct BlindDragTracker {
    press_window_point: Option<Point<Pixels>>,
    press_screen_cursor: Option<(i32, i32)>,
    press_visual_origin: Option<(i32, i32)>,
    dragging: bool,
}

impl BlindDragTracker {
    pub fn on_mouse_down(&mut self, position: Point<Pixels>) {
        // Any mouse-down reaching the outer shell was not intercepted by `input_shield`'s
        // `stop_propagation()`, so we always clear stale shield flags and arm a fresh press.
        BLIND_DRAG_SHIELDED.store(false, Ordering::Release);
        self.press_window_point = Some(position);
        self.press_screen_cursor = cursor_screen_pos();
        self.press_visual_origin = own_window_visual_origin();
        self.dragging = false;
        BLIND_DRAG_ACTIVE.store(false, Ordering::Release);
        BLIND_DRAG_CONSUMED.store(false, Ordering::Release);
    }

    /// Finishes the current pointer press/drag cycle and returns `true` if the window was moved.
    pub fn on_mouse_up(&mut self) -> bool {
        let was_dragging = self.dragging || BLIND_DRAG_ACTIVE.load(Ordering::Acquire);
        self.clear();
        was_dragging
    }

    fn clear(&mut self) {
        self.press_window_point = None;
        self.press_screen_cursor = None;
        self.press_visual_origin = None;
        self.dragging = false;
        BLIND_DRAG_ACTIVE.store(false, Ordering::Release);
        BLIND_DRAG_SHIELDED.store(false, Ordering::Release);
    }

    pub fn on_mouse_move(&mut self, ev: &MouseMoveEvent, window: &mut Window) -> Option<(i32, i32)> {
        if ev.pressed_button != Some(MouseButton::Left) {
            self.clear();
            return None;
        }
        if BLIND_DRAG_SHIELDED.load(Ordering::Acquire) {
            return None;
        }
        if self.press_window_point.is_none() {
            self.press_window_point = Some(ev.position);
            self.press_screen_cursor = cursor_screen_pos();
            self.press_visual_origin = own_window_visual_origin();
            self.dragging = false;
            BLIND_DRAG_CONSUMED.store(false, Ordering::Release);
        }

        if let (Some((start_cx, start_cy)), Some((start_wx, start_wy)), Some((cur_cx, cur_cy))) = (
            self.press_screen_cursor,
            self.press_visual_origin,
            cursor_screen_pos(),
        ) {
            let dx = cur_cx - start_cx;
            let dy = cur_cy - start_cy;
            if !self.dragging && (dx * dx + dy * dy) >= 16 {
                self.dragging = true;
                BLIND_DRAG_ACTIVE.store(true, Ordering::Release);
                BLIND_DRAG_CONSUMED.store(true, Ordering::Release);
            }
            if self.dragging {
                return Some((start_wx + dx, start_wy + dy));
            }
            return None;
        }

        let origin = self.press_window_point?;
        let dx = f32::from(ev.position.x - origin.x);
        let dy = f32::from(ev.position.y - origin.y);
        if dx * dx + dy * dy >= 16.0 {
            self.clear();
            BLIND_DRAG_CONSUMED.store(true, Ordering::Release);
            begin_native_window_drag();
            window.start_window_move();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::point;

    #[test]
    fn blind_drag_click_guard_resets_and_preserves_consumption_until_next_press() {
        reset_blind_drag_click_guard();
        assert!(!is_blind_dragging());
        assert!(!was_blind_drag_consumed());

        BLIND_DRAG_ACTIVE.store(true, Ordering::Release);
        BLIND_DRAG_CONSUMED.store(true, Ordering::Release);
        assert!(is_blind_dragging());
        assert!(was_blind_drag_consumed());

        let mut tracker = BlindDragTracker {
            dragging: true,
            ..Default::default()
        };
        assert!(tracker.on_mouse_up());
        assert!(!is_blind_dragging());
        // Consumed flag stays true through all mouse-up / click listeners of the current release
        assert!(was_blind_drag_consumed());

        // Next fresh mouse press clears the consumed flag
        tracker.on_mouse_down(point(px(12.0), px(18.0)));
        assert!(!was_blind_drag_consumed());

        // Even if a prior input_shield press left BLIND_DRAG_SHIELDED = true (e.g. released outside
        // the window), a fresh non-input press on the shell clears it and arms blind dragging.
        BLIND_DRAG_SHIELDED.store(true, Ordering::Release);
        tracker.on_mouse_down(point(px(40.0), px(60.0)));
        assert!(!BLIND_DRAG_SHIELDED.load(Ordering::Acquire));
        assert!(tracker.press_window_point.is_some());
    }
}
