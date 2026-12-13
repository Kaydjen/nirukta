//! Configuration schema, defaults and validation.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::domain::Mode;
use crate::hotkey::{Hotkey, HotkeyError};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config: {0}")]
    Io(#[from] std::io::Error),
    #[error("config syntax: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Placement of the popup's side bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutPreset {
    Def,
    Left,
    Right,
    Allright,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub translate: String,
    pub region: String,
    pub proofread: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PopupConfig {
    pub corner: Corner,
    pub margin_px: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub opacity: f32,
    pub layout: LayoutPreset,
    pub bars_always_visible: bool,
    pub reveal_ms: u32,
    pub hide_delay_ms: u32,
    pub anim_ms: u32,
    /// Seconds until the popup hides itself; 0 = never.
    pub auto_hide_s: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LanguageConfig {
    pub target: String,
    /// Codes offered by the popup's language menu.
    pub choices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    pub endpoint: String,
    /// JSON file with the API keys; empty = not configured.
    pub keys_file: String,
    /// Models tried in order when one fails or is out of quota.
    pub models: Vec<String>,
    pub thinking_level: String,
    pub timeout_s: u32,
    /// Directory with prompt files overriding the built-in prompts.
    pub prompts_dir: Option<PathBuf>,
    /// Wire format of the endpoint: `gemini` or `openai` (OpenAI-compatible, e.g. Groq).
    pub api: String,
    /// `reasoning_effort` sent to models that take it (OpenAI-compatible API); empty = not sent.
    pub reasoning_effort: String,
    /// Models for region (image) requests; empty = use `models`.
    pub vision_models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    pub level: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hotkeys: HotkeysConfig,
    pub popup: PopupConfig,
    pub language: LanguageConfig,
    pub engine: EngineConfig,
    pub log: LogConfig,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self { translate: "Ctrl+Alt+T".into(), region: "Ctrl+Alt+S".into(), proofread: "Ctrl+Alt+P".into() }
    }
}

impl Default for PopupConfig {
    fn default() -> Self {
        Self {
            corner: Corner::BottomRight,
            margin_px: 16,
            max_width: 460,
            max_height: 520,
            opacity: 0.68,
            layout: LayoutPreset::Def,
            bars_always_visible: false,
            reveal_ms: 150,
            hide_delay_ms: 250,
            anim_ms: 220,
            auto_hide_s: 0,
        }
    }
}

impl Default for LanguageConfig {
    fn default() -> Self {
        Self { target: "ru".into(), choices: ["ru", "en", "pl", "uk", "de"].map(String::from).into() }
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            endpoint: "https://generativelanguage.googleapis.com".into(),
            keys_file: String::new(),
            models: ["gemini-3-flash-preview", "gemini-3.6-flash", "gemini-3.1-flash-lite"]
                .map(String::from)
                .into(),
            thinking_level: "minimal".into(),
            timeout_s: 30,
            prompts_dir: None,
            api: "gemini".into(),
            reasoning_effort: String::new(),
            vision_models: Vec::new(),
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { level: "info".into() }
    }
}

/// The three hotkeys of a validated config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkeys {
    pub translate: Hotkey,
    pub region: Hotkey,
    pub proofread: Hotkey,
}

impl ParsedHotkeys {
    pub fn get(&self, mode: Mode) -> &Hotkey {
        match mode {
            Mode::Translate => &self.translate,
            Mode::Region => &self.region,
            Mode::Proofread => &self.proofread,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let cfg: Config = toml::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn hotkeys(&self) -> Result<ParsedHotkeys, HotkeyError> {
        let h = &self.hotkeys;
        Ok(ParsedHotkeys { translate: h.translate.parse()?, region: h.region.parse()?, proofread: h.proofread.parse()? })
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let bad = |msg: String| Err(ConfigError::Invalid(msg));
        let keys = self.hotkeys().map_err(|e| ConfigError::Invalid(format!("[hotkeys] {e}")))?;
        if keys.translate == keys.region || keys.translate == keys.proofread || keys.region == keys.proofread {
            return bad("[hotkeys] two actions share the same hotkey".into());
        }
        let p = &self.popup;
        if !(0.1..=1.0).contains(&p.opacity) {
            return bad(format!("[popup] opacity {} is outside 0.1..1.0", p.opacity));
        }
        if p.max_width == 0 || p.max_height == 0 {
            return bad("[popup] max_width and max_height must be above 0".into());
        }
        if self.language.target.trim().is_empty() {
            return bad("[language] target is empty".into());
        }
        if self.language.choices.is_empty() || self.language.choices.iter().any(|c| c.trim().is_empty()) {
            return bad("[language] choices must list at least one language code".into());
        }
        if self.engine.models.is_empty() {
            return bad("[engine] models must list at least one model".into());
        }
        if self.engine.timeout_s == 0 {
            return bad("[engine] timeout_s must be above 0".into());
        }
        if self.log.level.parse::<tracing::Level>().is_err() && self.log.level != "off" {
            return bad(format!("[log] unknown level `{}`", self.log.level));
        }
        Ok(())
    }
}

/// Commented default file written on first run; parses to `Config::default()`.
pub const DEFAULT_CONFIG_TOML: &str = r#"# nirukta configuration. Saved changes are applied without a restart.
# A broken file is ignored (the last good settings stay) and the error is logged.

[hotkeys]
# Modifiers: Ctrl, Alt, Shift, Win. Keys: A-Z, 0-9, F1-F24, Space, Enter, Tab, Esc, arrows, ...
translate = "Ctrl+Alt+T"   # selected word -> dictionary card, phrase -> translation
region = "Ctrl+Alt+S"      # drag a screen region and translate its text
proofread = "Ctrl+Alt+P"   # proofread the selection, with Replace

[popup]
corner = "bottom-right"    # top-left | top-right | bottom-left | bottom-right
margin_px = 16             # gap between the popup and the screen edge, px
max_width = 460            # logical px
max_height = 520           # taller answers scroll
opacity = 0.68             # 0.1 .. 1.0
layout = "def"             # side bars: def | left | right | allright
bars_always_visible = false   # true = the side bars stay visible instead of appearing on hover
reveal_ms = 150            # hover time before a bar slides in
hide_delay_ms = 250        # time after the cursor leaves before a bar slides out
anim_ms = 220              # bar slide time
auto_hide_s = 0            # seconds until the popup hides itself; 0 = never

[language]
target = "ru"              # language code of the translation
choices = ["ru", "en", "pl", "uk", "de"]   # offered by the language menu of the popup

[engine]
endpoint = "https://generativelanguage.googleapis.com"   # Gemini API base URL
keys_file = ""             # path to a JSON file {"keys": ["..."]}; empty = not configured
models = ["gemini-3-flash-preview", "gemini-3.6-flash", "gemini-3.1-flash-lite"]   # tried in order on failure or quota
thinking_level = "minimal" # Gemini thinking level; minimal = fastest
timeout_s = 30             # seconds to wait for one model before moving on
# prompts_dir = 'C:\path\to\prompts'   # optional: lookup.md, translate.md, proofread.md, region.md override the built-in prompts

[log]
level = "info"             # off | error | warn | info | debug | trace
"#;
