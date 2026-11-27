//! A fake Gemini endpoint for tests: canned streamed answers per mode, scripted
//! failures, and a log of every request.
//!
//! Control endpoints: `GET /_requests` (JSON log), `POST /_reset` (clear the log
//! and the script), `GET`/`PUT /_script` (see [`Script`]).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// What the mock does for a matching request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Stream the canned answer.
    Ok,
    /// Reply with this HTTP status (503, 404, 401, ...).
    Status { code: u16 },
    /// 429 naming a per-day quota.
    RateDay,
    /// 429 with a retry hint of `retry_ms`.
    RateMinute { retry_ms: u64 },
    /// Stream the first `after_chars` characters, then end without a finish reason.
    Cut { after_chars: usize },
    /// Wait `ms` before the first token, then answer normally.
    Slow { ms: u64 },
    /// Abort the connection before any data.
    Drop,
}

/// A failure rule; the first rule that matches (and has uses left) wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub model: Option<String>,
    /// The raw API key the client sends.
    pub key: Option<String>,
    /// `lookup`, `translate`, `proofread` or `region`.
    pub mode: Option<String>,
    /// How many requests the rule applies to; unlimited when absent.
    pub times: Option<u32>,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Script {
    pub rules: Vec<Rule>,
    /// Answer text per mode; `{text}` is replaced with the user's text.
    pub answers: HashMap<String, String>,
    /// Characters per SSE chunk (small values split section tags).
    pub chunk_size: usize,
    pub chunk_delay_ms: u64,
    /// Start the first chunk with a thought part.
    pub thought: bool,
}

