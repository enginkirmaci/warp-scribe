//! The one selectable dictation shortcut, shared by Windows and Linux.
//!
//! A shortcut is stored as a normalized lowercase string: `right-alt` (the
//! Linux default and the only modifier-only shortcut), a bare
//! function/navigation key such as `f9`, or modifiers followed by one key in
//! the fixed order `ctrl`, `alt`, `shift`, `super` (`ctrl+shift+space`).
//!
//! Linux keeps its layout-aware, non-consuming Right Alt snippet for the
//! default `right-alt` and uses a consuming hold bind for every other value.
//! Windows registers the shortcut with `RegisterHotKey` (no low-level hook,
//! no AltGr handling), so `right-alt` is unavailable there and the Windows
//! default is `ctrl+shift+space`; a press toggles dictation on and off.
//!
//! This module is platform-independent on purpose: the Settings UI, the
//! Windows low-level hook and the generated Hyprland snippet all use the same
//! parser and mappings, and tests can exercise them on any host.

use std::fmt;

/// The stored default. Linux keeps Right Alt; Windows must use a shortcut
/// `RegisterHotKey` can represent, so it defaults to Ctrl+Shift+Space.
#[cfg(not(windows))]
pub const DEFAULT_SHORTCUT: &str = "right-alt";
#[cfg(windows)]
pub const DEFAULT_SHORTCUT: &str = "ctrl+shift+space";

/// One key that can be the non-modifier part of a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutKey {
    /// The physical Right Alt key. Only valid as the whole `right-alt`
    /// shortcut, never as a modifier or as part of a chord.
    RightAlt,
    /// F1 through F24.
    Function(u8),
    /// `a` through `z`.
    Letter(char),
    /// `0` through `9`.
    Digit(char),
    Space,
    Tab,
    Enter,
    Escape,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
}

impl ShortcutKey {
    /// The canonical lowercase token used in `settings.json` and the CLI.
    pub fn token(self) -> String {
        match self {
            Self::RightAlt => "right-alt".to_string(),
            Self::Function(number) => format!("f{number}"),
            Self::Letter(letter) => letter.to_string(),
            Self::Digit(digit) => digit.to_string(),
            Self::Space => "space".to_string(),
            Self::Tab => "tab".to_string(),
            Self::Enter => "enter".to_string(),
            Self::Escape => "escape".to_string(),
            Self::Backspace => "backspace".to_string(),
            Self::Insert => "insert".to_string(),
            Self::Delete => "delete".to_string(),
            Self::Home => "home".to_string(),
            Self::End => "end".to_string(),
            Self::PageUp => "pageup".to_string(),
            Self::PageDown => "pagedown".to_string(),
            Self::Left => "left".to_string(),
            Self::Right => "right".to_string(),
            Self::Up => "up".to_string(),
            Self::Down => "down".to_string(),
        }
    }

    /// The label shown in Settings and status messages.
    pub fn label(self) -> String {
        match self {
            Self::RightAlt => "Right Alt".to_string(),
            Self::Function(number) => format!("F{number}"),
            Self::Letter(letter) => letter.to_ascii_uppercase().to_string(),
            Self::Digit(digit) => digit.to_string(),
            Self::Space => "Space".to_string(),
            Self::Tab => "Tab".to_string(),
            Self::Enter => "Enter".to_string(),
            Self::Escape => "Escape".to_string(),
            Self::Backspace => "Backspace".to_string(),
            Self::Insert => "Insert".to_string(),
            Self::Delete => "Delete".to_string(),
            Self::Home => "Home".to_string(),
            Self::End => "End".to_string(),
            Self::PageUp => "Page Up".to_string(),
            Self::PageDown => "Page Down".to_string(),
            Self::Left => "Left".to_string(),
            Self::Right => "Right".to_string(),
            Self::Up => "Up".to_string(),
            Self::Down => "Down".to_string(),
        }
    }

