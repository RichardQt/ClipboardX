#![forbid(unsafe_code)]

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clipboard_rs::common::RustImage;
use clipboard_rs::{
    Clipboard, ClipboardContext, ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext,
    ContentFormat, RustImageData, WatcherShutdown,
};
use clipboardx_model::{
    CapturedClipboardEvent, ClipKind, ClipboardEventHandler, ClipboardPayload, PlatformError,
};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use sha2::{Digest, Sha256};

use crate::ffi;
use crate::privacy::{CaptureGate, SelfWriteSuppressor};

/// Guardrail #1: Hard single-image payload/file cap (16 MiB).
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// Guardrail #2a: Pre-decode total pixel count cap (25 MP) against decompression bombs.
pub const MAX_IMAGE_PIXELS: u64 = 25_000_000;
/// Guardrail #2b: Pre-decode estimated uncompressed RGBA buffer cap (128 MiB).
pub const MAX_IMAGE_DECODED_BYTES: u64 = 128 * 1024 * 1024;
/// Guardrail #3: Longest-edge downscale cap (2560px) for oversized non-PNG images.
pub const NON_PNG_MAX_EDGE: u32 = 2560;
/// Threshold for filtering out bulk file move/copy operations originating from Explorer / Finder.
pub const FILE_MANAGER_BULK_FILE_THRESHOLD: usize = 20;

enum WatcherBackend {
    Native(WatcherShutdown),
    #[cfg(target_os = "linux")]
    WaylandPolling(Arc<AtomicBool>),
}

/// Guard handle that stops the background clipboard watcher when dropped.
pub struct ClipboardWatcherHandle {
    backend: Option<WatcherBackend>,
}

impl Drop for ClipboardWatcherHandle {
    fn drop(&mut self) {
        match self.backend.take() {
            Some(WatcherBackend::Native(shutdown)) => shutdown.stop(),
            #[cfg(target_os = "linux")]
            Some(WatcherBackend::WaylandPolling(stop_flag)) => {
                stop_flag.store(true, Ordering::Release);
            }
            None => {}
        }
    }
}

struct HandlerAdapter {
    gate: CaptureGate,
    suppressor: SelfWriteSuppressor,
    on_event: ClipboardEventHandler,
}

impl ClipboardHandler for HandlerAdapter {
    fn on_clipboard_change(&mut self) {
        let Ok(ctx) = ClipboardContext::new() else {
            return;
        };
        let formats = ctx.available_formats().unwrap_or_default();
        let win_info = ffi::query_active_window_info();

        if self.gate.should_skip_capture(
            win_info.app_name.as_deref(),
            win_info.app_id.as_deref(),
            &formats,
        ) {
            return;
        }

        let Some((payload, hash)) = read_clipboard_payload_with_source(
            &ctx,
            win_info.app_name.as_deref(),
            win_info.app_id.as_deref(),
        ) else {
            return;
        };

        if self.suppressor.should_ignore(&hash) {
            return;
        }

        let is_image = payload.kind() == ClipKind::Image;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        (self.on_event)(CapturedClipboardEvent {
            payload,
            source_app_name: win_info.app_name,
            source_app_id: win_info.app_id,
            captured_at_ms: now_ms,
        });

        // Guardrail #5: Reclaim temporary decode/encode buffers promptly after ingesting images.
        if is_image {
            ffi::trim_process_working_set();
        }
    }
}

/// Starts the background OS clipboard watcher thread.
pub fn start_clipboard_watcher(
    gate: CaptureGate,
    suppressor: SelfWriteSuppressor,
    on_event: ClipboardEventHandler,
) -> Result<ClipboardWatcherHandle, PlatformError> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Ok(initial_ctx) = ClipboardContext::new()
    {
        return start_wayland_polling_watcher(initial_ctx, gate, suppressor, on_event);
    }

    let mut watcher = ClipboardWatcherContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("init clipboard watcher failed: {err}")))?;
    let shutdown = watcher.get_shutdown_channel();
    watcher.add_handler(HandlerAdapter {
        gate,
        suppressor,
        on_event,
    });

    thread::Builder::new()
        .name("clipboardx-watcher".to_owned())
        .spawn(move || {
            watcher.start_watch();
        })
        .map_err(|err| PlatformError::Clipboard(format!("spawn watcher thread failed: {err}")))?;

    Ok(ClipboardWatcherHandle {
        backend: Some(WatcherBackend::Native(shutdown)),
    })
}

