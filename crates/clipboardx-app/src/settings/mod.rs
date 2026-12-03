use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use clipboardx_core::detect_default_ditto_db_path;
use clipboardx_model::{
    AppConfig, CapsuleExpandTrigger, ClipboardPayload, HotkeyTriggerMode, LayoutSpec, Locale,
    PasteActionMode, PlatformBridge, RgbHex, SettingsTab, ThemeId, ThemeMode, VaultUnlockPolicy,
    WindowBlurBehavior, WindowPopupPosition,
};
use clipboardx_ocr::InstalledOcrPlugin;
use clipboardx_platform::{
    CapturedHotkeyEvent, DesktopSessionDiagnostics, DesktopSessionKind, HotkeyCaptureGuard,
    is_any_own_window_foreground, is_reserved_system_hotkey, list_running_desktop_apps,
    open_external_url, reveal_file_in_os, start_hotkey_capture,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    PathPromptOptions, Render, SharedString, Subscription, Window, div, px,
};
use rust_i18n::t;

use crate::icons::{AppIcon, app_icon, brand_app_icon, input_shield, was_blind_drag_consumed};
use crate::state::{AppRuntime, HotkeySlot, OcrDownloadStatus, StorageBreakdown};
use crate::theme::{
    ThemePalette, hex_to_hsla, mono_font_family, parse_hex_str_hsla, sync_component_theme,
    ui_font_family, ui_weight_bold,
};

const REPO_URL: &str = "https://github.com/RichardQt/ClipboardX";
const ISSUES_URL: &str = "https://github.com/RichardQt/ClipboardX/issues";
const NOTICES_URL: &str = "https://github.com/RichardQt/ClipboardX/blob/main/LICENSE-MIT";

const KEEP_DAYS_OPTIONS: &[u32] = &[7, 30, 90, 365, 0];
const MAX_ITEMS_OPTIONS: &[u32] = &[500, 2000, 5000, 10000, 0];
const MAX_MB_OPTIONS: &[u64] = &[10, 20, 50, 100];
const VAULT_TIMEOUT_OPTIONS: &[u32] = &[5, 15, 30, 60];
const UI_SCALE_PRESETS: &[u16] = &[100, 115, 125, 140];
const PIN_OPACITY_PRESETS: &[u8] = &[100, 90, 80];
const CUSTOM_SURFACE_PRESETS: &[&str] = &["#F3F1EC", "#E8F0E8", "#EAEEF3", "#121826", "#1E2025"];
const CUSTOM_ACCENT_PRESETS: &[&str] = &[
    "#475569", "#5B7FA6", "#4D8B74", "#B07D56", "#7C6FA6", "#B86B77",
];

#[inline]
fn spx(ui_scale: f32, base: f32) -> f32 {
    ((base * ui_scale) * 2.0).round() / 2.0
}

type CloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;
type SegmentClickHandler = Rc<dyn Fn(&gpui_kit::ClickEvent, &mut Window, &mut App)>;

struct CustomColorRowSpec<'a> {
    key: &'static str,
    title: &'a str,
    subtitle: &'a str,
    presets: &'static [&'static str],
    active_hex: Option<&'a str>,
    input: &'a Entity<InputState>,
    is_surface: bool,
}

