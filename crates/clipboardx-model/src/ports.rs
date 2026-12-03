use zeroize::Zeroizing;

use crate::{
    CapturedClipboardEvent, ClipboardPayload, OcrError, PlatformError, StorageError, UpdaterError,
};

/// Opaque handle representing the previously focused OS window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundWindowToken(pub isize);

/// Global hotkey events dispatched from OS listeners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEventKind {
    TogglePanelPressed,
    ToggleCompactPressed,
    TogglePausePressed,
}

/// Multi-platform OS bridge port (Windows / macOS / Linux X11 & Wayland).
pub trait PlatformBridge: Send + Sync {
    /// Captures a full multi-format clipboard snapshot (text, rich text, image, or files)
    /// prior to temporary autofill injection so any prior content is restored intact.
    fn read_clipboard_snapshot(&self) -> Result<Option<ClipboardPayload>, PlatformError>;

    /// Writes payload to the OS clipboard while suppressing self-capture loops.
    fn write_clipboard(&self, payload: &ClipboardPayload) -> Result<(), PlatformError>;

    /// Clears the OS clipboard.
    fn clear_clipboard(&self) -> Result<(), PlatformError>;

    /// Records the currently focused external window handle.
    fn capture_foreground_window(&self) -> Option<ForegroundWindowToken>;

    /// Restores focus back to the recorded external window.
    fn restore_foreground_window(&self, token: ForegroundWindowToken) -> Result<(), PlatformError>;

    /// Simulates the platform paste shortcut (Ctrl+V / Cmd+V).
    fn simulate_paste(&self) -> Result<(), PlatformError>;

    /// Simulates a single control key tap (Tab / Enter) during account autofill.
    fn simulate_key_tap(&self, key: SimulatedKey) -> Result<(), PlatformError>;

    /// Polls whether the toggle hotkey's modifier key is still held down.
    fn is_hotkey_modifier_held(&self, hotkey_spec: &str) -> bool;

    /// Returns true on restricted Wayland compositors requiring copy-only fallback.
    fn is_restricted_wayland(&self) -> bool;
}

/// Control keys used by the account autofill sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimulatedKey {
    Tab,
    Enter,
}

/// OS secret storage port (supports real OS keyrings and in-memory test doubles).
pub trait SecretStore: Send + Sync {
    fn get_or_create_master_key(&self) -> Result<Zeroizing<Vec<u8>>, StorageError>;
    fn save_vault_trusted_dek(&self, dek: &[u8]) -> Result<(), StorageError>;
    fn load_vault_trusted_dek(&self) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError>;
    fn clear_vault_trusted_dek(&self) -> Result<(), StorageError>;
}

/// Recognized text payload returned by an OCR provider.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrOutput {
    pub full_text: String,
    pub provider_id: String,
}

/// Pluggable OCR backend port (WinRT / macOS Vision / external JSON-RPC sidecar).
pub trait OcrProvider: Send + Sync {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn is_available(&self) -> bool;
    fn recognize_png(
        &self,
        png_bytes: &[u8],
        lang_hint: Option<&str>,
    ) -> Result<OcrOutput, OcrError>;
}

/// Metadata for an available signed release update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub published_at: String,
    pub release_url: String,
    pub notes: String,
    pub download_url: String,
    pub sha256_hex: String,
    pub signature_hex: String,
}

impl UpdateReleaseInfo {
    /// Returns the short `YYYY-MM-DD` date slice when `published_at` is an ISO-8601 timestamp.
    pub fn published_date(&self) -> &str {
        let trimmed = self.published_at.trim();
        if let Some((date_part, _)) = trimmed.split_once('T') {
            date_part
        } else {
            trimmed
        }
    }

    /// Parses human-readable changelog bullet points from `notes`, stripping Markdown list markers
    /// and bold asterisks while skipping headings and `Full Changelog:` trailers.
    pub fn note_items(&self) -> Vec<String> {
        let mut items = Vec::new();
        for raw in self.notes.lines() {
            let line = raw.trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with("**Full Changelog**")
                || line.starts_with("Full Changelog:")
            {
                continue;
            }
            let stripped = line
                .strip_prefix("• ")
                .or_else(|| line.strip_prefix("- "))
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("•"))
                .unwrap_or(line)
                .replace("**", "");
            let cleaned = stripped.trim();
            if !cleaned.is_empty() {
                items.push(cleaned.to_owned());
            }
        }
        items
    }

    /// Returns the first meaningful changelog line for compact single-line banner summaries.
    pub fn headline_note(&self) -> Option<String> {
        self.note_items().into_iter().next()
    }
}

/// Background updater client port.
pub trait UpdateClient: Send + Sync {
    fn check_latest(
        &self,
        channel: crate::UpdateChannel,
    ) -> Result<Option<UpdateReleaseInfo>, UpdaterError>;
}

/// Callback invoked when the clipboard monitor captures a valid non-confidential item.
pub type ClipboardEventHandler = Box<dyn Fn(CapturedClipboardEvent) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_date_and_changelog_bullets() {
        let info = UpdateReleaseInfo {
            version: "0.3.2".to_owned(),
            published_at: "2026-12-03T08:48:00Z".to_owned(),
            release_url: "https://github.com/RichardQt/ClipboardX/releases/tag/v0.3.2".to_owned(),
            notes: "### ✨ 新功能\n• **收藏升级**：全面替换为收藏与星标\n- 第二条说明\n**Full Changelog**: https://example.com".to_owned(),
            download_url: "https://example.com/app.zip".to_owned(),
            sha256_hex: "aa".repeat(32),
            signature_hex: "bb".repeat(64),
        };

        assert_eq!(info.published_date(), "2026-12-03");
        let items = info.note_items();
        assert_eq!(
            items,
            vec![
                "收藏升级：全面替换为收藏与星标".to_owned(),
                "第二条说明".to_owned(),
            ]
        );
        assert_eq!(
            info.headline_note().as_deref(),
            Some("收藏升级：全面替换为收藏与星标")
        );
    }
}
