//! Windows input engine and safety guards (T42.4).
//!
//! This module is the Windows counterpart of the Linux `fcitx` + Wayland
//! injection path. It is compiled only on Windows and sits behind the same
//! core seams:
//!
//! * [`RightAltHook`] owns a thread-local `WH_KEYBOARD_LL` hook with its own
//!   message loop and never synthesizes a key chord. With the default
//!   `right-alt` shortcut the hook is **non-consuming** (every event is
//!   passed to `CallNextHookEx`) and the pure [`RightAltMachine`] decides
//!   when Right Alt becomes a dictation signal. Any other configured shortcut
//!   uses the pure [`ShortcutMachine`]: it consumes its trigger key and
//!   provides hold-to-talk only. [`RightAltHookConfig`] selects hold
//!   (push-to-talk) or toggle behaviour for Right Alt and carries the
//!   selected shortcut.
//! * [`WindowsInput`] implements both [`crate::fcitx::AddonClient`] and
//!   [`crate::inject::WindowProbe`]. Focus tokens are opaque and bound to one
//!   verified external, injectable foreground window. Partials are volatile
//!   overlay-only text (the in-target preedit call is a token-checked no-op);
//!   final commits type text through `SendInput` with `KEYEVENTF_UNICODE`
//!   only. No `Ctrl+V`, no virtual-key typing and no modifier synthesis.
//! * [`WindowsClipboard`] implements [`crate::inject::PasteSink`]'s `copy`
//!   with text-only `CF_UNICODETEXT` plus bounded retry off the async runtime.
//!   `paste` stays refused, so no synthetic paste chord exists.
//!
//! ## Right Alt versus AltGr
//!
//! The hook never swallows Right Alt, so AltGr characters (`Ctrl+Alt`-style
//! layout combinations, or LeftAlt+RightAlt) still reach the foreground app.
//! The state machine uses a deferred, chord-cancelled trigger:
//!
//! * A Right Alt press arms only when no Ctrl/Shift/LeftAlt/Win/other key is
//!   already down. Otherwise it is a chord until Right Alt is released.
//! * Any real (non-injected) other key-down while waiting cancels the pending
//!   press; auto-repeated Right Alt key-downs are ignored.
//! * Hold mode emits [`RightAltSignal::Start`] once when the press stays clean
//!   for the threshold (350 ms by default) and [`RightAltSignal::Stop`] once
//!   on release. A clean solo release before the threshold is a tap: it emits
//!   [`RightAltSignal::Toggle`] once, so a quick press still controls dictation
//!   instead of appearing dead. Chorded presses never emit that tap.
//! * Toggle mode emits [`RightAltSignal::Toggle`] once on a clean release; a
//!   chord never toggles.
//! * If a chord key arrives after a hold already started, the take is stopped
//!   immediately instead of recording the AltGr typing. A deliberately slow
//!   AltGr chord (other key pressed after the threshold) can therefore start
//!   and cancel a take; a clean solo hold past the threshold is the intended
//!   trigger. This is the honest trade-off of never consuming Right Alt.
//! * Every event with `LLKHF_INJECTED` or `LLKHF_LOWER_IL_INJECTED` is ignored,
//!   so our own Unicode insertion and any other injected input can never
//!   retrigger or cancel the hook.
//!
//! ## Other selectable shortcuts
//!
//! A non-`right-alt` shortcut is hold-to-talk with no timer and no toggle.
//! It starts on a fresh physical trigger key-down only when exactly its
//! required modifiers are down (Ctrl, Shift, Left Alt only and Win), Right
//! Alt is up and no other physical key is held. The trigger press, its
//! auto-repeats and its release are consumed (the hook returns `1`) through
//! key-up even if the hold stops early because a required modifier was
//! released or another non-modifier key was pressed. A trigger already down
//! when the hook starts is disarmed until it has been released, and
//! injected events are ignored and never consumed.
//!
//! ## Focus/target policy
//!
//! [`evaluate_target`] is pure and fail-closed over [`TargetObservation`]:
//! no foreground, a non-`Default` input desktop (secure desktop), our own
//! process id, a Warp Scribe app id, unreadable sender/target tokens, a
//! protected process, a different session, any elevated target (even if this
//! process were run elevated), a higher integrity level than ours, or any
//! UIAccess target are all refused. Real Win32 token/process queries live in
//! [`SystemTargetProbe`]. Tests substitute a fake [`TargetProbe`] and a fake
//! [`UnicodeBackend`], so they never query real windows or inject input.
//!
//! Tokens are minted as opaque `winfocus-…` strings from per-instance random
//! state. `focus_token` mints a fresh token only for an admitted target;
//! `set_preedit_for` verifies the token and types nothing; `commit_string_for`
//! verifies the token and re-observes the foreground twice-checked target
//! immediately before calling `SendInput`. Observing a different or
//! non-injectable foreground invalidates the token, so an old token can never
//! retarget another window. There is still the unavoidable user-mode race
//! between the last foreground query and `SendInput`; it is minimized and
//! bounded to the already-verified target.
//!
//! No transcript, key or window title is logged or stored in an error here.

use std::cell::RefCell;
use std::collections::HashSet;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher as _;
use std::io;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use thiserror::Error;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid, TOKEN_ELEVATION,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation,
    TokenIntegrityLevel, TokenSessionId, TokenUIAccess,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, HDESK,
    OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetProcessInformation, OpenProcess, OpenProcessToken,
    PROCESS_NAME_WIN32, PROCESS_PROTECTION_LEVEL_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROTECTION_LEVEL_NONE, ProcessProtectionLevelInfo, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    IsWindow, IsWindowVisible, KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED, LLKHF_INJECTED,
    LLKHF_LOWER_IL_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetTimer,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};
use windows::core::PWSTR;

use crate::fcitx::{AddonClient, AddonError, AddonFuture};
use crate::inject::{InjectError, InjectSettings, PasteSink, Window, WindowProbe};
use crate::paste_fallback::is_own_app_id;
use crate::shortcut::Shortcut;

/// The Warp Scribe app id reported for our own windows (recognised by
/// [`crate::paste_fallback::is_own_app_id`]).
pub const OWN_APP_ID: &str = "warp-scribe";

/// Default solo-hold duration before a Right Alt hold starts dictation.
pub const DEFAULT_HOLD_THRESHOLD: Duration = Duration::from_millis(350);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Right Alt: pure state machine
// ---------------------------------------------------------------------------

/// Long-press strategy selected for the Right Alt hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightAltMode {
    /// Push-to-talk: Start once after the solo-hold threshold, Stop on release;
    /// a clean release before the threshold is a tap and emits Toggle.
    Hold,
    /// Tap toggle: Toggle once on a clean press-and-release; chords are ignored.
    Toggle,
}

/// A dictation intent emitted by the hook. Maps one-to-one to the app's
/// `HostEvent::{Start, Stop, Toggle}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightAltSignal {
    Start,
    Stop,
    Toggle,
}

/// Configuration for [`RightAltHook`] and [`RightAltMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RightAltHookConfig {
    pub mode: RightAltMode,
    pub hold_threshold: Duration,
    /// The selected dictation shortcut. `right-alt` (the default) keeps the
    /// existing non-consuming Right Alt/AltGr path; every other shortcut uses
    /// the consuming hold-to-talk combo path and ignores `mode`/threshold.
    pub shortcut: Shortcut,
}

impl Default for RightAltHookConfig {
    fn default() -> Self {
        Self::hold()
    }
}

impl RightAltHookConfig {
    pub fn hold() -> Self {
        Self {
            mode: RightAltMode::Hold,
            hold_threshold: DEFAULT_HOLD_THRESHOLD,
            shortcut: Shortcut::right_alt(),
        }
    }

    pub fn toggle() -> Self {
        Self {
            mode: RightAltMode::Toggle,
            hold_threshold: DEFAULT_HOLD_THRESHOLD,
            shortcut: Shortcut::right_alt(),
        }
    }

    pub fn with_mode(mut self, mode: RightAltMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_threshold(mut self, hold_threshold: Duration) -> Self {
        self.hold_threshold = hold_threshold;
        self
    }

    pub fn with_shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcut = shortcut;
        self
    }
}

/// The part of a low-level keyboard event the state machine cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKey {
    /// Physical Right Alt (`VK_RMENU`, or extended `VK_MENU`).
    RightAlt,
    /// Any other key, including modifiers such as Ctrl, Shift or Left Alt.
    Other,
}

/// Modifier/chord context sampled at the moment Right Alt is pressed.
///
/// `other_key_down` covers any non-modifier, non-mouse key already held (for
/// example a letter pressed just before Right Alt), so a key-first chord is
/// also disarmed. Mouse buttons are deliberately not chord keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModifierState {
    pub ctrl: bool,
    pub shift: bool,
    pub left_alt: bool,
    pub win: bool,
    pub other_key_down: bool,
}

impl ModifierState {
    fn is_chord(&self) -> bool {
        self.ctrl || self.shift || self.left_alt || self.win || self.other_key_down
    }
}

/// One hook event handed to [`RightAltMachine::on_input`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookInput {
    pub key: HookKey,
    pub pressed: bool,
    pub injected: bool,
    pub modifiers: ModifierState,
}

impl HookInput {
    pub fn right_alt(pressed: bool) -> Self {
        Self {
            key: HookKey::RightAlt,
            pressed,
            injected: false,
            modifiers: ModifierState::default(),
        }
    }

    pub fn other(pressed: bool) -> Self {
        Self {
            key: HookKey::Other,
            pressed,
            injected: false,
            modifiers: ModifierState::default(),
        }
    }

    pub fn injected(mut self) -> Self {
        self.injected = true;
        self
    }

    pub fn with_modifiers(mut self, modifiers: ModifierState) -> Self {
        self.modifiers = modifiers;
        self
    }
}

/// Classify a low-level hook virtual-key code. Right Alt is `VK_RMENU`, or the
/// generic `VK_MENU` carrying the extended flag.
pub fn classify_hook_key(vk_code: u32, extended: bool) -> HookKey {
    if vk_code == u32::from(VK_RMENU.0) || (vk_code == u32::from(VK_MENU.0) && extended) {
        HookKey::RightAlt
    } else {
        HookKey::Other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// Right Alt is down and clean; waiting for the hold threshold.
    Pending,
    /// Hold mode started dictation for this press and the key is still down.
    ActiveHold,
    /// A chord is in progress; ignore everything until Right Alt is released.
    Chord,
}

/// Deterministic, platform-independent Right Alt trigger state machine.
///
/// Time is supplied by the caller in monotonic milliseconds; the production
/// hook uses an `Instant` base. `on_input` feeds physical key events,
/// `on_tick` feeds the timer wakeup and `on_shutdown` drains the hook.
#[derive(Debug, Clone)]
pub struct RightAltMachine {
    mode: RightAltMode,
    threshold_ms: u64,
    phase: Phase,
    pressed_at_ms: u64,
}

impl RightAltMachine {
    pub fn new(mode: RightAltMode, hold_threshold: Duration) -> Self {
        let threshold_ms = u64::try_from(hold_threshold.as_millis())
            .unwrap_or(u64::MAX)
            .clamp(1, u64::from(u32::MAX));
        Self {
            mode,
            threshold_ms,
            phase: Phase::Idle,
            pressed_at_ms: 0,
        }
    }

    pub fn mode(&self) -> RightAltMode {
        self.mode
    }

    pub fn threshold(&self) -> Duration {
        Duration::from_millis(self.threshold_ms)
    }

    pub fn is_idle(&self) -> bool {
        self.phase == Phase::Idle
    }

    pub fn is_pending(&self) -> bool {
        self.phase == Phase::Pending
    }

    pub fn is_holding(&self) -> bool {
        self.phase == Phase::ActiveHold
    }

    /// Whether the production hook should keep its timer running. Hold mode
    /// needs it for the deferred start and as a release watchdog while
    /// holding; Toggle mode needs it only to recover a lost key-up.
    fn timer_armed(&self) -> bool {
        matches!(self.phase, Phase::Pending | Phase::ActiveHold)
    }

    fn cancel_pending(&mut self) {
        if matches!(self.phase, Phase::Pending | Phase::ActiveHold) {
            self.phase = Phase::Idle;
        }
    }

    /// Feed one physical key transition. Injected events are ignored without
    /// changing any state. Returns zero or one signal.
    pub fn on_input(&mut self, now_ms: u64, input: HookInput) -> Vec<RightAltSignal> {
        if input.injected {
            return Vec::new();
        }
        let mut signals = Vec::new();
        match (input.key, input.pressed) {
            (HookKey::RightAlt, true) => {
                // Auto-repeat key-downs land in Pending/ActiveHold/Chord and
                // are ignored; only a fresh press in Idle can arm.
                if self.phase == Phase::Idle {
                    if input.modifiers.is_chord() {
                        self.phase = Phase::Chord;
                    } else {
                        self.phase = Phase::Pending;
                        self.pressed_at_ms = now_ms;
                    }
                }
            }
            (HookKey::RightAlt, false) => match self.phase {
                Phase::Pending => {
                    // In Toggle mode every clean release toggles. In Hold mode
                    // this branch means the key was released before the hold
                    // threshold; a clean solo tap toggles instead of vanishing.
                    // Any chord left Pending for Chord, which emits nothing.
                    signals.push(RightAltSignal::Toggle);
                    self.phase = Phase::Idle;
                }
                Phase::ActiveHold => {
                    signals.push(RightAltSignal::Stop);
                    self.phase = Phase::Idle;
                }
                Phase::Chord | Phase::Idle => self.phase = Phase::Idle,
            },
            (HookKey::Other, true) => match self.phase {
                Phase::Pending => self.phase = Phase::Chord,
                Phase::ActiveHold => {
                    signals.push(RightAltSignal::Stop);
                    self.phase = Phase::Chord;
                }
                Phase::Idle | Phase::Chord => {}
            },
            (HookKey::Other, false) => {}
        }
        signals
    }

    /// Timer wakeup. Hold mode promotes a still-clean pending press once the
    /// threshold has elapsed, emitting Start exactly once for that press.
    pub fn on_tick(&mut self, now_ms: u64) -> Vec<RightAltSignal> {
        if self.mode == RightAltMode::Hold
            && self.phase == Phase::Pending
            && now_ms.saturating_sub(self.pressed_at_ms) >= self.threshold_ms
        {
            self.phase = Phase::ActiveHold;
            return vec![RightAltSignal::Start];
        }
        Vec::new()
    }

    /// Hook shutdown: an active hold is stopped exactly once; pending state is
    /// discarded without producing a signal. The machine is idle afterwards.
    pub fn on_shutdown(&mut self) -> Vec<RightAltSignal> {
        let signals = if self.phase == Phase::ActiveHold {
            vec![RightAltSignal::Stop]
        } else {
            Vec::new()
        };
        self.phase = Phase::Idle;
        signals
    }
}

// ---------------------------------------------------------------------------
// Non-Right-Alt shortcut: consuming hold-to-talk
// ---------------------------------------------------------------------------

/// Physical modifier keys tracked for a non-Right-Alt shortcut. Generic
/// `VK_CONTROL`/`VK_SHIFT` events stay distinct from the sided keys so a hook
/// that reports either form tracks the matching release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ShortcutModifierKey {
    CtrlLeft,
    CtrlRight,
    CtrlGeneric,
    ShiftLeft,
    ShiftRight,
    ShiftGeneric,
    AltLeft,
    AltRight,
    SuperLeft,
    SuperRight,
}

impl ShortcutModifierKey {
    fn is_ctrl(self) -> bool {
        matches!(self, Self::CtrlLeft | Self::CtrlRight | Self::CtrlGeneric)
    }

    fn is_shift(self) -> bool {
        matches!(
            self,
            Self::ShiftLeft | Self::ShiftRight | Self::ShiftGeneric
        )
    }

    fn is_left_alt(self) -> bool {
        self == Self::AltLeft
    }

    fn is_right_alt(self) -> bool {
        self == Self::AltRight
    }

    fn is_super(self) -> bool {
        matches!(self, Self::SuperLeft | Self::SuperRight)
    }

    /// Whether releasing this modifier key stops an active hold. Right Alt is
    /// never a required modifier: it must be up for a shortcut to start.
    fn is_required_by(self, shortcut: Shortcut) -> bool {
        match self {
            Self::CtrlLeft | Self::CtrlRight | Self::CtrlGeneric => shortcut.ctrl,
            Self::ShiftLeft | Self::ShiftRight | Self::ShiftGeneric => shortcut.shift,
            Self::AltLeft => shortcut.alt,
            Self::AltRight => false,
            Self::SuperLeft | Self::SuperRight => shortcut.super_key,
        }
    }
}

fn classify_shortcut_modifier(vk: u16, extended: bool) -> Option<ShortcutModifierKey> {
    if vk == VK_LCONTROL.0 {
        Some(ShortcutModifierKey::CtrlLeft)
    } else if vk == VK_RCONTROL.0 {
        Some(ShortcutModifierKey::CtrlRight)
    } else if vk == VK_CONTROL.0 {
        Some(ShortcutModifierKey::CtrlGeneric)
    } else if vk == VK_LSHIFT.0 {
        Some(ShortcutModifierKey::ShiftLeft)
    } else if vk == VK_RSHIFT.0 {
        Some(ShortcutModifierKey::ShiftRight)
    } else if vk == VK_SHIFT.0 {
        Some(ShortcutModifierKey::ShiftGeneric)
    } else if vk == VK_LMENU.0 {
        Some(ShortcutModifierKey::AltLeft)
    } else if vk == VK_RMENU.0 {
        Some(ShortcutModifierKey::AltRight)
    } else if vk == VK_MENU.0 {
        Some(if extended {
            ShortcutModifierKey::AltRight
        } else {
            ShortcutModifierKey::AltLeft
        })
    } else if vk == VK_LWIN.0 {
        Some(ShortcutModifierKey::SuperLeft)
    } else if vk == VK_RWIN.0 {
        Some(ShortcutModifierKey::SuperRight)
    } else {
        None
    }
}

/// Physical keyboard state sampled before the hook starts for a non-Right-Alt
/// shortcut. A trigger already held at startup is disarmed until it is
/// released; already-held modifiers and other keys count toward the exact
/// start rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutPhysicalState {
    /// Modifier virtual keys reported down at startup.
    pub modifier_vks: Vec<u16>,
    /// Other non-modifier virtual keys reported down at startup.
    pub other_vks: Vec<u16>,
    /// Whether the configured trigger key itself is already down at startup.
    pub trigger_down: bool,
}

/// One physical low-level keyboard event for [`ShortcutMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutInput {
    pub vk: u16,
    pub extended: bool,
    pub pressed: bool,
    pub injected: bool,
}

