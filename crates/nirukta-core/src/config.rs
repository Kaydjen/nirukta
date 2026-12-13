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

/// The resolved settings the engine is built from (see `Config::engine_config`).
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

/// The `[engine]` table: which service answers, plus what is common to all of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineSection {
    /// `groq` or `gemini`.
    pub provider: String,
    pub timeout_s: u32,
    /// Directory with prompt files overriding the built-in prompts.
    pub prompts_dir: Option<PathBuf>,
    // Keys of the old flat layout, read once and moved into `[gemini]` by `Config::parse`.
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keys_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_level: Option<String>,
}

/// The `[groq]` table (OpenAI-compatible API).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroqConfig {
    pub endpoint: String,
    /// JSON file with the API keys; empty = not configured.
    pub keys_file: String,
    /// Models tried in order when one fails or is out of quota.
    pub models: Vec<String>,
    /// Models for region (image) requests; empty = use `models`.
    pub vision_models: Vec<String>,
    pub reasoning_effort: String,
}

/// The `[gemini]` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeminiConfig {
    pub endpoint: String,
    pub keys_file: String,
    pub models: Vec<String>,
    pub thinking_level: String,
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
    pub engine: EngineSection,
    pub groq: GroqConfig,
    pub gemini: GeminiConfig,
    pub log: LogConfig,
}

pub const PROVIDERS: [&str; 2] = ["groq", "gemini"];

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

impl Default for EngineSection {
    fn default() -> Self {
        Self {
            provider: "groq".into(),
            timeout_s: 30,
            prompts_dir: None,
            endpoint: None,
            keys_file: None,
            models: None,
            thinking_level: None,
        }
    }
}

impl Default for GroqConfig {
    fn default() -> Self {
        Self {
            endpoint: "https://api.groq.com/openai/v1".into(),
            keys_file: String::new(),
            models: ["qwen/qwen3.8-27b", "openai/gpt-oss-120b"].map(String::from).into(),
            vision_models: vec!["qwen/qwen3.8-27b".into()],
            reasoning_effort: "low".into(),
        }
    }
}

