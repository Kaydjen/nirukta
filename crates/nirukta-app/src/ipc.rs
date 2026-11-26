//! Single-instance guard and command channel over a Windows named pipe.
//!
//! The first instance owns the pipe (`first_pipe_instance`, which fails for a
//! second owner, doubles as the single-instance lock). Protocol: one JSON line
//! in, one JSON line out.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};

use crate::app::Shared;

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_PIPE_BUSY: i32 = 231;

/// Pipe name of this user's instance. A config override or `NIRUKTA_INSTANCE`
/// adds a suffix so test instances never meet a real one.
pub fn pipe_name(config_override: Option<&Path>) -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let mut name = format!(r"\\.\pipe\nirukta-{user}");
    if let Ok(suffix) = std::env::var("NIRUKTA_INSTANCE") {
        name.push_str(&format!("-{suffix}"));
    }
    if let Some(path) = config_override {
        name.push_str(&format!("-{:016x}", fnv1a(path.to_string_lossy().to_lowercase().as_bytes())));
    }
    name
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

/// Creates the pipe. `Ok(None)` means another instance already owns it.
pub fn bind(name: &str) -> io::Result<Option<NamedPipeServer>> {
    match ServerOptions::new().first_pipe_instance(true).create(name) {
        Ok(server) => Ok(Some(server)),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Sends one request line to the running instance and returns its reply line.
pub async fn send(name: &str, request: &str) -> io::Result<String> {
    let mut client = loop {
        match ClientOptions::new().open(name) {
            Ok(c) => break c,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => tokio::time::sleep(Duration::from_millis(20)).await,
            Err(e) => return Err(e),
        }
    };
    client.write_all(request.as_bytes()).await?;
    client.write_all(b"\n").await?;
    let mut reply = String::new();
    BufReader::new(client).read_line(&mut reply).await?;
    Ok(reply.trim_end().to_string())
}

/// Accepts connections until the pipe fails. A spare instance is always
/// listening, so a client never finds the pipe momentarily missing.
pub async fn serve(mut server: NamedPipeServer, name: String, shared: Arc<Shared>) -> io::Result<()> {
    let mut spare = ServerOptions::new().create(&name)?;
    loop {
        server.connect().await?;
        let conn = std::mem::replace(&mut server, spare);
        spare = ServerOptions::new().create(&name)?;
        tokio::spawn(connection(conn, shared.clone()));
    }
}

async fn connection(pipe: NamedPipeServer, shared: Arc<Shared>) {
    let mut reader = BufReader::new(pipe);
    let mut line = String::new();
    if !matches!(reader.read_line(&mut line).await, Ok(n) if n > 0) {
        return;
    }
    let (reply, quit) = shared.handle(&line).await;
    let mut out = reply.to_string();
    out.push('\n');
    let pipe = reader.get_mut();
    if pipe.write_all(out.as_bytes()).await.is_ok() {
        let _ = pipe.flush().await;
    }
    if quit {
        shared.request_quit();
    }
}
