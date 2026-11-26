//! nirukta: tray translator. `nirukta` runs the app; `nirukta <command>` sends a
//! command to the running instance.

mod app;
mod ipc;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{io, thread};

use anyhow::Context;
use nirukta_core::{ConfigEvent, ConfigStore, watch};
use serde_json::json;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;

use crate::app::Shared;

const USAGE: &str = "usage: nirukta [--config <path>] [translate|region|proofread|state|quit]";
const COMMANDS: [&str; 5] = ["translate", "region", "proofread", "state", "quit"];

struct Cli {
    config: Option<PathBuf>,
    command: Option<String>,
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli { config: None, command: None };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            cli.config = Some(args.next().ok_or("--config needs a path")?.into());
        } else if COMMANDS.contains(&arg.as_str()) && cli.command.is_none() {
            cli.command = Some(arg);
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
        return match ipc::send(&pipe, &json!({ "cmd": command }).to_string()).await {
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

    let config_path = match cli.config {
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

    // Hot reload: the watcher updates `store`, this thread only logs the outcome.
    let (tx, rx) = mpsc::channel();
    let _watcher = watch(store.clone(), tx, Duration::from_millis(200)).context("cannot watch the config")?;
    thread::Builder::new().name("config-log".into()).spawn(move || {
        for event in rx {
            match event {
                ConfigEvent::Changed(cfg) => tracing::info!(corner = ?cfg.popup.corner, "config reloaded"),
                ConfigEvent::Invalid(e) => tracing::warn!("config rejected, keeping the last good one: {e}"),
            }
        }
    })?;

    // Thread reserved for the Win32 message loop (hotkeys, tray, popup).
    let (ui_stop, ui_wait) = mpsc::channel::<()>();
    let ui = thread::Builder::new().name("ui".into()).spawn(move || {
        let _ = ui_wait.recv();
    })?;

    let shared = Shared::new(store);
    let serving = tokio::spawn(ipc::serve(server, pipe, shared.clone()));
    tokio::select! {
        () = shared.quit_requested() => tracing::info!("quit requested"),
        _ = tokio::signal::ctrl_c() => tracing::info!("interrupted"),
        res = serving => tracing::error!("command pipe stopped: {res:?}"),
    }
    drop(ui_stop);
    let _ = ui.join();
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