impl Default for GeminiConfig {
    fn default() -> Self {
        let d = EngineConfig::default();
        Self { endpoint: d.endpoint, keys_file: d.keys_file, models: d.models, thinking_level: d.thinking_level }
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
        let mut cfg: Config = toml::from_str(text)?;
        // The old layout kept the Gemini settings flat in `[engine]`; without a `[gemini]`
        // table they still count.
        let has_gemini = text.parse::<toml::Table>()?.contains_key("gemini");
        let e = &mut cfg.engine;
        let (endpoint, keys_file, models, level) =
            (e.endpoint.take(), e.keys_file.take(), e.models.take(), e.thinking_level.take());
        if !has_gemini {
            let g = &mut cfg.gemini;
            g.endpoint = endpoint.unwrap_or_else(|| g.endpoint.clone());
            g.keys_file = keys_file.unwrap_or_else(|| g.keys_file.clone());
            g.models = models.unwrap_or_else(|| g.models.clone());
            g.thinking_level = level.unwrap_or_else(|| g.thinking_level.clone());
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// What the engine is built from: the chosen provider's table plus the common settings.
    pub fn engine_config(&self) -> EngineConfig {
        let e = &self.engine;
        if e.provider == "gemini" {
            let g = &self.gemini;
            EngineConfig {
                endpoint: g.endpoint.clone(),
                keys_file: g.keys_file.clone(),
                models: g.models.clone(),
                thinking_level: g.thinking_level.clone(),
                timeout_s: e.timeout_s,
                prompts_dir: e.prompts_dir.clone(),
                api: "gemini".into(),
                reasoning_effort: String::new(),
                vision_models: Vec::new(),
            }
        } else {
            let g = &self.groq;
            EngineConfig {
                endpoint: g.endpoint.clone(),
                keys_file: g.keys_file.clone(),
                models: g.models.clone(),
                thinking_level: String::new(),
                timeout_s: e.timeout_s,
                prompts_dir: e.prompts_dir.clone(),
                api: "openai".into(),
                reasoning_effort: g.reasoning_effort.clone(),
                vision_models: g.vision_models.clone(),
            }
        }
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
        if !PROVIDERS.contains(&self.engine.provider.as_str()) {
            return bad(format!("[engine] provider `{}` is unknown; use groq or gemini", self.engine.provider));
        }
        if self.groq.models.is_empty() {
            return bad("[groq] models must list at least one model".into());
        }
        if self.gemini.models.is_empty() {
            return bad("[gemini] models must list at least one model".into());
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
provider = "groq"          # groq | gemini
timeout_s = 30             # seconds to wait for one model before moving on
# prompts_dir = 'C:\path\to\prompts'   # optional: lookup.md, translate.md, proofread.md, region.md override the built-in prompts

[groq]
endpoint = "https://api.groq.com/openai/v1"
# Path to a JSON file {"keys": ["gsk_..."]}; keys come from console.groq.com/keys. Empty = not configured.
# Free limits are per account and per model (about 1000 requests a day, ~8000 tokens a minute),
# so several keys of one account do not add speed.
keys_file = ""
models = ["qwen/qwen3.8-27b", "openai/gpt-oss-120b"]   # tried in order on failure or quota
vision_models = ["qwen/qwen3.8-27b"]   # used for screen regions; empty = same as models
reasoning_effort = "low"   # low | medium | high; applies to the gpt-oss models only

[gemini]
endpoint = "https://generativelanguage.googleapis.com"
keys_file = ""             # path to a JSON file {"keys": ["..."]}; empty = not configured
models = ["gemini-3-flash-preview", "gemini-3.6-flash", "gemini-3.1-flash-lite"]   # tried in order on failure or quota
thinking_level = "minimal" # minimal | low | medium | high; minimal = fastest

[log]
level = "info"             # off | error | warn | info | debug | trace
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// The hand-edited file of the old flat layout.
    const OLD_LAYOUT: &str = r#"
[hotkeys]
translate = "Ctrl+Alt+T"
[engine]
endpoint = "http://localhost:9"
keys_file = 'C:\keys\gemini.json'
models = ["gemini-x", "gemini-y"]
thinking_level = "low"
timeout_s = 12
"#;

    #[test]
    fn old_flat_layout_fills_the_gemini_table() {
        let cfg = Config::parse(OLD_LAYOUT).unwrap();
        assert_eq!(cfg.engine.provider, "groq");
        assert_eq!(cfg.engine.timeout_s, 12);
        assert_eq!(cfg.gemini.endpoint, "http://localhost:9");
        assert_eq!(cfg.gemini.keys_file, r"C:\keys\gemini.json");
        assert_eq!(cfg.gemini.models, ["gemini-x", "gemini-y"]);
        assert_eq!(cfg.gemini.thinking_level, "low");
        assert_eq!(cfg.groq, GroqConfig::default());
        // Choosing gemini resolves to the old values.
        let g = Config::parse(&OLD_LAYOUT.replace("[engine]\n", "[engine]\nprovider = \"gemini\"\n")).unwrap().engine_config();
        assert_eq!((g.api.as_str(), g.timeout_s, g.models.len()), ("gemini", 12, 2));
    }

    #[test]
    fn a_gemini_table_wins_over_the_flat_keys() {
        let cfg = Config::parse("[engine]\nmodels = [\"old\"]\n[gemini]\nmodels = [\"new\"]\n").unwrap();
        assert_eq!(cfg.gemini.models, ["new"]);
    }

    #[test]
    fn provider_picks_the_table() {
        let groq = Config::default().engine_config();
        assert_eq!(groq.api, "openai");
        assert_eq!(groq.models, ["qwen/qwen3.8-27b", "openai/gpt-oss-120b"]);
        assert_eq!(groq.vision_models, ["qwen/qwen3.8-27b"]);
        assert_eq!(groq.reasoning_effort, "low");
        let gem = Config::parse("[engine]\nprovider = \"gemini\"").unwrap().engine_config();
        assert_eq!(gem, EngineConfig::default());
        assert_ne!(groq, gem);
    }

    #[test]
    fn unknown_provider_is_refused_in_plain_words() {
        let err = Config::parse("[engine]\nprovider = \"openia\"").unwrap_err().to_string();
        assert!(err.contains("provider `openia` is unknown"), "{err}");
    }
}