/// On Linux Wayland (`wlr-data-control` / `ext-data-control`), `clipboard-rs`'s built-in watcher
/// only compares MIME type lists and plain text, which misses consecutive copies of different
/// `image/png` images or `text/uri-list` file selections. This watcher hashes the raw bytes of
/// offered payload formats (without decoding PNG pixels) to reliably detect every change.
#[cfg(target_os = "linux")]
fn start_wayland_polling_watcher(
    initial_ctx: ClipboardContext,
    gate: CaptureGate,
    suppressor: SelfWriteSuppressor,
    on_event: ClipboardEventHandler,
) -> Result<ClipboardWatcherHandle, PlatformError> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_flag);
    let mut handler = HandlerAdapter {
        gate,
        suppressor,
        on_event,
    };

    thread::Builder::new()
        .name("clipboardx-wayland-watcher".to_owned())
        .spawn(move || {
            const POLL_INTERVAL_MS: u64 = 350;
            const SLEEP_SLICE_MS: u64 = 50;

            let mut last_fp = probe_wayland_fingerprint(&initial_ctx);
            drop(initial_ctx);

            while !stop_worker.load(Ordering::Acquire) {
                let mut slept = 0u64;
                while slept < POLL_INTERVAL_MS {
                    if stop_worker.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(SLEEP_SLICE_MS));
                    slept += SLEEP_SLICE_MS;
                }

                let Ok(ctx) = ClipboardContext::new() else {
                    continue;
                };
                let next_fp = probe_wayland_fingerprint(&ctx);
                if next_fp != last_fp {
                    last_fp = next_fp;
                    if last_fp.is_some() {
                        handler.on_clipboard_change();
                    }
                }
            }
        })
        .map_err(|err| {
            PlatformError::Clipboard(format!("spawn wayland watcher thread failed: {err}"))
        })?;

    Ok(ClipboardWatcherHandle {
        backend: Some(WatcherBackend::WaylandPolling(stop_flag)),
    })
}

#[cfg(target_os = "linux")]
fn probe_wayland_fingerprint(ctx: &ClipboardContext) -> Option<[u8; 32]> {
    let formats = ctx.available_formats().ok()?;
    if formats.is_empty() {
        return None;
    }

    let probe_mimes = collect_probe_mimes(&formats);
    let mut owned_buffers: Vec<(&'static str, Vec<u8>)> = Vec::with_capacity(probe_mimes.len());
    for mime in probe_mimes {
        let bytes = if mime == "text/plain" {
            ctx.get_text().ok().map(String::into_bytes)
        } else {
            ctx.get_buffer(mime).ok()
        };
        if let Some(data) = bytes {
            owned_buffers.push((mime, data));
        }
    }

    let borrowed: Vec<(&str, &[u8])> = owned_buffers
        .iter()
        .map(|(mime, data)| (*mime, data.as_slice()))
        .collect();
    compute_probe_fingerprint(&formats, &borrowed)
}

#[cfg(any(target_os = "linux", test))]
fn collect_probe_mimes(formats: &[String]) -> Vec<&'static str> {
    let mut selected = Vec::with_capacity(5);
    if formats.iter().any(|f| f == "text/uri-list") {
        selected.push("text/uri-list");
    }
    if formats.iter().any(|f| f.starts_with("text/plain")) {
        selected.push("text/plain");
    }
    if formats.iter().any(|f| f == "text/html") {
        selected.push("text/html");
    }
    if formats.iter().any(|f| f == "text/rtf") {
        selected.push("text/rtf");
    }
    if formats.iter().any(|f| f == "image/png") {
        selected.push("image/png");
    }
    selected
}

