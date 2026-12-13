//! What the settings window edits: slider ranges, edits of single keys that
//! keep the user's comments, defaults per page, hotkey checks.

use std::path::Path;
use std::{fs, io};

use toml_edit::{Array, DocumentMut, Item, Table, Value};

use crate::config::{Config, DEFAULT_CONFIG_TOML};
use crate::domain::Mode;
use crate::hotkey::Hotkey;

/// A slider: the whole hard range, and the recommended part of it. The window
/// draws the recommended part bright and the rest dim; a value may sit anywhere
/// inside the hard range. Values are in display units; `factor` converts them to
/// the number stored in the file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderSpec {
    pub id: &'static str,
    pub table: &'static str,
    pub key: &'static str,
    pub min: f32,
    pub rec_lo: f32,
    pub rec_hi: f32,
    pub max: f32,
    pub step: f32,
    pub unit: &'static str,
    /// stored = display * factor
    pub factor: f32,
}

const fn spec(
    id: &'static str,
    table: &'static str,
    key: &'static str,
    range: [f32; 4],
    step: f32,
    unit: &'static str,
    factor: f32,
) -> SliderSpec {
    SliderSpec { id, table, key, min: range[0], rec_lo: range[1], rec_hi: range[2], max: range[3], step, unit, factor }
}

/// The one table of slider ranges: `[hard min, recommended from, recommended to, hard max]`.
/// Floors: opacity 10 %, sizes 200 px.
pub const SLIDERS: [SliderSpec; 9] = [
    spec("opacity", "popup", "opacity", [10.0, 55.0, 90.0, 100.0], 1.0, "%", 0.01),
    spec("width", "popup", "max_width", [200.0, 360.0, 640.0, 1200.0], 10.0, "px", 1.0),
    spec("height", "popup", "max_height", [200.0, 300.0, 800.0, 1400.0], 10.0, "px", 1.0),
    spec("margin", "popup", "margin_px", [0.0, 8.0, 40.0, 120.0], 1.0, "px", 1.0),
    spec("reveal", "popup", "reveal_ms", [0.0, 100.0, 300.0, 1000.0], 10.0, "ms", 1.0),
    spec("hide", "popup", "hide_delay_ms", [0.0, 150.0, 500.0, 1500.0], 10.0, "ms", 1.0),
    spec("anim", "popup", "anim_ms", [0.0, 150.0, 300.0, 1000.0], 10.0, "ms", 1.0),
    spec("autohide", "popup", "auto_hide_s", [0.0, 5.0, 30.0, 120.0], 1.0, "s", 1.0),
    spec("timeout", "engine", "timeout_s", [5.0, 15.0, 60.0, 180.0], 1.0, "s", 1.0),
];

pub fn slider(id: &str) -> Option<&'static SliderSpec> {
    SLIDERS.iter().find(|s| s.id == id)
}

impl SliderSpec {
    /// Snaps a display value to the step and the hard range.
    pub fn clamp(&self, v: f32) -> f32 {
        ((v / self.step).round() * self.step).clamp(self.min, self.max)
    }

    /// The value of this slider in `cfg`, in display units.
    pub fn display(&self, cfg: &Config) -> f32 {
        let p = &cfg.popup;
        let stored = match self.id {
            "opacity" => p.opacity,
            "width" => p.max_width as f32,
            "height" => p.max_height as f32,
            "margin" => p.margin_px as f32,
            "reveal" => p.reveal_ms as f32,
            "hide" => p.hide_delay_ms as f32,
            "anim" => p.anim_ms as f32,
            "autohide" => p.auto_hide_s as f32,
            _ => cfg.engine.timeout_s as f32,
        };
        (stored / self.factor).round()
    }

    /// The edit that stores display value `v`.
    pub fn edit(&self, v: f32) -> Edit {
        let v = self.clamp(v);
        let value = if self.factor == 1.0 {
            EditValue::Int(v as i64)
        } else {
            EditValue::Float((f64::from(v) * f64::from(self.factor) * 100.0).round() / 100.0)
        };
        Edit { table: self.table.into(), key: self.key.into(), value }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EditValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    List(Vec<String>),
}

/// One key to set in the config file.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub table: String,
    pub key: String,
    pub value: EditValue,
}

