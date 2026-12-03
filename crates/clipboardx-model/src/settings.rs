use serde::{Deserialize, Serialize};

use crate::{LayoutSpec, ThemeId, ThemeMode};

/// Supported UI locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Locale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl Locale {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }
}

/// Global hotkey activation mode (Toggle / Hold-to-Peek / Smart Hybrid).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyTriggerMode {
    /// Press < 260ms toggles persistent visibility; hold >= 260ms hides on key release.
    #[default]
    SmartHybrid,
    /// Stays visible only while holding the hotkey modifier, hides immediately on release.
    HoldToPeek,
    /// Press once to show, press again (or Esc) to hide.
    Toggle,
}

/// Default action when pressing Enter on a selected item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PasteActionMode {
    #[default]
    AutoPaste,
    CopyOnly,
}

/// Behavior when the floating panel loses focus to another desktop window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowBlurBehavior {
    /// Collapse into the compact right-edge floating mini capsule (38x58) on blur.
    #[default]
    DockRightCapsule,
    /// Hide completely to the system tray whenever focus is lost.
    AutoHide,
}

/// Positioning strategy when the main floating panel is invoked via hotkey or tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowPopupPosition {
    /// Dock cleanly near the monitor's right edge without obstructing the central workspace.
    #[default]
    AutoEdge,
    /// Open near the active mouse cursor position, clamped safely inside the cursor monitor.
    FollowCursor,
    /// Restore the last manually dragged window coordinates across invocations (Ditto-style).
    RememberLast,
}

impl WindowPopupPosition {
    pub const ALL: &'static [Self] = &[Self::AutoEdge, Self::FollowCursor, Self::RememberLast];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::AutoEdge => "settings.general.popup_pos_edge",
            Self::FollowCursor => "settings.general.popup_pos_cursor",
            Self::RememberLast => "settings.general.popup_pos_remember",
        }
    }

    pub const fn desc_i18n_key(self) -> &'static str {
        match self {
            Self::AutoEdge => "settings.general.popup_pos_edge_sub",
            Self::FollowCursor => "settings.general.popup_pos_cursor_sub",
            Self::RememberLast => "settings.general.popup_pos_remember_sub",
        }
    }
}

/// Gesture that expands the docked `38x58` mini-capsule into the full floating panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleExpandTrigger {
    /// Automatically expands when hovering the pointer over the mini-capsule (`default`).
    #[default]
    Hover,
    /// Plays a subtle liquid-glass spring highlight on hover and expands only on left-click.
    Click,
}

/// Unlock policy for the separate encrypted account vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VaultUnlockPolicy {
    /// Store the vault DEK in the OS keyring for passwordless local access.
    TrustedDeviceNoPrompt,
    /// Require master password or OS biometrics, cached for `vault_timeout_minutes`.
    #[default]
    PromptWithTimeout,
    /// Prompt once per application session.
    OncePerSession,
}

/// Release channel for background auto-update checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

/// Borderless settings window navigation sections (SSOT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    VaultPrivacy,
    StorageBackup,
    OcrPlugins,
    AboutUpdates,
}

impl SettingsTab {
    pub const ALL: &'static [Self] = &[
        Self::General,
        Self::Appearance,
        Self::VaultPrivacy,
        Self::StorageBackup,
        Self::OcrPlugins,
        Self::AboutUpdates,
    ];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::General => "settings.nav.general",
            Self::Appearance => "settings.nav.appearance",
            Self::VaultPrivacy => "settings.nav.vault_privacy",
            Self::StorageBackup => "settings.nav.storage_backup",
            Self::OcrPlugins => "settings.nav.ocr_plugins",
            Self::AboutUpdates => "settings.nav.about_updates",
        }
    }
}

/// Retention and size bounds for clipboard history pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionPolicy {
    pub max_days: u32,
    pub max_items: u32,
    pub max_item_bytes: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_days: 30,
            max_items: 2000,
            max_item_bytes: 20 * 1024 * 1024, // 20 MB
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_ui_scale_percent() -> u16 {
    AppConfig::UI_SCALE_DEFAULT
}