#[cfg(any(target_os = "linux", test))]
fn compute_probe_fingerprint(formats: &[String], buffers: &[(&str, &[u8])]) -> Option<[u8; 32]> {
    if formats.is_empty() {
        return None;
    }
    let mut sorted_formats: Vec<&str> = formats.iter().map(String::as_str).collect();
    sorted_formats.sort_unstable();
    sorted_formats.dedup();

    let mut hasher = Sha256::new();
    hasher.update(b"formats:");
    for fmt in sorted_formats {
        hasher.update((fmt.len() as u64).to_le_bytes());
        hasher.update(fmt.as_bytes());
    }
    hasher.update(b"payloads:");
    for (mime, bytes) in buffers {
        hasher.update((mime.len() as u64).to_le_bytes());
        hasher.update(mime.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    Some(hasher.finalize().into())
}

pub fn read_payload_snapshot() -> Result<Option<ClipboardPayload>, PlatformError> {
    let ctx = ClipboardContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("open clipboard failed: {err}")))?;
    Ok(read_clipboard_payload(&ctx).map(|(payload, _)| payload))
}

pub fn clear_clipboard() -> Result<(), PlatformError> {
    let ctx = ClipboardContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("open clipboard failed: {err}")))?;
    ctx.clear()
        .map_err(|err| PlatformError::Clipboard(format!("clear clipboard failed: {err}")))
}

pub fn write_clipboard_payload(
    payload: &ClipboardPayload,
    suppressor: &SelfWriteSuppressor,
) -> Result<(), PlatformError> {
    let ctx = ClipboardContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("open clipboard failed: {err}")))?;

    let hash = payload_hash(payload);
    suppressor.suppress_for(hash, Duration::from_millis(1500));

    match payload {
        ClipboardPayload::Text { plain } => ctx
            .set_text(plain.clone())
            .map_err(|err| PlatformError::Clipboard(format!("set text failed: {err}")))?,
        ClipboardPayload::RichText { plain, html, rtf } => {
            let mut contents = vec![clipboard_rs::ClipboardContent::Text(plain.clone())];
            if let Some(h) = html {
                contents.push(clipboard_rs::ClipboardContent::Html(h.clone()));
            }
            if let Some(r) = rtf {
                contents.push(clipboard_rs::ClipboardContent::Rtf(r.clone()));
            }
            ctx.set(contents)
                .map_err(|err| PlatformError::Clipboard(format!("set rich text failed: {err}")))?;
        }
        ClipboardPayload::Image { png_bytes, .. } => {
            let img = RustImageData::from_bytes(png_bytes)
                .map_err(|err| PlatformError::Clipboard(format!("decode png failed: {err}")))?;
            ctx.set_image(img)
                .map_err(|err| PlatformError::Clipboard(format!("set image failed: {err}")))?;
        }
        ClipboardPayload::Files { paths } => {
            ctx.set_files(paths.clone())
                .map_err(|err| PlatformError::Clipboard(format!("set files failed: {err}")))?;
        }
    }

    Ok(())
}

/// Decides whether simultaneous `Text + (HTML | RTF)` clipboard representations (such as
/// spreadsheet cells copied from Excel/WPS or formatted Word/browser selections that also
/// place a fallback preview bitmap on the clipboard) should take precedence over `Image`.
fn prefer_rich_text_over_image(plain: Option<&str>, html: Option<&str>, rtf: Option<&str>) -> bool {
    let Some(p) = plain.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if html.is_none() && rtf.is_none() {
        return false;
    }
    // Screenshot/browser image copies sometimes accompany an image bitmap with an `<img ...>` HTML
    // fragment plus a single local image file path as plain text — never let RichText steal those.
    if let Some(path) = resolve_local_file_path(p)
        && is_supported_image_extension(&path)
    {
        return false;
    }
    true
}

fn is_chat_app_source(app_name: Option<&str>, app_id: Option<&str>) -> bool {
    const CHAT_TOKENS: &[&str] = &[
        "wechat",
        "weixin",
        "wxwork",
        "wecom",
        "qq",
        "tim",
        "feishu",
        "lark",
        "dingtalk",
        "telegram",
        "discord",
        "slack",
        "whatsapp",
        "微信",
        "企业微信",
        "飞书",
        "钉钉",
    ];
    let matches_token = |raw: &str| {
        let lower = raw.to_ascii_lowercase();
        CHAT_TOKENS
            .iter()
            .any(|tok| lower.contains(tok) || raw.contains(tok))
    };
    app_name.is_some_and(matches_token) || app_id.is_some_and(matches_token)
}