    /// A bare key may only be a function or navigation key; a printable key
    /// would otherwise steal typing from the focused application.
    pub fn allows_without_modifier(self) -> bool {
        matches!(
            self,
            Self::Function(_)
                | Self::Insert
                | Self::Delete
                | Self::Home
                | Self::End
                | Self::PageUp
                | Self::PageDown
                | Self::Left
                | Self::Right
                | Self::Up
                | Self::Down
        )
    }

    /// Windows virtual-key code for the trigger key. Right Alt returns
    /// `VK_RMENU`; the Windows hook classifies it with the existing physical
    /// Right Alt path instead of the generic chord matcher.
    pub fn windows_vk(self) -> u16 {
        match self {
            Self::RightAlt => 0xA5,
            Self::Function(number) => 0x70 + u16::from(number.saturating_sub(1)),
            Self::Letter(letter) => letter.to_ascii_uppercase() as u16,
            Self::Digit(digit) => digit as u16,
            Self::Space => 0x20,
            Self::Tab => 0x09,
            Self::Enter => 0x0D,
            Self::Escape => 0x1B,
            Self::Backspace => 0x08,
            Self::Insert => 0x2D,
            Self::Delete => 0x2E,
            Self::Home => 0x24,
            Self::End => 0x23,
            Self::PageUp => 0x21,
            Self::PageDown => 0x22,
            Self::Left => 0x25,
            Self::Up => 0x26,
            Self::Right => 0x27,
            Self::Down => 0x28,
        }
    }

    /// The key name the native Hyprland Lua bind parser accepts. Right Alt is
    /// handled by the snippet's existing layout-aware physical binding.
    pub fn hyprland_key(self) -> String {
        match self {
            Self::RightAlt => "code:108".to_string(),
            Self::Function(number) => format!("F{number}"),
            Self::Letter(letter) => letter.to_ascii_uppercase().to_string(),
            Self::Digit(digit) => digit.to_string(),
            Self::Space => "Space".to_string(),
            Self::Tab => "Tab".to_string(),
            Self::Enter => "Return".to_string(),
            Self::Escape => "Escape".to_string(),
            Self::Backspace => "BackSpace".to_string(),
            Self::Insert => "Insert".to_string(),
            Self::Delete => "Delete".to_string(),
            Self::Home => "Home".to_string(),
            Self::End => "End".to_string(),
            Self::PageUp => "Page_Up".to_string(),
            Self::PageDown => "Page_Down".to_string(),
            Self::Left => "left".to_string(),
            Self::Right => "right".to_string(),
            Self::Up => "up".to_string(),
            Self::Down => "down".to_string(),
        }
    }

    /// Map the key name GPUI exposes on a `KeyDownEvent` to our token. Returns
    /// `None` for punctuation, mouse keys and modifier-only names so the
    /// capture control can explain instead of storing an unusable shortcut.
    pub fn from_gpui_key(key: &str) -> Option<Self> {
        let key = key.trim().to_ascii_lowercase();
        match key.as_str() {
            "space" | "spacebar" => Some(Self::Space),
            "tab" => Some(Self::Tab),
            "enter" | "return" => Some(Self::Enter),
            "escape" | "esc" => Some(Self::Escape),
            "backspace" => Some(Self::Backspace),
            "insert" => Some(Self::Insert),
            "delete" | "del" => Some(Self::Delete),
            "home" => Some(Self::Home),
            "end" => Some(Self::End),
            "pageup" | "page_up" | "pgup" => Some(Self::PageUp),
            "pagedown" | "page_down" | "pgdn" => Some(Self::PageDown),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => {
                if let Some(rest) = key.strip_prefix('f')
                    && let Ok(number) = rest.parse::<u8>()
                    && (1..=24).contains(&number)
                {
                    return Some(Self::Function(number));
                }
                let mut chars = key.chars();
                let character = chars.next()?;
                if chars.next().is_none() {
                    if character.is_ascii_lowercase() {
                        return Some(Self::Letter(character));
                    }
                    if character.is_ascii_digit() {
                        return Some(Self::Digit(character));
                    }
                }
                None
            }
        }
    }
}

