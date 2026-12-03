use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use clipboardx_core::{
    AppPaths, CbxArchive, CbxExportStats, CbxImportStats, ClipboardService, ConfigStore,
    VaultService,
};
use clipboardx_model::{
    AppConfig, ClipItemId, ClipKind, ClipSummary, ClipboardPayload, ClipboardXError,
    ForegroundWindowToken, HotkeyEventKind, PasteActionMode, PlatformBridge, SecretStore,
    VaultEntry,
};
use clipboardx_ocr::{
    InstalledOcrPlugin, OcrPluginManager, native_provider, resolve_active_provider,
};
use clipboardx_platform::clipboard::ClipboardWatcherHandle;
use clipboardx_platform::hotkey::TriggerOutcome;
use clipboardx_platform::{
    AutofillAction, CaptureGate, DesktopPlatformBridge, DesktopSessionDiagnostics, HotkeyService,
    HotkeyTriggerStateMachine, SelfWriteSuppressor, TrayAction, TrayService,
    collect_session_diagnostics, execute_account_autofill, start_clipboard_watcher,
    sync_launch_at_startup,
};
use clipboardx_storage::{BlobStore, HistoryStore, OsSecretStore, VaultStore, crypto::CryptoKeys};
use clipboardx_updater::cleanup_stale_backup;
use gpui_kit::{Image, ImageFormat};
use rust_i18n::t;

/// Events sent from background listeners or settings window to the GPUI UI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiEvent {
    HistoryUpdated,
    ConfigUpdated,
    UpdateStateChanged,
    ActivateExistingInstance,
}

/// Identifies one of the three configurable global shortcut bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeySlot {
    Toggle,
    Compact,
    Pause,
}

/// Download & SHA-256 verification state machine for the optional RapidOCR ONNX plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OcrDownloadStatus {
    #[default]
    Idle,
    Downloading {
        stage: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Error(String),
}

/// Breakdown of local encrypted storage disk usage in bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct StorageBreakdown {
    pub db_bytes: u64,
    pub blobs_bytes: u64,
    pub thumbs_bytes: u64,
}

impl StorageBreakdown {
    pub fn total_bytes(self) -> u64 {
        self.db_bytes
            .saturating_add(self.blobs_bytes)
            .saturating_add(self.thumbs_bytes)
    }
}

const MAX_SHARED_IMAGE_CACHE: usize = 24;

type SharedImageLruCache = (HashMap<ClipItemId, CachedImageThumb>, VecDeque<ClipItemId>);

/// Cached GPUI image handle plus original pixel dimensions shared across the list thumbnails,
/// right preview pane, capsule quick-paste card, and immersive hover preview popup so GPUI's
/// decoded GPU texture cache hits with zero disk I/O or decode flicker on hover.
#[derive(Clone)]
pub struct CachedImageThumb {
    pub image: Arc<Image>,
    pub orig_w: u32,
    pub orig_h: u32,
}

/// Shared application runtime assembling encrypted storage (`history.db` + `vault.db`),
/// core services, and cross-platform OS bridges.
pub struct AppRuntime {
    data_dir: PathBuf,
    history_db_path: PathBuf,
    vault_db_path: PathBuf,
    blobs_dir: PathBuf,
    thumbs_dir: PathBuf,
    config_store: ConfigStore,
    pub config: Arc<Mutex<AppConfig>>,
    pub service: ClipboardService,
    pub vault: VaultService,
    pub ocr_plugins: OcrPluginManager,
    ocr_tx: Sender<ClipItemId>,
    ocr_in_flight: Arc<Mutex<HashSet<ClipItemId>>>,
    ocr_download_status: Arc<Mutex<OcrDownloadStatus>>,
    pub platform: Arc<DesktopPlatformBridge>,
    capture_gate: CaptureGate,
    pub suppressor: SelfWriteSuppressor,
    pub paused: Arc<AtomicBool>,
    pub hotkey_service: Mutex<Option<HotkeyService>>,
    pub trigger_sm: Mutex<HotkeyTriggerStateMachine>,
    pub tray: Mutex<Option<TrayService>>,
    pub last_foreground: Mutex<Option<ForegroundWindowToken>>,
    image_cache: RefCell<SharedImageLruCache>,
    _watcher: Mutex<Option<ClipboardWatcherHandle>>,
    ui_rx: Mutex<Receiver<UiEvent>>,
    ui_tx: Sender<UiEvent>,
}

