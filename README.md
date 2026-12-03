<div align="center">

<img src="assets/brand/app_icon.svg" width="88" height="88" alt="ClipboardX Logo" />

# ClipboardX

[English](README.md) · [简体中文](README.zh-CN.md)

<p align="center" style="display: flex; justify-content: center; align-items: center; gap: 6px; flex-wrap: wrap;">
  <a href="https://github.com/RichardQt/ClipboardX/releases/latest" style="display: inline-flex; align-items: center;"><img src="https://img.shields.io/github/v/release/RichardQt/ClipboardX?style=flat-square&amp;color=3B82F6" width="94" height="20" alt="Release" style="display: inline-block; vertical-align: middle;" /></a>
  <a href="https://github.com/RichardQt/ClipboardX/blob/main/LICENSE-MIT" style="display: inline-flex; align-items: center;"><img src="https://img.shields.io/badge/License-MIT-22C55E?style=flat-square" width="82" height="20" alt="License: MIT" style="display: inline-block; vertical-align: middle;" /></a>
  <a href="https://www.rust-lang.org/" style="display: inline-flex; align-items: center;"><img src="https://img.shields.io/badge/Rust-2024%20Edition-F59E0B?style=flat-square" width="114" height="20" alt="Rust" style="display: inline-block; vertical-align: middle;" /></a>
  <a href="https://github.com/RichardQt/ClipboardX/releases/latest" style="display: inline-flex; align-items: center;"><img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-A78BFA?style=flat-square" width="210" height="20" alt="Platforms" style="display: inline-block; vertical-align: middle;" /></a>
  <a href="https://linux.do/" style="display: inline-flex; align-items: center;"><img src="https://img.shields.io/badge/Community-LINUX%20DO-06B6D4?style=flat-square" width="138" height="20" alt="LINUX DO" style="display: inline-block; vertical-align: middle;" /></a>
</p>

