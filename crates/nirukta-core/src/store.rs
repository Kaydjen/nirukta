//! Loading the config file, keeping the last good version, hot reload.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fs, io, thread};

use notify::{EventKind, RecursiveMode, Watcher};

use crate::config::{Config, ConfigError, DEFAULT_CONFIG_TOML};

/// Holds the active config. A file that fails to load never replaces it.
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    current: Config,
    last_error: Option<String>,
}

impl ConfigStore {
    /// Loads `path`. A missing file gives the defaults; a broken one gives the
    /// defaults and records the error (see [`ConfigStore::last_error`]).
    pub fn load(path: impl Into<PathBuf>) -> ConfigStore {
        let mut store = ConfigStore { path: path.into(), current: Config::default(), last_error: None };
        let _ = store.reload();
        store
    }

    /// Re-reads the file. On error the previous config stays active.
    pub fn reload(&mut self) -> Result<&Config, ConfigError> {
        match Self::read(&self.path) {
            Ok(cfg) => {
                self.current = cfg;
                self.last_error = None;
                Ok(&self.current)
            }
            Err(e) => {
                self.last_error = Some(e.to_string());
                Err(e)
            }
        }
    }

    fn read(path: &Path) -> Result<Config, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => Config::parse(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes the commented default file unless the path already exists.
    pub fn write_default_if_missing(path: &Path) -> io::Result<bool> {
        if path.exists() {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, DEFAULT_CONFIG_TOML)?;
        Ok(true)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn current(&self) -> &Config {
        &self.current
    }

    /// Error of the latest load attempt, `None` when it succeeded.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }
}

#[derive(Debug)]
pub enum ConfigEvent {
    Changed(Box<Config>),
    Invalid(ConfigError),
}

/// Keeps the file watcher alive; dropping it stops hot reload.
pub struct ConfigWatcher {
    _watcher: notify::RecommendedWatcher,
}

/// Watches the config file of `store`; after each burst of changes (quiet for
/// `debounce`) reloads it and reports the outcome through `tx`.
pub fn watch(
    store: Arc<Mutex<ConfigStore>>,
    tx: Sender<ConfigEvent>,
    debounce: Duration,
) -> notify::Result<ConfigWatcher> {
    let path = store.lock().unwrap().path().to_path_buf();
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = path.file_name().map(|n| n.to_os_string());

    let (raw_tx, raw_rx) = mpsc::channel::<notify::Event>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            let _ = raw_tx.send(ev);
        }
    })?;
    watcher.watch(&dir, RecursiveMode::NonRecursive)?;

    let relevant = move |ev: &notify::Event| {
        !matches!(ev.kind, EventKind::Access(_)) && ev.paths.iter().any(|p| p.file_name() == name.as_deref())
    };
    thread::Builder::new().name("config-watch".into()).spawn(move || {
        while let Ok(first) = raw_rx.recv() {
            let mut hit = relevant(&first);
            loop {
                match raw_rx.recv_timeout(debounce) {
                    Ok(ev) => hit |= relevant(&ev),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if !hit {
                continue;
            }
            let event = match store.lock().unwrap().reload() {
                Ok(cfg) => ConfigEvent::Changed(Box::new(cfg.clone())),
                Err(e) => ConfigEvent::Invalid(e),
            };
            if tx.send(event).is_err() {
                return;
            }
        }
    })?;
    Ok(ConfigWatcher { _watcher: watcher })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Corner, LayoutPreset};

    const FULL: &str = r#"
[hotkeys]
translate = "Ctrl+Shift+Space"
region = "Alt+Q"
proofread = "Ctrl+Alt+D"
[popup]
corner = "top-left"
margin_px = 8
max_width = 300
max_height = 400
opacity = 0.5
layout = "allright"
bars_always_visible = true
reveal_ms = 100
hide_delay_ms = 200
anim_ms = 300
auto_hide_s = 12
[language]
target = "pl"
[engine]
provider = "gemini"
timeout_s = 5
prompts_dir = "p"
[gemini]
endpoint = "http://localhost:1"
keys_file = "k.json"
models = ["m1"]
thinking_level = "low"
[groq]
models = ["g1"]
[log]
level = "debug"
"#;

    fn tmp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        (dir, path)
    }

    #[test]
    fn parses_full_file() {
        let cfg = Config::parse(FULL).unwrap();
        assert_eq!(cfg.popup.corner, Corner::TopLeft);
        assert_eq!(cfg.popup.layout, LayoutPreset::Allright);
        assert_eq!(cfg.popup.auto_hide_s, 12);
        assert_eq!(cfg.language.target, "pl");
        assert_eq!(cfg.gemini.models, ["m1"]);
        assert_eq!(cfg.engine_config().models, ["m1"]);
        assert_eq!(cfg.groq.models, ["g1"]);
        assert_eq!(cfg.hotkeys().unwrap().region.to_string(), "Alt+Q");
    }

    #[test]
    fn defaults_when_missing() {
        let (_d, path) = tmp();
        let store = ConfigStore::load(&path);
        assert_eq!(store.current(), &Config::default());
        assert!(store.last_error().is_none());
        assert_eq!(store.current().popup.corner, Corner::BottomRight);
    }

    #[test]
    fn default_file_matches_defaults() {
        assert_eq!(Config::parse(DEFAULT_CONFIG_TOML).unwrap(), Config::default());
        let (_d, path) = tmp();
        assert!(ConfigStore::write_default_if_missing(&path).unwrap());
        assert!(!ConfigStore::write_default_if_missing(&path).unwrap());
    }

    #[test]
    fn partial_file_merges_with_defaults() {
        let cfg = Config::parse("[popup]\ncorner = \"top-right\"\n[language]\ntarget = \"de\"").unwrap();
        assert_eq!(cfg.popup.corner, Corner::TopRight);
        assert_eq!(cfg.popup.opacity, 0.68);
        assert_eq!(cfg.language.target, "de");
        assert_eq!(cfg.hotkeys.translate, "Ctrl+Alt+T");
        assert_eq!(cfg.groq.models.len(), 2);
        assert_eq!(cfg.engine.provider, "groq");
    }

    #[test]
    fn broken_file_keeps_last_good() {
        let (_d, path) = tmp();
        fs::write(&path, "[popup]\ncorner = \"top-left\"").unwrap();
        let mut store = ConfigStore::load(&path);
        assert_eq!(store.current().popup.corner, Corner::TopLeft);

        fs::write(&path, "[popup\ncorner =").unwrap();
        assert!(matches!(store.reload(), Err(ConfigError::Parse(_))));
        assert_eq!(store.current().popup.corner, Corner::TopLeft);
        assert!(store.last_error().is_some());

        fs::write(&path, "[popup]\nopacity = 5.0").unwrap();
        assert!(matches!(store.reload(), Err(ConfigError::Invalid(_))));
        assert_eq!(store.current().popup.corner, Corner::TopLeft);

        fs::write(&path, "[popup]\ncorner = \"bottom-left\"").unwrap();
        assert!(store.reload().is_ok());
        assert!(store.last_error().is_none());
        assert_eq!(store.current().popup.corner, Corner::BottomLeft);
    }

    #[test]
    fn invalid_hotkeys_rejected() {
        for bad in ["T", "Ctrl+Alt", "Ctrl+Nope", ""] {
            let text = format!("[hotkeys]\ntranslate = \"{bad}\"");
            assert!(matches!(Config::parse(&text), Err(ConfigError::Invalid(_))), "{bad}");
        }
        let dup = "[hotkeys]\ntranslate = \"Ctrl+Alt+S\"";
        assert!(matches!(Config::parse(dup), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn hot_reload_reports_changes_and_errors() {
        let (_d, path) = tmp();
        fs::write(&path, "[popup]\ncorner = \"top-left\"").unwrap();
        let store = Arc::new(Mutex::new(ConfigStore::load(&path)));
        let (tx, rx) = mpsc::channel();
        let _w = watch(store.clone(), tx, Duration::from_millis(100)).unwrap();

        let wait = |want_ok: bool| loop {
            let ev = rx.recv_timeout(Duration::from_secs(5)).expect("no config event");
            match (ev, want_ok) {
                (ConfigEvent::Changed(c), true) if c.popup.corner == Corner::BottomLeft => return,
                (ConfigEvent::Invalid(_), false) => return,
                _ => {}
            }
        };
        fs::write(&path, "[popup]\ncorner = \"bottom-left\"").unwrap();
        wait(true);
        fs::write(&path, "garbage = = =").unwrap();
        wait(false);
        let s = store.lock().unwrap();
        assert_eq!(s.current().popup.corner, Corner::BottomLeft);
        assert!(s.last_error().is_some());
    }
}
