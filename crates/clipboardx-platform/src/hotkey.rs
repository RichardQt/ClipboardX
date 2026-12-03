#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use clipboardx_model::{HotkeyEventKind, HotkeyTriggerMode, PlatformError};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::ffi::hotkey_hook::WinHotkeyCaptureGuard;
#[cfg(target_os = "windows")]
use crate::ffi::hotkey_hook::WinHotkeyHook;

/// Standard Win32 virtual-key constants shared across hotkey parsing and hook/capture engines.
const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
#[cfg(any(target_os = "windows", test))]
const VK_SHIFT: u32 = 0x10;
#[cfg(any(target_os = "windows", test))]
const VK_CONTROL: u32 = 0x11;
#[cfg(any(target_os = "windows", test))]
const VK_MENU: u32 = 0x12;
#[cfg(any(target_os = "windows", test))]
const VK_CAPITAL: u32 = 0x14;
#[cfg(any(target_os = "windows", test))]
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_INSERT: u32 = 0x2D;
const VK_DELETE: u32 = 0x2E;
const VK_L: u32 = 0x4C;
#[cfg(any(target_os = "windows", test))]
const VK_LWIN: u32 = 0x5B;
#[cfg(any(target_os = "windows", test))]
const VK_RWIN: u32 = 0x5C;
#[cfg(any(target_os = "windows", test))]
const VK_F1: u32 = 0x70;
#[cfg(any(target_os = "windows", test))]
const VK_F12: u32 = 0x7B;
#[cfg(any(target_os = "windows", test))]
const VK_LSHIFT: u32 = 0xA0;
#[cfg(any(target_os = "windows", test))]
const VK_RSHIFT: u32 = 0xA1;
#[cfg(any(target_os = "windows", test))]
const VK_LCONTROL: u32 = 0xA2;
#[cfg(any(target_os = "windows", test))]
const VK_RCONTROL: u32 = 0xA3;
#[cfg(any(target_os = "windows", test))]
const VK_LMENU: u32 = 0xA4;
#[cfg(any(target_os = "windows", test))]
const VK_RMENU: u32 = 0xA5;
const VK_OEM_1: u32 = 0xBA;
const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_COMMA: u32 = 0xBC;
const VK_OEM_MINUS: u32 = 0xBD;
const VK_OEM_PERIOD: u32 = 0xBE;
const VK_OEM_2: u32 = 0xBF;
const VK_OEM_3: u32 = 0xC0;
const VK_OEM_4: u32 = 0xDB;
const VK_OEM_5: u32 = 0xDC;
const VK_OEM_6: u32 = 0xDD;
const VK_OEM_7: u32 = 0xDE;

/// Modifier bit-set shared across hotkey parsing, validation, and Windows hook engines.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl HotkeyModifiers {
    #[cfg(any(target_os = "windows", test))]
    pub const fn has_primary(self) -> bool {
        self.ctrl || self.alt || self.win
    }

    fn to_global_modifiers(self) -> Option<Modifiers> {
        let mut mods = Modifiers::empty();
        if self.ctrl {
            mods |= Modifiers::CONTROL;
        }
        if self.alt {
            mods |= Modifiers::ALT;
        }
        if self.shift {
            mods |= Modifiers::SHIFT;
        }
        if self.win {
            mods |= Modifiers::META;
        }
        if mods.is_empty() { None } else { Some(mods) }
    }
}

/// Canonical parsed representation of a hotkey string (SSOT across `global-hotkey` and hook).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: HotkeyModifiers,
    pub code: Code,
    pub vk: u32,
}

impl ParsedHotkey {
    pub fn to_global_hotkey(self) -> HotKey {
        HotKey::new(self.modifiers.to_global_modifiers(), self.code)
    }
}

/// One shortcut binding delegated to the Windows low-level keyboard hook.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HookBinding {
    pub event: HotkeyEventKind,
    pub modifiers: HotkeyModifiers,
    pub vk: u32,
}

/// Normalized keyboard event fed into pure-Rust hook/capture decision engines.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawKeyInput {
    pub vk: u32,
    pub is_key_down: bool,
    pub is_injected_self: bool,
    pub physical_mods: HotkeyModifiers,
}

/// Output of `HookDecisionEngine::process`.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HookDecision {
    pub suppress: bool,
    pub send_win_mask: bool,
    pub emit: Option<HotkeyEventKind>,
}

#[cfg(any(target_os = "windows", test))]
impl HookDecision {
    const PASS: Self = Self {
        suppress: false,
        send_win_mask: false,
        emit: None,
    };
}

/// Auto-repeat keydown events arrive every ~30-500ms while a key is physically held;
/// if a swallowed VK sees no event for > 1.2s its paired `KEYUP` was lost (e.g. UAC / lock
/// screen / elevated window focus switch) and must self-heal rather than permanently stick.
#[cfg(any(target_os = "windows", test))]
const SWALLOWED_VK_STALE_TIMEOUT: Duration = Duration::from_millis(1200);

/// Pure-Rust runtime hook state machine: matches overridden `Win+*` shortcuts, suppresses
/// auto-repeat and paired `KEYUP`, skips self-injected masks, and never blocks security keys.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone)]
pub(crate) struct HookDecisionEngine {
    bindings: Vec<HookBinding>,
    swallowed_vks: Vec<(u32, Instant)>,
}

#[cfg(any(target_os = "windows", test))]
impl HookDecisionEngine {
    pub(crate) fn new(bindings: Vec<HookBinding>) -> Self {
        Self {
            bindings,
            swallowed_vks: Vec::new(),
        }
    }

