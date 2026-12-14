//! nirukta: tray translator. `nirukta` runs the app; `nirukta <command>` sends a
//! command to the running instance.

// No console window for the tray app; commands borrow the terminal's console.
#![windows_subsystem = "windows"]

mod app;
mod ipc;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{io, thread};

use anyhow::Context;
use nirukta_core::platform::TrayAction;
use nirukta_core::{ConfigEvent, ConfigStore, ErrorKind, watch};
use nirukta_platform_win::{Clipboard, Ui, UiEvent};
use serde_json::json;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;

use crate::app::{Services, Shared};

const USAGE: &str = "usage: nirukta [--config <path>] [translate|region [x,y,w,h]|proofread|replace|hide|state|shot <path>|followup <text>|lang <code>|copy|pin on|off|settings open|close|shot <path>|quit]";
const COMMANDS: [&str; 13] =
    ["translate", "region", "proofread", "replace", "hide", "state", "shot", "followup", "lang", "copy", "pin", "settings", "quit"];

struct Cli {
    config: Option<PathBuf>,
    command: Option<String>,
    /// `shot`: the PNG path; `region`: `x,y,w,h` in screen pixels; `followup`: the question;
    /// `lang`: the code; `pin`: `on` or `off`.
    arg: Option<String>,
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli { config: None, command: None, arg: None };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            cli.config = Some(args.next().ok_or("--config needs a path")?.into());
        } else if COMMANDS.contains(&arg.as_str()) && cli.command.is_none() {
            cli.command = Some(arg);
        } else if cli.command.is_some() && cli.arg.is_none() {
            cli.arg = Some(arg);
        } else if matches!(cli.command.as_deref(), Some("followup" | "settings")) {
            // a question is several words
            if let Some(q) = cli.arg.as_mut() {
                q.push(' ');
                q.push_str(&arg);
            }
        } else {
            return Err(format!("unexpected argument `{arg}`"));
        }
    }
    Ok(cli)
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(e) => {
            nirukta_platform_win::attach_parent_console();
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run(cli));
    runtime.shutdown_timeout(Duration::from_secs(1));
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("nirukta: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let pipe = ipc::pipe_name(cli.config.as_deref());

    if let Some(command) = cli.command {
        nirukta_platform_win::attach_parent_console();
        let mut request = json!({ "cmd": command });
        match (command.as_str(), cli.arg) {
            ("shot", Some(path)) => request["path"] = json!(path),
            ("followup" | "lang" | "pin" | "settings", Some(text)) => request["text"] = json!(text),
            ("region", Some(rect)) => {
                let parts: Result<Vec<i64>, _> = rect.split(',').map(|v| v.trim().parse::<i64>()).collect();
                match parts {
                    Ok(p) if p.len() == 4 => request["rect"] = json!(p),
                    _ => {
                        eprintln!("region takes x,y,w,h
{USAGE}");
                        return Ok(ExitCode::from(2));
                    }
                }
            }
            (_, Some(extra)) => {
                eprintln!("unexpected argument `{extra}`
{USAGE}");
                return Ok(ExitCode::from(2));
            }
            _ => {}
        }
        return match ipc::send(&pipe, &request.to_string()).await {
            Ok(reply) => {
                println!("{reply}");
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                eprintln!("nirukta is not running ({e})");
                Ok(ExitCode::FAILURE)
            }
        };
    }

    let Some(server) = ipc::bind(&pipe).context("cannot create the command pipe")? else {
        eprintln!("nirukta is already running");
        return Ok(ExitCode::FAILURE);
    };

    let config_path = match cli.config.clone() {
        Some(p) => p,
        None => dirs::config_dir().context("no config directory")?.join("nirukta").join("config.toml"),
    };
    if let Err(e) = ConfigStore::write_default_if_missing(&config_path) {
        eprintln!("cannot write the default config: {e}");
    }
    let store = Arc::new(Mutex::new(ConfigStore::load(&config_path)));
    let _log_guard = init_logging(&store.lock().unwrap().current().log.level);
    if let Some(err) = store.lock().unwrap().last_error() {
        tracing::error!("config {}: {err}; using defaults", config_path.display());
    }
    tracing::info!("nirukta started, config {}", config_path.display());

    // An explicit config (tests, portable setups) keeps its engine counters beside it.
    let usage_path = cli.config.as_ref().and_then(|p| p.parent().map(|d| d.join("usage.json")));

    // The UI thread owns hotkeys, the tray icon and the popup; its events come back on a channel.
    // `NIRUKTA_NO_DESKTOP=1` runs the command channel and state only (tests that must not touch the desktop).
    let (ui_tx, ui_rx) = mpsc::channel::<UiEvent>();
    let services = if std::env::var_os("NIRUKTA_NO_DESKTOP").is_some() {
        None
    } else {
        nirukta_platform_win::init_dpi();
        let clipboard = Clipboard::new().context("cannot create the clipboard owner")?;
        let ui = Arc::new(Ui::spawn(ui_tx).context("cannot start the UI thread")?);
        Some(Services { ui, clipboard })
    };
    let shared = Shared::new(store.clone(), services, usage_path);
    shared.apply_config(&store.lock().unwrap().current().clone());

    let runtime = tokio::runtime::Handle::current();
    {
        let shared = shared.clone();
        thread::Builder::new().name("ui-events".into()).spawn(move || {
            for event in ui_rx {
                match event {
                    UiEvent::Hotkey { mode, foreground } => {
                        shared.start(mode, foreground);
                    }
                    UiEvent::Replace => {
                        let shared = shared.clone();
                        runtime.spawn(async move {
                            let reply = shared.replace().await;
                            tracing::info!(%reply, "replace");
                        });
                    }
                    UiEvent::Dismissed => shared.dismiss(),
                    UiEvent::ErrorAction(ErrorKind::QuotaAllKeys) => nirukta_platform_win::open_path(&shared.config_path()),
                    UiEvent::ErrorAction(_) => shared.retry(),
                    UiEvent::Copy => {
                        let reply = shared.copy_answer();
                        tracing::info!(%reply, "popup: copy");
                    }
                    UiEvent::Pin(on) => {
                        shared.set_pinned(on);
                    }
                    UiEvent::Language(code) => {
                        let reply = shared.set_language(&code);
                        tracing::info!(%reply, code, "popup: language picked");
                    }
                    UiEvent::Followup(text) => {
                        let reply = shared.followup(&text);
                        tracing::info!(%reply, "popup: follow-up");
                    }
                    UiEvent::Tray(TrayAction::Quit) => shared.request_quit(),
                    UiEvent::Tray(TrayAction::Reload) => shared.reload_config(),
                    UiEvent::SettingsEdits(edits) => shared.write_edits(&edits),
                    UiEvent::Tray(TrayAction::Settings) => {
                        let _ = shared.open_settings();
                    }
                    UiEvent::Tray(TrayAction::OpenConfig) => nirukta_platform_win::open_path(&shared.config_path()),
                    UiEvent::Tray(TrayAction::Command(mode)) => {
                        shared.start(mode, nirukta_platform_win::foreground_window());
                    }
                }
            }
        })?;
    }

    // Hot reload: the watcher updates `store`; this thread applies and logs the outcome.
    let (tx, rx) = mpsc::channel();
    let _watcher = watch(store.clone(), tx, Duration::from_millis(200)).context("cannot watch the config")?;
    {
        let shared = shared.clone();
        thread::Builder::new().name("config-apply".into()).spawn(move || {
            for event in rx {
                match event {
                    ConfigEvent::Changed(cfg) => {
                        tracing::info!(corner = ?cfg.popup.corner, "config reloaded");
                        shared.apply_config(&cfg);
                    }
                    ConfigEvent::Invalid(e) => tracing::warn!("config rejected, keeping the last good one: {e}"),
                }
            }
        })?;
    }

    let serving = tokio::spawn(ipc::serve(server, pipe, shared.clone()));
    tokio::select! {
        () = shared.quit_requested() => tracing::info!("quit requested"),
        _ = tokio::signal::ctrl_c() => tracing::info!("interrupted"),
        res = serving => tracing::error!("command pipe stopped: {res:?}"),
    }
    shared.shutdown();
    Ok(ExitCode::SUCCESS)
}

/// Logs to stderr and to a daily file in `%LOCALAPPDATA%\nirukta\logs`
/// (`NIRUKTA_LOG_DIR` overrides the directory).
fn init_logging(level: &str) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let dir = std::env::var_os("NIRUKTA_LOG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|d| d.join("nirukta").join("logs")));
    let level: LevelFilter = level.parse().unwrap_or(LevelFilter::INFO);
    let builder = tracing_subscriber::fmt().with_max_level(level);
    match dir {
        Some(dir) => {
            let (file, guard) = tracing_appender::non_blocking(tracing_appender::rolling::daily(dir, "nirukta.log"));
            builder.with_ansi(false).with_writer(io::stderr.and(file)).init();
            Some(guard)
        }
        None => {
            builder.init();
            None
        }
    }
}