impl AppRuntime {
    /// Initializes directories, master keys, encrypted history & vault stores,
    /// OS tray, global hotkeys, and background clipboard capture.
    pub fn bootstrap() -> Result<Rc<Self>, ClipboardXError> {
        let paths = AppPaths::resolve_default()?;
        ensure_runtime_dirs(&paths)?;

        if let Ok(current_exe) = std::env::current_exe() {
            cleanup_stale_backup(&current_exe);
        }

        let config_store = ConfigStore::new(paths.config_path.clone());
        let config = config_store.load_or_default()?;
        rust_i18n::set_locale(config.locale.code());

        let secret_store = Arc::new(OsSecretStore::new());
        let master_key = secret_store.get_or_create_master_key()?;
        let keys = CryptoKeys::derive_from_master(&master_key)?;

        let blobs = BlobStore::new(paths.blobs_dir.clone(), keys.blob_key)?;
        let store = HistoryStore::open(&paths.history_db_path, &keys.db_key_hex, blobs)?;
        let service = ClipboardService::new(store);

        let vault_store = VaultStore::new(paths.vault_db_path.clone());
        let vault = VaultService::new(vault_store, secret_store);
        if let Err(err) = vault.try_unlock_trusted(config.vault_unlock_policy) {
            tracing::warn!(error = %err, "trusted vault unlock skipped");
        }

        let suppressor = SelfWriteSuppressor::new();
        let platform = Arc::new(DesktopPlatformBridge::new(suppressor.clone()));
        let gate = CaptureGate::from_config(&config);
        let paused = Arc::new(AtomicBool::new(false));
        let (ui_tx, ui_rx) = mpsc::channel();
        let shared_config = Arc::new(Mutex::new(config));

        let plugins_dir = paths.plugins_dir.clone();
        let ocr_plugins = OcrPluginManager::new(plugins_dir.clone());
        let ocr_in_flight = Arc::new(Mutex::new(HashSet::new()));
        let (ocr_tx, ocr_rx) = mpsc::channel::<ClipItemId>();
        spawn_background_ocr_worker(
            service.clone(),
            Arc::clone(&shared_config),
            plugins_dir.clone(),
            Arc::clone(&ocr_in_flight),
            ocr_rx,
            ui_tx.clone(),
        );

        let watcher = {
            let service = service.clone();
            let config_arc = Arc::clone(&shared_config);
            let paused_flag = Arc::clone(&paused);
            let tx = ui_tx.clone();
            let ocr_queue = ocr_tx.clone();
            let in_flight = Arc::clone(&ocr_in_flight);
            match start_clipboard_watcher(
                gate.clone(),
                suppressor.clone(),
                Box::new(move |event| {
                    if paused_flag.load(Ordering::Acquire) {
                        return;
                    }
                    let cfg_snap = config_arc
                        .lock()
                        .map(|c| c.clone())
                        .unwrap_or_else(|_| AppConfig::default());
                    let is_image = event.payload.kind() == ClipKind::Image;
                    match service.ingest_event(event, &cfg_snap) {
                        Ok(Some(id)) => {
                            if is_image && cfg_snap.auto_ocr_native {
                                if let Ok(mut set) = in_flight.lock() {
                                    set.insert(id);
                                }
                                let _ = ocr_queue.send(id);
                            }
                            let _ = tx.send(UiEvent::HistoryUpdated);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(error = %err, "clipboard event ingestion failed");
                        }
                    }
                }),
            ) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    tracing::warn!(error = %err, "clipboard watcher initialization failed");
                    None
                }
            }
        };

        let ocr_download_status = Arc::new(Mutex::new(OcrDownloadStatus::Idle));

        spawn_background_maintenance(
            service.clone(),
            Arc::clone(&shared_config),
            paths.data_dir.join("wakeup.signal"),
            ui_tx.clone(),
        );

        let thumbs_dir = paths.data_dir.join("thumbs");
        Ok(Rc::new(Self {
            data_dir: paths.data_dir,
            history_db_path: paths.history_db_path,
            vault_db_path: paths.vault_db_path,
            blobs_dir: paths.blobs_dir,
            thumbs_dir,
            config_store,
            config: shared_config,
            service,
            vault,
            ocr_plugins,
            ocr_tx,
            ocr_in_flight,
            ocr_download_status,
            platform,
            capture_gate: gate,
            suppressor,
            paused,
            hotkey_service: Mutex::new(None),
            trigger_sm: Mutex::new(HotkeyTriggerStateMachine::new()),
            tray: Mutex::new(None),
            last_foreground: Mutex::new(None),
            image_cache: RefCell::new((HashMap::new(), VecDeque::new())),
            _watcher: Mutex::new(watcher),
            ui_rx: Mutex::new(ui_rx),
            ui_tx,
        }))
    }

    /// Initializes the OS tray icon and global hotkeys **after** GPUI has started its native
    /// application loop (`Application::run`).
    ///
    /// On macOS, calling `NSStatusBar::systemStatusBar()` inside `tray-icon` before GPUI runs
    /// instantiates the process-wide `NSApp` singleton as plain `NSApplication` instead of
    /// `GPUIApplication`, causing `gpui-macos` to panic with `platform ivar is missing`.
    pub fn init_desktop_integrations(&self) {
        let cfg = self.snapshot_config();
        let hotkey_service = match HotkeyService::register(
            &cfg.toggle_hotkey,
            &cfg.compact_hotkey,
            &cfg.pause_hotkey,
        ) {
            Ok(svc) => Some(svc),
            Err(err) => {
                tracing::warn!(error = %err, "global hotkey registration partially unavailable");
                None
            }
        };
        if let Ok(mut guard) = self.hotkey_service.lock() {
            *guard = hotkey_service;
        }

        let tray = match TrayService::create(
            &t!("tray.show_hide"),
            &t!("tray.pause_manual"),
            &t!("tray.settings"),
            &t!("tray.quit"),
        ) {
            Ok(svc) => Some(svc),
            Err(err) => {
                tracing::warn!(error = %err, "system tray initialization failed");
                None
            }
        };
        if let Ok(mut guard) = self.tray.lock() {
            *guard = tray;
        }
    }

    pub fn notify_ui(&self, ev: UiEvent) {
        let _ = self.ui_tx.send(ev);
    }

    /// Returns an already warmed image thumbnail from the shared UI-thread LRU cache.
    pub fn cached_image_thumb(&self, id: ClipItemId) -> Option<CachedImageThumb> {
        let mut cache = self.image_cache.borrow_mut();
        let hit = cache.0.get(&id).cloned()?;
        if cache.1.back().copied() != Some(id) {
            cache.1.retain(|&x| x != id);
            cache.1.push_back(id);
        }
        Some(hit)
    }

    fn insert_image_cache(&self, id: ClipItemId, entry: CachedImageThumb) {
        let mut cache = self.image_cache.borrow_mut();
        cache.1.retain(|&x| x != id);
        while cache.0.len() >= MAX_SHARED_IMAGE_CACHE && !cache.0.contains_key(&id) {
            if let Some(evicted) = cache.1.pop_front() {
                cache.0.remove(&evicted);
            } else {
                break;
            }
        }
        cache.0.insert(id, entry);
        cache.1.push_back(id);
    }

    /// Evicts all cached thumbnail handles during idle standby and shrinks backing storage.
    pub fn drain_image_cache(&self) -> Vec<Arc<Image>> {
        let mut cache = self.image_cache.borrow_mut();
        cache.1.clear();
        cache.1.shrink_to_fit();
        let drained = cache.0.drain().map(|(_, entry)| entry.image).collect();
        cache.0.shrink_to_fit();
        drained
    }

    /// Asks both encrypted SQLite stores to release non-essential page cache memory.
    pub fn reclaim_storage_memory(&self) {
        self.service.store().shrink_memory();
        self.vault.shrink_memory();
    }

    /// Loads and caches an image clip's thumbnail/blob handle from a summary row so list icons,
    /// right preview pane, and hover popups reuse the exact same decoded GPUI `Arc<Image>`.
    pub fn warm_image_thumb_from_summary(&self, summary: &ClipSummary) -> Option<CachedImageThumb> {
        if summary.kind != ClipKind::Image {
            return None;
        }
        if let Some(hit) = self.cached_image_thumb(summary.id) {
            return Some(hit);
        }
        let meta: serde_json::Value = serde_json::from_str(&summary.meta_json).unwrap_or_default();
        let orig_w = meta["width"].as_u64().unwrap_or(0) as u32;
        let orig_h = meta["height"].as_u64().unwrap_or(0) as u32;

        let blobs = self.service.store().blobs();
        let bytes = summary
            .thumb_ref
            .as_deref()
            .and_then(|r| blobs.get_bytes(r).ok())
            .or_else(|| {
                self.service
                    .get_item(summary.id)
                    .ok()
                    .and_then(|it| it.blob_ref)
                    .and_then(|r| blobs.get_bytes(&r).ok())
            })?;
        let entry = CachedImageThumb {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
            orig_w,
            orig_h,
        };
        self.insert_image_cache(summary.id, entry.clone());
        Some(entry)
    }

    /// Resolves a cached or freshly decrypted `CachedImageThumb` by `ClipItemId`.
    pub fn get_or_load_image_thumb(&self, id: ClipItemId) -> Option<CachedImageThumb> {
        if let Some(hit) = self.cached_image_thumb(id) {
            return Some(hit);
        }
        let item = self.service.get_item(id).ok()?;
        if item.summary.kind != ClipKind::Image {
            return None;
        }
        let meta: serde_json::Value =
            serde_json::from_str(&item.summary.meta_json).unwrap_or_default();
        let orig_w = meta["width"].as_u64().unwrap_or(0) as u32;
        let orig_h = meta["height"].as_u64().unwrap_or(0) as u32;

        let blobs = self.service.store().blobs();
        let bytes = item
            .summary
            .thumb_ref
            .as_deref()
            .and_then(|r| blobs.get_bytes(r).ok())
            .or_else(|| {
                item.blob_ref
                    .as_deref()
                    .and_then(|r| blobs.get_bytes(r).ok())
            })?;
        let entry = CachedImageThumb {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
            orig_w,
            orig_h,
        };
        self.insert_image_cache(id, entry.clone());
        Some(entry)
    }

    pub fn drain_ui_events(&self) -> Vec<UiEvent> {
        let mut events = Vec::new();
        if let Ok(rx) = self.ui_rx.lock() {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        events
    }

    pub fn poll_tray_action(&self) -> Option<TrayAction> {
        let guard = self.tray.lock().ok()?;
        guard.as_ref()?.poll_action()
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn toggle_pause(&self) -> bool {
        let next = !self.paused.load(Ordering::Acquire);
        self.paused.store(next, Ordering::Release);
        if let Ok(guard) = self.tray.lock()
            && let Some(tray) = guard.as_ref()
        {
            let label = if next {
                t!("tray.resume")
            } else {
                t!("tray.pause_manual")
            };
            tray.set_paused_label(&label);
        }
        next
    }

    pub fn snapshot_config(&self) -> AppConfig {
        self.config
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| AppConfig::default())
    }

    /// Mutates persistent settings atomically, updates runtime locale/autostart if changed,
    /// saves `config.toml` asynchronously off the UI thread, and notifies open UI windows to refresh.
    pub fn update_config(&self, mutator: impl FnOnce(&mut AppConfig)) -> AppConfig {
        let mut prev_locale = clipboardx_model::Locale::ZhCn;
        let mut prev_startup = false;
        let snapshot = if let Ok(mut cfg) = self.config.lock() {
            prev_locale = cfg.locale;
            prev_startup = cfg.launch_at_startup;
            mutator(&mut cfg);
            cfg.clone()
        } else {
            AppConfig::default()
        };

        if snapshot.locale != prev_locale {
            rust_i18n::set_locale(snapshot.locale.code());
        }
        self.capture_gate.update_from_config(&snapshot);
        self.notify_ui(UiEvent::ConfigUpdated);

        let store = self.config_store.clone();
        let to_save = snapshot.clone();
        let sync_startup =
            (snapshot.launch_at_startup != prev_startup).then_some(snapshot.launch_at_startup);
        thread::spawn(move || {
            let _ = store.save(&to_save);
            if let Some(enabled) = sync_startup
                && let Err(err) = sync_launch_at_startup(enabled)
            {
                tracing::warn!(error = %err, "launch-at-startup synchronization failed");
            }
        });
        snapshot
    }

    pub fn set_compact_mode(&self, compact: bool) {
        let to_save = if let Ok(mut cfg) = self.config.lock() {
            if cfg.is_compact_mode == compact {
                return;
            }
            cfg.is_compact_mode = compact;
            cfg.remember_compact_mode.then(|| cfg.clone())
        } else {
            None
        };
        if let Some(cfg_snap) = to_save {
            let store = self.config_store.clone();
            thread::spawn(move || {
                let _ = store.save(&cfg_snap);
            });
        }
    }

    /// Quietly persists the user's manually resized main-panel width (tracked independently
    /// for slim vs. dual mode) and shared height without triggering a UI config-refresh cycle.
    pub fn save_panel_custom_geometry(&self, is_slim: bool, width: f32, height: f32) {
        let clamped_w = if is_slim {
            (width.round() as i32).clamp(
                i32::from(AppConfig::PANEL_SLIM_WIDTH_MIN),
                i32::from(AppConfig::PANEL_SLIM_WIDTH_MAX),
            ) as u16
        } else {
            (width.round() as i32).clamp(
                i32::from(AppConfig::PANEL_DUAL_WIDTH_MIN),
                i32::from(AppConfig::PANEL_DUAL_WIDTH_MAX),
            ) as u16
        };
        let clamped_h = (height.round() as i32).clamp(
            i32::from(AppConfig::PANEL_HEIGHT_MIN),
            i32::from(AppConfig::PANEL_HEIGHT_MAX),
        ) as u16;

        let to_save = if let Ok(mut cfg) = self.config.lock() {
            let cur_w = if is_slim {
                cfg.panel_custom_slim_width
            } else {
                cfg.panel_custom_dual_width
            };
            let changed = cur_w != Some(clamped_w) || cfg.panel_custom_height != Some(clamped_h);
            if !changed {
                return;
            }
            if is_slim {
                cfg.panel_custom_slim_width = Some(clamped_w);
            } else {
                cfg.panel_custom_dual_width = Some(clamped_w);
            }
            cfg.panel_custom_height = Some(clamped_h);
            Some(cfg.clone())
        } else {
            None
        };

        if let Some(cfg_snap) = to_save {
            let store = self.config_store.clone();
            thread::spawn(move || {
                let _ = store.save(&cfg_snap);
            });
        }
    }

    /// Quietly persists the user's custom hover preview height (`160..=560px`) or resets it to
    /// `None` (adaptive height) on double-click without triggering a full UI refresh.
    pub fn save_hover_preview_custom_height(&self, height: Option<f32>) {
        let next = height.map(|h| {
            (h.round() as i32).clamp(
                i32::from(AppConfig::HOVER_PREVIEW_HEIGHT_MIN),
                i32::from(AppConfig::HOVER_PREVIEW_HEIGHT_MAX),
            ) as u16
        });

        let to_save = if let Ok(mut cfg) = self.config.lock() {
            if cfg.hover_preview_custom_height == next {
                return;
            }
            cfg.hover_preview_custom_height = next;
            Some(cfg.clone())
        } else {
            None
        };

        if let Some(cfg_snap) = to_save {
            let store = self.config_store.clone();
            thread::spawn(move || {
                let _ = store.save(&cfg_snap);
            });
        }
    }

    /// Writes `text` directly to the OS clipboard while suppressing self-capture so partial
    /// text selections never pollute clipboard history or cause the list to jump.
    pub fn copy_text_silently(&self, text: String) -> bool {
        if text.is_empty() {
            return false;
        }
        let payload = ClipboardPayload::Text { plain: text };
        PlatformBridge::write_clipboard(self.platform.as_ref(), &payload).is_ok()
    }

    pub fn remember_foreground_window(&self) {
        if clipboardx_platform::is_own_process_foreground() {
            return;
        }
        let token = self.platform.capture_foreground_window();
        if token.is_some()
            && let Ok(mut guard) = self.last_foreground.lock()
        {
            *guard = token;
        }
    }

    /// Writes `id`'s payload to the OS clipboard and triggers focus restoration + paste
    /// if configured and not running on a restricted Wayland compositor.
    pub fn execute_paste(
        &self,
        id: ClipItemId,
        plain_text_only: bool,
        copy_only: bool,
    ) -> Result<(), ClipboardXError> {
        let payload = self.service.load_payload_for_paste(id, plain_text_only)?;
        self.platform.write_clipboard(&payload)?;

        let cfg = self.snapshot_config();
        let should_auto_paste = !copy_only
            && cfg.paste_mode == PasteActionMode::AutoPaste
            && !self.platform.is_restricted_wayland();

        if should_auto_paste {
            let token = self
                .last_foreground
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let platform = Arc::clone(&self.platform);
            thread::spawn(move || {
                if let Some(target) = token {
                    let _ = platform.restore_foreground_window(target);
                }
                // Brief settle delay allows the target window to become active before Ctrl+V.
                thread::sleep(Duration::from_millis(65));
                if let Err(err) = platform.simulate_paste() {
                    tracing::warn!(error = %err, "auto-paste simulation failed");
                }
            });
        }

        Ok(())
    }

    /// Writes an ad-hoc plain-text string (such as extracted image OCR text on `Shift+Enter`)
    /// to the OS clipboard and triggers focus restoration + paste when `AutoPaste` is enabled.
    pub fn execute_raw_text_paste(&self, plain: String) {
        let payload = clipboardx_model::ClipboardPayload::Text { plain };
        if let Err(err) = self.platform.write_clipboard(&payload) {
            tracing::warn!(error = %err, "write raw text payload failed");
            return;
        }
        let cfg = self.snapshot_config();
        let should_auto_paste =
            cfg.paste_mode == PasteActionMode::AutoPaste && !self.platform.is_restricted_wayland();
        if should_auto_paste {
            let token = self
                .last_foreground
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let platform = Arc::clone(&self.platform);
            thread::spawn(move || {
                if let Some(target) = token {
                    let _ = platform.restore_foreground_window(target);
                }
                thread::sleep(Duration::from_millis(65));
                if let Err(err) = platform.simulate_paste() {
                    tracing::warn!(error = %err, "raw text auto-paste simulation failed");
                }
            });
        }
    }

    /// Runs vault credential autofill (or single-field paste) off the GPUI render thread
    /// with RAII prior-clipboard snapshot restoration.
    pub fn execute_vault_autofill(&self, entry: VaultEntry, action: AutofillAction) {
        let cfg = self.snapshot_config();
        let restore = cfg.restore_clipboard_after_autofill;
        let token = self
            .last_foreground
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        let platform = Arc::clone(&self.platform);
        let suppressor = self.suppressor.clone();

        thread::spawn(move || {
            if let Err(err) = execute_account_autofill(
                platform.as_ref(),
                &suppressor,
                token,
                &entry,
                action,
                restore,
            ) {
                tracing::warn!(error = %err, "vault autofill failed");
            }
        });
    }

    /// Consumes and translates global hotkey state transitions cleanly.
    pub fn handle_hotkey_tick(&self) -> (Option<HotkeyEventKind>, TriggerOutcome) {
        let cfg = self.snapshot_config();
        let ev = self
            .hotkey_service
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().and_then(|svc| svc.poll_event()));

        let toggle_outcome = if matches!(ev, Some(HotkeyEventKind::TogglePanelPressed)) {
            self.trigger_sm
                .lock()
                .map(|mut sm| {
                    sm.on_hotkey_pressed(cfg.hotkey_trigger_mode, std::time::Instant::now())
                })
                .unwrap_or(TriggerOutcome::None)
        } else {
            TriggerOutcome::None
        };

        (ev, toggle_outcome)
    }

    /// Returns `true` when at least one `Win+*` hotkey is currently overridden via Windows
    /// low-level keyboard hook instead of `RegisterHotKey`.
    pub fn is_hotkey_hook_active(&self) -> bool {
        self.hotkey_service
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(HotkeyService::is_system_hook_active))
            .unwrap_or(false)
    }

    /// Dynamically validates, re-registers, and persists a modified global hotkey binding,
    /// rolling back to the previous OS registration if the target shortcut is already claimed.
    pub fn update_hotkey(&self, slot: HotkeySlot, new_spec: String) -> Result<(), String> {
        clipboardx_platform::parse_hotkey(&new_spec).map_err(|err| err.to_string())?;
        if clipboardx_platform::is_reserved_system_hotkey(&new_spec) {
            return Err(format!(
                "reserved system security shortcut '{new_spec}' cannot be overridden"
            ));
        }
        let prev = self.snapshot_config();
        let (next_toggle, next_compact, next_pause) = match slot {
            HotkeySlot::Toggle => (
                new_spec,
                prev.compact_hotkey.clone(),
                prev.pause_hotkey.clone(),
            ),
            HotkeySlot::Compact => (
                prev.toggle_hotkey.clone(),
                new_spec,
                prev.pause_hotkey.clone(),
            ),
            HotkeySlot::Pause => (
                prev.toggle_hotkey.clone(),
                prev.compact_hotkey.clone(),
                new_spec,
            ),
        };

        {
            let mut guard = self
                .hotkey_service
                .lock()
                .map_err(|_| "hotkey mutex poisoned".to_owned())?;
            let required_event = match slot {
                HotkeySlot::Toggle => HotkeyEventKind::TogglePanelPressed,
                HotkeySlot::Compact => HotkeyEventKind::ToggleCompactPressed,
                HotkeySlot::Pause => HotkeyEventKind::TogglePausePressed,
            };
            // Release existing OS hotkey registrations before re-binding unchanged slots.
            *guard = None;
            match HotkeyService::register_for_slot(
                &next_toggle,
                &next_compact,
                &next_pause,
                required_event,
            ) {
                Ok(svc) => {
                    *guard = Some(svc);
                }
                Err(err) => {
                    *guard = HotkeyService::register(
                        &prev.toggle_hotkey,
                        &prev.compact_hotkey,
                        &prev.pause_hotkey,
                    )
                    .ok();
                    return Err(err.to_string());
                }
            }
        }

        self.update_config(|c| {
            c.toggle_hotkey = next_toggle;
            c.compact_hotkey = next_compact;
            c.pause_hotkey = next_pause;
        });
        Ok(())
    }

    /// Resets all three global hotkeys back to platform defaults and re-registers them.
    pub fn reset_default_hotkeys(&self) -> Result<(), String> {
        let defaults = AppConfig::default();
        let prev = self.snapshot_config();
        {
            let mut guard = self
                .hotkey_service
                .lock()
                .map_err(|_| "hotkey mutex poisoned".to_owned())?;
            *guard = None;
            match HotkeyService::register(
                &defaults.toggle_hotkey,
                &defaults.compact_hotkey,
                &defaults.pause_hotkey,
            ) {
                Ok(svc) => *guard = Some(svc),
                Err(err) => {
                    *guard = HotkeyService::register(
                        &prev.toggle_hotkey,
                        &prev.compact_hotkey,
                        &prev.pause_hotkey,
                    )
                    .ok();
                    return Err(err.to_string());
                }
            }
        }
        self.update_config(|c| {
            c.toggle_hotkey = defaults.toggle_hotkey;
            c.compact_hotkey = defaults.compact_hotkey;
            c.pause_hotkey = defaults.pause_hotkey;
        });
        Ok(())
    }

    /// Default directory under user data directory for `.cbx` offline backup dialogs.
    pub fn backup_dir(&self) -> PathBuf {
        let dir = self.data_dir.join("backups");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// Computes real local disk usage across encrypted databases, blobs, and thumbnails.
    pub fn storage_breakdown(&self) -> StorageBreakdown {
        let db_bytes =
            file_len(&self.history_db_path).saturating_add(file_len(&self.vault_db_path));
        let all_blobs = dir_size(&self.blobs_dir);
        let legacy_thumbs = dir_size(&self.thumbs_dir);
        let cas_thumbs: u64 = self
            .service
            .store()
            .distinct_thumb_refs()
            .unwrap_or_default()
            .iter()
            .map(|h| self.service.store().blobs().blob_file_len(h))
            .fold(0_u64, u64::saturating_add);
        let thumbs_bytes = legacy_thumbs.saturating_add(cas_thumbs.min(all_blobs));
        let blobs_bytes = all_blobs.saturating_sub(cas_thumbs);
        StorageBreakdown {
            db_bytes,
            blobs_bytes,
            thumbs_bytes,
        }
    }

    pub fn export_cbx(
        &self,
        path: &Path,
        passphrase: Option<&[u8]>,
    ) -> Result<CbxExportStats, ClipboardXError> {
        let cfg = self.snapshot_config();
        let vault_opt = self
            .vault
            .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes)
            .then_some(&self.vault);
        CbxArchive::export_to_path(path, self.service.store(), vault_opt, passphrase)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn import_cbx(
        &self,
        path: &Path,
        passphrase: Option<&[u8]>,
    ) -> Result<CbxImportStats, ClipboardXError> {
        let cfg = self.snapshot_config();
        let vault_opt = self
            .vault
            .is_unlocked(cfg.vault_unlock_policy, cfg.vault_timeout_minutes)
            .then_some(&self.vault);
        let stats =
            CbxArchive::import_from_path(path, self.service.store(), vault_opt, passphrase)?;
        self.notify_ui(UiEvent::HistoryUpdated);
        Ok(stats)
    }

    pub fn trigger_ocr_now(&self, id: ClipItemId) {
        if let Ok(mut set) = self.ocr_in_flight.lock() {
            set.insert(id);
        }
        self.notify_ui(UiEvent::HistoryUpdated);
        let _ = self.ocr_tx.send(id);
    }

    pub fn is_ocr_running(&self, id: ClipItemId) -> bool {
        self.ocr_in_flight
            .lock()
            .map(|set| set.contains(&id))
            .unwrap_or(false)
    }

    /// Short label for the native platform OCR engine (`WinRT` / `Vision` / `Native`).
    pub fn native_ocr_short_name(&self) -> &'static str {
        let provider = native_provider();
        let full = provider.display_name();
        if full.contains("WinRT") {
            "WinRT"
        } else if full.contains("Vision") {
            "Vision"
        } else {
            "Native"
        }
    }

    /// Short label for whichever OCR engine is currently active (plugin or native).
    pub fn active_ocr_short_name(&self) -> String {
        if let Some(plugin_id) = self.snapshot_config().active_ocr_plugin {
            if plugin_id.to_ascii_lowercase().contains("rapidocr") {
                return "RapidOCR".to_owned();
            }
            return plugin_id;
        }
        self.native_ocr_short_name().to_owned()
    }

    pub fn list_ocr_plugins(&self) -> Vec<InstalledOcrPlugin> {
        self.ocr_plugins.list_installed().unwrap_or_default()
    }

    pub fn install_ocr_plugin(
        &self,
        source: &str,
        expected_sha256: Option<&str>,
    ) -> Result<InstalledOcrPlugin, ClipboardXError> {
        let trimmed = source.trim();
        let installed = if trimmed.to_ascii_lowercase().starts_with("https://") {
            let sha = expected_sha256.unwrap_or("").trim();
            self.ocr_plugins.install_from_url(trimmed, sha)?
        } else {
            self.ocr_plugins
                .install_from_local_zip(Path::new(trimmed), expected_sha256)?
        };
        let plugin_id = installed.manifest.id.clone();
        self.update_config(|c| c.active_ocr_plugin = Some(plugin_id));
        Ok(installed)
    }

    pub fn uninstall_ocr_plugin(&self, plugin_id: &str) -> Result<(), ClipboardXError> {
        self.ocr_plugins.uninstall(plugin_id)?;
        let cfg = self.snapshot_config();
        if cfg.active_ocr_plugin.as_deref() == Some(plugin_id) {
            self.update_config(|c| c.active_ocr_plugin = None);
        }
        Ok(())
    }

    pub fn ocr_download_status(&self) -> OcrDownloadStatus {
        self.ocr_download_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn clear_ocr_download_error(&self) {
        if let Ok(mut s) = self.ocr_download_status.lock()
            && matches!(*s, OcrDownloadStatus::Error(_))
        {
            *s = OcrDownloadStatus::Idle;
        }
    }

    /// Downloads the RapidOCR ONNX offline plugin package from the official release manifest,
    /// streaming progress updates back to the Settings UI and verifying SHA-256 before extraction.
    pub fn download_rapidocr_async(&self) {
        if let Ok(mut s) = self.ocr_download_status.lock() {
            if matches!(*s, OcrDownloadStatus::Downloading { .. }) {
                return;
            }
            *s = OcrDownloadStatus::Downloading {
                stage: "connecting".to_owned(),
                downloaded_bytes: 0,
                total_bytes: None,
            };
        }
        self.notify_ui(UiEvent::UpdateStateChanged);

        let manager = self.ocr_plugins.clone();
        let status_arc = Arc::clone(&self.ocr_download_status);
        let config_arc = Arc::clone(&self.config);
        let config_store = self.config_store.clone();
        let ui_tx = self.ui_tx.clone();

        thread::Builder::new()
            .name("clipboardx-rapidocr-download".to_owned())
            .spawn(move || {
                let result = download_rapidocr_manifest_and_install(&manager, &status_arc, &ui_tx);
                match result {
                    Ok(installed) => {
                        let plugin_id = installed.manifest.id;
                        if let Ok(mut cfg) = config_arc.lock() {
                            cfg.active_ocr_plugin = Some(plugin_id);
                            let _ = config_store.save(&cfg);
                        }
                        if let Ok(mut s) = status_arc.lock() {
                            *s = OcrDownloadStatus::Idle;
                        }
                        let _ = ui_tx.send(UiEvent::ConfigUpdated);
                    }
                    Err(err) => {
                        if let Ok(mut s) = status_arc.lock() {
                            *s = OcrDownloadStatus::Error(err);
                        }
                        let _ = ui_tx.send(UiEvent::UpdateStateChanged);
                    }
                }
            })
            .ok();
    }

    pub fn session_diagnostics(&self) -> DesktopSessionDiagnostics {
        collect_session_diagnostics()
    }
}

