//! `nirukta-mock [--port N] [--script FILE]`: runs the fake Gemini and OpenAI-compatible endpoint.
//! Also reads `NIRUKTA_MOCK_PORT` and `NIRUKTA_MOCK_SCRIPT`. The first stdout
//! line is the bound address (`127.0.0.1:PORT`).

use std::io::Write;

use nirukta_mock::{MockServer, Script};

#[tokio::main]
async fn main() {
    let mut port: u16 = std::env::var("NIRUKTA_MOCK_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(0);
    let mut script_path = std::env::var("NIRUKTA_MOCK_SCRIPT").ok();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--port", Some(v)) => port = v.parse().unwrap_or_else(|_| fail("bad --port")),
            ("--script", Some(v)) => script_path = Some(v),
            _ => fail("usage: nirukta-mock [--port N] [--script FILE]"),
        }
    }
    let server = MockServer::start(port).await.unwrap_or_else(|e| fail(&format!("cannot bind: {e}")));
    if let Some(path) = script_path {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| fail(&format!("cannot read {path}: {e}")));
        let script: Script = serde_json::from_str(&text).unwrap_or_else(|e| fail(&format!("bad script {path}: {e}")));
        server.set_script(script);
    }
    println!("{}", server.addr);
    let _ = std::io::stdout().flush();
    std::future::pending::<()>().await;
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2)
}