fn default_pin_opacity_percent() -> u8 {
    100
}

/// Three-tier UI typography & row-density scale preset (SSOT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiFontScale {
    /// Original compact geek density (`1.0x`, 40px list rows).
    #[default]
    Compact,
    /// Slightly larger balanced readability (`1.12x`, 44px list rows).
    Standard,
    /// Comfortable larger typography for HiDPI/low-scaling screens (`1.25x`, 48px list rows).
    Comfortable,
}

impl UiFontScale {
    pub const ALL: &'static [Self] = &[Self::Compact, Self::Standard, Self::Comfortable];

    /// Multiplier applied to body, title, and code text sizes.
    pub const fn factor(self) -> f32 {
        match self {
            Self::Compact => 1.0,
            Self::Standard => 1.12,
            Self::Comfortable => 1.25,
        }
    }

    /// Logical height of a single history/vault list row.
    pub const fn list_row_height(self) -> f32 {
        match self {
            Self::Compact => 40.0,
            Self::Standard => 44.0,
            Self::Comfortable => 48.0,
        }
    }

    /// Uniform list stride (row height + vertical gap).
    pub const fn list_row_stride(self) -> f32 {
        self.list_row_height() + 4.0
    }

    /// Scales a base font size in logical pixels, rounded to 0.5px increments for crisp rendering.
    pub fn px(self, base: f32) -> f32 {
        ((base * self.factor()) * 2.0).round() / 2.0
    }

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::Compact => "settings.appearance.font_compact",
            Self::Standard => "settings.appearance.font_standard",
            Self::Comfortable => "settings.appearance.font_comfortable",
        }
    }
}