/// A parsed shortcut: optional required modifiers and exactly one trigger key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub key: ShortcutKey,
}

impl Default for Shortcut {
    fn default() -> Self {
        #[cfg(windows)]
        {
            Self {
                ctrl: true,
                alt: false,
                shift: true,
                super_key: false,
                key: ShortcutKey::Space,
            }
        }
        #[cfg(not(windows))]
        {
            Self::right_alt()
        }
    }
}

impl Shortcut {
    pub const fn right_alt() -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            super_key: false,
            key: ShortcutKey::RightAlt,
        }
    }

    pub fn is_right_alt(&self) -> bool {
        *self == Self::right_alt()
    }

    /// Whether any modifier is part of the shortcut.
    pub fn has_modifier(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.super_key
    }

    /// The canonical lowercase string stored in settings.
    pub fn as_str(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("ctrl".to_string());
        }
        if self.alt {
            parts.push("alt".to_string());
        }
        if self.shift {
            parts.push("shift".to_string());
        }
        if self.super_key {
            parts.push("super".to_string());
        }
        parts.push(self.key.token());
        parts.join("+")
    }

    /// The human-readable label for Settings. The Super modifier is named
    /// "Win" on Windows and "Super" elsewhere, matching each desktop's UI.
    pub fn display(&self) -> String {
        if self.is_right_alt() {
            return "Right Alt".to_string();
        }
        let super_label = if cfg!(windows) { "Win" } else { "Super" };
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.super_key {
            parts.push(super_label.to_string());
        }
        parts.push(self.key.label());
        parts.join("+")
    }

    /// The native Hyprland Lua bind string for a non-Right-Alt shortcut.
    /// `right-alt` is rendered by the snippet's existing layout-aware path,
    /// not by this generic key string.
    pub fn hyprland_bind(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("CTRL".to_string());
        }
        if self.alt {
            parts.push("ALT".to_string());
        }
        if self.shift {
            parts.push("SHIFT".to_string());
        }
        if self.super_key {
            parts.push("SUPER".to_string());
        }
        parts.push(self.key.hyprland_key());
        parts.join(" + ")
    }

    /// Parse and validate one shortcut. Errors are user-facing sentences; the
    /// same validator is used by load sanitising, `settings set` and the UI.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(format!(
                "shortcut must not be empty; use `{DEFAULT_SHORTCUT}` or a combination such as `ctrl+shift+space`"
            ));
        }
        let tokens: Vec<String> = raw
            .split('+')
            .map(|token| token.trim().to_ascii_lowercase())
            .collect();
        if tokens.iter().any(|token| token.is_empty()) {
            return Err(format!(
                "shortcut `{raw}` has an empty part; write modifiers and one key separated by `+`, such as `ctrl+shift+space`"
            ));
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut super_key = false;
        let mut key: Option<ShortcutKey> = None;
        for token in &tokens {
            match token.as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                "super" | "win" | "meta" => super_key = true,
                "right-alt" | "rightalt" | "ralt" => {
                    if key.is_some() || ctrl || alt || shift || super_key {
                        return Err(format!(
                            "`right-alt` must stand alone or be replaced by a combination, not `{raw}`"
                        ));
                    }
                    key = Some(ShortcutKey::RightAlt);
                }
                other => {
                    if key.is_some() {
                        return Err(format!(
                            "shortcut `{raw}` has more than one key; use modifiers plus one key"
                        ));
                    }
                    key = Some(parse_key(other).ok_or_else(|| unsupported_key(raw))?);
                }
            }
        }
        let key = key.ok_or_else(|| {
            format!(
                "shortcut `{raw}` has no key; add one after the modifiers, such as `ctrl+shift+space`"
            )
        })?;
        let shortcut = Self {
            ctrl,
            alt,
            shift,
            super_key,
            key,
        };
        shortcut.validate()?;
        Ok(shortcut)
    }

    /// Validate the invariants for an already-built shortcut and return the
    /// same user-facing error sentences as [`Shortcut::parse`].
    pub fn validate(&self) -> Result<(), String> {
        if self.key == ShortcutKey::RightAlt {
            if self.has_modifier() {
                return Err(
                    "`right-alt` must stand alone; use it alone or choose another key for a combination"
                        .to_string(),
                );
            }
            return Ok(());
        }
        if !self.has_modifier() && !self.key.allows_without_modifier() {
            return Err(format!(
                "`{}` needs a modifier (ctrl, alt, shift or super); a single shortcut may only be `{DEFAULT_SHORTCUT}`, a function key (f1-f24) or a navigation key",
                self.key.token(),
            ));
        }
        Ok(())
    }

    /// Platform-specific restrictions. Linux can bind `right-alt` directly;
    /// Windows uses `RegisterHotKey`, which cannot register a standalone
    /// modifier key or reserve a Windows-key combination.
    pub fn validate_for_platform(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            if self.is_right_alt() {
                return Err(
                    "Right Alt alone cannot be registered as a Windows hotkey; choose a combination such as `ctrl+shift+space` or a function key such as `f9`"
                        .to_string(),
                );
            }
            if self.super_key {
                return Err(
                    "Windows-key combinations are reserved by Windows and cannot be registered with RegisterHotKey; use Ctrl, Alt or Shift with another key"
                        .to_string(),
                );
            }
        }
        Ok(())
    }

    /// Build a shortcut from a GPUI key event. The capture control uses this
    /// so the UI and the stored validator agree. A pure modifier press is
    /// rejected (use Reset for `right-alt`); printable single keys need a
    /// modifier.
    pub fn from_gpui_event(
        key: &str,
        control: bool,
        alt: bool,
        shift: bool,
        platform: bool,
    ) -> Result<Self, String> {
        let normalized_key = key.trim().to_ascii_lowercase();
        if matches!(
            normalized_key.as_str(),
            "control" | "ctrl" | "shift" | "alt" | "super" | "win" | "meta" | "command" | "cmd"
        ) {
            return Err(
                "modifier-only shortcuts are not supported; hold a modifier and press a key, or use Reset to restore the default"
                    .to_string(),
            );
        }
        let key = ShortcutKey::from_gpui_key(&normalized_key).ok_or_else(|| {
            "that key is not supported; use f1-f24, a letter, a digit, space, tab, enter, escape, backspace or a navigation key"
                .to_string()
        })?;
        let shortcut = Self {
            ctrl: control,
            alt,
            shift,
            super_key: platform,
            key,
        };
        shortcut.validate()?;
        shortcut.validate_for_platform()?;
        Ok(shortcut)
    }

    /// A caution shown in Settings for combinations that are more likely to
    /// collide with the desktop or a layout. It is informational, not a
    /// refusal: the owner explicitly asked to be able to select these.
    pub fn caution(&self) -> Option<&'static str> {
        if self.is_right_alt() {
            None
        } else if self.ctrl && self.alt && self.key == ShortcutKey::Delete {
            Some("Ctrl+Alt+Delete is reserved by Windows and cannot be registered.")
        } else if self.super_key {
            Some("Super/Win combinations may already be reserved by the desktop or the system.")
        } else if self.alt {
            Some(
                "Alt combinations may also match AltGr/layout characters or desktop menu shortcuts.",
            )
        } else {
            None
        }
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display())
    }
}