impl Edit {
    pub fn str(table: &str, key: &str, v: impl Into<String>) -> Edit {
        Edit { table: table.into(), key: key.into(), value: EditValue::Str(v.into()) }
    }
    pub fn bool(table: &str, key: &str, v: bool) -> Edit {
        Edit { table: table.into(), key: key.into(), value: EditValue::Bool(v) }
    }
    pub fn list(table: &str, key: &str, v: Vec<String>) -> Edit {
        Edit { table: table.into(), key: key.into(), value: EditValue::List(v) }
    }
    pub fn int(table: &str, key: &str, v: i64) -> Edit {
        Edit { table: table.into(), key: key.into(), value: EditValue::Int(v) }
    }
}

/// The pages of the settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Hotkeys,
    Popup,
    Motion,
    Language,
    Engine,
}

impl Page {
    pub const ALL: [Page; 5] = [Page::Hotkeys, Page::Popup, Page::Motion, Page::Language, Page::Engine];

    pub fn name(self) -> &'static str {
        match self {
            Page::Hotkeys => "hotkeys",
            Page::Popup => "popup",
            Page::Motion => "motion",
            Page::Language => "language",
            Page::Engine => "engine",
        }
    }
}

/// Edits that put every key of `page` back to its default.
pub fn reset_edits(page: Page) -> Vec<Edit> {
    let d = Config::default();
    let slider_edit = |id: &str| {
        let s = slider(id).expect("known slider");
        s.edit(s.display(&d))
    };
    match page {
        Page::Hotkeys => vec![
            Edit::str("hotkeys", "translate", d.hotkeys.translate.clone()),
            Edit::str("hotkeys", "region", d.hotkeys.region.clone()),
            Edit::str("hotkeys", "proofread", d.hotkeys.proofread.clone()),
        ],
        Page::Popup => vec![
            Edit::str("popup", "corner", serde_name(&d.popup.corner)),
            Edit::str("popup", "layout", serde_name(&d.popup.layout)),
            Edit::bool("popup", "bars_always_visible", d.popup.bars_always_visible),
            slider_edit("width"),
            slider_edit("height"),
            slider_edit("opacity"),
            slider_edit("margin"),
        ],
        Page::Motion => vec![slider_edit("reveal"), slider_edit("hide"), slider_edit("anim"), slider_edit("autohide")],
        Page::Language => vec![Edit::str("language", "target", d.language.target.clone())],
        Page::Engine => vec![
            Edit::str("engine", "provider", d.engine.provider.clone()),
            Edit::str("groq", "endpoint", d.groq.endpoint.clone()),
            Edit::str("groq", "keys_file", d.groq.keys_file.clone()),
            Edit::list("groq", "models", d.groq.models.clone()),
            Edit::list("groq", "vision_models", d.groq.vision_models.clone()),
            Edit::str("groq", "reasoning_effort", d.groq.reasoning_effort.clone()),
            Edit::str("gemini", "endpoint", d.gemini.endpoint.clone()),
            Edit::str("gemini", "keys_file", d.gemini.keys_file.clone()),
            Edit::list("gemini", "models", d.gemini.models.clone()),
            Edit::str("gemini", "thinking_level", d.gemini.thinking_level.clone()),
            slider_edit("timeout"),
        ],
    }
}

/// The name a config enum has in the file (`bottom-right`, `allright`).
pub fn serde_name<T: serde::Serialize>(v: &T) -> String {
    #[derive(serde::Serialize)]
    struct W<'a, T: serde::Serialize> {
        v: &'a T,
    }
    toml::to_string(&W { v })
        .ok()
        .and_then(|s| s.split_once('=').map(|(_, r)| r.trim().trim_matches('"').to_string()))
        .unwrap_or_default()
}

fn to_value(v: &EditValue) -> Value {
    match v {
        EditValue::Str(s) => Value::from(s.as_str()),
        EditValue::Int(i) => Value::from(*i),
        EditValue::Float(f) => Value::from(*f),
        EditValue::Bool(b) => Value::from(*b),
        EditValue::List(l) => Value::Array(l.iter().map(String::as_str).collect::<Array>()),
    }
}

/// The Gemini keys of the old flat layout move from `[engine]` into a new `[gemini]` table,
/// so that writing one key of `[gemini]` does not hide the others.
fn move_flat_gemini_keys(doc: &mut DocumentMut) {
    if doc.contains_key("gemini") {
        return;
    }
    let Some(engine) = doc.get_mut("engine").and_then(Item::as_table_mut) else { return };
    let mut gemini = Table::new();
    for key in ["endpoint", "keys_file", "models", "thinking_level"] {
        if let Some(item) = engine.remove(key) {
            gemini.insert(key, item);
        }
    }
    if !gemini.is_empty() {
        doc.insert("gemini", Item::Table(gemini));
    }
}

