//! Hotkey strings such as `Ctrl+Alt+T`, parsed into modifiers plus a key.

use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HotkeyError {
    #[error("empty hotkey")]
    Empty,
    #[error("unknown key `{0}`")]
    UnknownKey(String),
    #[error("hotkey `{0}` needs at least one modifier (Ctrl, Alt, Shift, Win)")]
    NoModifier(String),
    #[error("hotkey `{0}` has no key, only modifiers")]
    NoKey(String),
    #[error("hotkey `{0}` has more than one key")]
    TwoKeys(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Modifiers {
    pub fn is_empty(self) -> bool {
        !(self.ctrl || self.alt || self.shift || self.win)
    }
}

/// A platform-neutral key name; [`Key::vk`] gives the Windows virtual-key code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key(String);

const NAMED_KEYS: &[(&str, u16)] = &[
    ("Backspace", 0x08),
    ("Tab", 0x09),
    ("Enter", 0x0D),
    ("Esc", 0x1B),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
];

impl Key {
    /// Canonical name: `A`..`Z`, `0`..`9`, `F1`..`F24` or one of the named keys.
    pub fn name(&self) -> &str {
        &self.0
    }

    /// Windows virtual-key code of the key.
    pub fn vk(&self) -> u16 {
        let n = self.0.as_str();
        if let Some(&(_, vk)) = NAMED_KEYS.iter().find(|(name, _)| *name == n) {
            return vk;
        }
        if let Some(f) = n.strip_prefix('F').and_then(|d| d.parse::<u16>().ok()) {
            return 0x6F + f;
        }
        u16::from(n.as_bytes()[0]) // letters and digits: VK equals ASCII
    }

    /// The key of a Windows virtual-key code; `None` for modifiers and keys that cannot be bound.
    pub fn from_vk(vk: u16) -> Option<Key> {
        if let Some(&(name, _)) = NAMED_KEYS.iter().find(|(_, code)| *code == vk) {
            return Some(Key(name.to_string()));
        }
        match vk {
            0x30..=0x39 | 0x41..=0x5A => Some(Key(char::from(vk as u8).to_string())),
            0x70..=0x87 => Some(Key(format!("F{}", vk - 0x6F))),
            _ => None,
        }
    }

    fn parse(s: &str) -> Option<Key> {
        let lower = s.to_ascii_lowercase();
        if let Some(&(name, _)) = NAMED_KEYS.iter().find(|(n, _)| n.eq_ignore_ascii_case(&lower)) {
            return Some(Key(name.to_string()));
        }
        match lower.as_str() {
            "escape" => return Some(Key("Esc".into())),
            "return" => return Some(Key("Enter".into())),
            "del" => return Some(Key("Delete".into())),
            "ins" => return Some(Key("Insert".into())),
            _ => {}
        }
        if let Some(n) = lower.strip_prefix('f').and_then(|d| d.parse::<u8>().ok()) {
            return (1..=24).contains(&n).then(|| Key(format!("F{n}")));
        }
        let mut chars = lower.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphanumeric() => Some(Key(c.to_ascii_uppercase().to_string())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: Modifiers,
    pub key: Key,
}

impl FromStr for Hotkey {
    type Err = HotkeyError;

    fn from_str(s: &str) -> Result<Self, HotkeyError> {
        if s.trim().is_empty() {
            return Err(HotkeyError::Empty);
        }
        let mut modifiers = Modifiers::default();
        let mut key = None;
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "win" | "super" | "meta" => modifiers.win = true,
                _ => {
                    let k = Key::parse(part).ok_or_else(|| HotkeyError::UnknownKey(part.to_string()))?;
                    if key.replace(k).is_some() {
                        return Err(HotkeyError::TwoKeys(s.to_string()));
                    }
                }
            }
        }
        let key = key.ok_or_else(|| HotkeyError::NoKey(s.to_string()))?;
        if modifiers.is_empty() {
            return Err(HotkeyError::NoModifier(s.to_string()));
        }
        Ok(Hotkey { modifiers, key })
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.modifiers;
        for (on, name) in [(m.ctrl, "Ctrl"), (m.alt, "Alt"), (m.shift, "Shift"), (m.win, "Win")] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes() {
        let h: Hotkey = "ctrl + alt+t".parse().unwrap();
        assert!(h.modifiers.ctrl && h.modifiers.alt && !h.modifiers.shift);
        assert_eq!(h.key.vk(), 0x54);
        assert_eq!(h.to_string(), "Ctrl+Alt+T");
        assert_eq!("Win+Shift+f12".parse::<Hotkey>().unwrap().key.vk(), 0x7B);
        assert_eq!("Ctrl+Shift+Space".parse::<Hotkey>().unwrap().key.vk(), 0x20);
    }

    #[test]
    fn keys_from_virtual_codes() {
        for name in ["A", "Z", "0", "9", "F1", "F24", "Space", "Esc", "Left", "Delete"] {
            let k: Hotkey = format!("Ctrl+{name}").parse().unwrap();
            assert_eq!(Key::from_vk(k.key.vk()), Some(k.key), "{name}");
        }
        assert_eq!(Key::from_vk(0x11), None);
    }

    #[test]
    fn rejects_invalid() {
        assert_eq!("".parse::<Hotkey>(), Err(HotkeyError::Empty));
        assert!(matches!("T".parse::<Hotkey>(), Err(HotkeyError::NoModifier(_))));
        assert!(matches!("Ctrl+Alt".parse::<Hotkey>(), Err(HotkeyError::NoKey(_))));
        assert!(matches!("Ctrl+Foo".parse::<Hotkey>(), Err(HotkeyError::UnknownKey(_))));
        assert!(matches!("Ctrl+A+B".parse::<Hotkey>(), Err(HotkeyError::TwoKeys(_))));
        assert!(matches!("Ctrl+F25".parse::<Hotkey>(), Err(HotkeyError::UnknownKey(_))));
    }
}