/// Persistent application configuration schema (SSOT).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub locale: Locale,
    pub toggle_hotkey: String,
    pub compact_hotkey: String,
    pub pause_hotkey: String,
    pub hotkey_trigger_mode: HotkeyTriggerMode,
    pub hold_threshold_ms: u64,
    pub paste_mode: PasteActionMode,
    #[serde(default)]
    pub blur_behavior: WindowBlurBehavior,
    #[serde(default)]
    pub popup_position: WindowPopupPosition,
    #[serde(default)]
    pub remembered_window_origin: Option<(i32, i32)>,
    #[serde(default)]
    pub panel_custom_slim_width: Option<u16>,
    #[serde(default)]
    pub panel_custom_dual_width: Option<u16>,
    #[serde(default)]
    pub panel_custom_height: Option<u16>,
    #[serde(default)]
    pub hover_preview_custom_height: Option<u16>,
    #[serde(default = "default_true")]
    pub pin_double_click_close: bool,
    #[serde(default = "default_true")]
    pub pin_hide_panel_after_pin: bool,
    #[serde(default = "default_pin_opacity_percent")]
    pub pin_default_opacity_percent: u8,
    #[serde(default)]
    pub capsule_expand_trigger: CapsuleExpandTrigger,
    #[serde(default = "default_true")]
    pub auto_edge_snap: bool,
    pub launch_at_startup: bool,
    pub remember_compact_mode: bool,
    pub is_compact_mode: bool,
    pub smooth_collapse_animation: bool,
    #[serde(default = "default_true")]
    pub hide_favorites_in_all: bool,
    pub theme_mode: ThemeMode,
    pub dark_theme: ThemeId,
    pub light_theme: ThemeId,
    #[serde(default)]
    pub custom_surface_hex: Option<String>,
    #[serde(default)]
    pub custom_accent_hex: Option<String>,
    #[serde(default)]
    pub ui_font_scale: UiFontScale,
    #[serde(default = "default_ui_scale_percent")]
    pub ui_scale_percent: u16,
    pub window_vibrancy: bool,
    pub vault_unlock_policy: VaultUnlockPolicy,
    pub vault_timeout_minutes: u32,
    pub ignore_confidential_clipboard: bool,
    pub restore_clipboard_after_autofill: bool,
    pub app_blacklist: Vec<String>,
    pub retention: RetentionPolicy,
    pub auto_ocr_native: bool,
    pub active_ocr_plugin: Option<String>,
    pub background_auto_update: bool,
    pub update_channel: UpdateChannel,
    #[serde(default)]
    pub ignored_update_version: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let toggle_hotkey = if cfg!(target_os = "macos") {
            "Cmd+Shift+V".to_owned()
        } else {
            "Alt+V".to_owned()
        };

        Self {
            locale: Locale::ZhCn,
            toggle_hotkey,
            compact_hotkey: "Ctrl+\\".to_owned(),
            pause_hotkey: "Ctrl+Alt+P".to_owned(),
            hotkey_trigger_mode: HotkeyTriggerMode::SmartHybrid,
            hold_threshold_ms: 260,
            paste_mode: PasteActionMode::AutoPaste,
            blur_behavior: WindowBlurBehavior::DockRightCapsule,
            popup_position: WindowPopupPosition::AutoEdge,
            remembered_window_origin: None,
            panel_custom_slim_width: None,
            panel_custom_dual_width: None,
            panel_custom_height: None,
            hover_preview_custom_height: None,
            pin_double_click_close: true,
            pin_hide_panel_after_pin: true,
            pin_default_opacity_percent: 100,
            capsule_expand_trigger: CapsuleExpandTrigger::Hover,
            auto_edge_snap: true,
            launch_at_startup: false,
            remember_compact_mode: true,
            is_compact_mode: false,
            smooth_collapse_animation: true,
            hide_favorites_in_all: true,
            theme_mode: ThemeMode::System,
            dark_theme: ThemeId::ZedOneDark,
            light_theme: ThemeId::MinimalLight,
            custom_surface_hex: None,
            custom_accent_hex: None,
            ui_font_scale: UiFontScale::Compact,
            ui_scale_percent: Self::UI_SCALE_DEFAULT,
            window_vibrancy: false,
            vault_unlock_policy: VaultUnlockPolicy::PromptWithTimeout,
            vault_timeout_minutes: 10,
            ignore_confidential_clipboard: true,
            restore_clipboard_after_autofill: true,
            app_blacklist: vec![
                "1Password".to_owned(),
                "Bitwarden".to_owned(),
                "KeePassXC".to_owned(),
                "Enpass".to_owned(),
                "Keychain Access".to_owned(),
            ],
            retention: RetentionPolicy::default(),
            auto_ocr_native: true,
            active_ocr_plugin: None,
            background_auto_update: false,
            update_channel: UpdateChannel::Stable,
            ignored_update_version: None,
        }
    }
}

impl AppConfig {
    /// Minimum customizable global UI scale percentage (`90%`).
    pub const UI_SCALE_MIN: u16 = 90;
    /// Default global UI scale percentage (`100%`).
    pub const UI_SCALE_DEFAULT: u16 = 100;
    /// Maximum customizable global UI scale percentage (`150%`).
    pub const UI_SCALE_MAX: u16 = 150;
    /// Fine step increment for `-` / `+` buttons (`5%`).
    pub const UI_SCALE_STEP: u16 = 5;

    /// Allowed logical width bounds for manually resized slim single-column panel.
    pub const PANEL_SLIM_WIDTH_MIN: u16 = 260;
    pub const PANEL_SLIM_WIDTH_MAX: u16 = 760;
    /// Allowed logical width bounds for manually resized dual-pane panel.
    pub const PANEL_DUAL_WIDTH_MIN: u16 = 520;
    pub const PANEL_DUAL_WIDTH_MAX: u16 = 1440;
    /// Allowed logical height bounds for manually resized main panel.
    pub const PANEL_HEIGHT_MIN: u16 = 320;
    pub const PANEL_HEIGHT_MAX: u16 = 1080;
    /// Allowed logical height bounds for manually resized hover preview popup (`160..=560px`).
    pub const HOVER_PREVIEW_HEIGHT_MIN: u16 = 160;
    pub const HOVER_PREVIEW_HEIGHT_MAX: u16 = 560;