/// Sets the edits in `text` (comments, order and unknown keys stay) and returns the new text.
pub fn edit_text(text: &str, edits: &[Edit]) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    if edits.iter().any(|e| e.table == "gemini") {
        move_flat_gemini_keys(&mut doc);
    }
    for e in edits {
        let table = match doc.entry(&e.table).or_insert_with(|| Item::Table(Table::new())) {
            Item::Table(t) => t,
            _ => return Err(format!("[{}] is not a table", e.table)),
        };
        let mut new = to_value(&e.value);
        // Keep the comment after the old value.
        if let Some(old) = table.get(&e.key).and_then(Item::as_value) {
            *new.decor_mut() = old.decor().clone();
        } else {
            new.decor_mut().set_prefix(" ");
        }
        table.insert(&e.key, Item::Value(new));
    }
    Ok(doc.to_string())
}

/// `cfg` with `edits` applied (the settings window shows this before the file is saved).
pub fn apply_to_config(cfg: &Config, edits: &[Edit]) -> Option<Config> {
    let text = toml::to_string(cfg).ok()?;
    Config::parse(&edit_text(&text, edits).ok()?).ok()
}

/// Applies `edits` to the config file at `path` (a missing file starts from the commented default).
pub fn apply_edits(path: &Path, edits: &[Edit]) -> Result<(), String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => DEFAULT_CONFIG_TOML.to_string(),
        Err(e) => return Err(e.to_string()),
    };
    let new = edit_text(&text, edits)?;
    if new == text {
        return Ok(());
    }
    // The result must still be a valid config: refuse to write what the app would reject.
    Config::parse(&new).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, &new).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Why `combo` cannot be the hotkey of `mode`, in plain words.
pub fn combo_problem(mode: Mode, combo: &Hotkey, current: &[(Mode, Hotkey)]) -> Option<String> {
    if combo.modifiers.is_empty() {
        return Some("Add Ctrl, Alt, Shift or Win.".into());
    }
    let other = current.iter().find(|(m, h)| *m != mode && h == combo)?;
    let what = match other.0 {
        Mode::Translate => "Translate",
        Mode::Region => "Region",
        Mode::Proofread => "Proofread",
    };
    Some(format!("{what} already uses {combo}."))
}