fn is_screenshot_app_source(app_name: Option<&str>, app_id: Option<&str>) -> bool {
    const SCREENSHOT_TOKENS: &[&str] = &[
        "pixpin",
        "snipaste",
        "sharex",
        "flameshot",
        "greenshot",
        "picpick",
        "faststone",
        "snippingtool",
        "screenclippinghost",
        "fscapture",
    ];
    let matches_token = |raw: &str| {
        let lower = raw.to_ascii_lowercase();
        SCREENSHOT_TOKENS.iter().any(|tok| lower.contains(tok))
    };
    app_name.is_some_and(matches_token) || app_id.is_some_and(matches_token)
}

fn is_cached_screenshot_or_chat_image_path(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    const PATH_HINTS: &[&str] = &[
        "\\pixpin\\",
        "/pixpin/",
        "pixpin_",
        "\\snipaste\\",
        "/snipaste/",
        "snipaste_",
        "\\wechat files\\",
        "\\xwechat_files\\",
        "\\tencent files\\",
    ];
    PATH_HINTS.iter().any(|hint| lower.contains(hint))
}

/// Decides whether a single image file path placed in `CF_HDROP` / `text/uri-list` should be
/// promoted to a first-class encrypted `ClipKind::Image` entry.
fn should_promote_single_image_file(
    path: &Path,
    has_clipboard_bitmap: bool,
    source_app_name: Option<&str>,
    source_app_id: Option<&str>,
) -> bool {
    if !is_supported_image_extension(path) {
        return false;
    }
    has_clipboard_bitmap
        || is_chat_app_source(source_app_name, source_app_id)
        || is_screenshot_app_source(source_app_name, source_app_id)
        || is_cached_screenshot_or_chat_image_path(path)
}

fn has_any_clipboard_image(ctx: &ClipboardContext) -> bool {
    ctx.has(ContentFormat::Image) || ffi::has_native_clipboard_image()
}

/// Reads an image payload from the OS clipboard using a 3-tier fallback chain:
/// 1. Lossless native `"PNG"` / `"image/png"` bytes (validated before decode);
/// 2. `clipboard-rs` `get_image()`;
/// 3. Native Windows GDI `CF_BITMAP` + `GetDIBits` (resilient to Qt/PixPin `CF_DIBV5` headers).
fn read_clipboard_image_payload(ctx: &ClipboardContext) -> Option<ClipboardPayload> {
    if let Some(png_bytes) = ffi::read_native_clipboard_png_bytes(MAX_IMAGE_BYTES)
        && let Ok(reader) = ImageReader::new(Cursor::new(&png_bytes)).with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
        && validate_image_dimensions(w, h)
    {
        return Some(ClipboardPayload::Image {
            png_bytes,
            width: w,
            height: h,
        });
    }

    if let Ok(img) = ctx.get_image()
        && !img.is_empty()
        && let Ok(dyn_img) = img.get_dynamic_image()
        && let Some(payload) = encode_dynamic_image_within_cap(dyn_img)
    {
        return Some(payload);
    }

    if let Some((w, h, rgba)) =
        ffi::read_native_clipboard_bitmap_rgba(MAX_IMAGE_PIXELS, MAX_IMAGE_DECODED_BYTES)
        && let Some(buf) = image::RgbaImage::from_raw(w, h, rgba)
    {
        return encode_dynamic_image_within_cap(image::DynamicImage::ImageRgba8(buf));
    }

    None
}

fn is_file_manager_source(app_name: Option<&str>, app_id: Option<&str>) -> bool {
    const FM_TOKENS: &[&str] = &[
        "explorer",
        "finder",
        "nautilus",
        "dolphin",
        "thunar",
        "nemo",
        "文件资源管理器",
    ];
    let matches_token = |raw: &str| {
        let lower = raw.to_ascii_lowercase();
        FM_TOKENS
            .iter()
            .any(|tok| lower.contains(tok) || raw.contains(tok))
    };
    app_name.is_some_and(matches_token) || app_id.is_some_and(matches_token)
}

fn should_skip_bulk_file_copy(
    files: &[String],
    app_name: Option<&str>,
    app_id: Option<&str>,
) -> bool {
    files.len() >= FILE_MANAGER_BULK_FILE_THRESHOLD && is_file_manager_source(app_name, app_id)
}