fn parse_key(token: &str) -> Option<ShortcutKey> {
    if let Some(rest) = token.strip_prefix('f')
        && let Ok(number) = rest.parse::<u8>()
        && (1..=24).contains(&number)
    {
        return Some(ShortcutKey::Function(number));
    }
    let mut chars = token.chars();
    let character = chars.next()?;
    if chars.next().is_none() {
        if character.is_ascii_lowercase() {
            return Some(ShortcutKey::Letter(character));
        }
        if character.is_ascii_digit() {
            return Some(ShortcutKey::Digit(character));
        }
    }
    match token {
        "space" => Some(ShortcutKey::Space),
        "tab" => Some(ShortcutKey::Tab),
        "enter" | "return" => Some(ShortcutKey::Enter),
        "escape" | "esc" => Some(ShortcutKey::Escape),
        "backspace" => Some(ShortcutKey::Backspace),
        "insert" => Some(ShortcutKey::Insert),
        "delete" | "del" => Some(ShortcutKey::Delete),
        "home" => Some(ShortcutKey::Home),
        "end" => Some(ShortcutKey::End),
        "pageup" | "page_up" | "pgup" => Some(ShortcutKey::PageUp),
        "pagedown" | "page_down" | "pgdn" => Some(ShortcutKey::PageDown),
        "left" => Some(ShortcutKey::Left),
        "right" => Some(ShortcutKey::Right),
        "up" => Some(ShortcutKey::Up),
        "down" => Some(ShortcutKey::Down),
        _ => None,
    }
}