/// Borderless 680x420 settings center (dark & light tonal hierarchy):
/// 164px calm left navigation rail + spacious `bg/surface` content pane with soft `bg/window` groups.
pub struct SettingsView {
    runtime: Rc<AppRuntime>,
    on_close: CloseCallback,
    focus_handle: FocusHandle,
    pub active_tab: SettingsTab,
    palette: ThemePalette,
    blacklist_input: Entity<InputState>,
    blacklist_adding: bool,
    running_apps: Vec<String>,
    recording_hotkey: Option<HotkeySlot>,
    hotkey_capture_guard: Option<HotkeyCaptureGuard>,
    hotkey_capture_epoch: u64,
    hotkey_error: Option<String>,
    vault_old_pass_input: Entity<InputState>,
    vault_new_pass_input: Entity<InputState>,
    vault_pass_changing: bool,
    vault_pass_status: Option<(String, bool)>,
    cbx_pass_input: Entity<InputState>,
    cbx_pass_expanded: bool,
    storage_status: Option<(String, bool)>,
    ocr_status: Option<String>,
    cached_total_count: u64,
    cached_storage_usage: StorageBreakdown,
    cached_ditto_path: Option<PathBuf>,
    ditto_importing: bool,
    cached_ocr_plugins: Vec<InstalledOcrPlugin>,
    cached_session_diag: DesktopSessionDiagnostics,
    surface_hex_input: Entity<InputState>,
    accent_hex_input: Entity<InputState>,
    custom_color_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SettingsView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        on_close: CloseCallback,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&palette, Some(window), cx);

        let focus_handle = cx.focus_handle();
        let blacklist_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("settings.vault_privacy.blacklist_placeholder").to_string())
        });
        let cbx_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(t!("settings.storage.cbx_pass_placeholder").to_string())
        });
        let vault_old_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("输入当前主密码...")
        });
        let vault_new_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("输入新主密码（至少 4 位）...")
        });
        let init_surface = cfg.custom_surface_hex.clone().unwrap_or_default();
        let init_accent = cfg.custom_accent_hex.clone().unwrap_or_default();
        let surface_hex_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("#F3F1EC");
            if !init_surface.is_empty() {
                st.set_value(init_surface, window, cx);
            }
            st
        });
        let accent_hex_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("#475569");
            if !init_accent.is_empty() {
                st.set_value(init_accent, window, cx);
            }
            st
        });

        let sub = cx.subscribe_in(&blacklist_input, window, |this, state, ev, win, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let raw = state.read(cx).value().to_string();
                let trimmed = raw.trim().to_owned();
                if !trimmed.is_empty() {
                    this.runtime.update_config(|cfg| {
                        if !cfg
                            .app_blacklist
                            .iter()
                            .any(|x| x.eq_ignore_ascii_case(&trimmed))
                        {
                            cfg.app_blacklist.push(trimmed);
                        }
                    });
                    state.update(cx, |s, cx| s.set_value("", win, cx));
                    this.blacklist_adding = false;
                    cx.notify();
                }
            }
        });
        let sub_vault_pw = cx.subscribe_in(
            &vault_new_pass_input,
            window,
            |this, _state, ev, win, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_vault_passphrase_change(win, cx);
                }
            },
        );
        let sub_surface_hex =
            cx.subscribe_in(&surface_hex_input, window, |this, _state, ev, win, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_surface_hex_input(win, cx);
                }
            });
        let sub_accent_hex =
            cx.subscribe_in(&accent_hex_input, window, |this, _state, ev, win, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_accent_hex_input(win, cx);
                }
            });

        let cached_session_diag = runtime.session_diagnostics();

        Self {
            runtime,
            on_close,
            focus_handle,
            active_tab: SettingsTab::General,
            palette,
            blacklist_input,
            blacklist_adding: false,
            running_apps: Vec::new(),
            recording_hotkey: None,
            hotkey_capture_guard: None,
            hotkey_capture_epoch: 0,
            hotkey_error: None,
            vault_old_pass_input,
            vault_new_pass_input,
            vault_pass_changing: false,
            vault_pass_status: None,
            cbx_pass_input,
            cbx_pass_expanded: false,
            storage_status: None,
            ocr_status: None,
            cached_total_count: 0,
            cached_storage_usage: StorageBreakdown::default(),
            cached_ditto_path: detect_default_ditto_db_path(),
            ditto_importing: false,
            cached_ocr_plugins: Vec::new(),
            cached_session_diag,
            surface_hex_input,
            accent_hex_input,
            custom_color_error: None,
            _subscriptions: vec![sub, sub_vault_pw, sub_surface_hex, sub_accent_hex],
        }
    }

    fn apply_surface_hex_input(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let raw = self.surface_hex_input.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            self.custom_color_error = None;
            self.runtime.update_config(|c| c.custom_surface_hex = None);
            cx.notify();
            return;
        }
        if let Some(hex) = RgbHex::parse_hex(&raw) {
            let normalized = hex.to_hex_string();
            self.custom_color_error = None;
            self.surface_hex_input
                .update(cx, |s, cx| s.set_value(normalized.clone(), window, cx));
            self.runtime
                .update_config(|c| c.custom_surface_hex = Some(normalized));
        } else {
            self.custom_color_error =
                Some(t!("settings.appearance.custom_hex_invalid").to_string());
        }
        cx.notify();
    }

    fn apply_accent_hex_input(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let raw = self.accent_hex_input.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            self.custom_color_error = None;
            self.runtime.update_config(|c| c.custom_accent_hex = None);
            cx.notify();
            return;
        }
        if let Some(hex) = RgbHex::parse_hex(&raw) {
            let normalized = hex.to_hex_string();
            self.custom_color_error = None;
            self.accent_hex_input
                .update(cx, |s, cx| s.set_value(normalized.clone(), window, cx));
            self.runtime
                .update_config(|c| c.custom_accent_hex = Some(normalized));
        } else {
            self.custom_color_error =
                Some(t!("settings.appearance.custom_hex_invalid").to_string());
        }
        cx.notify();
    }

    pub fn focus_self(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Switches the settings center to `tab`, clearing any transient inline form state.
    pub fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<'_, Self>) {
        self.active_tab = tab;
        self.storage_status = None;
        self.ocr_status = None;
        self.blacklist_adding = false;
        self.stop_hotkey_recording();
        self.hotkey_error = None;
        self.vault_pass_changing = false;
        self.vault_pass_status = None;
        self.refresh_tab_metrics(tab);
        cx.notify();
    }

    fn refresh_tab_metrics(&mut self, tab: SettingsTab) {
        match tab {
            SettingsTab::StorageBackup => {
                self.cached_total_count = self.runtime.service.total_count().unwrap_or(0);
                self.cached_storage_usage = self.runtime.storage_breakdown();
                self.cached_ditto_path = detect_default_ditto_db_path();
            }
            SettingsTab::OcrPlugins => {
                self.cached_ocr_plugins = self.runtime.list_ocr_plugins();
            }
            SettingsTab::AboutUpdates => {
                self.cached_session_diag = self.runtime.session_diagnostics();
            }
            _ => {}
        }
    }

    /// Updates the rendered theme palette smoothly during the 280ms theme cross-fade.
    pub fn set_animated_palette(&mut self, palette: ThemePalette, cx: &mut Context<'_, Self>) {
        self.palette = palette;
        cx.notify();
    }

    pub fn refresh_locale_placeholders(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.blacklist_input.update(cx, |state, cx| {
            state.set_placeholder(
                t!("settings.vault_privacy.blacklist_placeholder").to_string(),
                window,
                cx,
            );
        });
        self.cbx_pass_input.update(cx, |state, cx| {
            state.set_placeholder(
                t!("settings.storage.cbx_pass_placeholder").to_string(),
                window,
                cx,
            );
        });
        cx.notify();
    }

    fn has_active_ime_composition(&self, window: &mut Window, cx: &mut App) -> bool {
        for input in [
            &self.blacklist_input,
            &self.cbx_pass_input,
            &self.vault_old_pass_input,
            &self.vault_new_pass_input,
        ] {
            if input.update(cx, |s, cx| {
                gpui_kit::EntityInputHandler::marked_text_range(s, window, cx).is_some()
            }) {
                return true;
            }
        }
        false
    }

    fn submit_vault_passphrase_change(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let old_pass =
            zeroize::Zeroizing::new(self.vault_old_pass_input.read(cx).value().to_string());
        let new_pass =
            zeroize::Zeroizing::new(self.vault_new_pass_input.read(cx).value().to_string());
        if new_pass.len() < 4 {
            self.vault_pass_status = Some((t!("vault.passphrase_too_short").to_string(), false));
            cx.notify();
            return;
        }

        let has_envelope = self.runtime.vault.has_passphrase_envelope();
        let res = if has_envelope {
            self.runtime
                .vault
                .change_passphrase(old_pass.as_bytes(), new_pass.as_bytes())
        } else {
            let cfg = self.runtime.snapshot_config();
            let cache_trusted = cfg.vault_unlock_policy == VaultUnlockPolicy::TrustedDeviceNoPrompt;
            if self
                .runtime
                .vault
                .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes)
            {
                self.runtime
                    .vault
                    .attach_passphrase_while_unlocked(new_pass.as_bytes())
            } else {
                self.runtime
                    .vault
                    .init_with_passphrase(new_pass.as_bytes(), cache_trusted)
            }
        };

        match res {
            Ok(()) => {
                self.vault_old_pass_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.vault_new_pass_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.vault_pass_changing = false;
                self.vault_pass_status =
                    Some((t!("settings.vault_privacy.pass_updated").to_string(), true));
                self.focus_self(window, cx);
            }
            Err(_) => {
                self.vault_pass_status = Some((t!("vault.wrong_passphrase").to_string(), false));
            }
        }
        cx.notify();
    }

    fn stop_hotkey_recording(&mut self) {
        self.recording_hotkey = None;
        self.hotkey_capture_guard = None;
        self.hotkey_capture_epoch = self.hotkey_capture_epoch.wrapping_add(1);
    }

    fn begin_hotkey_recording(
        &mut self,
        slot: HotkeySlot,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.hotkey_error = None;
        if self.recording_hotkey == Some(slot) {
            self.stop_hotkey_recording();
            self.focus_self(window, cx);
            cx.notify();
            return;
        }

        self.stop_hotkey_recording();
        self.recording_hotkey = Some(slot);
        self.focus_self(window, cx);

        match start_hotkey_capture() {
            Ok(Some(guard)) => {
                self.hotkey_capture_guard = Some(guard);
                let epoch = self.hotkey_capture_epoch;
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                        let keep_running = this
                            .update(cx, |view, cx| {
                                if view.hotkey_capture_epoch != epoch {
                                    return false;
                                }
                                let Some(active_slot) = view.recording_hotkey else {
                                    view.stop_hotkey_recording();
                                    return false;
                                };
                                if !is_any_own_window_foreground() {
                                    view.stop_hotkey_recording();
                                    cx.notify();
                                    return false;
                                }
                                let mut captured = None;
                                if let Some(guard) = view.hotkey_capture_guard.as_ref() {
                                    while let Some(ev) = guard.try_recv() {
                                        captured = Some(ev);
                                    }
                                } else {
                                    return false;
                                }
                                if let Some(ev) = captured {
                                    view.apply_captured_hotkey_event(active_slot, ev);
                                    cx.notify();
                                }
                                view.recording_hotkey.is_some()
                                    && view.hotkey_capture_guard.is_some()
                            })
                            .unwrap_or(false);
                        if !keep_running {
                            break;
                        }
                    }
                })
                .detach();
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    "Windows hotkey capture hook unavailable, falling back to window keydown: {err}"
                );
            }
        }

        cx.notify();
    }

    fn apply_captured_hotkey_event(&mut self, slot: HotkeySlot, event: CapturedHotkeyEvent) {
        match event {
            CapturedHotkeyEvent::Cancelled => {
                self.stop_hotkey_recording();
                self.hotkey_error = None;
            }
            CapturedHotkeyEvent::MissingModifier => {
                self.hotkey_error =
                    Some(t!("settings.general.hotkey_err_missing_modifier").to_string());
            }
            CapturedHotkeyEvent::ReservedBlocked(spec) => {
                self.stop_hotkey_recording();
                self.hotkey_error =
                    Some(t!("settings.general.hotkey_err_reserved", hotkey = spec).to_string());
            }
            CapturedHotkeyEvent::Unsupported(raw) => {
                self.hotkey_error =
                    Some(t!("settings.general.hotkey_err_unsupported", key = raw).to_string());
            }
            CapturedHotkeyEvent::Captured(spec) => {
                // Release the capture hook before registering the new runtime hotkey/hook.
                self.stop_hotkey_recording();
                if is_reserved_system_hotkey(&spec) {
                    self.hotkey_error =
                        Some(t!("settings.general.hotkey_err_reserved", hotkey = spec).to_string());
                    return;
                }
                match self.runtime.update_hotkey(slot, spec) {
                    Ok(()) => {
                        self.hotkey_error = None;
                    }
                    Err(err) => {
                        self.hotkey_error = Some(
                            t!("settings.general.hotkey_err_conflict", reason = err).to_string(),
                        );
                    }
                }
            }
        }
    }

    fn handle_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.has_active_ime_composition(window, cx) {
            return;
        }

        if let Some(slot) = self.recording_hotkey {
            if self.hotkey_capture_guard.is_some() {
                cx.stop_propagation();
                return;
            }
            let key = ev.keystroke.key.as_str();
            if key == "escape" {
                self.stop_hotkey_recording();
                self.hotkey_error = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            match format_recorded_hotkey(&ev.keystroke) {
                RecordedHotkeyOutcome::IgnoreModifierOnly => {
                    cx.stop_propagation();
                }
                RecordedHotkeyOutcome::MissingModifier => {
                    self.hotkey_error =
                        Some(t!("settings.general.hotkey_err_missing_modifier").to_string());
                    cx.notify();
                    cx.stop_propagation();
                }
                RecordedHotkeyOutcome::Unsupported(raw) => {
                    self.hotkey_error =
                        Some(t!("settings.general.hotkey_err_unsupported", key = raw).to_string());
                    cx.notify();
                    cx.stop_propagation();
                }
                RecordedHotkeyOutcome::Valid(spec) => {
                    self.apply_captured_hotkey_event(slot, CapturedHotkeyEvent::Captured(spec));
                    cx.notify();
                    cx.stop_propagation();
                }
            }
            return;
        }

        if ev.keystroke.key.as_str() == "escape" {
            if self.blacklist_adding {
                self.blacklist_adding = false;
                self.focus_self(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.vault_pass_changing {
                self.vault_pass_changing = false;
                self.focus_self(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.cbx_pass_expanded {
                self.cbx_pass_expanded = false;
                self.focus_self(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            (self.on_close)(window, cx);
            cx.stop_propagation();
        }
    }

    fn open_blacklist_app_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.vault_privacy.blacklist_browse_prompt").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                let name = stem.trim().to_owned();
                if !name.is_empty() {
                    let _ = this.update(cx, |view, cx| {
                        view.runtime.update_config(|cfg| {
                            if !cfg
                                .app_blacklist
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&name))
                            {
                                cfg.app_blacklist.push(name.clone());
                            }
                        });
                        view.blacklist_adding = false;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn open_ocr_zip_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.ocr.choose_zip_prompt").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    let path_str = path.to_string_lossy();
                    match view.runtime.install_ocr_plugin(&path_str, None) {
                        Ok(p) => {
                            view.ocr_status = Some(
                                t!(
                                    "settings.ocr.installed_ok",
                                    name = p.manifest.name,
                                    version = p.manifest.version
                                )
                                .to_string(),
                            );
                            view.cached_ocr_plugins = view.runtime.list_ocr_plugins();
                        }
                        Err(err) => {
                            view.ocr_status = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_cbx_export_picker(&mut self, cx: &mut Context<'_, Self>) {
        let backup_dir = self.runtime.backup_dir();
        let rx = cx.prompt_for_new_path(&backup_dir, Some("clipboardx-backup.cbx"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |view, cx| {
                    let pass_str =
                        zeroize::Zeroizing::new(view.cbx_pass_input.read(cx).value().to_string());
                    let pass_opt = (!pass_str.is_empty()).then_some(pass_str.as_bytes());
                    match view.runtime.export_cbx(&path, pass_opt) {
                        Ok(stats) => {
                            view.storage_status = Some((
                                t!(
                                    "settings.storage.cbx_export_ok",
                                    clips = stats.history_exported,
                                    groups = stats.groups_exported,
                                    vault = stats.vault_exported
                                )
                                .to_string(),
                                false,
                            ));
                        }
                        Err(err) => {
                            view.storage_status = Some((err.to_string(), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_cbx_import_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.storage.cbx_choose_import").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    let pass_str =
                        zeroize::Zeroizing::new(view.cbx_pass_input.read(cx).value().to_string());
                    let pass_opt = (!pass_str.is_empty()).then_some(pass_str.as_bytes());
                    match view.runtime.import_cbx(&path, pass_opt) {
                        Ok(stats) => {
                            view.storage_status = Some((
                                t!(
                                    "settings.storage.cbx_import_ok",
                                    imported = stats.history_imported,
                                    skipped = stats.history_skipped_duplicates,
                                    vault = stats.vault_imported
                                )
                                .to_string(),
                                false,
                            ));
                            view.refresh_tab_metrics(SettingsTab::StorageBackup);
                        }
                        Err(err) => {
                            view.storage_status = Some((err.to_string(), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn run_ditto_import(&mut self, path: PathBuf, cx: &mut Context<'_, Self>) {
        if self.ditto_importing {
            return;
        }
        self.ditto_importing = true;
        self.storage_status = Some((t!("settings.storage.ditto_importing").to_string(), false));
        cx.notify();

        let service = self.runtime.service.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { clipboardx_core::import_ditto_database(service.store(), &path) },
                )
                .await;
            let _ = this.update(cx, |view, cx| {
                view.ditto_importing = false;
                match result {
                    Ok(stats) => {
                        view.storage_status = Some((
                            t!(
                                "settings.storage.ditto_import_ok",
                                imported = stats.imported_items,
                                groups = stats.groups_created,
                                skipped = stats.skipped_duplicates
                            )
                            .to_string(),
                            false,
                        ));
                        view.refresh_tab_metrics(SettingsTab::StorageBackup);
                        view.runtime
                            .notify_ui(crate::state::UiEvent::HistoryUpdated);
                    }
                    Err(err) => {
                        view.storage_status = Some((err.to_string(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_ditto_import_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.storage.ditto_choose_prompt").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.run_ditto_import(path, cx);
                });
            }
        })
        .detach();
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self.recording_hotkey.is_some() && !window.is_window_active() {
            self.stop_hotkey_recording();
        }
        let palette = self.palette.clone();
        let cfg = self.runtime.snapshot_config();

        let (title, content) = match self.active_tab {
            SettingsTab::General => (
                t!("settings.general.title").to_string(),
                self.render_general(&cfg, &palette, cx),
            ),
            SettingsTab::Appearance => (
                t!("settings.appearance.title").to_string(),
                self.render_appearance(&cfg, &palette, cx),
            ),
            SettingsTab::VaultPrivacy => (
                t!("settings.vault_privacy.title").to_string(),
                self.render_vault_privacy(&cfg, &palette, cx),
            ),
            SettingsTab::StorageBackup => (
                t!("settings.storage.title").to_string(),
                self.render_storage_backup(&cfg, &palette, cx),
            ),
            SettingsTab::OcrPlugins => (
                t!("settings.ocr.title").to_string(),
                self.render_ocr_plugins(&cfg, &palette, cx),
            ),
            SettingsTab::AboutUpdates => (
                t!("settings.about.title").to_string(),
                self.render_about_updates(&palette),
            ),
        };

        let rt_zh = Rc::clone(&self.runtime);
        let rt_en = Rc::clone(&self.runtime);
        let ui_scale = cfg.ui_scale_factor();
        let nav_width = cfg.scaled_settings_nav_width();

        div()
            .id("settings-root")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::handle_capture_key_down))
            .size_full()
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .p(px(8.0))
            .flex()
            .gap(px(8.0))
            .overflow_hidden()
            // Left navigation rail (scales proportionally with global UI scale)
            .child(
                div()
                    .w(px(nav_width))
                    .h_full()
                    .flex_shrink_0()
                    .pt(px(10.0))
                    .px(px(6.0))
                    .pb(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .id("settings-nav-brand-drag")
                            .pl(px(8.0))
                            .pb(px(12.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(brand_app_icon(spx(ui_scale, 22.0)))
                            .child(
                                div()
                                    .text_size(px(spx(ui_scale, 13.0)))
                                    .line_height(px(spx(ui_scale, 16.0)))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .child("ClipboardX"),
                            ),
                    )
                    .children(SettingsTab::ALL.iter().copied().map(|tab| {
                        let active = self.active_tab == tab;
                        div()
                            .id(SharedString::from(format!(
                                "settings-nav-{}",
                                tab.i18n_key()
                            )))
                            .cursor_pointer()
                            .w_full()
                            .h(px(spx(ui_scale, 30.0)))
                            .rounded(px(8.0))
                            .bg(if active {
                                palette.bg_selected
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| {
                                s.bg(if active {
                                    palette.bg_selected_hover()
                                } else {
                                    palette.bg_hover
                                })
                            })
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .text_size(px(spx(ui_scale, 12.0)))
                            .line_height(px(spx(ui_scale, 16.0)))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                palette.accent_blue
                            } else {
                                palette.text_secondary
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !was_blind_drag_consumed() && this.active_tab != tab {
                                    this.select_tab(tab, cx);
                                }
                            }))
                            .child(t!(tab.i18n_key()).to_string())
                    }))
                    .child(div().id("settings-nav-drag-spacer").flex_1().w_full())
                    .child(
                        div()
                            .w_full()
                            .h(px(28.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_surface)
                            .p(px(3.0))
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .child(lang_pill(
                                "lang-zh",
                                "中文",
                                cfg.locale == Locale::ZhCn,
                                &palette,
                                cx.listener(move |this, _, win, cx| {
                                    rt_zh.update_config(|c| c.locale = Locale::ZhCn);
                                    this.refresh_locale_placeholders(win, cx);
                                }),
                            ))
                            .child(lang_pill(
                                "lang-en",
                                "EN",
                                cfg.locale == Locale::EnUs,
                                &palette,
                                cx.listener(move |this, _, win, cx| {
                                    rt_en.update_config(|c| c.locale = Locale::EnUs);
                                    this.refresh_locale_placeholders(win, cx);
                                }),
                            )),
                    ),
            )
            // Right Clean Content Surface (bg/surface, r=12, pad=[18,22,16,22])
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .rounded(px(LayoutSpec::RIGHT_SURFACE_RADIUS))
                    .bg(palette.bg_surface)
                    .pt(px(18.0))
                    .px(px(22.0))
                    .pb(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .overflow_hidden()
                    // Single-line minimal header
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("settings-header-drag-title")
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(15.0))
                                    .line_height(px(20.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("settings-back-btn")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .size(px(26.0))
                                    .rounded(px(7.0))
                                    .bg(gpui_kit::transparent_black())
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, _| {
                                        crate::icons::reset_blind_drag_click_guard();
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !was_blind_drag_consumed() {
                                            (this.on_close)(window, cx);
                                        }
                                    }))
                                    .child(app_icon(AppIcon::Close, 13.0, palette.text_secondary)),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-content-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .child(div().w_full().child(content)),
                    ),
            )
    }
}

impl SettingsView {
    /// Renders General, Hotkeys, and Floating Capsule settings.
    fn render_general(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_blur = Rc::clone(&self.runtime);
        let rt_cap_trig = Rc::clone(&self.runtime);
        let rt_edge_snap = Rc::clone(&self.runtime);
        let rt_trig = Rc::clone(&self.runtime);
        let rt_paste = Rc::clone(&self.runtime);
        let rt_startup = Rc::clone(&self.runtime);
        let rt_remember = Rc::clone(&self.runtime);
        let rt_smooth = Rc::clone(&self.runtime);
        let rt_reset_hk = Rc::clone(&self.runtime);

        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(section_header(
                "全局快捷键",
                Some(
                    div()
                        .id("settings-reset-hotkeys")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .hover(|s| s.text_color(palette.accent_blue))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !was_blind_drag_consumed() {
                                this.stop_hotkey_recording();
                                this.hotkey_error = rt_reset_hk.reset_default_hotkeys().err();
                                cx.notify();
                            }
                        }))
                        .child(t!("settings.general.reset_hotkeys").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 14.0, 8.0, palette)
                    .child(interactive_hotkey_row(
                        "hotkey-row-toggle",
                        &t!("settings.general.hotkeys_toggle"),
                        &cfg.toggle_hotkey,
                        self.recording_hotkey == Some(HotkeySlot::Toggle),
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_hotkey_recording(HotkeySlot::Toggle, window, cx);
                        }),
                    ))
                    .child(interactive_hotkey_row(
                        "hotkey-row-compact",
                        &t!("settings.general.hotkeys_compact"),
                        &cfg.compact_hotkey,
                        self.recording_hotkey == Some(HotkeySlot::Compact),
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_hotkey_recording(HotkeySlot::Compact, window, cx);
                        }),
                    ))
                    .child(interactive_hotkey_row(
                        "hotkey-row-pause",
                        &t!("settings.general.hotkeys_pause"),
                        &cfg.pause_hotkey,
                        self.recording_hotkey == Some(HotkeySlot::Pause),
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_hotkey_recording(HotkeySlot::Pause, window, cx);
                        }),
                    ))
                    .when_some(self.hotkey_error.clone(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .text_color(palette.accent_red)
                                .child(err),
                        )
                    })
                    .when(self.runtime.is_hotkey_hook_active(), |el| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .text_color(palette.text_muted)
                                .child(
                                    t!("settings.general.hotkey_system_hook_active").to_string(),
                                ),
                        )
                    }),
            )
            .child(section_header(
                &t!("settings.general.hotkey_mode"),
                None,
                palette,
            ))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.general.mode_hybrid").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::SmartHybrid,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_trig);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.hotkey_trigger_mode = HotkeyTriggerMode::SmartHybrid
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.mode_toggle").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::Toggle,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_trig);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.hotkey_trigger_mode = HotkeyTriggerMode::Toggle
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.mode_hold").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::HoldToPeek,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_trig.update_config(|c| {
                                c.hotkey_trigger_mode = HotkeyTriggerMode::HoldToPeek
                            });
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .child(section_header(
                &t!("settings.general.popup_position"),
                Some(
                    div()
                        .text_size(px(9.5))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .child(t!("settings.general.popup_position_hint").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(div().w_full().flex().items_stretch().gap(px(7.0)).children(
                WindowPopupPosition::ALL.iter().copied().map(|pos| {
                    let active = cfg.popup_position == pos;
                    let rt_pos = Rc::clone(&self.runtime);
                    div()
                        .id(SharedString::from(format!("popup-pos-{}", pos.i18n_key())))
                        .cursor_pointer()
                        .flex_1()
                        .min_w_0()
                        .rounded(px(9.0))
                        .bg(if active {
                            palette.bg_selected
                        } else {
                            palette.bg_window
                        })
                        .hover(|s| {
                            s.bg(if active {
                                palette.bg_selected_hover()
                            } else {
                                palette.bg_hover
                            })
                        })
                        .px(px(10.0))
                        .py(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if !was_blind_drag_consumed() {
                                rt_pos.update_config(|c| c.popup_position = pos);
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if active {
                                            palette.accent_blue
                                        } else {
                                            palette.text_primary
                                        })
                                        .child(t!(pos.i18n_key()).to_string()),
                                )
                                .child(div().size(px(6.5)).flex_shrink_0().rounded(px(99.0)).bg(
                                    if active {
                                        palette.accent_blue
                                    } else {
                                        palette.bg_elevated
                                    },
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .line_height(px(13.0))
                                .text_color(if active {
                                    palette.text_secondary
                                } else {
                                    palette.text_muted
                                })
                                .child(t!(pos.desc_i18n_key()).to_string()),
                        )
                }),
            ))
            .child(section_header(
                &t!("settings.general.blur_behavior"),
                None,
                palette,
            ))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.general.blur_capsule").to_string(),
                        cfg.blur_behavior == WindowBlurBehavior::DockRightCapsule,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_blur);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.blur_behavior = WindowBlurBehavior::DockRightCapsule
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.blur_auto_hide").to_string(),
                        cfg.blur_behavior == WindowBlurBehavior::AutoHide,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_blur
                                .update_config(|c| c.blur_behavior = WindowBlurBehavior::AutoHide);
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .when(
                cfg.blur_behavior == WindowBlurBehavior::DockRightCapsule,
                |el| {
                    el.child(section_header(
                        &t!("settings.general.capsule_trigger"),
                        None,
                        palette,
                    ))
                    .child(clean_segment_bar(
                        palette.bg_code,
                        vec![
                            (
                                t!("settings.general.capsule_trigger_hover").to_string(),
                                cfg.capsule_expand_trigger == CapsuleExpandTrigger::Hover,
                                Rc::new(cx.listener({
                                    let rt = Rc::clone(&rt_cap_trig);
                                    move |_, _, _, cx| {
                                        rt.update_config(|c| {
                                            c.capsule_expand_trigger = CapsuleExpandTrigger::Hover
                                        });
                                        cx.notify();
                                    }
                                })),
                            ),
                            (
                                t!("settings.general.capsule_trigger_click").to_string(),
                                cfg.capsule_expand_trigger == CapsuleExpandTrigger::Click,
                                Rc::new(cx.listener(move |_, _, _, cx| {
                                    rt_cap_trig.update_config(|c| {
                                        c.capsule_expand_trigger = CapsuleExpandTrigger::Click
                                    });
                                    cx.notify();
                                })),
                            ),
                        ],
                        palette,
                    ))
                },
            )
            .child(section_header(
                &t!("settings.general.pin_sticker_title"),
                Some(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(palette.bg_elevated)
                        .font_family(mono_font_family())
                        .text_size(px(9.5))
                        .line_height(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(if cfg!(target_os = "macos") {
                            "Cmd + T"
                        } else {
                            "Ctrl + T"
                        })
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 14.0, 10.0, palette)
                    .child(clean_toggle_row(
                        "toggle-pin-dblclick",
                        &t!("settings.general.pin_dblclick_close"),
                        &t!("settings.general.pin_dblclick_close_sub"),
                        cfg.pin_double_click_close,
                        palette,
                        cx.listener({
                            let rt = Rc::clone(&self.runtime);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.pin_double_click_close = !c.pin_double_click_close;
                                });
                                cx.notify();
                            }
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-pin-hide-panel",
                        &t!("settings.general.pin_hide_panel"),
                        &t!("settings.general.pin_hide_panel_sub"),
                        cfg.pin_hide_panel_after_pin,
                        palette,
                        cx.listener({
                            let rt = Rc::clone(&self.runtime);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.pin_hide_panel_after_pin = !c.pin_hide_panel_after_pin;
                                });
                                cx.notify();
                            }
                        }),
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.5))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .line_height(px(15.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(
                                                t!("settings.general.pin_default_opacity")
                                                    .to_string(),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .line_height(px(13.0))
                                            .text_color(palette.text_muted)
                                            .child(
                                                t!("settings.general.pin_default_opacity_sub")
                                                    .to_string(),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .children(PIN_OPACITY_PRESETS.iter().copied().map(|pct| {
                                        let sel = cfg.pin_default_opacity_percent == pct;
                                        let rt = Rc::clone(&self.runtime);
                                        div()
                                            .id(SharedString::from(format!("pin-opacity-{pct}")))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(if sel {
                                                palette.accent_blue_soft
                                            } else {
                                                palette.bg_elevated
                                            })
                                            .hover(|s| {
                                                s.bg(if sel {
                                                    palette.accent_blue_soft_hover()
                                                } else {
                                                    palette.bg_hover
                                                })
                                            })
                                            .font_family(mono_font_family())
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(if sel {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if sel {
                                                palette.accent_blue
                                            } else {
                                                palette.text_secondary
                                            })
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    rt.update_config(|c| {
                                                        c.pin_default_opacity_percent = pct;
                                                    });
                                                    cx.notify();
                                                }
                                            }))
                                            .child(format!("{pct}%"))
                                    })),
                            ),
                    ),
            )
            .child(
                soft_group(10.0, 14.0, 10.0, palette)
                    .child(clean_toggle_row(
                        "toggle-edge-snap",
                        &t!("settings.general.auto_edge_snap"),
                        &t!("settings.general.auto_edge_snap_sub"),
                        cfg.auto_edge_snap,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_edge_snap.update_config(|c| c.auto_edge_snap = !c.auto_edge_snap);
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-paste-auto",
                        "单击条目直接粘贴",
                        "左键单击立即粘贴至原焦点窗口，关闭后仅写入剪贴板",
                        cfg.paste_mode == PasteActionMode::AutoPaste,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_paste.update_config(|c| {
                                c.paste_mode = if c.paste_mode == PasteActionMode::AutoPaste {
                                    PasteActionMode::CopyOnly
                                } else {
                                    PasteActionMode::AutoPaste
                                };
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-launch-startup",
                        &t!("settings.general.launch_startup"),
                        &t!("settings.general.launch_startup_sub"),
                        cfg.launch_at_startup,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_startup
                                .update_config(|c| c.launch_at_startup = !c.launch_at_startup);
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-remember-compact",
                        &t!("settings.general.remember_compact"),
                        &t!("settings.general.remember_compact_sub"),
                        cfg.remember_compact_mode,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_remember.update_config(|c| {
                                c.remember_compact_mode = !c.remember_compact_mode;
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-smooth-morph",
                        &t!("settings.general.smooth_morph"),
                        &t!("settings.general.smooth_morph_sub"),
                        cfg.smooth_collapse_animation,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_smooth.update_config(|c| {
                                c.smooth_collapse_animation = !c.smooth_collapse_animation;
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-hide-fav-all",
                        &t!("settings.general.hide_favorites_in_all"),
                        &t!("settings.general.hide_favorites_in_all_sub"),
                        cfg.hide_favorites_in_all,
                        palette,
                        cx.listener({
                            let rt_hide_fav = Rc::clone(&self.runtime);
                            move |_, _, _, cx| {
                                rt_hide_fav.update_config(|c| {
                                    c.hide_favorites_in_all = !c.hide_favorites_in_all;
                                });
                                cx.notify();
                            }
                        }),
                    )),
            )
            .into_any_element()
    }

    /// Renders Appearance and dual-theme selection settings.
    fn render_appearance(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_mode = Rc::clone(&self.runtime);
        let rt_dark_1 = Rc::clone(&self.runtime);
        let rt_dark_2 = Rc::clone(&self.runtime);
        let rt_light_1 = Rc::clone(&self.runtime);
        let rt_light_2 = Rc::clone(&self.runtime);
        let rt_vib = Rc::clone(&self.runtime);

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.appearance.mode_system").to_string(),
                        cfg.theme_mode == ThemeMode::System,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_mode);
                            move |_, _, _, cx| {
                                rt.update_config(|c| c.theme_mode = ThemeMode::System);
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.appearance.mode_dark").to_string(),
                        cfg.theme_mode == ThemeMode::AlwaysDark,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_mode);
                            move |_, _, _, cx| {
                                rt.update_config(|c| c.theme_mode = ThemeMode::AlwaysDark);
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.appearance.mode_light").to_string(),
                        cfg.theme_mode == ThemeMode::AlwaysLight,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_mode.update_config(|c| c.theme_mode = ThemeMode::AlwaysLight);
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .child(section_header(
                &t!("settings.appearance.dark_palette"),
                None,
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(theme_preview_card(
                                ThemeId::ZedOneDark,
                                "Dark",
                                ThemeSwatch::from_theme_id(ThemeId::ZedOneDark),
                                cfg.dark_theme == ThemeId::ZedOneDark,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_dark_1.update_config(|c| c.dark_theme = ThemeId::ZedOneDark);
                                    cx.notify();
                                }),
                            ))
                            .child(theme_preview_card(
                                ThemeId::CatppuccinMocha,
                                "Mocha",
                                ThemeSwatch::from_theme_id(ThemeId::CatppuccinMocha),
                                cfg.dark_theme == ThemeId::CatppuccinMocha,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_dark_2
                                        .update_config(|c| c.dark_theme = ThemeId::CatppuccinMocha);
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(theme_preview_card(
                                ThemeId::MinimalLight,
                                "Light",
                                ThemeSwatch::from_theme_id(ThemeId::MinimalLight),
                                cfg.light_theme == ThemeId::MinimalLight,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_light_1
                                        .update_config(|c| c.light_theme = ThemeId::MinimalLight);
                                    cx.notify();
                                }),
                            ))
                            .child(theme_preview_card(
                                ThemeId::CatppuccinLatte,
                                "Latte",
                                ThemeSwatch::from_theme_id(ThemeId::CatppuccinLatte),
                                cfg.light_theme == ThemeId::CatppuccinLatte,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_light_2.update_config(|c| {
                                        c.light_theme = ThemeId::CatppuccinLatte
                                    });
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(section_header(
                &t!("settings.appearance.ui_scale"),
                Some(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .child(format!(
                            "{:.0} × {:.0} px",
                            cfg.scaled_dual_width(),
                            cfg.scaled_window_height()
                        ))
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 12.0, 8.0, palette).child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(div().flex().items_center().gap(px(5.0)).children(
                            UI_SCALE_PRESETS.iter().copied().map(|pct| {
                                let active = cfg.normalized_ui_scale_percent() == pct;
                                let rt_scale = Rc::clone(&self.runtime);
                                div()
                                    .id(SharedString::from(format!("ui-scale-preset-{pct}")))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if active {
                                        palette.accent_blue_soft
                                    } else {
                                        palette.bg_elevated
                                    })
                                    .hover(|s| {
                                        s.bg(if active {
                                            palette.accent_blue_soft_hover()
                                        } else {
                                            palette.bg_hover
                                        })
                                    })
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        palette.accent_blue
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if !was_blind_drag_consumed() {
                                            rt_scale.update_config(|c| c.ui_scale_percent = pct);
                                            cx.notify();
                                        }
                                    }))
                                    .child(format!("{pct}%"))
                            }),
                        ))
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("ui-scale-dec")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_elevated)
                                        .hover(|s| s.bg(palette.bg_hover))
                                        .font_family(mono_font_family())
                                        .text_size(px(11.0))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .on_click(cx.listener({
                                            let rt_dec = Rc::clone(&self.runtime);
                                            move |_, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    rt_dec.update_config(|c| {
                                                        c.ui_scale_percent =
                                                            AppConfig::step_ui_scale(
                                                                c.normalized_ui_scale_percent(),
                                                                -(AppConfig::UI_SCALE_STEP as i16),
                                                            );
                                                    });
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                        .child("−"),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_code)
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("{}%", cfg.normalized_ui_scale_percent())),
                                )
                                .child(
                                    div()
                                        .id("ui-scale-inc")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_elevated)
                                        .hover(|s| s.bg(palette.bg_hover))
                                        .font_family(mono_font_family())
                                        .text_size(px(11.0))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .on_click(cx.listener({
                                            let rt_inc = Rc::clone(&self.runtime);
                                            move |_, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    rt_inc.update_config(|c| {
                                                        c.ui_scale_percent =
                                                            AppConfig::step_ui_scale(
                                                                c.normalized_ui_scale_percent(),
                                                                AppConfig::UI_SCALE_STEP as i16,
                                                            );
                                                    });
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                        .child("+"),
                                ),
                        ),
                ),
            )
            .child(section_header(
                &t!("settings.appearance.custom_colors_title"),
                None,
                palette,
            ))
            .child(
                soft_group(11.0, 12.0, 11.0, palette)
                    .child(self.render_custom_color_row(
                        CustomColorRowSpec {
                            key: "surface",
                            title: &t!("settings.appearance.custom_surface"),
                            subtitle: &t!("settings.appearance.custom_surface_sub"),
                            presets: CUSTOM_SURFACE_PRESETS,
                            active_hex: cfg.custom_surface_hex.as_deref(),
                            input: &self.surface_hex_input,
                            is_surface: true,
                        },
                        palette,
                        cx,
                    ))
                    .child(self.render_custom_color_row(
                        CustomColorRowSpec {
                            key: "accent",
                            title: &t!("settings.appearance.custom_accent"),
                            subtitle: &t!("settings.appearance.custom_accent_sub"),
                            presets: CUSTOM_ACCENT_PRESETS,
                            active_hex: cfg.custom_accent_hex.as_deref(),
                            input: &self.accent_hex_input,
                            is_surface: false,
                        },
                        palette,
                        cx,
                    )),
            )
            .child(if let Some(err) = &self.custom_color_error {
                div()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(palette.accent_amber_soft)
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_size(px(10.0))
                    .line_height(px(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_red)
                    .child(err.clone())
            } else {
                div()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(palette.accent_green_soft)
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_size(px(9.5))
                    .line_height(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_green)
                    .child(t!("settings.appearance.custom_wcag_hint").to_string())
            })
            .child(soft_group(10.0, 14.0, 8.0, palette).child(clean_toggle_row(
                "toggle-vibrancy",
                "系统原生毛玻璃",
                "Mica / Vibrancy · 全站 0px 零描边色阶分层",
                cfg.window_vibrancy,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_vib.update_config(|c| c.window_vibrancy = !c.window_vibrancy);
                    cx.notify();
                }),
            )))
            .into_any_element()
    }

    fn render_custom_color_row(
        &self,
        spec: CustomColorRowSpec<'_>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_surface = spec.is_surface;
        let preview_dot_color =
            spec.active_hex
                .and_then(parse_hex_str_hsla)
                .unwrap_or(if is_surface {
                    palette.bg_window
                } else {
                    palette.accent_blue
                });
        let is_default = spec.active_hex.is_none();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(7.0))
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
                            .flex_col()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(14.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(spec.title.to_owned()),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(spec.subtitle.to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w(px(92.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_input)
                                    .px(px(6.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .size(px(10.0))
                                            .flex_shrink_0()
                                            .rounded(px(99.0))
                                            .bg(preview_dot_color),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .font_family(mono_font_family())
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .child(input_shield(
                                                SharedString::from(format!(
                                                    "custom-hex-shield-{}",
                                                    spec.key
                                                )),
                                                Input::new(spec.input)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .focus_bordered(false)
                                                    .text_size(px(10.0))
                                                    .into_any_element(),
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "custom-hex-apply-{}",
                                        spec.key
                                    )))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(palette.accent_blue_soft)
                                    .hover(|s| s.bg(palette.accent_blue_soft_hover()))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_blue)
                                    .on_click(cx.listener(move |this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            if is_surface {
                                                this.apply_surface_hex_input(win, cx);
                                            } else {
                                                this.apply_accent_hex_input(win, cx);
                                            }
                                        }
                                    }))
                                    .child(t!("settings.appearance.custom_apply").to_string()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "custom-hex-reset-{}",
                                        spec.key
                                    )))
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(move |this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.custom_color_error = None;
                                            if is_surface {
                                                this.surface_hex_input
                                                    .update(cx, |s, cx| s.set_value("", win, cx));
                                                this.runtime
                                                    .update_config(|c| c.custom_surface_hex = None);
                                            } else {
                                                this.accent_hex_input
                                                    .update(cx, |s, cx| s.set_value("", win, cx));
                                                this.runtime
                                                    .update_config(|c| c.custom_accent_hex = None);
                                            }
                                            cx.notify();
                                        }
                                    }))
                                    .child(t!("settings.appearance.custom_reset").to_string()),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.5))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "custom-swatch-def-{}",
                                spec.key
                            )))
                            .cursor_pointer()
                            .size(px(22.0))
                            .rounded(px(99.0))
                            .bg(if is_default {
                                palette.accent_blue_soft
                            } else {
                                palette.bg_elevated
                            })
                            .hover(|s| {
                                s.bg(if is_default {
                                    palette.accent_blue_soft_hover()
                                } else {
                                    palette.bg_hover
                                })
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(8.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_default {
                                palette.accent_blue
                            } else {
                                palette.text_secondary
                            })
                            .on_click(cx.listener(move |this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.custom_color_error = None;
                                    if is_surface {
                                        this.surface_hex_input
                                            .update(cx, |s, cx| s.set_value("", win, cx));
                                        this.runtime.update_config(|c| c.custom_surface_hex = None);
                                    } else {
                                        this.accent_hex_input
                                            .update(cx, |s, cx| s.set_value("", win, cx));
                                        this.runtime.update_config(|c| c.custom_accent_hex = None);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(t!("settings.appearance.custom_default_short").to_string()),
                    )
                    .children(spec.presets.iter().copied().map(|hex_str| {
                        let selected = spec
                            .active_hex
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(hex_str));
                        let dot_color = parse_hex_str_hsla(hex_str).unwrap_or(palette.accent_blue);
                        div()
                            .id(SharedString::from(format!(
                                "custom-swatch-{}-{}",
                                spec.key, hex_str
                            )))
                            .cursor_pointer()
                            .size(px(22.0))
                            .rounded(px(99.0))
                            .bg(if selected {
                                palette.accent_blue_soft
                            } else {
                                palette.bg_elevated
                            })
                            .hover(|s| {
                                s.bg(if selected {
                                    palette.accent_blue_soft_hover()
                                } else {
                                    palette.bg_hover
                                })
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(move |this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.custom_color_error = None;
                                    let hex_owned = hex_str.to_owned();
                                    if is_surface {
                                        this.surface_hex_input.update(cx, |s, cx| {
                                            s.set_value(hex_owned.clone(), win, cx)
                                        });
                                        this.runtime.update_config(|c| {
                                            c.custom_surface_hex = Some(hex_owned);
                                        });
                                    } else {
                                        this.accent_hex_input.update(cx, |s, cx| {
                                            s.set_value(hex_owned.clone(), win, cx)
                                        });
                                        this.runtime.update_config(|c| {
                                            c.custom_accent_hex = Some(hex_owned);
                                        });
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(div().size(px(14.0)).rounded(px(99.0)).bg(dot_color))
                    })),
            )
            .into_any_element()
    }

    /// Renders Account Vault and Privacy Protection settings.
    fn render_vault_privacy(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_pol_1 = Rc::clone(&self.runtime);
        let rt_pol_2 = Rc::clone(&self.runtime);
        let rt_pol_3 = Rc::clone(&self.runtime);
        let rt_timeout = Rc::clone(&self.runtime);
        let rt_lock = Rc::clone(&self.runtime);
        let rt_conf = Rc::clone(&self.runtime);
        let rt_rest = Rc::clone(&self.runtime);
        let has_envelope = self.runtime.vault.has_passphrase_envelope();
        let pw_btn_label = if has_envelope {
            t!("settings.vault_privacy.change_pass").to_string()
        } else {
            t!("settings.vault_privacy.set_pass").to_string()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(section_header(
                &t!("settings.vault_privacy.unlock_policy"),
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .id("settings-vault-change-pw-toggle")
                                .cursor_pointer()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_blue)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if !was_blind_drag_consumed() {
                                        this.vault_pass_changing = !this.vault_pass_changing;
                                        this.vault_pass_status = None;
                                        if this.vault_pass_changing {
                                            let fh = if has_envelope {
                                                this.vault_old_pass_input.read(cx).focus_handle(cx)
                                            } else {
                                                this.vault_new_pass_input.read(cx).focus_handle(cx)
                                            };
                                            window.focus(&fh, cx);
                                        }
                                        cx.notify();
                                    }
                                }))
                                .child(pw_btn_label),
                        )
                        .child(
                            div()
                                .id("settings-vault-lock-now")
                                .cursor_pointer()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .hover(|s| s.text_color(palette.text_primary))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    if !was_blind_drag_consumed() {
                                        rt_lock.vault.lock();
                                        rt_lock.notify_ui(crate::state::UiEvent::HistoryUpdated);
                                        cx.notify();
                                    }
                                }))
                                .child(t!("settings.vault_privacy.lock_now").to_string()),
                        )
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(8.0))
                    .child(policy_option_card(
                        "pol-trusted",
                        "信任本机",
                        "免密 · 托管密钥环",
                        cfg.vault_unlock_policy == VaultUnlockPolicy::TrustedDeviceNoPrompt,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            if rt_pol_1
                                .vault
                                .is_unlocked(VaultUnlockPolicy::OncePerSession, 60)
                            {
                                let _ = rt_pol_1.vault.enable_trusted_while_unlocked();
                            }
                            rt_pol_1.update_config(|c| {
                                c.vault_unlock_policy = VaultUnlockPolicy::TrustedDeviceNoPrompt
                            });
                            cx.notify();
                        }),
                    ))
                    .child(policy_option_card(
                        "pol-timeout",
                        &format!("{} 分钟锁定", cfg.vault_timeout_minutes),
                        "按需主密码解锁",
                        cfg.vault_unlock_policy == VaultUnlockPolicy::PromptWithTimeout,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            let _ = rt_pol_2.vault.clear_trusted_cache();
                            rt_pol_2.update_config(|c| {
                                c.vault_unlock_policy = VaultUnlockPolicy::PromptWithTimeout
                            });
                            cx.notify();
                        }),
                    ))
                    .child(policy_option_card(
                        "pol-session",
                        "单次会话",
                        "每次开机仅输一次",
                        cfg.vault_unlock_policy == VaultUnlockPolicy::OncePerSession,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            let _ = rt_pol_3.vault.clear_trusted_cache();
                            rt_pol_3.update_config(|c| {
                                c.vault_unlock_policy = VaultUnlockPolicy::OncePerSession
                            });
                            cx.notify();
                        }),
                    )),
            )
            .when(
                cfg.vault_unlock_policy == VaultUnlockPolicy::PromptWithTimeout,
                |el| {
                    let items = VAULT_TIMEOUT_OPTIONS
                        .iter()
                        .copied()
                        .map(|mins| {
                            let rt = Rc::clone(&rt_timeout);
                            (
                                format!("{mins} 分钟"),
                                cfg.vault_timeout_minutes == mins,
                                Rc::new(cx.listener(move |_, _, _, cx| {
                                    rt.update_config(|c| c.vault_timeout_minutes = mins);
                                    cx.notify();
                                })) as SegmentClickHandler,
                            )
                        })
                        .collect();
                    el.child(clean_segment_bar(palette.bg_code, items, palette))
                },
            )
            .when(self.vault_pass_changing, |el| {
                el.child(
                    soft_group(10.0, 12.0, 7.0, palette)
                        .when(has_envelope, |g| {
                            g.child(
                                div()
                                    .w_full()
                                    .h(px(28.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_surface)
                                    .px(px(9.0))
                                    .flex()
                                    .items_center()
                                    .child(input_shield(
                                        "vault-old-pass-shield",
                                        Input::new(&self.vault_old_pass_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .focus_bordered(false)
                                            .text_size(px(11.0))
                                            .into_any_element(),
                                    )),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(28.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_surface)
                                        .px(px(9.0))
                                        .flex()
                                        .items_center()
                                        .child(input_shield(
                                            "vault-new-pass-shield",
                                            Input::new(&self.vault_new_pass_input)
                                                .appearance(false)
                                                .bordered(false)
                                                .focus_bordered(false)
                                                .text_size(px(11.0))
                                                .into_any_element(),
                                        )),
                                )
                                .child(
                                    div()
                                        .id("vault-save-pass-btn")
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .h(px(28.0))
                                        .px(px(11.0))
                                        .rounded(px(6.0))
                                        .bg(palette.accent_blue)
                                        .flex()
                                        .items_center()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.accent_on_primary)
                                        .on_click(cx.listener(|this, _, win, cx| {
                                            if !was_blind_drag_consumed() {
                                                this.submit_vault_passphrase_change(win, cx);
                                            }
                                        }))
                                        .child(t!("preview.alias_save").to_string()),
                                ),
                        ),
                )
            })
            .when_some(self.vault_pass_status.clone(), |el, (msg, ok)| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(if ok {
                            palette.accent_green
                        } else {
                            palette.accent_red
                        })
                        .child(msg),
                )
            })
            .child(
                soft_group(10.0, 14.0, 10.0, palette)
                    .child(clean_toggle_row(
                        "toggle-ignore-confidential",
                        &t!("settings.vault_privacy.ignore_confidential"),
                        &t!("settings.vault_privacy.ignore_confidential_sub"),
                        cfg.ignore_confidential_clipboard,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_conf.update_config(|c| {
                                c.ignore_confidential_clipboard = !c.ignore_confidential_clipboard
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-restore-after-fill",
                        &t!("settings.vault_privacy.restore_clipboard"),
                        &t!("settings.vault_privacy.restore_clipboard_sub"),
                        cfg.restore_clipboard_after_autofill,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_rest.update_config(|c| {
                                c.restore_clipboard_after_autofill =
                                    !c.restore_clipboard_after_autofill
                            });
                            cx.notify();
                        }),
                    )),
            )
            .child(section_header(
                "忽略应用黑名单",
                Some(
                    div()
                        .id("bl-toggle-add-btn")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if !was_blind_drag_consumed() {
                                this.blacklist_adding = !this.blacklist_adding;
                                if this.blacklist_adding {
                                    this.running_apps = list_running_desktop_apps();
                                    let fh = this.blacklist_input.read(cx).focus_handle(cx);
                                    window.focus(&fh, cx);
                                }
                                cx.notify();
                            }
                        }))
                        .child("+ 选择应用")
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 12.0, 8.0, palette)
                    .when(self.blacklist_adding, |el| {
                        let available_apps: Vec<String> = self
                            .running_apps
                            .iter()
                            .filter(|app| {
                                !cfg.app_blacklist
                                    .iter()
                                    .any(|b| b.eq_ignore_ascii_case(app))
                            })
                            .cloned()
                            .collect();
                        el.child(
                            div()
                                .w_full()
                                .rounded(px(8.0))
                                .bg(palette.bg_surface)
                                .p(px(8.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .h(px(24.0))
                                                .rounded(px(6.0))
                                                .bg(palette.bg_window)
                                                .px(px(8.0))
                                                .flex()
                                                .items_center()
                                                .child(input_shield(
                                                    "bl-input-shield",
                                                    Input::new(&self.blacklist_input)
                                                        .appearance(false)
                                                        .bordered(false)
                                                        .focus_bordered(false)
                                                        .text_size(px(10.0))
                                                        .into_any_element(),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("bl-browse-app-btn")
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .h(px(24.0))
                                                .px(px(8.0))
                                                .rounded(px(6.0))
                                                .bg(palette.bg_window)
                                                .hover(|s| s.bg(palette.bg_hover))
                                                .flex()
                                                .items_center()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.accent_blue)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if !was_blind_drag_consumed() {
                                                        this.open_blacklist_app_picker(cx);
                                                    }
                                                }))
                                                .child(
                                                    t!("settings.vault_privacy.blacklist_browse_app")
                                                        .to_string(),
                                                ),
                                        ),
                                )
                                .when(!available_apps.is_empty(), |el| {
                                    el.child(
                                        div().w_full().flex().flex_wrap().gap(px(5.0)).children(
                                            available_apps.into_iter().take(12).enumerate().map(
                                                |(idx, app)| {
                                                    let rt_add = Rc::clone(&self.runtime);
                                                    let app_add = app.clone();
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "bl-pick-{idx}"
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(7.0))
                                                        .py(px(3.0))
                                                        .rounded(px(6.0))
                                                        .bg(palette.bg_window)
                                                        .hover(|s| s.bg(palette.bg_selected))
                                                        .text_size(px(10.0))
                                                        .text_color(palette.text_primary)
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if was_blind_drag_consumed() {
                                                                    return;
                                                                }
                                                                let name = app_add.clone();
                                                                rt_add.update_config(|c| {
                                                                    if !c
                                                                        .app_blacklist
                                                                        .iter()
                                                                        .any(|x| {
                                                                            x.eq_ignore_ascii_case(
                                                                                &name,
                                                                            )
                                                                        })
                                                                    {
                                                                        c.app_blacklist.push(name);
                                                                    }
                                                                });
                                                                this.blacklist_adding = false;
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(format!("+ {app}"))
                                                },
                                            ),
                                        ),
                                    )
                                }),
                        )
                    })
                    .child(
                        div().w_full().flex().flex_wrap().gap(px(6.0)).children(
                            cfg.app_blacklist.iter().enumerate().map(|(idx, app)| {
                                let app_cmp = app.clone();
                                let rt_rm = Rc::clone(&self.runtime);
                                div()
                                    .id(SharedString::from(format!("bl-chip-{idx}")))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_surface)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(10.5))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_primary)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if !was_blind_drag_consumed() {
                                            rt_rm.update_config(|c| {
                                                c.app_blacklist.retain(|item| item != &app_cmp);
                                            });
                                            cx.notify();
                                        }
                                    }))
                                    .child(format!("{app} ×"))
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// Renders Storage Breakdown and encrypted `.cbx` archive backup settings.
    fn render_storage_backup(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let count = self.cached_total_count;
        let usage = self.cached_storage_usage;
        let total = usage.total_bytes().max(1) as f32;
        let db_ratio = (usage.db_bytes as f32 / total).clamp(0.08, 0.84);
        let blob_ratio = (usage.blobs_bytes as f32 / total).clamp(0.04, 0.84);
        let thumb_ratio = (usage.thumbs_bytes as f32 / total).clamp(0.04, 0.84);
        let sum_ratio = db_ratio + blob_ratio + thumb_ratio;
        let (db_pct, blob_pct, thumb_pct) = (
            db_ratio / sum_ratio,
            blob_ratio / sum_ratio,
            thumb_ratio / sum_ratio,
        );

        let rt_prune = Rc::clone(&self.runtime);
        let rt_days = Rc::clone(&self.runtime);
        let rt_items = Rc::clone(&self.runtime);
        let rt_mb = Rc::clone(&self.runtime);
        let retention = cfg.retention.clone();
        let current_mb = (cfg.retention.max_item_bytes / (1024 * 1024)).max(1);

        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(section_header(
                &t!("settings.storage.total_usage"),
                Some(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .child(format!(
                            "{} · {}",
                            format_bytes(usage.total_bytes()),
                            t!("search.count_items", count = count)
                        ))
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(12.0, 14.0, 9.0, palette)
                    .child({
                        let segments: Vec<(f32, gpui_kit::Hsla)> = [
                            (
                                usage.db_bytes > 0 || usage.total_bytes() == 0,
                                db_pct,
                                palette.accent_blue,
                            ),
                            (usage.blobs_bytes > 0, blob_pct, palette.accent_purple),
                            (usage.thumbs_bytes > 0, thumb_pct, palette.accent_green),
                        ]
                        .into_iter()
                        .filter(|(show, _, _)| *show)
                        .map(|(_, pct, color)| (pct, color))
                        .collect();
                        let seg_count = segments.len();
                        let mut bar = div()
                            .w_full()
                            .h(px(7.0))
                            .rounded(px(999.0))
                            .bg(palette.bg_surface)
                            .overflow_hidden()
                            .flex()
                            .gap(px(2.0));
                        for (idx, (pct, color)) in segments.into_iter().enumerate() {
                            let is_first = idx == 0;
                            let is_last = idx + 1 == seg_count;
                            let mut seg = div()
                                .w(gpui_kit::relative(pct))
                                .min_w(px(8.0))
                                .h_full()
                                .bg(color)
                                .rounded(px(2.0));
                            if is_first && is_last {
                                seg = seg.rounded(px(999.0));
                            } else if is_first {
                                seg = seg.rounded_l(px(999.0));
                            } else if is_last {
                                seg = seg.rounded_r(px(999.0));
                            }
                            bar = bar.child(seg);
                        }
                        bar
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .child(storage_legend_dot(
                                palette.accent_blue,
                                &t!(
                                    "settings.storage.legend_db",
                                    size = format_bytes(usage.db_bytes)
                                ),
                                palette,
                            ))
                            .child(storage_legend_dot(
                                palette.accent_purple,
                                &t!(
                                    "settings.storage.legend_blobs",
                                    size = format_bytes(usage.blobs_bytes)
                                ),
                                palette,
                            ))
                            .child(storage_legend_dot(
                                palette.accent_green,
                                &t!(
                                    "settings.storage.legend_thumbs",
                                    size = format_bytes(usage.thumbs_bytes)
                                ),
                                palette,
                            )),
                    ),
            )
            .child(section_header(
                &t!("settings.storage.retention_title"),
                Some(
                    div()
                        .id("settings-prune-now")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .hover(|s| s.text_color(palette.text_primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !was_blind_drag_consumed() {
                                let removed =
                                    rt_prune.service.prune_retention(&retention).unwrap_or(0);
                                this.storage_status = Some((
                                    t!("settings.storage.pruned_msg", count = removed).to_string(),
                                    false,
                                ));
                                this.refresh_tab_metrics(SettingsTab::StorageBackup);
                                rt_prune.notify_ui(crate::state::UiEvent::HistoryUpdated);
                                cx.notify();
                            }
                        }))
                        .child(t!("settings.storage.prune_now").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(8.0))
                    .child(retention_selector_cell(
                        "ret-days",
                        &t!("settings.storage.keep_days_label"),
                        &if cfg.retention.max_days == 0 {
                            t!("settings.storage.keep_days_never").to_string()
                        } else {
                            t!(
                                "settings.storage.keep_days_val",
                                days = cfg.retention.max_days
                            )
                            .to_string()
                        },
                        cfg.retention.max_days == 0,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_days.update_config(|c| {
                                c.retention.max_days =
                                    next_cycle(KEEP_DAYS_OPTIONS, c.retention.max_days);
                            });
                            cx.notify();
                        }),
                    ))
                    .child(retention_selector_cell(
                        "ret-items",
                        &t!("settings.storage.max_items_label"),
                        &if cfg.retention.max_items == 0 {
                            t!("settings.storage.max_items_unlimited").to_string()
                        } else {
                            t!(
                                "settings.storage.max_items_val",
                                items = format_thousands(cfg.retention.max_items)
                            )
                            .to_string()
                        },
                        cfg.retention.max_items == 0,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_items.update_config(|c| {
                                c.retention.max_items =
                                    next_cycle(MAX_ITEMS_OPTIONS, c.retention.max_items);
                            });
                            cx.notify();
                        }),
                    ))
                    .child(retention_selector_cell(
                        "ret-mb",
                        &t!("settings.storage.max_size_label"),
                        &t!("settings.storage.max_size_val", mb = current_mb),
                        false,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_mb.update_config(|c| {
                                let mb = next_cycle(
                                    MAX_MB_OPTIONS,
                                    (c.retention.max_item_bytes / (1024 * 1024)).max(1),
                                );
                                c.retention.max_item_bytes = mb * 1024 * 1024;
                            });
                            cx.notify();
                        }),
                    )),
            )
            .child({
                let data_dir_str = self.runtime.data_dir().to_string_lossy().into_owned();
                let dir_for_open = data_dir_str.clone();
                let dir_for_copy = data_dir_str.clone();
                let rt_copy = Rc::clone(&self.runtime);
                soft_group(10.0, 12.0, 6.0, palette)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(t!("settings.storage.data_dir_title").to_string()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("settings-copy-data-dir")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(palette.bg_elevated)
                                            .hover(|s| s.bg(palette.bg_hover))
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    let payload = ClipboardPayload::Text {
                                                        plain: dir_for_copy.clone(),
                                                    };
                                                    let _ = PlatformBridge::write_clipboard(
                                                        rt_copy.platform.as_ref(),
                                                        &payload,
                                                    );
                                                    this.storage_status = Some((
                                                        t!("settings.storage.path_copied_msg")
                                                            .to_string(),
                                                        false,
                                                    ));
                                                    cx.notify();
                                                }
                                            }))
                                            .child(
                                                t!("settings.storage.copy_path_btn").to_string(),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("settings-open-data-dir")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(palette.accent_blue_soft)
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.accent_blue)
                                            .on_click(move |_, _, _| {
                                                if !was_blind_drag_consumed() {
                                                    let _ = reveal_file_in_os(&dir_for_open);
                                                }
                                            })
                                            .child(t!("settings.storage.open_dir_btn").to_string()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(palette.bg_code)
                            .font_family(mono_font_family())
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(data_dir_str),
                    )
            })
            .child(section_header(
                ".cbx 离线加密归档",
                Some(
                    div()
                        .id("cbx-pass-toggle")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if self.cbx_pass_expanded {
                            palette.accent_blue
                        } else {
                            palette.text_secondary
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if !was_blind_drag_consumed() {
                                this.cbx_pass_expanded = !this.cbx_pass_expanded;
                                if this.cbx_pass_expanded {
                                    let fh = this.cbx_pass_input.read(cx).focus_handle(cx);
                                    window.focus(&fh, cx);
                                }
                                cx.notify();
                            }
                        }))
                        .child(t!("settings.storage.cbx_pass_btn").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .when(self.cbx_pass_expanded, |el| {
                el.child(
                    div()
                        .w_full()
                        .h(px(28.0))
                        .rounded(px(8.0))
                        .bg(palette.bg_window)
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .child(input_shield(
                            "cbx-pass-shield",
                            Input::new(&self.cbx_pass_input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .text_size(px(10.5))
                                .into_any_element(),
                        )),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("settings-cbx-export")
                            .cursor_pointer()
                            .flex_1()
                            .h(px(32.0))
                            .rounded(px(8.0))
                            .bg(palette.accent_blue)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent_on_primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !was_blind_drag_consumed() {
                                    this.open_cbx_export_picker(cx);
                                }
                            }))
                            .child(t!("settings.storage.cbx_export").to_string()),
                    )
                    .child(
                        div()
                            .id("settings-cbx-import")
                            .cursor_pointer()
                            .flex_1()
                            .h(px(32.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_elevated)
                            .hover(|s| s.bg(palette.bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !was_blind_drag_consumed() {
                                    this.open_cbx_import_picker(cx);
                                }
                            }))
                            .child(t!("settings.storage.cbx_import").to_string()),
                    ),
            )
            .child({
                let detected_ditto = self.cached_ditto_path.clone();
                let is_importing = self.ditto_importing;
                soft_group(10.0, 12.0, 8.0, palette)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(15.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(t!("settings.storage.ditto_title").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(14.0))
                                    .text_color(palette.text_muted)
                                    .child(t!("settings.storage.ditto_sub").to_string()),
                            ),
                    )
                    .when_some(detected_ditto.as_ref(), |el, path| {
                        el.child(
                            div()
                                .w_full()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(palette.accent_green_soft)
                                .text_size(px(9.5))
                                .line_height(px(13.0))
                                .text_color(palette.accent_green)
                                .truncate()
                                .child(
                                    t!(
                                        "settings.storage.ditto_detected_hint",
                                        path = path.to_string_lossy()
                                    )
                                    .to_string(),
                                ),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when_some(detected_ditto, |row, path| {
                                row.child(
                                    div()
                                        .id("settings-ditto-quick-import")
                                        .when(!is_importing, |el| el.cursor_pointer())
                                        .flex_1()
                                        .h(px(30.0))
                                        .rounded(px(7.0))
                                        .bg(if is_importing {
                                            palette.bg_selected
                                        } else {
                                            palette.accent_blue
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(10.5))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if is_importing {
                                            palette.accent_blue
                                        } else {
                                            palette.accent_on_primary
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !is_importing && !was_blind_drag_consumed() {
                                                this.run_ditto_import(path.clone(), cx);
                                            }
                                        }))
                                        .child(
                                            t!("settings.storage.ditto_quick_import_btn")
                                                .to_string(),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("settings-ditto-choose-import")
                                    .when(!is_importing, |el| el.cursor_pointer())
                                    .flex_1()
                                    .h(px(30.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| {
                                        if is_importing {
                                            s
                                        } else {
                                            s.bg(palette.bg_hover)
                                        }
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !is_importing && !was_blind_drag_consumed() {
                                            this.open_ditto_import_picker(cx);
                                        }
                                    }))
                                    .child(t!("settings.storage.ditto_choose_btn").to_string()),
                            ),
                    )
            })
            .when_some(self.storage_status.clone(), |el, (msg, is_err)| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(if is_err {
                            palette.accent_red
                        } else {
                            palette.accent_green
                        })
                        .truncate()
                        .child(msg),
                )
            })
            .into_any_element()
    }

    /// Renders OCR Engine and offline plugin management settings.
    fn render_ocr_plugins(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_ocr = Rc::clone(&self.runtime);
        let rt_native = Rc::clone(&self.runtime);
        let rt_dl = Rc::clone(&self.runtime);
        let plugins = self.cached_ocr_plugins.clone();
        let dl_status = self.runtime.ocr_download_status();
        let native_badge_name = self.runtime.native_ocr_short_name();
        let using_native = cfg.active_ocr_plugin.is_none();

        let mut engine_group = soft_group(12.0, 14.0, 12.0, palette).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(16.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(t!("settings.ocr.auto_native").to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(14.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(t!("settings.ocr.auto_native_sub").to_string()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_green)
                                .child(format!("{native_badge_name} · 就绪")),
                        )
                        .when(!using_native, |el| {
                            el.child(
                                div()
                                    .id("ocr-use-native-btn")
                                    .cursor_pointer()
                                    .text_size(px(10.0))
                                    .text_color(palette.accent_blue)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if !was_blind_drag_consumed() {
                                            rt_native.update_config(|c| {
                                                c.active_ocr_plugin = None;
                                            });
                                            cx.notify();
                                        }
                                    }))
                                    .child(t!("settings.ocr.use_native").to_string()),
                            )
                        })
                        .child(toggle_switch(
                            "toggle-auto-ocr",
                            cfg.auto_ocr_native,
                            palette,
                            cx.listener(move |_, _, _, cx| {
                                rt_ocr.update_config(|c| c.auto_ocr_native = !c.auto_ocr_native);
                                cx.notify();
                            }),
                        )),
                ),
        );

        if plugins.is_empty() {
            let (btn_bg, btn_fg, btn_label, is_busy) = match &dl_status {
                OcrDownloadStatus::Idle => (
                    palette.accent_blue,
                    palette.accent_on_primary,
                    t!("settings.ocr.download_load_btn").to_string(),
                    false,
                ),
                OcrDownloadStatus::Downloading {
                    stage,
                    downloaded_bytes,
                    total_bytes,
                } => {
                    let label = if stage == "connecting" {
                        t!("settings.ocr.connecting_btn").to_string()
                    } else if stage == "verifying" || stage == "extracting" {
                        t!("settings.ocr.verifying_btn").to_string()
                    } else if let Some(total) = total_bytes.filter(|&v| v > 0) {
                        let pct = ((*downloaded_bytes as f64 / total as f64) * 100.0)
                            .clamp(0.0, 100.0) as u32;
                        t!("settings.ocr.downloading_btn", pct = pct).to_string()
                    } else {
                        t!("settings.ocr.connecting_btn").to_string()
                    };
                    (palette.bg_selected, palette.accent_blue, label, true)
                }
                OcrDownloadStatus::Error(_) => (
                    palette.accent_blue,
                    palette.accent_on_primary,
                    t!("settings.ocr.retry_download_btn").to_string(),
                    false,
                ),
            };

            engine_group = engine_group.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .line_height(px(16.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(t!("settings.ocr.rapid_title").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(14.0))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(format!(
                                        "{} · {}",
                                        t!("settings.ocr.rapid_meta"),
                                        t!("settings.ocr.rapid_sub")
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("ocr-download-primary-btn")
                            .when(!is_busy, |el| el.cursor_pointer())
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(btn_bg)
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(btn_fg)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !is_busy && !was_blind_drag_consumed() {
                                    this.ocr_status = None;
                                    rt_dl.download_rapidocr_async();
                                    cx.notify();
                                }
                            }))
                            .child(btn_label),
                    ),
            );

            if let OcrDownloadStatus::Downloading {
                downloaded_bytes,
                total_bytes,
                ..
            } = &dl_status
            {
                let ratio = total_bytes
                    .filter(|&v| v > 0)
                    .map(|total| (*downloaded_bytes as f32 / total as f32).clamp(0.06, 1.0))
                    .unwrap_or(0.18);
                engine_group = engine_group.child(
                    div()
                        .w_full()
                        .h(px(5.0))
                        .rounded(px(999.0))
                        .bg(palette.bg_surface)
                        .overflow_hidden()
                        .child(
                            div()
                                .w(gpui_kit::relative(ratio))
                                .min_w(px(6.0))
                                .h_full()
                                .rounded(px(999.0))
                                .bg(palette.accent_blue),
                        ),
                );
            } else if let OcrDownloadStatus::Error(err_msg) = &dl_status {
                engine_group = engine_group.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(palette.accent_red)
                        .truncate()
                        .child(err_msg.clone()),
                );
            } else if let Some(msg) = &self.ocr_status {
                engine_group = engine_group.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(msg.clone()),
                );
            }
        } else {
            for (idx, p) in plugins.into_iter().enumerate() {
                let id_activate = p.manifest.id.clone();
                let id_remove = p.manifest.id.clone();
                let active = cfg.active_ocr_plugin.as_deref() == Some(p.manifest.id.as_str());
                let rt_act = Rc::clone(&self.runtime);
                let rt_rem = Rc::clone(&self.runtime);
                engine_group = engine_group.child(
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
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .line_height(px(16.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(format!(
                                            "{} v{}",
                                            p.manifest.name, p.manifest.version
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .line_height(px(13.0))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(if p.manifest.description.is_empty() {
                                            t!("settings.ocr.rapid_sub").to_string()
                                        } else {
                                            p.manifest.description.clone()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ocr-use-{idx}")))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(if active {
                                            palette.accent_green_soft
                                        } else {
                                            palette.bg_selected
                                        })
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if active {
                                            palette.accent_green
                                        } else {
                                            palette.accent_blue
                                        })
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            if !was_blind_drag_consumed() {
                                                rt_act.update_config(|c| {
                                                    c.active_ocr_plugin = Some(id_activate.clone());
                                                });
                                                cx.notify();
                                            }
                                        }))
                                        .child(if active {
                                            t!("settings.ocr.enabled_badge").to_string()
                                        } else {
                                            t!("settings.ocr.activate_btn").to_string()
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ocr-del-{idx}")))
                                        .cursor_pointer()
                                        .text_size(px(10.0))
                                        .text_color(palette.accent_red)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !was_blind_drag_consumed() {
                                                rt_rem.clear_ocr_download_error();
                                                if let Err(err) =
                                                    rt_rem.uninstall_ocr_plugin(&id_remove)
                                                {
                                                    this.ocr_status = Some(err.to_string());
                                                }
                                                this.cached_ocr_plugins = rt_rem.list_ocr_plugins();
                                                cx.notify();
                                            }
                                        }))
                                        .child(t!("settings.ocr.uninstall_btn").to_string()),
                                ),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(section_header("识别引擎", None, palette))
            .child(engine_group)
            .child(section_header("本地离线包", None, palette))
            .child(
                soft_group(12.0, 14.0, 10.0, palette).child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .line_height(px(16.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(t!("settings.ocr.import_card_title").to_string()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .line_height(px(14.0))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(t!("settings.ocr.import_card_sub").to_string()),
                                ),
                        )
                        .child(
                            div()
                                .id("ocr-import-zip-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(palette.bg_elevated)
                                .hover(|s| s.bg(palette.bg_hover))
                                .text_size(px(11.0))
                                .line_height(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !was_blind_drag_consumed() {
                                        this.open_ocr_zip_picker(cx);
                                    }
                                }))
                                .child(t!("settings.ocr.import_btn").to_string()),
                        ),
                ),
            )
            .child(
                div()
                    .pt(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .size(px(6.0))
                            .rounded(px(999.0))
                            .bg(palette.accent_green),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.text_muted)
                            .child("全程纯离线本地识别，零云端上传"),
                    ),
            )
            .into_any_element()
    }

    /// Renders About Open Source information (offline-only, no update prompts).
    fn render_about_updates(&self, palette: &ThemePalette) -> AnyElement {
        let diag = &self.cached_session_diag;

        let env_warning = match diag.kind {
            DesktopSessionKind::LinuxWayland => Some(t!("settings.about.wayland_hint").to_string()),
            DesktopSessionKind::MacOs if !diag.accessibility_granted => {
                Some(t!("settings.about.macos_ax_warn").to_string())
            }
            _ => None,
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            // Hero brand row
            .child(
                div()
                    .w_full()
                    .rounded(px(11.0))
                    .bg(palette.bg_window)
                    .px(px(14.0))
                    .py(px(12.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(11.0))
                            .min_w_0()
                            .flex_1()
                            .child(brand_app_icon(36.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(14.0))
                                                    .line_height(px(18.0))
                                                    .font_weight(ui_weight_bold())
                                                    .text_color(palette.text_primary)
                                                    .child("ClipboardX"),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono_font_family())
                                                    .text_size(px(10.5))
                                                    .line_height(px(14.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.accent_blue)
                                                    .child(format!(
                                                        "v{}",
                                                        env!("CARGO_PKG_VERSION")
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .line_height(px(14.0))
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(t!("settings.about.tagline").to_string()),
                                    ),
                            ),
                    ),
            )
            // Optional platform session notice
            .when_some(env_warning, |el, msg| {
                el.child(
                    div()
                        .w_full()
                        .rounded(px(9.0))
                        .bg(palette.accent_green_soft)
                        .px(px(12.0))
                        .py(px(9.0))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .size(px(6.0))
                                .flex_shrink_0()
                                .rounded(px(999.0))
                                .bg(palette.accent_green),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.0))
                                .line_height(px(15.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_green)
                                .child(msg),
                        ),
                )
            })
            // Open source footer
            .child(section_header(
                &format!(
                    "{} · {}",
                    t!("settings.about.oss_title"),
                    diag.display_label
                ),
                Some(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_purple)
                        .child("MIT / Apache-2.0")
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(8.0))
                    .child(external_link_btn(
                        "oss-repo-btn",
                        &t!("settings.about.repo_btn"),
                        REPO_URL,
                        palette,
                    ))
                    .child(external_link_btn(
                        "oss-issue-btn",
                        &t!("settings.about.issue_btn"),
                        ISSUES_URL,
                        palette,
                    ))
                    .child(external_link_btn(
                        "oss-notice-btn",
                        &t!("settings.about.notice_btn"),
                        NOTICES_URL,
                        palette,
                    )),
            )
            .into_any_element()
    }
}