/// Why `model` cannot be added to `chain`.
pub fn model_problem(model: &str, chain: &[String]) -> Option<String> {
    if model.trim().is_empty() {
        return Some("Type a model name.".into());
    }
    chain.iter().any(|m| m == model.trim()).then(|| "Already in the list.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_keep_comments_and_unknown_keys() {
        let text = "# mine\n[popup]\nopacity = 0.68  # glass\nfuture = 1\n[groq]\nmodels = [\"a\"]  # chain\n";
        let out = edit_text(
            text,
            &[
                SLIDERS[0].edit(40.0),
                Edit::list("groq", "models", vec!["b".into(), "c".into()]),
                Edit::bool("popup", "bars_always_visible", true),
                Edit::int("popup", "max_width", 300),
            ],
        )
        .unwrap();
        assert!(out.starts_with("# mine\n"), "{out}");
        assert!(out.contains("opacity = 0.4  # glass"), "{out}");
        assert!(out.contains("future = 1"), "{out}");
        assert!(out.contains("models = [\"b\", \"c\"]  # chain"), "{out}");
        assert!(out.contains("bars_always_visible = true"), "{out}");
        let cfg = Config::parse(&out).unwrap();
        assert_eq!(cfg.popup.max_width, 300);
        assert_eq!(cfg.groq.models, ["b", "c"]);
    }

    #[test]
    fn missing_file_starts_from_the_commented_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        apply_edits(&path, &[Edit::str("popup", "corner", "top-left")]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# nirukta configuration"));
        assert_eq!(Config::parse(&text).unwrap().popup.corner, crate::config::Corner::TopLeft);
    }

    #[test]
    fn a_broken_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[popup\nx=").unwrap();
        assert!(apply_edits(&path, &[Edit::int("popup", "max_width", 300)]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[popup\nx=");
    }

    #[test]
    fn reset_gives_the_defaults() {
        let junk = [
            Edit::str("popup", "corner", "top-left"),
            Edit::str("popup", "layout", "right"),
            Edit::int("popup", "max_width", 300),
            Edit::int("popup", "anim_ms", 5),
            Edit::str("hotkeys", "translate", "Ctrl+Alt+Shift+6"),
            Edit::list("groq", "models", vec!["x".into()]),
            Edit::str("engine", "provider", "gemini"),
            Edit::str("gemini", "thinking_level", "high"),
        ];
        let mut text = edit_text(DEFAULT_CONFIG_TOML, &junk).unwrap();
        assert_ne!(Config::parse(&text).unwrap(), Config::default());
        for page in Page::ALL {
            text = edit_text(&text, &reset_edits(page)).unwrap();
        }
        assert_eq!(Config::parse(&text).unwrap(), Config::default());
    }

    #[test]
    fn edits_apply_to_a_config_value() {
        let cfg = apply_to_config(&Config::default(), &[SLIDERS[1].edit(250.0), Edit::str("popup", "corner", "top-left")]).unwrap();
        assert_eq!(cfg.popup.max_width, 250);
        assert_eq!(cfg.popup.corner, crate::config::Corner::TopLeft);
        assert_eq!(cfg.popup.opacity, 0.68);
    }

    #[test]
    fn slider_table_is_sane() {
        let d = Config::default();
        for s in SLIDERS {
            assert!(s.min <= s.rec_lo && s.rec_lo < s.rec_hi && s.rec_hi <= s.max, "{}", s.id);
            assert_eq!(s.clamp(s.display(&d)), s.display(&d), "{}", s.id);
        }
        assert_eq!(slider("opacity").unwrap().clamp(3.0), 10.0);
        assert_eq!(slider("width").unwrap().clamp(50.0), 200.0);
    }

    #[test]
    fn combo_checks() {
        let cur: Vec<(Mode, Hotkey)> =
            vec![(Mode::Translate, "Ctrl+Alt+T".parse().unwrap()), (Mode::Region, "Ctrl+Alt+S".parse().unwrap())];
        let region: Hotkey = "Ctrl+Alt+S".parse().unwrap();
        assert!(combo_problem(Mode::Translate, &region, &cur).unwrap().contains("Region"));
        assert!(combo_problem(Mode::Region, &region, &cur).is_none());
        assert!(model_problem("a", &["a".into()]).is_some());
    }

    #[test]
    fn provider_switch_and_groq_models_edit() {
        let text = edit_text(
            DEFAULT_CONFIG_TOML,
            &[Edit::str("engine", "provider", "gemini"), Edit::list("groq", "models", vec!["m1".into(), "m2".into()])],
        )
        .unwrap();
        assert!(text.contains("provider = \"gemini\"          # groq | gemini"), "{text}");
        let cfg = Config::parse(&text).unwrap();
        assert_eq!(cfg.engine.provider, "gemini");
        assert_eq!(cfg.groq.models, ["m1", "m2"]);
        assert_eq!(cfg.engine_config().api, "gemini");
        assert_eq!(cfg.gemini, Config::default().gemini);
    }

    const OLD_FILE: &str = "# mine\n[engine]\nendpoint = \"http://localhost:9\"  # local\nkeys_file = 'k.json'\nmodels = [\"gx\"]\nthinking_level = \"low\"\ntimeout_s = 12\n";

    #[test]
    fn editing_groq_on_an_old_flat_file_keeps_the_gemini_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, OLD_FILE).unwrap();
        apply_edits(&path, &[Edit::str("groq", "keys_file", "gsk.json")]).unwrap();
        let cfg = Config::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cfg.groq.keys_file, "gsk.json");
        assert_eq!((cfg.gemini.endpoint.as_str(), cfg.gemini.keys_file.as_str()), ("http://localhost:9", "k.json"));
        assert_eq!((cfg.gemini.models.clone(), cfg.gemini.thinking_level.as_str()), (vec!["gx".to_string()], "low"));
        assert_eq!(cfg.engine.timeout_s, 12);
    }

    #[test]
    fn editing_gemini_on_an_old_flat_file_moves_the_old_keys() {
        let out = edit_text(OLD_FILE, &[Edit::str("gemini", "thinking_level", "high")]).unwrap();
        assert!(out.starts_with("# mine\n"), "{out}");
        assert!(out.contains("endpoint = \"http://localhost:9\"  # local"), "{out}");
        let cfg = Config::parse(&out).unwrap();
        assert_eq!(cfg.gemini.thinking_level, "high");
        assert_eq!((cfg.gemini.endpoint.as_str(), cfg.gemini.keys_file.as_str()), ("http://localhost:9", "k.json"));
        assert_eq!(cfg.gemini.models, ["gx"]);
        assert_eq!(cfg.engine.timeout_s, 12);
    }
}