fn percent_decode_uri_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_local_file_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(stripped) = trimmed.strip_prefix("file:///") {
        let decoded = percent_decode_uri_path(stripped);
        #[cfg(target_os = "windows")]
        {
            return Some(PathBuf::from(decoded.replace('/', "\\")));
        }
        #[cfg(not(target_os = "windows"))]
        {
            return Some(PathBuf::from(format!("/{decoded}")));
        }
    }
    if let Some(stripped) = trimmed.strip_prefix("file://") {
        return Some(PathBuf::from(percent_decode_uri_path(stripped)));
    }
    Some(PathBuf::from(trimmed))
}

fn is_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "bmp"
            )
        })
}

/// Guardrail #2: Validates image header dimensions before allocating any pixel buffer.
pub fn validate_image_dimensions(width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    let decoded_rgba_bytes = pixels.saturating_mul(4);
    pixels <= MAX_IMAGE_PIXELS && decoded_rgba_bytes <= MAX_IMAGE_DECODED_BYTES
}

/// Guardrail #3: Computes proportional dimensions capped to `max_edge` when oversized.
pub fn compute_downscaled_dimensions(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_edge || longest == 0 || max_edge == 0 {
        return (width, height);
    }
    let scale = f64::from(max_edge) / f64::from(longest);
    let target_w = ((f64::from(width) * scale).round() as u32).clamp(1, max_edge);
    let target_h = ((f64::from(height) * scale).round() as u32).clamp(1, max_edge);
    (target_w, target_h)
}

/// Safely loads a single local image file (e.g. copied from WeChat/QQ/Feishu/DingTalk/Telegram)
/// into a normalized `ClipboardPayload::Image` while enforcing 16 MiB size cap, pre-decode
/// 25 MP / 128 MiB decompression bomb guard, and 2560px smart downscaling for non-PNG images.
fn load_safe_image_file(path: &Path) -> Option<ClipboardPayload> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES {
        tracing::debug!(
            path = %path.display(),
            bytes = meta.len(),
            "skipping chat image file outside 1..=16 MiB guardrail"
        );
        return None;
    }

    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let format = reader.format();
    let (orig_w, orig_h) = reader.into_dimensions().ok()?;
    if !validate_image_dimensions(orig_w, orig_h) {
        tracing::warn!(
            path = %path.display(),
            width = orig_w,
            height = orig_h,
            "blocked oversized/decompression-bomb image before decode"
        );
        return None;
    }

    // Fast path: keep compliant PNG bytes directly without extra decode/re-encode RAM spike.
    if format == Some(ImageFormat::Png) && meta.len() <= MAX_IMAGE_BYTES {
        let raw_png = fs::read(path).ok()?;
        if (raw_png.len() as u64) <= MAX_IMAGE_BYTES {
            return Some(ClipboardPayload::Image {
                png_bytes: raw_png,
                width: orig_w,
                height: orig_h,
            });
        }
    }

    let mut decoder = ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = DynamicImage::from_decoder(decoder).ok()?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let (cur_w, cur_h) = (decoded.width(), decoded.height());
    let is_png = format == Some(ImageFormat::Png);
    let processed = if !is_png && cur_w.max(cur_h) > NON_PNG_MAX_EDGE {
        let (tw, th) = compute_downscaled_dimensions(cur_w, cur_h, NON_PNG_MAX_EDGE);
        decoded.resize_exact(tw, th, FilterType::Triangle)
    } else {
        decoded
    };

    encode_dynamic_image_within_cap(processed)
}

fn encode_dynamic_image_within_cap(mut dyn_img: image::DynamicImage) -> Option<ClipboardPayload> {
    if !validate_image_dimensions(dyn_img.width(), dyn_img.height()) {
        return None;
    }
    for cap_edge in [None, Some(NON_PNG_MAX_EDGE), Some(1920)] {
        if let Some(edge) = cap_edge
            && dyn_img.width().max(dyn_img.height()) > edge
        {
            let (tw, th) = compute_downscaled_dimensions(dyn_img.width(), dyn_img.height(), edge);
            dyn_img = dyn_img.resize_exact(tw, th, FilterType::Triangle);
        }
        let width = dyn_img.width();
        let height = dyn_img.height();
        let mut cursor = Cursor::new(Vec::new());
        if dyn_img.write_to(&mut cursor, ImageFormat::Png).is_ok() {
            let png_bytes = cursor.into_inner();
            if !png_bytes.is_empty() && (png_bytes.len() as u64) <= MAX_IMAGE_BYTES {
                return Some(ClipboardPayload::Image {
                    png_bytes,
                    width,
                    height,
                });
            }
        }
    }
    None
}