[Download Latest Release](https://github.com/RichardQt/ClipboardX/releases/latest) · [Watch Full 50s Video (with Audio)](https://github.com/RichardQt/ClipboardX/releases/download/v0.1.0/clipboardx-promo-en-preview.mp4)

<br />

<img src="assets/screenshots/promo-en.gif" width="840" alt="ClipboardX Feature Reel" />

</div>

---

## Visual Showcase

| Dual-Pane Main Panel (Light) | Liquid Frosted Dock Capsule |
| :---: | :---: |
| ![Dual-Pane Main Panel](assets/screenshots/en-light-dual.png) | ![Liquid Frosted Dock Capsule](assets/screenshots/en-light-capsule.png) |

| Instant Search & Smart Color Preview | Image Preview & Offline Native OCR |
| :---: | :---: |
| ![Instant Search and Smart Color Preview](assets/screenshots/en-light-search-color.png) | ![Image Preview and Offline OCR](assets/screenshots/en-light-ocr.png) |

| Encrypted Vault & Real-World Low RAM | Night Mode Theme Included |
| :---: | :---: |
| ![Encrypted Vault and Low RAM](assets/screenshots/en-light-vault-ram.png) | ![Night Mode Theme](assets/screenshots/en-night-theme.png) |

---

## Core Features

- **Native Rust + GPUI Low Memory Footprint**: Pure native GPU-accelerated rendering with measured Private Working Set around **2.2 MB** in standby capsule mode and **< 20 MB** peak across active multi-window interactions.
- **Floating Panel ↔ Liquid Frosted Capsule & Custom Popup Position**: Automatically glides into a `38×58` edge-docked glass capsule on blur, pulses softly on every new copy, pops back on hover, and supports edge-snapping drag; choose between **Auto Edge**, **Follow Cursor**, or **Remember Last Position** when summoning, and press `Ctrl + \` for `180ms` dual (`680×420`) ↔ compact (`328×420`) morphing.
- **Desktop Stickers (Pin to Screen)**: Pin any screenshot, text/code snippet, file list, or color swatch onto your desktop in independent borderless always-on-top floating windows (`Ctrl + T`, right-click menu, or preview button); supports drag-anywhere, wheel zoom (`50%–250%`), `Ctrl + Wheel` opacity (`30%–100%`), one-click copy/OCR, and configurable double-click close & default opacity.
- **Global Proportional UI Scale & Custom Palette**: Customize global UI scaling (`90%–150%` in 5% steps) so window geometry, fonts, row heights, and spacing scale together cleanly on HiDPI displays; pick any custom `#HEX` **Panel Surface** and **Accent Color** (plus curated low-saturation presets) with automatic WCAG contrast protection and 4-level borderless tonal derivation.
- **Smart Hybrid Hotkey & Direct Paste**: `Alt + V` (`Cmd + Shift + V` on macOS, plus optional Windows `Win + V` override) taps to toggle and holds to peek with OS auto-repeat suppression; click or press `Enter` to paste straight into your previous window, or hit `Ctrl + 1~9` for instant top-9 paste.
- **Sub-Millisecond Search & Smart Previews**: Combines FTS5 full-text, Chinese Pinyin, fuzzy, regex (`/pattern/`), and prefix filters (`type:image`, `app:chrome`); renders dedicated previews for code, JSON, JWT, colors (WCAG / OKLCH), cleaned URLs, and offline native/plugin OCR (supports WinRT, macOS Vision, RapidOCR ONNX / PP-OCRv4 & custom offline packages).
- **Dual-DB Encryption, Account Vault & Ditto Migration**: Isolated `history.db` and `vault.db` secured with SQLCipher, OS keyring envelope keys, and `XChaCha20-Poly1305` blobs; supports `User → Tab → Pass → Enter` sequential auto-fill with automatic clipboard restoration, password-manager blacklisting, **Never Prune / Unlimited** retention, one-click read-only **Ditto (`Ditto.db`)** migration, `.cbx` encrypted backup, native Linux Wayland support, and 100% offline zero-telemetry operation.

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Alt + V` (`Cmd + Shift + V` on macOS) | Smart Hybrid summon / hide (tap to toggle, hold to peek) |
| `Ctrl + \` | `180ms` morph between `680×420` dual-pane and `328×420` compact view |
| `Ctrl + Alt + P` | Pause / resume clipboard monitoring |
| `Enter` / Left-Click | Direct paste into previous window (**Auto-Fill** in Vault) |
| `Shift + Enter` | Paste plain text (or password only in Vault) |
| `Ctrl + 1` – `Ctrl + 9` | Direct-paste item #1 – #9 immediately |
| `Ctrl + T` (`Cmd + T` on macOS) | Pin selected item to screen as an always-on-top desktop sticker |
| `Esc` | Clear search query, press again to collapse to capsule/tray (or close active sticker) |

---

## Download

Pre-built binaries are available on [GitHub Releases](https://github.com/RichardQt/ClipboardX/releases/latest):

| Platform | Package |
| :--- | :--- |
| **Windows (x86_64)** | `clipboardx-windows-x86_64-setup.exe` (Installer) · `clipboardx-windows-x86_64-portable.zip` (Portable) |
| **macOS (Apple Silicon)** | `clipboardx-macos-aarch64.dmg` · `clipboardx-macos-aarch64.zip` |
| **Linux (x86_64)** | `clipboardx-linux-x86_64.AppImage` · `clipboardx-linux-x86_64.tar.gz` |

> **macOS First Launch Note**: Release builds use ad-hoc signing (not Apple notarized). If macOS Gatekeeper blocks the downloaded app, run once after dragging `ClipboardX.app` into `/Applications`:
> ```bash
> xattr -dr com.apple.quarantine /Applications/ClipboardX.app
> ```

---

## Architecture

| Crate | Responsibility |
| :--- | :--- |
| `clipboardx-model` | Single source of truth for domain models, themes, layouts, shortcuts, config schema, and port traits |
| `clipboardx-core` | Business logic, content inspector, search engine, deduplication, and `.cbx` encrypted archive export/import |
| `clipboardx-storage` | SQLCipher dual-DB persistence, `XChaCha20-Poly1305` CAS blobs, thumbnails, and OS keyring integration |
| `clipboardx-platform` | Cross-platform clipboard watcher, privacy gate, dual-mode hotkey state machine, tray icon, and auto-fill |
| `clipboardx-ocr` | Native OS OCR providers and isolated child-process OCR plugin manager |
| `clipboardx-updater` | Optional Ed25519-signed and SHA-256-verified release updater |
| `clipboardx-app` | GPUI desktop application assembling shell, history, vault, settings, and theme systems |

---

## Build & Run

```bash
# Run the desktop application
cargo run -p clipboardx-app

# Run all workspace checks, linter, and tests
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## License

Licensed under the [MIT License](LICENSE-MIT).