    pub(crate) fn process(&mut self, input: RawKeyInput) -> HookDecision {
        self.process_at(input, Instant::now())
    }

    pub(crate) fn process_at(&mut self, input: RawKeyInput, now: Instant) -> HookDecision {
        if input.is_injected_self {
            return HookDecision::PASS;
        }

        if is_reserved_system_key(input.physical_mods, input.vk) {
            return HookDecision::PASS;
        }

        if !input.is_key_down {
            if let Some(pos) = self.swallowed_vks.iter().position(|&(vk, _)| vk == input.vk) {
                self.swallowed_vks.swap_remove(pos);
                return HookDecision {
                    suppress: true,
                    send_win_mask: false,
                    emit: None,
                };
            }
            return HookDecision::PASS;
        }

        if is_modifier_vk(input.vk) {
            // Prune any stale swallowed entries whose KEYUP was lost during UAC/lock/elevated switch.
            self.swallowed_vks
                .retain(|&(_, ts)| now.saturating_duration_since(ts) < SWALLOWED_VK_STALE_TIMEOUT);
            return HookDecision::PASS;
        }

        let Some(binding) = self
            .bindings
            .iter()
            .find(|b| b.vk == input.vk && b.modifiers == input.physical_mods)
        else {
            return HookDecision::PASS;
        };

        if let Some((_, last_ts)) = self.swallowed_vks.iter_mut().find(|(vk, _)| *vk == input.vk) {
            if now.saturating_duration_since(*last_ts) < SWALLOWED_VK_STALE_TIMEOUT {
                // Suppress OS auto-repeat while the user holds the shortcut key down.
                *last_ts = now;
                return HookDecision {
                    suppress: true,
                    send_win_mask: false,
                    emit: None,
                };
            }
            // Stale entry whose KEYUP was lost: treat this as a fresh trigger and refresh timestamp.
            *last_ts = now;
            return HookDecision {
                suppress: true,
                send_win_mask: binding.modifiers.win,
                emit: Some(binding.event),
            };
        }

        self.swallowed_vks.push((input.vk, now));
        HookDecision {
            suppress: true,
            send_win_mask: binding.modifiers.win,
            emit: Some(binding.event),
        }
    }
}

/// Events emitted by the short-lived Settings hotkey capture guard on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedHotkeyEvent {
    Cancelled,
    MissingModifier,
    ReservedBlocked(String),
    Unsupported(String),
    Captured(String),
}

/// Output of `CaptureDecisionEngine::process`.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureDecision {
    pub suppress: bool,
    pub send_win_mask: bool,
    pub event: Option<CapturedHotkeyEvent>,
}

#[cfg(any(target_os = "windows", test))]
impl CaptureDecision {
    const PASS: Self = Self {
        suppress: false,
        send_win_mask: false,
        event: None,
    };
}

/// Pure-Rust recording state machine used while capturing a custom shortcut in Settings.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default, Clone)]
pub(crate) struct CaptureDecisionEngine {
    swallowed_vks: Vec<u32>,
}

#[cfg(any(target_os = "windows", test))]
impl CaptureDecisionEngine {
    pub(crate) fn new() -> Self {
        Self {
            swallowed_vks: Vec::new(),
        }
    }

    pub(crate) fn process(&mut self, input: RawKeyInput) -> CaptureDecision {
        if input.is_injected_self {
            return CaptureDecision::PASS;
        }

        if !input.is_key_down {
            if let Some(pos) = self.swallowed_vks.iter().position(|&vk| vk == input.vk) {
                self.swallowed_vks.swap_remove(pos);
                return CaptureDecision {
                    suppress: true,
                    send_win_mask: false,
                    event: None,
                };
            }
            return CaptureDecision::PASS;
        }

        if is_modifier_vk(input.vk) {
            return CaptureDecision::PASS;
        }

        if is_reserved_system_key(input.physical_mods, input.vk) {
            let key_label = vk_to_canonical_key(input.vk).unwrap_or("Key");
            let spec = format_canonical_hotkey(input.physical_mods, key_label);
            // Never swallow Windows security keys (Win+L / Ctrl+Alt+Delete).
            return CaptureDecision {
                suppress: false,
                send_win_mask: false,
                event: Some(CapturedHotkeyEvent::ReservedBlocked(spec)),
            };
        }

        if self.swallowed_vks.contains(&input.vk) {
            return CaptureDecision {
                suppress: true,
                send_win_mask: false,
                event: None,
            };
        }

        self.swallowed_vks.push(input.vk);

        if input.vk == VK_ESCAPE {
            return CaptureDecision {
                suppress: true,
                send_win_mask: input.physical_mods.win,
                event: Some(CapturedHotkeyEvent::Cancelled),
            };
        }

        let Some(canonical_key) = vk_to_canonical_key(input.vk) else {
            return CaptureDecision {
                suppress: true,
                send_win_mask: input.physical_mods.win,
                event: Some(CapturedHotkeyEvent::Unsupported(format!(
                    "VK_0x{:02X}",
                    input.vk
                ))),
            };
        };

        let is_fn_key = (VK_F1..=VK_F12).contains(&input.vk);
        if !input.physical_mods.has_primary() && !is_fn_key {
            return CaptureDecision {
                suppress: true,
                send_win_mask: false,
                event: Some(CapturedHotkeyEvent::MissingModifier),
            };
        }

        let spec = format_canonical_hotkey(input.physical_mods, canonical_key);
        CaptureDecision {
            suppress: true,
            send_win_mask: input.physical_mods.win,
            event: Some(CapturedHotkeyEvent::Captured(spec)),
        }
    }
}

