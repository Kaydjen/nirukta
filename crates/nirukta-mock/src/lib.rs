//! A fake Gemini / OpenAI-compatible (Groq) endpoint for tests: canned streamed answers per mode, scripted
//! failures, and a log of every request.
//!
//! The Gemini route is `POST /v1beta/models/{model}:streamGenerateContent`, the
//! OpenAI-compatible one `POST /openai/v1/chat/completions` (endpoint
//! `{url}/openai/v1`).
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
    /// `reasoning_effort` of an OpenAI-compatible request.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Number of `contents` entries (thread turns count two each); for the
    /// OpenAI route the number of messages without the system one.
    pub contents: usize,
    /// `gemini` or `openai`: the route that served the request.
    #[serde(default)]
    pub api: String,
    /// Roles of the conversation entries in order (`user`, `model` / `assistant`).
    #[serde(default)]
    pub roles: Vec<String>,
    /// The action that was applied.
    pub action: Action,
}

#[derive(Default)]
struct Shared {
    script: Script,
    requests: Vec<RequestRecord>,
    seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Api {
    Gemini,
    OpenAi,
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
            .route("/openai/v1/chat/completions", post(chat_completions))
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

/// An error in the OpenAI shape (`{"error": {message, type, code}}`) with extra headers.
fn openai_error(code: u16, message: &str, kind: &str, err_code: &str, extra: &[(&str, String)]) -> Response {
    let body = json!({"error": {"message": message, "type": kind, "code": err_code}});
    let mut resp = (
        StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response();
    for (k, v) in extra {
        if let (Ok(k), Ok(v)) = (header::HeaderName::from_bytes(k.as_bytes()), header::HeaderValue::from_str(v)) {
            resp.headers_mut().insert(k, v);
        }
    }
    resp
}

/// What a route found in a request, before the script is applied.
struct Parsed {
    api: Api,
    model: String,
    key: String,
    system: String,
    image: Option<ImageInfo>,
    user_text: Option<String>,
    thinking_level: Option<String>,
    reasoning_effort: Option<String>,
    roles: Vec<String>,
}

fn mode_of(system: &str) -> String {
    system.split("nirukta:mode=").nth(1).and_then(|s| s.split_whitespace().next()).unwrap_or("unknown").to_string()
}

async fn generate(State(h): State<Handle>, Path(rest): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let contents = v["contents"].as_array().cloned().unwrap_or_default();
    let last_parts = contents.last().map(|c| c["parts"].clone()).unwrap_or_default();
    let parsed = Parsed {
        api: Api::Gemini,
        model: rest.split(':').next().unwrap_or_default().to_string(),
        key: headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string(),
        system: v["systemInstruction"]["parts"][0]["text"].as_str().unwrap_or_default().to_string(),
        image: last_parts[0]["inline_data"]["data"].as_str().and_then(describe_image),
        user_text: last_parts[0]["text"].as_str().map(String::from),
        thinking_level: v["generationConfig"]["thinkingConfig"]["thinkingLevel"].as_str().map(String::from),
        reasoning_effort: None,
        roles: contents.iter().map(|c| c["role"].as_str().unwrap_or_default().to_string()).collect(),
    };
    respond(&h, parsed)
}

async fn chat_completions(State(h): State<Handle>, headers: HeaderMap, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let messages = v["messages"].as_array().cloned().unwrap_or_default();
    let system = messages.iter().find(|m| m["role"] == "system").and_then(|m| m["content"].as_str()).unwrap_or_default();
    let turns: Vec<&Value> = messages.iter().filter(|m| m["role"] != "system").collect();
    let content = turns.last().map(|m| m["content"].clone()).unwrap_or_default();
    let (mut image, mut user_text) = (None, content.as_str().map(String::from));
    for part in content.as_array().into_iter().flatten() {
        if let Some(url) = part["image_url"]["url"].as_str() {
            image = url.split_once("base64,").and_then(|(_, data)| describe_image(data));
        }
    }
    if content.is_array() {
        user_text = None;
    }
    let key = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.strip_prefix("Bearer ").unwrap_or(v))
        .unwrap_or_default()
        .to_string();
    let parsed = Parsed {
        api: Api::OpenAi,
        model: v["model"].as_str().unwrap_or_default().to_string(),
        key,
        system: system.to_string(),
        image,
        user_text,
        thinking_level: None,
        reasoning_effort: v["reasoning_effort"].as_str().map(String::from),
        roles: turns.iter().map(|m| m["role"].as_str().unwrap_or_default().to_string()).collect(),
    };
    respond(&h, parsed)
}

/// Applies the script to a parsed request, logs it and builds the reply.
fn respond(h: &Handle, p: Parsed) -> Response {
    let mode = mode_of(&p.system);
    let (script, action) = {
        let mut g = lock(h);
        let hit = g.script.rules.iter().position(|r| {
            r.times != Some(0)
                && r.model.as_ref().is_none_or(|m| *m == p.model)
                && r.key.as_ref().is_none_or(|k| *k == p.key)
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
            model: p.model.clone(),
            key_hash: hex(&Sha256::digest(p.key.as_bytes())[..4]),
            mode: mode.clone(),
            system: p.system.clone(),
            has_image: p.image.is_some(),
            image: p.image.clone(),
            user_text: p.user_text.clone(),
            thinking_level: p.thinking_level.clone(),
            reasoning_effort: p.reasoning_effort.clone(),
            contents: p.roles.len(),
            api: match p.api {
                Api::Gemini => "gemini",
                Api::OpenAi => "openai",
            }
            .to_string(),
            roles: p.roles.clone(),
            action: action.clone(),
        };
        g.requests.push(record);
        (g.script.clone(), action)
    };

    match action {
        Action::Status { code } => match p.api {
            Api::Gemini => error_body(code, "MOCK", json!([])),
            Api::OpenAi => match code {
                401 => openai_error(401, "Invalid API Key", "invalid_request_error", "invalid_api_key", &[]),
                404 => openai_error(
                    404,
                    &format!("The model `{}` does not exist or you do not have access to it.", p.model),
                    "invalid_request_error",
                    "model_not_found",
                    &[],
                ),
                _ => openai_error(code, "mock error", "mock_error", "mock_error", &[]),
            },
        },
        Action::RateDay => match p.api {
            Api::Gemini => error_body(
                429,
                "RESOURCE_EXHAUSTED",
                json!([{"@type": "type.googleapis.com/google.rpc.QuotaFailure",
                        "violations": [{"quotaId": "GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]),
            ),
            Api::OpenAi => openai_error(
                429,
                &format!(
                    "Rate limit reached for model `{}` in organization `org_test` service tier `on_demand` on requests per day (RPD): Limit 1000, Used 1000, Requested 1. Please try again in 14m23s.",
                    p.model
                ),
                "requests",
                "rate_limit_exceeded",
                &[
                    ("retry-after", "863".into()),
                    ("x-ratelimit-limit-requests", "1000".into()),
                    ("x-ratelimit-remaining-requests", "0".into()),
                ],
            ),
        },
        Action::RateMinute { retry_ms } => match p.api {
            Api::Gemini => error_body(
                429,
                "RESOURCE_EXHAUSTED",
                json!([{"@type": "type.googleapis.com/google.rpc.RetryInfo",
                        "retryDelay": format!("{}s", retry_ms as f64 / 1000.0)}]),
            ),
            Api::OpenAi => openai_error(
                429,
                &format!(
                    "Rate limit reached for model `{}` in organization `org_test` service tier `on_demand` on tokens per minute (TPM): Limit 8000, Used 7000, Requested 2000. Please try again in {}s.",
                    p.model,
                    retry_ms as f64 / 1000.0
                ),
                "tokens",
                "rate_limit_exceeded",
                &[
                    ("retry-after", retry_ms.div_ceil(1000).to_string()),
                    ("x-ratelimit-limit-requests", "1000".into()),
                    ("x-ratelimit-remaining-requests", "998".into()),
                    ("x-ratelimit-limit-tokens", "8000".into()),
                    ("x-ratelimit-remaining-tokens", "1000".into()),
                ],
            ),
        },
        Action::Drop => sse_response(vec![Step::Abort]),
        Action::Ok | Action::Slow { .. } | Action::Cut { .. } => {
            let template = script.answers.get(&mode).map_or_else(|| canned(&mode).to_string(), Clone::clone);
            let mut answer = template.replace("{text}", p.user_text.as_deref().unwrap_or("(image)"));
            let (finish, delay0) = match action {
                Action::Cut { after_chars } => {
                    answer = answer.chars().take(after_chars).collect();
                    (false, 0)
                }
                Action::Slow { ms } => (true, ms),
                _ => (true, 0),
            };
            sse_response(plan(p.api, &answer, &script, finish, delay0))
        }
    }
}

enum Step {
    Wait(Duration),
    Data(String),
    Abort,
}

fn plan(api: Api, answer: &str, script: &Script, finish: bool, first_delay_ms: u64) -> Vec<Step> {
    let mut steps = vec![];
    if first_delay_ms > 0 {
        steps.push(Step::Wait(Duration::from_millis(first_delay_ms)));
    }
    let chars: Vec<char> = answer.chars().collect();
    let pieces: Vec<String> = chars.chunks(script.chunk_size.max(1)).map(|c| c.iter().collect()).collect();
    let last = pieces.len().saturating_sub(1);
    let data = |v: Value| Step::Data(format!("data: {v}\r\n\r\n"));
    for (i, piece) in pieces.iter().enumerate() {
        if i > 0 && script.chunk_delay_ms > 0 {
            steps.push(Step::Wait(Duration::from_millis(script.chunk_delay_ms)));
        }
        match api {
            Api::Gemini => {
                let mut parts = vec![];
                if i == 0 && script.thought {
                    parts.push(json!({"text": "thinking...", "thought": true}));
                }
                parts.push(json!({"text": piece}));
                let mut cand = json!({"content": {"role": "model", "parts": parts}});
                if finish && i == last {
                    cand["finishReason"] = json!("STOP");
                }
                steps.push(data(json!({"candidates": [cand]})));
            }
            Api::OpenAi => {
                if i == 0 {
                    steps.push(data(chat_chunk(json!({"role": "assistant", "content": ""}), Value::Null)));
                    if script.thought {
                        steps.push(data(chat_chunk(json!({"reasoning": "thinking...", "channel": "analysis"}), Value::Null)));
                    }
                }
                steps.push(data(chat_chunk(json!({"content": piece}), Value::Null)));
            }
        }
    }
    if api == Api::OpenAi && finish && !pieces.is_empty() {
        steps.push(data(chat_chunk(json!({}), json!("stop"))));
        steps.push(Step::Data("data: [DONE]\r\n\r\n".to_string()));
    }
    steps
}

fn chat_chunk(delta: Value, finish_reason: Value) -> Value {
    json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion.chunk",
        "choices": [{"index": 0, "delta": delta, "logprobs": null, "finish_reason": finish_reason}],
    })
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