impl ShortcutInput {
    pub fn key(vk: u16, pressed: bool) -> Self {
        Self {
            vk,
            extended: false,
            pressed,
            injected: false,
        }
    }

    pub fn extended_key(vk: u16, pressed: bool) -> Self {
        Self {
            extended: true,
            ..Self::key(vk, pressed)
        }
    }

    pub fn injected(mut self) -> Self {
        self.injected = true;
        self
    }
}

/// Outcome of one [`ShortcutMachine::on_input`] step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShortcutTransition {
    /// The low-level hook must swallow this event (return 1) so the foreground
    /// never sees the trigger key.
    pub consumed: bool,
    /// The Start/Stop signal to emit, if any. The combo path never toggles.
    pub signal: Option<RightAltSignal>,
}

/// Deterministic hold-to-talk state machine for a non-Right-Alt shortcut.
///
/// Trigger events are matched by virtual-key code. Start requires a fresh
/// physical trigger key-down with exactly the configured modifiers down and
/// no other physical key held. Once a trigger press is consumed, its repeats
/// and release are consumed through key-up even if the hold stopped earlier.
/// There is no timer and no tap toggle.
#[derive(Debug, Clone)]
pub struct ShortcutMachine {
    shortcut: Shortcut,
    trigger_vk: u16,
    modifiers_down: HashSet<ShortcutModifierKey>,
    other_keys_down: HashSet<u16>,
    trigger_down: bool,
    trigger_consumed: bool,
    holding: bool,
}

impl ShortcutMachine {
    pub fn new(shortcut: Shortcut) -> Self {
        Self::with_physical_state(shortcut, ShortcutPhysicalState::default())
    }

    pub fn with_physical_state(shortcut: Shortcut, physical: ShortcutPhysicalState) -> Self {
        let trigger_vk = shortcut.key.windows_vk();
        let mut modifiers_down = HashSet::new();
        for vk in physical.modifier_vks {
            if let Some(modifier) = classify_shortcut_modifier(vk, false) {
                modifiers_down.insert(modifier);
            }
        }
        let mut other_keys_down = HashSet::new();
        for vk in physical.other_vks {
            if vk != trigger_vk && classify_shortcut_modifier(vk, false).is_none() {
                other_keys_down.insert(vk);
            }
        }
        Self {
            shortcut,
            trigger_vk,
            modifiers_down,
            other_keys_down,
            trigger_down: physical.trigger_down,
            trigger_consumed: false,
            holding: false,
        }
    }

    pub fn shortcut(&self) -> Shortcut {
        self.shortcut
    }

    pub fn trigger_vk(&self) -> u16 {
        self.trigger_vk
    }

    pub fn is_holding(&self) -> bool {
        self.holding
    }

    pub fn is_trigger_down(&self) -> bool {
        self.trigger_down
    }

    fn ctrl_down(&self) -> bool {
        self.modifiers_down
            .iter()
            .any(|modifier| modifier.is_ctrl())
    }

    fn shift_down(&self) -> bool {
        self.modifiers_down
            .iter()
            .any(|modifier| modifier.is_shift())
    }

    fn left_alt_down(&self) -> bool {
        self.modifiers_down
            .iter()
            .any(|modifier| modifier.is_left_alt())
    }

    fn right_alt_down(&self) -> bool {
        self.modifiers_down
            .iter()
            .any(|modifier| modifier.is_right_alt())
    }

    fn super_down(&self) -> bool {
        self.modifiers_down
            .iter()
            .any(|modifier| modifier.is_super())
    }

    fn modifiers_match_exact(&self) -> bool {
        self.ctrl_down() == self.shortcut.ctrl
            && self.shift_down() == self.shortcut.shift
            && self.left_alt_down() == self.shortcut.alt
            && !self.right_alt_down()
            && self.super_down() == self.shortcut.super_key
    }

    /// Feed one physical low-level key event. Injected events are ignored and
    /// never consumed. Returns whether the event must be swallowed and zero or
    /// one Start/Stop signal.
    pub fn on_input(&mut self, input: ShortcutInput) -> ShortcutTransition {
        if input.injected {
            return ShortcutTransition::default();
        }
        if input.vk == self.trigger_vk {
            return self.on_trigger(input.pressed);
        }
        if let Some(modifier) = classify_shortcut_modifier(input.vk, input.extended) {
            return self.on_modifier(modifier, input.pressed);
        }
        self.on_other_key(input.vk, input.pressed)
    }

    fn on_trigger(&mut self, pressed: bool) -> ShortcutTransition {
        if pressed {
            if self.trigger_down {
                // Auto-repeat of the current press: only a press this machine
                // already consumed is swallowed.
                return ShortcutTransition {
                    consumed: self.trigger_consumed,
                    signal: None,
                };
            }
            self.trigger_down = true;
            if !self.holding && self.modifiers_match_exact() && self.other_keys_down.is_empty() {
                self.holding = true;
                self.trigger_consumed = true;
                ShortcutTransition {
                    consumed: true,
                    signal: Some(RightAltSignal::Start),
                }
            } else {
                self.trigger_consumed = false;
                ShortcutTransition::default()
            }
        } else {
            let consumed = self.trigger_consumed;
            let signal = self.holding.then_some(RightAltSignal::Stop);
            self.trigger_down = false;
            self.trigger_consumed = false;
            self.holding = false;
            ShortcutTransition { consumed, signal }
        }
    }

    fn on_modifier(&mut self, modifier: ShortcutModifierKey, pressed: bool) -> ShortcutTransition {
        if pressed {
            self.modifiers_down.insert(modifier);
            ShortcutTransition::default()
        } else {
            self.modifiers_down.remove(&modifier);
            let signal = if self.holding && modifier.is_required_by(self.shortcut) {
                self.holding = false;
                Some(RightAltSignal::Stop)
            } else {
                None
            };
            ShortcutTransition {
                consumed: false,
                signal,
            }
        }
    }

    fn on_other_key(&mut self, vk: u16, pressed: bool) -> ShortcutTransition {
        if pressed {
            self.other_keys_down.insert(vk);
            let signal = if self.holding {
                self.holding = false;
                Some(RightAltSignal::Stop)
            } else {
                None
            };
            ShortcutTransition {
                consumed: false,
                signal,
            }
        } else {
            self.other_keys_down.remove(&vk);
            ShortcutTransition::default()
        }
    }

    /// Hook shutdown: an active hold stops exactly once; the trigger's
    /// consumption ends with the hook.
    pub fn on_shutdown(&mut self) -> Option<RightAltSignal> {
        let signal = self.holding.then_some(RightAltSignal::Stop);
        self.holding = false;
        self.trigger_down = false;
        self.trigger_consumed = false;
        signal
    }
}

// ---------------------------------------------------------------------------
// Production WH_KEYBOARD_LL hook thread
// ---------------------------------------------------------------------------

struct RightAltState {
    machine: RightAltMachine,
    /// Ctrl state derived only from non-injected physical hook events (plus
    /// an initial snapshot before the hook starts). AltGr layouts may present
    /// Right Alt logically as Ctrl+Alt; polling Ctrl while Right Alt is down
    /// would misclassify a solo AltGr press as a chord, so the physical event
    /// stream is authoritative for this one modifier.
    ctrl_down: bool,
}

struct ShortcutState {
    machine: ShortcutMachine,
}

enum HookEngine {
    RightAlt(RightAltState),
    Shortcut(ShortcutState),
}

struct HookRuntime {
    engine: HookEngine,
    started: Instant,
    timer_id: Option<usize>,
    stop: Arc<AtomicBool>,
    on_signal: Box<dyn FnMut(RightAltSignal) + Send>,
    abort: bool,
}

thread_local! {
    static HOOK_RUNTIME: RefCell<Option<HookRuntime>> = const { RefCell::new(None) };
}

fn async_key_down(vk: VIRTUAL_KEY) -> bool {
    let state = unsafe { GetAsyncKeyState(i32::from(vk.0)) };
    (state as u16 & 0x8000) != 0
}

fn is_modifier_or_mouse_key(vk: u16) -> bool {
    matches!(
        vk,
        // Mouse buttons and Ctrl+Break.
        0x01..=0x06
            // Shift, Ctrl, Alt (generic), Left/Right Windows.
            | 0x10 | 0x11 | 0x12 | 0x5B | 0x5C
            // Sided modifiers.
            | 0xA0..=0xA5
            // Unicode packet injection.
            | 0xE7
    )
}

fn snapshot_modifiers(ctrl_down: bool) -> ModifierState {
    let mut other_key_down = false;
    for vk in 0x08u16..=0xFEu16 {
        if is_modifier_or_mouse_key(vk) {
            continue;
        }
        if async_key_down(VIRTUAL_KEY(vk)) {
            other_key_down = true;
            break;
        }
    }
    ModifierState {
        ctrl: ctrl_down,
        shift: async_key_down(VK_LSHIFT) || async_key_down(VK_RSHIFT) || async_key_down(VK_SHIFT),
        left_alt: async_key_down(VK_LMENU),
        win: async_key_down(VK_LWIN) || async_key_down(VK_RWIN),
        other_key_down,
    }
}

fn right_alt_physically_down() -> bool {
    async_key_down(VK_RMENU)
}

fn snapshot_shortcut_physical(shortcut: Shortcut) -> ShortcutPhysicalState {
    let mut modifier_vks = Vec::new();
    let ctrl_left = async_key_down(VK_LCONTROL);
    let ctrl_right = async_key_down(VK_RCONTROL);
    if ctrl_left {
        modifier_vks.push(VK_LCONTROL.0);
    }
    if ctrl_right {
        modifier_vks.push(VK_RCONTROL.0);
    }
    if !ctrl_left && !ctrl_right && async_key_down(VK_CONTROL) {
        modifier_vks.push(VK_CONTROL.0);
    }
    let shift_left = async_key_down(VK_LSHIFT);
    let shift_right = async_key_down(VK_RSHIFT);
    if shift_left {
        modifier_vks.push(VK_LSHIFT.0);
    }
    if shift_right {
        modifier_vks.push(VK_RSHIFT.0);
    }
    if !shift_left && !shift_right && async_key_down(VK_SHIFT) {
        modifier_vks.push(VK_SHIFT.0);
    }
    if async_key_down(VK_LMENU) {
        modifier_vks.push(VK_LMENU.0);
    }
    if async_key_down(VK_RMENU) {
        modifier_vks.push(VK_RMENU.0);
    }
    if async_key_down(VK_LWIN) {
        modifier_vks.push(VK_LWIN.0);
    }
    if async_key_down(VK_RWIN) {
        modifier_vks.push(VK_RWIN.0);
    }

    let trigger_vk = shortcut.key.windows_vk();
    let mut other_vks = Vec::new();
    for vk in 0x08u16..=0xFEu16 {
        if vk == trigger_vk || is_modifier_or_mouse_key(vk) {
            continue;
        }
        if async_key_down(VIRTUAL_KEY(vk)) {
            other_vks.push(vk);
        }
    }
    ShortcutPhysicalState {
        modifier_vks,
        other_vks,
        trigger_down: async_key_down(VIRTUAL_KEY(trigger_vk)),
    }
}

fn build_hook_engine(config: &RightAltHookConfig) -> HookEngine {
    if config.shortcut.is_right_alt() {
        let mut machine = RightAltMachine::new(config.mode, config.hold_threshold);
        if right_alt_physically_down() {
            // A press already in progress when the hook starts is disarmed
            // until it is released, so merely launching Warp Scribe mid-hold
            // cannot start dictation from an auto-repeat.
            let held = ModifierState {
                other_key_down: true,
                ..ModifierState::default()
            };
            let _ = machine.on_input(0, HookInput::right_alt(true).with_modifiers(held));
        }
        let ctrl_down = async_key_down(VK_LCONTROL)
            || async_key_down(VK_RCONTROL)
            || async_key_down(VK_CONTROL);
        HookEngine::RightAlt(RightAltState { machine, ctrl_down })
    } else {
        let physical = snapshot_shortcut_physical(config.shortcut);
        HookEngine::Shortcut(ShortcutState {
            machine: ShortcutMachine::with_physical_state(config.shortcut, physical),
        })
    }
}

enum TimerChange {
    None,
    Arm(u32),
    Disarm,
}

enum KeyOutcome {
    RightAlt {
        signals: Vec<RightAltSignal>,
        timer: TimerChange,
    },
    Shortcut {
        transition: ShortcutTransition,
    },
}

fn timer_change(machine: &RightAltMachine, was_armed: bool) -> TimerChange {
    let is_armed = machine.timer_armed();
    if !was_armed && is_armed {
        TimerChange::Arm(
            u32::try_from(machine.threshold_ms)
                .unwrap_or(u32::MAX)
                .max(1),
        )
    } else if was_armed && !is_armed {
        TimerChange::Disarm
    } else {
        TimerChange::None
    }
}

impl HookRuntime {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn arm_timer(&mut self, interval: u32) {
        self.disarm_timer();
        let interval = interval.max(1);
        let id = unsafe { SetTimer(None, 0, interval, None) };
        if id == 0 {
            // Without a timer the deferred start cannot be observed; fail
            // closed for this press instead of starting on a later tick.
            tracing::warn!(
                interval_ms = interval,
                "Right Alt hook could not arm its hold timer; cancelling this press"
            );
            if let HookEngine::RightAlt(state) = &mut self.engine {
                state.machine.cancel_pending();
            }
        } else {
            self.timer_id = Some(id);
        }
    }

    fn disarm_timer(&mut self) {
        if let Some(id) = self.timer_id.take() {
            let _ = unsafe { KillTimer(None, id) };
        }
    }

    fn emit(&mut self, signals: Vec<RightAltSignal>) {
        let message = match &self.engine {
            HookEngine::RightAlt(_) => "Right Alt hook emitted a trigger signal",
            HookEngine::Shortcut(_) => "Shortcut hook emitted a trigger signal",
        };
        for signal in signals {
            if self.abort {
                return;
            }
            tracing::info!(?signal, "{message}");
            let callback = &mut self.on_signal;
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(signal)));
            if outcome.is_err() {
                // Never unwind across the FFI hook boundary: mark the thread
                // for shutdown and wake its message loop.
                self.abort = true;
                unsafe {
                    let _ = PostThreadMessageW(GetCurrentThreadId(), WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    fn apply_right_alt_step(&mut self, signals: Vec<RightAltSignal>, timer: TimerChange) {
        match timer {
            TimerChange::None => {}
            TimerChange::Arm(interval) => self.arm_timer(interval),
            TimerChange::Disarm => self.disarm_timer(),
        }
        self.emit(signals);
    }

    /// Feed one low-level hook event. Returns whether the hook must consume
    /// (suppress from the foreground) the event.
    fn handle_key(&mut self, wparam: WPARAM, lparam: LPARAM) -> bool {
        if self.abort || self.stop.load(Ordering::Acquire) {
            return false;
        }
        let message = u32::try_from(wparam.0).unwrap_or(0);
        let pressed = match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => true,
            WM_KEYUP | WM_SYSKEYUP => false,
            _ => return false,
        };
        let pointer = lparam.0 as *const KBDLLHOOKSTRUCT;
        if pointer.is_null() {
            return false;
        }
        let data = unsafe { &*pointer };
        let injected =
            data.flags.contains(LLKHF_INJECTED) || data.flags.contains(LLKHF_LOWER_IL_INJECTED);
        let extended = data.flags.contains(LLKHF_EXTENDED);
        let now = self.now_ms();
        let outcome = match &mut self.engine {
            HookEngine::RightAlt(state) => {
                if !injected
                    && (data.vkCode == u32::from(VK_CONTROL.0)
                        || data.vkCode == u32::from(VK_LCONTROL.0)
                        || data.vkCode == u32::from(VK_RCONTROL.0))
                {
                    state.ctrl_down = pressed;
                }
                let key = classify_hook_key(data.vkCode, extended);
                if key == HookKey::RightAlt {
                    // Diagnostic privacy: log only the trigger key's own
                    // virtual-key, scan code, flags, physical-down snapshot
                    // and state phase. Never log characters typed by the user
                    // or any other key's identity.
                    tracing::debug!(
                        vk = data.vkCode,
                        scan = data.scanCode,
                        flags = data.flags.0,
                        injected,
                        pressed,
                        async_rmenu_down = right_alt_physically_down(),
                        ctrl_down = state.ctrl_down,
                        "Right Alt hook received a Right Alt key event"
                    );
                }
                let modifiers = if key == HookKey::RightAlt && pressed && !injected {
                    snapshot_modifiers(state.ctrl_down)
                } else {
                    ModifierState::default()
                };
                let input = HookInput {
                    key,
                    pressed,
                    injected,
                    modifiers,
                };
                let was_armed = state.machine.timer_armed();
                let signals = state.machine.on_input(now, input);
                if key == HookKey::RightAlt {
                    tracing::debug!(
                        pressed,
                        injected,
                        phase = ?state.machine.phase,
                        other_key_down = modifiers.other_key_down,
                        shift = modifiers.shift,
                        left_alt = modifiers.left_alt,
                        win = modifiers.win,
                        "Right Alt hook state after key event"
                    );
                }
                let timer = timer_change(&state.machine, was_armed);
                KeyOutcome::RightAlt { signals, timer }
            }
            HookEngine::Shortcut(state) => {
                let input = ShortcutInput {
                    vk: u16::try_from(data.vkCode).unwrap_or(0),
                    extended,
                    pressed,
                    injected,
                };
                let transition = state.machine.on_input(input);
                // Diagnostic privacy: log only the configured shortcut and
                // its trigger virtual-key, never an unrelated key's identity
                // or any character the user typed.
                tracing::debug!(
                    shortcut = %state.machine.shortcut().as_str(),
                    trigger_vk = state.machine.trigger_vk(),
                    pressed,
                    injected,
                    consumed = transition.consumed,
                    holding = state.machine.is_holding(),
                    "Shortcut hook state after key event"
                );
                KeyOutcome::Shortcut { transition }
            }
        };
        match outcome {
            KeyOutcome::RightAlt { signals, timer } => {
                self.apply_right_alt_step(signals, timer);
                false
            }
            KeyOutcome::Shortcut { transition } => {
                if let Some(signal) = transition.signal {
                    self.emit(vec![signal]);
                }
                transition.consumed
            }
        }
    }

    fn handle_timer(&mut self) {
        if self.abort {
            return;
        }
        let now = self.now_ms();
        let step = {
            let HookEngine::RightAlt(state) = &mut self.engine else {
                return;
            };
            // A hold can outlive a lost key-up (for example after a desktop
            // switch). While the timer is armed, a physically released Right
            // Alt is treated as the missing release. In Toggle mode a lost
            // key-up discards the pending tap instead of producing a delayed
            // Toggle.
            if matches!(state.machine.phase, Phase::Pending | Phase::ActiveHold)
                && !right_alt_physically_down()
            {
                let was_armed = state.machine.timer_armed();
                tracing::debug!(
                    phase = ?state.machine.phase,
                    "Right Alt hook timer observed the physical key released; closing the pending hold"
                );
                let signals = match state.machine.mode {
                    RightAltMode::Hold => state.machine.on_input(now, HookInput::right_alt(false)),
                    RightAltMode::Toggle => {
                        state.machine.cancel_pending();
                        Vec::new()
                    }
                };
                (signals, timer_change(&state.machine, was_armed))
            } else {
                let was_armed = state.machine.timer_armed();
                let phase_before = state.machine.phase;
                let signals = state.machine.on_tick(now);
                if signals.is_empty() && phase_before == Phase::Pending {
                    tracing::debug!(
                        elapsed_ms = now.saturating_sub(state.machine.pressed_at_ms),
                        threshold_ms = state.machine.threshold_ms,
                        "Right Alt hook timer fired before the hold threshold"
                    );
                }
                (signals, timer_change(&state.machine, was_armed))
            }
        };
        self.apply_right_alt_step(step.0, step.1);
    }
}

unsafe extern "system" fn right_alt_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let consumed = if code >= 0 {
        // The callback must stay short and must never unwind across FFI.
        HOOK_RUNTIME
            .try_with(|slot| {
                let Ok(mut slot) = slot.try_borrow_mut() else {
                    return false;
                };
                let Some(runtime) = slot.as_mut() else {
                    return false;
                };
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runtime.handle_key(wparam, lparam)
                })) {
                    Ok(consumed) => consumed,
                    Err(_) => {
                        runtime.abort = true;
                        unsafe {
                            let _ = PostThreadMessageW(
                                GetCurrentThreadId(),
                                WM_QUIT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        false
                    }
                }
            })
            .unwrap_or(false)
    } else {
        false
    };
    if consumed {
        // The trigger press/repeat/release was consumed so the foreground
        // never sees a partial shortcut chord.
        return LRESULT(1);
    }
    // Every other event (including all Right Alt events and injected input)
    // continues to the next hook and to the foreground application.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn install_keyboard_hook() -> io::Result<windows::Win32::UI::WindowsAndMessaging::HHOOK> {
    unsafe {
        let module = GetModuleHandleW(None).map_err(|error| {
            io::Error::other(format!(
                "cannot get the current module handle for the Right Alt hook: {error}"
            ))
        })?;
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(right_alt_hook_proc),
            Some(HINSTANCE(module.0)),
            0,
        )
        .map_err(|error| {
            io::Error::other(format!(
                "cannot install the global Right Alt keyboard hook: {error}"
            ))
        })
    }
}