fn section_header(label: &str, right: Option<AnyElement>, palette: &ThemePalette) -> AnyElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .when_some(right, |el, node| el.child(node))
        .into_any_element()
}

fn soft_group(pad_y: f32, pad_x: f32, gap: f32, palette: &ThemePalette) -> gpui_kit::Div {
    div()
        .w_full()
        .rounded(px(LayoutSpec::SETTINGS_CARD_RADIUS))
        .bg(palette.bg_code)
        .px(px(pad_x))
        .py(px(pad_y))
        .flex()
        .flex_col()
        .gap(px(gap))
}

fn lang_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .h(px(22.0))
        .rounded(px(6.0))
        .bg(if active {
            palette.bg_selected
        } else {
            gpui_kit::transparent_black()
        })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active {
            palette.accent_blue
        } else {
            palette.text_muted
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(label)
        .into_any_element()
}

fn interactive_hotkey_row(
    id: &'static str,
    label: &str,
    combo: &str,
    recording: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let pill_text = if recording {
        t!("settings.general.hotkey_press_prompt").to_string()
    } else {
        combo.replace('+', " + ")
    };
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(palette.text_primary)
                .child(label.to_owned()),
        )
        .child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(if recording {
                    palette.accent_blue_soft
                } else {
                    palette.bg_elevated
                })
                .hover(|s| if recording { s } else { s.bg(palette.bg_hover) })
                .font_family(mono_font_family())
                .text_size(px(10.0))
                .line_height(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if recording {
                    palette.accent_blue
                } else {
                    palette.text_primary
                })
                .child(pill_text),
        )
        .into_any_element()
}