fn unsupported_key(raw: &str) -> String {
    format!(
        "shortcut `{raw}` uses an unsupported key; use `{DEFAULT_SHORTCUT}`, f1-f24, a letter, a digit, space, tab, enter, escape, backspace or a navigation key"
    )
}

/// Validate and canonicalize a shortcut string for settings.
pub fn validate_shortcut(raw: &str) -> Result<String, String> {
    let shortcut = Shortcut::parse(raw)?;
    shortcut.validate_for_platform()?;
    Ok(shortcut.as_str())
}

/// Parse a stored/supplied shortcut, falling back to the default only after
/// the settings loader has already warned about an invalid value. Callers
/// that need the user-facing error use [`Shortcut::parse`] directly.
pub fn parse_or_default(raw: &str) -> Shortcut {
    Shortcut::parse(raw)
        .ok()
        .filter(|shortcut| shortcut.validate_for_platform().is_ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_follows_the_platform_and_right_alt_parses_generically() {
        assert_eq!(Shortcut::default().as_str(), DEFAULT_SHORTCUT);
        #[cfg(not(windows))]
        {
            let shortcut = Shortcut::default();
            assert!(shortcut.is_right_alt());
            assert_eq!(shortcut.as_str(), "right-alt");
            assert_eq!(shortcut.display(), "Right Alt");
            assert_eq!(shortcut.hyprland_bind(), "code:108");
            assert_eq!(validate_shortcut(" RightAlt ").unwrap(), "right-alt");
        }
        #[cfg(windows)]
        {
            assert_eq!(DEFAULT_SHORTCUT, "ctrl+shift+space");
            assert_eq!(Shortcut::default().display(), "Ctrl+Shift+Space");
        }
        assert_eq!(Shortcut::parse(" RightAlt ").unwrap().as_str(), "right-alt");
        assert_eq!(validate_shortcut("right+alt").unwrap(), "alt+right");
        assert!(
            validate_shortcut("ctrl+shift")
                .unwrap_err()
                .contains("no key")
        );
    }

    #[test]
    fn canonical_order_and_aliases() {
        #[cfg(not(windows))]
        assert_eq!(
            validate_shortcut("shift+Win+ctrl+Space").unwrap(),
            "ctrl+shift+super+space"
        );
        assert_eq!(
            validate_shortcut("control + alt + f9").unwrap(),
            "ctrl+alt+f9"
        );
        assert_eq!(
            validate_shortcut("shift+alt+ctrl+space").unwrap(),
            "ctrl+alt+shift+space"
        );
        assert_eq!(
            Shortcut::parse("super+shift+s").unwrap().as_str(),
            "shift+super+s"
        );
    }

    #[test]
    fn single_keys_are_limited_to_function_and_navigation_keys() {
        assert_eq!(validate_shortcut("f9").unwrap(), "f9");
        assert_eq!(validate_shortcut("pageup").unwrap(), "pageup");
        for raw in ["a", "1", "space", "tab", "enter", "escape", "backspace"] {
            let error = validate_shortcut(raw).unwrap_err();
            assert!(
                error.contains("needs a modifier"),
                "{raw}: unexpected error {error}"
            );
        }
        for raw in ["ctrl+space", "ctrl+shift+a", "alt+f9"] {
            assert!(validate_shortcut(raw).is_ok(), "{raw}");
        }
    }

    #[test]
    fn unsupported_or_malformed_shortcuts_are_refused_with_a_sentence() {
        for raw in [
            "ctrl+",
            "ctrl++space",
            "ctrl+shift",
            "ctrl+a+b",
            "right-alt+ctrl",
            "ctrl+right-alt",
            "ctrl+;",
            "ctrl+hyper",
            "shift+control+",
        ] {
            assert!(validate_shortcut(raw).is_err(), "{raw} should be refused");
        }
    }

    #[test]
    fn gpui_capture_accepts_supported_keys_and_rejects_modifier_only() {
        let shortcut = Shortcut::from_gpui_event("space", true, false, true, false).unwrap();
        assert_eq!(shortcut.as_str(), "ctrl+shift+space");
        assert_eq!(
            Shortcut::from_gpui_event("Space", false, true, false, false)
                .unwrap()
                .as_str(),
            "alt+space"
        );
        assert_eq!(
            Shortcut::from_gpui_event("f9", false, false, false, false)
                .unwrap()
                .as_str(),
            "f9"
        );
        assert_eq!(
            Shortcut::from_gpui_event("Left", true, false, true, false)
                .unwrap()
                .as_str(),
            "ctrl+shift+left"
        );
        #[cfg(not(windows))]
        assert_eq!(
            Shortcut::from_gpui_event("Left", true, false, false, true)
                .unwrap()
                .as_str(),
            "ctrl+super+left"
        );
        assert!(Shortcut::from_gpui_event("a", false, false, false, false).is_err());
        assert!(Shortcut::from_gpui_event("control", true, false, false, false).is_err());
        assert!(Shortcut::from_gpui_event("alt", false, true, false, false).is_err());
        assert!(Shortcut::from_gpui_event(",", true, false, false, false).is_err());
        assert!(Shortcut::from_gpui_event("f25", true, false, false, false).is_err());
    }

    #[test]
    fn mappings_cover_both_platforms() {
        let f9 = Shortcut::parse("ctrl+shift+f9").unwrap();
        assert_eq!(f9.key.windows_vk(), 0x78);
        assert_eq!(f9.hyprland_bind(), "CTRL + SHIFT + F9");
        let space = Shortcut::parse("alt+space").unwrap();
        assert_eq!(space.key.windows_vk(), 0x20);
        assert_eq!(space.hyprland_bind(), "ALT + Space");
        let navigation = Shortcut::parse("ctrl+super+pageup").unwrap();
        assert_eq!(navigation.key.windows_vk(), 0x21);
        assert_eq!(navigation.hyprland_bind(), "CTRL + SUPER + Page_Up");
        let letter = Shortcut::parse("ctrl+shift+s").unwrap();
        assert_eq!(letter.key.windows_vk(), 'S' as u16);
        assert_eq!(letter.hyprland_bind(), "CTRL + SHIFT + S");
    }

    #[test]
    fn alt_and_super_get_a_caution_but_are_still_valid() {
        assert!(
            Shortcut::parse("ctrl+shift+space")
                .unwrap()
                .caution()
                .is_none()
        );
        assert!(Shortcut::parse("alt+space").unwrap().caution().is_some());
        assert!(Shortcut::parse("super+space").unwrap().caution().is_some());
        assert!(
            Shortcut::parse("ctrl+alt+delete")
                .unwrap()
                .caution()
                .unwrap()
                .contains("reserved by Windows")
        );
        assert!(Shortcut::right_alt().caution().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_refuses_right_alt_and_super_hotkeys() {
        assert!(validate_shortcut("right-alt").is_err());
        assert!(validate_shortcut("ctrl+shift+super+space").is_err());
        assert!(Shortcut::from_gpui_event("space", true, false, false, true).is_err());
        assert_eq!(
            parse_or_default("ctrl+shift+space").as_str(),
            "ctrl+shift+space"
        );
        assert_eq!(parse_or_default("right-alt").as_str(), "ctrl+shift+space");
    }
}