fn read_clipboard_payload(ctx: &ClipboardContext) -> Option<(ClipboardPayload, String)> {
    read_clipboard_payload_with_source(ctx, None, None)
}

fn read_clipboard_payload_with_source(
    ctx: &ClipboardContext,
    source_app_name: Option<&str>,
    source_app_id: Option<&str>,
) -> Option<(ClipboardPayload, String)> {
    let has_img = has_any_clipboard_image(ctx);

    // 1. Files take precedence when Explorer/Finder or chat/screenshot apps put path lists on the clipboard.
    if ctx.has(ContentFormat::Files)
        && let Ok(files) = ctx.get_files()
        && !files.is_empty()
    {
        // Filter out Explorer / Finder bulk file copies so moving folders doesn't pollute history.
        if should_skip_bulk_file_copy(&files, source_app_name, source_app_id) {
            tracing::debug!(
                count = files.len(),
                source = ?source_app_name,
                "skipping bulk file manager copy"
            );
            return None;
        }

        // Smart single-image promotion: convert PixPin/Snipaste/ShareX screenshots (which often
        // attach a temp PNG via CF_HDROP alongside CF_DIB/CF_DIBV5) and chat-app cached image
        // paths (WeChat/QQ/Feishu/DingTalk/Telegram) into first-class encrypted ClipKind::Image
        // entries with real thumbnails, cache-independent storage, direct image paste, & auto OCR.
        if files.len() == 1
            && let Some(path) = resolve_local_file_path(&files[0])
            && should_promote_single_image_file(&path, has_img, source_app_name, source_app_id)
        {
            if let Some(image_payload) = load_safe_image_file(&path) {
                let hash = payload_hash(&image_payload);
                return Some((image_payload, hash));
            }
            if has_img && let Some(image_payload) = read_clipboard_image_payload(ctx) {
                let hash = payload_hash(&image_payload);
                return Some((image_payload, hash));
            }
        }

        let payload = ClipboardPayload::Files { paths: files };
        let hash = payload_hash(&payload);
        return Some((payload, hash));
    }

    let plain = if ctx.has(ContentFormat::Text) {
        ctx.get_text().ok()
    } else {
        None
    };
    let html = if ctx.has(ContentFormat::Html) {
        ctx.get_html().ok().filter(|s| !s.is_empty())
    } else {
        None
    };
    let rtf = if ctx.has(ContentFormat::Rtf) {
        ctx.get_rich_text().ok().filter(|s| !s.is_empty())
    } else {
        None
    };

    // 2. Structured RichText (non-empty text + HTML/RTF, e.g. Excel/WPS cells or rich documents)
    // takes precedence over auxiliary preview bitmaps placed alongside it.
    if prefer_rich_text_over_image(plain.as_deref(), html.as_deref(), rtf.as_deref()) {
        let payload = ClipboardPayload::RichText {
            plain: plain.unwrap_or_default(),
            html,
            rtf,
        };
        let hash = payload_hash(&payload);
        return Some((payload, hash));
    }

    // 3. Pure Image data (screenshots from PixPin/Snipaste/OS, copied images, canvas exports)
    // with native PNG / GDI CF_BITMAP fallback & OOM guardrails.
    if has_img && let Some(payload) = read_clipboard_image_payload(ctx) {
        let hash = payload_hash(&payload);
        return Some((payload, hash));
    }

    // 4. Plain Text or HTML/RTF without plain text.
    match (plain, html, rtf) {
        (Some(p), None, None) if !p.is_empty() => {
            let payload = ClipboardPayload::Text { plain: p };
            let hash = payload_hash(&payload);
            Some((payload, hash))
        }
        (p_opt, h_opt, r_opt) if h_opt.is_some() || r_opt.is_some() => {
            let plain = p_opt.unwrap_or_default();
            let payload = ClipboardPayload::RichText {
                plain,
                html: h_opt,
                rtf: r_opt,
            };
            let hash = payload_hash(&payload);
            Some((payload, hash))
        }
        _ => None,
    }
}

