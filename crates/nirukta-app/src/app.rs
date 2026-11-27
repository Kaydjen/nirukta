//! Shared application state: the run of one translate/proofread command, the
//! engine, and the command handler behind the pipe.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nirukta_core::config::EngineConfig;
use nirukta_core::platform::{CancelToken, Rect, ScreenSnapshot, TranslationEngine};
use nirukta_core::{AnswerEvent, Config, ConfigStore, ErrorKind, Event, Input, Mode, Phase, Request, Section};
use nirukta_engine_gemini::{GeminiEngine, default_usage_path};
use nirukta_platform_win::{
    Clipboard, HotkeyStatus, Ui, WinRegionCapturer, WinSelectionReader, WinSnapshot, foreground_window, paste_back,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::Notify;

/// Windows-side pieces; absent in unit tests that only exercise the state.
pub struct Services {
    pub ui: Arc<Ui>,
    pub clipboard: Clipboard,
}

/// What the commands of the running instance have done so far.
#[derive(Default)]
struct Run {
    phase: Phase,
    last_command: Option<Mode>,
    last_text: Option<String>,
    sections: Vec<Section>,
    last_error: Option<ErrorKind>,
    error_detail: Option<String>,
    /// Foreground window when the hotkey fired (raw handle value).
    foreground_at_hotkey: isize,
    selection_ms: Option<u64>,
    /// Hotkey to the complete answer.
    shown_ms: Option<u64>,
    /// Hotkey to the first streamed text.
    first_delta_ms: Option<u64>,
    /// Picked region in physical screen pixels.
    region_rect: Option<Rect>,
    png_size: Option<(u32, u32)>,
    png_bytes: Option<usize>,
    /// Hotkey to the overlay painted on screen.
    overlay_ms: Option<u64>,
    /// Duration of the screen grab itself.
    capture_ms: Option<u64>,
}

/// Regions smaller than this (either side) cannot hold readable text.
const MIN_REGION_PX: u32 = 8;

#[derive(Default)]
struct EngineSlot {
    cfg: Option<EngineConfig>,
    engine: Option<Arc<GeminiEngine>>,
    error: Option<String>,
}

pub struct Shared {
    store: Arc<Mutex<ConfigStore>>,
    run: Mutex<Run>,
    quit: Notify,
    services: Option<Services>,
    runtime: Option<Handle>,
    engine: Mutex<EngineSlot>,
    usage_path: Option<PathBuf>,
    hotkeys: Mutex<Vec<HotkeyStatus>>,
    generation: AtomicU64,
    /// Number of configs applied so far (the state reports it, tests wait on it).
    applied: AtomicU64,
    cancel: Mutex<CancelToken>,
}

#[derive(Deserialize)]
struct Command {
    cmd: String,
    /// `shot` only: where to save the PNG of the popup.
    path: Option<String>,
    /// `region` only: `[x, y, w, h]` in physical screen pixels, skips the overlay.
    rect: Option<[i64; 4]>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn kind_name(kind: ErrorKind) -> Value {
    serde_json::to_value(kind).unwrap_or(Value::Null)
}

impl Shared {
    /// `usage_path`: where the engine keeps its counters (`None` = the default location).
    pub fn new(store: Arc<Mutex<ConfigStore>>, services: Option<Services>, usage_path: Option<PathBuf>) -> Arc<Shared> {
        Arc::new(Shared {
            store,
            run: Mutex::default(),
            quit: Notify::new(),
            services,
            runtime: Handle::try_current().ok(),
            engine: Mutex::default(),
            usage_path,
            hotkeys: Mutex::default(),
            generation: AtomicU64::new(0),
            applied: AtomicU64::new(0),
            cancel: Mutex::default(),
        })
    }

    pub fn request_quit(&self) {
        self.quit.notify_one();
    }

    pub async fn quit_requested(&self) {
        self.quit.notified().await;
    }

    pub fn shutdown(&self) {
        lock(&self.cancel).cancel();
        if let Some(s) = &self.services {
            s.ui.shutdown();
        }
    }

    pub fn config_path(&self) -> PathBuf {
        lock(&self.store).path().to_path_buf()
    }

    /// Re-reads the config file now (tray "Reload") and applies it.
    pub fn reload_config(&self) {
        let result = lock(&self.store).reload().cloned();
        match result {
            Ok(cfg) => self.apply_config(&cfg),
            Err(e) => tracing::warn!("config rejected, keeping the last good one: {e}"),
        }
    }

    /// Applies a (re)loaded config: popup look, hotkeys, engine.
    pub fn apply_config(&self, cfg: &Config) {
        self.apply_services(cfg);
        self.applied.fetch_add(1, Ordering::AcqRel);
    }

    fn apply_services(&self, cfg: &Config) {
        let Some(services) = &self.services else { return };
        services.ui.set_popup_config(&cfg.popup);
        services.ui.set_language(&cfg.language.target);
        match cfg.hotkeys() {
            Ok(keys) => {
                let statuses = services.ui.register_hotkeys(&keys);
                for s in &statuses {
                    match &s.error {
                        None => tracing::info!(mode = ?s.mode, hotkey = %s.hotkey, "hotkey registered"),
                        Some(e) => tracing::warn!(
                            mode = ?s.mode, hotkey = %s.hotkey, kept = ?s.active, "hotkey not registered, keeping the previous one: {e}"
                        ),
                    }
                }
                *lock(&self.hotkeys) = statuses;
            }
            Err(e) => tracing::warn!("hotkeys not registered: {e}"),
        }
        if let Err(e) = self.ensure_engine(&cfg.engine) {
            tracing::warn!("engine unavailable: {e}");
        }
    }

    /// The engine for `cfg`, rebuilt when the engine settings changed.
    fn ensure_engine(&self, cfg: &EngineConfig) -> Result<Arc<GeminiEngine>, String> {
        let mut slot = lock(&self.engine);
        if slot.cfg.as_ref() == Some(cfg) {
            return slot.engine.clone().ok_or_else(|| slot.error.clone().unwrap_or_default());
        }
        let usage = self.usage_path.clone().or_else(default_usage_path);
        slot.cfg = Some(cfg.clone());
        match GeminiEngine::new(cfg, usage) {
            Ok(engine) => {
                tracing::info!(keys = engine.key_count(), endpoint = %cfg.endpoint, "engine ready");
                let engine = Arc::new(engine);
                slot.engine = Some(engine.clone());
                slot.error = None;
                Ok(engine)
            }
            Err(e) => {
                slot.engine = None;
                slot.error = Some(e.to_string());
                Err(e.to_string())
            }
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Acquire) == generation
    }

    /// Starts a run (hotkey or pipe command); returns the phase right after the start.
    pub fn start(self: &Arc<Self>, mode: Mode, foreground: isize) -> Phase {
        self.start_with(mode, foreground, None)
    }

    /// [`Shared::start`]; `region` (screen pixels) replaces the overlay in region mode.
    pub fn start_with(self: &Arc<Self>, mode: Mode, foreground: isize, region: Option<Rect>) -> Phase {
        let started = Instant::now();
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let token = CancelToken::default();
        {
            let mut current = lock(&self.cancel);
            current.cancel();
            *current = token.clone();
        }
        if let Some(s) = &self.services {
            s.ui.hide();
        }
        let phase = {
            let mut run = lock(&self.run);
            *run = Run {
                phase: run.phase.on(Event::Command(mode)),
                last_command: Some(mode),
                foreground_at_hotkey: foreground,
                ..Run::default()
            };
            run.phase
        };
        tracing::info!(?mode, foreground, "command received");
        if self.services.is_some()
            && let Some(rt) = &self.runtime
        {
            if mode == Mode::Region {
                rt.spawn(self.clone().work_region(generation, token, started, region));
            } else {
                rt.spawn(self.clone().work(mode, generation, token, started));
            }
        }
        phase
    }

    /// Runs the last command again (the error card's Try again button).
    pub fn retry(self: &Arc<Self>) {
        let (mode, foreground) = {
            let run = lock(&self.run);
            (run.last_command, run.foreground_at_hotkey)
        };
        if let Some(mode) = mode {
            self.start(mode, foreground);
        }
    }

    /// Esc on the popup, or a `hide` command.
    pub fn dismiss(&self) {
        lock(&self.cancel).cancel();
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(s) = &self.services {
            s.ui.hide();
        }
        let mut run = lock(&self.run);
        run.phase = run.phase.on(Event::Dismiss);
    }

    fn fail(&self, generation: u64, kind: ErrorKind, detail: Option<String>) {
        if !self.is_current(generation) {
            return;
        }
        if let Some(d) = &detail {
            tracing::warn!(?kind, "run failed: {d}");
        }
        {
            let mut run = lock(&self.run);
            run.phase = Phase::Error;
            run.last_error = Some(kind);
            run.error_detail = detail;
        }
        if let Some(s) = &self.services {
            let mode = lock(&self.run).last_command.unwrap_or(Mode::Translate);
            s.ui.show(mode);
            s.ui.apply(&AnswerEvent::Error(kind));
        }
    }

    async fn work(self: Arc<Self>, mode: Mode, generation: u64, token: CancelToken, started: Instant) {
        let Some(services) = &self.services else { return };
        let reader = WinSelectionReader::new(services.clipboard.clone());
        let read_started = Instant::now();
        let read = tokio::task::spawn_blocking(move || reader.read()).await;
        let selection_ms = read_started.elapsed().as_millis() as u64;
        let text = match read {
            Ok(Ok(Some(text))) => text,
            Ok(Ok(None)) => return self.fail(generation, ErrorKind::NoSelection, None),
            Ok(Err(e)) => return self.fail(generation, ErrorKind::Other, Some(format!("selection: {e}"))),
            Err(e) => return self.fail(generation, ErrorKind::Other, Some(format!("selection task: {e}"))),
        };
        if !self.is_current(generation) {
            return;
        }
        let (target_lang, engine_cfg) = {
            let store = lock(&self.store);
            (store.current().language.target.clone(), store.current().engine.clone())
        };
        {
            let mut run = lock(&self.run);
            run.last_text = Some(text.clone());
            run.selection_ms = Some(selection_ms);
            run.phase = run.phase.on(Event::InputReady);
        }
        tracing::info!(selection_ms, chars = text.chars().count(), "selection read");
        let engine = match self.ensure_engine(&engine_cfg) {
            Ok(e) => e,
            Err(e) => return self.fail(generation, ErrorKind::Other, Some(format!("engine: {e}"))),
        };
        if let Some(s) = &self.services {
            s.ui.set_source(&text);
        }
        let request = Request { mode, input: Input::Text(text), target_lang, thread: vec![] };
        self.stream_answer(engine, request, generation, token, started).await;
    }

    /// Grabs the screen, lets the user pick a region (or takes `preset`), sends the PNG.
    async fn work_region(self: Arc<Self>, generation: u64, token: CancelToken, started: Instant, preset: Option<Rect>) {
        let me = self.clone();
        let cancel = token.clone();
        let picked = tokio::task::spawn_blocking(move || -> Result<Option<(Rect, Vec<u8>)>, String> {
            let grab = Instant::now();
            let mut capturer = WinRegionCapturer::new();
            let snapshot = match preset {
                Some(r) => WinSnapshot::capture_monitor_at(r.x, r.y),
                None => WinSnapshot::capture_cursor_monitor(),
            }
            .map_err(|e| format!("capture: {e}"))?;
            lock(&me.run).capture_ms = Some(grab.elapsed().as_millis() as u64);
            let origin = snapshot.screen_rect();
            let local = match preset {
                Some(r) => Some(Rect { x: r.x - origin.x, y: r.y - origin.y, w: r.w, h: r.h }),
                None => {
                    let shown = me.clone();
                    let mut on_shown = move || {
                        let ms = started.elapsed().as_millis() as u64;
                        if shown.is_current(generation) {
                            lock(&shown.run).overlay_ms = Some(ms);
                        }
                    };
                    capturer.pick_region_with(&snapshot, &cancel, &mut on_shown).map_err(|e| format!("overlay: {e}"))?
                }
            };
            let Some(local) = local else { return Ok(None) };
            let screen = Rect { x: local.x + origin.x, y: local.y + origin.y, w: local.w, h: local.h };
            if local.w < MIN_REGION_PX || local.h < MIN_REGION_PX {
                return Ok(Some((screen, vec![])));
            }
            let png = snapshot.crop_png(local).map_err(|e| format!("png: {e}"))?;
            Ok(Some((screen, png)))
        })
        .await;
        if !self.is_current(generation) {
            return;
        }
        let (screen, png) = match picked {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => {
                // Cancelled by the user: back to idle without a popup.
                let mut run = lock(&self.run);
                run.phase = run.phase.on(Event::Dismiss);
                return;
            }
            Ok(Err(e)) => return self.fail(generation, ErrorKind::Other, Some(e)),
            Err(e) => return self.fail(generation, ErrorKind::Other, Some(format!("region task: {e}"))),
        };
        lock(&self.run).region_rect = Some(screen);
        if png.is_empty() {
            let detail = format!("region {}x{} is too small", screen.w, screen.h);
            return self.fail(generation, ErrorKind::UnreadableRegion, Some(detail));
        }
        let (target_lang, engine_cfg) = {
            let store = lock(&self.store);
            (store.current().language.target.clone(), store.current().engine.clone())
        };
        {
            let mut run = lock(&self.run);
            run.png_size = Some((screen.w, screen.h));
            run.png_bytes = Some(png.len());
            run.phase = run.phase.on(Event::InputReady);
        }
        tracing::info!(?screen, png_bytes = png.len(), "region captured");
        let engine = match self.ensure_engine(&engine_cfg) {
            Ok(e) => e,
            Err(e) => return self.fail(generation, ErrorKind::Other, Some(format!("engine: {e}"))),
        };
        let request = Request { mode: Mode::Region, input: Input::Png(png), target_lang, thread: vec![] };
        self.stream_answer(engine, request, generation, token, started).await;
    }

    /// Shows the popup and streams the engine's answer into it and the state.
    async fn stream_answer(
        self: &Arc<Self>,
        engine: Arc<GeminiEngine>,
        request: Request,
        generation: u64,
        token: CancelToken,
        started: Instant,
    ) {
        let Some(services) = &self.services else { return };
        services.ui.show(request.mode);
        let (tx, rx) = std::sync::mpsc::channel();
        let me = self.clone();
        let pump = tokio::task::spawn_blocking(move || me.pump(rx, generation, started));
        engine.stream(request, tx, token).await;
        let _ = pump.await;
    }

    /// Feeds streamed events into the state and the popup.
    fn pump(self: &Arc<Self>, rx: Receiver<AnswerEvent>, generation: u64, started: Instant) {
        let mut seen_text = false;
        for event in rx {
            if !self.is_current(generation) {
                continue;
            }
            if let Some(s) = &self.services {
                s.ui.apply(&event);
            }
            let mut run = lock(&self.run);
            match &event {
                AnswerEvent::SectionStart { name } => {
                    run.sections.push(Section { name: name.clone(), markdown: String::new() });
                }
                AnswerEvent::Delta(d) => {
                    if run.sections.is_empty() {
                        run.sections.push(Section { name: "body".into(), markdown: String::new() });
                    }
                    if let Some(s) = run.sections.last_mut() {
                        s.markdown.push_str(d);
                    }
                }
                AnswerEvent::SectionEnd => {}
                AnswerEvent::Done => {
                    run.phase = run.phase.on(Event::Done);
                    run.shown_ms = Some(started.elapsed().as_millis() as u64);
                    tracing::info!(shown_ms = run.shown_ms, "answer complete");
                }
                AnswerEvent::Error(kind) => {
                    run.phase = run.phase.on(Event::Failed(*kind));
                    run.last_error = Some(*kind);
                }
            }
            if !seen_text && matches!(event, AnswerEvent::SectionStart { .. } | AnswerEvent::Delta(_)) {
                seen_text = true;
                run.phase = run.phase.on(Event::FirstDelta);
                run.first_delta_ms = Some(started.elapsed().as_millis() as u64);
            }
            drop(run);
            if matches!(event, AnswerEvent::Done) {
                self.schedule_auto_hide(generation);
            }
        }
    }

    fn schedule_auto_hide(self: &Arc<Self>, generation: u64) {
        let secs = lock(&self.store).current().popup.auto_hide_s;
        let (Some(rt), true) = (&self.runtime, secs > 0) else { return };
        let me = self.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(u64::from(secs))).await;
            if me.is_current(generation) {
                me.dismiss();
            }
        });
    }

    /// Pastes the corrected text of the finished proofread into the remembered window.
    pub async fn replace(self: &Arc<Self>) -> Value {
        let Some(services) = &self.services else {
            return json!({"ok": false, "error": "no desktop services"});
        };
        let (text, target) = {
            let run = lock(&self.run);
            let corrected = run
                .sections
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case("corrected"))
                .map(|s| s.markdown.trim().to_string())
                .filter(|t| !t.is_empty());
            match (run.last_command, run.phase, corrected) {
                (Some(Mode::Proofread), Phase::Shown, Some(t)) => (t, run.foreground_at_hotkey),
                _ => return json!({"ok": false, "error": "nothing to replace: no finished proofread"}),
            }
        };
        let clipboard = services.clipboard.clone();
        let started = Instant::now();
        let result = tokio::task::spawn_blocking(move || paste_back(&clipboard, target, &text)).await;
        match result {
            Ok(Ok(())) => {
                self.dismiss();
                json!({"ok": true, "ms": started.elapsed().as_millis() as u64})
            }
            Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    }

    /// Handles one request line; the flag tells the caller to shut down after replying.
    pub async fn handle(self: &Arc<Self>, line: &str) -> (Value, bool) {
        let Ok(Command { cmd, rect, path }) = serde_json::from_str(line) else {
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
                let region = match (mode, rect) {
                    (Mode::Region, Some([x, y, w, h])) => {
                        match (i32::try_from(x), i32::try_from(y), u32::try_from(w), u32::try_from(h)) {
                            (Ok(x), Ok(y), Ok(w), Ok(h)) => Some(Rect { x, y, w, h }),
                            _ => return (json!({"ok": false, "error": "rect must be [x, y, w, h] with w and h >= 0"}), false),
                        }
                    }
                    _ => None,
                };
                let phase = self.start_with(mode, foreground_window(), region);
                (json!({"ok": true, "phase": phase}), false)
            }
            "replace" => (self.replace().await, false),
            "shot" => {
                let (Some(services), Some(path)) = (&self.services, path) else {
                    return (json!({"ok": false, "error": "shot needs a path and the desktop"}), false);
                };
                match services.ui.shot(std::path::Path::new(&path)) {
                    Ok(()) => (json!({"ok": true, "path": path}), false),
                    Err(e) => (json!({"ok": false, "error": e}), false),
                }
            }
            "hide" => {
                self.dismiss();
                (json!({"ok": true}), false)
            }
            other => (json!({"ok": false, "error": format!("unknown command `{other}`")}), false),
        }
    }

    fn hotkey_state(&self, cfg: &Config, esc_grabbed: bool) -> Value {
        let statuses = lock(&self.hotkeys);
        let failed = statuses.iter().filter(|s| s.error.is_some()).count();
        let status = match (statuses.len(), failed) {
            (0, _) => "not_registered",
            (_, 0) => "ok",
            (n, f) if f == n => "failed",
            _ => "partial",
        };
        let detail: serde_json::Map<String, Value> = statuses
            .iter()
            .map(|s| {
                let name = serde_json::to_value(s.mode).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                (name, json!(s.error.clone().unwrap_or_else(|| "ok".into())))
            })
            .collect();
        let active: serde_json::Map<String, Value> = statuses
            .iter()
            .map(|s| {
                let name = serde_json::to_value(s.mode).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                (name, json!(s.active))
            })
            .collect();
        json!({
            "status": status,
            "detail": detail,
            "active": active,
            "esc_grabbed": esc_grabbed,
            "translate": cfg.hotkeys.translate,
            "region": cfg.hotkeys.region,
            "proofread": cfg.hotkeys.proofread,
        })
    }

    fn state(&self) -> Value {
        let store = lock(&self.store);
        let cfg = store.current();
        let run = lock(&self.run);
        let info = self.services.as_ref().map(|s| s.ui.info());
        let rect = info.as_ref().and_then(|i| i.window);
        let r = |r: Option<Rect>| r.map(|r| json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h}));
        let popup = info.as_ref().map(|i| {
            json!({
                "shown": i.shown,
                "hwnd": i.hwnd,
                "scale": i.scale,
                "card_rect": r(i.card),
                "work_area": r(i.work),
                "content_height": i.content_h,
                "card_height": i.card_h,
                "scrolls": i.scrolls,
                "opacity": i.opacity,
                "visible_groups": i.groups,
                "group_progress": i.group_t,
                "glass": {
                    "capture_ms": i.capture_ms,
                    "blur_ms": i.blur_ms,
                    "frame_ms": i.frame_ms,
                    "show_ms": i.show_ms,
                    "frames": i.frames,
                },
            })
        });
        let (cpu_ms, private_mb) = nirukta_platform_win::process_stats();
        let engine = {
            let slot = lock(&self.engine);
            slot.engine.as_ref().map(|e| {
                let usage = e.usage();
                let models: serde_json::Map<String, Value> = usage
                    .models
                    .iter()
                    .map(|(m, u)| (m.clone(), json!({"requests": u.requests, "exhausted_keys": u.exhausted.len()})))
                    .collect();
                let chain = slot.cfg.as_ref().map(|c| c.models.clone());
                json!({"keys": e.key_count(), "day": usage.day, "models": models, "chain": chain})
            })
        };
        json!({
            "ok": true,
            "mode": run.last_command,
            "last_command": run.last_command,
            "phase": run.phase,
            "last_text": run.last_text,
            "sections": run.sections,
            "popup_visible": rect.is_some(),
            "window_rect": r(rect),
            "popup": popup,
            "process": {"cpu_ms": cpu_ms, "private_mb": private_mb},
            "foreground_at_hotkey": run.foreground_at_hotkey,
            "foreground_now": foreground_window(),
            "selection_ms": run.selection_ms,
            "first_delta_ms": run.first_delta_ms,
            "shown_ms": run.shown_ms,
            "region_rect": run.region_rect.map(|r| json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})),
            "png_width": run.png_size.map(|s| s.0),
            "png_height": run.png_size.map(|s| s.1),
            "png_bytes": run.png_bytes,
            "overlay_ms": run.overlay_ms,
            "capture_ms": run.capture_ms,
            "last_error": run.last_error.map(kind_name),
            "error_detail": run.error_detail,
            "engine": engine,
            "engine_error": lock(&self.engine).error.clone(),
            "config_path": store.path(),
            "config_error": store.last_error(),
            "popup_corner": cfg.popup.corner,
            "target_lang": cfg.language.target,
            "hotkeys": self.hotkey_state(cfg, info.as_ref().is_some_and(|i| i.esc_grabbed)),
            "config_generation": self.applied.load(Ordering::Acquire),
            "error_view": info.as_ref().and_then(|i| i.error.as_ref()).map(|e| json!({"title": e.title, "body": e.body, "button": e.button})),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> (tempfile::TempDir, Arc<Shared>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(ConfigStore::load(dir.path().join("c.toml"))));
        let shared = Shared::new(store, None, None);
        (dir, shared)
    }

    #[tokio::test]
    async fn commands_move_the_state_machine() {
        let (_dir, shared) = shared();
        let (reply, quit) = shared.handle(r#"{"cmd":"proofread"}"#).await;
        assert!(!quit);
        assert_eq!(reply["phase"], "reading");
        let (state, _) = shared.handle(r#"{"cmd":"state"}"#).await;
        assert_eq!(state["last_command"], "proofread");
        assert_eq!(state["popup_corner"], "bottom-right");
        assert_eq!(state["hotkeys"]["status"], "not_registered");
        assert_eq!(state["popup_visible"], false);
        assert!(shared.handle("nonsense").await.0["ok"] == false);
        assert!(shared.handle(r#"{"cmd":"quit"}"#).await.1);
    }

    #[tokio::test]
    async fn region_command_takes_an_optional_rect() {
        let (_dir, shared) = shared();
        let (reply, _) = shared.handle(r#"{"cmd":"region","rect":[10,20,300,100]}"#).await;
        assert_eq!(reply["phase"], "reading");
        let (reply, _) = shared.handle(r#"{"cmd":"region","rect":[10,20,-5,100]}"#).await;
        assert_eq!(reply["ok"], false);
        let (state, _) = shared.handle(r#"{"cmd":"state"}"#).await;
        assert_eq!(state["last_command"], "region");
        assert!(state["region_rect"].is_null());
    }

    #[tokio::test]
    async fn hide_and_replace_without_a_run() {
        let (_dir, shared) = shared();
        shared.handle(r#"{"cmd":"translate"}"#).await;
        let (reply, _) = shared.handle(r#"{"cmd":"hide"}"#).await;
        assert_eq!(reply["ok"], true);
        assert_eq!(shared.handle(r#"{"cmd":"state"}"#).await.0["phase"], "idle");
        let (reply, _) = shared.handle(r#"{"cmd":"replace"}"#).await;
        assert_eq!(reply["ok"], false);
    }
}