/// RAII guard for short-lived Windows hotkey recording capture in Settings.
/// Dropping the guard immediately unhooks `WH_KEYBOARD_LL` and joins its worker thread.
pub struct HotkeyCaptureGuard {
    inner: WinHotkeyCaptureGuard,
}

impl HotkeyCaptureGuard {
    /// Non-blocking poll for captured shortcut events.
    pub fn try_recv(&self) -> Option<CapturedHotkeyEvent> {
        self.inner.try_recv()
    }
}

/// Starts a short-lived OS hotkey capture hook on Windows (`Ok(None)` on macOS/Linux).
pub fn start_hotkey_capture() -> Result<Option<HotkeyCaptureGuard>, PlatformError> {
    WinHotkeyCaptureGuard::start().map(|opt| opt.map(|inner| HotkeyCaptureGuard { inner }))
}

/// Manages registration and translation of OS global hotkeys, with on-demand Windows
/// `WH_KEYBOARD_LL` fallback exclusively for OS-claimed `Win+*` combinations.
pub struct HotkeyService {
    manager: GlobalHotKeyManager,
    toggle_id: u32,
    compact_id: u32,
    pause_id: u32,
    registered: Vec<HotKey>,
    #[cfg(target_os = "windows")]
    hook: Option<WinHotkeyHook>,
}

impl HotkeyService {
    pub fn register(
        toggle_spec: &str,
        compact_spec: &str,
        pause_spec: &str,
    ) -> Result<Self, PlatformError> {
        Self::register_inner(toggle_spec, compact_spec, pause_spec, None)
    }

    /// Registers all three global hotkeys while strictly enforcing availability only for
    /// `required_slot` (the slot currently being edited by the user). Unchanged slots that
    /// conflict with another OS application are skipped with a warning instead of rolling back
    /// the newly edited shortcut (e.g. setting `Win+V` must not fail when `Ctrl+Alt+P` is taken).
    pub fn register_for_slot(
        toggle_spec: &str,
        compact_spec: &str,
        pause_spec: &str,
        required_slot: HotkeyEventKind,
    ) -> Result<Self, PlatformError> {
        Self::register_inner(toggle_spec, compact_spec, pause_spec, Some(required_slot))
    }

    /// Returns `true` when at least one `Win+*` slot is currently served via the Windows
    /// low-level keyboard hook instead of `RegisterHotKey`.
    pub const fn is_system_hook_active(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.hook.is_some()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    fn register_inner(
        toggle_spec: &str,
        compact_spec: &str,
        pause_spec: &str,
        required_slot: Option<HotkeyEventKind>,
    ) -> Result<Self, PlatformError> {
        let toggle_parsed = parse_hotkey_spec(toggle_spec)?;
        let compact_parsed = parse_hotkey_spec(compact_spec)?;
        let pause_parsed = parse_hotkey_spec(pause_spec)?;

        validate_hotkey_policy(toggle_spec, &toggle_parsed)?;
        validate_hotkey_policy(compact_spec, &compact_parsed)?;
        validate_hotkey_policy(pause_spec, &pause_parsed)?;

        let toggle_hk = toggle_parsed.to_global_hotkey();
        let compact_hk = compact_parsed.to_global_hotkey();
        let pause_hk = pause_parsed.to_global_hotkey();

        if toggle_hk.id() == compact_hk.id()
            || toggle_hk.id() == pause_hk.id()
            || compact_hk.id() == pause_hk.id()
        {
            return Err(PlatformError::Hotkey(
                "duplicate shortcut assigned to multiple actions".to_owned(),
            ));
        }

        let manager = GlobalHotKeyManager::new()
            .map_err(|err| PlatformError::Hotkey(format!("init hotkey manager failed: {err}")))?;

        let mut registered = Vec::with_capacity(3);
        #[cfg(target_os = "windows")]
        let mut hook_bindings = Vec::new();

        let slots = [
            (
                toggle_spec,
                toggle_parsed,
                toggle_hk,
                HotkeyEventKind::TogglePanelPressed,
            ),
            (
                compact_spec,
                compact_parsed,
                compact_hk,
                HotkeyEventKind::ToggleCompactPressed,
            ),
            (
                pause_spec,
                pause_parsed,
                pause_hk,
                HotkeyEventKind::TogglePausePressed,
            ),
        ];

        for (spec, parsed, hk, event) in slots {
            let required = required_slot == Some(event);
            match manager.register(hk) {
                Ok(()) => registered.push(hk),
                Err(err) => {
                    #[cfg(target_os = "windows")]
                    if can_fallback_to_windows_hook(&parsed) {
                        hook_bindings.push(HookBinding {
                            event,
                            modifiers: parsed.modifiers,
                            vk: parsed.vk,
                        });
                        continue;
                    }
                    #[cfg(not(target_os = "windows"))]
                    let _ = (parsed, event);
                    if required {
                        let _ = manager.unregister_all(&registered);
                        return Err(PlatformError::Hotkey(format!(
                            "register {spec} failed: {err}"
                        )));
                    }
                    tracing::warn!(
                        shortcut = spec,
                        error = %err,
                        "secondary global hotkey already claimed by another app; skipping slot"
                    );
                }
            }
        }

        #[cfg(target_os = "windows")]
        let hook = if hook_bindings.is_empty() {
            None
        } else {
            match WinHotkeyHook::start(hook_bindings) {
                Ok(h) => Some(h),
                Err(err) => {
                    let _ = manager.unregister_all(&registered);
                    return Err(err);
                }
            }
        };

        Ok(Self {
            manager,
            toggle_id: toggle_hk.id(),
            compact_id: compact_hk.id(),
            pause_id: pause_hk.id(),
            registered,
            #[cfg(target_os = "windows")]
            hook,
        })
    }

    /// Non-blocking poll for global hotkey events matching registered actions.
    pub fn poll_event(&self) -> Option<HotkeyEventKind> {
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            if ev.state != HotKeyState::Pressed {
                continue;
            }
            if ev.id == self.toggle_id {
                return Some(HotkeyEventKind::TogglePanelPressed);
            }
            if ev.id == self.compact_id {
                return Some(HotkeyEventKind::ToggleCompactPressed);
            }
            if ev.id == self.pause_id {
                return Some(HotkeyEventKind::TogglePausePressed);
            }
        }
        #[cfg(target_os = "windows")]
        {
            self.hook.as_ref().and_then(WinHotkeyHook::try_recv)
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }
}

impl Drop for HotkeyService {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.hook = None;
        }
        let _ = self.manager.unregister_all(&self.registered);
    }
}