fn run_hook_thread<F>(
    config: RightAltHookConfig,
    on_signal: F,
    ready: SyncSender<io::Result<u32>>,
    stop: Arc<AtomicBool>,
    thread_id_slot: Arc<AtomicU32>,
) where
    F: FnMut(RightAltSignal) + Send + 'static,
{
    let runtime = HookRuntime {
        engine: build_hook_engine(&config),
        started: Instant::now(),
        timer_id: None,
        stop: Arc::clone(&stop),
        on_signal: Box::new(on_signal),
        abort: false,
    };
    HOOK_RUNTIME.with(|slot| {
        *slot.borrow_mut() = Some(runtime);
    });

    let hook = match install_keyboard_hook() {
        Ok(hook) => hook,
        Err(error) => {
            let _ = HOOK_RUNTIME.with(|slot| slot.borrow_mut().take());
            let _ = ready.send(Err(error));
            return;
        }
    };
    let thread_id = unsafe { GetCurrentThreadId() };
    // Force this thread's message queue to exist before the handle becomes
    // visible to the caller: `stop` can then always post WM_QUIT even if it
    // races with the worker reaching GetMessageW for the first time.
    let mut queue_probe = MSG::default();
    let _ = unsafe { PeekMessageW(&mut queue_probe, None, 0, 0, PM_NOREMOVE) };
    thread_id_slot.store(thread_id, Ordering::Release);
    if ready.send(Ok(thread_id)).is_err() {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
        let _ = HOOK_RUNTIME.with(|slot| slot.borrow_mut().take());
        return;
    }

    if !stop.load(Ordering::Acquire) {
        let mut message = MSG::default();
        loop {
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 <= 0 {
                break;
            }
            if message.message == WM_TIMER && message.hwnd.0.is_null() {
                let abort = HOOK_RUNTIME.with(|slot| {
                    let Ok(mut slot) = slot.try_borrow_mut() else {
                        return true;
                    };
                    let Some(runtime) = slot.as_mut() else {
                        return true;
                    };
                    if runtime.stop.load(Ordering::Acquire) {
                        return true;
                    }
                    runtime.handle_timer();
                    runtime.abort
                });
                if abort {
                    break;
                }
            } else {
                let _ = unsafe { TranslateMessage(&message) };
                unsafe { DispatchMessageW(&message) };
            }
        }
    }

    // Cleanup happens exactly once on this thread: KillTimer (if still set),
    // UnhookWindowsHookEx, then the shutdown transition (Stop if holding).
    let mut runtime = HOOK_RUNTIME.with(|slot| slot.borrow_mut().take());
    if let Some(runtime) = runtime.as_mut() {
        runtime.disarm_timer();
    }
    let _ = unsafe { UnhookWindowsHookEx(hook) };
    if let Some(mut runtime) = runtime {
        let signals = match &mut runtime.engine {
            HookEngine::RightAlt(state) => state.machine.on_shutdown(),
            HookEngine::Shortcut(state) => state.machine.on_shutdown().into_iter().collect(),
        };
        runtime.emit(signals);
    }
}

/// Handle to the dedicated Right Alt hook thread. The hook is installed once
/// by [`RightAltHook::start`], and removed once by [`RightAltHook::stop`] or
/// drop. Dropping the handle is the normal shutdown path.
pub struct RightAltHook {
    stop: Arc<AtomicBool>,
    thread_id: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for RightAltHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RightAltHook")
            .field("thread_id", &self.thread_id.load(Ordering::Acquire))
            .field("running", &self.is_running())
            .finish()
    }
}

impl RightAltHook {
    /// Install a global low-level keyboard hook on a new thread that owns the
    /// hook, its timer and its message loop. `on_signal` runs on that thread
    /// for each [`RightAltSignal`]; keep it short and non-blocking (for
    /// example forward it into the host's existing event channel). It must
    /// not pump messages or drop this handle from inside the callback.
    ///
    /// Returns once the hook is installed, or an error if installation failed.
    pub fn start<F>(config: RightAltHookConfig, on_signal: F) -> io::Result<Self>
    where
        F: FnMut(RightAltSignal) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_id = Arc::new(AtomicU32::new(0));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<u32>>(1);
        let thread_stop = Arc::clone(&stop);
        let thread_id_slot = Arc::clone(&thread_id);
        let join = thread::Builder::new()
            .name("warp-scribe-right-alt".to_string())
            .spawn(move || {
                run_hook_thread(config, on_signal, ready_tx, thread_stop, thread_id_slot);
            })
            .map_err(|error| {
                io::Error::other(format!("cannot start the Right Alt hook thread: {error}"))
            })?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(_thread_id)) => Ok(Self {
                stop,
                thread_id,
                join: Some(join),
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(error) => {
                // Never hang a caller on a wedged hook thread: ask it to exit
                // via the shared flag/thread id and detach the handle.
                stop.store(true, Ordering::Release);
                let id = thread_id.load(Ordering::Acquire);
                if id != 0 {
                    unsafe {
                        let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0));
                    }
                }
                Err(io::Error::other(format!(
                    "the Right Alt hook thread did not become ready: {error}"
                )))
            }
        }
    }

    /// Convenience channel API: signals arrive on the returned receiver. Drain
    /// it from the GUI's existing timer pump and map Start/Stop/Toggle to
    /// `HostEvent::{Start, Stop, Toggle}`.
    pub fn start_channel(
        config: RightAltHookConfig,
    ) -> io::Result<(Self, Receiver<RightAltSignal>)> {
        let (sender, receiver) = mpsc::channel();
        let hook = Self::start(config, move |signal| {
            // A closed receiver means the GUI is gone; the hook can keep
            // running until the owner drops it, or be dropped concurrently.
            let _ = sender.send(signal);
        })?;
        Ok((hook, receiver))
    }

    /// True while the hook thread has not been asked to stop and is alive.
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Acquire)
            && self.join.as_ref().is_some_and(|join| !join.is_finished())
    }

    /// The hook thread id, or `0` before it became ready.
    pub fn thread_id(&self) -> u32 {
        self.thread_id.load(Ordering::Acquire)
    }

    /// Stop the hook and wait for its thread to unhook and exit. Idempotent;
    /// an active hold receives one final Stop from the hook thread.
    pub fn stop(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        self.stop.store(true, Ordering::Release);
        let thread_id = self.thread_id.load(Ordering::Acquire);
        if thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let current = unsafe { GetCurrentThreadId() };
        if thread_id == 0 || current != thread_id {
            let _ = join.join();
        }
    }
}

impl Drop for RightAltHook {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------
// Unicode injection: SendInput with KEYEVENTF_UNICODE only
// ---------------------------------------------------------------------------

/// Maximum UTF-16 code units sent in one `SendInput` batch. Chunks never split
/// a surrogate pair; long text is sent as consecutive bounded batches.
pub const UNICODE_CHUNK_UNITS: usize = 64;

/// Direction of one synthetic Unicode key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnicodeKeyKind {
    Down,
    Up,
}

/// A backend-neutral Unicode keyboard event. `unit` becomes `KEYBDINPUT.wScan`
/// with `wVk = 0` and `KEYEVENTF_UNICODE` (plus `KEYEVENTF_KEYUP` for `Up`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnicodeKeyEvent {
    pub kind: UnicodeKeyKind,
    pub unit: u16,
}

impl UnicodeKeyEvent {
    pub const fn down(unit: u16) -> Self {
        Self {
            kind: UnicodeKeyKind::Down,
            unit,
        }
    }

    pub const fn up(unit: u16) -> Self {
        Self {
            kind: UnicodeKeyKind::Up,
            unit,
        }
    }
}

/// A whole-batch refusal from a Unicode backend. Partial acceptance is
/// reported as `Ok(inserted)` by [`UnicodeBackend::send_key_events`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UnicodeSendError {
    #[error("Windows refused the Unicode input batch (Win32 error {win32_error})")]
    Refused { win32_error: u32 },
}

/// Platform seam for Unicode key events. Production is [`SendInputBackend`];
/// tests use a recording fake so no synthetic input ever reaches a real app.
pub trait UnicodeBackend: Send + Sync {
    /// Submit one batch atomically as far as the OS allows. Returns how many
    /// events were inserted (`0..=events.len()`). `Err` means none of this
    /// batch was inserted. Implementations must never retry internally.
    fn send_key_events(&self, events: &[UnicodeKeyEvent]) -> Result<usize, UnicodeSendError>;
}

/// State of the synthetic key-up when a batch stopped after an odd number of
/// events (a key-down without its matching key-up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingKeyUp {
    /// The batch ended on a complete down/up pair; nothing was left pressed.
    NotNeeded,
    /// The dangling key-down was released successfully.
    Released,
    /// The cleanup key-up was refused; the target may still see the synthetic
    /// key as down until the next input reset. Reported, never hidden.
    Failed,
}

/// Failure while typing a string through a [`UnicodeBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UnicodeInsertError {
    #[error(
        "Windows refused synthetic Unicode input (Win32 error {win32_error}) after {units_sent} UTF-16 code units"
    )]
    Refused { win32_error: u32, units_sent: usize },
    #[error(
        "Windows accepted only {accepted} of {requested} Unicode key events after {units_sent} complete UTF-16 code units (pending key up: {pending_key_up:?})"
    )]
    Partial {
        accepted: usize,
        requested: usize,
        units_sent: usize,
        pending_key_up: PendingKeyUp,
    },
}

/// Split text into bounded chunks of UTF-16 code units, skipping `U+0000`
/// (which cannot be represented by `KEYEVENTF_UNICODE`). A chunk never ends
/// between a high and a low surrogate, so `max_units` is treated as at least
/// two. Concatenating all chunks reproduces the UTF-16 encoding of every
/// non-NUL scalar in `text`, exactly once and in order.
pub fn unicode_chunks(text: &str, max_units: usize) -> Vec<Vec<u16>> {
    let limit = max_units.max(2);
    let mut chunks = Vec::new();
    let mut current: Vec<u16> = Vec::with_capacity(limit.min(UNICODE_CHUNK_UNITS));
    let mut encoded = [0u16; 2];
    for character in text.chars() {
        if character == '\0' {
            continue;
        }
        let units = character.encode_utf16(&mut encoded);
        if !current.is_empty() && current.len() + units.len() > limit {
            chunks.push(std::mem::take(&mut current));
            current = Vec::with_capacity(limit.min(UNICODE_CHUNK_UNITS));
        }
        current.extend_from_slice(units);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Build the Win32 `INPUT` array for a slice of Unicode events. Only
/// `KEYEVENTF_UNICODE` (and `KEYEVENTF_KEYUP` for releases) is ever set;
/// `wVk` is always zero and no modifier event is produced.
fn build_unicode_inputs(events: &[UnicodeKeyEvent]) -> Vec<INPUT> {
    events
        .iter()
        .map(|event| {
            let flags = match event.kind {
                UnicodeKeyKind::Down => KEYEVENTF_UNICODE,
                UnicodeKeyKind::Up => KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
            };
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: event.unit,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }
        })
        .collect()
}

/// Production [`UnicodeBackend`] over `SendInput`. It never queues a virtual
/// key or a modifier; every glyph is a UTF-16 code unit in a
/// `KEYEVENTF_UNICODE` down/up event pair, submitted one unit at a time with
/// [`UNICODE_UNIT_PACING`] so rich-edit targets such as Windows 11 Notepad do
/// not corrupt bursts. A single-unit cleanup key-up is submitted immediately.
#[derive(Debug, Clone, Copy, Default)]
pub struct SendInputBackend;

/// Delay between one complete UTF-16 key down/up submission and the next.
///
/// Modern Windows Notepad's rich-text editor corrupts a burst of Unicode
/// `SendInput` pairs: the suffix is replaced with repeated final or wrong
/// units. Per-unit calls with a 5 ms pause were enough for ASCII only, but a
/// mixed Turkish/CJK/emoji sample still corrupted; 10 ms mostly worked yet
/// dropped a CJK scalar once, while 15 ms and 20 ms delivered every UTF-16
/// unit byte-for-byte in repeated live probes. Pacing affects throughput (a
/// 100-unit commit takes about 1.5 seconds), so it is kept here as the last
/// stage of injection. Classic Win32 edit controls do not need it, but one
/// production path stays safe across targets.
pub const UNICODE_UNIT_PACING: Duration = Duration::from_millis(15);

impl SendInputBackend {
    pub const fn new() -> Self {
        Self
    }
}

impl UnicodeBackend for SendInputBackend {
    fn send_key_events(&self, events: &[UnicodeKeyEvent]) -> Result<usize, UnicodeSendError> {
        if events.is_empty() {
            return Ok(0);
        }
        let mut sent = 0usize;
        let mut index = 0usize;
        while index < events.len() {
            // UnicodeInjector submits alternating down/up pairs. Give one
            // unit its own SendInput call, then let the target drain before
            // the next unit. An orphan cleanup key-up is sent on its own.
            let paired = index + 1 < events.len()
                && events[index].kind == UnicodeKeyKind::Down
                && events[index + 1].kind == UnicodeKeyKind::Up
                && events[index].unit == events[index + 1].unit;
            let end = if paired { index + 2 } else { index + 1 };
            let inputs = build_unicode_inputs(&events[index..end]);
            if u32::try_from(inputs.len()).is_err() {
                return if sent == 0 {
                    Err(UnicodeSendError::Refused { win32_error: 0 })
                } else {
                    Ok(sent)
                };
            }
            let Ok(size) = i32::try_from(size_of::<INPUT>()) else {
                return if sent == 0 {
                    Err(UnicodeSendError::Refused { win32_error: 0 })
                } else {
                    Ok(sent)
                };
            };
            let inserted = unsafe { SendInput(&inputs, size) };
            if inserted == 0 {
                if sent > 0 {
                    return Ok(sent);
                }
                let win32_error = unsafe { GetLastError() }.0;
                return Err(UnicodeSendError::Refused { win32_error });
            }
            let inserted = usize::try_from(inserted)
                .unwrap_or(usize::MAX)
                .min(inputs.len());
            sent = sent.saturating_add(inserted);
            if inserted < inputs.len() || sent >= events.len() {
                return Ok(sent);
            }
            index = end;
            if index < events.len() {
                std::thread::sleep(UNICODE_UNIT_PACING);
            }
        }
        Ok(sent)
    }
}

/// Unicode text typer over a [`UnicodeBackend`]. It handles UTF-16 encoding,
/// surrogate pairs, bounded scalar-aligned chunking and cleanup after a
/// partially accepted batch. It never retries text that was already accepted.
pub struct UnicodeInjector<B: UnicodeBackend = SendInputBackend> {
    backend: B,
    chunk_units: usize,
}

impl UnicodeInjector<SendInputBackend> {
    /// Production injector with the default chunk size.
    pub fn system() -> Self {
        Self::new(SendInputBackend)
    }
}

impl<B: UnicodeBackend> UnicodeInjector<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            chunk_units: UNICODE_CHUNK_UNITS,
        }
    }

    pub fn with_chunk_units(backend: B, chunk_units: usize) -> Self {
        Self {
            backend,
            chunk_units: chunk_units.max(2),
        }
    }

    /// Type `text` once. Returns `Ok(())` when every non-NUL scalar was
    /// accepted. On error, already-accepted code units are not retried; an
    /// odd partial batch has its dangling key-down released before returning.
    pub fn type_text(&self, text: &str) -> Result<(), UnicodeInsertError> {
        let mut units_sent = 0usize;
        for chunk in unicode_chunks(text, self.chunk_units) {
            let mut events = Vec::with_capacity(chunk.len() * 2);
            for unit in &chunk {
                events.push(UnicodeKeyEvent::down(*unit));
                events.push(UnicodeKeyEvent::up(*unit));
            }
            let expected = events.len();
            let accepted = match self.backend.send_key_events(&events) {
                Ok(accepted) => accepted,
                Err(UnicodeSendError::Refused { win32_error }) => {
                    return Err(UnicodeInsertError::Refused {
                        win32_error,
                        units_sent,
                    });
                }
            };
            if accepted >= expected {
                units_sent = units_sent.saturating_add(chunk.len());
                continue;
            }
            let complete_units = accepted / 2;
            let pending_key_up = if accepted % 2 == 1 {
                let Some(unit) = chunk.get(complete_units) else {
                    return Err(UnicodeInsertError::Refused {
                        win32_error: 0,
                        units_sent,
                    });
                };
                match self.backend.send_key_events(&[UnicodeKeyEvent::up(*unit)]) {
                    Ok(1) => PendingKeyUp::Released,
                    Ok(_) | Err(_) => PendingKeyUp::Failed,
                }
            } else {
                PendingKeyUp::NotNeeded
            };
            return Err(UnicodeInsertError::Partial {
                accepted,
                requested: expected,
                units_sent: units_sent.saturating_add(complete_units),
                pending_key_up,
            });
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Focus and target policy (pure)
// ---------------------------------------------------------------------------

/// Security-relevant facts read from one process token plus its protection
/// level. All fields are plain data so the policy is testable with fakes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSecurity {
    pub process_id: u32,
    pub elevated: bool,
    /// Last sub-authority of the token's mandatory-label SID (for example
    /// `0x2000` medium, `0x3000` high, `0x4000` system).
    pub integrity_rid: u32,
    pub ui_access: bool,
    pub session_id: u32,
    pub protected_process: bool,
}

/// The foreground window facts observed before policy evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedWindow {
    pub hwnd: isize,
    pub process_id: u32,
    /// Executable base name in lowercase, or [`OWN_APP_ID`] for our windows.
    pub app_id: String,
    /// Stable opaque address compared by the router across a take.
    pub address: String,
    /// `None` means the target token/process facts could not be read; refused.
    pub security: Option<ProcessSecurity>,
}