fn download_rapidocr_manifest_and_install(
    manager: &OcrPluginManager,
    status_arc: &Arc<Mutex<OcrDownloadStatus>>,
    ui_tx: &Sender<UiEvent>,
) -> Result<InstalledOcrPlugin, String> {
    let mut last_emit = std::time::Instant::now()
        .checked_sub(Duration::from_millis(200))
        .unwrap_or_else(std::time::Instant::now);
    let mut last_stage = "";

    manager
        .install_official_rapidocr_with_progress(|downloaded, total, stage| {
            let now = std::time::Instant::now();
            if stage != last_stage || now.duration_since(last_emit) >= Duration::from_millis(80) {
                last_stage = stage;
                last_emit = now;
                if let Ok(mut s) = status_arc.lock() {
                    *s = OcrDownloadStatus::Downloading {
                        stage: stage.to_owned(),
                        downloaded_bytes: downloaded,
                        total_bytes: total,
                    };
                }
                let _ = ui_tx.send(UiEvent::UpdateStateChanged);
            }
        })
        .map_err(|err| err.to_string())
}

fn spawn_background_maintenance(
    service: ClipboardService,
    config: Arc<Mutex<AppConfig>>,
    wakeup_signal_path: PathBuf,
    ui_tx: Sender<UiEvent>,
) {
    let _ = std::fs::remove_file(&wakeup_signal_path);
    thread::Builder::new()
        .name("clipboardx-maintenance".to_owned())
        .spawn(move || {
            let mut ticks: u64 = 0;
            loop {
                thread::sleep(Duration::from_millis(280));
                ticks = ticks.wrapping_add(1);
                if wakeup_signal_path.exists() {
                    let _ = std::fs::remove_file(&wakeup_signal_path);
                    let _ = ui_tx.send(UiEvent::ActivateExistingInstance);
                }
                // Run initial retention prune ~8s after startup, then every ~30 minutes.
                if ticks == 30 || ticks.is_multiple_of(6400) {
                    let policy = config
                        .lock()
                        .map(|c| c.retention.clone())
                        .unwrap_or_default();
                    if let Ok(pruned) = service.prune_retention(&policy)
                        && pruned > 0
                    {
                        let _ = ui_tx.send(UiEvent::HistoryUpdated);
                    }
                    clipboardx_platform::trim_process_working_set();
                }
            }
        })
        .ok();
}