#[cfg(target_os = "windows")]
const fn can_fallback_to_windows_hook(parsed: &ParsedHotkey) -> bool {
    parsed.modifiers.win && !is_reserved_system_key(parsed.modifiers, parsed.vk)
}

/// Pure state machine driving `Toggle`, `HoldToPeek`, and `SmartHybrid` window visibility.
#[derive(Debug, Clone)]
pub struct HotkeyTriggerStateMachine {
    visible: bool,
    pressed_at: Option<Instant>,
    hold_session_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerOutcome {
    None,
    Show,
    Hide,
}

impl Default for HotkeyTriggerStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyTriggerStateMachine {
    pub const fn new() -> Self {
        Self {
            visible: false,
            pressed_at: None,
            hold_session_active: false,
        }
    }

    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    pub const fn needs_modifier_polling(&self) -> bool {
        self.visible && self.hold_session_active
    }

    /// Handles global hotkey press according to the configured trigger mode.
    pub fn on_hotkey_pressed(&mut self, mode: HotkeyTriggerMode, now: Instant) -> TriggerOutcome {
        if self.visible {
            // Suppress OS auto-repeat `WM_HOTKEY` events emitted while the user is still holding
            // the same shortcut combination during a HoldToPeek / SmartHybrid gesture.
            if self.hold_session_active {
                return TriggerOutcome::None;
            }
            self.visible = false;
            self.pressed_at = None;
            self.hold_session_active = false;
            return TriggerOutcome::Hide;
        }

        self.visible = true;
        self.pressed_at = Some(now);
        self.hold_session_active = matches!(
            mode,
            HotkeyTriggerMode::HoldToPeek | HotkeyTriggerMode::SmartHybrid
        );
        TriggerOutcome::Show
    }

    /// Polled periodically only while visible in Hold/SmartHybrid mode;
    /// returns `TriggerOutcome::Hide` when the user releases the modifier after holding.
    pub fn on_modifier_tick(
        &mut self,
        mode: HotkeyTriggerMode,
        modifier_still_held: bool,
        hold_threshold_ms: u64,
        now: Instant,
    ) -> TriggerOutcome {
        if !self.visible || !self.hold_session_active {
            return TriggerOutcome::None;
        }

        if modifier_still_held {
            return TriggerOutcome::None;
        }

        match mode {
            HotkeyTriggerMode::Toggle => {
                self.hold_session_active = false;
                TriggerOutcome::None
            }
            HotkeyTriggerMode::HoldToPeek => {
                self.visible = false;
                self.hold_session_active = false;
                self.pressed_at = None;
                TriggerOutcome::Hide
            }
            HotkeyTriggerMode::SmartHybrid => {
                let held_ms = self
                    .pressed_at
                    .map(|t| now.saturating_duration_since(t).as_millis() as u64)
                    .unwrap_or(0);
                self.hold_session_active = false;
                if held_ms >= hold_threshold_ms {
                    // Long hold: hide immediately upon release.
                    self.visible = false;
                    self.pressed_at = None;
                    TriggerOutcome::Hide
                } else {
                    // Quick tap (< 260ms): promote to persistent toggle mode.
                    TriggerOutcome::None
                }
            }
        }
    }

    /// Called when the window is hidden explicitly (Esc / paste / focus loss).
    pub fn mark_hidden(&mut self) {
        self.visible = false;
        self.pressed_at = None;
        self.hold_session_active = false;
    }

    /// Marks the panel as visible when opened via startup, tray icon, capsule click, or IPC wake,
    /// without disturbing an active hotkey hold-to-peek session.
    pub fn mark_shown(&mut self) {
        self.visible = true;
    }

    /// Re-anchors the hold timer after synchronous panel opening completes so window creation /
    /// swap-in latency is never miscounted as a user long-hold that hides a freshly shown panel.
    pub fn refresh_hold_timer(&mut self, now: Instant) {
        if self.visible && self.hold_session_active {
            self.pressed_at = Some(now);
        }
    }

    /// Promotes an active `SmartHybrid` hold session directly to persistent visible mode when the
    /// quick tap already completed before the polling tick ran.
    pub fn clear_hold_session(&mut self) {
        self.hold_session_active = false;
        self.pressed_at = None;
    }
}

/// Returns `true` if the shortcut string represents a Windows security-reserved combination
/// (`Win+L` or `Ctrl+Alt+Delete`) that must never be overridden.
pub fn is_reserved_system_hotkey(spec: &str) -> bool {
    parse_hotkey_spec(spec)
        .map(|parsed| is_reserved_system_key(parsed.modifiers, parsed.vk))
        .unwrap_or(false)
}

pub(crate) const fn is_reserved_system_key(mods: HotkeyModifiers, vk: u32) -> bool {
    (mods.win && vk == VK_L) || (mods.ctrl && mods.alt && vk == VK_DELETE)
}

#[cfg(any(target_os = "windows", test))]
const fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_CAPITAL
            | VK_LWIN
            | VK_RWIN
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
    )
}

