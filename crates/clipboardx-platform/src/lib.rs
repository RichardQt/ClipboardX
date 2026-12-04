//! Cross-platform desktop OS bridge for ClipboardX.
//!
//! All `unsafe` OS FFI calls are strictly isolated inside `mod ffi` with explicit
//! `// SAFETY:` invariants. All other modules forbid `unsafe_code`.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod autofill;
pub mod bridge;
pub mod clipboard;
pub mod diagnostics;
pub mod ffi;
pub mod hotkey;
pub mod privacy;
pub mod startup;
pub mod tray;

pub use autofill::{AutofillAction, execute_account_autofill};
pub use bridge::DesktopPlatformBridge;
pub use clipboard::start_clipboard_watcher;
pub use diagnostics::{DesktopSessionDiagnostics, DesktopSessionKind, collect_session_diagnostics};
pub use ffi::{
    HoverPopupPlacement, SingleInstanceGuard, WindowResizeEdge, apply_own_window_visual_bounds,
    apply_pin_sticker_outer_bounds, begin_native_window_drag, begin_native_window_resize,
    begin_pin_sticker_drag, bind_newly_created_hover_preview_hwnd,
    bind_newly_created_own_window_hwnd, bind_newly_created_tray_popup_hwnd,
    bring_own_window_to_front, configure_custom_shadow_window, configure_transient_popup_window,
    cursor_monitor_work_area, cursor_screen_pos, cursor_screen_y, hide_hover_preview_popup,
    hide_own_window_keep_state, is_any_mouse_button_down, is_any_own_window_foreground,
    is_cursor_over_hover_preview, is_cursor_over_own_window,
    is_cursor_over_tray_popup, is_hotkey_any_key_held, is_hotkey_main_key_held,
    is_left_mouse_button_down, is_own_process_foreground, is_tray_popup_foreground,
    list_running_desktop_apps, local_utc_offset_seconds, monitor_work_area_for_point,
    move_own_window_visual_to, own_window_monitor_work_area, own_window_visual_origin,
    own_window_visual_rect, position_hover_preview_popup, predict_clamped_visual_origin,
    primary_monitor_work_area, register_newly_created_pin_sticker_hwnd, remember_own_window_hwnd,
    reset_hover_preview_popup_hwnd, reset_own_window_hwnd, reset_transient_popup_hwnd,
    resize_own_window_clamped, set_hover_preview_resize_dragging, set_own_window_topmost,
    show_hover_preview_popup, show_pin_sticker_window, snap_capsule_after_drag,
    snapshot_own_process_hwnds,
    trim_process_working_set, try_acquire_single_instance, unregister_pin_sticker_hwnd,
    update_hover_preview_card_height,
};
pub use hotkey::{
    CapturedHotkeyEvent, HotkeyCaptureGuard, HotkeyService, HotkeyTriggerStateMachine,
    is_reserved_system_hotkey, parse_hotkey, start_hotkey_capture,
};
pub use privacy::{CaptureGate, SelfWriteSuppressor};
pub use startup::sync_launch_at_startup;
pub use tray::{TrayAction, TrayService};

/// Safely opens an `http://` or `https://` URL in the user's default OS web browser.
pub fn open_external_url(url: &str) -> Result<(), clipboardx_model::PlatformError> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(clipboardx_model::PlatformError::Unsupported(
            "only http and https URLs can be opened externally".to_owned(),
        ));
    }

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", trimmed]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(trimmed);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(trimmed);
        c
    };

    cmd.spawn().map_err(|err| {
        clipboardx_model::PlatformError::Unsupported(format!("open browser failed: {err}"))
    })?;
    Ok(())
}

/// Reveals a local file or directory inside the operating system's native file manager.
pub fn reveal_file_in_os(raw_path: &str) -> Result<(), clipboardx_model::PlatformError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(clipboardx_model::PlatformError::Unsupported(
            "empty file path".to_owned(),
        ));
    }
    let target = std::path::Path::new(trimmed);
    if !target.exists() {
        if let Some(parent) = target.parent().filter(|p| p.exists()) {
            return open_directory_in_os(parent);
        }
        return Err(clipboardx_model::PlatformError::Unsupported(
            "target file or directory does not exist".to_owned(),
        ));
    }

    if target.is_dir() {
        return open_directory_in_os(target);
    }

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer.exe");
        let normalized = trimmed.replace('/', "\\");
        c.arg(format!("/select,{normalized}"));
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.args(["-R", trimmed]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let dir = target.parent().unwrap_or(target);
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    };

    cmd.spawn().map_err(|err| {
        clipboardx_model::PlatformError::Unsupported(format!("reveal file failed: {err}"))
    })?;
    Ok(())
}

fn open_directory_in_os(dir: &std::path::Path) -> Result<(), clipboardx_model::PlatformError> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer.exe");
        c.arg(dir);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(dir);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    };

    cmd.spawn().map_err(|err| {
        clipboardx_model::PlatformError::Unsupported(format!("open directory failed: {err}"))
    })?;
    Ok(())
}