impl Default for Script {
    fn default() -> Self {
        Self { rules: vec![], answers: HashMap::new(), chunk_size: 6, chunk_delay_ms: 0, thought: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageInfo {
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
    /// Hex sha256 of the decoded image bytes.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestRecord {
    pub seq: u64,
    pub model: String,
    /// First 4 bytes of sha256 of the key, hex (same as the engine's `key_id`).
    pub key_hash: String,
    /// From the system instruction marker; `unknown` when absent.
    pub mode: String,
    /// The whole system instruction (shows the target language and the follow-up note).
    #[serde(default)]
    pub system: String,
    pub has_image: bool,
    pub image: Option<ImageInfo>,
    pub user_text: Option<String>,
    pub thinking_level: Option<String>,
    /// Number of `contents` entries (thread turns count two each).
    pub contents: usize,
    /// The action that was applied.
    pub action: Action,
}

#[derive(Default)]
struct Shared {
    script: Script,
    requests: Vec<RequestRecord>,
    seq: u64,
}

type Handle = Arc<Mutex<Shared>>;

fn lock(h: &Handle) -> MutexGuard<'_, Shared> {
    h.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct MockServer {
    pub addr: SocketAddr,
    shared: Handle,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    /// Binds `127.0.0.1:port` (0 = any free port) and serves on the current runtime.
    pub async fn start(port: u16) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let shared: Handle = Arc::default();
        let app = Router::new()
            .route("/v1beta/models/{*rest}", post(generate))
            .route("/_requests", get(requests))
            .route("/_reset", post(reset))
            .route("/_script", get(get_script).put(put_script).post(put_script))
            .with_state(shared.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { addr, shared, task })
    }

    /// Base URL for `engine.endpoint`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn set_script(&self, script: Script) {
        lock(&self.shared).script = script;
    }

    pub fn requests(&self) -> Vec<RequestRecord> {
        lock(&self.shared).requests.clone()
    }

    pub fn reset(&self) {
        *lock(&self.shared) = Shared::default();
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn requests(State(h): State<Handle>) -> axum::Json<Vec<RequestRecord>> {
    axum::Json(lock(&h).requests.clone())
}

async fn reset(State(h): State<Handle>) -> StatusCode {
    *lock(&h) = Shared::default();
    StatusCode::NO_CONTENT
}

async fn get_script(State(h): State<Handle>) -> axum::Json<Script> {
    axum::Json(lock(&h).script.clone())
}

async fn put_script(State(h): State<Handle>, axum::Json(script): axum::Json<Script>) -> StatusCode {
    lock(&h).script = script;
    StatusCode::NO_CONTENT
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn describe_image(b64: &str) -> Option<ImageInfo> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let (mut width, mut height) = (0, 0);
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    }
    Some(ImageInfo { bytes: bytes.len(), width, height, sha256: hex(&Sha256::digest(&bytes)) })
}

fn canned(mode: &str) -> &'static str {
    match mode {
        "lookup" => "[[headword]]\n**word** (noun) - слово\n[[senses]]\n1. слово\n2. речь\n[[examples]]\nA word.\n- Слово.\n[[notes]]\nMock note.\n",
        "proofread" => "[[corrected]]\n{text}\n[[changes]]\n- none\n",
        "region" => "[[source]]\nImage text\n[[translation]]\nТекст изображения\n",
        _ => "[[translation]]\nПеревод: {text}\n[[notes]]\nMock note.\n",
    }
}

fn error_body(code: u16, status: &str, details: Value) -> Response {
    let body = json!({"error": {"code": code, "message": "mock error", "status": status, "details": details}});
    let code = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

async fn generate(State(h): State<Handle>, Path(rest): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let model = rest.split(':').next().unwrap_or_default().to_string();
    let key = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let system = v["systemInstruction"]["parts"][0]["text"].as_str().unwrap_or_default();
    let mode = system
        .split("nirukta:mode=")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or("unknown")
        .to_string();
    let last_parts = v["contents"].as_array().and_then(|c| c.last()).map(|c| c["parts"].clone()).unwrap_or_default();
    let image = last_parts[0]["inline_data"]["data"].as_str().and_then(describe_image);
    let user_text = last_parts[0]["text"].as_str().map(String::from);

    let (script, action) = {
        let mut g = lock(&h);
        let hit = g.script.rules.iter().position(|r| {
            r.times != Some(0)
                && r.model.as_ref().is_none_or(|m| *m == model)
                && r.key.as_ref().is_none_or(|k| k == key)
                && r.mode.as_ref().is_none_or(|m| *m == mode)
        });
        let action = hit.map_or(Action::Ok, |i| {
            let rule = &mut g.script.rules[i];
            if let Some(t) = rule.times.as_mut() {
                *t -= 1;
            }
            rule.action.clone()
        });
        g.seq += 1;
        let record = RequestRecord {
            seq: g.seq,
            model,
            key_hash: hex(&Sha256::digest(key.as_bytes())[..4]),
            mode: mode.clone(),
            system: system.to_string(),
            has_image: image.is_some(),
            image,
            user_text: user_text.clone(),
            thinking_level: v["generationConfig"]["thinkingConfig"]["thinkingLevel"].as_str().map(String::from),
            contents: v["contents"].as_array().map_or(0, Vec::len),
            action: action.clone(),
        };
        g.requests.push(record);
        (g.script.clone(), action)
    };

    match action {
        Action::Status { code } => error_body(code, "MOCK", json!([])),
        Action::RateDay => error_body(
            429,
            "RESOURCE_EXHAUSTED",
            json!([{"@type": "type.googleapis.com/google.rpc.QuotaFailure",
                    "violations": [{"quotaId": "GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]),
        ),
        Action::RateMinute { retry_ms } => error_body(
            429,
            "RESOURCE_EXHAUSTED",
            json!([{"@type": "type.googleapis.com/google.rpc.RetryInfo",
                    "retryDelay": format!("{}s", retry_ms as f64 / 1000.0)}]),
        ),
        Action::Drop => sse_response(vec![Step::Abort]),
        Action::Ok | Action::Slow { .. } | Action::Cut { .. } => {
            let template = script.answers.get(&mode).map_or_else(|| canned(&mode).to_string(), Clone::clone);
            let mut answer = template.replace("{text}", user_text.as_deref().unwrap_or("(image)"));
            let (finish, delay0) = match action {
                Action::Cut { after_chars } => {
                    answer = answer.chars().take(after_chars).collect();
                    (false, 0)
                }
                Action::Slow { ms } => (true, ms),
                _ => (true, 0),
            };
            sse_response(plan(&answer, &script, finish, delay0))
        }
    }
}

enum Step {
    Wait(Duration),
    Data(String),
    Abort,
}

fn plan(answer: &str, script: &Script, finish: bool, first_delay_ms: u64) -> Vec<Step> {
    let mut steps = vec![];
    if first_delay_ms > 0 {
        steps.push(Step::Wait(Duration::from_millis(first_delay_ms)));
    }
    let chars: Vec<char> = answer.chars().collect();
    let pieces: Vec<String> = chars.chunks(script.chunk_size.max(1)).map(|c| c.iter().collect()).collect();
    let last = pieces.len().saturating_sub(1);
    for (i, piece) in pieces.iter().enumerate() {
        let mut parts = vec![];
        if i == 0 && script.thought {
            parts.push(json!({"text": "thinking...", "thought": true}));
        }
        parts.push(json!({"text": piece}));
        let mut cand = json!({"content": {"role": "model", "parts": parts}});
        if finish && i == last {
            cand["finishReason"] = json!("STOP");
        }
        if i > 0 && script.chunk_delay_ms > 0 {
            steps.push(Step::Wait(Duration::from_millis(script.chunk_delay_ms)));
        }
        steps.push(Step::Data(format!("data: {}\r\n\r\n", json!({"candidates": [cand]}))));
    }
    steps
}

fn sse_response(steps: Vec<Step>) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        for step in steps {
            let ok = match step {
                Step::Wait(d) => {
                    tokio::time::sleep(d).await;
                    true
                }
                Step::Data(s) => tx.send(Ok(Bytes::from(s))).await.is_ok(),
                Step::Abort => {
                    let _ = tx.send(Err(std::io::Error::other("mock drop"))).await;
                    false
                }
            };
            if !ok {
                break;
            }
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap_or_default()
}