/// The current foreground situation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Foreground {
    /// No foreground window (also the normal reading while a secure desktop
    /// owns input and our desktop cannot open it).
    None,
    /// The active input desktop is not `Default` or could not be verified.
    SecureDesktop,
    Window(ObservedWindow),
}

/// One snapshot from a [`TargetProbe`]. Production fills this with real Win32
/// queries; policy tests fill it with fake targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetObservation {
    pub own_process_id: u32,
    /// Our own process security; `None` means we cannot verify ourselves and
    /// must not inject.
    pub sender: Option<ProcessSecurity>,
    pub foreground: Foreground,
}

/// Why a foreground target is not an acceptable injection target. Every
/// variant is a refusal; there is no fallback injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetRefusal {
    NoForeground,
    SecureDesktop,
    OwnProcess,
    OwnAppId,
    SenderUnverifiable,
    TargetUnverifiable,
    ProtectedTarget,
    DifferentSession,
    ElevatedTarget,
    HigherIntegrity,
    UIAccessTarget,
}

impl TargetRefusal {
    /// Stable machine-readable reason used in safe error details.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoForeground => "no_foreground",
            Self::SecureDesktop => "secure_desktop",
            Self::OwnProcess => "own_process",
            Self::OwnAppId => "own_app",
            Self::SenderUnverifiable => "sender_unverifiable",
            Self::TargetUnverifiable => "target_unverifiable",
            Self::ProtectedTarget => "protected_target",
            Self::DifferentSession => "different_session",
            Self::ElevatedTarget => "elevated_target",
            Self::HigherIntegrity => "higher_integrity",
            Self::UIAccessTarget => "ui_access_target",
        }
    }
}

impl std::fmt::Display for TargetRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A verified external, injectable target to which a token may be bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedTarget {
    pub hwnd: isize,
    pub process_id: u32,
    pub app_id: String,
    pub address: String,
}

/// Fail-closed target policy. Pure and deterministic.
///
/// Refusals, in evaluation order: invalid/absent foreground, secure desktop,
/// own process id, recognized Warp Scribe app id, missing/inconsistent sender
/// token, missing/inconsistent target token, protected target, different
/// session, every elevated target regardless of the sender's elevation,
/// higher target integrity than the sender, and every UIAccess target. Only a
/// target passing every check is admitted. The shipped app runs unelevated;
/// the unconditional target denials keep the policy fail-closed if launched
/// under an administrator token by mistake.
pub fn evaluate_target(observation: &TargetObservation) -> Result<AdmittedTarget, TargetRefusal> {
    let window = match &observation.foreground {
        Foreground::None => return Err(TargetRefusal::NoForeground),
        Foreground::SecureDesktop => return Err(TargetRefusal::SecureDesktop),
        Foreground::Window(window) => window,
    };
    if window.process_id == 0 || window.hwnd == 0 {
        return Err(TargetRefusal::TargetUnverifiable);
    }
    if window.process_id == observation.own_process_id {
        return Err(TargetRefusal::OwnProcess);
    }
    if is_own_app_id(&window.app_id) {
        return Err(TargetRefusal::OwnAppId);
    }
    let sender = observation
        .sender
        .as_ref()
        .ok_or(TargetRefusal::SenderUnverifiable)?;
    if sender.process_id != observation.own_process_id {
        return Err(TargetRefusal::SenderUnverifiable);
    }
    if window.address.trim().is_empty() {
        return Err(TargetRefusal::TargetUnverifiable);
    }
    let target = window
        .security
        .as_ref()
        .ok_or(TargetRefusal::TargetUnverifiable)?;
    if target.process_id != window.process_id {
        return Err(TargetRefusal::TargetUnverifiable);
    }
    if target.protected_process {
        return Err(TargetRefusal::ProtectedTarget);
    }
    if target.session_id != sender.session_id {
        return Err(TargetRefusal::DifferentSession);
    }
    if target.elevated {
        return Err(TargetRefusal::ElevatedTarget);
    }
    if target.integrity_rid > sender.integrity_rid {
        return Err(TargetRefusal::HigherIntegrity);
    }
    if target.ui_access {
        return Err(TargetRefusal::UIAccessTarget);
    }
    Ok(AdmittedTarget {
        hwnd: window.hwnd,
        process_id: window.process_id,
        app_id: window.app_id.clone(),
        address: window.address.clone(),
    })
}

/// Platform seam for observing the foreground target. Production is
/// [`SystemTargetProbe`]; tests inject fake observations and never query a
/// real window.
pub trait TargetProbe: Send + Sync {
    fn observe(&self) -> TargetObservation;
}

/// Production target probe over real Win32 foreground, desktop, process and
/// token APIs. Any failed query becomes `None`/`SecureDesktop`, which policy
/// refuses (fail closed).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTargetProbe;

impl SystemTargetProbe {
    pub const fn new() -> Self {
        Self
    }
}

impl TargetProbe for SystemTargetProbe {
    fn observe(&self) -> TargetObservation {
        let own_process_id = unsafe { GetCurrentProcessId() };
        let sender = inspect_process(own_process_id).security;
        let foreground = observe_foreground(own_process_id);
        TargetObservation {
            own_process_id,
            sender,
            foreground,
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct DesktopHandle(HDESK);

impl Drop for DesktopHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseDesktop(self.0) };
    }
}

fn input_desktop_is_default() -> bool {
    let desktop =
        match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
            Ok(desktop) => desktop,
            Err(_) => return false,
        };
    let _guard = DesktopHandle(desktop);
    let mut name = [0u16; 128];
    let mut needed = 0u32;
    let capacity = (name.len() * size_of::<u16>()) as u32;
    if unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            capacity,
            Some(&mut needed),
        )
    }
    .is_err()
    {
        return false;
    }
    let units = (needed as usize / size_of::<u16>()).min(name.len());
    let end = name[..units]
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units);
    match String::from_utf16(&name[..end]) {
        Ok(desktop_name) => desktop_name.eq_ignore_ascii_case("Default"),
        Err(_) => false,
    }
}

struct InspectedProcess {
    security: Option<ProcessSecurity>,
    image_name: Option<String>,
}

fn token_u32(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<u32> {
    let mut value = 0u32;
    let mut returned = 0u32;
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some((&mut value as *mut u32).cast()),
            size_of::<u32>() as u32,
            &mut returned,
        )
    }
    .ok()?;
    Some(value)
}

fn token_integrity_rid(token: HANDLE) -> Option<u32> {
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }
    let words = (needed as usize).div_ceil(size_of::<usize>());
    let mut buffer: Vec<usize> = vec![0; words];
    let mut returned = 0u32;
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut returned,
        )
    }
    .ok()?;
    let label = unsafe { &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let sid = label.Label.Sid;
    if sid.0.is_null() || !unsafe { IsValidSid(sid) }.as_bool() {
        return None;
    }
    let count_pointer = unsafe { GetSidSubAuthorityCount(sid) };
    if count_pointer.is_null() {
        return None;
    }
    let count = unsafe { *count_pointer };
    if count == 0 {
        return None;
    }
    let rid_pointer = unsafe { GetSidSubAuthority(sid, u32::from(count - 1)) };
    if rid_pointer.is_null() {
        return None;
    }
    Some(unsafe { *rid_pointer })
}

fn query_process_security(process: HANDLE, process_id: u32) -> Option<ProcessSecurity> {
    let mut raw_token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw_token) }.ok()?;
    let token_guard = OwnedHandle(raw_token);
    let token = token_guard.0;

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .ok()?;
    let ui_access = token_u32(token, TokenUIAccess)? != 0;
    let session_id = token_u32(token, TokenSessionId)?;
    let integrity_rid = token_integrity_rid(token)?;

    let mut protection = PROCESS_PROTECTION_LEVEL_INFORMATION::default();
    unsafe {
        GetProcessInformation(
            process,
            ProcessProtectionLevelInfo,
            (&mut protection as *mut PROCESS_PROTECTION_LEVEL_INFORMATION).cast(),
            size_of::<PROCESS_PROTECTION_LEVEL_INFORMATION>() as u32,
        )
    }
    .ok()?;
    Some(ProcessSecurity {
        process_id,
        elevated: elevation.TokenIsElevated != 0,
        integrity_rid,
        ui_access,
        session_id,
        protected_process: protection.ProtectionLevel != PROTECTION_LEVEL_NONE,
    })
}

fn inspect_process(process_id: u32) -> InspectedProcess {
    let fallback_name = format!("pid-{process_id}");
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }
    {
        Ok(handle) => OwnedHandle(handle),
        Err(_) => {
            return InspectedProcess {
                security: None,
                image_name: Some(fallback_name),
            };
        }
    };
    let security = query_process_security(process.0, process_id);
    let mut buffer = vec![0u16; 32768];
    let mut length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
    let image_name = match unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    } {
        Ok(()) => {
            let end = (length as usize).min(buffer.len());
            String::from_utf16(&buffer[..end])
                .ok()
                .and_then(|path| {
                    Path::new(&path)
                        .file_name()
                        .map(|name| name.to_string_lossy().to_ascii_lowercase())
                })
                .filter(|name| !name.is_empty())
        }
        Err(_) => None,
    };
    InspectedProcess {
        security,
        image_name: Some(image_name.unwrap_or(fallback_name)),
    }
}

fn observe_foreground(own_process_id: u32) -> Foreground {
    if !input_desktop_is_default() {
        return Foreground::SecureDesktop;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return Foreground::None;
    }
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return Foreground::None;
    }
    let mut process_id = 0u32;
    let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
    if thread_id == 0 || process_id == 0 {
        return Foreground::None;
    }
    let address = format!("win:{:016x}:{process_id}", hwnd.0 as usize);
    let hwnd_key = hwnd.0 as usize as isize;
    if process_id == own_process_id {
        return Foreground::Window(ObservedWindow {
            hwnd: hwnd_key,
            process_id,
            app_id: OWN_APP_ID.to_string(),
            address,
            security: None,
        });
    }
    let inspected = inspect_process(process_id);
    Foreground::Window(ObservedWindow {
        hwnd: hwnd_key,
        process_id,
        app_id: inspected
            .image_name
            .unwrap_or_else(|| format!("pid-{process_id}")),
        address,
        security: inspected.security,
    })
}

// ---------------------------------------------------------------------------
// Production Windows input: AddonClient + WindowProbe
// ---------------------------------------------------------------------------

/// A token issued for one admitted target. The token string never contains the
/// handle or process id; those stay in this private binding.
struct IssuedToken {
    token: String,
    target: AdmittedTarget,
}

struct FocusState {
    nonce_a: u64,
    nonce_b: u64,
    counter: u64,
    issued: Option<IssuedToken>,
}

impl FocusState {
    fn new() -> Self {
        let first = RandomState::new();
        let second = RandomState::new();
        let seed = (std::process::id(), 0x5753_4352_4942_4501u64);
        let nonce_a = first.hash_one(seed);
        let nonce_b = second.hash_one((nonce_a, 0x9E37_79B9_7F4A_7C15u64));
        Self {
            nonce_a: if nonce_a == 0 {
                0x243F_6A88_85A3_08D3
            } else {
                nonce_a
            },
            nonce_b: if nonce_b == 0 {
                0x1319_8A2E_0370_7344
            } else {
                nonce_b
            },
            counter: 0,
            issued: None,
        }
    }

    fn mint_token(&mut self) -> String {
        self.counter = self.counter.wrapping_add(1);
        let mixed = self
            .nonce_a
            .rotate_left(17)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ self.nonce_b.rotate_right(29)
            ^ self.counter.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        format!(
            "winfocus-{:016x}{:016x}",
            self.nonce_b ^ mixed.rotate_left(7),
            mixed ^ self.nonce_a.rotate_right(13)
        )
    }
}

/// Production Windows input engine behind the core seams.
///
/// [`WindowsInput::system`] is the real thing: [`SystemTargetProbe`] observes
/// real Win32 foreground/token facts and [`SendInputBackend`] types Unicode
/// with `SendInput`. [`WindowsInput::with_parts`] swaps in a fake
/// [`TargetProbe`] / [`UnicodeBackend`] for deterministic tests.
///
/// It implements both [`AddonClient`] and [`WindowProbe`]. Pass
/// `Arc<WindowsInput>` clones into `Router::new(addon, window_probe, …)` (the
/// core already implements both traits for `Arc<T>`).
pub struct WindowsInput<T: TargetProbe = SystemTargetProbe, B: UnicodeBackend = SendInputBackend> {
    targets: T,
    unicode: UnicodeInjector<B>,
    state: Mutex<FocusState>,
}

/// The production `AddonClient` specialization of [`WindowsInput`].
pub type WindowsAddon = WindowsInput<SystemTargetProbe, SendInputBackend>;

impl WindowsInput<SystemTargetProbe, SendInputBackend> {
    /// Production input engine: real focus/token checks and real Unicode
    /// `SendInput`.
    pub fn system() -> Self {
        Self::with_parts(SystemTargetProbe, SendInputBackend)
    }
}

impl<T: TargetProbe, B: UnicodeBackend> WindowsInput<T, B> {
    /// Build an engine over explicit seams. With fake parts it never queries
    /// real windows and never sends real input.
    pub fn with_parts(targets: T, backend: B) -> Self {
        Self {
            targets,
            unicode: UnicodeInjector::new(backend),
            state: Mutex::new(FocusState::new()),
        }
    }

    /// Like [`WindowsInput::with_parts`] with an explicit chunk size.
    pub fn with_parts_and_chunk_units(targets: T, backend: B, chunk_units: usize) -> Self {
        Self {
            targets,
            unicode: UnicodeInjector::with_chunk_units(backend, chunk_units),
            state: Mutex::new(FocusState::new()),
        }
    }

    fn invalidate_if_changed(
        state: &mut FocusState,
        decision: &Result<AdmittedTarget, TargetRefusal>,
    ) {
        let still_same = match (&state.issued, decision) {
            (Some(issued), Ok(current)) => issued.target == *current,
            _ => false,
        };
        if !still_same {
            state.issued = None;
        }
    }

    /// Raw `GetFocusToken` equivalent: a fresh opaque token for an admitted
    /// external target, an empty string when there is no usable input target
    /// (no foreground, secure desktop, own window), or a safe failure for a
    /// non-injectable external target. Every call replaces the previous token.
    fn issue_focus_token(&self) -> Result<String, AddonError> {
        let mut state = lock(&self.state);
        state.issued = None;
        let observation = self.targets.observe();
        match evaluate_target(&observation) {
            Ok(target) => {
                let token = state.mint_token();
                state.issued = Some(IssuedToken {
                    token: token.clone(),
                    target,
                });
                Ok(token)
            }
            Err(
                TargetRefusal::NoForeground
                | TargetRefusal::SecureDesktop
                | TargetRefusal::OwnProcess
                | TargetRefusal::OwnAppId,
            ) => Ok(String::new()),
            Err(refusal) => Err(AddonError::Failed(format!(
                "the foreground window is not an injectable Windows input target ({refusal})"
            ))),
        }
    }

    /// Token-checked verification. On any mismatch the issued token is cleared
    /// so a stale token can never be reused after the target moved away.
    fn verify_token(
        &self,
        state: &mut FocusState,
        token: &str,
    ) -> Result<AdmittedTarget, AddonError> {
        if token.is_empty() {
            return Err(AddonError::FocusLost);
        }
        let token_matches = state
            .issued
            .as_ref()
            .is_some_and(|issued| issued.token == token);
        if !token_matches {
            return Err(AddonError::FocusLost);
        }
        let observation = self.targets.observe();
        let current = match evaluate_target(&observation) {
            Ok(current) => current,
            Err(_) => {
                state.issued = None;
                return Err(AddonError::FocusLost);
            }
        };
        let same_target = state
            .issued
            .as_ref()
            .is_some_and(|issued| issued.target == current);
        if !same_target {
            state.issued = None;
            return Err(AddonError::FocusLost);
        }
        Ok(current)
    }

    /// Token-checked no-op. Valid tokens succeed without touching the target
    /// (D3 partials are overlay-only); stale tokens are `FocusLost`.
    fn preedit_noop(&self, token: &str, text: &str) -> Result<(), AddonError> {
        let _ = text;
        let mut state = lock(&self.state);
        self.verify_token(&mut state, token).map(|_| ())
    }

    /// Token-checked commit. Re-observes the foreground and token binding,
    /// then types `text` exactly once through Unicode `SendInput`. The state
    /// lock serializes token invalidation and insertion; a failed insertion
    /// also clears the token so the same commit can never be retried blindly.
    fn commit_verified(&self, token: &str, text: &str) -> Result<(), AddonError> {
        let mut state = lock(&self.state);
        self.verify_token(&mut state, token)?;
        if text.is_empty() {
            return Ok(());
        }
        match self.unicode.type_text(text) {
            Ok(()) => Ok(()),
            Err(error) => {
                state.issued = None;
                Err(AddonError::Failed(format!(
                    "Windows Unicode insertion failed: {error}"
                )))
            }
        }
    }