    /// Returns the active global UI scale percentage clamped to `[90, 150]`.
    pub const fn normalized_ui_scale_percent(&self) -> u16 {
        if self.ui_scale_percent < Self::UI_SCALE_MIN {
            Self::UI_SCALE_MIN
        } else if self.ui_scale_percent > Self::UI_SCALE_MAX {
            Self::UI_SCALE_MAX
        } else {
            self.ui_scale_percent
        }
    }

    /// Global proportional UI scale multiplier (`0.90` ..= `1.50`).
    pub fn ui_scale_factor(&self) -> f32 {
        f32::from(self.normalized_ui_scale_percent()) / 100.0
    }

    /// Scales a base logical pixel value proportionally with `ui_scale_factor`, rounded to `0.5px`.
    pub fn scale_px(&self, base: f32) -> f32 {
        ((base * self.ui_scale_factor()) * 2.0).round() / 2.0
    }

    /// Scaled dual-pane logical window width (e.g. `680px` at 100%, `850px` at 125%).
    pub fn scaled_dual_width(&self) -> f32 {
        (LayoutSpec::WINDOW_DUAL_WIDTH * self.ui_scale_factor()).round()
    }

    /// Scaled slim single-column logical window width (e.g. `328px` at 100%, `410px` at 125%).
    pub fn scaled_slim_width(&self) -> f32 {
        (LayoutSpec::WINDOW_SLIM_WIDTH * self.ui_scale_factor()).round()
    }

    /// Scaled default logical window height (e.g. `420px` at 100%, `525px` at 125%).
    pub fn scaled_window_height(&self) -> f32 {
        (LayoutSpec::WINDOW_HEIGHT * self.ui_scale_factor()).round()
    }

    /// Active dual-pane logical width, preferring the user's persisted custom width when set.
    pub fn effective_dual_width(&self) -> f32 {
        self.panel_custom_dual_width
            .map(|w| f32::from(w.clamp(Self::PANEL_DUAL_WIDTH_MIN, Self::PANEL_DUAL_WIDTH_MAX)))
            .unwrap_or_else(|| self.scaled_dual_width())
    }

    /// Active slim single-column logical width, preferring the user's persisted custom width.
    pub fn effective_slim_width(&self) -> f32 {
        self.panel_custom_slim_width
            .map(|w| f32::from(w.clamp(Self::PANEL_SLIM_WIDTH_MIN, Self::PANEL_SLIM_WIDTH_MAX)))
            .unwrap_or_else(|| self.scaled_slim_width())
    }

    /// Active main panel logical height, preferring the user's persisted custom height.
    pub fn effective_window_height(&self) -> f32 {
        self.panel_custom_height
            .map(|h| f32::from(h.clamp(Self::PANEL_HEIGHT_MIN, Self::PANEL_HEIGHT_MAX)))
            .unwrap_or_else(|| self.scaled_window_height())
    }

    /// Persisted custom logical height for the hover preview popup (`160..=560px`), if customized.
    pub fn effective_hover_preview_height(&self) -> Option<f32> {
        self.hover_preview_custom_height.map(|h| {
            f32::from(h.clamp(
                Self::HOVER_PREVIEW_HEIGHT_MIN,
                Self::HOVER_PREVIEW_HEIGHT_MAX,
            ))
        })
    }

    /// Scaled left list column width in dual-pane mode.
    pub fn scaled_left_list_width(&self) -> f32 {
        (LayoutSpec::LEFT_LIST_WIDTH * self.ui_scale_factor()).round()
    }

    /// Scaled settings sidebar navigation width.
    pub fn scaled_settings_nav_width(&self) -> f32 {
        (LayoutSpec::SETTINGS_NAV_WIDTH * self.ui_scale_factor()).round()
    }