fn spawn_background_ocr_worker(
    service: ClipboardService,
    config: Arc<Mutex<AppConfig>>,
    plugins_dir: PathBuf,
    ocr_in_flight: Arc<Mutex<HashSet<ClipItemId>>>,
    ocr_rx: Receiver<ClipItemId>,
    ui_tx: Sender<UiEvent>,
) {
    thread::Builder::new()
        .name("clipboardx-ocr-worker".to_owned())
        .spawn(move || {
            while let Ok(item_id) = ocr_rx.recv() {
                {
                    let recognized = if let Ok(ClipboardPayload::Image { png_bytes, .. }) =
                        service.load_payload_for_paste(item_id, false)
                    {
                        let active_plugin =
                            config.lock().ok().and_then(|c| c.active_ocr_plugin.clone());
                        if active_plugin.is_none() && cfg!(target_os = "windows") {
                            run_isolated_native_ocr(&png_bytes)
                        } else {
                            let provider =
                                resolve_active_provider(active_plugin.as_deref(), &plugins_dir);
                            if provider.is_available() {
                                provider
                                    .recognize_png(&png_bytes, None)
                                    .ok()
                                    .map(|out| out.full_text)
                            } else {
                                None
                            }
                        }
                    } else {
                        None
                    };

                    if let Ok(mut set) = ocr_in_flight.lock() {
                        set.remove(&item_id);
                    }
                    if let Some(full_text) = recognized
                        && !full_text.trim().is_empty()
                        && let Err(err) = service.update_ocr_text(item_id, &full_text)
                    {
                        tracing::warn!(error = %err, "failed to store OCR text");
                    }
                    let _ = ui_tx.send(UiEvent::HistoryUpdated);
                }
                clipboardx_platform::trim_process_working_set();
            }
        })
        .ok();
}

/// Executes native Windows WinRT OCR inside a short-lived `--native-ocr-worker` child
/// process so Windows.Media.Ocr language models and COM heaps never remain resident in
/// the main ClipboardX UI process.
fn run_isolated_native_ocr(png_bytes: &[u8]) -> Option<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--native-ocr-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(png_bytes).is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn ensure_runtime_dirs(paths: &AppPaths) -> Result<(), ClipboardXError> {
    for dir in [
        &paths.data_dir,
        &paths.blobs_dir,
        &paths.plugins_dir,
        &paths.updates_dir,
        &paths.logs_dir,
    ] {
        std::fs::create_dir_all(dir).map_err(|err| {
            ClipboardXError::Config(format!("create data directory failed: {err}"))
        })?;
    }
    Ok(())
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                dir_size(&path)
            } else {
                file_len(&path)
            }
        })
        .fold(0_u64, u64::saturating_add)
}