    fn probe_self(&self) -> Result<(), AddonError> {
        let observation = self.targets.observe();
        match observation.sender {
            Some(sender) if sender.process_id == observation.own_process_id => Ok(()),
            _ => Err(AddonError::Failed(
                "the Windows input engine cannot verify its own process token".to_string(),
            )),
        }
    }

    async fn active_window(&self) -> Result<Window, InjectError> {
        let mut state = lock(&self.state);
        let observation = self.targets.observe();
        let decision = evaluate_target(&observation);
        // Observing any target other than the token's admitted target, or a
        // target that is no longer admitted, invalidates the token.
        Self::invalidate_if_changed(&mut state, &decision);
        match &observation.foreground {
            Foreground::Window(window) => {
                let own = window.process_id == observation.own_process_id
                    || is_own_app_id(&window.app_id);
                let app_id = if own {
                    OWN_APP_ID.to_string()
                } else if window.app_id.trim().is_empty() {
                    format!("pid-{}", window.process_id)
                } else {
                    window.app_id.clone()
                };
                let address = if window.address.trim().is_empty() {
                    format!("win-hwnd-{:x}", window.hwnd as usize)
                } else {
                    window.address.clone()
                };
                Ok(Window::new(address, app_id))
            }
            Foreground::None | Foreground::SecureDesktop => Err(InjectError::NoWindow),
        }
    }
}

impl<T: TargetProbe, B: UnicodeBackend> AddonClient for WindowsInput<T, B> {
    fn focus_token(&self) -> AddonFuture<'_, Result<String, AddonError>> {
        Box::pin(async move { self.issue_focus_token() })
    }

    fn set_preedit_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async move { self.preedit_noop(token, text) })
    }

    fn commit_string_for<'a>(
        &'a self,
        token: &'a str,
        text: &'a str,
    ) -> AddonFuture<'a, Result<(), AddonError>> {
        Box::pin(async move { self.commit_verified(token, text) })
    }

    fn probe(&self) -> AddonFuture<'_, Result<(), AddonError>> {
        Box::pin(async move { self.probe_self() })
    }
}

impl<T: TargetProbe, B: UnicodeBackend> WindowProbe for WindowsInput<T, B> {
    async fn active(&self) -> Result<Window, InjectError> {
        self.active_window().await
    }

    fn can_verify_target(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Clipboard fallback: text-only CF_UNICODETEXT, bounded retry, no synthetic paste
// ---------------------------------------------------------------------------

const CLIPBOARD_MAX_ATTEMPTS: u32 = 8;
const CLIPBOARD_FIRST_DELAY: Duration = Duration::from_millis(8);
const CLIPBOARD_MAX_DELAY: Duration = Duration::from_millis(64);

/// Convert text to the NUL-terminated UTF-16 buffer required by
/// `CF_UNICODETEXT`, including surrogate pairs. `U+0000` inside the text is
/// refused because clipboard text is NUL-terminated and would be truncated.
pub fn encode_clipboard_text(text: &str) -> Result<Vec<u16>, String> {
    if text.contains('\0') {
        return Err("clipboard text cannot contain a NUL character".to_string());
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    Ok(units)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClipboardAttemptError {
    retryable: bool,
    detail: String,
}

impl ClipboardAttemptError {
    fn retryable(detail: impl Into<String>) -> Self {
        Self {
            retryable: true,
            detail: detail.into(),
        }
    }

    fn fatal(detail: impl Into<String>) -> Self {
        Self {
            retryable: false,
            detail: detail.into(),
        }
    }
}

/// Bounded exponential-backoff retry around one blocking clipboard attempt.
fn run_clipboard_retry<T>(
    mut attempt: impl FnMut() -> Result<T, ClipboardAttemptError>,
    mut sleep: impl FnMut(Duration),
) -> Result<T, ClipboardAttemptError> {
    let mut delay = CLIPBOARD_FIRST_DELAY;
    let mut last_error: Option<ClipboardAttemptError> = None;
    for attempt_number in 1..=CLIPBOARD_MAX_ATTEMPTS {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                let can_retry = error.retryable && attempt_number < CLIPBOARD_MAX_ATTEMPTS;
                last_error = Some(error);
                if !can_retry {
                    break;
                }
                sleep(delay);
                delay = delay.saturating_mul(2).min(CLIPBOARD_MAX_DELAY);
            }
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Err(ClipboardAttemptError::fatal(
            "the clipboard could not be updated",
        )),
    }
}

struct GlobalAllocation {
    handle: HGLOBAL,
    owned: bool,
}

impl Drop for GlobalAllocation {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                let _ = GlobalFree(Some(self.handle));
            }
        }
    }
}

struct ClipboardSession;

impl Drop for ClipboardSession {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// One blocking Win32 clipboard transaction. The HGLOBAL is freed on every
/// failure path and ownership transfers to the clipboard only after
/// `SetClipboardData` succeeds. Errors never include the text.
fn write_clipboard_once(units: &[u16]) -> Result<(), ClipboardAttemptError> {
    let Some(bytes) = units.len().checked_mul(size_of::<u16>()) else {
        return Err(ClipboardAttemptError::fatal(
            "clipboard text is too large to allocate",
        ));
    };
    if bytes > isize::MAX as usize {
        return Err(ClipboardAttemptError::fatal(
            "clipboard text is too large to allocate",
        ));
    }
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|error| {
            ClipboardAttemptError::fatal(format!("cannot allocate clipboard memory: {error}"))
        })?;
        let mut allocation = GlobalAllocation {
            handle,
            owned: true,
        };
        let destination = GlobalLock(handle);
        if destination.is_null() {
            return Err(ClipboardAttemptError::fatal(format!(
                "cannot lock clipboard memory: {}",
                windows::core::Error::from_thread()
            )));
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), destination.cast::<u16>(), units.len());
        GlobalUnlock(handle).map_err(|error| {
            ClipboardAttemptError::fatal(format!("cannot unlock clipboard memory: {error}"))
        })?;

        OpenClipboard(None).map_err(|error| {
            ClipboardAttemptError::retryable(format!("cannot open the clipboard: {error}"))
        })?;
        let _session = ClipboardSession;
        EmptyClipboard().map_err(|error| {
            ClipboardAttemptError::retryable(format!("cannot empty the clipboard: {error}"))
        })?;
        match SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(handle.0))) {
            Ok(_) => {
                // The clipboard now owns the global memory.
                allocation.owned = false;
                Ok(())
            }
            Err(error) => Err(ClipboardAttemptError::retryable(format!(
                "cannot set clipboard text: {error}"
            ))),
        }
    }
}

/// Platform seam for the clipboard copy. Production is
/// [`Win32ClipboardBackend`]; tests use a recording fake and never touch the
/// real clipboard.
pub trait ClipboardBackend: Send + Sync + 'static {
    /// Blocking text-only store. Called on a blocking worker when a Tokio
    /// runtime is available. Error strings are safe to show and never contain
    /// the text being copied.
    fn store_text(&self, text: &str) -> Result<(), String>;
}

/// Production `CF_UNICODETEXT` writer: `GlobalAlloc(GMEM_MOVEABLE)`,
/// `GlobalLock`/copy/`GlobalUnlock`, `OpenClipboard`, `EmptyClipboard`,
/// `SetClipboardData`, `CloseClipboard`, with bounded retry around clipboard
/// contention. Never reads or restores other formats and never sends paste.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32ClipboardBackend;

impl Win32ClipboardBackend {
    pub const fn new() -> Self {
        Self
    }
}

impl ClipboardBackend for Win32ClipboardBackend {
    fn store_text(&self, text: &str) -> Result<(), String> {
        let units = encode_clipboard_text(text)?;
        run_clipboard_retry(|| write_clipboard_once(&units), thread::sleep)
            .map_err(|error| error.detail)
    }
}

/// Win32 text-only clipboard fallback behind [`PasteSink`].
///
/// Only [`PasteSink::copy`] stores the transcript as `CF_UNICODETEXT`.
/// [`PasteSink::paste`] is explicitly refused (the T06 clipboard-only route),
/// so `clipboard = restore` and `paste_settle_ms` are inert exactly as on
/// Linux; there is no restore and no synthetic paste chord.
pub struct WindowsClipboard<B: ClipboardBackend = Win32ClipboardBackend> {
    backend: Arc<B>,
}

impl<B: ClipboardBackend> WindowsClipboard<B> {
    /// Use an explicit backend (a recording fake in tests).
    pub fn with_backend(backend: B) -> Self {
        Self {
            backend: Arc::new(backend),
        }
    }
}

impl WindowsClipboard<Win32ClipboardBackend> {
    /// Production text-only Win32 clipboard.
    pub fn system() -> Self {
        Self::with_backend(Win32ClipboardBackend)
    }

    /// Drop-in construction for the Linux `WaylandClipboard::from_settings`
    /// wiring. Under the T06 clipboard-only route `clipboard = restore` and
    /// `paste_settle_ms` are intentionally ignored.
    pub fn from_settings(_settings: &InjectSettings) -> Self {
        Self::system()
    }
}

impl Default for WindowsClipboard<Win32ClipboardBackend> {
    fn default() -> Self {
        Self::system()
    }
}