    /// Effective list row height scaling cleanly with `ui_scale_percent`.
    pub fn scaled_list_row_height(&self) -> f32 {
        (LayoutSpec::LIST_ROW_HEIGHT * self.ui_scale_factor()).round()
    }

    /// Effective list row stride (row height + vertical gap).
    pub fn scaled_list_row_stride(&self) -> f32 {
        self.scaled_list_row_height() + (4.0 * self.ui_scale_factor()).round().max(3.0)
    }

    /// Steps the UI scale percentage safely within `[90, 150]`.
    pub fn step_ui_scale(current: u16, delta: i16) -> u16 {
        let next = i32::from(current) + i32::from(delta);
        next.clamp(i32::from(Self::UI_SCALE_MIN), i32::from(Self::UI_SCALE_MAX)) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_safe() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.retention.max_days, 30);
        assert_eq!(cfg.retention.max_items, 2000);
        assert!(cfg.ignore_confidential_clipboard);
        assert!(cfg.restore_clipboard_after_autofill);
        assert!(!cfg.window_vibrancy);
        assert_eq!(cfg.ui_scale_percent, 100);
        assert!(cfg.custom_surface_hex.is_none());
        assert!(cfg.custom_accent_hex.is_none());
    }

    #[test]
    fn ui_scale_clamps_and_scales_window_geometry_proportionally() {
        let mut cfg = AppConfig {
            ui_scale_percent: 125,
            ..Default::default()
        };
        assert_eq!(cfg.scaled_dual_width(), 850.0);
        assert_eq!(cfg.scaled_slim_width(), 410.0);
        assert_eq!(cfg.scaled_window_height(), 525.0);
        assert_eq!(cfg.scaled_list_row_height(), 50.0);

        cfg.ui_scale_percent = 40;
        assert_eq!(cfg.normalized_ui_scale_percent(), AppConfig::UI_SCALE_MIN);
        cfg.ui_scale_percent = 300;
        assert_eq!(cfg.normalized_ui_scale_percent(), AppConfig::UI_SCALE_MAX);
        assert_eq!(AppConfig::step_ui_scale(100, 5), 105);
        assert_eq!(AppConfig::step_ui_scale(150, 5), 150);
        assert_eq!(AppConfig::step_ui_scale(90, -5), 90);
    }

    #[test]
    fn custom_panel_and_hover_dimensions_clamp_and_override_defaults_independently() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.effective_slim_width(), cfg.scaled_slim_width());
        assert_eq!(cfg.effective_dual_width(), cfg.scaled_dual_width());
        assert_eq!(cfg.effective_window_height(), cfg.scaled_window_height());
        assert_eq!(cfg.effective_hover_preview_height(), None);

        cfg.panel_custom_slim_width = Some(396);
        cfg.panel_custom_dual_width = Some(860);
        cfg.panel_custom_height = Some(540);
        cfg.hover_preview_custom_height = Some(420);
        assert_eq!(cfg.effective_slim_width(), 396.0);
        assert_eq!(cfg.effective_dual_width(), 860.0);
        assert_eq!(cfg.effective_window_height(), 540.0);
        assert_eq!(cfg.effective_hover_preview_height(), Some(420.0));

        // Out-of-range values clamp safely.
        cfg.panel_custom_slim_width = Some(100);
        cfg.panel_custom_dual_width = Some(5000);
        cfg.panel_custom_height = Some(99);
        cfg.hover_preview_custom_height = Some(900);
        assert_eq!(
            cfg.effective_slim_width(),
            f32::from(AppConfig::PANEL_SLIM_WIDTH_MIN)
        );
        assert_eq!(
            cfg.effective_dual_width(),
            f32::from(AppConfig::PANEL_DUAL_WIDTH_MAX)
        );
        assert_eq!(
            cfg.effective_window_height(),
            f32::from(AppConfig::PANEL_HEIGHT_MIN)
        );
        assert_eq!(
            cfg.effective_hover_preview_height(),
            Some(f32::from(AppConfig::HOVER_PREVIEW_HEIGHT_MAX))
        );
    }
}
