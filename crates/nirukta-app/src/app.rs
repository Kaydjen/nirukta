//! Shared application state and the command handler behind the pipe.

use std::sync::{Arc, Mutex};

use nirukta_core::{ConfigStore, Event, Mode, Phase, Section};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

/// What the commands of the running instance have done so far.
#[derive(Default)]
struct Run {
    phase: Phase,
    last_command: Option<Mode>,
    last_text: Option<String>,
    sections: Vec<Section>,
}

pub struct Shared {
    store: Arc<Mutex<ConfigStore>>,
    run: Mutex<Run>,
    quit: Notify,
}

#[derive(Deserialize)]
struct Command {
    cmd: String,
}

impl Shared {
    pub fn new(store: Arc<Mutex<ConfigStore>>) -> Arc<Shared> {
        Arc::new(Shared { store, run: Mutex::default(), quit: Notify::new() })
    }

    pub fn request_quit(&self) {
        self.quit.notify_one();
    }

    pub async fn quit_requested(&self) {
        self.quit.notified().await;
    }

    /// Handles one request line; the flag tells the caller to shut down after replying.
    pub fn handle(&self, line: &str) -> (Value, bool) {
        let Ok(Command { cmd }) = serde_json::from_str(line) else {
            return (json!({"ok": false, "error": "expected {\"cmd\": \"...\"}"}), false);
        };
        match cmd.as_str() {
            "state" => (self.state(), false),
            "quit" => (json!({"ok": true}), true),
            "translate" | "region" | "proofread" => {
                let mode = match cmd.as_str() {
                    "translate" => Mode::Translate,
                    "region" => Mode::Region,
                    _ => Mode::Proofread,
                };
                // Reading the selection and the engine arrive in later steps.
                let mut run = self.run.lock().unwrap();
                run.phase = run.phase.on(Event::Command(mode));
                run.last_command = Some(mode);
                tracing::info!(?mode, "command received");
                (json!({"ok": true, "phase": run.phase}), false)
            }
            other => (json!({"ok": false, "error": format!("unknown command `{other}`")}), false),
        }
    }

    fn state(&self) -> Value {
        let store = self.store.lock().unwrap();
        let cfg = store.current();
        let run = self.run.lock().unwrap();
        json!({
            "ok": true,
            "mode": run.last_command,
            "last_command": run.last_command,
            "phase": run.phase,
            "last_text": run.last_text,
            "sections": run.sections,
            "window_rect": null,
            "config_path": store.path(),
            "config_error": store.last_error(),
            "popup_corner": cfg.popup.corner,
            "target_lang": cfg.language.target,
            "hotkeys": {
                "status": "not_registered",
                "translate": cfg.hotkeys.translate,
                "region": cfg.hotkeys.region,
                "proofread": cfg.hotkeys.proofread,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_move_the_state_machine() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::new(Arc::new(Mutex::new(ConfigStore::load(dir.path().join("c.toml")))));
        let (reply, quit) = shared.handle(r#"{"cmd":"proofread"}"#);
        assert!(!quit);
        assert_eq!(reply["phase"], "reading");
        let (state, _) = shared.handle(r#"{"cmd":"state"}"#);
        assert_eq!(state["last_command"], "proofread");
        assert_eq!(state["popup_corner"], "bottom-right");
        assert!(shared.handle("nonsense").0["ok"] == false);
        assert!(shared.handle(r#"{"cmd":"quit"}"#).1);
    }
}