/// Validates that a parsed shortcut is permitted under ClipboardX safety policy.
pub fn validate_hotkey_policy(spec: &str, parsed: &ParsedHotkey) -> Result<(), PlatformError> {
    if is_reserved_system_key(parsed.modifiers, parsed.vk) {
        return Err(PlatformError::Hotkey(format!(
            "reserved system security shortcut '{spec}' cannot be overridden"
        )));
    }
    Ok(())
}

/// Parses human-readable shortcut strings such as `"Alt+V"`, `"Win+E"`, `"Ctrl+\\"`, `"Cmd+Shift+V"`.
pub fn parse_hotkey_spec(spec: &str) -> Result<ParsedHotkey, PlatformError> {
    let mut modifiers = HotkeyModifiers::default();
    let mut key_code: Option<(Code, u32)> = None;

    for raw in spec.split('+') {
        let token = raw.trim();
        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => modifiers.ctrl = true,
            "ALT" | "OPTION" => modifiers.alt = true,
            "SHIFT" => modifiers.shift = true,
            "CMD" | "META" | "SUPER" | "WIN" => modifiers.win = true,
            _ => {
                key_code = Some(parse_key_code_and_vk(&upper).ok_or_else(|| {
                    PlatformError::Hotkey(format!("unsupported key '{token}' in '{spec}'"))
                })?);
            }
        }
    }

    let (code, vk) =
        key_code.ok_or_else(|| PlatformError::Hotkey(format!("missing key code in '{spec}'")))?;
    Ok(ParsedHotkey {
        modifiers,
        code,
        vk,
    })
}

/// Parses a shortcut string directly into a `global_hotkey::hotkey::HotKey`.
pub fn parse_hotkey(spec: &str) -> Result<HotKey, PlatformError> {
    parse_hotkey_spec(spec).map(ParsedHotkey::to_global_hotkey)
}

#[cfg(any(target_os = "windows", test))]
fn format_canonical_hotkey(mods: HotkeyModifiers, canonical_key: &str) -> String {
    let mut parts = Vec::with_capacity(5);
    if mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if mods.win {
        parts.push(if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Win"
        });
    }
    parts.push(canonical_key);
    parts.join("+")
}

fn parse_key_code_and_vk(upper: &str) -> Option<(Code, u32)> {
    match upper {
        "A" => Some((Code::KeyA, 0x41)),
        "B" => Some((Code::KeyB, 0x42)),
        "C" => Some((Code::KeyC, 0x43)),
        "D" => Some((Code::KeyD, 0x44)),
        "E" => Some((Code::KeyE, 0x45)),
        "F" => Some((Code::KeyF, 0x46)),
        "G" => Some((Code::KeyG, 0x47)),
        "H" => Some((Code::KeyH, 0x48)),
        "I" => Some((Code::KeyI, 0x49)),
        "J" => Some((Code::KeyJ, 0x4A)),
        "K" => Some((Code::KeyK, 0x4B)),
        "L" => Some((Code::KeyL, 0x4C)),
        "M" => Some((Code::KeyM, 0x4D)),
        "N" => Some((Code::KeyN, 0x4E)),
        "O" => Some((Code::KeyO, 0x4F)),
        "P" => Some((Code::KeyP, 0x50)),
        "Q" => Some((Code::KeyQ, 0x51)),
        "R" => Some((Code::KeyR, 0x52)),
        "S" => Some((Code::KeyS, 0x53)),
        "T" => Some((Code::KeyT, 0x54)),
        "U" => Some((Code::KeyU, 0x55)),
        "V" => Some((Code::KeyV, 0x56)),
        "W" => Some((Code::KeyW, 0x57)),
        "X" => Some((Code::KeyX, 0x58)),
        "Y" => Some((Code::KeyY, 0x59)),
        "Z" => Some((Code::KeyZ, 0x5A)),
        "0" | "DIGIT0" => Some((Code::Digit0, 0x30)),
        "1" | "DIGIT1" => Some((Code::Digit1, 0x31)),
        "2" | "DIGIT2" => Some((Code::Digit2, 0x32)),
        "3" | "DIGIT3" => Some((Code::Digit3, 0x33)),
        "4" | "DIGIT4" => Some((Code::Digit4, 0x34)),
        "5" | "DIGIT5" => Some((Code::Digit5, 0x35)),
        "6" | "DIGIT6" => Some((Code::Digit6, 0x36)),
        "7" | "DIGIT7" => Some((Code::Digit7, 0x37)),
        "8" | "DIGIT8" => Some((Code::Digit8, 0x38)),
        "9" | "DIGIT9" => Some((Code::Digit9, 0x39)),
        "F1" => Some((Code::F1, 0x70)),
        "F2" => Some((Code::F2, 0x71)),
        "F3" => Some((Code::F3, 0x72)),
        "F4" => Some((Code::F4, 0x73)),
        "F5" => Some((Code::F5, 0x74)),
        "F6" => Some((Code::F6, 0x75)),
        "F7" => Some((Code::F7, 0x76)),
        "F8" => Some((Code::F8, 0x77)),
        "F9" => Some((Code::F9, 0x78)),
        "F10" => Some((Code::F10, 0x79)),
        "F11" => Some((Code::F11, 0x7A)),
        "F12" => Some((Code::F12, 0x7B)),
        "SPACE" => Some((Code::Space, VK_SPACE)),
        "TAB" => Some((Code::Tab, VK_TAB)),
        "ENTER" | "RETURN" => Some((Code::Enter, VK_RETURN)),
        "BACKSPACE" => Some((Code::Backspace, VK_BACK)),
        "INSERT" => Some((Code::Insert, VK_INSERT)),
        "DELETE" => Some((Code::Delete, VK_DELETE)),
        "HOME" => Some((Code::Home, VK_HOME)),
        "END" => Some((Code::End, VK_END)),
        "PAGEUP" => Some((Code::PageUp, VK_PRIOR)),
        "PAGEDOWN" => Some((Code::PageDown, VK_NEXT)),
        "UP" | "ARROWUP" => Some((Code::ArrowUp, VK_UP)),
        "DOWN" | "ARROWDOWN" => Some((Code::ArrowDown, VK_DOWN)),
        "LEFT" | "ARROWLEFT" => Some((Code::ArrowLeft, VK_LEFT)),
        "RIGHT" | "ARROWRIGHT" => Some((Code::ArrowRight, VK_RIGHT)),
        "\\" | "BACKSLASH" => Some((Code::Backslash, VK_OEM_5)),
        "`" | "BACKQUOTE" => Some((Code::Backquote, VK_OEM_3)),
        "-" | "MINUS" => Some((Code::Minus, VK_OEM_MINUS)),
        "=" | "EQUAL" => Some((Code::Equal, VK_OEM_PLUS)),
        "[" | "BRACKETLEFT" => Some((Code::BracketLeft, VK_OEM_4)),
        "]" | "BRACKETRIGHT" => Some((Code::BracketRight, VK_OEM_6)),
        ";" | "SEMICOLON" => Some((Code::Semicolon, VK_OEM_1)),
        "'" | "QUOTE" => Some((Code::Quote, VK_OEM_7)),
        "," | "COMMA" => Some((Code::Comma, VK_OEM_COMMA)),
        "." | "PERIOD" => Some((Code::Period, VK_OEM_PERIOD)),
        "/" | "SLASH" => Some((Code::Slash, VK_OEM_2)),
        _ => None,
    }
}