fn clean_segment_bar(
    track_bg: gpui_kit::Hsla,
    items: Vec<(String, bool, SegmentClickHandler)>,
    palette: &ThemePalette,
) -> AnyElement {
    div()
        .w_full()
        .rounded(px(8.0))
        .bg(track_bg)
        .p(px(3.0))
        .flex()
        .items_center()
        .gap(px(3.0))
        .children(
            items
                .into_iter()
                .enumerate()
                .map(|(idx, (label, active, cb))| {
                    div()
                        .id(SharedString::from(format!("clean-seg-{idx}-{label}")))
                        .cursor_pointer()
                        .flex_1()
                        .py(px(5.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(if active {
                            palette.bg_selected
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            s.bg(if active {
                                palette.bg_selected_hover()
                            } else {
                                palette.bg_hover
                            })
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            palette.accent_blue
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |ev, win, cx| {
                            if !was_blind_drag_consumed() {
                                cb(ev, win, cx);
                            }
                        })
                        .child(label)
                }),
        )
        .into_any_element()
}

fn toggle_switch(
    id: &'static str,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w(px(32.0))
        .h(px(18.0))
        .flex_shrink_0()
        .rounded(px(999.0))
        .bg(if enabled {
            palette.accent_blue
        } else {
            palette.bg_elevated
        })
        .p(px(2.0))
        .flex()
        .items_center()
        .justify_end()
        .when(!enabled, |el| el.justify_start())
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(
            div()
                .size(px(14.0))
                .rounded(px(999.0))
                .bg(gpui_kit::rgb(0xFFFFFF)),
        )
        .into_any_element()
}

fn clean_toggle_row(
    id: &'static str,
    label: &str,
    sublabel: &str,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(14.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(sublabel.to_owned()),
                ),
        )
        .child(
            div()
                .w(px(32.0))
                .h(px(18.0))
                .flex_shrink_0()
                .rounded(px(999.0))
                .bg(if enabled {
                    palette.accent_blue
                } else {
                    palette.bg_elevated
                })
                .p(px(2.0))
                .flex()
                .items_center()
                .justify_end()
                .when(!enabled, |el| el.justify_start())
                .child(
                    div()
                        .size(px(14.0))
                        .rounded(px(999.0))
                        .bg(gpui_kit::rgb(0xFFFFFF)),
                ),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
struct ThemeSwatch {
    bg: RgbHex,
    pane: RgbHex,
    accent: RgbHex,
}

impl ThemeSwatch {
    const fn from_theme_id(id: ThemeId) -> Self {
        let tokens = id.tokens();
        Self {
            bg: tokens.bg_window,
            pane: tokens.bg_surface,
            accent: tokens.accent_blue,
        }
    }
}

fn theme_preview_card(
    id: ThemeId,
    tag: &'static str,
    swatch: ThemeSwatch,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "theme-card-{}",
            id.display_name()
        )))
        .cursor_pointer()
        .flex_1()
        .rounded(px(LayoutSpec::SETTINGS_CARD_RADIUS))
        .bg(if active {
            palette.bg_selected
        } else {
            palette.bg_code
        })
        .hover(|s| {
            s.bg(if active {
                palette.bg_selected_hover()
            } else {
                palette.bg_hover
            })
        })
        .px(px(12.0))
        .py(px(10.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .w_full()
                .h(px(24.0))
                .rounded(px(6.0))
                .bg(hex_to_hsla(swatch.bg, 1.0))
                .px(px(6.0))
                .py(px(5.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .flex_1()
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(hex_to_hsla(swatch.pane, 1.0)),
                )
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(hex_to_hsla(swatch.accent, 1.0)),
                ),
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
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .font_weight(if active {
                            ui_weight_bold()
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            palette.accent_blue
                        } else {
                            palette.text_primary
                        })
                        .child(id.display_name()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(if active {
                            palette.accent_blue
                        } else {
                            palette.text_muted
                        })
                        .child(tag),
                ),
        )
        .into_any_element()
}

fn policy_option_card(
    id: &'static str,
    title: &str,
    subtitle: &str,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .rounded(px(9.0))
        .bg(if active {
            palette.bg_selected
        } else {
            palette.bg_window
        })
        .hover(|s| {
            s.bg(if active {
                palette.bg_selected_hover()
            } else {
                palette.bg_hover
            })
        })
        .px(px(10.0))
        .py(px(9.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(11.0))
                .line_height(px(14.0))
                .font_weight(if active {
                    ui_weight_bold()
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active {
                    palette.accent_blue
                } else {
                    palette.text_primary
                })
                .truncate()
                .child(title.to_owned()),
        )
        .child(
            div()
                .text_size(px(9.5))
                .line_height(px(13.0))
                .text_color(palette.text_muted)
                .truncate()
                .child(subtitle.to_owned()),
        )
        .into_any_element()
}

fn storage_legend_dot(color: gpui_kit::Hsla, label: &str, palette: &ThemePalette) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .child(div().size(px(6.0)).rounded(px(999.0)).bg(color))
        .child(
            div()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .into_any_element()
}

fn retention_selector_cell(
    id: &'static str,
    label: &str,
    value: &str,
    highlight_green: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .rounded(px(9.0))
        .bg(palette.bg_window)
        .hover(|s| s.bg(palette.bg_hover))
        .px(px(12.0))
        .py(px(9.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .line_height(px(17.0))
                .font_weight(ui_weight_bold())
                .text_color(if highlight_green {
                    palette.accent_green
                } else {
                    palette.text_primary
                })
                .child(value.to_owned()),
        )
        .into_any_element()
}

fn external_link_btn(
    id: &'static str,
    label: &str,
    url: &'static str,
    palette: &ThemePalette,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .h(px(28.0))
        .rounded(px(8.0))
        .bg(palette.bg_window)
        .hover(|s| s.bg(palette.bg_hover))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_secondary)
        .on_click(move |_, _, _| {
            if !was_blind_drag_consumed() {
                let _ = open_external_url(url);
            }
        })
        .child(div().min_w_0().truncate().child(label.to_owned()))
        .child(app_icon(AppIcon::External, 10.0, palette.text_muted))
        .into_any_element()
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn next_cycle<T: Copy + PartialEq>(options: &[T], current: T) -> T {
    let idx = options
        .iter()
        .position(|&v| v == current)
        .map(|i| (i + 1) % options.len())
        .unwrap_or(0);
    options[idx]
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedHotkeyOutcome {
    IgnoreModifierOnly,
    MissingModifier,
    Unsupported(String),
    Valid(String),
}

fn format_recorded_hotkey(ks: &gpui_kit::Keystroke) -> RecordedHotkeyOutcome {
    let raw_key = ks.key.trim();
    let lower = raw_key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "control"
            | "ctrl"
            | "alt"
            | "option"
            | "shift"
            | "platform"
            | "cmd"
            | "super"
            | "win"
            | "capslock"
    ) {
        return RecordedHotkeyOutcome::IgnoreModifierOnly;
    }

    let is_fn_key = lower.starts_with('f')
        && lower[1..]
            .parse::<u8>()
            .is_ok_and(|n| (1..=12).contains(&n));
    let has_primary_mod = ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform;
    if !has_primary_mod && !is_fn_key {
        return RecordedHotkeyOutcome::MissingModifier;
    }

    let canonical_key = match lower.as_str() {
        "a" | "b" | "c" | "d" | "e" | "f" | "g" | "h" | "i" | "j" | "k" | "l" | "m" | "n" | "o"
        | "p" | "q" | "r" | "s" | "t" | "u" | "v" | "w" | "x" | "y" | "z" | "0" | "1" | "2"
        | "3" | "4" | "5" | "6" | "7" | "8" | "9" => raw_key.to_ascii_uppercase(),
        _ if is_fn_key => raw_key.to_ascii_uppercase(),
        "space" | " " => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "enter" | "return" => "Enter".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "insert" => "Insert".to_owned(),
        "delete" => "Delete".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        "up" => "Up".to_owned(),
        "down" => "Down".to_owned(),
        "left" => "Left".to_owned(),
        "right" => "Right".to_owned(),
        "\\" | "backslash" => "\\".to_owned(),
        "`" | "backquote" => "`".to_owned(),
        "-" | "minus" => "-".to_owned(),
        "=" | "equal" => "=".to_owned(),
        "[" => "[".to_owned(),
        "]" => "]".to_owned(),
        ";" => ";".to_owned(),
        "'" => "'".to_owned(),
        "," => ",".to_owned(),
        "." => ".".to_owned(),
        "/" => "/".to_owned(),
        _ => return RecordedHotkeyOutcome::Unsupported(raw_key.to_owned()),
    };

    let mut parts = Vec::with_capacity(5);
    if ks.modifiers.control {
        parts.push("Ctrl".to_owned());
    }
    if ks.modifiers.alt {
        parts.push("Alt".to_owned());
    }
    if ks.modifiers.shift {
        parts.push("Shift".to_owned());
    }
    if ks.modifiers.platform {
        parts.push(if cfg!(target_os = "macos") {
            "Cmd".to_owned()
        } else {
            "Win".to_owned()
        });
    }
    parts.push(canonical_key);

    let spec = parts.join("+");
    if clipboardx_platform::parse_hotkey(&spec).is_ok() {
        RecordedHotkeyOutcome::Valid(spec)
    } else {
        RecordedHotkeyOutcome::Unsupported(raw_key.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_recorder_rejects_bare_letters_and_normalizes_valid_combos() {
        let bare = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers::default(),
            key: "v".to_owned(),
            key_char: Some("v".to_owned()),
        };
        assert_eq!(
            format_recorded_hotkey(&bare),
            RecordedHotkeyOutcome::MissingModifier
        );

        let mod_only = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                ..Default::default()
            },
            key: "control".to_owned(),
            key_char: None,
        };
        assert_eq!(
            format_recorded_hotkey(&mod_only),
            RecordedHotkeyOutcome::IgnoreModifierOnly
        );

        let combo = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                shift: true,
                ..Default::default()
            },
            key: "\\".to_owned(),
            key_char: None,
        };
        assert_eq!(
            format_recorded_hotkey(&combo),
            RecordedHotkeyOutcome::Valid("Ctrl+Shift+\\".to_owned())
        );

        let fn_key = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers::default(),
            key: "f9".to_owned(),
            key_char: None,
        };
        assert_eq!(
            format_recorded_hotkey(&fn_key),
            RecordedHotkeyOutcome::Valid("F9".to_owned())
        );
    }
}