impl<B: ClipboardBackend> PasteSink for WindowsClipboard<B> {
    async fn copy(&self, text: &str) -> Result<(), InjectError> {
        let backend = Arc::clone(&self.backend);
        let owned = text.to_owned();
        let stored = match tokio::runtime::Handle::try_current() {
            Ok(handle) => match handle
                .spawn_blocking(move || backend.store_text(&owned))
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    return Err(InjectError::Clipboard(format!(
                        "the clipboard worker stopped: {error}"
                    )));
                }
            },
            // No Tokio runtime: the caller already accepts blocking work.
            Err(_) => backend.store_text(&owned),
        };
        stored.map_err(InjectError::Clipboard)
    }

    async fn paste(&self, text: &str) -> Result<(), InjectError> {
        let _ = text;
        Err(InjectError::Paste(
            "synthetic paste is disabled; Windows types text through Unicode insertion or copies it to the clipboard"
                .to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests: pure state machine, fake SendInput, fake targets, no real clipboard
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inject::{DictationVerb, Notifier, Router, StartOutcome, StopOutcome};
    use crate::settings::InjectMode;
    use std::collections::VecDeque;

    // ----- Right Alt state machine -----

    fn altgr_modifiers() -> ModifierState {
        ModifierState {
            ctrl: true,
            ..ModifierState::default()
        }
    }

    #[test]
    fn hold_starts_once_after_threshold_and_stops_once_on_release() {
        let mut machine = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
        assert!(machine.is_idle());
        assert!(!machine.timer_armed());

        assert!(machine.on_input(0, HookInput::right_alt(true)).is_empty());
        assert!(machine.is_pending());
        assert!(machine.timer_armed());
        assert!(machine.on_tick(349).is_empty());
        assert!(machine.is_pending());
        assert_eq!(machine.on_tick(350), vec![RightAltSignal::Start]);
        assert!(machine.is_holding());
        // The timer stays armed as a release watchdog while holding.
        assert!(machine.timer_armed());
        assert!(machine.on_tick(700).is_empty());

        // Auto-repeat key-downs neither restart the timer nor emit anything.
        assert!(machine.on_input(360, HookInput::right_alt(true)).is_empty());
        assert!(machine.on_input(400, HookInput::right_alt(true)).is_empty());
        assert_eq!(
            machine.on_input(900, HookInput::right_alt(false)),
            vec![RightAltSignal::Stop]
        );
        assert!(machine.is_idle());
        assert!(!machine.timer_armed());

        // A duplicate release and late ticks are harmless.
        assert!(
            machine
                .on_input(910, HookInput::right_alt(false))
                .is_empty()
        );
        assert!(machine.on_tick(2_000).is_empty());
    }

    #[test]
    fn hold_short_clean_tap_toggles_once_without_starting_a_hold() {
        let mut machine = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
        assert!(machine.on_input(0, HookInput::right_alt(true)).is_empty());
        assert!(machine.on_tick(349).is_empty());
        assert_eq!(
            machine.on_input(349, HookInput::right_alt(false)),
            vec![RightAltSignal::Toggle]
        );
        assert!(!machine.timer_armed());
        assert!(machine.on_tick(400).is_empty());
        assert!(machine.on_tick(10_000).is_empty());
        // A duplicate key-up cannot toggle a second time.
        assert!(
            machine
                .on_input(10_100, HookInput::right_alt(false))
                .is_empty()
        );
    }

    #[test]
    fn toggle_emits_once_per_clean_release_and_ignores_repeats() {
        let mut machine = RightAltMachine::new(RightAltMode::Toggle, DEFAULT_HOLD_THRESHOLD);
        assert!(machine.on_input(0, HookInput::right_alt(true)).is_empty());
        assert!(machine.timer_armed());
        assert!(machine.on_input(100, HookInput::right_alt(true)).is_empty());
        // A held toggle tap is still a clean tap while the key stays down.
        assert!(machine.on_tick(400).is_empty());
        assert!(machine.is_pending());
        assert_eq!(
            machine.on_input(700, HookInput::right_alt(false)),
            vec![RightAltSignal::Toggle]
        );
        assert!(machine.is_idle());
        assert!(!machine.timer_armed());
        assert!(
            machine
                .on_input(710, HookInput::right_alt(false))
                .is_empty()
        );

        // A second clean press (even a long one) toggles exactly once more.
        assert!(
            machine
                .on_input(1_000, HookInput::right_alt(true))
                .is_empty()
        );
        assert!(machine.on_tick(2_000).is_empty());
        assert!(
            machine
                .on_input(2_000, HookInput::right_alt(true))
                .is_empty()
        );
        assert_eq!(
            machine.on_input(5_000, HookInput::right_alt(false)),
            vec![RightAltSignal::Toggle]
        );
        assert!(machine.on_tick(6_000).is_empty());
    }

    #[test]
    fn altgr_and_modifier_chords_are_cancelled() {
        for mode in [RightAltMode::Hold, RightAltMode::Toggle] {
            // Ctrl already down when Right Alt goes down (classic AltGr).
            let mut machine = RightAltMachine::new(mode, DEFAULT_HOLD_THRESHOLD);
            assert!(
                machine
                    .on_input(
                        0,
                        HookInput::right_alt(true).with_modifiers(altgr_modifiers())
                    )
                    .is_empty()
            );
            assert!(machine.on_tick(1_000).is_empty());
            assert!(machine.on_input(1_000, HookInput::other(true)).is_empty());
            assert!(machine.on_input(1_050, HookInput::other(false)).is_empty());
            assert!(machine.on_tick(2_000).is_empty());
            assert!(
                machine
                    .on_input(2_100, HookInput::right_alt(false))
                    .is_empty()
            );
            assert!(machine.is_idle());

            // Right Alt down first, then Ctrl or a character while pending.
            let mut machine = RightAltMachine::new(mode, DEFAULT_HOLD_THRESHOLD);
            assert!(machine.on_input(0, HookInput::right_alt(true)).is_empty());
            assert!(
                machine
                    .on_input(80, HookInput::other(true).with_modifiers(altgr_modifiers()))
                    .is_empty()
            );
            assert!(machine.on_tick(400).is_empty());
            assert!(machine.on_tick(1_000).is_empty());
            assert!(machine.on_input(1_100, HookInput::other(false)).is_empty());
            assert!(
                machine
                    .on_input(1_150, HookInput::right_alt(false))
                    .is_empty()
            );
            assert!(machine.on_tick(2_000).is_empty());

            // A letter/chord other key first, then Right Alt.
            let mut machine = RightAltMachine::new(mode, DEFAULT_HOLD_THRESHOLD);
            let held_letter = ModifierState {
                other_key_down: true,
                ..ModifierState::default()
            };
            assert!(
                machine
                    .on_input(0, HookInput::right_alt(true).with_modifiers(held_letter))
                    .is_empty()
            );
            assert!(machine.on_tick(1_000).is_empty());
            assert!(
                machine
                    .on_input(1_100, HookInput::right_alt(false))
                    .is_empty()
            );
        }

        // Every modifier kind (and LeftAlt+RightAlt, the stock pair) disarms.
        let contexts = [
            ModifierState {
                ctrl: true,
                ..ModifierState::default()
            },
            ModifierState {
                shift: true,
                ..ModifierState::default()
            },
            ModifierState {
                left_alt: true,
                ..ModifierState::default()
            },
            ModifierState {
                win: true,
                ..ModifierState::default()
            },
            ModifierState {
                other_key_down: true,
                ..ModifierState::default()
            },
        ];
        for modifiers in contexts {
            let mut hold = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
            let mut toggle = RightAltMachine::new(RightAltMode::Toggle, DEFAULT_HOLD_THRESHOLD);
            for machine in [&mut hold, &mut toggle] {
                assert!(
                    machine
                        .on_input(0, HookInput::right_alt(true).with_modifiers(modifiers))
                        .is_empty()
                );
                assert!(machine.on_tick(1_000).is_empty());
                assert!(
                    machine
                        .on_input(1_000, HookInput::right_alt(false))
                        .is_empty()
                );
                assert!(machine.is_idle());
            }
        }
    }

    #[test]
    fn hold_stops_immediately_if_a_chord_key_arrives_after_start() {
        let mut machine = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
        assert!(machine.on_input(0, HookInput::right_alt(true)).is_empty());
        assert_eq!(machine.on_tick(350), vec![RightAltSignal::Start]);
        assert_eq!(
            machine.on_input(380, HookInput::other(true)),
            vec![RightAltSignal::Stop]
        );
        // Auto-repeat of the chord key and Right Alt's release add nothing.
        assert!(machine.on_input(430, HookInput::other(true)).is_empty());
        assert!(machine.on_tick(700).is_empty());
        assert!(machine.on_input(800, HookInput::other(false)).is_empty());
        assert!(
            machine
                .on_input(850, HookInput::right_alt(false))
                .is_empty()
        );
        assert!(machine.is_idle());
        assert!(machine.on_tick(2_000).is_empty());
    }

    #[test]
    fn injected_events_are_ignored_for_triggers_and_cancellation() {
        let mut hold = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
        // Injected Right Alt alone never arms or starts anything.
        assert!(
            hold.on_input(0, HookInput::right_alt(true).injected())
                .is_empty()
        );
        assert!(!hold.timer_armed());
        assert!(hold.on_tick(350).is_empty());
        assert!(
            hold.on_input(400, HookInput::right_alt(false).injected())
                .is_empty()
        );

        // Clean press pending: injected chord/other events are invisible.
        assert!(hold.on_input(1_000, HookInput::right_alt(true)).is_empty());
        assert!(
            hold.on_input(1_050, HookInput::other(true).injected())
                .is_empty()
        );
        assert_eq!(hold.on_tick(1_350), vec![RightAltSignal::Start]);
        // Our own Unicode typing is injected VK_PACKET events: ignored, so
        // live typing never cancels the hold that triggered it.
        assert!(
            hold.on_input(1_400, HookInput::other(true).injected())
                .is_empty()
        );
        assert!(
            hold.on_input(1_450, HookInput::right_alt(false).injected())
                .is_empty()
        );
        assert!(hold.is_holding());
        assert!(hold.on_tick(1_700).is_empty());
        assert_eq!(
            hold.on_input(1_800, HookInput::right_alt(false)),
            vec![RightAltSignal::Stop]
        );

        let mut toggle = RightAltMachine::new(RightAltMode::Toggle, DEFAULT_HOLD_THRESHOLD);
        assert!(
            toggle
                .on_input(0, HookInput::right_alt(true).injected())
                .is_empty()
        );
        assert!(
            toggle
                .on_input(100, HookInput::right_alt(false).injected())
                .is_empty()
        );
        assert!(toggle.on_input(200, HookInput::right_alt(true)).is_empty());
        assert!(toggle.on_tick(300).is_empty());
        assert_eq!(
            toggle.on_input(350, HookInput::right_alt(false)),
            vec![RightAltSignal::Toggle]
        );
    }

    #[test]
    fn shutdown_stops_active_hold_once_and_discards_pending_state() {
        let mut holding = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
        assert!(holding.on_input(0, HookInput::right_alt(true)).is_empty());
        assert_eq!(holding.on_tick(350), vec![RightAltSignal::Start]);
        assert_eq!(holding.on_shutdown(), vec![RightAltSignal::Stop]);
        assert!(holding.is_idle());
        assert!(!holding.timer_armed());
        assert!(holding.on_shutdown().is_empty());
        assert!(holding.on_tick(1_000).is_empty());
        assert!(
            holding
                .on_input(1_100, HookInput::right_alt(false))
                .is_empty()
        );

        let mut pending = RightAltMachine::new(RightAltMode::Hold, DEFAULT_HOLD_THRESHOLD);
        assert!(pending.on_input(0, HookInput::right_alt(true)).is_empty());
        assert!(pending.on_shutdown().is_empty());
        assert!(!pending.timer_armed());
        assert!(pending.on_tick(350).is_empty());

        let mut toggling = RightAltMachine::new(RightAltMode::Toggle, DEFAULT_HOLD_THRESHOLD);
        assert!(toggling.on_input(0, HookInput::right_alt(true)).is_empty());
        assert!(toggling.on_shutdown().is_empty());
        assert!(
            toggling
                .on_input(100, HookInput::right_alt(false))
                .is_empty()
        );
        assert!(toggling.is_idle());
    }

    #[test]
    fn hook_key_classification_selects_right_alt_only() {
        assert_eq!(
            classify_hook_key(u32::from(VK_RMENU.0), true),
            HookKey::RightAlt
        );
        assert_eq!(
            classify_hook_key(u32::from(VK_MENU.0), true),
            HookKey::RightAlt
        );
        assert_eq!(
            classify_hook_key(u32::from(VK_MENU.0), false),
            HookKey::Other
        );
        assert_eq!(
            classify_hook_key(u32::from(VK_LMENU.0), false),
            HookKey::Other
        );
        assert_eq!(
            classify_hook_key(u32::from(VK_LCONTROL.0), false),
            HookKey::Other
        );
        assert_eq!(classify_hook_key(0x41, false), HookKey::Other);
        // Synthesized Unicode is VK_PACKET, never Right Alt.
        assert_eq!(classify_hook_key(0xE7, false), HookKey::Other);
    }

    // ----- Non-Right-Alt consuming shortcut machine -----

    fn shortcut_key(vk: u16, pressed: bool) -> ShortcutInput {
        ShortcutInput::key(vk, pressed)
    }

    fn assert_start_and_consume(transition: ShortcutTransition) {
        assert_eq!(
            transition,
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Start),
            }
        );
    }

    #[test]
    fn hook_config_defaults_to_right_alt_and_carries_selectable_shortcut() {
        let default = RightAltHookConfig::default();
        assert!(default.shortcut.is_right_alt());
        assert_eq!(default.mode, RightAltMode::Hold);
        assert_eq!(default.hold_threshold, DEFAULT_HOLD_THRESHOLD);
        assert!(RightAltHookConfig::toggle().shortcut.is_right_alt());

        let shortcut = Shortcut::parse("ctrl+shift+space").unwrap();
        let config = RightAltHookConfig::hold()
            .with_mode(RightAltMode::Toggle)
            .with_threshold(Duration::from_millis(120))
            .with_shortcut(shortcut);
        assert_eq!(config.shortcut, shortcut);
        assert_eq!(config.mode, RightAltMode::Toggle);
        assert_eq!(config.hold_threshold, Duration::from_millis(120));
    }

    #[test]
    fn combo_starts_only_with_exact_modifiers_and_consumes_press_repeat_release() {
        let shortcut = Shortcut::parse("ctrl+shift+space").unwrap();
        let trigger = shortcut.key.windows_vk();
        let mut machine = ShortcutMachine::new(shortcut);

        // Missing modifiers leave the trigger unconsumed and do not start.
        assert_eq!(
            machine.on_input(shortcut_key(VK_LCONTROL.0, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default(),
            "a release without a consumed press is never consumed"
        );

        // Adding the missing, exact modifier arms the next fresh press.
        assert_eq!(
            machine.on_input(shortcut_key(VK_LSHIFT.0, true)),
            ShortcutTransition::default()
        );
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert!(machine.is_holding());

        // Auto-repeat is consumed without another Start.
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition {
                consumed: true,
                signal: None,
            }
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition {
                consumed: true,
                signal: None,
            }
        );

        // Trigger release stops once and is consumed; a duplicate release is not.
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
        assert!(!machine.is_holding());
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );

        // A fresh press can hold again; the modifiers are still down.
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
    }

    #[test]
    fn combo_rejects_missing_extra_or_unexpected_modifiers_and_other_keys() {
        let shortcut = Shortcut::parse("ctrl+space").unwrap();
        let trigger = shortcut.key.windows_vk();

        // Extra modifier at press does not start and is not consumed.
        let mut machine = ShortcutMachine::new(shortcut);
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        machine.on_input(shortcut_key(VK_LSHIFT.0, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
        machine.on_input(shortcut_key(VK_LSHIFT.0, false));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );

        // Another physical key already held prevents start until released.
        let mut machine = ShortcutMachine::new(shortcut);
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        machine.on_input(shortcut_key('B' as u16, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
        machine.on_input(shortcut_key('B' as u16, false));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));

        // A bare function key works with no modifiers, but not with extras.
        let f9 = Shortcut::parse("f9").unwrap();
        let trigger = f9.key.windows_vk();
        let mut machine = ShortcutMachine::new(f9);
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
    }

    #[test]
    fn combo_requires_left_alt_and_refuses_right_alt_or_altgr() {
        let alt_space = Shortcut::parse("alt+space").unwrap();
        let trigger = alt_space.key.windows_vk();
        let mut machine = ShortcutMachine::new(alt_space);

        // Physical Right Alt (and generic extended Alt) must not count as Alt.
        machine.on_input(shortcut_key(VK_RMENU.0, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
        machine.on_input(shortcut_key(VK_RMENU.0, false));

        let mut machine = ShortcutMachine::new(alt_space);
        machine.on_input(ShortcutInput::extended_key(VK_MENU.0, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );

        // Physical Left Alt counts.
        let mut machine = ShortcutMachine::new(alt_space);
        machine.on_input(shortcut_key(VK_LMENU.0, true));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
        // Non-extended generic Alt is treated as Left Alt too.
        let mut machine = ShortcutMachine::new(alt_space);
        machine.on_input(shortcut_key(VK_MENU.0, true));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));

        // Right Alt down also prevents a shortcut that does not require Alt.
        let ctrl_space = Shortcut::parse("ctrl+space").unwrap();
        let trigger = ctrl_space.key.windows_vk();
        let mut machine = ShortcutMachine::new(ctrl_space);
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        machine.on_input(shortcut_key(VK_RMENU.0, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
        machine.on_input(shortcut_key(VK_RMENU.0, false));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
    }

    #[test]
    fn combo_stops_on_required_modifier_release_and_other_key_while_consuming_trigger() {
        // Releasing a required modifier stops the hold; the consumed trigger
        // still swallows its repeat and release.
        let shortcut = Shortcut::parse("ctrl+shift+a").unwrap();
        let trigger = shortcut.key.windows_vk();
        let mut machine = ShortcutMachine::new(shortcut);
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        machine.on_input(shortcut_key(VK_LSHIFT.0, true));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(VK_LSHIFT.0, false)),
            ShortcutTransition {
                consumed: false,
                signal: Some(RightAltSignal::Stop),
            }
        );
        assert!(!machine.is_holding());
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition {
                consumed: true,
                signal: None,
            }
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: None,
            }
        );

        // Another physical non-modifier key stops the hold immediately.
        let mut machine = ShortcutMachine::new(shortcut);
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        machine.on_input(shortcut_key(VK_LSHIFT.0, true));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key('B' as u16, true)),
            ShortcutTransition {
                consumed: false,
                signal: Some(RightAltSignal::Stop),
            }
        );
        assert!(!machine.is_holding());
        // Repeats of the trigger and the other key's release add nothing.
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition {
                consumed: true,
                signal: None,
            }
        );
        assert_eq!(
            machine.on_input(shortcut_key('B' as u16, false)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: None,
            }
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
    }

    #[test]
    fn combo_startup_trigger_held_is_disarmed_until_released() {
        let shortcut = Shortcut::parse("f9").unwrap();
        let trigger = shortcut.key.windows_vk();
        let mut machine = ShortcutMachine::with_physical_state(
            shortcut,
            ShortcutPhysicalState {
                trigger_down: true,
                ..ShortcutPhysicalState::default()
            },
        );
        // Repeats of the press that predates the hook do not start and are
        // not consumed; its release is not consumed either.
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
        assert!(!machine.is_holding());
        // The next fresh press is a normal trigger.
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
    }

    #[test]
    fn combo_startup_snapshot_seeds_held_modifiers_and_other_keys() {
        let shortcut = Shortcut::parse("ctrl+space").unwrap();
        let trigger = shortcut.key.windows_vk();
        let mut machine = ShortcutMachine::with_physical_state(
            shortcut,
            ShortcutPhysicalState {
                modifier_vks: vec![VK_LCONTROL.0],
                ..ShortcutPhysicalState::default()
            },
        );
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );

        let mut machine = ShortcutMachine::with_physical_state(
            shortcut,
            ShortcutPhysicalState {
                modifier_vks: vec![VK_LCONTROL.0],
                other_vks: vec!['B' as u16],
                ..ShortcutPhysicalState::default()
            },
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
        machine.on_input(shortcut_key('B' as u16, false));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
    }

    #[test]
    fn combo_ignores_injected_events_and_never_consumes_them() {
        let shortcut = Shortcut::parse("ctrl+a").unwrap();
        let trigger = shortcut.key.windows_vk();

        // An injected trigger press (even with the right modifiers) neither
        // starts nor is consumed.
        let mut machine = ShortcutMachine::new(shortcut);
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true).injected()),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false).injected()),
            ShortcutTransition::default()
        );

        // Injected modifier events do not change the physical state.
        let mut machine = ShortcutMachine::new(shortcut);
        assert_eq!(
            machine.on_input(shortcut_key(VK_LCONTROL.0, true).injected()),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, true)),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );

        // During a real hold, injected release/other-key events do not stop
        // it and are not consumed.
        machine.on_input(shortcut_key(VK_LCONTROL.0, true));
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false).injected()),
            ShortcutTransition::default()
        );
        assert_eq!(
            machine.on_input(shortcut_key('B' as u16, true).injected()),
            ShortcutTransition::default()
        );
        assert!(machine.is_holding());
        // The real release still stops and is consumed.
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
    }

    #[test]
    fn combo_has_no_toggle_and_shutdown_stops_an_active_hold() {
        let f9 = Shortcut::parse("f9").unwrap();
        let trigger = f9.key.windows_vk();

        // A very short tap is Start then Stop, never Toggle.
        let mut machine = ShortcutMachine::new(f9);
        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition {
                consumed: true,
                signal: Some(RightAltSignal::Stop),
            }
        );
        assert_eq!(machine.on_shutdown(), None);

        assert_start_and_consume(machine.on_input(shortcut_key(trigger, true)));
        assert_eq!(machine.on_shutdown(), Some(RightAltSignal::Stop));
        assert!(!machine.is_holding());
        assert_eq!(machine.on_shutdown(), None);
        // After shutdown the old trigger release is not consumed.
        assert_eq!(
            machine.on_input(shortcut_key(trigger, false)),
            ShortcutTransition::default()
        );
    }

    // ----- Unicode SendInput -----

    #[derive(Default)]
    struct RecordingState {
        calls: Mutex<Vec<Vec<UnicodeKeyEvent>>>,
        script: Mutex<VecDeque<Result<usize, UnicodeSendError>>>,
    }

    /// Cloneable fake backend. It records every batch and never calls
    /// `SendInput`.
    #[derive(Clone, Default)]
    struct RecordingBackend {
        state: Arc<RecordingState>,
    }

    impl RecordingBackend {
        fn new() -> Self {
            Self::default()
        }

        fn script(&self, results: impl IntoIterator<Item = Result<usize, UnicodeSendError>>) {
            lock(&self.state.script).extend(results);
        }

        fn take_calls(&self) -> Vec<Vec<UnicodeKeyEvent>> {
            std::mem::take(&mut *lock(&self.state.calls))
        }

        fn call_count(&self) -> usize {
            lock(&self.state.calls).len()
        }
    }

    impl UnicodeBackend for RecordingBackend {
        fn send_key_events(&self, events: &[UnicodeKeyEvent]) -> Result<usize, UnicodeSendError> {
            lock(&self.state.calls).push(events.to_vec());
            match lock(&self.state.script).pop_front() {
                Some(result) => result,
                None => Ok(events.len()),
            }
        }
    }

    fn expected_pairs(text: &str) -> Vec<UnicodeKeyEvent> {
        text.encode_utf16()
            .flat_map(|unit| [UnicodeKeyEvent::down(unit), UnicodeKeyEvent::up(unit)])
            .collect()
    }

    fn units_of(events: &[UnicodeKeyEvent]) -> Vec<u16> {
        events
            .iter()
            .filter(|event| event.kind == UnicodeKeyKind::Down)
            .map(|event| event.unit)
            .collect()
    }

    #[test]
    fn unicode_events_are_utf16_down_up_pairs_for_turkish_and_surrogates() {
        let text = "İstanbul ğüşöç ı 😀 𐐷 café";
        let backend = RecordingBackend::new();
        let injector = UnicodeInjector::new(backend.clone());
        injector.type_text(text).expect("fake backend accepts all");

        let calls = backend.take_calls();
        assert_eq!(calls.len(), 1, "short mixed text fits one batch");
        assert_eq!(calls[0], expected_pairs(text));

        // Surrogate pairs stay adjacent as UTF-16 high then low units.
        let units = units_of(&calls[0]);
        let expected_units: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(units, expected_units);
        let emoji = units
            .windows(2)
            .find(|pair| pair[0] == 0xD83D && pair[1] == 0xDE00)
            .expect("grinning face surrogate pair is intact");
        assert_eq!(emoji.len(), 2);
        assert!(units.contains(&0x0130), "Turkish capital dotted I present");
        assert!(units.contains(&0x0131), "Turkish dotless i present");
        // Only down/up Unicode events exist; the type cannot express a
        // modifier or a virtual-key chord at all.
        for event in &calls[0] {
            assert!(matches!(
                event.kind,
                UnicodeKeyKind::Down | UnicodeKeyKind::Up
            ));
        }
    }

    #[test]
    fn long_text_chunks_stay_bounded_and_never_split_surrogate_pairs() {
        let mut text = "a".repeat(15);
        text.push('😀');
        text.extend(std::iter::repeat_n('b', 40));
        text.push('İ');
        text.extend(std::iter::repeat_n('😀', 80));
        text.push('ı');
        let expected_units: Vec<u16> = text.encode_utf16().collect();

        let chunks = unicode_chunks(&text, 16);
        assert!(chunks.len() > 1);
        let mut concatenated = Vec::new();
        for chunk in &chunks {
            assert!(!chunk.is_empty());
            assert!(
                chunk.len() <= 16,
                "chunk of {} units exceeds limit",
                chunk.len()
            );
            // Decoding each chunk on its own proves no surrogate pair was
            // split at a boundary.
            let decoded = String::from_utf16(chunk).expect("chunk is valid UTF-16");
            concatenated.extend(decoded.encode_utf16());
        }
        assert_eq!(concatenated, expected_units);
        // A chunk may be shorter than the limit only when the next scalar
        // needs two units and would not fit.
        for window in chunks.windows(2) {
            assert!(
                window[0].len() >= 15,
                "only a surrogate boundary may underfill"
            );
        }

        let backend = RecordingBackend::new();
        let injector = UnicodeInjector::with_chunk_units(backend.clone(), 16);
        injector.type_text(&text).expect("all chunks accepted");
        let calls = backend.take_calls();
        assert_eq!(calls.len(), chunks.len());
        for (batch, chunk) in calls.iter().zip(chunks.iter()) {
            assert_eq!(batch.len(), chunk.len() * 2);
            assert_eq!(units_of(batch), *chunk);
            // Every down is immediately followed by its matching up.
            for pair in batch.as_chunks::<2>().0 {
                assert_eq!(pair[0], UnicodeKeyEvent::down(pair[1].unit));
                assert_eq!(pair[1], UnicodeKeyEvent::up(pair[0].unit));
            }
        }
        let all_units: Vec<u16> = calls.iter().flat_map(|batch| units_of(batch)).collect();
        assert_eq!(all_units, expected_units);

        // The default splitter never splits a pair even when asked for one unit.
        let tiny = unicode_chunks("😀x", 1);
        assert_eq!(tiny, vec![vec![0xD83D, 0xDE00], vec![u16::from(b'x')]]);
    }

    #[test]
    fn default_chunking_handles_long_text_without_loss_or_duplication() {
        let text: String = std::iter::repeat_n("Merhaba dünya 😀 ", 500).collect();
        let expected_units: Vec<u16> = text.encode_utf16().collect();
        let backend = RecordingBackend::new();
        let injector = UnicodeInjector::new(backend.clone());
        injector.type_text(&text).expect("long text accepted");
        let calls = backend.take_calls();
        let expected_chunks = unicode_chunks(&text, UNICODE_CHUNK_UNITS);
        assert_eq!(calls.len(), expected_chunks.len());
        assert!(
            calls.len() >= expected_units.len().div_ceil(UNICODE_CHUNK_UNITS),
            "an emoji straddling a 64-unit boundary pushes the next chunk forward"
        );
        let mut delivered = Vec::new();
        for (batch, chunk) in calls.iter().zip(expected_chunks.iter()) {
            assert!(batch.len() <= UNICODE_CHUNK_UNITS * 2);
            assert_eq!(batch.len() % 2, 0);
            assert_eq!(batch.len(), chunk.len() * 2);
            assert_eq!(units_of(batch), *chunk);
            // Each batch independently decodes: no split surrogates.
            String::from_utf16(&units_of(batch)).expect("batch is valid UTF-16");
            delivered.extend(units_of(batch));
        }
        assert_eq!(delivered, expected_units);
    }

    #[test]
    fn partial_send_releases_dangling_key_up_and_never_resends_text() {
        // "abcd" in two-unit batches: first batch "ab" has four events. The
        // fake accepts three (a down/up, b down) and refuses the rest.
        let backend = RecordingBackend::new();
        backend.script([Ok(3), Ok(1)]);
        let injector = UnicodeInjector::with_chunk_units(backend.clone(), 2);
        let error = injector
            .type_text("abcd")
            .expect_err("partial batch is an error");
        assert_eq!(
            error,
            UnicodeInsertError::Partial {
                accepted: 3,
                requested: 4,
                units_sent: 1,
                pending_key_up: PendingKeyUp::Released,
            }
        );
        let calls = backend.take_calls();
        assert_eq!(calls.len(), 2, "one batch plus one cleanup release");
        assert_eq!(calls[0], expected_pairs("ab"));
        assert_eq!(calls[1], vec![UnicodeKeyEvent::up(u16::from(b'b'))]);
        // No event from the already-delivered prefix is re-sent; "cd" is
        // never attempted after the failure.
        assert_eq!(
            calls
                .iter()
                .flatten()
                .filter(|e| e.unit == u16::from(b'a'))
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .flatten()
                .filter(|e| e.unit == u16::from(b'b'))
                .count(),
            3
        );
        assert_eq!(
            calls
                .iter()
                .flatten()
                .filter(|e| e.unit == u16::from(b'c'))
                .count(),
            0
        );
        assert_eq!(
            calls
                .iter()
                .flatten()
                .filter(|e| e.unit == u16::from(b'd'))
                .count(),
            0
        );
    }

    #[test]
    fn partial_even_send_needs_no_cleanup_and_failed_cleanup_is_reported() {
        let backend = RecordingBackend::new();
        backend.script([Ok(2)]);
        let injector = UnicodeInjector::with_chunk_units(backend.clone(), 2);
        assert_eq!(
            injector.type_text("abcd"),
            Err(UnicodeInsertError::Partial {
                accepted: 2,
                requested: 4,
                units_sent: 1,
                pending_key_up: PendingKeyUp::NotNeeded,
            })
        );
        assert_eq!(backend.call_count(), 1, "even partial needs no extra send");

        let backend = RecordingBackend::new();
        backend.script([Ok(1), Err(UnicodeSendError::Refused { win32_error: 5 })]);
        let injector = UnicodeInjector::with_chunk_units(backend.clone(), 2);
        assert_eq!(
            injector.type_text("abcd"),
            Err(UnicodeInsertError::Partial {
                accepted: 1,
                requested: 4,
                units_sent: 0,
                pending_key_up: PendingKeyUp::Failed,
            })
        );
        let calls = backend.take_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1], vec![UnicodeKeyEvent::up(u16::from(b'a'))]);
    }

    #[test]
    fn refused_unicode_batch_stops_without_retry_or_further_chunks() {
        let backend = RecordingBackend::new();
        backend.script([Err(UnicodeSendError::Refused { win32_error: 5 })]);
        let injector = UnicodeInjector::with_chunk_units(backend.clone(), 2);
        assert_eq!(
            injector.type_text("abcdef"),
            Err(UnicodeInsertError::Refused {
                win32_error: 5,
                units_sent: 0,
            })
        );
        assert_eq!(backend.call_count(), 1, "a refused batch is never retried");

        let backend = RecordingBackend::new();
        backend.script([Ok(4), Err(UnicodeSendError::Refused { win32_error: 87 })]);
        let injector = UnicodeInjector::with_chunk_units(backend.clone(), 2);
        assert_eq!(
            injector.type_text("abcdef"),
            Err(UnicodeInsertError::Refused {
                win32_error: 87,
                units_sent: 2,
            })
        );
        assert_eq!(
            backend.take_calls().len(),
            2,
            "stops after the refused chunk"
        );
    }

    #[test]
    fn empty_and_nul_text_sends_no_events() {
        let backend = RecordingBackend::new();
        let injector = UnicodeInjector::new(backend.clone());
        injector.type_text("").expect("empty is a no-op");
        injector
            .type_text("\0\0")
            .expect("NUL cannot be typed and is skipped");
        assert_eq!(backend.call_count(), 0);
        assert!(unicode_chunks("", UNICODE_CHUNK_UNITS).is_empty());
        assert_eq!(
            unicode_chunks("\0a", UNICODE_CHUNK_UNITS),
            vec![vec![u16::from(b'a')]]
        );
    }

    #[test]
    fn send_input_builder_uses_only_unicode_flags_and_zero_virtual_keys() {
        let events = [
            UnicodeKeyEvent::down(0xD83D),
            UnicodeKeyEvent::up(0xD83D),
            UnicodeKeyEvent::down(0xDE00),
            UnicodeKeyEvent::up(0xDE00),
        ];
        let inputs = build_unicode_inputs(&events);
        assert_eq!(inputs.len(), 4);
        for (input, event) in inputs.iter().zip(events.iter()) {
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            let keyboard = unsafe { input.Anonymous.ki };
            assert_eq!(keyboard.wVk, VIRTUAL_KEY(0), "never a virtual-key chord");
            assert_eq!(keyboard.wScan, event.unit);
            assert_ne!(keyboard.dwFlags.0 & KEYEVENTF_UNICODE.0, 0);
            let key_up = keyboard.dwFlags.0 & KEYEVENTF_KEYUP.0 != 0;
            assert_eq!(key_up, event.kind == UnicodeKeyKind::Up);
            // Only UNICODE and KEYUP can ever be set: no SCANCODE, no EXTENDED.
            assert_eq!(
                keyboard.dwFlags.0 & !(KEYEVENTF_UNICODE.0 | KEYEVENTF_KEYUP.0),
                0
            );
        }
    }

    #[test]
    fn unicode_unit_pacing_keeps_the_measured_notepad_safe_margin() {
        // Live Windows 11 Notepad probes corrupted mixed Turkish/CJK/emoji
        // bursts at 0..10 ms; 15 ms delivered the full sample in 5/5 runs.
        assert!(
            UNICODE_UNIT_PACING >= Duration::from_millis(15),
            "lowering the inter-unit pause risks silent text corruption in Notepad"
        );
    }

    // ----- Target policy and fake WindowsInput -----

    const OWN_PID: u32 = 4100;
    const FOREIGN_PID: u32 = 4200;
    const FOREIGN_HWND: isize = 0x100;

    fn medium(process_id: u32) -> ProcessSecurity {
        ProcessSecurity {
            process_id,
            elevated: false,
            integrity_rid: 0x2000,
            ui_access: false,
            session_id: 1,
            protected_process: false,
        }
    }

    fn high(process_id: u32) -> ProcessSecurity {
        ProcessSecurity {
            elevated: true,
            integrity_rid: 0x3000,
            ..medium(process_id)
        }
    }

    fn window_facts(
        hwnd: isize,
        process_id: u32,
        app_id: &str,
        security: Option<ProcessSecurity>,
    ) -> ObservedWindow {
        ObservedWindow {
            hwnd,
            process_id,
            app_id: app_id.to_string(),
            address: format!("win:{:016x}:{process_id}", hwnd as usize),
            security,
        }
    }

    fn observation_with_foreground(window: ObservedWindow) -> TargetObservation {
        TargetObservation {
            own_process_id: OWN_PID,
            sender: Some(medium(OWN_PID)),
            foreground: Foreground::Window(window),
        }
    }

    fn external_observation() -> TargetObservation {
        observation_with_foreground(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(medium(FOREIGN_PID)),
        ))
    }

    fn own_observation() -> TargetObservation {
        TargetObservation {
            own_process_id: OWN_PID,
            sender: Some(medium(OWN_PID)),
            foreground: Foreground::Window(window_facts(
                FOREIGN_HWND,
                OWN_PID,
                // Deliberately not a warp-scribe app id: the process id alone
                // must refuse our own window and report a recognised own id.
                "notepad.exe",
                Some(medium(OWN_PID)),
            )),
        }
    }

    fn elevated_observation() -> TargetObservation {
        observation_with_foreground(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "admin-tool.exe",
            Some(high(FOREIGN_PID)),
        ))
    }

    #[test]
    fn target_policy_admits_normal_external_same_integrity_targets() {
        let admitted = evaluate_target(&external_observation()).expect("external target admitted");
        assert_eq!(admitted.process_id, FOREIGN_PID);
        assert_eq!(admitted.hwnd, FOREIGN_HWND);
        assert_eq!(admitted.app_id, "notepad.exe");

        // An elevated target is refused even if Warp Scribe itself were
        // mistakenly launched with an elevated token.
        let mut elevated_sender = external_observation();
        elevated_sender.sender = Some(high(OWN_PID));
        elevated_sender.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "admin-tool.exe",
            Some(high(FOREIGN_PID)),
        ));
        assert_eq!(
            evaluate_target(&elevated_sender),
            Err(TargetRefusal::ElevatedTarget)
        );

        // If the app is mistakenly elevated, an ordinary non-elevated target
        // is still a normal user-level destination; this is not a supported
        // run mode, just the harmless direction of the deny rule.
        elevated_sender.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(medium(FOREIGN_PID)),
        ));
        assert!(evaluate_target(&elevated_sender).is_ok());
    }

    #[test]
    fn target_policy_refuses_own_windows_secure_desktop_and_non_injectable_targets() {
        assert_eq!(
            evaluate_target(&TargetObservation {
                foreground: Foreground::None,
                ..external_observation()
            }),
            Err(TargetRefusal::NoForeground)
        );
        assert_eq!(
            evaluate_target(&TargetObservation {
                foreground: Foreground::SecureDesktop,
                ..external_observation()
            }),
            Err(TargetRefusal::SecureDesktop)
        );
        assert_eq!(
            evaluate_target(&own_observation()),
            Err(TargetRefusal::OwnProcess),
            "current process id alone marks own windows"
        );
        assert_eq!(
            evaluate_target(&observation_with_foreground(window_facts(
                0x200,
                FOREIGN_PID,
                OWN_APP_ID,
                Some(medium(FOREIGN_PID)),
            ))),
            Err(TargetRefusal::OwnAppId)
        );
        assert_eq!(
            evaluate_target(&elevated_observation()),
            Err(TargetRefusal::ElevatedTarget),
            "Warp Scribe never injects into an elevated target"
        );

        let mut higher_integrity = external_observation();
        higher_integrity.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(ProcessSecurity {
                integrity_rid: 0x3000,
                ..medium(FOREIGN_PID)
            }),
        ));
        assert_eq!(
            evaluate_target(&higher_integrity),
            Err(TargetRefusal::HigherIntegrity)
        );

        let mut medium_plus = external_observation();
        medium_plus.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(ProcessSecurity {
                integrity_rid: 0x2100,
                ..medium(FOREIGN_PID)
            }),
        ));
        assert_eq!(
            evaluate_target(&medium_plus),
            Err(TargetRefusal::HigherIntegrity)
        );

        let mut ui_access = external_observation();
        ui_access.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "narrator.exe",
            Some(ProcessSecurity {
                ui_access: true,
                ..medium(FOREIGN_PID)
            }),
        ));
        assert_eq!(
            evaluate_target(&ui_access),
            Err(TargetRefusal::UIAccessTarget)
        );

        let mut protected = external_observation();
        protected.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "protected.exe",
            Some(ProcessSecurity {
                protected_process: true,
                ..medium(FOREIGN_PID)
            }),
        ));
        assert_eq!(
            evaluate_target(&protected),
            Err(TargetRefusal::ProtectedTarget)
        );

        let mut other_session = external_observation();
        other_session.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(ProcessSecurity {
                session_id: 2,
                ..medium(FOREIGN_PID)
            }),
        ));
        assert_eq!(
            evaluate_target(&other_session),
            Err(TargetRefusal::DifferentSession)
        );

        let mut no_target_token = external_observation();
        no_target_token.foreground =
            Foreground::Window(window_facts(FOREIGN_HWND, FOREIGN_PID, "notepad.exe", None));
        assert_eq!(
            evaluate_target(&no_target_token),
            Err(TargetRefusal::TargetUnverifiable)
        );

        let mut no_sender_token = external_observation();
        no_sender_token.sender = None;
        assert_eq!(
            evaluate_target(&no_sender_token),
            Err(TargetRefusal::SenderUnverifiable)
        );

        let mut wrong_target_token = external_observation();
        wrong_target_token.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(medium(FOREIGN_PID + 1)),
        ));
        assert_eq!(
            evaluate_target(&wrong_target_token),
            Err(TargetRefusal::TargetUnverifiable)
        );
    }

    #[derive(Clone)]
    struct FakeProbe {
        observation: Arc<Mutex<TargetObservation>>,
    }

    impl FakeProbe {
        fn new(observation: TargetObservation) -> Self {
            Self {
                observation: Arc::new(Mutex::new(observation)),
            }
        }

        fn set(&self, observation: TargetObservation) {
            *lock(&self.observation) = observation;
        }
    }

    impl TargetProbe for FakeProbe {
        fn observe(&self) -> TargetObservation {
            lock(&self.observation).clone()
        }
    }

    fn fake_input(
        observation: TargetObservation,
    ) -> (
        WindowsInput<FakeProbe, RecordingBackend>,
        FakeProbe,
        RecordingBackend,
    ) {
        let probe = FakeProbe::new(observation);
        let backend = RecordingBackend::new();
        let input = WindowsInput::with_parts(probe.clone(), backend.clone());
        (input, probe, backend)
    }

    #[tokio::test]
    async fn valid_token_types_final_segments_live_while_partials_are_noops() {
        let (input, _probe, backend) = fake_input(external_observation());
        let token = input
            .focus_token()
            .await
            .expect("admitted target gets token");
        assert!(token.starts_with("winfocus-"));
        assert_eq!(token.len(), "winfocus-".len() + 32);
        assert!(
            token["winfocus-".len()..]
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        );
        // Opaque: it exposes neither the window handle nor the process id.
        assert!(!token.contains("notepad"));
        assert!(!token.contains("win:"));
        let first_fresh = input.focus_token().await.expect("fresh token");
        let second_fresh = input.focus_token().await.expect("another fresh token");
        assert_ne!(first_fresh, second_fresh, "each call mints a fresh token");
        assert_ne!(first_fresh, token);
        assert_ne!(second_fresh, token);
        let token = second_fresh;
        assert_eq!(token.len(), "winfocus-".len() + 32);

        // Partials are overlay-only: preedit succeeds and types nothing.
        input
            .set_preedit_for(&token, "volatile partial")
            .await
            .expect("valid token preedit is a no-op success");
        assert_eq!(backend.call_count(), 0, "partials never touch the target");

        // Ordinary final Router commit segments type live, in order, once each.
        input
            .commit_string_for(&token, "Merhaba dünya")
            .await
            .expect("first final segment commits");
        let first = backend.take_calls();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0], expected_pairs("Merhaba dünya"));

        input
            .set_preedit_for(&token, "next volatile partial")
            .await
            .expect("valid token preedit still succeeds");
        input
            .commit_string_for(&token, " 😀 ğüşöç")
            .await
            .expect("second final segment commits with the same live token");
        let second = backend.take_calls();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0], expected_pairs(" 😀 ğüşöç"));

        // Clearing preedit at stop is also a token-checked no-op.
        input
            .set_preedit_for(&token, "")
            .await
            .expect("clear preedit");
        assert_eq!(backend.call_count(), 0);
        assert!(input.probe().await.is_ok());
    }

    #[tokio::test]
    async fn stale_tokens_never_type_or_retarget_after_focus_changes() {
        let (input, probe, backend) = fake_input(external_observation());
        let first = input.focus_token().await.expect("token one");
        let second = input.focus_token().await.expect("token two");
        assert_ne!(first, second);
        assert_eq!(
            input.commit_string_for(&first, "must not type").await,
            Err(AddonError::FocusLost),
            "a superseded token is stale"
        );
        assert_eq!(backend.call_count(), 0);
        assert_eq!(
            input.set_preedit_for(&first, "partial").await,
            Err(AddonError::FocusLost)
        );
        input
            .commit_string_for(&second, "ok")
            .await
            .expect("current token still works");
        assert_eq!(backend.take_calls()[0], expected_pairs("ok"));

        // Focus moves to another external app: the old token must not retarget.
        let token = input.focus_token().await.expect("token for notepad");
        let other = observation_with_foreground(window_facts(
            0x200,
            FOREIGN_PID + 1,
            "writer.exe",
            Some(medium(FOREIGN_PID + 1)),
        ));
        probe.set(other.clone());
        assert_eq!(
            input.commit_string_for(&token, "wrong window").await,
            Err(AddonError::FocusLost)
        );
        assert_eq!(backend.call_count(), 0, "never typed into the other app");
        assert_eq!(
            input.set_preedit_for(&token, "x").await,
            Err(AddonError::FocusLost)
        );

        // Even returning to the original window does not revive the token.
        probe.set(external_observation());
        assert_eq!(
            input.commit_string_for(&token, "revived?").await,
            Err(AddonError::FocusLost)
        );
        assert_eq!(backend.call_count(), 0);

        // A fresh token for the original target works again.
        let fresh = input
            .focus_token()
            .await
            .expect("fresh token after refocus");
        input
            .commit_string_for(&fresh, "again")
            .await
            .expect("fresh token types to the original app");
        assert_eq!(backend.take_calls()[0], expected_pairs("again"));

        // Own window (by process id), elevated target, higher integrity,
        // protected, other session and lost foreground all invalidate before
        // any SendInput call.
        let mut refusal_cases: Vec<TargetObservation> =
            vec![own_observation(), elevated_observation()];
        let mut higher = external_observation();
        higher.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(ProcessSecurity {
                integrity_rid: 0x3000,
                ..medium(FOREIGN_PID)
            }),
        ));
        refusal_cases.push(higher);
        let mut protected = external_observation();
        protected.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(ProcessSecurity {
                protected_process: true,
                ..medium(FOREIGN_PID)
            }),
        ));
        refusal_cases.push(protected);
        let mut other_session = external_observation();
        other_session.foreground = Foreground::Window(window_facts(
            FOREIGN_HWND,
            FOREIGN_PID,
            "notepad.exe",
            Some(ProcessSecurity {
                session_id: 9,
                ..medium(FOREIGN_PID)
            }),
        ));
        refusal_cases.push(other_session);
        refusal_cases.push(TargetObservation {
            foreground: Foreground::SecureDesktop,
            ..external_observation()
        });
        refusal_cases.push(TargetObservation {
            foreground: Foreground::None,
            ..external_observation()
        });
        for case in refusal_cases {
            probe.set(external_observation());
            let token = input.focus_token().await.expect("token before refusal");
            probe.set(case);
            assert_eq!(
                input.commit_string_for(&token, "never").await,
                Err(AddonError::FocusLost)
            );
            assert_eq!(backend.call_count(), 0, "no input for any refused target");
            // Returning to the original target cannot revive that token.
            probe.set(external_observation());
            assert_eq!(
                input.commit_string_for(&token, "never").await,
                Err(AddonError::FocusLost)
            );
        }
    }

    #[tokio::test]
    async fn window_probe_observation_also_invalidates_tokens_on_focus_change() {
        use crate::inject::WindowProbe as _;

        let (input, probe, backend) = fake_input(external_observation());
        let token = input.focus_token().await.expect("token for notepad");
        // Router observes a different external window and then the original
        // window again. The intervening observation clears the old token.
        probe.set(observation_with_foreground(window_facts(
            0x300,
            FOREIGN_PID + 7,
            "other.exe",
            Some(medium(FOREIGN_PID + 7)),
        )));
        let seen = input
            .active()
            .await
            .expect("other external window is visible to the probe");
        assert_ne!(
            seen.address,
            format!("win:{:016x}:{FOREIGN_PID}", FOREIGN_HWND as usize)
        );
        assert!(!seen.is_own_window());
        probe.set(external_observation());
        let _ = input.active().await.expect("original window visible again");
        assert_eq!(
            input
                .commit_string_for(&token, "stale after router saw focus move")
                .await,
            Err(AddonError::FocusLost)
        );
        assert_eq!(backend.call_count(), 0);
    }

    #[tokio::test]
    async fn focus_token_only_for_external_injectable_targets() {
        let (input, probe, backend) = fake_input(elevated_observation());
        let result = input.focus_token().await;
        match result {
            Err(AddonError::Failed(detail)) => {
                assert!(
                    detail.contains(TargetRefusal::ElevatedTarget.as_str()),
                    "{detail}"
                );
            }
            other => panic!("elevated target must not get a token: {other:?}"),
        }
        assert!(matches!(input.probe().await, Ok(())));

        for observation in [
            own_observation(),
            TargetObservation {
                foreground: Foreground::None,
                ..external_observation()
            },
            TargetObservation {
                foreground: Foreground::SecureDesktop,
                ..external_observation()
            },
        ] {
            probe.set(observation);
            assert_eq!(
                input
                    .focus_token()
                    .await
                    .expect("no context is an empty token"),
                ""
            );
            assert_eq!(
                input.checked_focus_token().await,
                Err(AddonError::FocusLost)
            );
        }

        // Unverifiable tokens fail closed with a non-focus error so the router
        // differs from a plain no-focus case where relevant.
        let mut no_sender = external_observation();
        no_sender.sender = None;
        probe.set(no_sender);
        assert!(matches!(
            input.focus_token().await,
            Err(AddonError::Failed(_))
        ));
        assert!(matches!(input.probe().await, Err(AddonError::Failed(_))));

        probe.set(external_observation());
        assert!(!input.focus_token().await.expect("valid token").is_empty());
        assert_eq!(backend.call_count(), 0, "token issuance never injects");
        assert_eq!(
            input.commit_string_for("", "text").await,
            Err(AddonError::FocusLost),
            "an empty token is never accepted"
        );
        assert_eq!(
            input
                .commit_string_for("winfocus-00000000000000000000000000000000", "text")
                .await,
            Err(AddonError::FocusLost),
            "an unknown token is never accepted"
        );
        assert_eq!(backend.call_count(), 0);
    }

    #[tokio::test]
    async fn window_probe_reports_external_identity_and_recognised_own_id() {
        use crate::inject::WindowProbe as _;

        let (input, probe, _backend) = fake_input(external_observation());
        assert!(input.can_verify_target());
        let window = input.active().await.expect("external foreground");
        assert_eq!(
            window.address,
            format!("win:{:016x}:{FOREIGN_PID}", FOREIGN_HWND as usize)
        );
        assert_eq!(window.app_id, "notepad.exe");
        assert!(!window.is_own_window());

        // Own process window is reported with a recognised own app id so the
        // Router refuses even if the observed app id was misleading.
        probe.set(own_observation());
        let own = input
            .active()
            .await
            .expect("own window is still a foreground window");
        assert_eq!(own.app_id, OWN_APP_ID);
        assert!(
            own.is_own_window(),
            "Router::Window::is_own_window must see own id"
        );

        // A foreign process with a warp-scribe image name is also own.
        probe.set(observation_with_foreground(window_facts(
            0x400,
            FOREIGN_PID,
            "warp-scribe-helper.exe",
            Some(medium(FOREIGN_PID)),
        )));
        let named = input.active().await.expect("named window");
        assert_eq!(named.app_id, OWN_APP_ID);
        assert!(named.is_own_window());

        // Non-injectable external targets are still reported as external; the
        // AddonClient refuses their token/commit instead.
        probe.set(elevated_observation());
        let elevated = input.active().await.expect("elevated window reported");
        assert_eq!(elevated.app_id, "admin-tool.exe");
        assert!(!elevated.is_own_window());

        probe.set(TargetObservation {
            foreground: Foreground::None,
            ..external_observation()
        });
        assert!(matches!(input.active().await, Err(InjectError::NoWindow)));
        probe.set(TargetObservation {
            foreground: Foreground::SecureDesktop,
            ..external_observation()
        });
        assert!(matches!(input.active().await, Err(InjectError::NoWindow)));
    }

    #[tokio::test]
    async fn failed_unicode_insertion_clears_the_token_and_reports_safely() {
        let (input, _probe, backend) = fake_input(external_observation());
        let token = input.focus_token().await.expect("token");
        backend.script([Err(UnicodeSendError::Refused { win32_error: 5 })]);
        let result = input
            .commit_string_for(&token, "private transcript text")
            .await;
        match result {
            Err(AddonError::Failed(detail)) => {
                assert!(detail.contains("Win32 error 5"), "{detail}");
                assert!(
                    !detail.contains("private transcript"),
                    "error must never contain the transcript"
                );
            }
            other => panic!("insertion failure expected: {other:?}"),
        }
        // The token was cleared, so a second attempt cannot duplicate text.
        input
            .commit_string_for(&token, "private transcript text")
            .await
            .expect_err("token invalid after failure");
        assert_eq!(backend.take_calls().len(), 1);
    }

    // ----- Router integration over fake Windows parts -----

    #[derive(Clone, Default)]
    struct RecordingClipboard {
        copied: Arc<Mutex<Vec<String>>>,
    }

    impl RecordingClipboard {
        fn copied(&self) -> Vec<String> {
            lock(&self.copied).clone()
        }
    }

    impl ClipboardBackend for RecordingClipboard {
        fn store_text(&self, text: &str) -> Result<(), String> {
            lock(&self.copied).push(text.to_string());
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct RecordingNotifier {
        messages: Arc<Mutex<Vec<String>>>,
    }

    impl Notifier for RecordingNotifier {
        fn notify(&self, message: &str) {
            lock(&self.messages).push(message.to_string());
        }
    }

    #[tokio::test]
    async fn router_types_live_final_segments_and_keeps_partials_overlay_only() {
        use crate::inject::PasteSink as _;

        let (input, _probe, backend) = fake_input(external_observation());
        let input = Arc::new(input);
        let clipboard = RecordingClipboard::default();
        let notifier = RecordingNotifier::default();
        let settings = InjectSettings {
            mode: InjectMode::Auto,
            live_preedit: true,
            hold_live: true,
            ..InjectSettings::default()
        };
        let mut router = Router::new(
            Arc::clone(&input),
            Arc::clone(&input),
            WindowsClipboard::with_backend(clipboard.clone()),
            notifier.clone(),
            settings,
        );
        assert_eq!(
            router
                .start(DictationVerb::Toggle)
                .await
                .expect("start succeeds"),
            StartOutcome::Live
        );
        router
            .partial("volatile only")
            .await
            .expect("partial accepted");
        assert_eq!(backend.call_count(), 0, "partial is overlay-only");
        router.commit("first final").await.expect("first commit");
        router
            .partial("volatile again")
            .await
            .expect("partial accepted");
        router.commit("second final").await.expect("second commit");
        assert_eq!(
            router.stop().await.expect("stop succeeds"),
            StopOutcome::Committed
        );
        let calls = backend.take_calls();
        assert_eq!(calls.len(), 2, "one Unicode batch per final commit segment");
        assert_eq!(calls[0], expected_pairs("first final"));
        // Router inserts a joining space before subsequent final segments.
        assert_eq!(calls[1], expected_pairs(" second final"));
        assert!(
            clipboard.copied().is_empty(),
            "no clipboard fallback needed"
        );
        assert!(lock(&notifier.messages).is_empty());

        // The fake clipboard's paste remains refused; the real WindowsClipboard
        // refuses too. Only copy can ever be used.
        let sink = WindowsClipboard::with_backend(clipboard.clone());
        assert!(matches!(
            sink.paste("never").await,
            Err(InjectError::Paste(_))
        ));
        assert!(clipboard.copied().is_empty());
    }

    #[tokio::test]
    async fn router_never_injects_into_own_or_elevated_windows_and_falls_back_to_clipboard() {
        for case in [own_observation(), elevated_observation()] {
            let (input, _probe, backend) = fake_input(case);
            let input = Arc::new(input);
            let clipboard = RecordingClipboard::default();
            let notifier = RecordingNotifier::default();
            let mut router = Router::new(
                Arc::clone(&input),
                Arc::clone(&input),
                WindowsClipboard::with_backend(clipboard.clone()),
                notifier.clone(),
                InjectSettings {
                    mode: InjectMode::Deferred,
                    ..InjectSettings::default()
                },
            );
            assert_eq!(
                router
                    .start(DictationVerb::Toggle)
                    .await
                    .expect("start records"),
                StartOutcome::Deferred
            );
            router.commit("sample transcript").await.expect("queued");
            assert_eq!(
                router.stop().await.expect("stop copies fallback"),
                StopOutcome::Copied
            );
            assert_eq!(
                backend.call_count(),
                0,
                "no synthetic input into a refused target"
            );
            assert_eq!(clipboard.copied(), vec!["sample transcript".to_string()]);
        }
    }

    #[tokio::test]
    async fn router_clipboard_mode_never_calls_send_input_and_copies_once_at_stop() {
        for case in [
            external_observation(),
            own_observation(),
            elevated_observation(),
        ] {
            let (input, _probe, backend) = fake_input(case);
            let input = Arc::new(input);
            let clipboard = RecordingClipboard::default();
            let notifier = RecordingNotifier::default();
            let mut router = Router::new(
                Arc::clone(&input),
                Arc::clone(&input),
                WindowsClipboard::with_backend(clipboard.clone()),
                notifier.clone(),
                InjectSettings {
                    mode: InjectMode::Clipboard,
                    ..InjectSettings::default()
                },
            );
            assert_eq!(
                router
                    .start(DictationVerb::Toggle)
                    .await
                    .expect("clipboard mode start records without a target"),
                StartOutcome::Deferred
            );
            router
                .partial("overlay only")
                .await
                .expect("partial ignored");
            router.commit("first part").await.expect("queued");
            router.commit("second part").await.expect("queued");
            assert_eq!(
                router.stop().await.expect("stop copies once"),
                StopOutcome::Copied
            );
            assert_eq!(backend.call_count(), 0, "SendInput is never called");
            assert_eq!(
                clipboard.copied(),
                vec!["first part second part".to_string()]
            );
            assert!(
                lock(&notifier.messages).is_empty(),
                "clipboard mode has no failure notice"
            );
        }
    }

    #[tokio::test]
    async fn router_copies_remainder_when_focus_moves_to_own_window_mid_take() {
        let (input, probe, backend) = fake_input(external_observation());
        let input = Arc::new(input);
        let clipboard = RecordingClipboard::default();
        let notifier = RecordingNotifier::default();
        let mut router = Router::new(
            Arc::clone(&input),
            Arc::clone(&input),
            WindowsClipboard::with_backend(clipboard.clone()),
            notifier.clone(),
            InjectSettings {
                mode: InjectMode::Deferred,
                ..InjectSettings::default()
            },
        );
        assert_eq!(
            router
                .start(DictationVerb::Toggle)
                .await
                .expect("start records"),
            StartOutcome::Deferred
        );
        // Focus moves to Warp Scribe's own window before the take finishes.
        probe.set(own_observation());
        router.commit("late final").await.expect("queued");
        assert_eq!(
            router.stop().await.expect("stop copies fallback"),
            StopOutcome::Copied
        );
        assert_eq!(backend.call_count(), 0);
        assert_eq!(clipboard.copied(), vec!["late final".to_string()]);
        assert!(
            lock(&notifier.messages)
                .iter()
                .any(|message| message.contains("Focus changed")),
            "router notices the lost live context"
        );
    }

    // ----- Clipboard: pure encoding/retry and fake backend async seam -----

    #[test]
    fn clipboard_utf16_includes_surrogates_terminator_and_refuses_nul() {
        let text = "Merhaba 😀 İığüşöç";
        let encoded = encode_clipboard_text(text).expect("valid clipboard text");
        let mut expected: Vec<u16> = text.encode_utf16().collect();
        expected.push(0);
        assert_eq!(encoded, expected);
        assert_eq!(*encoded.last().expect("terminated"), 0);
        assert!(encoded.contains(&0xD83D));
        assert!(encoded.contains(&0xDE00));
        assert_eq!(encode_clipboard_text("").expect("empty is valid"), vec![0]);
        assert!(encode_clipboard_text("a\0b").is_err());
    }

    #[test]
    fn win32_clipboard_backend_rejects_nul_before_touching_the_real_clipboard() {
        // Encoding rejects the text first, so this exercises the production
        // backend's error mapping without ever calling OpenClipboard.
        let error = Win32ClipboardBackend::new()
            .store_text("a\0b")
            .expect_err("NUL-terminated clipboard text cannot contain NUL");
        assert!(error.contains("NUL"), "{error}");
        assert!(!error.contains("a\0b"));
    }

    #[test]
    fn clipboard_retry_is_bounded_exponential_and_stops_on_fatal() {
        // Two retryable failures, then success.
        let mut tries = 0u32;
        let mut sleeps = Vec::new();
        let result: Result<u32, ClipboardAttemptError> = run_clipboard_retry(
            || {
                tries += 1;
                if tries < 3 {
                    Err(ClipboardAttemptError::retryable("clipboard busy"))
                } else {
                    Ok(7)
                }
            },
            |delay| sleeps.push(delay),
        );
        assert_eq!(result.expect("third attempt succeeds"), 7);
        assert_eq!(tries, 3);
        assert_eq!(
            sleeps,
            vec![Duration::from_millis(8), Duration::from_millis(16)]
        );

        // Persistent contention is bounded to CLIPBOARD_MAX_ATTEMPTS.
        let mut tries = 0u32;
        let mut sleeps = Vec::new();
        let result: Result<(), ClipboardAttemptError> = run_clipboard_retry(
            || {
                tries += 1;
                Err(ClipboardAttemptError::retryable("clipboard busy"))
            },
            |delay| sleeps.push(delay),
        );
        assert_eq!(result.expect_err("still busy").detail, "clipboard busy");
        assert_eq!(tries, CLIPBOARD_MAX_ATTEMPTS);
        assert_eq!(
            sleeps,
            vec![
                Duration::from_millis(8),
                Duration::from_millis(16),
                Duration::from_millis(32),
                Duration::from_millis(64),
                Duration::from_millis(64),
                Duration::from_millis(64),
                Duration::from_millis(64),
            ]
        );

        // A fatal error is never retried and never sleeps.
        let mut tries = 0u32;
        let mut sleeps = Vec::new();
        let result: Result<(), ClipboardAttemptError> = run_clipboard_retry(
            || {
                tries += 1;
                Err(ClipboardAttemptError::fatal("out of memory"))
            },
            |delay| sleeps.push(delay),
        );
        assert_eq!(result.expect_err("fatal").detail, "out of memory");
        assert_eq!(tries, 1);
        assert!(sleeps.is_empty());
    }

    #[tokio::test]
    async fn windows_clipboard_copy_uses_fake_backend_and_paste_is_refused() {
        let backend = RecordingClipboard::default();
        let sink = WindowsClipboard::with_backend(backend.clone());
        sink.copy("fake transcript 😀")
            .await
            .expect("copy succeeds");
        assert_eq!(backend.copied(), vec!["fake transcript 😀".to_string()]);
        assert!(matches!(
            sink.paste("never").await,
            Err(InjectError::Paste(_))
        ));
        assert_eq!(
            backend.copied().len(),
            1,
            "paste never writes the clipboard"
        );

        struct FailingClipboard;
        impl ClipboardBackend for FailingClipboard {
            fn store_text(&self, _text: &str) -> Result<(), String> {
                Err("cannot open the clipboard: access denied".to_string())
            }
        }
        let failing = WindowsClipboard::with_backend(FailingClipboard);
        assert_eq!(
            failing.copy("text").await,
            Err(InjectError::Clipboard(
                "cannot open the clipboard: access denied".to_string()
            ))
        );

        // Construction with production backend touches no clipboard until copy
        // is called; this test never calls it.
        let _inert = WindowsClipboard::from_settings(&InjectSettings::default());
        let _default = WindowsClipboard::default();
    }

    #[test]
    #[ignore = "live global keyboard hook lifecycle check; owner-assisted, sends no input"]
    fn right_alt_hook_starts_and_stops_cleanly() {
        let (mut hook, _receiver) = RightAltHook::start_channel(RightAltHookConfig::hold())
            .expect("global Right Alt hook installs");
        assert!(hook.is_running());
        assert_ne!(hook.thread_id(), 0);
        hook.stop();
        assert!(!hook.is_running());
        hook.stop();
        assert!(!hook.is_running());
    }
}