#[cfg(any(target_os = "windows", test))]
fn vk_to_canonical_key(vk: u32) -> Option<&'static str> {
    match vk {
        0x41 => Some("A"),
        0x42 => Some("B"),
        0x43 => Some("C"),
        0x44 => Some("D"),
        0x45 => Some("E"),
        0x46 => Some("F"),
        0x47 => Some("G"),
        0x48 => Some("H"),
        0x49 => Some("I"),
        0x4A => Some("J"),
        0x4B => Some("K"),
        0x4C => Some("L"),
        0x4D => Some("M"),
        0x4E => Some("N"),
        0x4F => Some("O"),
        0x50 => Some("P"),
        0x51 => Some("Q"),
        0x52 => Some("R"),
        0x53 => Some("S"),
        0x54 => Some("T"),
        0x55 => Some("U"),
        0x56 => Some("V"),
        0x57 => Some("W"),
        0x58 => Some("X"),
        0x59 => Some("Y"),
        0x5A => Some("Z"),
        0x30 => Some("0"),
        0x31 => Some("1"),
        0x32 => Some("2"),
        0x33 => Some("3"),
        0x34 => Some("4"),
        0x35 => Some("5"),
        0x36 => Some("6"),
        0x37 => Some("7"),
        0x38 => Some("8"),
        0x39 => Some("9"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        VK_SPACE => Some("Space"),
        VK_TAB => Some("Tab"),
        VK_RETURN => Some("Enter"),
        VK_BACK => Some("Backspace"),
        VK_INSERT => Some("Insert"),
        VK_DELETE => Some("Delete"),
        VK_HOME => Some("Home"),
        VK_END => Some("End"),
        VK_PRIOR => Some("PageUp"),
        VK_NEXT => Some("PageDown"),
        VK_UP => Some("Up"),
        VK_DOWN => Some("Down"),
        VK_LEFT => Some("Left"),
        VK_RIGHT => Some("Right"),
        VK_OEM_5 => Some("\\"),
        VK_OEM_3 => Some("`"),
        VK_OEM_MINUS => Some("-"),
        VK_OEM_PLUS => Some("="),
        VK_OEM_4 => Some("["),
        VK_OEM_6 => Some("]"),
        VK_OEM_1 => Some(";"),
        VK_OEM_7 => Some("'"),
        VK_OEM_COMMA => Some(","),
        VK_OEM_PERIOD => Some("."),
        VK_OEM_2 => Some("/"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const WIN_ONLY: HotkeyModifiers = HotkeyModifiers {
        ctrl: false,
        alt: false,
        shift: false,
        win: true,
    };

    const NO_MODS: HotkeyModifiers = HotkeyModifiers {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    };

    #[test]
    fn parses_default_and_extended_shortcuts() {
        assert!(parse_hotkey("Alt+V").is_ok());
        assert!(parse_hotkey("Win+E").is_ok());
        assert!(parse_hotkey("Win+V").is_ok());
        assert!(parse_hotkey("Ctrl+\\").is_ok());
        assert!(parse_hotkey("Ctrl+Alt+P").is_ok());
        assert!(parse_hotkey("Cmd+Shift+V").is_ok());
        assert!(parse_hotkey("Ctrl+Shift+1").is_ok());
        assert!(parse_hotkey("Alt+F8").is_ok());
        assert!(parse_hotkey("Ctrl+Shift+;").is_ok());
        assert!(parse_hotkey("Alt+Insert").is_ok());
        assert!(parse_hotkey("Ctrl+PageDown").is_ok());

        let win_e = parse_hotkey_spec("Win+E");
        assert!(win_e.is_ok());
        if let Ok(parsed) = win_e {
            assert_eq!(parsed.modifiers, WIN_ONLY);
            assert_eq!(parsed.vk, 0x45);
            assert_eq!(parsed.code, Code::KeyE);
        }
    }

    #[test]
    fn policy_rejects_security_reserved_keys_and_allows_win_e() {
        assert!(is_reserved_system_hotkey("Win+L"));
        assert!(is_reserved_system_hotkey("Ctrl+Win+L"));
        assert!(is_reserved_system_hotkey("Shift+Win+L"));
        assert!(is_reserved_system_hotkey("Ctrl+Alt+Delete"));

        assert!(!is_reserved_system_hotkey("Win+E"));
        assert!(!is_reserved_system_hotkey("Win+V"));
        assert!(!is_reserved_system_hotkey("Alt+V"));
        assert!(!is_reserved_system_hotkey("Ctrl+Alt+P"));

        if let Ok(parsed) = parse_hotkey_spec("Win+L") {
            assert!(validate_hotkey_policy("Win+L", &parsed).is_err());
        }
        if let Ok(parsed) = parse_hotkey_spec("Win+E") {
            assert!(validate_hotkey_policy("Win+E", &parsed).is_ok());
        }
    }

    #[test]
    fn hook_engine_suppresses_win_e_repeat_and_keyup_with_start_menu_mask() {
        let mut engine = HookDecisionEngine::new(vec![HookBinding {
            event: HotkeyEventKind::TogglePanelPressed,
            modifiers: WIN_ONLY,
            vk: 0x45, // E
        }]);

        // Initial Win+E keydown -> suppress, inject Start-menu mask, emit TogglePanelPressed.
        let d1 = engine.process(RawKeyInput {
            vk: 0x45,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        assert_eq!(
            d1,
            HookDecision {
                suppress: true,
                send_win_mask: true,
                emit: Some(HotkeyEventKind::TogglePanelPressed),
            }
        );

        // Held auto-repeat -> suppress, no duplicate event, no extra mask.
        let d2 = engine.process(RawKeyInput {
            vk: 0x45,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        assert_eq!(
            d2,
            HookDecision {
                suppress: true,
                send_win_mask: false,
                emit: None,
            }
        );

        // Self-injected mask keyup -> pass straight through.
        let d_mask = engine.process(RawKeyInput {
            vk: 0xE8,
            is_key_down: false,
            is_injected_self: true,
            physical_mods: WIN_ONLY,
        });
        assert_eq!(d_mask, HookDecision::PASS);

        // Paired E keyup -> suppress and clear swallowed state.
        let d3 = engine.process(RawKeyInput {
            vk: 0x45,
            is_key_down: false,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        assert_eq!(
            d3,
            HookDecision {
                suppress: true,
                send_win_mask: false,
                emit: None,
            }
        );

        // Unbound Win+R -> pass through to Windows.
        let d_other = engine.process(RawKeyInput {
            vk: 0x52, // R
            is_key_down: true,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        assert_eq!(d_other, HookDecision::PASS);

        // Bare E after modifiers released (e.g. post-UAC) -> never stuck, passes through.
        let d_bare = engine.process(RawKeyInput {
            vk: 0x45,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: NO_MODS,
        });
        assert_eq!(d_bare, HookDecision::PASS);

        // Security key Win+L -> always passes through.
        let d_lock = engine.process(RawKeyInput {
            vk: VK_L,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        assert_eq!(d_lock, HookDecision::PASS);
    }

    #[test]
    fn capture_engine_handles_win_e_escape_missing_modifier_and_reserved_keys() {
        let mut engine = CaptureDecisionEngine::new();

        // Modifier-only press passes through while waiting for main key.
        assert_eq!(
            engine.process(RawKeyInput {
                vk: VK_LWIN,
                is_key_down: true,
                is_injected_self: false,
                physical_mods: WIN_ONLY,
            }),
            CaptureDecision::PASS
        );

        // Win+E is captured, suppressed, and triggers Start-menu mask.
        let cap = engine.process(RawKeyInput {
            vk: 0x45,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        let expected_spec = if cfg!(target_os = "macos") {
            "Cmd+E".to_owned()
        } else {
            "Win+E".to_owned()
        };
        assert_eq!(
            cap,
            CaptureDecision {
                suppress: true,
                send_win_mask: true,
                event: Some(CapturedHotkeyEvent::Captured(expected_spec)),
            }
        );

        // Paired keyup is swallowed silently.
        assert_eq!(
            engine.process(RawKeyInput {
                vk: 0x45,
                is_key_down: false,
                is_injected_self: false,
                physical_mods: WIN_ONLY,
            }),
            CaptureDecision {
                suppress: true,
                send_win_mask: false,
                event: None,
            }
        );

        // Win+L is reported as reserved and NEVER suppressed.
        let lock = engine.process(RawKeyInput {
            vk: VK_L,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: WIN_ONLY,
        });
        assert!(!lock.suppress);
        assert!(matches!(
            lock.event,
            Some(CapturedHotkeyEvent::ReservedBlocked(_))
        ));

        // Bare letter requires a primary modifier.
        let bare = engine.process(RawKeyInput {
            vk: 0x56, // V
            is_key_down: true,
            is_injected_self: false,
            physical_mods: NO_MODS,
        });
        assert_eq!(
            bare,
            CaptureDecision {
                suppress: true,
                send_win_mask: false,
                event: Some(CapturedHotkeyEvent::MissingModifier),
            }
        );

        // Esc cancels recording cleanly.
        let esc = engine.process(RawKeyInput {
            vk: VK_ESCAPE,
            is_key_down: true,
            is_injected_self: false,
            physical_mods: NO_MODS,
        });
        assert_eq!(
            esc,
            CaptureDecision {
                suppress: true,
                send_win_mask: false,
                event: Some(CapturedHotkeyEvent::Cancelled),
            }
        );
    }

    #[test]
    fn smart_hybrid_distinguishes_quick_tap_and_long_hold() {
        let mut sm = HotkeyTriggerStateMachine::new();
        let t0 = Instant::now();

        // Quick tap: press then release after 100ms -> stays visible.
        assert_eq!(
            sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t0),
            TriggerOutcome::Show
        );
        assert_eq!(
            sm.on_modifier_tick(
                HotkeyTriggerMode::SmartHybrid,
                false,
                260,
                t0 + Duration::from_millis(100)
            ),
            TriggerOutcome::None
        );
        assert!(sm.is_visible());

        // Second tap toggles off.
        assert_eq!(
            sm.on_hotkey_pressed(
                HotkeyTriggerMode::SmartHybrid,
                t0 + Duration::from_millis(300)
            ),
            TriggerOutcome::Hide
        );
        assert!(!sm.is_visible());

        // Long hold (>= 260ms): hides as soon as modifier is released.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t1),
            TriggerOutcome::Show
        );
        assert_eq!(
            sm.on_modifier_tick(
                HotkeyTriggerMode::SmartHybrid,
                true,
                260,
                t1 + Duration::from_millis(300)
            ),
            TriggerOutcome::None
        );
        assert_eq!(
            sm.on_modifier_tick(
                HotkeyTriggerMode::SmartHybrid,
                false,
                260,
                t1 + Duration::from_millis(400)
            ),
            TriggerOutcome::Hide
        );
        assert!(!sm.is_visible());
    }

    #[test]
    fn mark_shown_allows_first_hotkey_press_to_hide_startup_panel() {
        let mut sm = HotkeyTriggerStateMachine::new();
        sm.mark_shown();
        assert!(sm.is_visible());
        assert!(!sm.needs_modifier_polling());
        assert_eq!(
            sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, Instant::now()),
            TriggerOutcome::Hide
        );
        assert!(!sm.is_visible());
    }

    #[test]
    fn smart_hybrid_suppresses_os_auto_repeat_hotkey_during_hold() {
        let mut sm = HotkeyTriggerStateMachine::new();
        let t0 = Instant::now();
        assert_eq!(
            sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t0),
            TriggerOutcome::Show
        );
        // OS auto-repeat fires another Pressed at +500ms while keys are still held -> must be ignored.
        assert_eq!(
            sm.on_hotkey_pressed(
                HotkeyTriggerMode::SmartHybrid,
                t0 + Duration::from_millis(500)
            ),
            TriggerOutcome::None
        );
        assert!(sm.is_visible());
        assert!(sm.needs_modifier_polling());

        // Releasing all keys after long hold cleanly hides the panel.
        assert_eq!(
            sm.on_modifier_tick(
                HotkeyTriggerMode::SmartHybrid,
                false,
                260,
                t0 + Duration::from_millis(620)
            ),
            TriggerOutcome::Hide
        );
        assert!(!sm.is_visible());
    }

    #[test]
    fn smart_hybrid_refresh_hold_timer_prevents_slow_window_open_from_self_hiding() {
        let mut sm = HotkeyTriggerStateMachine::new();
        let t0 = Instant::now();
        assert_eq!(
            sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t0),
            TriggerOutcome::Show
        );
        // Simulate a 320ms synchronous cold open_window stall exceeding hold_threshold_ms (260ms).
        let after_open = t0 + Duration::from_millis(320);
        sm.refresh_hold_timer(after_open);
        // Next poll 32ms later sees keys already released -> must keep panel open, not hide it.
        assert_eq!(
            sm.on_modifier_tick(
                HotkeyTriggerMode::SmartHybrid,
                false,
                260,
                after_open + Duration::from_millis(32)
            ),
            TriggerOutcome::None
        );
        assert!(sm.is_visible());
    }

    #[test]
    fn hook_engine_self_heals_stale_swallowed_vk_after_lost_keyup() {
        let mut engine = HookDecisionEngine::new(vec![HookBinding {
            event: HotkeyEventKind::TogglePanelPressed,
            modifiers: WIN_ONLY,
            vk: 0x56, // V
        }]);
        let t0 = Instant::now();

        let first = engine.process_at(
            RawKeyInput {
                vk: 0x56,
                is_key_down: true,
                is_injected_self: false,
                physical_mods: WIN_ONLY,
            },
            t0,
        );
        assert_eq!(first.emit, Some(HotkeyEventKind::TogglePanelPressed));

        // Immediate auto-repeat (+120ms) is still suppressed.
        let repeat = engine.process_at(
            RawKeyInput {
                vk: 0x56,
                is_key_down: true,
                is_injected_self: false,
                physical_mods: WIN_ONLY,
            },
            t0 + Duration::from_millis(120),
        );
        assert_eq!(repeat.emit, None);

        // If KEYUP was lost (e.g. UAC / elevated window), pressing Win+V again later must still fire.
        let recovered = engine.process_at(
            RawKeyInput {
                vk: 0x56,
                is_key_down: true,
                is_injected_self: false,
                physical_mods: WIN_ONLY,
            },
            t0 + Duration::from_millis(1500),
        );
        assert_eq!(recovered.emit, Some(HotkeyEventKind::TogglePanelPressed));
    }
}