fn payload_hash(payload: &ClipboardPayload) -> String {
    let mut hasher = Sha256::new();
    match payload {
        ClipboardPayload::Text { plain } => {
            hasher.update(b"text:");
            hasher.update(plain.as_bytes());
        }
        ClipboardPayload::RichText { plain, html, rtf } => {
            hasher.update(b"rich:");
            hasher.update(plain.as_bytes());
            if let Some(h) = html {
                hasher.update(h.as_bytes());
            }
            if let Some(r) = rtf {
                hasher.update(r.as_bytes());
            }
        }
        ClipboardPayload::Image { png_bytes, .. } => {
            hasher.update(b"img:");
            hasher.update(png_bytes);
        }
        ClipboardPayload::Files { paths } => {
            hasher.update(b"files:");
            for p in paths {
                hasher.update(p.as_bytes());
                hasher.update(b"\n");
            }
        }
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_rich_text_for_spreadsheet_cells_while_preserving_pure_screenshots() {
        // Excel/WPS copies TSV plain text + HTML table + preview bitmap -> RichText wins
        assert!(prefer_rich_text_over_image(
            Some("A1\tB1\n10\t20"),
            Some("<table><tr><td>A1</td><td>B1</td></tr></table>"),
            None
        ));
        // Pure screenshot or "Copy Image" has no structured HTML+plain combo -> Image wins
        assert!(!prefer_rich_text_over_image(None, None, None));
        assert!(!prefer_rich_text_over_image(
            Some(""),
            Some("<img src='x'>"),
            None
        ));
    }

    #[test]
    fn wayland_fingerprint_detects_consecutive_different_png_images() {
        let formats = vec!["image/png".to_owned()];
        assert_eq!(collect_probe_mimes(&formats), vec!["image/png"]);

        let png_a = b"\x89PNG\r\n\x1a\nfirst-screenshot-bytes";
        let png_b = b"\x89PNG\r\n\x1a\nsecond-screenshot-bytes";

        let fp_a1 = compute_probe_fingerprint(&formats, &[("image/png", png_a)]);
        let fp_a2 = compute_probe_fingerprint(&formats, &[("image/png", png_a)]);
        let fp_b = compute_probe_fingerprint(&formats, &[("image/png", png_b)]);

        assert!(fp_a1.is_some());
        assert_eq!(fp_a1, fp_a2);
        assert_ne!(fp_a1, fp_b);
    }

    #[test]
    fn wayland_fingerprint_detects_consecutive_different_files_and_rich_text() {
        let file_formats = vec!["text/uri-list".to_owned()];
        let f1 =
            compute_probe_fingerprint(&file_formats, &[("text/uri-list", b"file:///tmp/a.png")]);
        let f2 =
            compute_probe_fingerprint(&file_formats, &[("text/uri-list", b"file:///tmp/b.png")]);
        assert_ne!(f1, f2);

        let rich_formats = vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/html".to_owned(),
        ];
        assert_eq!(
            collect_probe_mimes(&rich_formats),
            vec!["text/plain", "text/html"]
        );
        let r1 = compute_probe_fingerprint(
            &rich_formats,
            &[("text/plain", b"hello"), ("text/html", b"<b>hello</b>")],
        );
        let r2 = compute_probe_fingerprint(
            &rich_formats,
            &[("text/plain", b"hello"), ("text/html", b"<i>hello</i>")],
        );
        assert_ne!(r1, r2);
        assert!(compute_probe_fingerprint(&[], &[]).is_none());
    }

    #[test]
    fn detects_chat_apps_and_filters_explorer_bulk_file_copies() {
        assert!(is_chat_app_source(Some("WeChat"), None));
        assert!(is_chat_app_source(None, Some("Weixin.exe")));
        assert!(is_chat_app_source(Some("QQ"), None));
        assert!(is_chat_app_source(Some("飞书"), None));
        assert!(is_chat_app_source(Some("DingTalk"), None));
        assert!(is_chat_app_source(Some("Telegram Desktop"), None));
        assert!(!is_chat_app_source(Some("explorer.exe"), None));

        // PixPin / Snipaste screenshots putting a temp PNG alongside bitmap or from screenshot app
        // must always promote to Image, whereas a plain Explorer file copy without bitmap stays Files.
        let pixpin_tmp = Path::new("C:\\Users\\demo\\AppData\\Local\\Temp\\PixPin_2026.png");
        let regular_png = Path::new("C:\\Projects\\banner.png");
        assert!(should_promote_single_image_file(
            regular_png,
            true,
            Some("Chrome"),
            None
        ));
        assert!(should_promote_single_image_file(
            pixpin_tmp,
            false,
            Some("PixPin"),
            None
        ));
        assert!(should_promote_single_image_file(
            pixpin_tmp,
            false,
            Some("Code"),
            None
        ));
        assert!(!should_promote_single_image_file(
            regular_png,
            false,
            Some("explorer.exe"),
            None
        ));
        assert!(!prefer_rich_text_over_image(
            Some("C:\\Temp\\PixPin_2026.png"),
            Some("<img src=\"file:///C:/Temp/PixPin_2026.png\">"),
            None
        ));

        let small_batch: Vec<String> = (0..5).map(|i| format!("C:\\a\\file_{i}.txt")).collect();
        let bulk_batch: Vec<String> = (0..25).map(|i| format!("C:\\a\\file_{i}.txt")).collect();
        assert!(!should_skip_bulk_file_copy(
            &small_batch,
            Some("explorer.exe"),
            None
        ));
        assert!(should_skip_bulk_file_copy(
            &bulk_batch,
            Some("explorer.exe"),
            None
        ));
        assert!(should_skip_bulk_file_copy(
            &bulk_batch,
            Some("Finder"),
            None
        ));
        assert!(!should_skip_bulk_file_copy(
            &bulk_batch,
            Some("VSCode"),
            None
        ));
    }

    #[test]
    fn enforces_pre_decode_decompression_bomb_and_downscale_guardrails() {
        assert!(validate_image_dimensions(1920, 1080));
        assert!(validate_image_dimensions(5000, 5000)); // exactly 25 MP, 100 MiB RGBA
        assert!(!validate_image_dimensions(0, 100));
        assert!(!validate_image_dimensions(6000, 5000)); // 30 MP > 25 MP
        assert!(!validate_image_dimensions(20_000, 20_000)); // 400 MP bomb

        assert_eq!(compute_downscaled_dimensions(1920, 1080, 2560), (1920, 1080));
        assert_eq!(compute_downscaled_dimensions(5120, 2880, 2560), (2560, 1440));
        assert_eq!(compute_downscaled_dimensions(1200, 3840, 2560), (800, 2560));
    }

    #[test]
    fn loads_chat_jpeg_file_with_smart_downscale_to_png_payload() {
        let dir = std::env::temp_dir().join(format!(
            "clipboardx_chat_img_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let jpg_path = dir.join("chat_photo.jpg");

        // Create a 3000x1500 solid JPEG (> 2560px) to verify Guardrail #3 downscale.
        let img_buf = image::RgbImage::from_pixel(3000, 1500, image::Rgb([48, 128, 220]));
        let saved = image::DynamicImage::ImageRgb8(img_buf).save_with_format(&jpg_path, ImageFormat::Jpeg);
        assert!(saved.is_ok());

        let payload = load_safe_image_file(&jpg_path);
        let _ = fs::remove_file(&jpg_path);
        let _ = fs::remove_dir(&dir);

        assert!(matches!(payload, Some(ClipboardPayload::Image { .. })));
        if let Some(ClipboardPayload::Image {
            png_bytes,
            width,
            height,
        }) = payload
        {
            assert_eq!((width, height), (2560, 1280));
            assert!(!png_bytes.is_empty());
            assert!((png_bytes.len() as u64) <= MAX_IMAGE_BYTES);
        }
    }

    #[test]
    fn decodes_utf8_percent_encoded_file_uri_paths() {
        let uri = "file:///C:/Users/Test/WeChat%20Files/%E5%BE%AE%E4%BF%A1%E5%9B%BE%E7%89%87.png";
        let resolved = resolve_local_file_path(uri);
        assert!(resolved.is_some());
        if let Some(path) = resolved {
            let s = path.to_string_lossy();
            assert!(s.contains("WeChat Files"));
            assert!(s.ends_with("微信图片.png"));
        }
    }
}
